//! Byte-accurate adaptive Voice Activity & End-of-Speech Detector for 16 kHz mono S16_LE PCM.
//!
//! All timing windows are measured in exact PCM bytes (`32 bytes/ms` at 16 kHz mono S16_LE) so
//! behavior stays consistent regardless of ALSA `arecord` chunk sizing (typically 20–100 ms).

use std::collections::VecDeque;

const BYTES_PER_MS: usize = 32;
/// Ignore the opening haptic buzz / button-click thump when confirming speech or seeding noise.
const SETTLE_BYTES: usize = 120 * BYTES_PER_MS;
/// Short ambient probe right after the settle window so constant background noise (>= min threshold)
/// still seeds `noise_floor` instead of confirming as speech.
const NOISE_SEED_END_BYTES: usize = 260 * BYTES_PER_MS;
/// Pre-roll buffer preserved before speech confirmation so opening consonants are never clipped.
const PRE_ROLL_MAX_BYTES: usize = 450 * BYTES_PER_MS;
/// Silence gap that resets unconfirmed transient spikes (cough, bump) back to idle listening.
const UNCONFIRMED_RESET_GAP_BYTES: usize = 300 * BYTES_PER_MS;
const MAX_NOISE_FLOOR: f32 = 0.030;
const MAX_SPEECH_EMA_INPUT: f32 = 0.20;
const MAX_RELATIVE_END_THRESHOLD: f32 = 0.038;

#[derive(Debug, Clone, Copy)]
pub struct VadConfig {
    pub min_rms_threshold: f32,
    pub min_speech_ms: u32,
    pub end_silence_ms: u32,
    pub no_speech_timeout_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointSignal {
    Continue,
    EndOfSpeech,
    NoSpeechTimeout,
}

#[derive(Debug)]
pub struct EndpointOutput {
    pub chunks: Vec<Vec<u8>>,
    pub signal: EndpointSignal,
}

pub struct SpeechEndpointer {
    auto_stop: bool,
    min_threshold: f32,
    min_speech_bytes: usize,
    end_silence_bytes: usize,
    no_speech_timeout_bytes: usize,
    pre_roll: VecDeque<Vec<u8>>,
    pre_roll_bytes: usize,
    elapsed_bytes: usize,
    speech_confirmed: bool,
    unconfirmed_voiced_bytes: usize,
    unconfirmed_gap_bytes: usize,
    trailing_silence_bytes: usize,
    noise_floor: f32,
    noise_seeded: bool,
    speech_rms_ema: f32,
}

impl SpeechEndpointer {
    pub fn new(cfg: VadConfig, auto_stop: bool) -> Self {
        Self {
            auto_stop,
            min_threshold: cfg.min_rms_threshold.max(0.001),
            min_speech_bytes: (cfg.min_speech_ms as usize).max(40) * BYTES_PER_MS,
            end_silence_bytes: (cfg.end_silence_ms as usize).max(200) * BYTES_PER_MS,
            no_speech_timeout_bytes: (cfg.no_speech_timeout_ms as usize).max(1000) * BYTES_PER_MS,
            pre_roll: VecDeque::new(),
            pre_roll_bytes: 0,
            elapsed_bytes: 0,
            speech_confirmed: false,
            unconfirmed_voiced_bytes: 0,
            unconfirmed_gap_bytes: 0,
            trailing_silence_bytes: 0,
            noise_floor: 0.0,
            noise_seeded: false,
            speech_rms_ema: 0.0,
        }
    }

    pub fn set_auto_stop(&mut self, enabled: bool) {
        self.auto_stop = enabled;
    }

    pub fn auto_stop(&self) -> bool {
        self.auto_stop
    }

    #[cfg(test)]
    pub fn heard_speech(&self) -> bool {
        self.speech_confirmed || self.unconfirmed_voiced_bytes > 0
    }

