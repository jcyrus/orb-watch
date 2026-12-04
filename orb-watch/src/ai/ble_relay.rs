//! Compressed BLE AI Relay client talking to `orb-ble-tether` over `/run/orb-ble/ai.sock`.
//!
//! Compresses 16 kHz PCM uplink with 4-bit IMA-ADPCM (~8 KB/s) and decodes 24 kHz IMA-ADPCM
//! downlink (~12 KB/s) so real-time AI voice & translation fit cleanly inside BLE 4.2.

use crate::ai::adpcm::{ImaAdpcmDecoder, ImaAdpcmEncoder, MAX_ADPCM_BLOCK_SAMPLES};
use crate::ai::gemini_live::TurnOptions;
use crate::ai::AiEvent;
use crate::config::AiConfig;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

pub const DEFAULT_AI_SOCK_PATH: &str = "/run/orb-ble/ai.sock";

const FRAME_HEADER_LEN: usize = 5;
const MAX_PAYLOAD_LEN: usize = 1024;
const MAX_START_CHUNK_LEN: usize = 959;
const TARGET_UP_PCM_BYTES: usize = 3200; // 100 ms @ 16 kHz mono S16_LE -> 804 B ADPCM

const KIND_AI_WARM: u8 = 0x30;
const KIND_AI_START: u8 = 0x31;
const KIND_AI_AUDIO_UP: u8 = 0x32;
const KIND_AI_AUDIO_UP_END: u8 = 0x33;
const KIND_AI_AUDIO_DOWN: u8 = 0x34;
const KIND_AI_TRANSCRIPT: u8 = 0x35;
const KIND_AI_END: u8 = 0x36;

static NEXT_SESSION_ID: AtomicU16 = AtomicU16::new(1);

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn alloc_session_id() -> u16 {
    loop {
        let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

pub fn relay_available() -> bool {
    Path::new(DEFAULT_AI_SOCK_PATH).exists()
}

/// Sends a lightweight `AiWarm` hint to `orb-ble-tether` to boost BLE CI and wake `OrbBridge`
/// before the user finishes speaking.
pub fn warm_ble_link() {
    if !relay_available() {
        return;
    }
    tokio::spawn(async {
        let Ok(Ok(mut stream)) =
            tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(DEFAULT_AI_SOCK_PATH))
                .await
        else {
            return;
        };
        let frame = encode_frame(KIND_AI_WARM, 0, &[]);
        let _ = tokio::time::timeout(Duration::from_millis(300), stream.write_all(&frame)).await;
    });
}

#[derive(Serialize)]
struct AiStartPayload<'a> {
    mode: &'a str,
    api_key: &'a str,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<&'a str>,
    system_prompt: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
}

pub async fn run_relay_live_turn(
    cfg: &AiConfig,
    opts: &TurnOptions,
    audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    if cfg.api_key.is_empty() || cfg.api_key.starts_with("REPLACE_") {
        bail!("Set ai.api_key in /etc/orb-watch.toml");
    }
    let system_prompt = opts
        .system_prompt
        .as_deref()
        .unwrap_or(&cfg.system_prompt);
    let payload = serde_json::to_vec(&AiStartPayload {
        mode: "live",
        api_key: &cfg.api_key,
        model: &cfg.model,
        voice: Some(&cfg.voice),
        system_prompt,
        temperature: opts.temperature,
    })?;
    run_relay_turn_on_path(DEFAULT_AI_SOCK_PATH, &payload, audio_in_rx, events_tx).await
}

pub async fn run_relay_rest_text_turn(
    api_key: &str,
    model: &str,
    system_prompt: &str,
    temperature: Option<f32>,
    audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    if api_key.is_empty() || api_key.starts_with("REPLACE_") {
        bail!("Set ai.api_key in /etc/orb-watch.toml");
    }
    let payload = serde_json::to_vec(&AiStartPayload {
        mode: "rest_text",
        api_key,
        model,
        voice: None,
        system_prompt,
        temperature,
    })?;
    run_relay_turn_on_path(DEFAULT_AI_SOCK_PATH, &payload, audio_in_rx, events_tx).await
}

