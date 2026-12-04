//! Coordinates `wpa_supplicant` scanning pause when BLE-tethered away from known Wi-Fi.
//!
//! Policy:
//! - When `ble_connected && !docked && !wifi_up` continuously for >= 60s, send
//!   `DISABLE_NETWORK all` (without `SAVE_CONFIG`) to stop background scans & save power.
//! - Resume (`ENABLE_NETWORK all` + `REASSOCIATE`) automatically when docked or BLE disconnects.
//! - If `wifi_up` becomes true (user manually joined Wi-Fi from Settings), reset to `Active`.

use anyhow::{ensure, Result};
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub const PAUSE_GRACE_PERIOD: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiPauseAction {
    None,
    PauseScanning,
    ResumeScanning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiPauseState {
    Active,
    Paused,
}

#[derive(Debug)]
pub struct WifiPausePolicy {
    state: WifiPauseState,
    away_since: Option<Instant>,
}

impl Default for WifiPausePolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiPausePolicy {
    pub fn new() -> Self {
        Self {
            state: WifiPauseState::Active,
            away_since: None,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.state == WifiPauseState::Paused
    }

    pub fn update(
        &mut self,
        ble_connected: bool,
        docked: bool,
        wifi_up: bool,
        now: Instant,
    ) -> WifiPauseAction {
        if wifi_up {
            self.away_since = None;
            if self.state == WifiPauseState::Paused {
                self.state = WifiPauseState::Active;
            }
            return WifiPauseAction::None;
        }

        if !ble_connected || docked {
            self.away_since = None;
            if self.state == WifiPauseState::Paused {
                self.state = WifiPauseState::Active;
                return WifiPauseAction::ResumeScanning;
            }
            return WifiPauseAction::None;
        }

        // ble_connected && !docked && !wifi_up
        match self.state {
            WifiPauseState::Paused => WifiPauseAction::None,
            WifiPauseState::Active => {
                let start = *self.away_since.get_or_insert(now);
                if now.duration_since(start) >= PAUSE_GRACE_PERIOD {
                    self.state = WifiPauseState::Paused;
                    WifiPauseAction::PauseScanning
                } else {
                    WifiPauseAction::None
                }
            }
        }
    }
}

pub fn apply_wpa_action(action: WifiPauseAction) {
    match action {
        WifiPauseAction::None => {}
        WifiPauseAction::PauseScanning => {
            if let Err(e) = send_wpa_cmd("DISABLE_NETWORK all") {
                log::warn!("failed to pause wpa_supplicant scanning: {e}");
            } else {
                log::info!("paused wpa_supplicant background scan (BLE tethered away from Wi-Fi)");
            }
        }
        WifiPauseAction::ResumeScanning => {
            if std::path::Path::new("/etc/orb-watch/wifi-disabled").exists() {
                log::info!("skipping wpa_supplicant resume (Wi-Fi manually disabled)");
                return;
            }
            if let Err(e) = send_wpa_cmd("ENABLE_NETWORK all").and_then(|_| send_wpa_cmd("REASSOCIATE")) {
                log::warn!("failed to resume wpa_supplicant scanning: {e}");
            } else {
                log::info!("resumed wpa_supplicant scanning");
            }
        }
    }
}

pub fn is_wpa_completed() -> Option<bool> {
    match send_wpa_cmd("STATUS") {
        Ok(reply) => Some(reply.lines().any(|l| l.trim() == "wpa_state=COMPLETED")),
        Err(_) => None,
    }
}

fn send_wpa_cmd(cmd: &str) -> Result<String> {
    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    let local_path = format!(
        "/run/orb-ble-wpa-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    struct Guard(String);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _guard = Guard(local_path.clone());
    let sock = UnixDatagram::bind(&local_path)?;
    sock.set_read_timeout(Some(Duration::from_secs(2)))?;
    sock.connect("/var/run/wpa_supplicant/wlan0")?;
    sock.send(cmd.as_bytes())?;
    let mut buf = [0u8; 2048];
    let n = sock.recv(&mut buf)?;
    let reply = String::from_utf8_lossy(&buf[..n]);
    ensure!(!reply.starts_with("FAIL"), "wpa_supplicant returned {reply}");
    Ok(reply.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_after_60s_away_and_resumes_on_dock_or_ble_drop() {
        let mut p = WifiPausePolicy::new();
        let t0 = Instant::now();

        assert_eq!(p.update(true, false, false, t0), WifiPauseAction::None);
        assert_eq!(
            p.update(true, false, false, t0 + Duration::from_secs(59)),
            WifiPauseAction::None
        );
        assert!(!p.is_paused());

        assert_eq!(
            p.update(true, false, false, t0 + Duration::from_secs(60)),
            WifiPauseAction::PauseScanning
        );
        assert!(p.is_paused());

        // Docking resumes Wi-Fi scanning immediately
        assert_eq!(
            p.update(true, true, false, t0 + Duration::from_secs(65)),
            WifiPauseAction::ResumeScanning
        );
        assert!(!p.is_paused());

        // Leaving dock requires a fresh 60s grace period
        let t1 = t0 + Duration::from_secs(70);
        assert_eq!(p.update(true, false, false, t1), WifiPauseAction::None);
        assert_eq!(
            p.update(true, false, false, t1 + Duration::from_secs(60)),
            WifiPauseAction::PauseScanning
        );

        // BLE disconnect also resumes scanning
        assert_eq!(
            p.update(false, false, false, t1 + Duration::from_secs(61)),
            WifiPauseAction::ResumeScanning
        );
        assert!(!p.is_paused());
    }

    #[test]
    fn manual_wifi_join_resets_paused_state() {
        let mut p = WifiPausePolicy::new();
        let t0 = Instant::now();
        assert_eq!(p.update(true, false, false, t0), WifiPauseAction::None);
        assert_eq!(
            p.update(true, false, false, t0 + Duration::from_secs(60)),
            WifiPauseAction::PauseScanning
        );
        assert!(p.is_paused());

        // User manually joins Wi-Fi from Settings -> wifi_up becomes true
        assert_eq!(
            p.update(true, false, true, t0 + Duration::from_secs(61)),
            WifiPauseAction::None
        );
        assert!(!p.is_paused());
    }
}