    pub fn push(&mut self, pcm: Vec<u8>, rms: f32) -> EndpointOutput {
        let len = pcm.len();
        if len == 0 {
            return EndpointOutput {
                chunks: Vec::new(),
                signal: EndpointSignal::Continue,
            };
        }
        self.elapsed_bytes = self.elapsed_bytes.saturating_add(len);

        if !self.speech_confirmed {
            self.pre_roll_bytes = self.pre_roll_bytes.saturating_add(len);
            self.pre_roll.push_back(pcm);
            while self.pre_roll.len() > 1 && self.pre_roll_bytes > PRE_ROLL_MAX_BYTES {
                if let Some(dropped) = self.pre_roll.pop_front() {
                    self.pre_roll_bytes = self.pre_roll_bytes.saturating_sub(dropped.len());
                }
            }

            if self.elapsed_bytes > SETTLE_BYTES {
                if self.elapsed_bytes <= NOISE_SEED_END_BYTES && self.unconfirmed_voiced_bytes == 0 {
                    if !self.noise_seeded {
                        self.noise_floor = rms.min(MAX_NOISE_FLOOR);
                        self.noise_seeded = true;
                    } else if rms < self.noise_floor {
                        self.noise_floor = self.noise_floor * 0.65 + rms * 0.35;
                    } else {
                        self.noise_floor =
                            (self.noise_floor * 0.70 + rms * 0.30).min(MAX_NOISE_FLOOR);
                    }
                } else {
                    let start_threshold = self.min_threshold.max(self.noise_floor * 1.8);
                    if rms >= start_threshold {
                        self.unconfirmed_voiced_bytes =
                            self.unconfirmed_voiced_bytes.saturating_add(len);
                        self.unconfirmed_gap_bytes = 0;
                        let clamped = rms.min(MAX_SPEECH_EMA_INPUT);
                        self.speech_rms_ema = if self.speech_rms_ema == 0.0 {
                            clamped
                        } else {
                            self.speech_rms_ema * 0.75 + clamped * 0.25
                        };
                        if self.unconfirmed_voiced_bytes >= self.min_speech_bytes {
                            self.speech_confirmed = true;
                            self.trailing_silence_bytes = 0;
                            self.pre_roll_bytes = 0;
                            let chunks: Vec<Vec<u8>> = self.pre_roll.drain(..).collect();
                            return EndpointOutput {
                                chunks,
                                signal: EndpointSignal::Continue,
                            };
                        }
                    } else if self.unconfirmed_voiced_bytes == 0 {
                        if !self.noise_seeded {
                            self.noise_floor = rms.min(MAX_NOISE_FLOOR);
                            self.noise_seeded = true;
                        } else if rms < self.noise_floor {
                            self.noise_floor = self.noise_floor * 0.65 + rms * 0.35;
                        } else {
                            self.noise_floor =
                                (self.noise_floor * 0.92 + rms * 0.08).min(MAX_NOISE_FLOOR);
                        }
                    } else {
                        self.unconfirmed_gap_bytes = self.unconfirmed_gap_bytes.saturating_add(len);
                        if self.unconfirmed_gap_bytes >= UNCONFIRMED_RESET_GAP_BYTES {
                            self.unconfirmed_voiced_bytes = 0;
                            self.unconfirmed_gap_bytes = 0;
                            self.speech_rms_ema = 0.0;
                        }
                    }
                }
            }

            let signal = if self.auto_stop && self.elapsed_bytes >= self.no_speech_timeout_bytes {
                EndpointSignal::NoSpeechTimeout
            } else {
                EndpointSignal::Continue
            };
            return EndpointOutput {
                chunks: Vec::new(),
                signal,
            };
        }

        let end_threshold = self
            .min_threshold
            .max(self.noise_floor * 1.35)
            .max((self.speech_rms_ema * 0.24).min(MAX_RELATIVE_END_THRESHOLD));
        if rms >= end_threshold {
            self.trailing_silence_bytes = 0;
            self.speech_rms_ema =
                self.speech_rms_ema * 0.85 + rms.min(MAX_SPEECH_EMA_INPUT) * 0.15;
        } else {
            self.trailing_silence_bytes = self.trailing_silence_bytes.saturating_add(len);
        }
        let signal = if self.auto_stop && self.trailing_silence_bytes >= self.end_silence_bytes {
            EndpointSignal::EndOfSpeech
        } else {
            EndpointSignal::Continue
        };
        EndpointOutput {
            chunks: vec![pcm],
            signal,
        }
    }