async fn run_relay_turn_on_path(
    sock_path: &str,
    start_json: &[u8],
    audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    let stream = tokio::time::timeout(Duration::from_secs(3), UnixStream::connect(sock_path))
        .await
        .context("connecting to BLE AI relay timed out")?
        .context("connecting to BLE AI relay socket")?;
    run_relay_turn_on_stream(stream, start_json, audio_in_rx, events_tx).await
}

async fn run_relay_turn_on_stream(
    stream: UnixStream,
    start_json: &[u8],
    mut audio_in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    events_tx: mpsc::Sender<AiEvent>,
) -> Result<()> {
    let session_id = alloc_session_id();
    let (mut reader, mut writer) = stream.into_split();

    let chunks: Vec<&[u8]> = if start_json.is_empty() {
        vec![&[][..]]
    } else {
        start_json.chunks(MAX_START_CHUNK_LEN).collect()
    };
    for (i, chunk) in chunks.iter().enumerate() {
        let is_final = i + 1 == chunks.len();
        let mut frame_payload = Vec::with_capacity(1 + chunk.len());
        frame_payload.push(u8::from(is_final));
        frame_payload.extend_from_slice(chunk);
        writer
            .write_all(&encode_frame(KIND_AI_START, session_id, &frame_payload))
            .await
            .context("writing AiStart")?;
    }

    let _tx_guard = AbortOnDrop(tokio::spawn(async move {
        let mut enc = ImaAdpcmEncoder::new();
        let max_pcm_bytes = MAX_ADPCM_BLOCK_SAMPLES * 2;
        let mut pcm_carry = Vec::new();
        while let Some(chunk) = audio_in_rx.recv().await {
            pcm_carry.extend_from_slice(&chunk);
            while pcm_carry.len() >= TARGET_UP_PCM_BYTES {
                let block = enc.encode_block(&pcm_carry[..TARGET_UP_PCM_BYTES]);
                pcm_carry.drain(..TARGET_UP_PCM_BYTES);
                if !block.is_empty()
                    && writer
                        .write_all(&encode_frame(KIND_AI_AUDIO_UP, session_id, &block))
                        .await
                        .is_err()
                {
                    return;
                }
            }
        }
        // Flush any remaining tail after mic capture ends
        let usable = pcm_carry.len() & !1;
        let mut off = 0usize;
        while off < usable {
            let take = (usable - off).min(max_pcm_bytes);
            let block = enc.encode_block(&pcm_carry[off..off + take]);
            off += take;
            if !block.is_empty()
                && writer
                    .write_all(&encode_frame(KIND_AI_AUDIO_UP, session_id, &block))
                    .await
                    .is_err()
                {
                    return;
                }
        }
        let _ = writer
            .write_all(&encode_frame(KIND_AI_AUDIO_UP_END, session_id, &[]))
            .await;
        let _ = writer.flush().await;
        // Keep the Unix socket write half open until the RX loop finishes (or `_tx_guard` drops).
        std::future::pending::<()>().await;
    }));

    let mut rx_buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        while let Some((kind, sid, payload)) = pop_frame(&mut rx_buf)? {
            if sid != session_id {
                continue;
            }
            match kind {
                KIND_AI_AUDIO_DOWN => {
                    let pcm = ImaAdpcmDecoder::decode_block(&payload);
                    if !pcm.is_empty() && events_tx.send(AiEvent::AudioOut24k(pcm)).await.is_err() {
                        return Ok(());
                    }
                }
                KIND_AI_TRANSCRIPT => {
                    let text = String::from_utf8_lossy(&payload).into_owned();
                    if !text.is_empty()
                        && events_tx.send(AiEvent::TranscriptDelta(text)).await.is_err()
                    {
                        return Ok(());
                    }
                }
                KIND_AI_END => {
                    let status = payload.first().copied().unwrap_or(1);
                    if status == 0 {
                        let _ = events_tx.send(AiEvent::TurnComplete).await;
                        return Ok(());
                    }
                    let msg = if payload.len() > 1 {
                        String::from_utf8_lossy(&payload[1..]).into_owned()
                    } else {
                        "BLE AI relay error".to_string()
                    };
                    bail!("{msg}");
                }
                _ => {}
            }
        }

        let n = tokio::time::timeout(Duration::from_secs(25), reader.read(&mut tmp))
            .await
            .context("BLE AI relay timed out after 25s")?
            .context("reading BLE AI relay")?;
        if n == 0 {
            bail!("BLE AI relay closed");
        }
        rx_buf.extend_from_slice(&tmp[..n]);
    }
}

