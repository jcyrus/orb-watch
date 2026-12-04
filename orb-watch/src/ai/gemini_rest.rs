//! Gemini Flash REST client for low-cost audio-to-text translation (`generateContent`).
//!
//! Sends a single 16 kHz mono WAV inline payload and receives text-only output (no audio output tokens).

use crate::ai::AiEvent;
use anyhow::{bail, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;

const GEMINI_REST_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static NO_THINKING_MODELS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn shared_http_client() -> Result<&'static reqwest::Client> {
    if let Some(c) = HTTP_CLIENT.get() {
        return Ok(c);
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .context("building HTTP client")?;
    let _ = HTTP_CLIENT.set(client);
    Ok(HTTP_CLIENT.get().expect("initialized HTTP client"))
}

fn model_supports_thinking(model_path: &str) -> bool {
    let set = NO_THINKING_MODELS.get_or_init(|| Mutex::new(HashSet::new()));
    set.lock()
        .map(|g| !g.contains(model_path))
        .unwrap_or(true)
}

fn mark_no_thinking_model(model_path: &str) {
    let set = NO_THINKING_MODELS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut g) = set.lock() {
        g.insert(model_path.to_string());
    }
}

/// Encodes raw 16 kHz mono S16_LE PCM bytes into a standard 44-byte RIFF/WAVE container.
pub fn pcm16k_mono_to_wav(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes()); // sample rate
    wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate (16000 * 1 * 2)
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

pub fn normalize_model_resource(model: &str) -> String {
    let trimmed = model.trim().trim_start_matches('/');
    if trimmed.starts_with("models/") {
        trimmed.to_string()
    } else {
        format!("models/{trimmed}")
    }
}

pub async fn run_audio_to_text_turn(
    api_key: &str,
    model: &str,
    system_prompt: &str,
    temperature: Option<f32>,
    mut audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    if api_key.is_empty() || api_key.starts_with("REPLACE_") {
        bail!("Set ai.api_key in /etc/orb-watch.toml");
    }

    let mut pcm_16k = Vec::new();
    while let Some(chunk) = audio_in_rx.recv().await {
        pcm_16k.extend_from_slice(&chunk);
    }

    if pcm_16k.is_empty() {
        eprintln!("[ai-rest] 0 bytes captured; skipping REST call");
        let _ = events_tx.send(AiEvent::TurnComplete).await;
        return Ok(());
    }

    let wav = pcm16k_mono_to_wav(&pcm_16k);
    let b64_wav = base64::engine::general_purpose::STANDARD.encode(&wav);
    let model_path = normalize_model_resource(model);
    let url = format!("{GEMINI_REST_BASE}/{model_path}:generateContent?key={api_key}");

    let client = shared_http_client()?;
    let include_thinking = model_supports_thinking(&model_path);

    let mut payload = build_payload(system_prompt, &b64_wav, temperature, include_thinking);
    eprintln!(
        "[ai-rest] POST {model_path} ({} wav bytes)",
        wav.len()
    );

    let mut resp = client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .context("sending Gemini REST request")?;

    let mut status = resp.status();
    let mut body_text = resp.text().await.unwrap_or_default();

    // Retry once without thinkingConfig if the target model rejects thinkingBudget=0.
    if include_thinking
        && status.as_u16() == 400
        && body_text.to_ascii_lowercase().contains("thinking")
    {
        eprintln!("[ai-rest] retrying without thinkingConfig");
        mark_no_thinking_model(&model_path);
        payload = build_payload(system_prompt, &b64_wav, temperature, false);
        resp = client
            .post(&url)
            .json(&payload)
            .send()
            .await
            .context("retrying Gemini REST request")?;
        status = resp.status();
        body_text = resp.text().await.unwrap_or_default();
    }

    if !status.is_success() {
        bail!("Gemini REST {}: {}", status.as_u16(), short_api_error(&body_text));
    }

    let v: Value =
        serde_json::from_str(&body_text).context("parsing Gemini REST JSON response")?;

    if let Some(usage) = v.get("usageMetadata") {
        let prompt = usage
            .get("promptTokenCount")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let out = usage
            .get("candidatesTokenCount")
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let total = usage
            .get("totalTokenCount")
            .and_then(|x| x.as_u64())
            .unwrap_or(prompt + out);
        eprintln!("[ai-rest] usage: in={prompt} out={out} total={total}");
    }

    let translated = extract_text(&v);
    if !translated.is_empty() {
        let _ = events_tx.send(AiEvent::TranscriptDelta(translated)).await;
    }
    let _ = events_tx.send(AiEvent::TurnComplete).await;
    Ok(())
}

fn build_payload(
    system_prompt: &str,
    b64_wav: &str,
    temperature: Option<f32>,
    include_thinking: bool,
) -> Value {
    let mut gen_cfg = json!({
        "maxOutputTokens": 256,
    });
    if include_thinking {
        gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": 0 });
    }
    if let Some(temp) = temperature {
        gen_cfg["temperature"] = json!(temp);
    }

    json!({
        "systemInstruction": {
            "parts": [{ "text": system_prompt }]
        },
        "contents": [{
            "role": "user",
            "parts": [{
                "inlineData": {
                    "mimeType": "audio/wav",
                    "data": b64_wav
                }
            }]
        }],
        "generationConfig": gen_cfg
    })
}

fn extract_text(v: &Value) -> String {
    let Some(parts) = v
        .get("candidates")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|p| p.as_array())
    else {
        return String::new();
    };

    let mut out = String::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
            out.push_str(text);
        }
    }
    out.trim().to_string()
}

fn short_api_error(raw: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return msg.chars().take(60).collect();
        }
    }
    raw.trim().chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_valid_16k_mono_pcm() {
        let pcm = vec![0x01u8, 0x02, 0x03, 0x04];
        let wav = pcm16k_mono_to_wav(&pcm);
        assert_eq!(wav.len(), 48);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 40);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32_000);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
        assert_eq!(&wav[44..48], &pcm[..]);
    }

    #[test]
    fn model_resource_normalizes_prefix() {
        assert_eq!(
            normalize_model_resource("gemini-2.5-flash-lite"),
            "models/gemini-2.5-flash-lite"
        );
        assert_eq!(
            normalize_model_resource("models/gemini-2.5-flash-lite"),
            "models/gemini-2.5-flash-lite"
        );
        assert_eq!(
            normalize_model_resource("/models/gemini-2.5-flash"),
            "models/gemini-2.5-flash"
        );
    }

    #[test]
    fn extract_text_concatenates_parts_and_trims() {
        let v = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": " Xin chào " },
                        { "text": "bạn. \n" }
                    ]
                }
            }]
        });
        assert_eq!(extract_text(&v), "Xin chào bạn.");
    }
}
