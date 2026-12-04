use crate::{
    config::Config,
    hw::power::{read_ble_status, BLE_STATUS_PATH},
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

const ITEMS: [&str; 5] = [
    "Wi-Fi",
    "Bluetooth",
    "Wrist brightness",
    "Dock brightness",
    "Volume",
];
const PREF: &str = "/etc/orb-watch.preferences";
pub const BLE_DISABLED_FLAG: &str = "/etc/orb-ble/disabled";

pub fn ble_is_enabled() -> bool {
    !std::path::Path::new(BLE_DISABLED_FLAG).exists()
}

fn set_ble_enabled(enable: bool) -> bool {
    if !enable {
        if fs::create_dir_all("/etc/orb-ble").is_err()
            || fs::write(BLE_DISABLED_FLAG, b"1\n").is_err()
        {
            return false;
        }
        let _ = std::process::Command::new("killall")
            .arg("orb-ble-tether")
            .status();
        if let Ok(entries) = fs::read_dir("/sys/class/rfkill") {
            for entry in entries.flatten() {
                let dir = entry.path();
                let ty = fs::read_to_string(dir.join("type")).unwrap_or_default();
                if ty.trim() == "bluetooth" {
                    let _ = fs::write(dir.join("state"), b"0\n");
                }
            }
        }
        let _ = fs::remove_file(BLE_STATUS_PATH);
        true
    } else {
        fs::remove_file(BLE_DISABLED_FLAG).is_ok()
            || !std::path::Path::new(BLE_DISABLED_FLAG).exists()
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct SavedPrefs {
    wrist: u32,
    dock: u32,
    vol: u32,
    translate_pair: usize,
    translate_voice: bool,
}

fn parse_prefs_str(raw: &str) -> Option<(u32, u32, u32, Option<(usize, bool)>)> {
    if let Ok(p) = serde_json::from_str::<SavedPrefs>(raw) {
        return Some((p.wrist, p.dock, p.vol, Some((p.translate_pair, p.translate_voice))));
    }
    if let Ok([w, d, v]) = serde_json::from_str::<[u32; 3]>(raw) {
        return Some((w, d, v, None));
    }
    None
}

pub fn load(c: &mut Config, translate_pair: &mut usize, translate_voice: &mut bool) {
    if let Ok(raw) = fs::read_to_string(PREF) {
        if let Some((w, d, v, trans)) = parse_prefs_str(&raw) {
            c.display.wrist_brightness = w.clamp(5, 255);
            c.display.dock_brightness = d.clamp(5, 255);
            c.audio.speaker_volume = v.min(150) as f32 / 100.;
            if let Some((pair, voice)) = trans {
                *translate_pair = pair;
                *translate_voice = voice;
            }
        }
    }
}

pub fn save_prefs(c: &Config, translate_pair: usize, translate_voice: bool) -> bool {
    let payload = SavedPrefs {
        wrist: c.display.wrist_brightness,
        dock: c.display.dock_brightness,
        vol: (c.audio.speaker_volume * 100.).round() as u32,
        translate_pair,
        translate_voice,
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

enum Page {
    Home,
    WifiMenu,
    Bluetooth,
    Edit,
    Networks,
    Password,
    Busy,
    Message,
}
pub struct Menu {
    page: Page,
    item: usize,
    cursor: usize,
    value: i32,
    networks: Vec<Network>,
    password: String,
    chosen: Option<Network>,
    pub cancel: Arc<AtomicBool>,
    pub note: String,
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
            item: 0,
            cursor: 0,
            value: 0,
            networks: vec![],
            password: String::new(),
            chosen: None,
            cancel: Default::default(),
            note: String::new(),
        }
    }
}
impl Menu {
    pub fn shortcut(&mut self, item: usize, c: &Config) {
        self.close();
        self.item = item.min(ITEMS.len() - 1);
        if self.item == 0 {
            self.cursor = 0;
            self.page = Page::WifiMenu;
        } else if self.item == 1 {
            self.cursor = 0;
            self.page = Page::Bluetooth;
        } else {
            self.value = self.current(c);
            self.page = Page::Edit;
        }
    }
    pub fn close(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        *self = Self::default();
    }
    pub fn back(&mut self) -> bool {
        if matches!(self.page, Page::Home) {
            return true;
        }
        self.close();
        false
    }
    fn current(&self, c: &Config) -> i32 {
        match self.item {
            2 => c.display.wrist_brightness as i32,
            3 => c.display.dock_brightness as i32,
            4 => (c.audio.speaker_volume * 100.).round() as i32,
            _ => 0,
        }
    }
    pub fn turn(&mut self, d: i32) -> Option<u32> {
        let step = d.signum();
        match self.page {
            Page::Home => {
                self.item = (self.item as i32 + step).rem_euclid(ITEMS.len() as i32) as usize
            }
            Page::WifiMenu | Page::Bluetooth => {
                self.cursor = (self.cursor as i32 + step).rem_euclid(2) as usize;
            }
            Page::Networks | Page::Password => {
                let len = if matches!(self.page, Page::Password) {
                    97
                } else {
                    self.networks.len() + 1
                };
                self.cursor = (self.cursor as i32 + step).rem_euclid(len as i32) as usize;
            }
            Page::Edit => {
                let (min, max, inc) = match self.item {
                    2 | 3 => (5, 255, 5),
                    _ => (0, 150, 5),
                };
                self.value = (self.value + step * inc).clamp(min, max);
                if matches!(self.item, 2 | 3) {
                    return Some(self.value as u32);
                }
            }
            _ => {}
        }
        None
    }
    fn ble_status_label() -> &'static str {
        if !ble_is_enabled() {
            return "Off";
        }
        let (connected, bonded) = read_ble_status(BLE_STATUS_PATH);
        if connected {
            "Tethered"
        } else if bonded {
            "Waiting"
        } else if std::path::Path::new(BLE_STATUS_PATH).exists() {
            "Advertising"
        } else {
            "Starting"
        }
    }
    pub fn lines(&self, c: &Config) -> [String; 3] {
        let val = |v: i32| match self.item {
            2 | 3 => format!("{}%", (v * 100 + 127) / 255),
            4 if v == 0 => "Muted".into(),
            _ => format!("{v}%"),
        };
        match self.page {
            Page::Home => [
                "Settings".into(),
                ITEMS[self.item].into(),
                match self.item {
                    0 => if wifi::is_enabled() { "On" } else { "Off" }.into(),
                    1 => Self::ble_status_label().into(),
                    _ => val(self.current(c)),
                },
            ],
            Page::WifiMenu => match self.cursor {
                0 => [
                    "Wi-Fi".into(),
                    if wifi::is_enabled() { "On" } else { "Off" }.into(),
                    "Tap to toggle".into(),
                ],
                _ => ["Wi-Fi".into(), "Networks".into(), "Tap to browse".into()],
            },
            Page::Bluetooth => match self.cursor {
                0 => [
                    "Bluetooth".into(),
                    Self::ble_status_label().into(),
                    if ble_is_enabled() {
                        "Tap to turn off"
                    } else {
                        "Tap to turn on"
                    }
                    .into(),
                ],
                _ => ["Bluetooth".into(), "Re-pair".into(), "Tap to clear bond".into()],
            },
            Page::Edit => [
                ITEMS[self.item].into(),
                val(self.value),
                "Tap to save".into(),
            ],
            Page::Networks => match self.networks.get(self.cursor) {
                Some(n) => [
                    "Wi-Fi".into(),
                    n.name.chars().take(18).collect(),
                    n.security.into(),
                ],
                None => ["Wi-Fi".into(), "Find networks".into(), "Tap to scan".into()],
            },
            Page::Password => [
                format!("Password / {}", self.password.len()),
                match self.cursor {
                    95 => "Delete".into(),
                    96 => "Join".into(),
                    0 => "Space".into(),
                    v => ((32 + v as u8) as char).to_string(),
                },
                "Turn / tap to enter".into(),
            ],
            _ => [
                "Settings".into(),
                self.note.clone(),
                "Bottom to return".into(),
            ],
        }
    }
    pub fn connecting(&self) -> bool {
        matches!(self.page, Page::Busy)
    }
    pub fn tap(
        &mut self,
        c: &mut Config,
        translate_pair: usize,
        translate_voice: bool,
        tx: mpsc::UnboundedSender<Update>,
    ) {
        match self.page {
            Page::Home if self.item == 0 => {
                self.cursor = 0;
                self.page = Page::WifiMenu;
            }
            Page::Home if self.item == 1 => {
                self.cursor = 0;
                self.page = Page::Bluetooth;
            }
            Page::Home if self.item > 1 => {
                self.value = self.current(c);
                self.page = Page::Edit;
            }
            Page::WifiMenu if self.cursor == 0 => {
                let target = !wifi::is_enabled();
                self.note = match wifi::set_enabled(target) {
                    Ok(()) => {
                        if target {
                            "Wi-Fi enabled".into()
                        } else {
                            "Wi-Fi disabled".into()
                        }
                    }
                    Err(_) => "Wi-Fi toggle failed".into(),
                };
                self.page = Page::Message;
            }
            Page::WifiMenu => {
                self.page = Page::Busy;
                self.note = "Loading networks".into();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.send(Update::List(wifi::list(false)));
                });
            }
            Page::Bluetooth if self.cursor == 0 => {
                let target = !ble_is_enabled();
                self.note = if set_ble_enabled(target) {
                    if target {
                        "Bluetooth enabled".into()
                    } else {
                        "Bluetooth off".into()
                    }
                } else {
                    "BT toggle failed".into()
                };
                self.page = Page::Message;
            }
            Page::Bluetooth => {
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
            }
            Page::Edit => {
                let mut next = c.clone();
                match self.item {
                    2 => next.display.wrist_brightness = self.value as u32,
                    3 => next.display.dock_brightness = self.value as u32,
                    _ => next.audio.speaker_volume = self.value as f32 / 100.,
                }
                if save_prefs(&next, translate_pair, translate_voice) {
                    *c = next;
                    self.page = Page::Home
                } else {
                    self.note = "Save failed".into();
                    self.page = Page::Message
                }
            }
            Page::Networks if self.cursor == self.networks.len() => {
                self.page = Page::Busy;
                self.note = "Loading networks".into();
                tokio::task::spawn_blocking(move || {
                    let _ = tx.send(Update::List(wifi::list(true)));
                });
            }
            Page::Networks => {
                let n = self.networks[self.cursor].clone();
                if n.security == "Unsupported" {
                    return;
                }
                let password = n.security == "Password";
                self.chosen = Some(n);
                if password {
                    self.cursor = 65;
                    self.page = Page::Password
                } else {
                    self.join(tx)
                }
            }
            Page::Password => match self.cursor {
                95 => {
                    self.password.pop();
                }
                96 => self.join(tx),
                v if self.password.len() < 63 => self.password.push((32 + v as u8) as char),
                _ => {}
            },
            Page::Message => self.close(),
            _ => {}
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
                self.page = Page::Networks
            }
            Update::Address => self.note = "Getting address".into(),
            Update::Done(Ok(ip)) => {
                self.note = ip;
                self.page = Page::Message
            }
            Update::List(Err(_)) | Update::Done(Err(_)) => {
                self.note = "Connection failed".into();
                self.page = Page::Message
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_is_reversible_and_mute_is_reachable() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let (tx, _) = mpsc::unbounded_channel();
        menu.turn(1); // Bluetooth
        menu.turn(1); // Wrist brightness
        menu.tap(&mut cfg, 0, true, tx.clone());
        assert!(menu.turn(1).is_some());
        menu.back();
        assert_eq!(cfg.display.wrist_brightness, 110);
        for _ in 0..4 {
            menu.turn(1); // Volume
        }
        menu.tap(&mut cfg, 0, true, tx);
        for _ in 0..40 {
            menu.turn(-1);
        }
        assert_eq!(menu.lines(&cfg)[1], "Muted");
    }

    #[test]
    fn picker_does_not_display_password() {
        let mut menu = Menu::default();
        menu.page = Page::Password;
        menu.cursor = 65;
        let mut c = Config::default();
        let (tx, _) = mpsc::unbounded_channel();
        menu.tap(&mut c, 0, true, tx);
        assert_eq!(menu.password, "a");
        assert_eq!(menu.lines(&c)[0], "Password / 1");
        menu.back();
        assert!(menu.password.is_empty());
    }

    #[test]
    fn legacy_and_extended_prefs_parse_cleanly() {
        let legacy = parse_prefs_str("[120,30,90]").expect("legacy prefs");
        assert_eq!(legacy, (120, 30, 90, None));

        let extended = parse_prefs_str(
            r#"{"wrist":140,"dock":25,"vol":80,"translate_pair":1,"translate_voice":false}"#,
        )
        .expect("extended prefs");
        assert_eq!(extended, (140, 25, 80, Some((1, false))));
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
    fn wifi_and_bluetooth_submenus_navigate_cleanly() {
        let mut menu = Menu::default();
        let mut cfg = Config::default();
        let (tx, _) = mpsc::unbounded_channel();

        // Tap item 0 (Wi-Fi) -> enters WifiMenu (Toggle / Networks)
        menu.tap(&mut cfg, 0, true, tx.clone());
        assert_eq!(menu.lines(&cfg)[0], "Wi-Fi");
        assert_eq!(menu.lines(&cfg)[2], "Tap to toggle");
        menu.turn(1);
        assert_eq!(menu.lines(&cfg)[1], "Networks");
        menu.turn(1);
        assert_eq!(menu.lines(&cfg)[2], "Tap to toggle");
        assert!(!menu.back());

        // Turn to item 1 (Bluetooth) -> enters Bluetooth submenu (Toggle / Re-pair)
        menu.turn(1);
        menu.tap(&mut cfg, 0, true, tx);
        assert_eq!(menu.lines(&cfg)[0], "Bluetooth");
        menu.turn(1);
        assert_eq!(menu.lines(&cfg)[1], "Re-pair");
        menu.turn(-1);
        assert_ne!(menu.lines(&cfg)[1], "Re-pair");
        assert!(!menu.back());
    }
}