fn encode_frame(kind: u8, stream_id: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.push(kind);
    out.extend_from_slice(&stream_id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn pop_frame(buf: &mut Vec<u8>) -> Result<Option<(u8, u16, Vec<u8>)>> {
    if buf.len() < FRAME_HEADER_LEN {
        return Ok(None);
    }
    let kind = buf[0];
    let sid = u16::from_le_bytes([buf[1], buf[2]]);
    let plen = u16::from_le_bytes([buf[3], buf[4]]) as usize;
    if plen > MAX_PAYLOAD_LEN {
        buf.clear();
        bail!("AI relay frame payload too large ({plen})");
    }
    if buf.len() < FRAME_HEADER_LEN + plen {
        return Ok(None);
    }
    let payload = buf[FRAME_HEADER_LEN..FRAME_HEADER_LEN + plen].to_vec();
    buf.drain(..FRAME_HEADER_LEN + plen);
    Ok(Some((kind, sid, payload)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_client_streams_adpcm_up_and_receives_audio_transcript_end() {
        let (client_end, mut peer) = UnixStream::pair().expect("UnixStream::pair");
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events_rx) = mpsc::channel(16);

        let start_json = br#"{"mode":"live","api_key":"k","model":"m","system_prompt":"p"}"#;
        let client_fut = tokio::spawn(async move {
            run_relay_turn_on_stream(client_end, start_json, audio_rx, events_tx).await
        });

        let samples: Vec<u8> = [0i16, 1000, 3000, 7000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        audio_tx.send(samples).unwrap();
        drop(audio_tx);

        // Read AiStart, AiAudioUp, AiAudioUpEnd from peer
        let mut peer_buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let mut got_frames = Vec::new();
        while got_frames.len() < 3 {
            let n = tokio::time::timeout(Duration::from_secs(1), peer.read(&mut tmp))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            peer_buf.extend_from_slice(&tmp[..n]);
            while let Some(f) = pop_frame(&mut peer_buf).unwrap() {
                got_frames.push(f);
            }
        }
        assert_eq!(got_frames[0].0, KIND_AI_START);
        let sid = got_frames[0].1;
        assert_ne!(sid, 0);
        assert_eq!(got_frames[0].2[0], 1);
        assert_eq!(got_frames[1].0, KIND_AI_AUDIO_UP);
        assert_eq!(got_frames[2].0, KIND_AI_AUDIO_UP_END);

        // Peer replies with AiTranscript, AiAudioDown, AiEnd(0)
        let mut reply_enc = ImaAdpcmEncoder::new();
        let pcm_down: Vec<u8> = [0i16, 500, 1500, 2500]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let adpcm_down = reply_enc.encode_block(&pcm_down);

        peer.write_all(&encode_frame(KIND_AI_TRANSCRIPT, sid, b"Hello"))
            .await
            .unwrap();
        peer.write_all(&encode_frame(KIND_AI_AUDIO_DOWN, sid, &adpcm_down))
            .await
            .unwrap();
        peer.write_all(&encode_frame(KIND_AI_END, sid, &[0]))
            .await
            .unwrap();

        let mut got_text = String::new();
        let mut got_audio = Vec::new();
        let mut got_complete = false;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
        {
            match ev {
                AiEvent::TranscriptDelta(t) => got_text.push_str(&t),
                AiEvent::AudioOut24k(a) => got_audio.extend_from_slice(&a),
                AiEvent::TurnComplete => {
                    got_complete = true;
                    break;
                }
                AiEvent::Error(e) => panic!("unexpected error: {e}"),
            }
        }
        assert_eq!(got_text, "Hello");
        assert_eq!(got_audio.len(), pcm_down.len());
        assert!(got_complete);
        client_fut.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn relay_client_coalesces_20ms_mic_reads_into_100ms_adpcm_block() {
        let (client_end, mut peer) = UnixStream::pair().expect("UnixStream::pair");
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let (events_tx, _events_rx) = mpsc::channel(16);

        let client_fut = tokio::spawn(async move {
            run_relay_turn_on_stream(client_end, br#"{"mode":"live"}"#, audio_rx, events_tx).await
        });

        // Five 20 ms chunks (640 bytes each) = 3200 bytes -> one 804-byte ADPCM frame
        for _ in 0..5 {
            audio_tx.send(vec![0u8; 640]).unwrap();
        }
        drop(audio_tx);

        let mut peer_buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let mut got_frames = Vec::new();
        while got_frames.len() < 3 {
            let n = tokio::time::timeout(Duration::from_secs(1), peer.read(&mut tmp))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            peer_buf.extend_from_slice(&tmp[..n]);
            while let Some(f) = pop_frame(&mut peer_buf).unwrap() {
                got_frames.push(f);
            }
        }

        assert_eq!(got_frames[0].0, KIND_AI_START);
        assert_eq!(got_frames[1].0, KIND_AI_AUDIO_UP);
        assert_eq!(got_frames[1].2.len(), 804);
        assert_eq!(got_frames[2].0, KIND_AI_AUDIO_UP_END);

        let sid = got_frames[0].1;
        peer.write_all(&encode_frame(KIND_AI_END, sid, &[0]))
            .await
            .unwrap();
        client_fut.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn relay_client_keeps_writer_open_after_audio_up_end_until_ai_end() {
        let (client_end, mut peer) = UnixStream::pair().expect("UnixStream::pair");
        let (audio_tx, audio_rx) = mpsc::unbounded_channel();
        let (events_tx, mut events_rx) = mpsc::channel(16);

        let client_fut = tokio::spawn(async move {
            run_relay_turn_on_stream(client_end, br#"{"mode":"live"}"#, audio_rx, events_tx).await
        });

        let samples: Vec<u8> = [0i16, 1000, 3000, 7000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        audio_tx.send(samples).unwrap();
        drop(audio_tx);

        let mut peer_buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let mut got_frames = Vec::new();
        while got_frames.len() < 3 {
            let n = tokio::time::timeout(Duration::from_secs(1), peer.read(&mut tmp))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            peer_buf.extend_from_slice(&tmp[..n]);
            while let Some(f) = pop_frame(&mut peer_buf).unwrap() {
                got_frames.push(f);
            }
        }
        assert_eq!(got_frames[0].0, KIND_AI_START);
        assert_eq!(got_frames[1].0, KIND_AI_AUDIO_UP);
        assert_eq!(got_frames[2].0, KIND_AI_AUDIO_UP_END);

        // Writer half must stay open while waiting for reply (must NOT emit EOF)
        let eof_check = tokio::time::timeout(Duration::from_millis(80), peer.read(&mut tmp)).await;
        assert!(eof_check.is_err(), "writer closed prematurely after AiAudioUpEnd");

        let sid = got_frames[0].1;
        let mut reply_enc = ImaAdpcmEncoder::new();
        let adpcm_down = reply_enc.encode_block(&[0u8; 8]);
        peer.write_all(&encode_frame(KIND_AI_TRANSCRIPT, sid, b"Ok"))
            .await
            .unwrap();
        peer.write_all(&encode_frame(KIND_AI_AUDIO_DOWN, sid, &adpcm_down))
            .await
            .unwrap();
        peer.write_all(&encode_frame(KIND_AI_END, sid, &[0]))
            .await
            .unwrap();

        let mut saw_complete = false;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
            .await
            .unwrap()
        {
            if matches!(ev, AiEvent::TurnComplete) {
                saw_complete = true;
                break;
            }
        }
        assert!(saw_complete);
        client_fut.await.unwrap().unwrap();

        // After session finishes, peer should observe clean EOF
        let eof = tokio::time::timeout(Duration::from_secs(1), peer.read(&mut tmp))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(eof, 0);
    }
}
