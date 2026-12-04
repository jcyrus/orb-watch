//! Modular Groq Free Tier fallback (Whisper STT -> LLM -> TTS).
//! Wired behind the same `AiEvent` channel as `gemini_live` for easy 1-line switching.

use crate::ai::AiEvent;
use crate::config::AiConfig;
use anyhow::Result;
use tokio::sync::mpsc;

pub async fn run_ptt_turn(
    _cfg: &AiConfig,
    mut audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    // Drain audio buffer until PTT released
    let mut pcm_16k = Vec::new();
    while let Some(chunk) = audio_in_rx.recv().await {
        pcm_16k.extend_from_slice(&chunk);
    }

    let msg = format!(
        "Groq provider stub ({} bytes captured). Set provider = \"gemini_live\" or implement Whisper/LLM/TTS POSTs here.",
        pcm_16k.len()
    );
    let _ = events_tx.send(AiEvent::TranscriptDelta(msg)).await;
    let _ = events_tx.send(AiEvent::TurnComplete).await;
    Ok(())
}
