//! Persisted hardware switches, kernel power-saving controls, and Power Saver profile for SM-R800.

use crate::{
    config::Config,
    hw::power::{read_ble_status, BLE_STATUS_PATH},
    wifi,
};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, process::{Command, Stdio}};

pub const BLE_DISABLED_FLAG: &str = "/etc/orb-ble/disabled";
pub const BLE_IDLE_PAUSED_FLAG: &str = "/run/orb-ble/idle-paused";
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const BLE_WAKE_FIFO: &str = "/run/orb-ble/wake.fifo";
pub const GPS_DISABLED_FLAG: &str = "/etc/orb-watch/gps-disabled";
pub const NFC_DISABLED_FLAG: &str = "/etc/orb-watch/nfc-disabled";
pub const SSH_ALWAYS_ON_FLAG: &str = "/etc/orb-watch/ssh-always-on";
pub const DEEP_IDLE_DISABLED_FLAG: &str = "/etc/orb-watch/deep-idle-disabled";
pub const SUSPEND_ENABLED_FLAG: &str = "/etc/orb-watch/suspend-enabled";

const GPS_PWR_EN_PATH: &str = "/sys/class/gps/gps/gps_pwr_en";
const SSP_ENABLE_PATH: &str = "/sys/class/sensors/ssp_sensor/enable";
const DECON_KEEP_PANEL_PATH: &str = "/sys/module/decon/parameters/r800_keep_panel_on";
const PANEL_HLPM_PATH: &str = "/sys/module/panel_samsung_s6e36w3x01/parameters/r800_hlpm";
const PANEL_HLPM_KICK_PATH: &str = "/sys/module/panel_samsung_s6e36w3x01/parameters/r800_hlpm_kick";
const ABOX_RTPM_POWEROFF_PATH: &str = "/sys/module/abox/parameters/r800_rtpm_poweroff";
const ABOX_POWER_CONTROL_PATH: &str = "/sys/devices/platform/14a50000.abox/power/control";
const CPU0_IDLE1_DISABLE_PATH: &str = "/sys/devices/system/cpu/cpu0/cpuidle/state1/disable";
const CPU1_IDLE1_DISABLE_PATH: &str = "/sys/devices/system/cpu/cpu1/cpuidle/state1/disable";
const BAT_CURRENT_NOW_PATH: &str = "/sys/class/power_supply/battery/current_now";
const ABOX_BOOT_SAFE_SECS: f64 = 25.0;

pub const POWER_SAVER_WRIST_BRIGHTNESS: u32 = 64;
pub const POWER_SAVER_SLEEP_SECS: u64 = 5;

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PowerSaverSnapshot {
    pub wifi_enabled: bool,
    pub ble_enabled: bool,
    pub gps_enabled: bool,
    #[serde(default = "default_true")]
    pub nfc_enabled: bool,
    #[serde(default)]
    pub ssh_enabled: bool,
    pub wrist_brightness: u32,
    pub wrist_sleep_secs: u64,
}

fn write_flag(dir: &str, path: &str, enable_flag: bool) -> bool {
    if enable_flag {
        fs::create_dir_all(dir).is_ok() && fs::write(path, b"1\n").is_ok()
    } else {
        fs::remove_file(path).is_ok() || !Path::new(path).exists()
    }
}

pub fn ble_is_enabled() -> bool {
    !Path::new(BLE_DISABLED_FLAG).exists()
}

fn teardown_ble_runtime() {
    let _ = Command::new("killall").arg("orb-ble-tether").status();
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
}

