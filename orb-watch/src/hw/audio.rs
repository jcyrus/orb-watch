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
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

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

/// Buffering strategy before releasing 24 kHz PCM to `aplay` to avoid ALSA underruns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackMode {
    Streaming { prebuffer_bytes: usize },
    CollectThenPlay { max_buffer_bytes: usize },
}

impl Default for PlaybackMode {
    fn default() -> Self {
        Self::Streaming {
            prebuffer_bytes: 7_200,
        }
    }
}

impl PlaybackMode {
    pub fn should_release(&self, buffered_bytes: usize, finished: bool) -> bool {
        if finished {
            return buffered_bytes >= 2;
        }
        match *self {
            Self::Streaming { prebuffer_bytes } => buffered_bytes >= prebuffer_bytes,
            Self::CollectThenPlay { max_buffer_bytes } => buffered_bytes >= max_buffer_bytes,
        }
    }
}

enum SpeakerCmd {
    Chunk(Vec<u8>, f32),
    Finish,
    Abort,
}

/// Decoupled background 24 kHz mono -> 48 kHz stereo `aplay` player with pre-buffering.
pub struct SpeakerPlayer {
    cmd_tx: mpsc::UnboundedSender<SpeakerCmd>,
    task: tokio::task::JoinHandle<()>,
}

impl SpeakerPlayer {
    pub fn start_async(audio_ctl_path: String, mode: PlaybackMode) -> (Self, oneshot::Receiver<()>) {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SpeakerCmd>();
        let (done_tx, done_rx) = oneshot::channel::<()>();

        let task = tokio::spawn(async move {
            audio_ctl(&audio_ctl_path, "spk-on").await;

            let mut child = match Command::new("aplay")
                .args([
                    "-q", "-D", "hw:0,0", "-f", "S16_LE", "-r", "48000", "-c", "2", "-t", "raw",
                    "-B", "160000", "-F", "20000",
                ])
                .stdin(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
            {
                Ok(c) => Some(c),
                Err(e) => {
                    eprintln!("[audio] spawning aplay failed: {e:#}");
                    audio_ctl(&audio_ctl_path, "spk-off").await;
                    let _ = done_tx.send(());
                    return;
                }
            };
            let mut stdin = child.as_mut().and_then(|c| c.stdin.take());
            let mut prev_sample: i16 = 0;
            let mut pending: Vec<u8> = Vec::new();
            let mut latest_vol: f32 = 0.85;
            let mut playback_started = false;
            let mut aborted = false;

            while let Some(cmd) = cmd_rx.recv().await {
                match cmd {
                    SpeakerCmd::Chunk(pcm, vol) => {
                        latest_vol = vol;
                        pending.extend_from_slice(&pcm);
                        if !playback_started && mode.should_release(pending.len(), false) {
                            playback_started = true;
                        }
                        if playback_started {
                            if !flush_pending_to_aplay(
                                &mut stdin,
                                &mut pending,
                                latest_vol,
                                &mut prev_sample,
                            )
                            .await
                            {
                                aborted = true;
                                break;
                            }
                        }
                    }
                    SpeakerCmd::Finish => {
                        if !pending.is_empty() {
                            let _ = flush_pending_to_aplay(
                                &mut stdin,
                                &mut pending,
                                latest_vol,
                                &mut prev_sample,
                            )
                            .await;
                        }
                        break;
                    }
                    SpeakerCmd::Abort => {
                        aborted = true;
                        break;
                    }
                }
            }

            drop(stdin);
            if let Some(mut c) = child {
                if aborted {
                    let _ = c.kill().await;
                }
                let _ = c.wait().await;
            }
            audio_ctl(&audio_ctl_path, "spk-off").await;
            let _ = done_tx.send(());
        });

        (Self { cmd_tx, task }, done_rx)
    }

    pub fn push_24k_mono(&self, pcm: Vec<u8>, volume: f32) -> bool {
        self.cmd_tx.send(SpeakerCmd::Chunk(pcm, volume)).is_ok()
    }

    pub fn finish(&self) {
        let _ = self.cmd_tx.send(SpeakerCmd::Finish);
    }

    pub async fn abort(self) {
        let _ = self.cmd_tx.send(SpeakerCmd::Abort);
        let _ = tokio::time::timeout(Duration::from_secs(1), self.task).await;
    }
}

async fn flush_pending_to_aplay(
    stdin: &mut Option<tokio::process::ChildStdin>,
    pending: &mut Vec<u8>,
    volume: f32,
    prev_sample: &mut i16,
) -> bool {
    let usable = pending.len() & !1;
    if usable == 0 {
        return true;
    }
    let out = upsample_24k_mono_to_48k_stereo(&pending[..usable], volume, prev_sample);
    pending.drain(..usable);
    let Some(w) = stdin.as_mut() else {
        return false;
    };
    if let Err(e) = w.write_all(&out).await {
        eprintln!("[audio] SpeakerPlayer write failed: {e:#}");
        return false;
    }
    true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_mode_prebuffer_and_collect_release_thresholds() {
        let stream = PlaybackMode::Streaming {
            prebuffer_bytes: 7_200,
        };
        assert!(!stream.should_release(4_000, false));
        assert!(stream.should_release(7_200, false));
        assert!(stream.should_release(100, true));
        assert!(!stream.should_release(0, true));

        let collect = PlaybackMode::CollectThenPlay {
            max_buffer_bytes: 240_000,
        };
        assert!(!collect.should_release(100_000, false));
        assert!(collect.should_release(240_000, false));
        assert!(collect.should_release(2, true));
    }
}
