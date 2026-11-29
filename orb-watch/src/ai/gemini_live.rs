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
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message};

const GEMINI_LIVE_WS: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Runs one Push-to-Talk turn: streams 16 kHz mono PCM from `audio_in_rx` until closed,
/// then streams back `AiEvent` audio/transcript chunks until `TurnComplete`.
pub async fn run_ptt_turn(
    cfg: &AiConfig,
    mut audio_in_rx: mpsc::Receiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    if cfg.api_key.is_empty() || cfg.api_key.starts_with("REPLACE_") {
        bail!("Set ai.api_key in /etc/orb-watch.toml");
    }

    let url = format!("{GEMINI_LIVE_WS}?key={}", cfg.api_key);
    let (ws, _) = connect_async(&url)
        .await
        .context("connecting to Gemini Live WebSocket")?;
    let (mut write, mut read) = ws.split();

    // 1. Send session setup message
    let setup = json!({
        "setup": {
            "model": cfg.model,
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "speechConfig": {
                    "voiceConfig": {
                        "prebuiltVoiceConfig": {
                            "voiceName": cfg.voice
                        }
                    }
                }
            },
            "outputAudioTranscription": {},
            "systemInstruction": {
                "parts": [{ "text": cfg.system_prompt }]
            }
        }
    });
    write.send(Message::Text(setup.to_string().into())).await?;

    // Wait for setupComplete
    while let Some(msg) = read.next().await {
        let msg = msg?;
        if let Some(v) = parse_json_msg(&msg) {
            if v.get("setupComplete").is_some() {
                break;
            }
        }
    }

    // 2. Spawn sender for incoming 16 kHz PCM chunks; send audioStreamEnd when PTT is released
    let b64 = base64::engine::general_purpose::STANDARD;
    let send_task = tokio::spawn(async move {
        while let Some(chunk) = audio_in_rx.recv().await {
            let payload = json!({
                "realtimeInput": {
                    "audio": {
                        "mimeType": "audio/pcm;rate=16000",
                        "data": b64.encode(&chunk)
                    }
                }
            });
            if write.send(Message::Text(payload.to_string().into())).await.is_err() {
                return;
            }
        }
        let end_msg = json!({ "realtimeInput": { "audioStreamEnd": true } });
        let _ = write.send(Message::Text(end_msg.to_string().into())).await;
    });

    // 3. Stream model audio & transcript back until turnComplete
    let b64_dec = base64::engine::general_purpose::STANDARD;
    while let Some(msg) = read.next().await {
        let msg = msg?;
        let Some(v) = parse_json_msg(&msg) else {
            continue;
        };
        let Some(sc) = v.get("serverContent") else {
            continue;
        };

        if let Some(text) = sc
            .get("outputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(|t| t.as_str())
        {
            if !text.is_empty() {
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
                        let _ = events_tx.send(AiEvent::AudioOut24k(pcm)).await;
                    }
                }
            }
        }

        if sc.get("turnComplete").and_then(|b| b.as_bool()) == Some(true) {
            let _ = events_tx.send(AiEvent::TurnComplete).await;
            break;
        }
    }

    let _ = send_task.await;
    Ok(())
}

fn parse_json_msg(msg: &Message) -> Option<Value> {
    match msg {
        Message::Text(t) => serde_json::from_str(t).ok(),
        Message::Binary(b) => serde_json::from_slice(b).ok(),
        _ => None,
    }
}