/// Non-blocking wakeup signal for `alpine-init`'s `orb-ble-tether` supervisor FIFO.
#[cfg(target_os = "linux")]
pub fn wake_ble_supervisor() {
    use std::ffi::CString;
    let Ok(cpath) = CString::new(BLE_WAKE_FIFO) else {
        return;
    };
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
    if fd >= 0 {
        let byte = b"1\n";
        unsafe {
            libc::write(fd, byte.as_ptr() as *const libc::c_void, byte.len());
            libc::close(fd);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn wake_ble_supervisor() {}

/// Pause BLE daemon & power down BCM43012 for Auto-Idle without modifying persisted preference.
pub fn suspend_ble_runtime() {
    let _ = write_flag("/run/orb-ble", BLE_IDLE_PAUSED_FLAG, true);
    teardown_ble_runtime();
}

/// Clear transient Auto-Idle pause and wake the `orb-ble-tether` supervisor if BLE is enabled.
pub fn resume_ble_runtime() {
    let _ = write_flag("/run/orb-ble", BLE_IDLE_PAUSED_FLAG, false);
    if ble_is_enabled() {
        wake_ble_supervisor();
    }
}

pub fn set_ble_enabled(enable: bool) -> bool {
    if !enable {
        if !write_flag("/etc/orb-ble", BLE_DISABLED_FLAG, true) {
            return false;
        }
        teardown_ble_runtime();
        true
    } else {
        let ok = write_flag("/etc/orb-ble", BLE_DISABLED_FLAG, false);
        let _ = write_flag("/run/orb-ble", BLE_IDLE_PAUSED_FLAG, false);
        if ok {
            wake_ble_supervisor();
        }
        ok
    }
}

pub fn ble_status_label() -> &'static str {
    if !ble_is_enabled() {
        return "Off";
    }
    let (connected, bonded, _) = read_ble_status(BLE_STATUS_PATH);
    if connected {
        "Tethered"
    } else if bonded {
        "Waiting"
    } else if Path::new(BLE_STATUS_PATH).exists() {
        "Advertising"
    } else {
        "Starting"
    }
}

pub fn gps_hub_enabled() -> bool {
    !Path::new(GPS_DISABLED_FLAG).exists()
}

pub fn gps_pwr_active() -> Option<bool> {
    fs::read_to_string(GPS_PWR_EN_PATH)
        .ok()
        .map(|s| s.trim() == "1")
}

/// Put the BCM47758 GNSS + SSP sensor hub into standby (`gps_pwr_en=0`, `ssp enable=0`).
pub fn force_gps_standby() {
    let _ = fs::write(SSP_ENABLE_PATH, b"0\n");
    let _ = fs::write(GPS_PWR_EN_PATH, b"0\n");
}

pub fn set_gps_hub_enabled(enable: bool) -> bool {
    if !enable {
        if !write_flag("/etc/orb-watch", GPS_DISABLED_FLAG, true) {
            return false;
        }
        let _ = Command::new("killall")
            .args(["orb-sensor-session", "lhd"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        force_gps_standby();
        true
    } else {
        write_flag("/etc/orb-watch", GPS_DISABLED_FLAG, false)
    }
}

pub fn gps_status_label() -> &'static str {
    if !gps_hub_enabled() {
        "Off"
    } else if gps_pwr_active() == Some(true) {
        "Active"
    } else {
        "Standby"
    }
}

pub fn ssh_always_on() -> bool {
    Path::new(SSH_ALWAYS_ON_FLAG).exists()
}

pub fn dropbear_running() -> bool {
    Command::new("pidof")
        .arg("dropbear")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Start Dropbear transiently for Update Mode without creating any persistent boot flag.
/// Uses `.status()` because Dropbear daemonizes itself without `-F` (reaping the parent cleanly).
pub fn start_dropbear_transient() -> bool {
    if dropbear_running() {
        return true;
    }
    let _ = fs::create_dir_all("/etc/dropbear");
    let stderr = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/dropbear.log")
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    Command::new("dropbear")
        .args(["-R", "-s", "-E", "-p", "22"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Stop Dropbear transiently when leaving Update Mode.
pub fn stop_dropbear_transient() -> bool {
    let ok = Command::new("killall")
        .arg("dropbear")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok || !dropbear_running()
}

pub fn parse_uptime_secs(raw: &str) -> Option<f64> {
    raw.split_whitespace().next()?.parse::<f64>().ok()
}

pub fn read_uptime_secs() -> Option<f64> {
    let raw = fs::read_to_string("/proc/uptime").ok()?;
    parse_uptime_secs(&raw)
}

pub fn normalize_current_ma(raw: i64) -> i32 {
    if raw.abs() > 10_000 {
        (raw / 1000) as i32
    } else {
        raw as i32
    }
}

pub fn battery_current_ma() -> Option<i32> {
    let raw = fs::read_to_string(BAT_CURRENT_NOW_PATH)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())?;
    Some(normalize_current_ma(raw))
}

pub fn deep_idle_enabled() -> bool {
    !Path::new(DEEP_IDLE_DISABLED_FLAG).exists()
}

/// Enable/disable ABOX runtime PM power-off (safe only after Calliope DSP finishes booting ~16 s).
pub fn apply_abox_rtpm(enable: bool) {
    if enable {
        let _ = fs::write(ABOX_RTPM_POWEROFF_PATH, b"1\n");
        let _ = fs::write(ABOX_POWER_CONTROL_PATH, b"on\n");
        let _ = fs::write(ABOX_POWER_CONTROL_PATH, b"auto\n");
    } else {
        let _ = fs::write(ABOX_RTPM_POWEROFF_PATH, b"0\n");
        let _ = fs::write(ABOX_POWER_CONTROL_PATH, b"on\n");
    }
}

/// Toggle SM-R800 panel driver hardware HLPM mode (`r800_hlpm`).
/// `false` (default) keeps clean normal-mode AID/ELVSS level 0 in `DOZE_SUSPEND`.
pub fn apply_aod_hlpm(enable: bool) {
    let val = if enable { b"Y\n" } else { b"N\n" };
    let _ = fs::write(PANEL_HLPM_PATH, val);
}

/// Trigger a full HLPM exit + re-entry kick (`2`) while `dsim->state == DSIM_STATE_DOZE`
/// to prevent the SM-R800 hardware HLPM 1–2 min fade quirk.
pub fn kick_aod_hlpm() {
    let _ = fs::write(PANEL_HLPM_KICK_PATH, b"2\n");
}

/// Apply panel power-down (`r800_keep_panel_on=0`), CPU state1, and uptime-guarded ABOX runtime PM.
pub fn apply_deep_idle(enable: bool) {
    let keep_panel = if enable { b"0\n" } else { b"1\n" };
    let cpu_idle_disable = if enable { b"0\n" } else { b"1\n" };

    let _ = fs::write(DECON_KEEP_PANEL_PATH, keep_panel);
    let _ = fs::write(CPU0_IDLE1_DISABLE_PATH, cpu_idle_disable);
    let _ = fs::write(CPU1_IDLE1_DISABLE_PATH, cpu_idle_disable);

    if enable {
        let uptime = read_uptime_secs().unwrap_or(0.0);
        if uptime >= ABOX_BOOT_SAFE_SECS {
            apply_abox_rtpm(true);
        } else {
            let wait_secs = (ABOX_BOOT_SAFE_SECS - uptime).ceil().max(1.0) as u64;
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(wait_secs));
                if deep_idle_enabled() {
                    apply_abox_rtpm(true);
                }
            });
        }
    } else {
        apply_abox_rtpm(false);
    }
}

pub fn set_deep_idle_enabled(enable: bool) -> bool {
    if !write_flag("/etc/orb-watch", DEEP_IDLE_DISABLED_FLAG, !enable) {
        return false;
    }
    apply_deep_idle(enable);
    true
}

pub fn suspend_ram_enabled() -> bool {
    Path::new(SUSPEND_ENABLED_FLAG).exists()
}

pub fn set_suspend_ram_enabled(enable: bool) -> bool {
    write_flag("/etc/orb-watch", SUSPEND_ENABLED_FLAG, enable)
}

pub fn nfc_enabled() -> bool {
    !Path::new(NFC_DISABLED_FLAG).exists()
}

pub fn set_nfc_enabled(enable: bool) -> bool {
    if !enable {
        if !write_flag("/etc/orb-watch", NFC_DISABLED_FLAG, true) {
            return false;
        }
        crate::hw::nfc::force_nfc_power_off();
        true
    } else {
        write_flag("/etc/orb-watch", NFC_DISABLED_FLAG, false)
    }
}

pub fn nfc_status_label() -> &'static str {
    if !nfc_enabled() {
        "Off"
    } else if Path::new("/sys/class/nfc").exists() || Path::new("/dev/sec-nfc").exists() {
        "Driver present"
    } else if Path::new("/dev/i2c-4").exists() && Path::new("/sys/bus/i2c/devices/4-002b").exists() {
        "Standby (NCI)"
    } else {
        "Off (no driver)"
    }
}

pub fn wlan_ip_label() -> String {
    let Ok(out) = Command::new("ip")
        .args(["-4", "-o", "addr", "show", "wlan0"])
        .output()
    else {
        return "None".into();
    };
    if !out.status.success() {
        return "None".into();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_ip_addr_output(&text).unwrap_or_else(|| "None".into())
}

fn parse_ip_addr_output(out: &str) -> Option<String> {
    let mut parts = out.split_whitespace();
    while let Some(tok) = parts.next() {
        if tok == "inet" {
            return parts
                .next()
                .and_then(|cidr| cidr.split('/').next())
                .map(ToString::to_string);
        }
    }
    None
}

/// Apply Power Saver display caps to `Config` while capturing a pure snapshot.
pub fn apply_power_saver_to_config(
    cfg: &mut Config,
    wifi_enabled: bool,
    ble_enabled: bool,
    gps_enabled: bool,
    nfc_enabled: bool,
    ssh_enabled: bool,
) -> PowerSaverSnapshot {
    let snap = PowerSaverSnapshot {
        wifi_enabled,
        ble_enabled,
        gps_enabled,
        nfc_enabled,
        ssh_enabled,
        wrist_brightness: cfg.display.wrist_brightness,
        wrist_sleep_secs: cfg.display.wrist_sleep_secs,
    };
    cfg.display.wrist_brightness = cfg
        .display
        .wrist_brightness
        .clamp(5, POWER_SAVER_WRIST_BRIGHTNESS);
    cfg.display.wrist_sleep_secs = POWER_SAVER_SLEEP_SECS;
    snap
}

/// Restore display fields from a previously captured `PowerSaverSnapshot`.
pub fn restore_power_saver_config(cfg: &mut Config, snap: &PowerSaverSnapshot) {
    cfg.display.wrist_brightness = snap.wrist_brightness.clamp(5, 255);
    cfg.display.wrist_sleep_secs = snap.wrist_sleep_secs.clamp(5, 300);
}

pub fn toggle_power_saver(
    enable: bool,
    cfg: &mut Config,
    snapshot: &mut Option<PowerSaverSnapshot>,
) -> bool {
    if enable {
        if snapshot.is_some() {
            return true;
        }
        let snap = apply_power_saver_to_config(
            cfg,
            wifi::is_enabled(),
            ble_is_enabled(),
            gps_hub_enabled(),
            nfc_enabled(),
            ssh_always_on(),
        );
        let _ = wifi::set_enabled(false);
        let _ = set_ble_enabled(false);
        let _ = set_gps_hub_enabled(false);
        let _ = set_nfc_enabled(false);
        *snapshot = Some(snap);
        true
    } else {
        let Some(snap) = snapshot.take() else {
            return true;
        };
        restore_power_saver_config(cfg, &snap);
        if snap.wifi_enabled {
            let _ = wifi::set_enabled(true);
        }
        if snap.ble_enabled {
            let _ = set_ble_enabled(true);
        }
        if snap.gps_enabled {
            let _ = set_gps_hub_enabled(true);
        }
        if snap.nfc_enabled {
            let _ = set_nfc_enabled(true);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_saver_snapshot_and_restore_roundtrip() {
        let mut cfg = Config::default();
        cfg.display.wrist_brightness = 140;
        cfg.display.wrist_sleep_secs = 15;

        let snap = apply_power_saver_to_config(&mut cfg, true, false, true, true, true);
        assert_eq!(cfg.display.wrist_brightness, POWER_SAVER_WRIST_BRIGHTNESS);
        assert_eq!(cfg.display.wrist_sleep_secs, POWER_SAVER_SLEEP_SECS);
        assert_eq!(
            snap,
            PowerSaverSnapshot {
                wifi_enabled: true,
                ble_enabled: false,
                gps_enabled: true,
                nfc_enabled: true,
                ssh_enabled: true,
                wrist_brightness: 140,
                wrist_sleep_secs: 15,
            }
        );

        restore_power_saver_config(&mut cfg, &snap);
        assert_eq!(cfg.display.wrist_brightness, 140);
        assert_eq!(cfg.display.wrist_sleep_secs, 15);
    }

    #[test]
    fn power_saver_preserves_already_dimmer_brightness() {
        let mut cfg = Config::default();
        cfg.display.wrist_brightness = 30;
        let snap = apply_power_saver_to_config(&mut cfg, false, false, false, false, false);
        assert_eq!(cfg.display.wrist_brightness, 30);
        assert_eq!(snap.wrist_brightness, 30);
    }

    #[test]
    fn nfc_reports_no_driver_on_host_or_r800() {
        assert_eq!(nfc_status_label(), "Off (no driver)");
    }

    #[test]
    fn parses_ip_addr_output_cleanly() {
        let sample = "3: wlan0    inet 192.168.1.42/24 brd 192.168.1.255 scope global wlan0\n";
        assert_eq!(parse_ip_addr_output(sample).as_deref(), Some("192.168.1.42"));
        assert_eq!(parse_ip_addr_output(""), None);
    }

    #[test]
    fn parses_uptime_and_normalizes_battery_current() {
        assert_eq!(parse_uptime_secs("42.35 81.10\n"), Some(42.35));
        assert_eq!(parse_uptime_secs(""), None);
        assert_eq!(normalize_current_ma(-15_400), -15);
        assert_eq!(normalize_current_ma(250_000), 250);
        assert_eq!(normalize_current_ma(-14), -14);
    }
}