    /// Flushes buffered pre-roll when a user manually stops (PTT release / early tap) after
    /// speaking briefly (< `min_speech_ms`), while returning empty on pure silence.
    pub fn flush_pending(&mut self) -> Vec<Vec<u8>> {
        if !self.speech_confirmed && self.unconfirmed_voiced_bytes > 0 {
            self.speech_confirmed = true;
            self.pre_roll_bytes = 0;
            return self.pre_roll.drain(..).collect();
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_cfg() -> VadConfig {
        VadConfig {
            min_rms_threshold: 0.008,
            min_speech_ms: 200,
            end_silence_ms: 950,
            no_speech_timeout_ms: 7000,
        }
    }

    fn chunk(ms: usize, tag: u8) -> Vec<u8> {
        vec![tag; ms * BYTES_PER_MS]
    }

    #[test]
    fn leading_silence_suppressed_and_preroll_budget_preserved_across_chunk_sizes() {
        // 20 ms chunks
        let mut ep20 = SpeechEndpointer::new(default_cfg(), true);
        let mut tag = 0u8;
        for _ in 0..40 {
            // 800 ms silence
            let out = ep20.push(chunk(20, tag), 0.002);
            assert!(out.chunks.is_empty());
            assert_eq!(out.signal, EndpointSignal::Continue);
            tag = tag.wrapping_add(1);
        }
        // Confirm speech over 200 ms (10 x 20 ms)
        let mut flushed = Vec::new();
        for _ in 0..10 {
            let out = ep20.push(chunk(20, tag), 0.05);
            flushed.extend(out.chunks);
            tag = tag.wrapping_add(1);
        }
        assert!(ep20.heard_speech());
        let total_bytes: usize = flushed.iter().map(Vec::len).sum();
        // 22 x 20 ms chunks = 440 ms (largest whole chunk count within the 450 ms pre-roll cap)
        assert_eq!(total_bytes, 22 * 20 * BYTES_PER_MS);
        assert!(total_bytes <= PRE_ROLL_MAX_BYTES);
        assert_eq!(flushed.last().unwrap()[0], tag.wrapping_sub(1));

        // 100 ms chunks
        let mut ep100 = SpeechEndpointer::new(default_cfg(), true);
        for i in 0..8u8 {
            let out = ep100.push(chunk(100, i), 0.002);
            assert!(out.chunks.is_empty());
        }
        let out1 = ep100.push(chunk(100, 8), 0.05);
        assert!(out1.chunks.is_empty());
        let out2 = ep100.push(chunk(100, 9), 0.05);
        let total_100: usize = out2.chunks.iter().map(Vec::len).sum();
        // 4 x 100 ms chunks = 400 ms <= 450 ms pre-roll cap
        assert_eq!(total_100, 400 * BYTES_PER_MS);
        assert_eq!(out2.chunks.iter().map(|c| c[0]).collect::<Vec<_>>(), vec![6, 7, 8, 9]);
    }

    #[test]
    fn settle_window_ignores_haptic_or_button_click() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        // First 120 ms loud click/buzz (should be ignored for speech and noise floor)
        let out = ep.push(chunk(100, 1), 0.25);
        assert!(out.chunks.is_empty());
        assert!(!ep.heard_speech());

        // Quiet silence right after settle window seeds a clean low noise floor
        for _ in 0..10 {
            let out = ep.push(chunk(100, 2), 0.002);
            assert!(out.chunks.is_empty());
            assert!(!ep.heard_speech());
        }
        assert!(ep.noise_floor < 0.005);

        // Normal soft speech right after still confirms cleanly
        assert!(ep.push(chunk(100, 3), 0.015).chunks.is_empty());
        let confirmed = ep.push(chunk(100, 4), 0.015);
        assert!(!confirmed.chunks.is_empty());
    }

    #[test]
    fn mid_wait_transient_spike_resets_without_emitting_audio() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        for _ in 0..4 {
            assert!(ep.push(chunk(100, 0), 0.002).chunks.is_empty());
        }
        // Single 100 ms cough/bump (< 200 ms min_speech_ms)
        assert!(ep.push(chunk(100, 1), 0.12).chunks.is_empty());
        assert!(ep.heard_speech());

        // 300 ms of silence resets unconfirmed speech state
        for _ in 0..3 {
            let out = ep.push(chunk(100, 2), 0.002);
            assert!(out.chunks.is_empty());
            assert_eq!(out.signal, EndpointSignal::Continue);
        }
        assert!(!ep.heard_speech());
        assert_eq!(ep.speech_rms_ema, 0.0);
    }

