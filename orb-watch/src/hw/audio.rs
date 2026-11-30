//! Zero-FFI ALSA audio pipeline for SM-R800 using Alpine's `amixer` / `arecord` / `aplay`.
//!
//! Hardware rates (from audio_r800.c):
//!   - Mic (`hw:0,9`):     48 kHz, stereo (mono on left channel), S16_LE
//!   - Speaker (`hw:0,0`): 48 kHz, stereo, S16_LE
//!
//! Gemini Live native rates:
//!   - Input:  16 kHz mono S16_LE (exact 3:1 integer decimation from 48 kHz)
//!   - Output: 24 kHz mono S16_LE (exact 2:1 linear upsampling to 48 kHz stereo)

use anyhow::{Context, Result};
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

pub struct MicChunk {
    pub pcm_16k_mono: Vec<u8>,
    pub rms: f32,
}

pub async fn audio_ctl(script: &str, action: &str) {
    match Command::new(script).arg(action).status().await {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("[audio] {script} {action} exited with {status}"),
        Err(e) => eprintln!("[audio] {script} {action} failed: {e}"),
    }
}

/// Spawns `arecord` on `hw:0,9` and streams ~100 ms chunks of 16 kHz mono S16_LE + RMS amplitude.
pub struct MicCapture {
    child: Child,
    audio_ctl_path: String,
}

impl MicCapture {
    pub async fn start(audio_ctl_path: &str) -> Result<(Self, mpsc::Receiver<MicChunk>)> {
        audio_ctl(audio_ctl_path, "mic-on").await;

        let mut child = Command::new("arecord")
            .args([
                "-q", "-D", "hw:0,9", "-f", "S16_LE", "-r", "48000", "-c", "2", "-t", "raw",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawning arecord on hw:0,9")?;

        let mut stdout = child.stdout.take().context("arecord stdout")?;
        let (tx, rx) = mpsc::channel(32);

        // 100 ms at 48 kHz stereo S16_LE = 4800 frames * 4 bytes = 19200 bytes -> 1600 samples @ 16 kHz
        tokio::spawn(async move {
            let mut buf = vec![0u8; 19_200];
            let mut carry: Vec<u8> = Vec::with_capacity(20_000);
            let mut peak_rms = 0.0f32;
            let mut chunks: usize = 0;
            while let Ok(n) = stdout.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                carry.extend_from_slice(&buf[..n]);
                let usable = (carry.len() / 12) * 12;
                if usable == 0 {
                    continue;
                }
                let (pcm_16k_mono, rms) = downsample_48k_stereo_to_16k_mono(&carry[..usable]);
                carry.drain(..usable);
                peak_rms = peak_rms.max(rms);
                chunks += 1;
                if tx.send(MicChunk { pcm_16k_mono, rms }).await.is_err() {
                    break;
                }
            }
            eprintln!("[audio] mic EOF: chunks={chunks} peak_rms={peak_rms:.4}");
        });

        Ok((
            Self {
                child,
                audio_ctl_path: audio_ctl_path.to_string(),
            },
            rx,
        ))
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        audio_ctl(&self.audio_ctl_path, "mic-off").await;
    }
}

/// Streams 24 kHz mono S16_LE chunks to the watch speaker (`hw:0,0`) at 48 kHz stereo.
pub struct SpeakerPlayer {
    child: Child,
    stdin: tokio::process::ChildStdin,
    audio_ctl_path: String,
    prev_sample: i16,
    odd_byte: Option<u8>,
}

impl SpeakerPlayer {
    pub async fn start(audio_ctl_path: &str) -> Result<Self> {
        audio_ctl(audio_ctl_path, "spk-on").await;

        let mut child = Command::new("aplay")
            .args([
                "-q", "-D", "hw:0,0", "-f", "S16_LE", "-r", "48000", "-c", "2", "-t", "raw",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawning aplay on hw:0,0")?;

        let stdin = child.stdin.take().context("aplay stdin")?;
        Ok(Self {
            child,
            stdin,
            audio_ctl_path: audio_ctl_path.to_string(),
            prev_sample: 0,
            odd_byte: None,
        })
    }

    pub async fn write_24k_mono(&mut self, pcm_24k_mono: &[u8], volume: f32) -> Result<()> {
        let mut combined;
        let slice = if let Some(b) = self.odd_byte.take() {
            combined = Vec::with_capacity(pcm_24k_mono.len() + 1);
            combined.push(b);
            combined.extend_from_slice(pcm_24k_mono);
            combined.as_slice()
        } else {
            pcm_24k_mono
        };
        let usable = slice.len() & !1;
        if slice.len() > usable {
            self.odd_byte = Some(slice[usable]);
        }
        if usable == 0 {
            return Ok(());
        }
        let out = upsample_24k_mono_to_48k_stereo(&slice[..usable], volume, &mut self.prev_sample);
        self.stdin.write_all(&out).await?;
        Ok(())
    }

    pub async fn finish(mut self) {
        drop(self.stdin);
        let _ = self.child.wait().await;
        audio_ctl(&self.audio_ctl_path, "spk-off").await;
    }

    pub async fn abort(mut self) {
        drop(self.stdin);
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        audio_ctl(&self.audio_ctl_path, "spk-off").await;
    }
}

/// Exact 3:1 integer decimation from 48 kHz stereo (using left channel) to 16 kHz mono S16_LE.
pub fn downsample_48k_stereo_to_16k_mono(raw: &[u8]) -> (Vec<u8>, f32) {
    let frames = raw.len() / 4;
    let out_samples = frames / 3;
    let mut out = Vec::with_capacity(out_samples * 2);
    let mut sum_sq: f64 = 0.0;

    for i in 0..out_samples {
        let mut acc: i32 = 0;
        for k in 0..3 {
            let off = (i * 3 + k) * 4;
            let left = i16::from_le_bytes([raw[off], raw[off + 1]]) as i32;
            acc += left;
        }
        let s = (acc / 3) as i16;
        let norm = (s as f64) / 32768.0;
        sum_sq += norm * norm;
        out.extend_from_slice(&s.to_le_bytes());
    }

    let rms = if out_samples > 0 {
        (sum_sq / out_samples as f64).sqrt() as f32
    } else {
        0.0
    };
    (out, rms.clamp(0.0, 1.0))
}

/// Exact 2:1 linear upsampling from 24 kHz mono S16_LE to 48 kHz stereo S16_LE with software gain.
pub fn upsample_24k_mono_to_48k_stereo(raw: &[u8], volume: f32, prev: &mut i16) -> Vec<u8> {
    let samples = raw.len() / 2;
    let mut out = Vec::with_capacity(samples * 8);

    for i in 0..samples {
        let cur = i16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]);
        let mid = ((*prev as i32 + cur as i32) / 2) as i16;
        *prev = cur;

        for s in [mid, cur] {
            let scaled = ((s as f32) * volume).clamp(-32768.0, 32767.0) as i16;
            let bytes = scaled.to_le_bytes();
            out.extend_from_slice(&bytes); // L
            out.extend_from_slice(&bytes); // R
        }
    }
    out
}
