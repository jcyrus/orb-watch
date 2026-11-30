mod ai;
mod config;
mod hw;
mod ui;

use crate::ai::AiEvent;
use crate::config::{Config, DEFAULT_CONFIG_PATH};
use crate::hw::audio::{MicCapture, SpeakerPlayer};
use crate::hw::fb::Framebuffer;
use crate::hw::input::{spawn_input_watchers, InputEvent};
use crate::hw::power::{
    battery_level, graceful_poweroff, read_power_state, set_wifi_power_save, vibrate_ms, BatteryLevel,
};
use crate::ui::{AiPhase, ClockFace, Renderer, ScreenView};
use anyhow::Result;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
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
    let mut dirty = true;
    let mut last_clock_draw = Instant::now() - Duration::from_secs(2);
    let mut last_activity = Instant::now();
    let mut last_bottom_tap = Instant::now() - Duration::from_secs(10);
    let mut bottom_sleep_deadline: Option<Instant> = None;
    let mut last_reply = String::new();
    let mut transient_banner: Option<(String, Instant)> = None;
    let mut error_until: Option<Instant> = None;
    let mut wifi_power_save: Option<bool> = None;
    let mut turn_got_audio = false;
    // Low-battery tiers: escalate only after 2 identical consecutive readings, relax immediately
    let mut batt_level = BatteryLevel::Ok;
    let mut last_raw_level = BatteryLevel::Ok;
    let mut shutdown_at: Option<Instant> = None;

    // Active Push-to-Talk state
    let mut ptt_mic: Option<MicCapture> = None;
    let mut ptt_audio_tx: Option<mpsc::Sender<Vec<u8>>> = None;
    let mut ptt_mic_rx: Option<mpsc::Receiver<hw::audio::MicChunk>> = None;
    let mut ai_events_rx: Option<mpsc::Receiver<AiEvent>> = None;
    let mut ai_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut speaker: Option<SpeakerPlayer> = None;
    let mut anim_tick: u32 = 0;

    fb.set_brightness(if power.docked {
        cfg.display.dock_brightness
    } else {
        cfg.display.wrist_brightness
    });
    sync_wifi_power_save(&mut wifi_power_save, !power.docked);

    let mut frame_interval = tokio::time::interval(Duration::from_millis(50)); // 20 fps when animating, 1 Hz idle clock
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
                    dirty = true;
                }
                if shutdown_at.is_some() {
                    continue;
                }

                match ev {
                    InputEvent::TopDown => {
                        bottom_sleep_deadline = None;
                        error_until = None;
                        transient_banner = None;
                        // Start Push-to-Talk!
                        if ptt_mic.is_none() {
                            if let Some(h) = ai_task.take() {
                                h.abort();
                            }
                            if let Some(spk) = speaker.take() {
                                spk.abort().await;
                            }
                            ai_events_rx = None;

                            if !power.wifi_up {
                                vibrate_ms(60);
                                fb.set_brightness(cfg.display.wrist_brightness);
                                last_reply = "NO WI-FI".to_string();
                                view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                                error_until = Some(Instant::now() + Duration::from_secs(3));
                                dirty = true;
                                continue;
                            }

                            if batt_level >= BatteryLevel::NoAi {
                                vibrate_ms(60);
                                fb.set_brightness(cfg.display.wrist_brightness);
                                last_reply = "LOW BATTERY, CHARGE TO TALK".to_string();
                                view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                                error_until = Some(Instant::now() + Duration::from_secs(3));
                                dirty = true;
                                continue;
                            }

                            vibrate_ms(25);
                            last_reply.clear();
                            turn_got_audio = false;
                            fb.set_brightness(cfg.display.wrist_brightness);
                            sync_wifi_power_save(&mut wifi_power_save, false);

                            match MicCapture::start(&cfg.audio.audio_ctl).await {
                                Ok((mic, mic_rx)) => {
                                    let (audio_tx, audio_rx) = mpsc::channel(32);
                                    let (ai_tx, ai_rx) = mpsc::channel(32);
                                    let ai_cfg = cfg.ai.clone();

                                    ai_task = Some(tokio::spawn(async move {
                                        let res = match ai_cfg.provider.as_str() {
                                            "groq" => ai::groq::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                                            _ => ai::gemini_live::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                                        };
                                        if let Err(e) = res {
                                            let _ = ai_tx.send(AiEvent::Error(e.to_string())).await;
                                        }
                                    }));

                                    ptt_mic = Some(mic);
                                    ptt_mic_rx = Some(mic_rx);
                                    ptt_audio_tx = Some(audio_tx);
                                    ai_events_rx = Some(ai_rx);
                                    view = ScreenView::Ai { phase: AiPhase::Listening, rms: 0.0, tick: 0 };
                                    dirty = true;
                                }
                                Err(e) => {
                                    sync_wifi_power_save(&mut wifi_power_save, !power.docked);
                                    last_reply = short_error_label(&e.to_string());
                                    view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                                    error_until = Some(Instant::now() + Duration::from_secs(4));
                                    dirty = true;
                                }
                            }
                        }
                    }
                    InputEvent::TopUp => {
                        // Stop mic capture and close audio stream so Gemini replies
                        if let Some(mic) = ptt_mic.take() {
                            vibrate_ms(15);
                            ptt_mic_rx = None;
                            ptt_audio_tx = None; // drops sender -> triggers activityEnd
                            mic.stop().await;
                            view = ScreenView::Ai { phase: AiPhase::Thinking, rms: 0.0, tick: 0 };
                            dirty = true;
                        }
                    }
                    InputEvent::BottomUp => {
                        if was_off {
                            continue;
                        }
                        let now = Instant::now();
                        let pending_double = bottom_sleep_deadline.take().is_some();
                        let is_double = pending_double
                            || now.duration_since(last_bottom_tap) < Duration::from_millis(380);
                        last_bottom_tap = now;

                        if ptt_mic.is_some() || speaker.is_some() || ai_events_rx.is_some() || ai_task.is_some() {
                            if let Some(mic) = ptt_mic.take() {
                                ptt_mic_rx = None;
                                ptt_audio_tx = None;
                                mic.stop().await;
                            }
                            if let Some(spk) = speaker.take() {
                                spk.abort().await;
                            }
                            if let Some(h) = ai_task.take() {
                                h.abort();
                            }
                            ai_events_rx = None;
                            error_until = None;
                            sync_wifi_power_save(&mut wifi_power_save, !power.docked);
                            view = ScreenView::Clock(face);
                            dirty = true;
                        } else if is_double {
                            error_until = None;
                            view = match view {
                                ScreenView::Transcript { .. } => ScreenView::Clock(face),
                                _ => ScreenView::Transcript { scroll: 0 },
                            };
                            dirty = true;
                        } else if matches!(view, ScreenView::Ai { .. } | ScreenView::Transcript { .. }) {
                            error_until = None;
                            view = ScreenView::Clock(face);
                            dirty = true;
                        } else if power.docked {
                            dock_bright = !dock_bright;
                            fb.set_brightness(if dock_bright {
                                cfg.display.wrist_brightness
                            } else {
                                cfg.display.dock_brightness
                            });
                        } else {
                            bottom_sleep_deadline = Some(now + Duration::from_millis(320));
                        }
                    }
                    InputEvent::Bezel(delta) => {
                        bottom_sleep_deadline = None;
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
                            ScreenView::Shutdown => {}
                        }
                        dirty = true;
                    }
                    InputEvent::TouchDown | InputEvent::BottomDown => {
                        bottom_sleep_deadline = None;
                    }
                }
            }

            _ = async {
                match bottom_sleep_deadline {
                    Some(dl) => tokio::time::sleep_until(tokio::time::Instant::from_std(dl)).await,
                    None => std::future::pending().await,
                }
            } => {
                bottom_sleep_deadline = None;
                if !power.docked && ptt_mic.is_none() && ai_events_rx.is_none() {
                    let _ = fb.set_power(false);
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
                        turn_got_audio = true;
                        view = ScreenView::Ai { phase: AiPhase::Speaking, rms: 0.0, tick: anim_tick };
                        if speaker.is_none() {
                            match SpeakerPlayer::start(&cfg.audio.audio_ctl).await {
                                Ok(spk) => speaker = Some(spk),
                                Err(e) => eprintln!("[audio] SpeakerPlayer::start failed: {e:#}"),
                            }
                        }
                        if let Some(spk) = speaker.as_mut() {
                            if let Err(e) = spk.write_24k_mono(&pcm, volume).await {
                                eprintln!("[audio] SpeakerPlayer write failed: {e:#}");
                                speaker = None;
                            }
                        }
                        dirty = true;
                    }
                    AiEvent::TranscriptDelta(delta) => {
                        last_reply.push_str(&delta);
                        dirty = true;
                    }
                    AiEvent::TurnComplete => {
                        if let Some(spk) = speaker.take() {
                            spk.finish().await;
                        }
                        ai_events_rx = None;
                        ai_task = None;
                        sync_wifi_power_save(&mut wifi_power_save, !power.docked);
                        if !last_reply.is_empty() {
                            view = ScreenView::Transcript { scroll: 0 };
                        } else if !turn_got_audio {
                            view = ScreenView::Clock(face);
                            transient_banner = Some((
                                "HOLD TO TALK".to_string(),
                                Instant::now() + Duration::from_secs(3),
                            ));
                        } else {
                            view = ScreenView::Clock(face);
                        }
                        dirty = true;
                    }
                    AiEvent::Error(err) => {
                        eprintln!("[ai] error: {err}");
                        if let Some(spk) = speaker.take() {
                            spk.abort().await;
                        }
                        ai_events_rx = None;
                        ai_task = None;
                        sync_wifi_power_save(&mut wifi_power_save, !power.docked);
                        last_reply = short_error_label(&err);
                        view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                        error_until = Some(Instant::now() + Duration::from_secs(4));
                        dirty = true;
                    }
                }
            }

            _ = power_interval.tick() => {
                let prev_dock = power.docked;
                let prev_wifi = power.wifi_up;
                let prev_bat = power.battery_pct;
                power = read_power_state();
                let ai_busy = ptt_mic.is_some() || ai_events_rx.is_some() || speaker.is_some();
                sync_wifi_power_save(&mut wifi_power_save, !power.docked && !ai_busy);

                let raw_level = battery_level(&power);
                let prev_level = batt_level;
                if raw_level < batt_level || raw_level == last_raw_level {
                    batt_level = raw_level;
                }
                last_raw_level = raw_level;
                if batt_level != prev_level {
                    eprintln!(
                        "[power] battery {prev_level:?} -> {batt_level:?} ({}%, {} mV, docked={})",
                        power.battery_pct, power.voltage_mv, power.docked
                    );
                    dirty = true;
                    if batt_level > prev_level && batt_level != BatteryLevel::Critical {
                        vibrate_ms(40);
                    }
                }

                if batt_level == BatteryLevel::Critical && shutdown_at.is_none() {
                    if let Some(mic) = ptt_mic.take() {
                        mic.stop().await;
                    }
                    ptt_mic_rx = None;
                    ptt_audio_tx = None;
                    if let Some(spk) = speaker.take() {
                        spk.abort().await;
                    }
                    if let Some(h) = ai_task.take() {
                        h.abort();
                    }
                    ai_events_rx = None;
                    error_until = None;
                    bottom_sleep_deadline = None;
                    vibrate_ms(120);
                    let _ = fb.set_power(true);
                    fb.set_brightness(cfg.display.wrist_brightness);
                    view = ScreenView::Shutdown;
                    shutdown_at = Some(Instant::now() + Duration::from_secs(3));
                    last_activity = Instant::now();
                    dirty = true;
                    eprintln!("[power] critical battery: shutting down in 3s (dock to cancel)");
                } else if batt_level != BatteryLevel::Critical && shutdown_at.is_some() {
                    shutdown_at = None;
                    view = ScreenView::Clock(face);
                    dirty = true;
                    eprintln!("[power] shutdown cancelled ({batt_level:?})");
                }

                if power.docked != prev_dock {
                    dock_bright = false;
                    bottom_sleep_deadline = None;
                    let _ = fb.set_power(true);
                    fb.set_brightness(if power.docked {
                        cfg.display.dock_brightness
                    } else {
                        cfg.display.wrist_brightness
                    });
                    last_activity = Instant::now();
                    dirty = true;
                } else if power.wifi_up != prev_wifi || power.battery_pct != prev_bat {
                    dirty = true;
                }

                // Auto-sleep in wrist mode when idle on clock/transcript
                if !power.docked
                    && fb.is_on()
                    && ptt_mic.is_none()
                    && ai_events_rx.is_none()
                    && bottom_sleep_deadline.is_none()
                    && shutdown_at.is_none()
                    && last_activity.elapsed() >= Duration::from_secs(cfg.display.wrist_sleep_secs)
                {
                    view = ScreenView::Clock(face);
                    let _ = fb.set_power(false);
                }
            }

            _ = frame_interval.tick() => {
                let now = Instant::now();
                if error_until.is_some_and(|dl| now >= dl) {
                    error_until = None;
                    if matches!(view, ScreenView::Ai { phase: AiPhase::Error, .. }) {
                        view = ScreenView::Clock(face);
                        dirty = true;
                    }
                }
                if transient_banner.as_ref().is_some_and(|(_, dl)| now >= *dl) {
                    transient_banner = None;
                    dirty = true;
                }
                if shutdown_at.is_some_and(|dl| now >= dl) {
                    let _ = fb.set_power(false);
                    graceful_poweroff();
                }
                if !fb.is_on() {
                    continue;
                }
                let animating = matches!(
                    view,
                    ScreenView::Ai {
                        phase: AiPhase::Listening | AiPhase::Thinking | AiPhase::Speaking,
                        ..
                    }
                );
                if !animating && !dirty && last_clock_draw.elapsed() < Duration::from_secs(1) {
                    continue;
                }
                dirty = false;
                last_clock_draw = Instant::now();
                anim_tick = anim_tick.wrapping_add(1);
                if let ScreenView::Ai { tick, .. } = &mut view {
                    *tick = anim_tick;
                }
                let rot = if power.docked { cfg.display.dock_rotation } else { 0 };
                let effective_banner = transient_banner
                    .as_ref()
                    .map(|(s, _)| s.as_str())
                    .or_else(|| if batt_level >= BatteryLevel::Low { Some("LOW BATTERY") } else { None })
                    .or_else(|| if !power.wifi_up { Some("NO WI-FI") } else { None });
                let pix = renderer.render(&view, &power, &last_reply, effective_banner);
                fb.present(pix, rot);
            }
        }
    }
}

fn sync_wifi_power_save(current: &mut Option<bool>, want_enable: bool) {
    if *current != Some(want_enable) {
        *current = Some(want_enable);
        tokio::spawn(async move {
            set_wifi_power_save(want_enable).await;
        });
    }
}

fn short_error_label(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("timed out") {
        "API TIMEOUT (20S)".to_string()
    } else if lower.contains("api_key") {
        "CHECK API KEY".to_string()
    } else if lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("network")
        || lower.contains("unreachable")
        || lower.contains("tls")
    {
        "NETWORK ERROR".to_string()
    } else {
        err.trim().chars().take(54).collect()
    }
}
