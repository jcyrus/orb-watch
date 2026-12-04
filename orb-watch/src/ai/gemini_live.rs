//! Gemini Live API WebSocket client (native 16 kHz PCM in -> 24 kHz PCM + transcript out).
//!
//! Endpoint:
//!   wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=...

use crate::ai::AiEvent;
use crate::config::AiConfig;
use anyhow::{bail, Context, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const GEMINI_LIVE_WS: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Optional per-turn overrides for `run_ptt_turn_with_options`.
#[derive(Debug, Clone, Default)]
pub struct TurnOptions {
    pub system_prompt: Option<String>,
    pub temperature: Option<f32>,
}

/// Runs one Push-to-Talk turn: streams 16 kHz mono PCM from `audio_in_rx` until closed,
/// then streams back `AiEvent` audio/transcript chunks until `TurnComplete`.
pub async fn run_ptt_turn(
    cfg: &AiConfig,
    audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    run_ptt_turn_with_options(cfg, &TurnOptions::default(), audio_in_rx, events_tx).await
}

/// Same as `run_ptt_turn`, with per-turn system prompt / temperature overrides.
/// Keeps `"responseModalities": ["AUDIO"]` because native-audio Live models reject `TEXT`.
pub async fn run_ptt_turn_with_options(
    cfg: &AiConfig,
    opts: &TurnOptions,
    mut audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    if cfg.api_key.is_empty() || cfg.api_key.starts_with("REPLACE_") {
        bail!("Set ai.api_key in /etc/orb-watch.toml");
    }

    eprintln!("[ai] connecting model={}", cfg.model);
    let url = format!("{GEMINI_LIVE_WS}?key={}", cfg.api_key);
    let (ws, _) = connect_async(&url)
        .await
        .context("connecting to Gemini Live WebSocket")?;
    let (mut write, mut read) = ws.split();

    let system_prompt = opts
        .system_prompt
        .as_deref()
        .unwrap_or(&cfg.system_prompt);
    let mut generation_config = json!({
        "responseModalities": ["AUDIO"],
        "speechConfig": {
            "voiceConfig": {
                "prebuiltVoiceConfig": {
                    "voiceName": cfg.voice
                }
            }
        }
    });
    if let Some(temp) = opts.temperature {
        generation_config["temperature"] = json!(temp);
    }

    // 1. Send session setup message (manual PTT via activityStart/activityEnd)
    let setup = json!({
        "setup": {
            "model": cfg.model,
            "generationConfig": generation_config,
            "realtimeInputConfig": {
                "automaticActivityDetection": {
                    "disabled": true
                }
            },
            "outputAudioTranscription": {},
            "systemInstruction": {
                "parts": [{ "text": system_prompt }]
            }
        }
    });
    write.send(Message::Text(setup.to_string().into())).await?;

    // Wait for setupComplete
    let mut setup_ok = false;
    while let Some(msg) = read.next().await {
        let msg = msg?;
        if let Message::Close(frame) = msg {
            let detail = frame
                .map(|f| format!("WS closed ({}): {}", f.code, f.reason))
                .unwrap_or_else(|| "WS closed before setupComplete".to_string());
            bail!("{detail}");
        }
        if let Some(v) = parse_json_msg(&msg) {
            if v.get("setupComplete").is_some() {
                eprintln!("[ai] setupComplete");
                setup_ok = true;
                break;
            }
        }
    }
    if !setup_ok {
        bail!("Gemini Live WebSocket closed before setupComplete");
    }

    // 2. Wait for first 16 kHz PCM chunk before sending activityStart (avoid 1007 on 0-byte quick taps)
    let b64 = base64::engine::general_purpose::STANDARD;
    let (empty_tx, mut empty_rx) = oneshot::channel::<()>();
    let send_task = tokio::spawn(async move {
        let Some(first) = audio_in_rx.recv().await else {
            eprintln!("[ai] PTT ended (0 bytes sent, skipping activityStart)");
            let _ = empty_tx.send(());
            return 0usize;
        };
        drop(empty_tx);

        let start_msg = json!({ "realtimeInput": { "activityStart": {} } });
        if write.send(Message::Text(start_msg.to_string().into())).await.is_err() {
            return 0usize;
        }

        let mut bytes_sent: usize = 0;
        let mut pending = Some(first);
        while let Some(chunk) = match pending.take() {
            Some(c) => Some(c),
            None => audio_in_rx.recv().await,
        } {
            bytes_sent += chunk.len();
            let payload = json!({
                "realtimeInput": {
                    "audio": {
                        "mimeType": "audio/pcm;rate=16000",
                        "data": b64.encode(&chunk)
                    }
                }
            });
            if write.send(Message::Text(payload.to_string().into())).await.is_err() {
                return bytes_sent;
            }
        }
        let end_msg = json!({ "realtimeInput": { "activityEnd": {} } });
        let _ = write.send(Message::Text(end_msg.to_string().into())).await;
        eprintln!("[ai] PTT ended ({bytes_sent} bytes sent)");
        bytes_sent
    });

    // 3. Stream model audio & transcript back until turnComplete (20 s frame timeout)
    let b64_dec = base64::engine::general_purpose::STANDARD;
    let mut completed = false;
    let mut check_empty = true;
    let mut rx_audio_bytes: usize = 0;
    let mut logged_first_audio = false;

    loop {
        let msg = tokio::select! {
            res = &mut empty_rx, if check_empty => {
                match res {
                    Ok(()) => {
                        let _ = events_tx.send(AiEvent::TurnComplete).await;
                        let _ = send_task.await;
                        return Ok(());
                    }
                    Err(_) => {
                        check_empty = false;
                        continue;
                    }
                }
            }
            res = tokio::time::timeout(Duration::from_secs(20), read.next()) => {
                match res {
                    Ok(Some(m)) => m?,
                    Ok(None) => break,
                    Err(_) => bail!("Gemini Live response timed out after 20s"),
                }
            }
        };

        if let Message::Close(frame) = msg {
            let detail = frame
                .map(|f| format!("WS closed ({}): {}", f.code, f.reason))
                .unwrap_or_else(|| "WS closed before turnComplete".to_string());
            bail!("{detail}");
        }
        let Some(v) = parse_json_msg(&msg) else {
            continue;
        };
        if let Some(usage) = v.get("usageMetadata") {
            let prompt = usage
                .get("promptTokenCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            let resp = usage
                .get("responseTokenCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(0);
            let total = usage
                .get("totalTokenCount")
                .and_then(|x| x.as_u64())
                .unwrap_or(prompt + resp);
            eprintln!("[ai] live usage: in={prompt} out={resp} total={total}");
        }
        let Some(sc) = v.get("serverContent") else {
            if let Some(obj) = v.as_object() {
                let unexpected: Vec<&str> = obj
                    .keys()
                    .map(String::as_str)
                    .filter(|k| {
                        !matches!(
                            *k,
                            "sessionResumptionUpdate" | "voiceActivity" | "usageMetadata"
                        )
                    })
                    .collect();
                if !unexpected.is_empty() {
                    eprintln!("[ai] rx keys={unexpected:?}");
                }
            }
            continue;
        };

        if let Some(text) = sc
            .get("outputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(|t| t.as_str())
        {
            if !text.is_empty() {
                eprintln!("[ai] rx transcript={text:?}");
                let _ = events_tx.send(AiEvent::TranscriptDelta(text.to_string())).await;
            }
        }

        if let Some(parts) = sc
            .get("modelTurn")
            .and_then(|m| m.get("parts"))
            .and_then(|p| p.as_array())
        {
            for part in parts {
                if let Some(b64_audio) = part
                    .get("inlineData")
                    .and_then(|d| d.get("data"))
                    .and_then(|d| d.as_str())
                {
                    if let Ok(pcm) = b64_dec.decode(b64_audio) {
                        rx_audio_bytes += pcm.len();
                        if !logged_first_audio {
                            eprintln!("[ai] rx audio={} bytes (first chunk)", pcm.len());
                            logged_first_audio = true;
                        }
                        let _ = events_tx.send(AiEvent::AudioOut24k(pcm)).await;
                    }
                }
            }
        }

        if sc.get("turnComplete").and_then(|b| b.as_bool()) == Some(true) {
            eprintln!("[ai] rx turnComplete (total_audio={rx_audio_bytes} bytes)");
            let _ = events_tx.send(AiEvent::TurnComplete).await;
            completed = true;
            break;
        }
    }

    let bytes_sent = send_task.await.unwrap_or(0);
    if !completed {
        if bytes_sent == 0 {
            let _ = events_tx.send(AiEvent::TurnComplete).await;
            return Ok(());
        }
        bail!("Gemini Live stream ended before turnComplete");
    }
    Ok(())
}

fn parse_json_msg(msg: &Message) -> Option<Value> {
    match msg {
        Message::Text(t) => serde_json::from_str(t).ok(),
        Message::Binary(b) => serde_json::from_slice(b).ok(),
        _ => None,
    }
}
