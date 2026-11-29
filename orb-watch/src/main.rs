mod ai;
mod config;
mod hw;
mod ui;

use crate::ai::AiEvent;
use crate::config::{Config, DEFAULT_CONFIG_PATH};
use crate::hw::audio::{MicCapture, SpeakerPlayer};
use crate::hw::fb::Framebuffer;
use crate::hw::input::{spawn_input_watchers, InputEvent};
use crate::hw::power::{read_power_state, vibrate_ms};
use crate::ui::{AiPhase, ClockFace, Renderer, ScreenView};
use anyhow::Result;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg = Config::load(DEFAULT_CONFIG_PATH)?;
    let mut fb = Framebuffer::open("/dev/fb0")?;
    let mut renderer = Renderer::new(&cfg.display.font_path);
    let mut input_rx = spawn_input_watchers();

    let mut power = read_power_state();
    let mut face = if cfg.display.default_face == "analog" {
        ClockFace::Analog
    } else {
        ClockFace::Digital
    };
    let mut view = ScreenView::Clock(face);
    let mut volume = cfg.audio.speaker_volume;
    let mut dock_bright = false;
    let mut last_activity = Instant::now();
    let mut last_bottom_tap = Instant::now() - Duration::from_secs(10);
    let mut last_reply = String::new();
    let mut status_banner: Option<String> = None;

    // Active Push-to-Talk state
    let mut ptt_mic: Option<MicCapture> = None;
    let mut ptt_audio_tx: Option<mpsc::Sender<Vec<u8>>> = None;
    let mut ptt_mic_rx: Option<mpsc::Receiver<hw::audio::MicChunk>> = None;
    let mut ai_events_rx: Option<mpsc::Receiver<AiEvent>> = None;
    let mut speaker: Option<SpeakerPlayer> = None;
    let mut anim_tick: u32 = 0;

    fb.set_brightness(if power.docked {
        cfg.display.dock_brightness
    } else {
        cfg.display.wrist_brightness
    });

    let mut frame_interval = tokio::time::interval(Duration::from_millis(50)); // 20 fps when animating
    let mut power_interval = tokio::time::interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            Some(ev) = input_rx.recv() => {
                last_activity = Instant::now();
                let was_off = !fb.is_on();
                if was_off {
                    let _ = fb.set_power(true);
                    fb.set_brightness(if power.docked && !dock_bright {
                        cfg.display.dock_brightness
                    } else {
                        cfg.display.wrist_brightness
                    });
                }

                match ev {
                    InputEvent::TopDown => {
                        // Start Push-to-Talk!
                        if ptt_mic.is_none() {
                            vibrate_ms(25);
                            last_reply.clear();
                            status_banner = None;
                            fb.set_brightness(cfg.display.wrist_brightness);

                            match MicCapture::start(&cfg.audio.audio_ctl).await {
                                Ok((mic, mic_rx)) => {
                                    let (audio_tx, audio_rx) = mpsc::channel(32);
                                    let (ai_tx, ai_rx) = mpsc::channel(32);
                                    let ai_cfg = cfg.ai.clone();

                                    tokio::spawn(async move {
                                        let res = match ai_cfg.provider.as_str() {
                                            "groq" => ai::groq::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                                            _ => ai::gemini_live::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                                        };
                                        if let Err(e) = res {
                                            let _ = ai_tx.send(AiEvent::Error(e.to_string())).await;
                                        }
                                    });

                                    ptt_mic = Some(mic);
                                    ptt_mic_rx = Some(mic_rx);
                                    ptt_audio_tx = Some(audio_tx);
                                    ai_events_rx = Some(ai_rx);
                                    view = ScreenView::Ai { phase: AiPhase::Listening, rms: 0.0, tick: 0 };
                                }
                                Err(e) => {
                                    last_reply = e.to_string();
                                    view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                                }
                            }
                        }
                    }
                    InputEvent::TopUp => {
                        // Stop mic capture and close audio stream so Gemini replies
                        if let Some(mic) = ptt_mic.take() {
                            vibrate_ms(15);
                            ptt_mic_rx = None;
                            ptt_audio_tx = None; // drops sender -> triggers audioStreamEnd
                            mic.stop().await;
                            view = ScreenView::Ai { phase: AiPhase::Thinking, rms: 0.0, tick: 0 };
                        }
                    }
                    InputEvent::BottomUp => {
                        if was_off {
                            continue;
                        }
                        let now = Instant::now();
                        let is_double = now.duration_since(last_bottom_tap) < Duration::from_millis(380);
                        last_bottom_tap = now;

                        if let Some(spk) = speaker.take() {
                            spk.finish().await;
                            ai_events_rx = None;
                            view = ScreenView::Clock(face);
                        } else if is_double {
                            view = match view {
                                ScreenView::Transcript { .. } => ScreenView::Clock(face),
                                _ => ScreenView::Transcript { scroll: 0 },
                            };
                        } else if matches!(view, ScreenView::Ai { .. } | ScreenView::Transcript { .. }) {
                            view = ScreenView::Clock(face);
                        } else if power.docked {
                            dock_bright = !dock_bright;
                            fb.set_brightness(if dock_bright {
                                cfg.display.wrist_brightness
                            } else {
                                cfg.display.dock_brightness
                            });
                        } else {
                            let _ = fb.set_power(false);
                        }
                    }
                    InputEvent::Bezel(delta) => {
                        match &mut view {
                            ScreenView::Clock(f) => {
                                face = f.next();
                                view = ScreenView::Clock(face);
                            }
                            ScreenView::Transcript { scroll } => {
                                *scroll = (*scroll + if delta > 0 { 1 } else { -1 }).max(0);
                            }
                            ScreenView::Ai { .. } => {
                                volume = (volume + if delta > 0 { 0.1 } else { -0.1 }).clamp(0.2, 1.5);
                            }
                        }
                    }
                    InputEvent::TouchDown | InputEvent::BottomDown => {}
                }
            }

            // Forward live mic audio chunks to the AI WebSocket and update waveform RMS
            Some(chunk) = async {
                match ptt_mic_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let ScreenView::Ai { rms, .. } = &mut view {
                    *rms = chunk.rms;
                }
                if let Some(tx) = ptt_audio_tx.as_ref() {
                    let _ = tx.try_send(chunk.pcm_16k_mono);
                }
            }

            // Handle streaming AI replies (audio + transcript)
            Some(ai_ev) = async {
                match ai_events_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                last_activity = Instant::now();
                match ai_ev {
                    AiEvent::AudioOut24k(pcm) => {
                        view = ScreenView::Ai { phase: AiPhase::Speaking, rms: 0.0, tick: anim_tick };
                        if speaker.is_none() {
                            speaker = SpeakerPlayer::start(&cfg.audio.audio_ctl).await.ok();
                        }
                        if let Some(spk) = speaker.as_mut() {
                            let _ = spk.write_24k_mono(&pcm, volume).await;
                        }
                    }
                    AiEvent::TranscriptDelta(delta) => {
                        last_reply.push_str(&delta);
                    }
                    AiEvent::TurnComplete => {
                        if let Some(spk) = speaker.take() {
                            spk.finish().await;
                        }
                        ai_events_rx = None;
                        view = ScreenView::Transcript { scroll: 0 };
                    }
                    AiEvent::Error(err) => {
                        eprintln!("[ai] error: {err}");
                        if let Some(spk) = speaker.take() {
                            spk.finish().await;
                        }
                        ai_events_rx = None;
                        last_reply = err;
                        view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                    }
                }
            }

            _ = power_interval.tick() => {
                let prev_dock = power.docked;
                power = read_power_state();
                if power.docked != prev_dock {
                    dock_bright = false;
                    let _ = fb.set_power(true);
                    fb.set_brightness(if power.docked {
                        cfg.display.dock_brightness
                    } else {
                        cfg.display.wrist_brightness
                    });
                    last_activity = Instant::now();
                }

                // Auto-sleep in wrist mode when idle on clock/transcript
                if !power.docked
                    && fb.is_on()
                    && ptt_mic.is_none()
                    && ai_events_rx.is_none()
                    && last_activity.elapsed() >= Duration::from_secs(cfg.display.wrist_sleep_secs)
                {
                    view = ScreenView::Clock(face);
                    let _ = fb.set_power(false);
                }
            }

            _ = frame_interval.tick() => {
                if !fb.is_on() {
                    continue;
                }
                anim_tick = anim_tick.wrapping_add(1);
                if let ScreenView::Ai { tick, .. } = &mut view {
                    *tick = anim_tick;
                }
                let rot = if power.docked { cfg.display.dock_rotation } else { 0 };
                let pix = renderer.render(&view, &power, &last_reply, status_banner.as_deref());
                fb.present(pix, rot);
            }
        }
    }
}
