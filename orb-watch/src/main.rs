mod ai;
mod apps;
mod config;
mod hw;
mod level;
mod settings;
mod translate;
mod ui;
mod wifi;

use crate::ai::gemini_live::TurnOptions;
use crate::ai::AiEvent;
use crate::apps::{AppId, DrawerState};
use crate::config::{Config, DEFAULT_CONFIG_PATH};
use crate::hw::audio::{MicCapture, PlaybackMode, SpeakerPlayer};
use crate::hw::fb::Framebuffer;
use crate::hw::input::{spawn_input_watchers, InputEvent};
use crate::hw::power::{
    battery_level, graceful_poweroff, read_power_state, set_wifi_power_save, vibrate_ms,
    vibrate_ui_ms, BatteryLevel, PowerState,
};
use crate::hw::switches::{
    apply_deep_idle, ble_is_enabled, deep_idle_enabled, force_gps_standby, gps_hub_enabled,
    set_ble_enabled, set_gps_hub_enabled, toggle_power_saver,
};
use crate::settings::ActionOutcome;
use crate::translate::{SilenceGate, TranslateOutput, TranslatePhase, TranslatorState};
use crate::ui::drawer::DrawerHit;
use crate::ui::settings::SettingsHit;
use crate::ui::shade::ShadeHit;
use crate::ui::translate::TranslateHit;
use crate::ui::{wrap_text_px, AiPhase, ClockFace, RenderContext, Renderer, ScreenView};
use anyhow::Result;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppOrigin {
    Clock,
    Drawer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTurnKind {
    Assistant,
    Translate,
}

const MAX_TURN_MIC_BYTES: usize = 960_000; // 30s @ 16 kHz mono S16_LE

struct TurnRuntime {
    ptt_mic: Option<MicCapture>,
    ptt_audio_tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    ptt_mic_rx: Option<mpsc::Receiver<hw::audio::MicChunk>>,
    ptt_audio_bytes: usize,
    ai_events_rx: Option<mpsc::Receiver<AiEvent>>,
    ai_task: Option<tokio::task::JoinHandle<()>>,
    speaker: Option<SpeakerPlayer>,
    speaker_done_rx: Option<oneshot::Receiver<()>>,
    playback_mode: PlaybackMode,
    active_turn: Option<ActiveTurnKind>,
    silence_gate: Option<SilenceGate>,
    turn_got_audio: bool,
    ai_turn_done: bool,
    finish_was_translate: bool,
    finish_got_audio: bool,
}

impl TurnRuntime {
    fn new() -> Self {
        Self {
            ptt_mic: None,
            ptt_audio_tx: None,
            ptt_mic_rx: None,
            ptt_audio_bytes: 0,
            ai_events_rx: None,
            ai_task: None,
            speaker: None,
            speaker_done_rx: None,
            playback_mode: PlaybackMode::default(),
            active_turn: None,
            silence_gate: None,
            turn_got_audio: false,
            ai_turn_done: false,
            finish_was_translate: false,
            finish_got_audio: false,
        }
    }

    fn is_busy(&self) -> bool {
        self.ptt_mic.is_some()
            || self.speaker.is_some()
            || self.speaker_done_rx.is_some()
            || self.ai_events_rx.is_some()
            || self.ai_task.is_some()
    }

    async fn abort_all(&mut self) {
        if let Some(mic) = self.ptt_mic.take() {
            self.ptt_mic_rx = None;
            self.ptt_audio_tx = None;
            mic.stop().await;
        } else {
            self.ptt_mic_rx = None;
            self.ptt_audio_tx = None;
        }
        self.ptt_audio_bytes = 0;
        self.speaker_done_rx = None;
        if let Some(spk) = self.speaker.take() {
            spk.abort().await;
        }
        if let Some(h) = self.ai_task.take() {
            h.abort();
        }
        self.ai_events_rx = None;
        self.active_turn = None;
        self.silence_gate = None;
        self.turn_got_audio = false;
        self.ai_turn_done = false;
        self.finish_was_translate = false;
        self.finish_got_audio = false;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cfg = Config::load(DEFAULT_CONFIG_PATH)?;
    let mut prefs = settings::load(&mut cfg);
    force_gps_standby();
    if deep_idle_enabled() {
        apply_deep_idle(true);
    }

    let mut drawer = DrawerState::default();
    let mut translator = TranslatorState::new(prefs.translate_voice);
    translator.pair_index = prefs
        .translate_pair
        .min(cfg.translator.pairs.len().saturating_sub(1));
    let mut timer_picker = settings::TimerPicker::default();
    let mut app_origin = AppOrigin::Clock;

    let (level_tx, mut level_rx) = mpsc::channel(1);
    let mut wake_touch = false;
    let mut shade_origin = 0;
    let mut quick_focus: Option<usize> = None;
    let mut settling: Option<ui::shade::Settle> = None;
    let mut level_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>> = None;
    let mut menu = settings::Menu::default();
    let mut timer: Option<Instant> = None;
    let (mut updates, mut incoming) = mpsc::unbounded_channel();
    let mut fb = Framebuffer::open("/dev/fb0")?;
    let mut renderer = Renderer::new(&cfg.display.font_path, &cfg.display.fallback_font_path);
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
    let mut shown_minute = None;
    let mut last_clock_draw = Instant::now() - Duration::from_secs(2);
    let mut last_activity = Instant::now();
    let mut last_bottom_tap = Instant::now() - Duration::from_secs(10);
    let mut bottom_sleep_deadline: Option<Instant> = None;
    let mut last_reply = String::new();
    let mut transient_banner: Option<(String, Instant)> = None;
    let mut error_until: Option<Instant> = None;
    let mut wifi_power_save: Option<bool> = None;

    let mut batt_level = BatteryLevel::Ok;
    let mut last_raw_level = BatteryLevel::Ok;
    let mut shutdown_at: Option<Instant> = None;

    let mut rt = TurnRuntime::new();
    let mut anim_tick: u32 = 0;

    fb.set_brightness(if power.docked {
        cfg.display.dock_brightness
    } else {
        cfg.display.wrist_brightness
    });
    sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);

    let mut power_interval = tokio::time::interval(Duration::from_secs(2));

    loop {
        if !matches!(view, ScreenView::Level(_)) {
            if let Some(t) = level_task.take() {
                t.abort();
                let _ = t.await;
            }
            while level_rx.try_recv().is_ok() {}
        }
        let now = Instant::now();
        if !matches!(view, ScreenView::Quick { .. }) {
            settling = None;
        }
        let next_frame = if dirty && fb.is_on() {
            Some(now)
        } else if !fb.is_on() {
            None
        } else {
            match view {
                ScreenView::Quick { .. } if settling.is_some() => {
                    Some(last_clock_draw + Duration::from_millis(32))
                }
                ScreenView::Clock(_) => {
                    let millis = chrono::Utc::now().timestamp_millis();
                    let wait = if shown_minute == Some(millis.div_euclid(60000)) {
                        60000 - millis.rem_euclid(60000)
                    } else {
                        0
                    };
                    Some(now + Duration::from_millis(wait as u64))
                }
                ScreenView::Ai { phase, .. } if phase == AiPhase::Speaking => {
                    Some(last_clock_draw + Duration::from_millis(125))
                }
                ScreenView::Ai { phase, .. } if phase != AiPhase::Error => {
                    Some(last_clock_draw + Duration::from_millis(50))
                }
                ScreenView::Translate if translator.phase == TranslatePhase::Speaking => {
                    Some(last_clock_draw + Duration::from_millis(125))
                }
                ScreenView::Translate
                    if matches!(
                        translator.phase,
                        TranslatePhase::Listening { .. } | TranslatePhase::Translating
                    ) =>
                {
                    Some(last_clock_draw + Duration::from_millis(50))
                }
                _ => None,
            }
        };
        let deadline = [
            next_frame,
            error_until,
            shutdown_at,
            transient_banner.as_ref().map(|v| v.1),
            timer,
        ]
        .into_iter()
        .flatten()
        .min();

        tokio::select! {
            Some(point) = level_rx.recv(), if matches!(view, ScreenView::Level(_)) => {
                view = ScreenView::Level(Some(point));
                dirty = true;
            }
            _ = async { level_task.as_mut().unwrap().await }, if level_task.is_some() => {
                level_task = None;
                let disabled = !gps_hub_enabled();
                view = ScreenView::Notice {
                    title: "BUBBLE LEVEL".into(),
                    body: if disabled {
                        "GPS & Sensors off".into()
                    } else {
                        "Sensor unavailable".into()
                    },
                    hint: if disabled {
                        "Enable in Settings".into()
                    } else {
                        "Bottom to return".into()
                    },
                };
                dirty = true;
            }
            Some(update) = incoming.recv() => {
                if matches!(view, ScreenView::Settings(_)) {
                    menu.update(update);
                    view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                    dirty = true;
                }
            }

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

                let logical = |(x, y): (i32, i32)| -> (i32, i32) {
                    let rot = if power.docked { cfg.display.dock_rotation % 4 } else { 0 };
                    match rot {
                        1 => (y, 359 - x),
                        2 => (359 - x, 359 - y),
                        3 => (359 - y, x),
                        _ => (x, y),
                    }
                };

                // Classify touch gestures and route taps/swipes with logical coordinates.
                let ev = match ev {
                    InputEvent::TouchDown => {
                        shade_origin = if let ScreenView::Quick { reveal, .. } = view { reveal } else { 0 };
                        wake_touch = was_off;
                        bottom_sleep_deadline = None;
                        continue;
                    }
                    InputEvent::TouchMove { start, end } | InputEvent::TouchRelease { start, end } => {
                        let released = matches!(ev, InputEvent::TouchRelease { .. });
                        if wake_touch || was_off {
                            if released {
                                wake_touch = false;
                            }
                            continue;
                        }
                        let (x, y) = logical(start);
                        let (ex, ey) = logical(end);
                        let dx = (ex - x).abs();
                        let dy = ey - y;
                        let partial = matches!(view, ScreenView::Quick { reveal: 1..=359, .. });
                        let vertical_shade = dy.abs() > dx
                            && ((shade_origin == 0 && dy > 8) || (shade_origin > 0 && dy < -8));
                        if matches!(view, ScreenView::Clock(_) | ScreenView::Quick { .. })
                            && (vertical_shade || partial)
                        {
                            let reveal = (shade_origin + dy).clamp(0, 360);
                            if shade_origin == 0 {
                                quick_focus = None;
                            }
                            view = ScreenView::Quick {
                                reveal,
                                face,
                                brightness: if power.docked && !dock_bright {
                                    cfg.display.dock_brightness
                                } else {
                                    cfg.display.wrist_brightness
                                },
                                power_saver: prefs.power_saver.is_some(),
                                focus: quick_focus,
                            };
                            settling = if released {
                                Some(ui::shade::Settle::new(
                                    reveal,
                                    if shade_origin == 0 { dy >= 56 } else { dy > -56 },
                                ))
                            } else {
                                None
                            };
                            dirty = true;
                            continue;
                        }
                        if !released {
                            continue;
                        }

                        // Vertical swipe scroll inside Settings
                        if matches!(view, ScreenView::Settings(_)) && dy.abs() > 28 && dy.abs() > dx {
                            let dir = if dy < 0 { 1 } else { -1 };
                            if let Some(v) = menu.turn(dir) {
                                fb.set_brightness(v);
                            }
                            view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                            dirty = true;
                            continue;
                        }

                        // Swipe up on Clock -> App Drawer
                        if matches!(view, ScreenView::Clock(_)) && dy < -40 && dy.abs() > dx {
                            bottom_sleep_deadline = None;
                            view = ScreenView::Drawer { selected: drawer.selected };
                            dirty = true;
                            continue;
                        }
                        // Swipe down on Drawer -> Clock
                        if matches!(view, ScreenView::Drawer { .. }) && dy > 40 && dy.abs() > dx {
                            view = ScreenView::Clock(face);
                            dirty = true;
                            continue;
                        }

                        if dx > 24 || dy.abs() > 24 {
                            continue;
                        }

                        // Tap handling for screen-specific hit targets
                        if matches!(view, ScreenView::Quick { .. }) {
                            if let Some(hit) = ui::shade::hit_test(ex, ey) {
                                match hit {
                                    ShadeHit::Wifi => {
                                        let target = !wifi::is_enabled();
                                        let _ = wifi::set_enabled(target);
                                        power = read_power_state();
                                        vibrate_ui_ms(18, prefs.haptics_enabled);
                                        quick_focus = Some(0);
                                        view = quick_view(&cfg, &power, &prefs, dock_bright, face, quick_focus);
                                    }
                                    ShadeHit::Bluetooth => {
                                        let target = !ble_is_enabled();
                                        let _ = set_ble_enabled(target);
                                        power = read_power_state();
                                        vibrate_ui_ms(18, prefs.haptics_enabled);
                                        quick_focus = Some(1);
                                        view = quick_view(&cfg, &power, &prefs, dock_bright, face, quick_focus);
                                    }
                                    ShadeHit::GpsHub => {
                                        let target = !gps_hub_enabled();
                                        let _ = set_gps_hub_enabled(target);
                                        power = read_power_state();
                                        vibrate_ui_ms(18, prefs.haptics_enabled);
                                        quick_focus = Some(2);
                                        view = quick_view(&cfg, &power, &prefs, dock_bright, face, quick_focus);
                                    }
                                    ShadeHit::PowerSaver => {
                                        let target = prefs.power_saver.is_none();
                                        toggle_power_saver(target, &mut cfg, &mut prefs.power_saver);
                                        settings::save_prefs(&cfg, &prefs);
                                        fb.set_brightness(if power.docked && !dock_bright {
                                            cfg.display.dock_brightness
                                        } else {
                                            cfg.display.wrist_brightness
                                        });
                                        power = read_power_state();
                                        vibrate_ui_ms(22, prefs.haptics_enabled);
                                        quick_focus = Some(3);
                                        view = quick_view(&cfg, &power, &prefs, dock_bright, face, quick_focus);
                                    }
                                    ShadeHit::Brightness => {
                                        menu.close();
                                        (updates, incoming) = mpsc::unbounded_channel();
                                        app_origin = AppOrigin::Clock;
                                        menu.open_brightness_shortcut(power.docked && !dock_bright, &cfg);
                                        view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                                    }
                                    ShadeHit::Settings => {
                                        menu.close();
                                        (updates, incoming) = mpsc::unbounded_channel();
                                        app_origin = AppOrigin::Clock;
                                        view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                                    }
                                }
                                dirty = true;
                            }
                            continue;
                        }

                        if matches!(view, ScreenView::Settings(_)) {
                            let outcome = if menu.is_list() {
                                match ui::settings::hit_test(ex, ey) {
                                    Some(SettingsHit::PrevRow) => {
                                        menu.turn(-1);
                                        ActionOutcome::None
                                    }
                                    Some(SettingsHit::NextRow) => {
                                        menu.turn(1);
                                        ActionOutcome::None
                                    }
                                    Some(SettingsHit::Center) => {
                                        menu.tap(&mut cfg, &mut prefs, updates.clone())
                                    }
                                    None => ActionOutcome::None,
                                }
                            } else {
                                menu.tap(&mut cfg, &mut prefs, updates.clone())
                            };
                            match outcome {
                                ActionOutcome::PowerOff => {
                                    let _ = fb.set_power(false);
                                    graceful_poweroff();
                                }
                                ActionOutcome::Toggled => {
                                    vibrate_ui_ms(18, prefs.haptics_enabled);
                                    power = read_power_state();
                                    fb.set_brightness(if power.docked && !dock_bright {
                                        cfg.display.dock_brightness
                                    } else {
                                        cfg.display.wrist_brightness
                                    });
                                }
                                ActionOutcome::Saved => {
                                    vibrate_ui_ms(15, prefs.haptics_enabled);
                                    volume = cfg.audio.speaker_volume;
                                    fb.set_brightness(if power.docked && !dock_bright {
                                        cfg.display.dock_brightness
                                    } else {
                                        cfg.display.wrist_brightness
                                    });
                                }
                                ActionOutcome::Closed => {
                                    vibrate_ui_ms(15, prefs.haptics_enabled);
                                    volume = cfg.audio.speaker_volume;
                                    fb.set_brightness(if power.docked && !dock_bright {
                                        cfg.display.dock_brightness
                                    } else {
                                        cfg.display.wrist_brightness
                                    });
                                    view = return_view(app_origin, face, &drawer);
                                    dirty = true;
                                    continue;
                                }
                                ActionOutcome::None => {
                                    volume = cfg.audio.speaker_volume;
                                }
                            }
                            view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                            dirty = true;
                            continue;
                        }

                        if matches!(view, ScreenView::Notice { .. }) {
                            view = return_view(app_origin, face, &drawer);
                            dirty = true;
                            continue;
                        }

                        if matches!(view, ScreenView::Drawer { .. }) {
                            if let Some(hit) = ui::drawer::hit_test(ex, ey, apps::ALL.len()) {
                                if let DrawerHit::App(i) = hit {
                                    drawer.select(i);
                                }
                                let app = drawer.current();
                                app_origin = AppOrigin::Drawer;
                                match app {
                                    AppId::Translate => {
                                        if !power.wifi_up && power.ble_up {
                                            ai::ble_relay::warm_ble_link();
                                        }
                                        view = ScreenView::Translate;
                                    }
                                    AppId::Assistant => {
                                        if !power.wifi_up && power.ble_up {
                                            ai::ble_relay::warm_ble_link();
                                        }
                                        view = ScreenView::Transcript { scroll: 0 };
                                    }
                                    AppId::Timer => {
                                        view = ScreenView::Timer(timer_picker.lines(timer));
                                    }
                                    AppId::Level => {
                                        if !gps_hub_enabled() {
                                            view = ScreenView::Notice {
                                                title: "BUBBLE LEVEL".into(),
                                                body: "GPS & Sensors off".into(),
                                                hint: "Enable in Settings".into(),
                                            };
                                        } else {
                                            level_task = Some(tokio::spawn(level::run(level_tx.clone())));
                                            view = ScreenView::Level(None);
                                        }
                                    }
                                    AppId::Settings => {
                                        menu.close();
                                        (updates, incoming) = mpsc::unbounded_channel();
                                        view = ScreenView::Settings(menu.view(&cfg, &prefs, &power));
                                    }
                                }
                                dirty = true;
                            }
                            continue;
                        }

                        if matches!(view, ScreenView::Translate) {
                            if let Some(hit) = ui::translate::hit_test(ex, ey) {
                                match hit {
                                    TranslateHit::TopPill => {
                                        if matches!(translator.phase, TranslatePhase::PickPair) {
                                            translator.phase = TranslatePhase::Idle;
                                            prefs.translate_pair = translator.pair_index;
                                            prefs.translate_voice = translator.output == TranslateOutput::Voice;
                                            settings::save_prefs(&cfg, &prefs);
                                        } else if matches!(translator.phase, TranslatePhase::Idle | TranslatePhase::Error) {
                                            error_until = None;
                                            translator.phase = TranslatePhase::PickPair;
                                        }
                                    }
                                    TranslateHit::BottomPill => {
                                        if matches!(translator.phase, TranslatePhase::Idle | TranslatePhase::Error) {
                                            error_until = None;
                                            translator.toggle_output();
                                            translator.phase = TranslatePhase::Idle;
                                            prefs.translate_pair = translator.pair_index;
                                            prefs.translate_voice = translator.output == TranslateOutput::Voice;
                                            settings::save_prefs(&cfg, &prefs);
                                        }
                                    }
                                    TranslateHit::Center => {
                                        match translator.phase {
                                            TranslatePhase::Listening { tap_mode: true } => {
                                                let expect_voice = translator.output == TranslateOutput::Voice;
                                                stop_mic_for_reply(
                                                    &mut rt,
                                                    &mut translator,
                                                    &mut view,
                                                    &cfg.audio.audio_ctl,
                                                    expect_voice,
                                                    prefs.haptics_enabled,
                                                )
                                                .await;
                                            }
                                            TranslatePhase::PickPair => {
                                                translator.phase = TranslatePhase::Idle;
                                                prefs.translate_pair = translator.pair_index;
                                                prefs.translate_voice = translator.output == TranslateOutput::Voice;
                                                settings::save_prefs(&cfg, &prefs);
                                            }
                                            TranslatePhase::Idle | TranslatePhase::Error => {
                                                start_translate_turn(
                                                    &cfg,
                                                    &power,
                                                    batt_level,
                                                    true,
                                                    prefs.haptics_enabled,
                                                    &mut translator,
                                                    &mut rt,
                                                    &mut fb,
                                                    &mut wifi_power_save,
                                                    &mut error_until,
                                                )
                                                .await;
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                dirty = true;
                            }
                            continue;
                        }

                        InputEvent::TouchDown
                    }
                    InputEvent::BottomUp if matches!(view, ScreenView::Quick { .. }) => {
                        view = ScreenView::Clock(face);
                        dirty = true;
                        continue;
                    }
                    e => e,
                };

                // Bubble Level & Notice
                if matches!(view, ScreenView::Level(_) | ScreenView::Notice { .. })
                    && matches!(ev, InputEvent::BottomUp)
                {
                    view = return_view(app_origin, face, &drawer);
                    dirty = true;
                    continue;
                }

                // Standalone Timer app
                if matches!(view, ScreenView::Timer(_)) {
                    match ev {
                        InputEvent::Bezel(d) => {
                            timer_picker.turn(d);
                            view = ScreenView::Timer(timer_picker.lines(timer));
                            dirty = true;
                        }
                        InputEvent::TouchDown => {
                            timer_picker.tap(&mut timer);
                            view = ScreenView::Timer(timer_picker.lines(timer));
                            dirty = true;
                        }
                        InputEvent::BottomUp => {
                            view = return_view(app_origin, face, &drawer);
                            dirty = true;
                        }
                        InputEvent::TopDown => {
                            // Global hardware PTT shortcut for AI Assistant
                            start_assistant_turn(
                                &cfg,
                                &power,
                                batt_level,
                                prefs.haptics_enabled,
                                &mut rt,
                                &mut last_reply,
                                &mut view,
                                &mut fb,
                                &mut wifi_power_save,
                                &mut error_until,
                                &mut transient_banner,
                                &mut bottom_sleep_deadline,
                            )
                            .await;
                            dirty = true;
                        }
                        _ => {}
                    }
                    continue;
                }

                // Settings
                if matches!(view, ScreenView::Settings(_)) {
                    let mut leave = false;
                    match ev {
                        InputEvent::Bezel(d) => {
                            if let Some(v) = menu.turn(d) {
                                fb.set_brightness(v);
                            }
                        }
                        InputEvent::TouchDown => {
                            match menu.tap(&mut cfg, &mut prefs, updates.clone()) {
                                ActionOutcome::PowerOff => {
                                    let _ = fb.set_power(false);
                                    graceful_poweroff();
                                }
                                ActionOutcome::Toggled => {
                                    vibrate_ui_ms(18, prefs.haptics_enabled);
                                    power = read_power_state();
                                }
                                ActionOutcome::Saved => {
                                    vibrate_ui_ms(15, prefs.haptics_enabled);
                                }
                                ActionOutcome::Closed => {
                                    vibrate_ui_ms(15, prefs.haptics_enabled);
                                    leave = true;
                                }
                                ActionOutcome::None => {}
                            }
                            volume = cfg.audio.speaker_volume;
                            fb.set_brightness(if power.docked && !dock_bright {
                                cfg.display.dock_brightness
                            } else {
                                cfg.display.wrist_brightness
                            });
                        }
                        InputEvent::BottomUp => {
                            leave = menu.back();
                            (updates, incoming) = mpsc::unbounded_channel();
                            fb.set_brightness(if power.docked && !dock_bright {
                                cfg.display.dock_brightness
                            } else {
                                cfg.display.wrist_brightness
                            });
                        }
                        InputEvent::TopDown => {
                            menu.close();
                            start_assistant_turn(
                                &cfg,
                                &power,
                                batt_level,
                                prefs.haptics_enabled,
                                &mut rt,
                                &mut last_reply,
                                &mut view,
                                &mut fb,
                                &mut wifi_power_save,
                                &mut error_until,
                                &mut transient_banner,
                                &mut bottom_sleep_deadline,
                            )
                            .await;
                            dirty = true;
                            continue;
                        }
                        _ => {}
                    }
                    view = if leave {
                        return_view(app_origin, face, &drawer)
                    } else {
                        ScreenView::Settings(menu.view(&cfg, &prefs, &power))
                    };
                    dirty = true;
                    continue;
                }

                // General screens: Clock, Drawer, Translate, Ai, Transcript
                match ev {
                    InputEvent::TopDown => {
                        if matches!(view, ScreenView::Translate) {
                            start_translate_turn(
                                &cfg,
                                &power,
                                batt_level,
                                false,
                                prefs.haptics_enabled,
                                &mut translator,
                                &mut rt,
                                &mut fb,
                                &mut wifi_power_save,
                                &mut error_until,
                            )
                            .await;
                        } else {
                            start_assistant_turn(
                                &cfg,
                                &power,
                                batt_level,
                                prefs.haptics_enabled,
                                &mut rt,
                                &mut last_reply,
                                &mut view,
                                &mut fb,
                                &mut wifi_power_save,
                                &mut error_until,
                                &mut transient_banner,
                                &mut bottom_sleep_deadline,
                            )
                            .await;
                        }
                        dirty = true;
                    }
                    InputEvent::TopUp => {
                        if rt.ptt_mic.is_some() {
                            let expect_voice = rt.active_turn != Some(ActiveTurnKind::Translate)
                                || translator.output == TranslateOutput::Voice;
                            stop_mic_for_reply(
                                &mut rt,
                                &mut translator,
                                &mut view,
                                &cfg.audio.audio_ctl,
                                expect_voice,
                                prefs.haptics_enabled,
                            )
                            .await;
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

                        if matches!(view, ScreenView::Translate) {
                            if rt.is_busy() || translator.is_busy() {
                                rt.abort_all().await;
                                error_until = None;
                                sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);
                                translator.phase = TranslatePhase::Idle;
                            } else if matches!(translator.phase, TranslatePhase::PickPair) {
                                translator.phase = TranslatePhase::Idle;
                            } else {
                                error_until = None;
                                view = ScreenView::Drawer { selected: drawer.selected };
                            }
                            dirty = true;
                        } else if rt.is_busy() {
                            rt.abort_all().await;
                            error_until = None;
                            sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);
                            view = ScreenView::Clock(face);
                            dirty = true;
                        } else if matches!(view, ScreenView::Drawer { .. }) {
                            view = ScreenView::Clock(face);
                            dirty = true;
                        } else if is_double {
                            error_until = None;
                            app_origin = AppOrigin::Clock;
                            view = match view {
                                ScreenView::Transcript { .. } => ScreenView::Clock(face),
                                _ => ScreenView::Transcript { scroll: 0 },
                            };
                            dirty = true;
                        } else if matches!(view, ScreenView::Ai { .. } | ScreenView::Transcript { .. }) {
                            error_until = None;
                            view = return_view(app_origin, face, &drawer);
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
                            ScreenView::Drawer { selected } => {
                                drawer.turn(delta);
                                *selected = drawer.selected;
                            }
                            ScreenView::Translate => match translator.phase {
                                TranslatePhase::PickPair => {
                                    translator.cycle_pair(delta, cfg.translator.pairs.len());
                                    prefs.translate_pair = translator.pair_index;
                                    prefs.translate_voice = translator.output == TranslateOutput::Voice;
                                    settings::save_prefs(&cfg, &prefs);
                                }
                                TranslatePhase::Idle if translator.last_text.is_empty() => {
                                    translator.cycle_pair(delta, cfg.translator.pairs.len());
                                    prefs.translate_pair = translator.pair_index;
                                    prefs.translate_voice = translator.output == TranslateOutput::Voice;
                                    settings::save_prefs(&cfg, &prefs);
                                }
                                TranslatePhase::Speaking => {
                                    volume = (volume + if delta > 0 { 0.1 } else { -0.1 }).clamp(0.2, 1.5);
                                }
                                TranslatePhase::Idle => {
                                    let total = wrap_text_px(
                                        renderer.fonts(),
                                        &translator.last_text,
                                        22.0,
                                        248.0,
                                    )
                                    .len();
                                    let max_scroll = total.saturating_sub(5) as i32;
                                    translator.scroll = (translator.scroll + if delta > 0 { 1 } else { -1 })
                                        .clamp(0, max_scroll);
                                }
                                _ => {}
                            },
                            ScreenView::Transcript { scroll } => {
                                *scroll = (*scroll + if delta > 0 { 1 } else { -1 }).max(0);
                            }
                            ScreenView::Ai { .. } => {
                                volume = (volume + if delta > 0 { 0.1 } else { -0.1 }).clamp(0.2, 1.5);
                            }
                            ScreenView::Quick { focus, .. } => {
                                let count = ui::shade::FOCUS_ORDER.len() as i32;
                                let cur = focus.map(|i| i as i32).unwrap_or(-1);
                                let next = if cur < 0 {
                                    if delta > 0 { 0 } else { count - 1 }
                                } else {
                                    (cur + delta.signum()).rem_euclid(count)
                                } as usize;
                                quick_focus = Some(next);
                                *focus = quick_focus;
                            }
                            ScreenView::Level(_)
                            | ScreenView::Notice { .. }
                            | ScreenView::Settings(_)
                            | ScreenView::Timer(_)
                            | ScreenView::Shutdown => {}
                        }
                        dirty = true;
                    }
                    InputEvent::TouchDown if !was_off && matches!(view, ScreenView::Clock(_)) => {
                        bottom_sleep_deadline = None;
                        view = ScreenView::Drawer { selected: drawer.selected };
                        dirty = true;
                    }
                    InputEvent::TouchMove { .. }
                    | InputEvent::TouchRelease { .. }
                    | InputEvent::TouchDown
                    | InputEvent::BottomDown => {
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
                if !power.docked && !rt.is_busy() {
                    let _ = fb.set_power(false);
                }
            }

            // Forward live mic audio chunks to the active AI / Translator task
            Some(chunk) = async {
                match rt.ptt_mic_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                match rt.active_turn {
                    Some(ActiveTurnKind::Translate) => {
                        translator.rms = chunk.rms;
                        if let Some(gate) = rt.silence_gate.as_mut() {
                            for pcm in gate.push(chunk.pcm_16k_mono, chunk.rms) {
                                if rt.ptt_audio_bytes + pcm.len() <= MAX_TURN_MIC_BYTES {
                                    rt.ptt_audio_bytes += pcm.len();
                                    if let Some(tx) = rt.ptt_audio_tx.as_ref() {
                                        let _ = tx.send(pcm);
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        if let ScreenView::Ai { rms, .. } = &mut view {
                            *rms = chunk.rms;
                        }
                        if rt.ptt_audio_bytes + chunk.pcm_16k_mono.len() <= MAX_TURN_MIC_BYTES {
                            rt.ptt_audio_bytes += chunk.pcm_16k_mono.len();
                            if let Some(tx) = rt.ptt_audio_tx.as_ref() {
                                let _ = tx.send(chunk.pcm_16k_mono);
                            }
                        }
                    }
                }
            }

            // Handle streaming AI / Translator replies (audio + transcript)
            Some(ai_ev) = async {
                match rt.ai_events_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                last_activity = Instant::now();
                let is_translate = rt.active_turn == Some(ActiveTurnKind::Translate);
                match ai_ev {
                    AiEvent::AudioOut24k(pcm) => {
                        rt.turn_got_audio = true;
                        if is_translate {
                            translator.phase = TranslatePhase::Speaking;
                        } else {
                            view = ScreenView::Ai { phase: AiPhase::Speaking, rms: 0.0, tick: anim_tick };
                        }
                        if rt.speaker.is_none() {
                            let (spk, done_rx) =
                                SpeakerPlayer::start_async(cfg.audio.audio_ctl.clone(), rt.playback_mode);
                            rt.speaker = Some(spk);
                            rt.speaker_done_rx = Some(done_rx);
                        }
                        if let Some(spk) = rt.speaker.as_ref() {
                            if !spk.push_24k_mono(pcm, volume) {
                                rt.speaker = None;
                                rt.speaker_done_rx = None;
                            }
                        }
                        dirty = true;
                    }
                    AiEvent::TranscriptDelta(delta) => {
                        if is_translate {
                            translator.last_text.push_str(&delta);
                        } else {
                            last_reply.push_str(&delta);
                        }
                        dirty = true;
                    }
                    AiEvent::TurnComplete => {
                        let got_audio = rt.turn_got_audio;
                        rt.ai_events_rx = None;
                        rt.ai_task = None;
                        rt.active_turn = None;
                        rt.silence_gate = None;
                        rt.turn_got_audio = false;

                        if got_audio && rt.speaker.is_some() {
                            if let Some(spk) = rt.speaker.as_ref() {
                                spk.finish();
                            }
                            rt.ai_turn_done = true;
                            rt.finish_was_translate = is_translate;
                            rt.finish_got_audio = got_audio;
                        } else {
                            rt.speaker_done_rx = None;
                            if let Some(spk) = rt.speaker.take() {
                                spk.abort().await;
                            }
                            sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);
                            finalize_turn_ui(
                                is_translate,
                                got_audio,
                                &mut translator,
                                &last_reply,
                                &mut view,
                                face,
                                &mut transient_banner,
                            );
                        }
                        dirty = true;
                    }
                    AiEvent::Error(err) => {
                        eprintln!("[ai] error: {err}");
                        rt.speaker_done_rx = None;
                        if let Some(spk) = rt.speaker.take() {
                            spk.abort().await;
                        }
                        rt.ai_events_rx = None;
                        rt.ai_task = None;
                        rt.active_turn = None;
                        rt.silence_gate = None;
                        rt.turn_got_audio = false;
                        rt.ai_turn_done = false;
                        sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);

                        if is_translate {
                            translator.error = short_error_label(&err);
                            translator.phase = TranslatePhase::Error;
                            error_until = Some(Instant::now() + Duration::from_secs(3));
                        } else {
                            last_reply = short_error_label(&err);
                            view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
                            error_until = Some(Instant::now() + Duration::from_secs(4));
                        }
                        dirty = true;
                    }
                }
            }

            _ = async {
                match rt.speaker_done_rx.as_mut() {
                    Some(rx) => {
                        let _ = rx.await;
                    }
                    None => std::future::pending::<()>().await,
                }
            }, if rt.ai_turn_done => {
                rt.speaker_done_rx = None;
                rt.speaker = None;
                rt.ai_turn_done = false;
                let was_translate = rt.finish_was_translate;
                let got_audio = rt.finish_got_audio;
                rt.finish_was_translate = false;
                rt.finish_got_audio = false;
                sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked);
                finalize_turn_ui(
                    was_translate,
                    got_audio,
                    &mut translator,
                    &last_reply,
                    &mut view,
                    face,
                    &mut transient_banner,
                );
                dirty = true;
            }

            _ = power_interval.tick() => {
                let prev_dock = power.docked;
                let prev_wifi = power.wifi_up;
                let prev_ble = power.ble_up;
                let prev_bat = (power.battery_pct, power.battery_known, power.charging_full);
                power = read_power_state();
                let ai_busy = rt.is_busy();
                sync_wifi_power_save(&mut wifi_power_save, power.wifi_up, !power.docked && !ai_busy);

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
                    rt.abort_all().await;
                    error_until = None;
                    bottom_sleep_deadline = None;
                    vibrate_ms(120);
                    let _ = fb.set_power(true);
                    fb.set_brightness(cfg.display.wrist_brightness);
                    menu.close();
                    translator.phase = TranslatePhase::Idle;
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
                } else if ((power.wifi_up != prev_wifi || power.ble_up != prev_ble)
                    && matches!(view, ScreenView::Quick { .. } | ScreenView::Clock(_)))
                    || ((power.battery_pct, power.battery_known, power.charging_full) != prev_bat
                        && (!matches!(view, ScreenView::Clock(_))
                            || power.docked
                            || batt_level >= BatteryLevel::Low
                            || prev_bat.0 <= 10))
                {
                    dirty = true;
                }

                // Auto-sleep in wrist mode when idle
                if !power.docked
                    && fb.is_on()
                    && !rt.is_busy()
                    && bottom_sleep_deadline.is_none()
                    && shutdown_at.is_none()
                    && !(matches!(view, ScreenView::Settings(_)) && menu.connecting())
                    && last_activity.elapsed() >= Duration::from_secs(cfg.display.wrist_sleep_secs)
                {
                    menu.close();
                    translator.phase = TranslatePhase::Idle;
                    view = ScreenView::Clock(face);
                    let _ = fb.set_power(false);
                }
            }

            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t.into()).await,
                    None => std::future::pending().await,
                }
            } => {
                let now = Instant::now();
                if timer.is_some_and(|t| now >= t) {
                    timer = None;
                    vibrate_ms(450);
                    transient_banner = Some(("TIMER DONE".into(), now + Duration::from_secs(4)));
                    if matches!(view, ScreenView::Timer(_)) {
                        view = ScreenView::Timer(timer_picker.lines(timer));
                    }
                    dirty = true;
                }
                if error_until.is_some_and(|dl| now >= dl) {
                    error_until = None;
                    if matches!(view, ScreenView::Ai { phase: AiPhase::Error, .. }) {
                        view = ScreenView::Clock(face);
                        dirty = true;
                    } else if matches!(view, ScreenView::Translate)
                        && matches!(translator.phase, TranslatePhase::Error)
                    {
                        translator.phase = TranslatePhase::Idle;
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
                if let (Some(animation), ScreenView::Quick { reveal, .. }) = (&settling, &mut view) {
                    let (height, done) = animation.sample(now);
                    *reveal = height;
                    dirty = true;
                    if done {
                        settling = None;
                        if height == 0 {
                            view = ScreenView::Clock(face);
                        }
                    }
                }
                if matches!(view, ScreenView::Clock(_)) {
                    let minute = chrono::Utc::now().timestamp().div_euclid(60);
                    if !dirty && shown_minute == Some(minute) {
                        continue;
                    }
                    shown_minute = Some(minute);
                }
                dirty = false;
                last_clock_draw = Instant::now();
                anim_tick = anim_tick.wrapping_add(1);
                if let ScreenView::Ai { tick, .. } = &mut view {
                    *tick = anim_tick;
                }
                if matches!(view, ScreenView::Translate) {
                    translator.tick = anim_tick;
                }
                let rot = if power.docked { cfg.display.dock_rotation } else { 0 };
                let effective_banner = transient_banner
                    .as_ref()
                    .map(|(s, _)| s.as_str())
                    .or_else(|| if batt_level >= BatteryLevel::Low { Some("LOW BATTERY") } else { None });
                let active_pair = translator.pair(&cfg.translator.pairs);
                let pair_badge = active_pair.badge();
                let ctx = RenderContext {
                    power: &power,
                    power_saver: prefs.power_saver.is_some(),
                    last_reply: &last_reply,
                    status_banner: effective_banner,
                    drawer_pair_badge: &pair_badge,
                    timer,
                    translator: &translator,
                    active_pair,
                };
                let pix = renderer.render(&view, &ctx);
                fb.present(pix, rot);
            }
        }
    }
}

fn quick_view(
    cfg: &Config,
    power: &PowerState,
    prefs: &settings::RuntimePrefs,
    dock_bright: bool,
    face: ClockFace,
    focus: Option<usize>,
) -> ScreenView {
    ScreenView::Quick {
        brightness: if power.docked && !dock_bright {
            cfg.display.dock_brightness
        } else {
            cfg.display.wrist_brightness
        },
        reveal: ui::shade::HEIGHT,
        face,
        power_saver: prefs.power_saver.is_some(),
        focus,
    }
}

fn return_view(origin: AppOrigin, face: ClockFace, drawer: &DrawerState) -> ScreenView {
    match origin {
        AppOrigin::Clock => ScreenView::Clock(face),
        AppOrigin::Drawer => ScreenView::Drawer {
            selected: drawer.selected,
        },
    }
}

fn finalize_turn_ui(
    is_translate: bool,
    got_audio: bool,
    translator: &mut TranslatorState,
    last_reply: &str,
    view: &mut ScreenView,
    face: ClockFace,
    transient_banner: &mut Option<(String, Instant)>,
) {
    if is_translate {
        translator.phase = TranslatePhase::Idle;
        translator.scroll = 0;
    } else if !last_reply.is_empty() {
        *view = ScreenView::Transcript { scroll: 0 };
    } else if !got_audio {
        *view = ScreenView::Clock(face);
        *transient_banner = Some((
            "HOLD TO TALK".to_string(),
            Instant::now() + Duration::from_secs(3),
        ));
    } else {
        *view = ScreenView::Clock(face);
    }
}

fn select_playback_mode(power: &PowerState, use_ble_relay: bool) -> PlaybackMode {
    if power.wifi_up {
        PlaybackMode::Streaming {
            prebuffer_bytes: 7_200,
        }
    } else if use_ble_relay {
        PlaybackMode::Streaming {
            prebuffer_bytes: 16_800,
        }
    } else {
        PlaybackMode::CollectThenPlay {
            max_buffer_bytes: 240_000,
        }
    }
}

async fn stop_mic_for_reply(
    rt: &mut TurnRuntime,
    translator: &mut TranslatorState,
    view: &mut ScreenView,
    audio_ctl_path: &str,
    expect_voice: bool,
    haptics_enabled: bool,
) {
    if let Some(mic) = rt.ptt_mic.take() {
        vibrate_ui_ms(15, haptics_enabled);
        rt.ptt_mic_rx = None;
        rt.ptt_audio_tx = None; // drops sender -> triggers activityEnd or REST upload
        mic.stop().await;
        if expect_voice && rt.speaker.is_none() {
            let (spk, done_rx) = SpeakerPlayer::start_async(audio_ctl_path.to_string(), rt.playback_mode);
            rt.speaker = Some(spk);
            rt.speaker_done_rx = Some(done_rx);
        }
        if rt.active_turn == Some(ActiveTurnKind::Translate) {
            translator.phase = TranslatePhase::Translating;
        } else {
            *view = ScreenView::Ai {
                phase: AiPhase::Thinking,
                rms: 0.0,
                tick: 0,
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_assistant_turn(
    cfg: &Config,
    power: &PowerState,
    batt_level: BatteryLevel,
    haptics_enabled: bool,
    rt: &mut TurnRuntime,
    last_reply: &mut String,
    view: &mut ScreenView,
    fb: &mut Framebuffer,
    wifi_power_save: &mut Option<bool>,
    error_until: &mut Option<Instant>,
    transient_banner: &mut Option<(String, Instant)>,
    bottom_sleep_deadline: &mut Option<Instant>,
) {
    *bottom_sleep_deadline = None;
    *error_until = None;
    *transient_banner = None;
    if rt.ptt_mic.is_some() {
        return;
    }
    rt.abort_all().await;

    if !power.net_up() {
        vibrate_ui_ms(60, haptics_enabled);
        fb.set_brightness(cfg.display.wrist_brightness);
        *last_reply = "OFFLINE (NO WI-FI/BT)".to_string();
        *view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
        *error_until = Some(Instant::now() + Duration::from_secs(3));
        return;
    }

    if batt_level >= BatteryLevel::NoAi {
        vibrate_ui_ms(60, haptics_enabled);
        fb.set_brightness(cfg.display.wrist_brightness);
        *last_reply = "LOW BATTERY, CHARGE TO TALK".to_string();
        *view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
        *error_until = Some(Instant::now() + Duration::from_secs(3));
        return;
    }

    if !power.wifi_up && power.ble_up {
        ai::ble_relay::warm_ble_link();
    }

    vibrate_ui_ms(25, haptics_enabled);
    last_reply.clear();
    rt.turn_got_audio = false;
    rt.ptt_audio_bytes = 0;
    fb.set_brightness(cfg.display.wrist_brightness);
    sync_wifi_power_save(wifi_power_save, power.wifi_up, false);

    let use_ble_relay =
        !power.wifi_up && power.ble_up && power.ble_l2cap_open && ai::ble_relay::relay_available();
    rt.playback_mode = select_playback_mode(power, use_ble_relay);

    match MicCapture::start(&cfg.audio.audio_ctl).await {
        Ok((mic, mic_rx)) => {
            let (audio_tx, audio_rx) = mpsc::unbounded_channel();
            let (ai_tx, ai_rx) = mpsc::channel(32);
            let ai_cfg = cfg.ai.clone();

            rt.ai_task = Some(tokio::spawn(async move {
                let res = match ai_cfg.provider.as_str() {
                    "groq" => ai::groq::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                    _ if use_ble_relay => {
                        ai::ble_relay::run_relay_live_turn(
                            &ai_cfg,
                            &TurnOptions::default(),
                            audio_rx,
                            ai_tx.clone(),
                        )
                        .await
                    }
                    _ => ai::gemini_live::run_ptt_turn(&ai_cfg, audio_rx, ai_tx.clone()).await,
                };
                if let Err(e) = res {
                    let _ = ai_tx.send(AiEvent::Error(e.to_string())).await;
                }
            }));

            rt.ptt_mic = Some(mic);
            rt.ptt_mic_rx = Some(mic_rx);
            rt.ptt_audio_tx = Some(audio_tx);
            rt.ai_events_rx = Some(ai_rx);
            rt.active_turn = Some(ActiveTurnKind::Assistant);
            rt.silence_gate = None;
            *view = ScreenView::Ai { phase: AiPhase::Listening, rms: 0.0, tick: 0 };
        }
        Err(e) => {
            sync_wifi_power_save(wifi_power_save, power.wifi_up, !power.docked);
            *last_reply = short_error_label(&e.to_string());
            *view = ScreenView::Ai { phase: AiPhase::Error, rms: 0.0, tick: 0 };
            *error_until = Some(Instant::now() + Duration::from_secs(4));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn start_translate_turn(
    cfg: &Config,
    power: &PowerState,
    batt_level: BatteryLevel,
    tap_mode: bool,
    haptics_enabled: bool,
    translator: &mut TranslatorState,
    rt: &mut TurnRuntime,
    fb: &mut Framebuffer,
    wifi_power_save: &mut Option<bool>,
    error_until: &mut Option<Instant>,
) {
    *error_until = None;
    if rt.ptt_mic.is_some() {
        return;
    }
    rt.abort_all().await;

    if !power.net_up() {
        vibrate_ui_ms(60, haptics_enabled);
        fb.set_brightness(cfg.display.wrist_brightness);
        translator.error = "OFFLINE (NO WI-FI/BT)".to_string();
        translator.phase = TranslatePhase::Error;
        *error_until = Some(Instant::now() + Duration::from_secs(3));
        return;
    }

    if batt_level >= BatteryLevel::NoAi {
        vibrate_ui_ms(60, haptics_enabled);
        fb.set_brightness(cfg.display.wrist_brightness);
        translator.error = "LOW BATTERY, CHARGE".to_string();
        translator.phase = TranslatePhase::Error;
        *error_until = Some(Instant::now() + Duration::from_secs(3));
        return;
    }

    if !power.wifi_up && power.ble_up {
        ai::ble_relay::warm_ble_link();
    }

    vibrate_ui_ms(25, haptics_enabled);
    translator.last_text.clear();
    translator.scroll = 0;
    translator.error.clear();
    rt.turn_got_audio = false;
    rt.ptt_audio_bytes = 0;
    fb.set_brightness(cfg.display.wrist_brightness);
    sync_wifi_power_save(wifi_power_save, power.wifi_up, false);

    let use_ble_relay =
        !power.wifi_up && power.ble_up && power.ble_l2cap_open && ai::ble_relay::relay_available();
    rt.playback_mode = select_playback_mode(power, use_ble_relay);

    match MicCapture::start(&cfg.audio.audio_ctl).await {
        Ok((mic, mic_rx)) => {
            let (audio_tx, audio_rx) = mpsc::unbounded_channel();
            let (ai_tx, ai_rx) = mpsc::channel(32);
            let pair = translator.pair(&cfg.translator.pairs).clone();
            let output = translator.output;
            let ai_cfg = cfg.ai.clone();
            let trans_cfg = cfg.translator.clone();

            rt.ai_task = Some(tokio::spawn(async move {
                let res = match output {
                    TranslateOutput::Voice => {
                        let opts = TurnOptions {
                            system_prompt: Some(translate::voice_prompt(&pair)),
                            temperature: trans_cfg.live_temperature,
                        };
                        if use_ble_relay {
                            ai::ble_relay::run_relay_live_turn(
                                &ai_cfg,
                                &opts,
                                audio_rx,
                                ai_tx.clone(),
                            )
                            .await
                        } else {
                            ai::gemini_live::run_ptt_turn_with_options(
                                &ai_cfg,
                                &opts,
                                audio_rx,
                                ai_tx.clone(),
                            )
                            .await
                        }
                    }
                    TranslateOutput::Text => {
                        let prompt = translate::text_prompt(&pair);
                        if use_ble_relay {
                            ai::ble_relay::run_relay_rest_text_turn(
                                &ai_cfg.api_key,
                                &trans_cfg.text_model,
                                &prompt,
                                trans_cfg.temperature,
                                audio_rx,
                                ai_tx.clone(),
                            )
                            .await
                        } else {
                            ai::gemini_rest::run_audio_to_text_turn(
                                &ai_cfg.api_key,
                                &trans_cfg.text_model,
                                &prompt,
                                trans_cfg.temperature,
                                audio_rx,
                                ai_tx.clone(),
                            )
                            .await
                        }
                    }
                };
                if let Err(e) = res {
                    let _ = ai_tx.send(AiEvent::Error(e.to_string())).await;
                }
            }));

            rt.ptt_mic = Some(mic);
            rt.ptt_mic_rx = Some(mic_rx);
            rt.ptt_audio_tx = Some(audio_tx);
            rt.ai_events_rx = Some(ai_rx);
            rt.active_turn = Some(ActiveTurnKind::Translate);
            rt.silence_gate = Some(SilenceGate::new(cfg.translator.silence_rms_threshold));
            translator.phase = TranslatePhase::Listening { tap_mode };
        }
        Err(e) => {
            sync_wifi_power_save(wifi_power_save, power.wifi_up, !power.docked);
            translator.error = short_error_label(&e.to_string());
            translator.phase = TranslatePhase::Error;
            *error_until = Some(Instant::now() + Duration::from_secs(3));
        }
    }
}

fn sync_wifi_power_save(current: &mut Option<bool>, wifi_up: bool, want_enable: bool) {
    if !wifi_up {
        *current = None;
        return;
    }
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
