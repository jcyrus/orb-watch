//! Transient "Ready for Update" (Update Mode) state persisted on `/run` tmpfs.
//!
//! Uses monotonic `/proc/uptime` seconds so NTP jumps cannot expire an active update window,
//! survives `orb-watch` restarts during `./orb-watch/deploy.sh`, and clears automatically on reboot.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Instant,
};

#[allow(dead_code)]
pub const UPDATE_MODE_DIR: &str = "/run/orb-watch";
pub const UPDATE_MODE_PATH: &str = "/run/orb-watch/update-mode";
pub const UPDATE_PROGRESS_PATH: &str = "/run/orb-watch/update-progress";
#[allow(dead_code)]
pub const DEFAULT_UPDATE_MODE_TIMEOUT_SECS: u64 = 900;

const MIN_TIMEOUT_SECS: u64 = 60;
const ACTIVITY_PERSIST_INTERVAL_SECS: u64 = 30;
const DONE_PROGRESS_HOLD_SECS: u64 = 8;
const STALE_PROGRESS_TIMEOUT_SECS: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateModeRecord {
    pub started_uptime_secs: u64,
    pub last_activity_uptime_secs: u64,
    pub timeout_secs: u64,
    pub restore_wifi_off: bool,
    pub leave_dropbear_running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProgress {
    pub percent: Option<u8>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateModeSnapshot {
    pub wifi_up: bool,
    pub ip: String,
    pub ssh_connected: bool,
    pub remaining_secs: u64,
    pub timeout_secs: u64,
    pub progress: Option<UpdateProgress>,
    pub tick: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateModeTick {
    Inactive,
    Active,
    TimedOut,
}

/// Parse `/run/orb-watch/update-progress` payload (e.g. `"30 Uploading orb-watch"` or `"Restarting"`).
pub fn parse_progress_str(raw: &str) -> Option<UpdateProgress> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut parts = line.splitn(2, char::is_whitespace);
    if let Some(first) = parts.next() {
        if let Ok(pct) = first.parse::<u8>() {
            if pct <= 100 {
                let rest = parts.next().map(str::trim).unwrap_or("");
                let label = if rest.is_empty() {
                    format!("Updating {pct}%")
                } else {
                    rest.to_string()
                };
                return Some(UpdateProgress {
                    percent: Some(pct),
                    label,
                });
            }
        }
    }
    Some(UpdateProgress {
        percent: None,
        label: line.to_string(),
    })
}

/// Format seconds remaining as `MM:SS`.
pub fn format_countdown(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Return monotonic uptime seconds from `/proc/uptime` (falling back to process monotonic clock).
pub fn uptime_secs_now() -> u64 {
    if let Some(secs) = crate::hw::switches::read_uptime_secs() {
        return secs.max(0.0) as u64;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> bool {
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, bytes).is_err() {
        return false;
    }
    fs::rename(&tmp, path).is_ok()
}

pub struct UpdateModeManager {
    state_path: PathBuf,
    progress_path: PathBuf,
    record: Option<UpdateModeRecord>,
    ssh_connected: bool,
    last_persisted_uptime: u64,
    progress: Option<UpdateProgress>,
    progress_seen_raw: Option<String>,
    progress_updated_uptime: u64,
}

impl Default for UpdateModeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateModeManager {
    pub fn new() -> Self {
        Self::with_paths(
            PathBuf::from(UPDATE_MODE_PATH),
            PathBuf::from(UPDATE_PROGRESS_PATH),
        )
    }

    pub fn with_paths(state_path: PathBuf, progress_path: PathBuf) -> Self {
        Self {
            state_path,
            progress_path,
            record: None,
            ssh_connected: false,
            last_persisted_uptime: 0,
            progress: None,
            progress_seen_raw: None,
            progress_updated_uptime: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.record.is_some()
    }

    pub fn ssh_connected(&self) -> bool {
        self.ssh_connected
    }

    pub fn has_live_animation(&self, wifi_up: bool, ip: &str) -> bool {
        !wifi_up
            || ip == "None"
            || self.ssh_connected
            || self
                .progress
                .as_ref()
                .is_some_and(|p| p.percent.is_none_or(|v| v < 100))
    }

    pub fn remaining_secs(&self, now_uptime: u64) -> u64 {
        let Some(rec) = self.record.as_ref() else {
            return 0;
        };
        let elapsed = now_uptime.saturating_sub(rec.last_activity_uptime_secs);
        rec.timeout_secs.saturating_sub(elapsed)
    }

    #[allow(dead_code)]
    pub fn timeout_secs(&self) -> u64 {
        self.record
            .as_ref()
            .map(|r| r.timeout_secs)
            .unwrap_or(DEFAULT_UPDATE_MODE_TIMEOUT_SECS)
    }

    fn persist_record(&mut self, now_uptime: u64) {
        if let Some(rec) = self.record.as_ref() {
            if let Ok(json) = serde_json::to_vec(rec) {
                if write_atomic(&self.state_path, &json) {
                    self.last_persisted_uptime = now_uptime;
                }
            }
        }
    }

    /// Restore an unexpired session from `/run/orb-watch/update-mode` after an `orb-watch` restart.
    pub fn restore_on_startup(&mut self, now_uptime: u64) -> bool {
        let Ok(raw) = fs::read_to_string(&self.state_path) else {
            return false;
        };
        let Ok(mut rec) = serde_json::from_str::<UpdateModeRecord>(&raw) else {
            let _ = fs::remove_file(&self.state_path);
            let _ = fs::remove_file(&self.progress_path);
            return false;
        };
        rec.timeout_secs = rec.timeout_secs.max(MIN_TIMEOUT_SECS);
        if now_uptime.saturating_sub(rec.last_activity_uptime_secs) >= rec.timeout_secs {
            let _ = fs::remove_file(&self.state_path);
            let _ = fs::remove_file(&self.progress_path);
            return false;
        }
        rec.last_activity_uptime_secs = now_uptime;
        self.record = Some(rec);
        self.persist_record(now_uptime);
        true
    }

    /// Activate Update Mode state in tmpfs (or refresh activity if already active).
    pub fn activate_state(
        &mut self,
        now_uptime: u64,
        timeout_secs: u64,
        restore_wifi_off: bool,
        leave_dropbear_running: bool,
    ) {
        if let Some(rec) = self.record.as_mut() {
            rec.last_activity_uptime_secs = now_uptime;
            rec.timeout_secs = timeout_secs.max(MIN_TIMEOUT_SECS);
            self.persist_record(now_uptime);
            return;
        }
        let rec = UpdateModeRecord {
            started_uptime_secs: now_uptime,
            last_activity_uptime_secs: now_uptime,
            timeout_secs: timeout_secs.max(MIN_TIMEOUT_SECS),
            restore_wifi_off,
            leave_dropbear_running,
        };
        self.record = Some(rec);
        self.ssh_connected = false;
        self.progress = None;
        self.progress_seen_raw = None;
        self.progress_updated_uptime = now_uptime;
        let _ = fs::remove_file(&self.progress_path);
        self.persist_record(now_uptime);
    }

    /// Poll deploy stage progress and SSH session activity; returns `TimedOut` after inactivity.
    pub fn tick(&mut self, now_uptime: u64, ssh_connected: bool) -> UpdateModeTick {
        if self.record.is_none() {
            return UpdateModeTick::Inactive;
        }

        let mut progress_refreshed = false;
        if let Ok(raw) = fs::read_to_string(&self.progress_path) {
            if self.progress_seen_raw.as_deref() != Some(raw.as_str()) {
                if let Some(parsed) = parse_progress_str(&raw) {
                    self.progress = Some(parsed);
                    self.progress_seen_raw = Some(raw);
                    self.progress_updated_uptime = now_uptime;
                    progress_refreshed = true;
                }
            }
        } else if self.progress.is_some() {
            self.progress = None;
            self.progress_seen_raw = None;
        }

        if let Some(prog) = self.progress.as_ref() {
            let age = now_uptime.saturating_sub(self.progress_updated_uptime);
            let done_expired = prog.percent == Some(100) && age >= DONE_PROGRESS_HOLD_SECS;
            let stale_expired =
                prog.percent != Some(100) && !ssh_connected && age >= STALE_PROGRESS_TIMEOUT_SECS;
            if done_expired || stale_expired {
                self.progress = None;
                self.progress_seen_raw = None;
                let _ = fs::remove_file(&self.progress_path);
            }
        }

        let edge = ssh_connected != self.ssh_connected;
        self.ssh_connected = ssh_connected;

        let mut should_persist = false;
        let mut timed_out = false;
        if let Some(rec) = self.record.as_mut() {
            if progress_refreshed {
                rec.last_activity_uptime_secs = now_uptime;
                should_persist = true;
            }
            if ssh_connected {
                rec.last_activity_uptime_secs = now_uptime;
                if edge
                    || now_uptime.saturating_sub(self.last_persisted_uptime)
                        >= ACTIVITY_PERSIST_INTERVAL_SECS
                {
                    should_persist = true;
                }
            } else if edge {
                rec.last_activity_uptime_secs = now_uptime;
                should_persist = true;
            } else if now_uptime.saturating_sub(rec.last_activity_uptime_secs) >= rec.timeout_secs {
                timed_out = true;
            }
        }

        if should_persist {
            self.persist_record(now_uptime);
        }

        if timed_out {
            UpdateModeTick::TimedOut
        } else {
            UpdateModeTick::Active
        }
    }

    /// Clear tmpfs state and progress files and return the prior record for runtime teardown.
    pub fn deactivate_state(&mut self) -> Option<UpdateModeRecord> {
        let _ = fs::remove_file(&self.state_path);
        let _ = fs::remove_file(&self.progress_path);
        self.ssh_connected = false;
        self.progress = None;
        self.progress_seen_raw = None;
        self.last_persisted_uptime = 0;
        self.record.take()
    }

    pub fn snapshot(
        &self,
        now_uptime: u64,
        wifi_up: bool,
        ip: String,
        tick: u32,
    ) -> UpdateModeSnapshot {
        let timeout_secs = self
            .record
            .as_ref()
            .map(|r| r.timeout_secs)
            .unwrap_or(DEFAULT_UPDATE_MODE_TIMEOUT_SECS);
        UpdateModeSnapshot {
            wifi_up,
            ip,
            ssh_connected: self.ssh_connected,
            remaining_secs: self.remaining_secs(now_uptime),
            timeout_secs,
            progress: self.progress.clone(),
            tick,
        }
    }
}

/// Bring up transient Wi-Fi (if not already connected) and start Dropbear on port 22.
pub fn start_runtime_services() {
    crate::wifi::ensure_transient_up();
    let _ = crate::hw::switches::start_dropbear_transient();
}

/// Tear down transient Dropbear and Wi-Fi according to the saved pre-Update-Mode state.
pub fn stop_runtime_services(rec: &UpdateModeRecord) {
    if !rec.leave_dropbear_running && !crate::hw::switches::ssh_always_on() {
        let _ = crate::hw::switches::stop_dropbear_transient();
    }
    if rec.restore_wifi_off && !crate::wifi::is_enabled() {
        crate::wifi::teardown_transient();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_paths(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "orb-update-mode-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let state = dir.join("update-mode");
        let progress = dir.join("update-progress");
        (dir, state, progress)
    }

    #[test]
    fn record_persists_survives_restart_and_refreshes_activity() {
        let (dir, state, progress) = temp_paths("restart");
        let mut mgr = UpdateModeManager::with_paths(state.clone(), progress.clone());
        mgr.activate_state(100, 900, true, false);
        assert!(state.exists());
        assert!(mgr.is_active());
        assert_eq!(mgr.remaining_secs(100), 900);

        // Simulate orb-watch restart 400s later
        let mut restarted = UpdateModeManager::with_paths(state.clone(), progress.clone());
        assert!(restarted.restore_on_startup(500));
        assert!(restarted.is_active());
        // Restart refreshes last_activity_uptime_secs to 500
        assert_eq!(restarted.remaining_secs(500), 900);
        assert_eq!(restarted.remaining_secs(600), 800);

        let rec = restarted.deactivate_state().expect("record returned");
        assert!(rec.restore_wifi_off);
        assert!(!rec.leave_dropbear_running);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn expired_record_on_startup_cleans_up() {
        let (dir, state, progress) = temp_paths("expired");
        let mut mgr = UpdateModeManager::with_paths(state.clone(), progress.clone());
        mgr.activate_state(100, 900, false, true);
        let _ = fs::write(&progress, "30 Uploading orb-watch\n");

        let mut restarted = UpdateModeManager::with_paths(state.clone(), progress.clone());
        assert!(!restarted.restore_on_startup(1000));
        assert!(!restarted.is_active());
        assert!(!state.exists());
        assert!(!progress.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn ssh_connected_pauses_countdown_and_disconnect_resets_window() {
        let (dir, state, progress) = temp_paths("ssh-pause");
        let mut mgr = UpdateModeManager::with_paths(state.clone(), progress.clone());
        mgr.activate_state(100, 900, false, false);

        assert_eq!(mgr.tick(200, false), UpdateModeTick::Active);
        assert_eq!(mgr.remaining_secs(200), 800);

        // SSH connects -> pauses countdown and refreshes activity
        assert_eq!(mgr.tick(205, true), UpdateModeTick::Active);
        assert_eq!(mgr.tick(2000, true), UpdateModeTick::Active);
        assert_eq!(mgr.remaining_secs(2000), 900);
        assert!(mgr.ssh_connected());

        // SSH disconnects -> full 900s window from disconnect time (2010)
        assert_eq!(mgr.tick(2010, false), UpdateModeTick::Active);
        assert_eq!(mgr.remaining_secs(2010), 900);
        assert_eq!(mgr.remaining_secs(2500), 410);
        assert_eq!(mgr.tick(2909, false), UpdateModeTick::Active);
        assert_eq!(mgr.tick(2910, false), UpdateModeTick::TimedOut);

        let _ = mgr.deactivate_state();
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn inactivity_triggers_timed_out_and_deactivate_cleans_files() {
        let (dir, state, progress) = temp_paths("timeout");
        let mut mgr = UpdateModeManager::with_paths(state.clone(), progress.clone());
        mgr.activate_state(50, 900, true, false);

        assert_eq!(mgr.tick(949, false), UpdateModeTick::Active);
        assert_eq!(mgr.tick(950, false), UpdateModeTick::TimedOut);

        // Progress file activity extends the timeout window from the time it is observed
        let _ = fs::write(&progress, "50 Uploading\n");
        assert_eq!(mgr.tick(960, false), UpdateModeTick::Active);
        assert_eq!(mgr.tick(1859, false), UpdateModeTick::Active);
        assert_eq!(mgr.tick(1860, false), UpdateModeTick::TimedOut);

        let rec = mgr.deactivate_state().expect("active record");
        assert!(rec.restore_wifi_off);
        assert!(!mgr.is_active());
        assert!(!state.exists());
        assert!(!progress.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn progress_file_parses_updates_and_auto_clears_after_completion_or_stale() {
        assert_eq!(
            parse_progress_str("30 Uploading orb-watch\n"),
            Some(UpdateProgress {
                percent: Some(30),
                label: "Uploading orb-watch".into()
            })
        );
        assert_eq!(
            parse_progress_str("100\n"),
            Some(UpdateProgress {
                percent: Some(100),
                label: "Updating 100%".into()
            })
        );
        assert_eq!(
            parse_progress_str("Restarting daemon\n"),
            Some(UpdateProgress {
                percent: None,
                label: "Restarting daemon".into()
            })
        );
        assert_eq!(parse_progress_str("  \n"), None);

        let (dir, state, progress) = temp_paths("progress");
        let mut mgr = UpdateModeManager::with_paths(state, progress.clone());
        mgr.activate_state(10, 900, false, false);

        // Stale non-100 progress clears after 20s without SSH
        let _ = fs::write(&progress, "40 Uploading\n");
        assert_eq!(mgr.tick(20, false), UpdateModeTick::Active);
        assert!(mgr.progress.is_some());
        assert!(mgr.has_live_animation(true, "192.168.1.42"));
        assert_eq!(mgr.tick(40, false), UpdateModeTick::Active);
        assert!(mgr.progress.is_none());
        assert!(!progress.exists());

        // 100% completion holds for 8s then clears
        let _ = fs::write(&progress, "100 orb-watch updated\n");
        assert_eq!(mgr.tick(50, false), UpdateModeTick::Active);
        assert_eq!(mgr.progress.as_ref().and_then(|p| p.percent), Some(100));
        assert!(!mgr.has_live_animation(true, "192.168.1.42"));
        assert_eq!(mgr.tick(57, false), UpdateModeTick::Active);
        assert!(mgr.progress.is_some());
        assert_eq!(mgr.tick(58, false), UpdateModeTick::Active);
        assert!(mgr.progress.is_none());
        assert!(!progress.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn format_countdown_formats_mm_ss() {
        assert_eq!(format_countdown(900), "15:00");
        assert_eq!(format_countdown(65), "01:05");
        assert_eq!(format_countdown(0), "00:00");
    }
}
