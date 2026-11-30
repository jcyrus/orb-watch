mod ai;
mod config;
mod hw;
mod level;
mod settings;
mod ui;
mod wifi;

use crate::ai::AiEvent;
use crate::config::{Config, DEFAULT_CONFIG_PATH};
use crate::hw::audio::{MicCapture, SpeakerPlayer};
use crate::hw::fb::Framebuffer;
use crate::hw::input::{spawn_input_watchers, InputEvent};
use crate::hw::power::{
    battery_level, graceful_poweroff, read_power_state, set_wifi_power_save, vibrate_ms,
    BatteryLevel,
};
use crate::ui::{AiPhase, ClockFace, Renderer, ScreenView};
use anyhow::Result;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut cfg = Config::load(DEFAULT_CONFIG_PATH)?;
    settings::load(&mut cfg);
    let (level_tx, mut level_rx) = mpsc::channel(1);
    let mut wake_touch=false;
    let mut shade_origin=0;
    let mut settling:Option<ui::shade::Settle>=None;
    let mut level_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>> = None;
    let mut menu = settings::Menu::default();
    let mut timer: Option<Instant> = None;
    let (mut updates, mut incoming) = mpsc::unbounded_channel();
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
    let mut shown_minute=None;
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
        if !matches!(view,ScreenView::Quick{..}){settling=None;}
        let next_frame = if dirty && fb.is_on() {
            Some(now)
        } else if !fb.is_on() {
            None
        } else {
            match view {
                ScreenView::Quick{..} if settling.is_some()=>Some(last_clock_draw+Duration::from_millis(32)),
                ScreenView::Clock(_) => {
                    let millis=chrono::Utc::now().timestamp_millis();
                    let wait=if shown_minute==Some(millis.div_euclid(60000)){60000-millis.rem_euclid(60000)}else{0};
                    Some(now+Duration::from_millis(wait as u64))
                }
                ScreenView::Ai { phase, .. } if phase != AiPhase::Error => {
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
            Some(point)=level_rx.recv(),if matches!(view,ScreenView::Level(_))=>{view=ScreenView::Level(Some(point));dirty=true;}
            _=async{level_task.as_mut().unwrap().await},if level_task.is_some()=>{
                level_task=None;view=ScreenView::Settings(["Bubble level".into(),"Sensor unavailable".into(),"Bottom to return".into()]);dirty=true;
            }
            Some(update)=incoming.recv()=>{if matches!(view,ScreenView::Settings(_)){menu.update(update);view=ScreenView::Settings(menu.lines(&cfg,timer));dirty=true;}}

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

                // Classify touch only on release so a swipe cannot also activate a row.
                let ev=match ev{
                    InputEvent::TouchDown=>{shade_origin=if let ScreenView::Quick{reveal,..}=view{reveal}else{0};wake_touch=was_off;bottom_sleep_deadline=None;continue;}
                    InputEvent::TouchMove{start,end}|InputEvent::TouchRelease{start,end}=>{
                        let released=matches!(ev,InputEvent::TouchRelease{..});
                        if wake_touch||was_off{if released{wake_touch=false;}continue}
                        let logical=|(x,y)|match if power.docked{cfg.display.dock_rotation%4}else{0}{
                            1=>(y,359-x),2=>(359-x,359-y),3=>(359-y,x),_=>(x,y)
                        };
                        let (x,y)=logical(start);let (ex,ey)=logical(end);
                        let dx=(ex-x).abs();let dy=ey-y;
                        let partial=matches!(view,ScreenView::Quick{reveal:1..=359,..});
                        let vertical=dy.abs()>dx && ((shade_origin==0 && dy>8)||(shade_origin>0 && dy < -8));
                        if matches!(view,ScreenView::Clock(_)|ScreenView::Quick{..}) && (vertical||partial){
                            let reveal=(shade_origin+dy).clamp(0,360);
                            view=ScreenView::Quick{reveal,face,brightness:if power.docked&&!dock_bright{cfg.display.dock_brightness}else{cfg.display.wrist_brightness},volume:(volume*100.).round() as u32};
                            settling=if released{Some(ui::shade::Settle::new(reveal,if shade_origin==0{dy>=56}else{dy> -56}))}else{None};
                            dirty=true;continue
                        }
                        if !released{continue}
                        if dx>24 || dy.abs()>24{continue}
                        if matches!(view,ScreenView::Quick{..}){
                            menu.close();(updates,incoming)=mpsc::unbounded_channel();
                            match ui::shade::shortcut(ex,ey){
                                Some(1)=>menu.shortcut(if power.docked&&!dock_bright{2}else{1},&cfg),
                                Some(3)=>menu.shortcut(3,&cfg),
                                Some(0)=>menu.tap(&mut cfg,&mut timer,updates.clone()),
                                Some(4)=>{},_=>continue
                            }
                            view=ScreenView::Settings(menu.lines(&cfg,timer));dirty=true;continue
                        }
                        InputEvent::TouchDown
                    }
                    InputEvent::BottomUp if matches!(view,ScreenView::Quick{..})=>{view=ScreenView::Clock(face);dirty=true;continue}
                    e=>e
                };
                if matches!(view,ScreenView::Level(_)) && matches!(ev,InputEvent::BottomUp){view=ScreenView::Settings(menu.lines(&cfg,timer));dirty=true;continue;}
                if matches!(view,ScreenView::Settings(_)) && matches!(ev,InputEvent::TouchDown) && menu.starts_level(){
                    level_task=Some(tokio::spawn(level::run(level_tx.clone())));view=ScreenView::Level(None);dirty=true;continue;
                }
                if matches!(view,ScreenView::Settings(_)){
                    let mut leave=false;
                    match ev {
                        InputEvent::Bezel(d)=>{if let Some(v)=menu.turn(d){fb.set_brightness(v);}}
                        InputEvent::TouchDown=>{menu.tap(&mut cfg,&mut timer,updates.clone());volume=cfg.audio.speaker_volume;
                            fb.set_brightness(if power.docked&&!dock_bright{cfg.display.dock_brightness}else{cfg.display.wrist_brightness});}
                        InputEvent::BottomUp=>{leave=menu.back();(updates,incoming)=mpsc::unbounded_channel();
                            fb.set_brightness(if power.docked&&!dock_bright{cfg.display.dock_brightness}else{cfg.display.wrist_brightness});}
                        InputEvent::TopDown=>{menu.close();view=ScreenView::Clock(face);}
                        _=>{}
                    }
                    if !matches!(ev,InputEvent::TopDown){
                        view=if leave{ScreenView::Clock(face)}else{ScreenView::Settings(menu.lines(&cfg,timer))};dirty=true;continue;
                    }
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
                            ScreenView::Quick{..} | ScreenView::Level(_) | ScreenView::Settings(_) | ScreenView::Shutdown => {}
                        }
                        dirty = true;
                    }
                    InputEvent::TouchDown if !was_off && matches!(view,ScreenView::Clock(_))=>{
                        menu.close();(updates,incoming)=mpsc::unbounded_channel();bottom_sleep_deadline=None;
                        view=ScreenView::Settings(menu.lines(&cfg,timer));dirty=true;
                    }
                    InputEvent::TouchMove{..} | InputEvent::TouchRelease{..} | InputEvent::TouchDown | InputEvent::BottomDown => {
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
                let prev_bat = (power.battery_pct,power.battery_known,power.charging_full);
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
                    menu.close();view = ScreenView::Shutdown;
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
                } else if (power.wifi_up != prev_wifi && matches!(view,ScreenView::Quick{..})) || ((power.battery_pct,power.battery_known,power.charging_full)!=prev_bat && (!matches!(view,ScreenView::Clock(_)) || power.docked || batt_level>=BatteryLevel::Low || prev_bat.0<=10)) {
                    dirty = true;
                }

                // Auto-sleep in wrist mode when idle on clock/transcript
                if !power.docked
                    && fb.is_on()
                    && ptt_mic.is_none()
                    && ai_events_rx.is_none()
                    && bottom_sleep_deadline.is_none()
                    && shutdown_at.is_none()
                    && !(matches!(view,ScreenView::Settings(_)) && menu.connecting())
                    && last_activity.elapsed() >= Duration::from_secs(cfg.display.wrist_sleep_secs)
                {
                    menu.close();view = ScreenView::Clock(face);
                    let _ = fb.set_power(false);
                }
            }

            _ = async {match deadline {Some(t)=>tokio::time::sleep_until(t.into()).await,None=>std::future::pending().await}} => {
                let now = Instant::now();
                if timer.is_some_and(|t|now>=t){timer=None;vibrate_ms(450);transient_banner=Some(("TIMER DONE".into(),now+Duration::from_secs(4)));if matches!(view,ScreenView::Settings(_)){view=ScreenView::Settings(menu.lines(&cfg,timer));}dirty=true;}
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
                if let (Some(animation),ScreenView::Quick{reveal,..})=(&settling,&mut view){
                    let (height,done)=animation.sample(now);*reveal=height;dirty=true;
                    if done{settling=None;if height==0{view=ScreenView::Clock(face);}}
                }
                if matches!(view,ScreenView::Clock(_)){
                    let minute=chrono::Utc::now().timestamp().div_euclid(60);
                    if !dirty && shown_minute==Some(minute){continue}
                    shown_minute=Some(minute);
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
                    ;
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