    #[test]
    fn quiet_room_normal_speech_endpoints_after_950ms_silence() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        for _ in 0..3 {
            ep.push(chunk(100, 0), 0.002);
        }
        // Confirm speech
        ep.push(chunk(100, 1), 0.06);
        assert!(!ep.push(chunk(100, 2), 0.06).chunks.is_empty());

        // 900 ms silence -> still Continue
        for _ in 0..9 {
            let out = ep.push(chunk(100, 3), 0.002);
            assert_eq!(out.signal, EndpointSignal::Continue);
            assert_eq!(out.chunks.len(), 1);
        }
        // Next 50 ms reaches 950 ms -> EndOfSpeech
        let done = ep.push(chunk(50, 4), 0.002);
        assert_eq!(done.signal, EndpointSignal::EndOfSpeech);
    }

    #[test]
    fn soft_voice_in_quiet_room_confirms_and_endpoints() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        for _ in 0..4 {
            ep.push(chunk(100, 0), 0.002);
        }
        ep.push(chunk(100, 1), 0.015);
        let conf = ep.push(chunk(100, 2), 0.015);
        assert!(!conf.chunks.is_empty());

        let mut signaled = false;
        for _ in 0..10 {
            if ep.push(chunk(100, 3), 0.002).signal == EndpointSignal::EndOfSpeech {
                signaled = true;
                break;
            }
        }
        assert!(signaled);
    }

    #[test]
    fn noisy_cafe_relative_drop_triggers_end_of_speech() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        // Seed cafe ambient noise floor around 0.020
        for _ in 0..8 {
            let out = ep.push(chunk(100, 0), 0.020);
            assert!(out.chunks.is_empty());
        }
        // Speaker talks at 0.10 (> 0.020 * 1.8 = 0.036)
        ep.push(chunk(100, 1), 0.10);
        let conf = ep.push(chunk(100, 2), 0.10);
        assert!(!conf.chunks.is_empty());
        for _ in 0..4 {
            assert_eq!(ep.push(chunk(100, 3), 0.10).signal, EndpointSignal::Continue);
        }
        // Returns to ambient 0.020 -> below end_threshold -> EndOfSpeech after 950 ms
        let mut end_at_ms = None;
        for i in 1..=12 {
            let out = ep.push(chunk(100, 4), 0.020);
            if out.signal == EndpointSignal::EndOfSpeech {
                end_at_ms = Some(i * 100);
                break;
            }
        }
        assert_eq!(end_at_ms, Some(1000));
    }

    #[test]
    fn loud_opening_syllable_does_not_cutoff_normal_speech() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        for _ in 0..3 {
            ep.push(chunk(100, 0), 0.002);
        }
        // Loud start (0.30)
        ep.push(chunk(100, 1), 0.30);
        assert!(!ep.push(chunk(100, 2), 0.30).chunks.is_empty());

        // Drop to normal speaking volume (0.045 > MAX_RELATIVE_END_THRESHOLD = 0.038)
        for _ in 0..20 {
            let out = ep.push(chunk(100, 3), 0.045);
            assert_eq!(out.signal, EndpointSignal::Continue);
        }
    }

    #[test]
    fn mid_sentence_pause_resets_silence_timer() {
        let mut ep = SpeechEndpointer::new(default_cfg(), true);
        for _ in 0..3 {
            ep.push(chunk(100, 0), 0.002);
        }
        ep.push(chunk(100, 1), 0.06);
        ep.push(chunk(100, 2), 0.06);

        // 400 ms pause
        for _ in 0..4 {
            assert_eq!(ep.push(chunk(100, 3), 0.002).signal, EndpointSignal::Continue);
        }
        // Speech resumes
        assert_eq!(ep.push(chunk(100, 4), 0.06).signal, EndpointSignal::Continue);
        // Another 600 ms silence must NOT endpoint because timer was reset
        for _ in 0..6 {
            assert_eq!(ep.push(chunk(100, 5), 0.002).signal, EndpointSignal::Continue);
        }
        // Remaining 400 ms completes 1000 ms >= 950 ms
        let mut ended = false;
        for _ in 0..4 {
            if ep.push(chunk(100, 6), 0.002).signal == EndpointSignal::EndOfSpeech {
                ended = true;
            }
        }
        assert!(ended);
    }

    #[test]
    fn no_speech_timeout_only_fires_in_auto_stop_mode() {
        let mut auto_ep = SpeechEndpointer::new(default_cfg(), true);
        let mut timed_out = false;
        for _ in 0..70 {
            let out = auto_ep.push(chunk(100, 0), 0.002);
            if out.signal == EndpointSignal::NoSpeechTimeout {
                timed_out = true;
                break;
            }
        }
        assert!(timed_out);

        let mut ptt_ep = SpeechEndpointer::new(default_cfg(), false);
        for _ in 0..85 {
            assert_eq!(
                ptt_ep.push(chunk(100, 0), 0.002).signal,
                EndpointSignal::Continue
            );
        }
    }

    #[test]
    fn promoting_ptt_to_auto_stop_preserves_preroll_and_endpoints() {
        let mut ep = SpeechEndpointer::new(default_cfg(), false);
        for i in 0..3u8 {
            assert!(ep.push(chunk(100, i), 0.002).chunks.is_empty());
        }
        // User spoke 100 ms before lifting finger for a quick tap
        assert!(ep.push(chunk(100, 3), 0.05).chunks.is_empty());
        assert!(!ep.auto_stop());

        ep.set_auto_stop(true);
        assert!(ep.auto_stop());

        // Next voiced chunk confirms and preserves buffered pre-roll including chunk 3
        let conf = ep.push(chunk(100, 4), 0.05);
        let tags: Vec<u8> = conf.chunks.iter().map(|c| c[0]).collect();
        assert!(tags.contains(&3) && tags.contains(&4));

        let mut ended = false;
        for _ in 0..10 {
            if ep.push(chunk(100, 5), 0.002).signal == EndpointSignal::EndOfSpeech {
                ended = true;
                break;
            }
        }
        assert!(ended);
    }

    #[test]
    fn flush_pending_preserves_short_ptt_speech_and_drops_pure_silence() {
        let mut silent = SpeechEndpointer::new(default_cfg(), false);
        for _ in 0..5 {
            silent.push(chunk(100, 0), 0.002);
        }
        assert!(silent.flush_pending().is_empty());

        let mut short = SpeechEndpointer::new(default_cfg(), false);
        for i in 0..3u8 {
            short.push(chunk(100, i), 0.002);
        }
        // Only 100 ms of voiced audio (< 200 ms min_speech_ms)
        assert!(short.push(chunk(100, 3), 0.06).chunks.is_empty());
        let flushed = short.flush_pending();
        assert!(!flushed.is_empty());
        assert_eq!(flushed.last().unwrap()[0], 3);
        // Second flush is empty
        assert!(short.flush_pending().is_empty());
    }
}
