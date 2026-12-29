use crate::{
    config::Config,
    hw::{
        power::PowerState,
        switches::{
            apply_aod_hlpm, ble_is_enabled, ble_status_label, deep_idle_enabled, dropbear_running,
            gps_hub_enabled, gps_status_label, nfc_enabled, nfc_status_label, set_ble_enabled,
            set_deep_idle_enabled, set_gps_hub_enabled, set_nfc_enabled, set_suspend_ram_enabled,
            ssh_always_on, suspend_ram_enabled, toggle_power_saver, wlan_ip_label,
            PowerSaverSnapshot,
        },
    },
    wifi::{self, Network},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const PREF: &str = "/etc/orb-watch.preferences";
const SLEEP_CHOICES: [u64; 4] = [5, 10, 15, 30];

const TEAL: (u8, u8, u8) = (116, 197, 178);
const SKY: (u8, u8, u8) = (96, 175, 255);
const AMBER: (u8, u8, u8) = (246, 193, 111);

fn default_true() -> bool {
    true
}

fn default_sleep_secs() -> u64 {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedPrefs {
    pub wrist: u32,
    pub dock: u32,
    pub vol: u32,
    #[serde(default)]
    pub translate_pair: usize,
    #[serde(default = "default_true")]
    pub translate_voice: bool,
    #[serde(default = "default_sleep_secs")]
    pub wrist_sleep_secs: u64,
    #[serde(default = "default_true")]
    pub haptics_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_idle_enabled: bool,
    #[serde(default)]
    pub aod_enabled: bool,
    #[serde(default)]
    pub aod_hlpm: bool,
    #[serde(default)]
    pub power_saver: Option<PowerSaverSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePrefs {
    pub translate_pair: usize,
    pub translate_voice: bool,
    pub haptics_enabled: bool,
    pub auto_idle_enabled: bool,
    pub aod_enabled: bool,
    pub aod_hlpm: bool,
    pub power_saver: Option<PowerSaverSnapshot>,
}

impl RuntimePrefs {
    pub fn from_config(c: &Config, translate_pair: usize, translate_voice: bool) -> Self {
        Self {
            translate_pair,
            translate_voice,
            haptics_enabled: true,
            auto_idle_enabled: c.idle.enabled,
            aod_enabled: c.display.aod_enabled,
            aod_hlpm: c.display.aod_hlpm,
            power_saver: None,
        }
    }
}

fn parse_prefs_str(raw: &str) -> Option<SavedPrefs> {
    if let Ok(p) = serde_json::from_str::<SavedPrefs>(raw) {
        return Some(p);
    }
    if let Ok([wrist, dock, vol]) = serde_json::from_str::<[u32; 3]>(raw) {
        return Some(SavedPrefs {
            wrist,
            dock,
            vol,
            translate_pair: 0,
            translate_voice: true,
            wrist_sleep_secs: 10,
            haptics_enabled: true,
            auto_idle_enabled: true,
            aod_enabled: false,
            aod_hlpm: false,
            power_saver: None,
        });
    }
    None
}

pub fn load(c: &mut Config) -> RuntimePrefs {
    let mut prefs = RuntimePrefs::from_config(c, 0, c.translator.speak_output);
    if let Ok(raw) = fs::read_to_string(PREF) {
        if let Some(p) = parse_prefs_str(&raw) {
            c.display.wrist_brightness = p.wrist.clamp(5, 255);
            c.display.dock_brightness = p.dock.clamp(5, 255);
            c.display.wrist_sleep_secs = p.wrist_sleep_secs.clamp(5, 300);
            c.audio.speaker_volume = p.vol.min(150) as f32 / 100.;
            prefs.translate_pair = p.translate_pair;
            prefs.translate_voice = p.translate_voice;
            prefs.haptics_enabled = p.haptics_enabled;
            prefs.auto_idle_enabled = p.auto_idle_enabled;
            prefs.aod_enabled = p.aod_enabled;
            prefs.aod_hlpm = p.aod_hlpm;
            prefs.power_saver = p.power_saver;
        }
    }
    prefs
}

pub fn save_prefs(c: &Config, prefs: &RuntimePrefs) -> bool {
    let payload = SavedPrefs {
        wrist: c.display.wrist_brightness,
        dock: c.display.dock_brightness,
        vol: (c.audio.speaker_volume * 100.).round() as u32,
        translate_pair: prefs.translate_pair,
        translate_voice: prefs.translate_voice,
        wrist_sleep_secs: c.display.wrist_sleep_secs,
        haptics_enabled: prefs.haptics_enabled,
        auto_idle_enabled: prefs.auto_idle_enabled,
        aod_enabled: prefs.aod_enabled,
        aod_hlpm: prefs.aod_hlpm,
        power_saver: prefs.power_saver.clone(),
    };
    let Ok(data) = serde_json::to_string(&payload) else {
        return false;
    };
    let tmp = format!("{PREF}.tmp");
    fs::write(&tmp, data)
        .and_then(|_| fs::rename(tmp, PREF))
        .is_ok()
}

/// Standalone Countdown Timer picker (moved from Settings into App Drawer).
#[derive(Debug, Clone)]
pub struct TimerPicker {
    pub minutes: i32,
}

impl Default for TimerPicker {
    fn default() -> Self {
        Self { minutes: 5 }
    }
}

impl TimerPicker {
    pub fn turn(&mut self, delta: i32) {
        self.minutes = (self.minutes + delta.signum()).clamp(1, 180);
    }

    pub fn tap(&mut self, timer: &mut Option<Instant>) {
        if timer.is_some() {
            *timer = None;
        } else {
            *timer = Some(Instant::now() + Duration::from_secs(self.minutes as u64 * 60));
        }
    }

    pub fn lines(&self, timer: Option<Instant>) -> [String; 3] {
        match timer {
            Some(dl) => {
                let left = dl.saturating_duration_since(Instant::now()).as_secs().div_ceil(60);
                [
                    "Timer".into(),
                    format!("{left} min left"),
                    "Tap to cancel".into(),
                ]
            }
            None => [
                "Timer".into(),
                format!("{} min", self.minutes),
                "Turn / tap to start".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowControl {
    Toggle { on: bool, accent: (u8, u8, u8) },
    Chevron,
    Value(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub title: String,
    pub subtitle: String,
    pub control: RowControl,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsView {
    List {
        section: String,
        items: Vec<SettingsRow>,
        selected: usize,
        hint: String,
    },
    Dial {
        title: String,
        value_label: String,
        fraction: f32,
        accent: (u8, u8, u8),
        hint: String,
    },
    Password {
        len: usize,
        char_label: String,
        hint: String,
    },
    Info {
        title: String,
        rows: Vec<(String, String)>,
        scroll: usize,
    },
    Busy {
        title: String,
        note: String,
    },
    Confirm {
        title: String,
        prompt: String,
        destructive: bool,
    },
    Message {
        title: String,
        note: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialKind {
    WristBrightness,
    DockBrightness,
    ScreenTimeout,
    Volume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoOrigin {
    Hardware,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionOutcome {
    None,
    Toggled,
    Saved,
    EnterUpdateMode,
    PowerOff,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Hardware,
    Display,
    Bluetooth,
    System,
    HardwareInfo(InfoOrigin),
    Dial { kind: DialKind, from_shade: bool },
    Networks,
    Password,
    ConfirmPowerOff,
    Busy,
    Message,
}

pub struct Menu {
    page: Page,
    home_item: usize,
    cursor: usize,
    value: i32,
    networks: Vec<Network>,
    password: String,
    chosen: Option<Network>,
    pub cancel: Arc<AtomicBool>,
    pub note: String,
    msg_title: String,
}

pub enum Update {
    List(anyhow::Result<Vec<Network>>),
    Address,
    Done(anyhow::Result<String>),
}

impl Default for Menu {
    fn default() -> Self {
        Self {
            page: Page::Home,
            home_item: 0,
            cursor: 0,
            value: 0,
            networks: vec![],
            password: String::new(),
            chosen: None,
            cancel: Default::default(),
            note: String::new(),
            msg_title: "Settings".into(),
        }
    }
}

impl Menu {
    pub fn close(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        *self = Self::default();
    }

    pub fn open_brightness_shortcut(&mut self, docked: bool, c: &Config) {
        self.close();
        let kind = if docked {
            DialKind::DockBrightness
        } else {
            DialKind::WristBrightness
        };
        self.home_item = 3;
        self.value = match kind {
            DialKind::DockBrightness => c.display.dock_brightness as i32,
            _ => c.display.wrist_brightness as i32,
        };
        self.page = Page::Dial {
            kind,
            from_shade: true,
        };
    }

    pub fn back(&mut self) -> bool {
        match self.page {
            Page::Home => true,
            Page::Hardware
            | Page::Display
            | Page::Bluetooth
            | Page::System
            | Page::Networks => {
                self.cursor = 0;
                self.page = Page::Home;
                false
            }
            Page::Busy => {
                self.cancel.store(true, Ordering::Relaxed);
                self.cancel = Arc::new(AtomicBool::new(false));
                self.cursor = 0;
                self.page = Page::Home;
                false
            }
            Page::HardwareInfo(origin) => {
                self.cursor = match origin {
                    InfoOrigin::Hardware => 10,
                    InfoOrigin::System => 1,
                };
                self.page = match origin {
                    InfoOrigin::Hardware => Page::Hardware,
                    InfoOrigin::System => Page::System,
                };
                false
            }
            Page::Dial { kind, from_shade } => {
                if from_shade {
                    self.close();
                    return true;
                }
                match kind {
                    DialKind::Volume => {
                        self.home_item = 4;
                        self.page = Page::Home;
                    }
                    DialKind::WristBrightness => {
                        self.cursor = 0;
                        self.page = Page::Display;
                    }
                    DialKind::DockBrightness => {
                        self.cursor = 1;
                        self.page = Page::Display;
                    }
                    DialKind::ScreenTimeout => {
                        self.cursor = 2;
                        self.page = Page::Display;
                    }
                }
                false
            }
            Page::Password => {
                self.password.clear();
                self.chosen = None;
                self.cursor = 0;
                self.page = Page::Networks;
                false
            }
            Page::ConfirmPowerOff => {
                self.cursor = 2;
                self.page = Page::System;
                false
            }
            Page::Message => {
                self.cursor = 0;
                self.page = Page::Home;
                false
            }
        }
    }

    pub fn is_list(&self) -> bool {
        matches!(
            self.page,
            Page::Home
                | Page::Hardware
                | Page::Display
                | Page::Bluetooth
                | Page::System
                | Page::Networks
        )
    }

    pub fn connecting(&self) -> bool {
        matches!(self.page, Page::Busy)
    }

    fn current_list_len(&self) -> usize {
        match self.page {
            Page::Home => 6,
            Page::Hardware => 11,
            Page::Display => 4,
            Page::Bluetooth => 2,
            Page::System => 3,
            Page::Networks => self.networks.len() + 1,
            _ => 1,
        }
    }

    /// Step the bezel or swipe scroll; returns `Some(brightness)` when previewing a brightness dial.
    pub fn turn(&mut self, d: i32) -> Option<u32> {
        let step = d.signum();
        if step == 0 {
            return None;
        }
        match self.page {
            Page::Home => {
                self.home_item = (self.home_item as i32 + step).rem_euclid(6) as usize;
            }
            Page::Hardware | Page::Display | Page::Bluetooth | Page::System => {
                let len = self.current_list_len() as i32;
                self.cursor = (self.cursor as i32 + step).rem_euclid(len) as usize;
            }
            Page::Networks => {
                let len = (self.networks.len() + 1) as i32;
                self.cursor = (self.cursor as i32 + step).rem_euclid(len) as usize;
            }
            Page::Password => {
                self.cursor = (self.cursor as i32 + step).rem_euclid(97) as usize;
            }
            Page::HardwareInfo(_) => {
                let max_scroll = 7;
                self.cursor = (self.cursor as i32 + step).clamp(0, max_scroll) as usize;
            }
            Page::Dial { kind, .. } => match kind {
                DialKind::WristBrightness | DialKind::DockBrightness => {
                    self.value = (self.value + step * 5).clamp(5, 255);
                    return Some(self.value as u32);
                }
                DialKind::Volume => {
                    self.value = (self.value + step * 5).clamp(0, 150);
                }
                DialKind::ScreenTimeout => {
                    let cur_idx = SLEEP_CHOICES
                        .iter()
                        .position(|&s| s as i32 == self.value)
                        .unwrap_or(1);
                    let next_idx = (cur_idx as i32 + step)
                        .clamp(0, (SLEEP_CHOICES.len() - 1) as i32)
                        as usize;
                    self.value = SLEEP_CHOICES[next_idx] as i32;
                }
            },
            Page::ConfirmPowerOff | Page::Busy | Page::Message => {}
        }
        None
    }

    pub fn view(&self, c: &Config, prefs: &RuntimePrefs, power: &PowerState) -> SettingsView {
        match self.page {
            Page::Home => {
                let saver_on = prefs.power_saver.is_some();
                let mut active_radios = Vec::new();
                if wifi::is_enabled() {
                    active_radios.push("Wi-Fi");
                }
                if ble_is_enabled() {
                    active_radios.push("BT");
                }
                if gps_hub_enabled() {
                    active_radios.push("GPS");
                }
                if nfc_enabled() {
                    active_radios.push("NFC");
                }
                let hw_sub = if saver_on {
                    "Power Saver on".to_string()
                } else if active_radios.is_empty() {
                    "All radios off".to_string()
                } else {
                    active_radios.join(" · ")
                };

                let wifi_sub = if power.wifi_up {
                    "Connected".to_string()
                } else if wifi::is_enabled() {
                    "Offline".to_string()
                } else {
                    "Off".to_string()
                };

                let disp_pct = (c.display.wrist_brightness * 100 + 127) / 255;
                let vol_pct = (c.audio.speaker_volume * 100.).round() as u32;
                let vol_label = if vol_pct == 0 {
                    "Muted".to_string()
                } else {
                    format!("{vol_pct}%")
                };

                let sys_sub = if power.update_mode_active {
                    "Update Mode ON".to_string()
                } else if power.battery_known && power.voltage_mv > 0 {
                    format!(
                        "{}% · {:.2}V",
                        power.battery_pct,
                        power.voltage_mv as f32 / 1000.0
                    )
                } else if power.battery_known {
                    format!("{}%", power.battery_pct)
                } else {
                    "Info & power".to_string()
                };

                SettingsView::List {
                    section: "SETTINGS".into(),
                    items: vec![
                        SettingsRow {
                            title: "Hardware & Power".into(),
                            subtitle: hw_sub,
                            control: RowControl::Chevron,
                        },
                        SettingsRow {
                            title: "Wi-Fi Networks".into(),
                            subtitle: wifi_sub,
                            control: RowControl::Chevron,
                        },
                        SettingsRow {
                            title: "Bluetooth Pair".into(),
                            subtitle: ble_status_label().into(),
                            control: RowControl::Chevron,
                        },
                        SettingsRow {
                            title: "Display".into(),
                            subtitle: if prefs.aod_enabled {
                                format!("{disp_pct}% · AOD")
                            } else {
                                format!("{disp_pct}% · {}s", c.display.wrist_sleep_secs)
                            },
                            control: RowControl::Chevron,
                        },
                        SettingsRow {
                            title: "Volume".into(),
                            subtitle: "Speaker gain".into(),
                            control: RowControl::Value(vol_label),
                        },
                        SettingsRow {
                            title: "System".into(),
                            subtitle: sys_sub,
                            control: RowControl::Chevron,
                        },
                    ],
                    selected: self.home_item,
                    hint: "Bezel · Tap to open".into(),
                }
            }
            Page::Hardware => {
                let saver_on = prefs.power_saver.is_some();
                let wifi_on = wifi::is_enabled();
                let bt_on = ble_is_enabled();
                let gps_on = gps_hub_enabled();
                let nfc_on = nfc_enabled();
                let haptics_on = prefs.haptics_enabled;
                let auto_idle_on = prefs.auto_idle_enabled;
                let deep_on = deep_idle_enabled();
                let mem_sleep_on = suspend_ram_enabled();

                SettingsView::List {
                    section: "HARDWARE & POWER".into(),
                    items: vec![
                        SettingsRow {
                            title: "Power Saver".into(),
                            subtitle: if saver_on {
                                "Radios off · Dim 5s".into()
                            } else {
                                "Normal profile".into()
                            },
                            control: RowControl::Toggle {
                                on: saver_on,
                                accent: AMBER,
                            },
                        },
                        SettingsRow {
                            title: "Auto-Idle".into(),
                            subtitle: if auto_idle_on {
                                format!("Radios sleep {}s", c.idle.radio_sleep_secs)
                            } else {
                                "Off".into()
                            },
                            control: RowControl::Toggle {
                                on: auto_idle_on,
                                accent: AMBER,
                            },
                        },
                        SettingsRow {
                            title: "Wi-Fi".into(),
                            subtitle: if power.wifi_up {
                                "Connected".into()
                            } else if wifi_on {
                                "Searching".into()
                            } else {
                                "Off".into()
                            },
                            control: RowControl::Toggle {
                                on: wifi_on,
                                accent: TEAL,
                            },
                        },
                        SettingsRow {
                            title: "Bluetooth".into(),
                            subtitle: ble_status_label().into(),
                            control: RowControl::Toggle {
                                on: bt_on,
                                accent: SKY,
                            },
                        },
                        SettingsRow {
                            title: "GPS & Sensors".into(),
                            subtitle: gps_status_label().into(),
                            control: RowControl::Toggle {
                                on: gps_on,
                                accent: TEAL,
                            },
                        },
                        SettingsRow {
                            title: "NFC".into(),
                            subtitle: nfc_status_label().into(),
                            control: RowControl::Toggle {
                                on: nfc_on,
                                accent: TEAL,
                            },
                        },
                        SettingsRow {
                            title: "Ready for Update".into(),
                            subtitle: if power.update_mode_active {
                                "Active · Tap to view".into()
                            } else if ssh_always_on() {
                                "SSH always-on flag".into()
                            } else {
                                "Wi-Fi + SSH (15m)".into()
                            },
                            control: RowControl::Chevron,
                        },
                        SettingsRow {
                            title: "Haptics".into(),
                            subtitle: if haptics_on {
                                "On".into()
                            } else {
                                "Muted".into()
                            },
                            control: RowControl::Toggle {
                                on: haptics_on,
                                accent: TEAL,
                            },
                        },
                        SettingsRow {
                            title: "Deep Idle".into(),
                            subtitle: if deep_on {
                                "Panel + CPU off".into()
                            } else {
                                "Standard idle".into()
                            },
                            control: RowControl::Toggle {
                                on: deep_on,
                                accent: AMBER,
                            },
                        },
                        SettingsRow {
                            title: "Deep Sleep (RAM)".into(),
                            subtitle: if mem_sleep_on {
                                "Mem sleep (btn wake)".into()
                            } else {
                                "Off (runtime idle)".into()
                            },
                            control: RowControl::Toggle {
                                on: mem_sleep_on,
                                accent: AMBER,
                            },
                        },
                        SettingsRow {
                            title: "Hardware Info".into(),
                            subtitle: "NFC, GPS, voltage".into(),
                            control: RowControl::Chevron,
                        },
                    ],
                    selected: self.cursor,
                    hint: "Tap to toggle".into(),
                }
            }
            Page::Display => {
                let wrist_pct = (c.display.wrist_brightness * 100 + 127) / 255;
                let dock_pct = (c.display.dock_brightness * 100 + 127) / 255;
                let (aod_val, aod_sub) = if !prefs.aod_enabled {
                    ("Off", "Screen sleeps")
                } else if prefs.aod_hlpm {
                    ("HLPM", "5-nit (Exp.)")
                } else {
                    ("Clean", "Crisp dim Doze")
                };
                SettingsView::List {
                    section: "DISPLAY".into(),
                    items: vec![
                        SettingsRow {
                            title: "Wrist Brightness".into(),
                            subtitle: "Off charger".into(),
                            control: RowControl::Value(format!("{wrist_pct}%")),
                        },
                        SettingsRow {
                            title: "Dock Brightness".into(),
                            subtitle: "On wireless puck".into(),
                            control: RowControl::Value(format!("{dock_pct}%")),
                        },
                        SettingsRow {
                            title: "Screen Timeout".into(),
                            subtitle: "Wrist auto-sleep".into(),
                            control: RowControl::Value(format!("{}s", c.display.wrist_sleep_secs)),
                        },
                        SettingsRow {
                            title: "Always-On".into(),
                            subtitle: aod_sub.into(),
                            control: RowControl::Value(aod_val.into()),
                        },
                    ],
                    selected: self.cursor,
                    hint: "Tap to adjust".into(),
                }
            }
            Page::Bluetooth => SettingsView::List {
                section: "BLUETOOTH".into(),
                items: vec![
                    SettingsRow {
                        title: "Bluetooth".into(),
                        subtitle: ble_status_label().into(),
                        control: RowControl::Toggle {
                            on: ble_is_enabled(),
                            accent: SKY,
                        },
                    },
                    SettingsRow {
                        title: "Re-pair iPhone".into(),
                        subtitle: "Clear bond & advertise".into(),
                        control: RowControl::Chevron,
                    },
                ],
                selected: self.cursor,
                hint: "Tap to select".into(),
            },
            Page::System => SettingsView::List {
                section: "SYSTEM".into(),
                items: vec![
                    SettingsRow {
                        title: "Ready for Update".into(),
                        subtitle: if power.update_mode_active {
                            "Active · Tap to view".into()
                        } else {
                            "Wi-Fi + SSH (15m)".into()
                        },
                        control: RowControl::Chevron,
                    },
                    SettingsRow {
                        title: "Hardware Info".into(),
                        subtitle: "Status & rails".into(),
                        control: RowControl::Chevron,
                    },
                    SettingsRow {
                        title: "Power Off".into(),
                        subtitle: "Sync & shut down".into(),
                        control: RowControl::Chevron,
                    },
                ],
                selected: self.cursor,
                hint: "Tap to open".into(),
            },
            Page::HardwareInfo(_) => {
                let bat = if power.battery_known && power.voltage_mv > 0 {
                    format!(
                        "{}% ({:.2}V)",
                        power.battery_pct,
                        power.voltage_mv as f32 / 1000.0
                    )
                } else if power.battery_known {
                    format!("{}%", power.battery_pct)
                } else {
                    "Unknown".into()
                };
                let idle_label = if power.idle_label.is_empty() {
                    "Active"
                } else {
                    power.idle_label
                };
                let current_label = match power.current_ma {
                    Some(ma) => format!("{ma} mA"),
                    None => "N/A".into(),
                };
                let display_mode = if prefs.aod_enabled && prefs.aod_hlpm {
                    "AOD (HLPM)"
                } else if prefs.aod_enabled {
                    "AOD (Doze)"
                } else {
                    "Screen Off"
                };
                let rows = vec![
                    ("Battery".into(), bat),
                    ("Current".into(), current_label),
                    ("Idle".into(), idle_label.into()),
                    ("Display".into(), display_mode.into()),
                    ("RAM Sleeps".into(), power.ram_sleeps.to_string()),
                    ("NFC".into(), nfc_status_label().into()),
                    ("GPS / Hub".into(), gps_status_label().into()),
                    ("Wi-Fi IP".into(), wlan_ip_label()),
                    ("Bluetooth".into(), ble_status_label().into()),
                    (
                        "Deep Idle".into(),
                        if deep_idle_enabled() {
                            "On".into()
                        } else {
                            "Off".into()
                        },
                    ),
                    (
                        "SSH :22".into(),
                        if power.update_mode_active {
                            "Update Mode".into()
                        } else if dropbear_running() {
                            "Active".into()
                        } else {
                            "Off".into()
                        },
                    ),
                ];
                SettingsView::Info {
                    title: "HARDWARE INFO".into(),
                    rows,
                    scroll: self.cursor,
                }
            }
            Page::Dial { kind, .. } => match kind {
                DialKind::WristBrightness => SettingsView::Dial {
                    title: "WRIST BRIGHTNESS".into(),
                    value_label: format!("{}%", (self.value * 100 + 127) / 255),
                    fraction: self.value as f32 / 255.0,
                    accent: AMBER,
                    hint: "Turn · Tap to save".into(),
                },
                DialKind::DockBrightness => SettingsView::Dial {
                    title: "DOCK BRIGHTNESS".into(),
                    value_label: format!("{}%", (self.value * 100 + 127) / 255),
                    fraction: self.value as f32 / 255.0,
                    accent: AMBER,
                    hint: "Turn · Tap to save".into(),
                },
                DialKind::Volume => SettingsView::Dial {
                    title: "VOLUME".into(),
                    value_label: if self.value == 0 {
                        "Muted".into()
                    } else {
                        format!("{}%", self.value)
                    },
                    fraction: self.value as f32 / 150.0,
                    accent: TEAL,
                    hint: "Turn · Tap to save".into(),
                },
                DialKind::ScreenTimeout => SettingsView::Dial {
                    title: "SCREEN TIMEOUT".into(),
                    value_label: format!("{}s", self.value),
                    fraction: self.value as f32 / 30.0,
                    accent: TEAL,
                    hint: "Turn · Tap to save".into(),
                },
            },
            Page::Networks => {
                let mut items: Vec<SettingsRow> = self
                    .networks
                    .iter()
                    .map(|n| SettingsRow {
                        title: n.name.chars().take(15).collect(),
                        subtitle: n.security.into(),
                        control: RowControl::Chevron,
                    })
                    .collect();
                items.push(SettingsRow {
                    title: "Find networks".into(),
                    subtitle: "Scan nearby Wi-Fi".into(),
                    control: RowControl::Chevron,
                });
                SettingsView::List {
                    section: "WI-FI NETWORKS".into(),
                    items,
                    selected: self.cursor,
                    hint: "Tap to select".into(),
                }
            }
            Page::Password => SettingsView::Password {
                len: self.password.len(),
                char_label: match self.cursor {
                    95 => "Delete".into(),
                    96 => "Join".into(),
                    0 => "Space".into(),
                    v => ((32 + v as u8) as char).to_string(),
                },
                hint: "Turn · Tap to enter".into(),
            },
            Page::ConfirmPowerOff => SettingsView::Confirm {
                title: "POWER OFF".into(),
                prompt: "Shut down watch?".into(),
                destructive: true,
            },
            Page::Busy => SettingsView::Busy {
                title: "WI-FI".into(),
                note: self.note.clone(),
            },
            Page::Message => SettingsView::Message {
                title: self.msg_title.clone(),
                note: self.note.clone(),
            },
        }
    }

    pub fn tap(
        &mut self,
        c: &mut Config,
        prefs: &mut RuntimePrefs,
        tx: mpsc::UnboundedSender<Update>,
    ) -> ActionOutcome {
        match self.page {
            Page::Home => match self.home_item {
                0 => {
                    self.cursor = 0;
                    self.page = Page::Hardware;
                    ActionOutcome::None
                }
                1 => {
                    self.page = Page::Busy;
                    self.note = "Loading networks".into();
                    tokio::task::spawn_blocking(move || {
                        let _ = tx.send(Update::List(wifi::list(false)));
                    });
                    ActionOutcome::None
                }
                2 => {
                    self.cursor = 0;
                    self.page = Page::Bluetooth;
                    ActionOutcome::None
                }
                3 => {
                    self.cursor = 0;
                    self.page = Page::Display;
                    ActionOutcome::None
                }
                4 => {
                    self.value = (c.audio.speaker_volume * 100.).round() as i32;
                    self.page = Page::Dial {
                        kind: DialKind::Volume,
                        from_shade: false,
                    };
                    ActionOutcome::None
                }
                _ => {
                    self.cursor = 0;
                    self.page = Page::System;
                    ActionOutcome::None
                }
            },
            Page::Hardware => match self.cursor {
                0 => {
                    let target = prefs.power_saver.is_none();
                    toggle_power_saver(target, c, &mut prefs.power_saver);
                    save_prefs(c, prefs);
                    ActionOutcome::Toggled
                }
                1 => {
                    prefs.auto_idle_enabled = !prefs.auto_idle_enabled;
                    save_prefs(c, prefs);
                    ActionOutcome::Toggled
                }
                2 => {
                    let target = !wifi::is_enabled();
                    if wifi::set_enabled(target).is_err() {
                        self.msg_title = "WI-FI".into();
                        self.note = "Wi-Fi toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                3 => {
                    let target = !ble_is_enabled();
                    if !set_ble_enabled(target) {
                        self.msg_title = "BLUETOOTH".into();
                        self.note = "BT toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                4 => {
                    let target = !gps_hub_enabled();
                    if !set_gps_hub_enabled(target) {
                        self.msg_title = "GPS & SENSORS".into();
                        self.note = "GPS toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                5 => {
                    let target = !nfc_enabled();
                    if !set_nfc_enabled(target) {
                        self.msg_title = "NFC".into();
                        self.note = "NFC toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                6 => ActionOutcome::EnterUpdateMode,
                7 => {
                    prefs.haptics_enabled = !prefs.haptics_enabled;
                    save_prefs(c, prefs);
                    ActionOutcome::Toggled
                }
                8 => {
                    let target = !deep_idle_enabled();
                    if !set_deep_idle_enabled(target) {
                        self.msg_title = "DEEP IDLE".into();
                        self.note = "Deep Idle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                9 => {
                    let target = !suspend_ram_enabled();
                    if !set_suspend_ram_enabled(target) {
                        self.msg_title = "DEEP SLEEP".into();
                        self.note = "Toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                }
                _ => {
                    self.cursor = 0;
                    self.page = Page::HardwareInfo(InfoOrigin::Hardware);
                    ActionOutcome::None
                }
            },
            Page::Display => match self.cursor {
                0 => {
                    self.value = c.display.wrist_brightness as i32;
                    self.page = Page::Dial {
                        kind: DialKind::WristBrightness,
                        from_shade: false,
                    };
                    ActionOutcome::None
                }
                1 => {
                    self.value = c.display.dock_brightness as i32;
                    self.page = Page::Dial {
                        kind: DialKind::DockBrightness,
                        from_shade: false,
                    };
                    ActionOutcome::None
                }
                2 => {
                    self.value = closest_sleep_choice(c.display.wrist_sleep_secs) as i32;
                    self.page = Page::Dial {
                        kind: DialKind::ScreenTimeout,
                        from_shade: false,
                    };
                    ActionOutcome::None
                }
                _ => {
                    let (enabled, hlpm) = match (prefs.aod_enabled, prefs.aod_hlpm) {
                        (false, _) => (true, false),
                        (true, false) => (true, true),
                        (true, true) => (false, false),
                    };
                    prefs.aod_enabled = enabled;
                    prefs.aod_hlpm = hlpm;
                    apply_aod_hlpm(prefs.aod_hlpm);
                    save_prefs(c, prefs);
                    ActionOutcome::Toggled
                }
            },
            Page::Bluetooth => {
                if self.cursor == 0 {
                    let target = !ble_is_enabled();
                    if !set_ble_enabled(target) {
                        self.msg_title = "BLUETOOTH".into();
                        self.note = "BT toggle failed".into();
                        self.page = Page::Message;
                        ActionOutcome::None
                    } else {
                        ActionOutcome::Toggled
                    }
                } else {
                    self.msg_title = "BLUETOOTH".into();
                    if !ble_is_enabled() {
                        self.note = "Bluetooth is off".into();
                    } else {
                        let ok = std::process::Command::new("killall")
                            .args(["-USR1", "orb-ble-tether"])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        self.note = if ok {
                            "Re-pair mode".into()
                        } else {
                            "BT daemon offline".into()
                        };
                    }
                    self.page = Page::Message;
                    ActionOutcome::None
                }
            }
            Page::System => match self.cursor {
                0 => ActionOutcome::EnterUpdateMode,
                1 => {
                    self.cursor = 0;
                    self.page = Page::HardwareInfo(InfoOrigin::System);
                    ActionOutcome::None
                }
                _ => {
                    self.page = Page::ConfirmPowerOff;
                    ActionOutcome::None
                }
            },
            Page::ConfirmPowerOff => ActionOutcome::PowerOff,
            Page::Dial { kind, from_shade } => {
                let mut next = c.clone();
                match kind {
                    DialKind::WristBrightness => {
                        next.display.wrist_brightness = self.value as u32;
                    }
                    DialKind::DockBrightness => {
                        next.display.dock_brightness = self.value as u32;
                    }
                    DialKind::ScreenTimeout => {
                        next.display.wrist_sleep_secs = self.value as u64;
                    }
                    DialKind::Volume => {
                        next.audio.speaker_volume = self.value as f32 / 100.;
                    }
                }
                if save_prefs(&next, prefs) {
                    *c = next;
                    if from_shade {
                        self.close();
                        ActionOutcome::Closed
                    } else {
                        self.back();
                        ActionOutcome::Saved
                    }
                } else {
                    self.msg_title = "SETTINGS".into();
                    self.note = "Save failed".into();
                    self.page = Page::Message;
                    ActionOutcome::None
                }
            }
            Page::Networks if self.cursor == self.networks.len() => {
                self.page = Page::Busy;
                self.note = "Loading networks".into();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.send(Update::List(wifi::list(true)));
                });
                ActionOutcome::None
            }
            Page::Networks => {
                let n = self.networks[self.cursor].clone();
                if n.security == "Unsupported" {
                    return ActionOutcome::None;
                }
                let password = n.security == "Password";
                self.chosen = Some(n);
                if password {
                    self.cursor = 65;
                    self.page = Page::Password;
                } else {
                    self.join(tx);
                }
                ActionOutcome::None
            }
            Page::Password => {
                match self.cursor {
                    95 => {
                        self.password.pop();
                    }
                    96 => self.join(tx),
                    v if self.password.len() < 63 => {
                        self.password.push((32 + v as u8) as char);
                    }
                    _ => {}
                }
                ActionOutcome::None
            }
            Page::Message => {
                self.page = Page::Home;
                self.cursor = 0;
                ActionOutcome::None
            }
            Page::HardwareInfo(_) | Page::Busy => ActionOutcome::None,
        }
    }

    fn join(&mut self, tx: mpsc::UnboundedSender<Update>) {
        let Some(n) = self.chosen.take() else { return };
        let pass = std::mem::take(&mut self.password);
        let cancel = self.cancel.clone();
        self.page = Page::Busy;
        self.note = "Joining".into();
        tokio::task::spawn_blocking(move || {
            let r = wifi::join(n, pass, &cancel, &|| {
                let _ = tx.send(Update::Address);
            });
            let _ = tx.send(Update::Done(r));
        });
    }

    pub fn update(&mut self, u: Update) {
        match u {
            Update::List(Ok(n)) => {
                self.networks = n;
                self.cursor = 0;
                self.page = Page::Networks;
            }
            Update::Address => self.note = "Getting address".into(),
            Update::Done(Ok(ip)) => {
                self.msg_title = "WI-FI".into();
                self.note = ip;
                self.page = Page::Message;
            }
            Update::List(Err(_)) | Update::Done(Err(_)) => {
                self.msg_title = "WI-FI".into();
                self.note = "Connection failed".into();
                self.page = Page::Message;
            }
        }
    }
}

fn closest_sleep_choice(secs: u64) -> u64 {
    *SLEEP_CHOICES
        .iter()
        .min_by_key(|&&c| c.abs_diff(secs))
        .unwrap_or(&10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_is_reversible_and_mute_is_reachable() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let mut prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let power = PowerState::default();
        let (tx, _) = mpsc::unbounded_channel();

        // Navigate to Display (index 3) -> Wrist Brightness
        menu.turn(1); // 1: Wi-Fi Networks
        menu.turn(1); // 2: Bluetooth Pair
        menu.turn(1); // 3: Display
        menu.tap(&mut cfg, &mut prefs, tx.clone()); // Enter Display
        menu.tap(&mut cfg, &mut prefs, tx.clone()); // Enter Wrist Brightness dial
        assert!(menu.turn(1).is_some());
        assert!(!menu.back()); // Back to Display without saving
        assert_eq!(cfg.display.wrist_brightness, 110);
        assert!(!menu.back()); // Back to Home

        // Open Volume (index 4)
        menu.turn(1); // Display (3) -> Volume (4)
        menu.tap(&mut cfg, &mut prefs, tx);
        for _ in 0..40 {
            menu.turn(-1);
        }
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::Dial { value_label, .. } => assert_eq!(value_label, "Muted"),
            other => panic!("expected Dial, got {other:?}"),
        }
    }

    #[test]
    fn picker_does_not_display_password() {
        let mut menu = Menu {
            page: Page::Password,
            cursor: 65,
            ..Default::default()
        };
        let mut c = Config::default();
        let mut prefs = RuntimePrefs::from_config(&c, 0, true);
        let power = PowerState::default();
        let (tx, _) = mpsc::unbounded_channel();
        menu.tap(&mut c, &mut prefs, tx);
        assert_eq!(menu.password, "a");
        match menu.view(&c, &prefs, &power) {
            SettingsView::Password { len, .. } => assert_eq!(len, 1),
            other => panic!("expected Password, got {other:?}"),
        }
        assert!(!menu.back()); // Returns 1 level to Networks
        assert!(menu.password.is_empty());
        assert!(matches!(menu.page, Page::Networks));
    }

    #[test]
    fn legacy_and_extended_prefs_parse_cleanly() {
        let legacy = parse_prefs_str("[120,30,90]").expect("legacy prefs");
        assert_eq!(legacy.wrist, 120);
        assert_eq!(legacy.dock, 30);
        assert_eq!(legacy.vol, 90);
        assert_eq!(legacy.wrist_sleep_secs, 10);
        assert!(legacy.haptics_enabled);
        assert!(legacy.power_saver.is_none());

        let old_json = parse_prefs_str(
            r#"{"wrist":140,"dock":25,"vol":80,"translate_pair":1,"translate_voice":false}"#,
        )
        .expect("old json prefs");
        assert_eq!(old_json.wrist, 140);
        assert_eq!(old_json.translate_pair, 1);
        assert!(!old_json.translate_voice);
        assert_eq!(old_json.wrist_sleep_secs, 10);
        assert!(old_json.haptics_enabled);

        let full = SavedPrefs {
            wrist: 64,
            dock: 28,
            vol: 85,
            translate_pair: 0,
            translate_voice: true,
            wrist_sleep_secs: 5,
            haptics_enabled: false,
            auto_idle_enabled: false,
            aod_enabled: true,
            aod_hlpm: true,
            power_saver: Some(PowerSaverSnapshot {
                wifi_enabled: true,
                ble_enabled: true,
                gps_enabled: false,
                nfc_enabled: true,
                ssh_enabled: true,
                wrist_brightness: 110,
                wrist_sleep_secs: 10,
            }),
        };
        let encoded = serde_json::to_string(&full).expect("encode full prefs");
        let decoded = parse_prefs_str(&encoded).expect("decode full prefs");
        assert_eq!(decoded, full);
    }

    #[test]
    fn timer_picker_starts_and_cancels() {
        let mut tp = TimerPicker::default();
        let mut t = None;
        tp.turn(2);
        assert_eq!(tp.minutes, 6);
        tp.tap(&mut t);
        assert!(t.is_some());
        assert_eq!(tp.lines(t)[2], "Tap to cancel");
        tp.tap(&mut t);
        assert!(t.is_none());
    }

    #[test]
    fn one_level_back_navigation_across_submenus() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let mut prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let (tx, _) = mpsc::unbounded_channel();

        // Home -> Hardware -> HardwareInfo -> back to Hardware -> back to Home -> exit
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        assert!(matches!(menu.page, Page::Hardware));
        menu.turn(-1); // wraps to Hardware Info (item 7)
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        assert!(matches!(menu.page, Page::HardwareInfo(InfoOrigin::Hardware)));
        assert!(!menu.back());
        assert!(matches!(menu.page, Page::Hardware));
        assert!(!menu.back());
        assert!(matches!(menu.page, Page::Home));
        assert!(menu.back());

        // Home -> System -> Ready for Update (item 0) -> Power Off (item 2) -> back to System -> back to Home
        let mut menu = Menu::default();
        menu.turn(-1); // System (index 5)
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        assert!(matches!(menu.page, Page::System));
        assert_eq!(
            menu.tap(&mut cfg, &mut prefs, tx.clone()),
            ActionOutcome::EnterUpdateMode
        );
        menu.turn(-1); // wraps to Power Off (item 2)
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        assert!(matches!(menu.page, Page::ConfirmPowerOff));
        assert!(!menu.back());
        assert!(matches!(menu.page, Page::System));
        assert_eq!(menu.cursor, 2);
        assert!(!menu.back());
        assert!(matches!(menu.page, Page::Home));

        // Hardware item 6 also enters Update Mode
        let mut menu = Menu::default();
        menu.tap(&mut cfg, &mut prefs, tx.clone()); // Hardware
        for _ in 0..6 {
            menu.turn(1);
        }
        assert_eq!(
            menu.tap(&mut cfg, &mut prefs, tx),
            ActionOutcome::EnterUpdateMode
        );
    }

    #[test]
    fn screen_timeout_steps_through_valid_choices() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let mut prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let power = PowerState::default();
        let (tx, _) = mpsc::unbounded_channel();

        menu.turn(1); // 1: Wi-Fi Networks
        menu.turn(1); // 2: Bluetooth Pair
        menu.turn(1); // 3: Display
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        menu.turn(1); // 1: Dock Brightness
        menu.turn(1); // 2: Screen Timeout
        menu.tap(&mut cfg, &mut prefs, tx);

        assert!(matches!(
            menu.page,
            Page::Dial {
                kind: DialKind::ScreenTimeout,
                ..
            }
        ));
        assert_eq!(menu.value, 10);
        menu.turn(1);
        assert_eq!(menu.value, 15);
        menu.turn(1);
        assert_eq!(menu.value, 30);
        menu.turn(1); // clamped at 30
        assert_eq!(menu.value, 30);
        menu.turn(-1);
        menu.turn(-1);
        menu.turn(-1);
        assert_eq!(menu.value, 5);
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::Dial { value_label, .. } => assert_eq!(value_label, "5s"),
            other => panic!("expected Dial, got {other:?}"),
        }
    }

    #[test]
    fn bluetooth_submenu_navigates_cleanly() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let mut prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let power = PowerState::default();
        let (tx, _) = mpsc::unbounded_channel();

        menu.turn(1); // 1: Wi-Fi Networks
        menu.turn(1); // 2: Bluetooth Pair
        menu.tap(&mut cfg, &mut prefs, tx);
        assert!(matches!(menu.page, Page::Bluetooth));
        menu.turn(1);
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, selected, .. } => {
                assert_eq!(items[selected].title, "Re-pair iPhone");
            }
            other => panic!("expected List, got {other:?}"),
        }
        assert!(!menu.back());
        assert!(matches!(menu.page, Page::Home));
    }

    #[test]
    fn display_aod_and_hlpm_toggles_update_prefs_and_labels() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let mut prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let power = PowerState::default();
        let (tx, _) = mpsc::unbounded_channel();

        assert!(!prefs.aod_enabled);
        assert!(!prefs.aod_hlpm);

        // Home -> Display (index 3)
        menu.turn(1); // 1: Wi-Fi
        menu.turn(1); // 2: Bluetooth
        menu.turn(1); // 3: Display
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        assert!(matches!(menu.page, Page::Display));

        // Row 3: Always-On cycles Off -> Clean -> HLPM -> Off
        menu.turn(1); // 1: Dock Brightness
        menu.turn(1); // 2: Screen Timeout
        menu.turn(1); // 3: Always-On
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, selected, .. } => {
                assert_eq!(items.len(), 4);
                assert_eq!(items[selected].title, "Always-On");
                assert_eq!(items[selected].subtitle, "Screen sleeps");
                assert!(matches!(&items[selected].control, RowControl::Value(v) if v == "Off"));
            }
            other => panic!("expected List, got {other:?}"),
        }

        // Tap 1: Off -> Clean
        assert_eq!(
            menu.tap(&mut cfg, &mut prefs, tx.clone()),
            ActionOutcome::Toggled
        );
        assert!(prefs.aod_enabled);
        assert!(!prefs.aod_hlpm);
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, selected, .. } => {
                assert_eq!(items[selected].subtitle, "Crisp dim Doze");
                assert!(matches!(&items[selected].control, RowControl::Value(v) if v == "Clean"));
            }
            other => panic!("expected List, got {other:?}"),
        }

        // Tap 2: Clean -> HLPM
        assert_eq!(
            menu.tap(&mut cfg, &mut prefs, tx.clone()),
            ActionOutcome::Toggled
        );
        assert!(prefs.aod_enabled);
        assert!(prefs.aod_hlpm);
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, selected, .. } => {
                assert_eq!(items[selected].subtitle, "5-nit (Exp.)");
                assert!(matches!(&items[selected].control, RowControl::Value(v) if v == "HLPM"));
            }
            other => panic!("expected List, got {other:?}"),
        }

        assert!(!menu.back());
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, .. } => {
                assert!(items[3].subtitle.ends_with("· AOD"));
            }
            other => panic!("expected List, got {other:?}"),
        }

        // Re-enter Display and Tap 3: HLPM -> Off
        menu.tap(&mut cfg, &mut prefs, tx.clone());
        for _ in 0..3 {
            menu.turn(1);
        }
        assert_eq!(
            menu.tap(&mut cfg, &mut prefs, tx),
            ActionOutcome::Toggled
        );
        assert!(!prefs.aod_enabled);
        assert!(!prefs.aod_hlpm);
        assert!(!menu.back());
        match menu.view(&cfg, &prefs, &power) {
            SettingsView::List { items, .. } => {
                assert!(items[3].subtitle.ends_with("· 10s"));
            }
            other => panic!("expected List, got {other:?}"),
        }
    }
}
