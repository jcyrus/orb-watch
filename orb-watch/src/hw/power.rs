//! Power, battery, dock detection, Wi-Fi status, and haptics sysfs helpers for SM-R800.

use std::fs;

const AC_ONLINE: &str = "/sys/class/power_supply/ac/online";
const USB_ONLINE: &str = "/sys/class/power_supply/usb/online";
const BAT_CAP: &str = "/sys/class/power_supply/battery/capacity";
const BAT_STATUS: &str = "/sys/class/power_supply/battery/status";
const VIBRATOR: &str = "/sys/class/timed_output/vibrator/enable";

#[derive(Debug, Clone)]
pub struct PowerState {
    pub docked: bool,
    pub battery_pct: u8,
    pub charging_full: bool,
    pub wifi_up: bool,
}

impl Default for PowerState {
    fn default() -> Self {
        Self {
            docked: false,
            battery_pct: 0,
            charging_full: false,
            wifi_up: false,
        }
    }
}

pub fn read_power_state() -> PowerState {
    let docked = read_int(AC_ONLINE) > 0 || read_int(USB_ONLINE) > 0;
    let battery_pct = read_int(BAT_CAP).clamp(0, 100) as u8;
    let status = fs::read_to_string(BAT_STATUS).unwrap_or_default();
    let charging_full = status.trim().eq_ignore_ascii_case("Full");
    let wifi_up = fs::read_to_string("/sys/class/net/wlan0/operstate")
        .map(|s| s.trim() == "up")
        .unwrap_or(false);

    PowerState {
        docked,
        battery_pct,
        charging_full,
        wifi_up,
    }
}

/// Trigger a short haptic click (milliseconds) on the SM-R800 ZTM620 vibration motor.
pub fn vibrate_ms(ms: u32) {
    let _ = fs::write(VIBRATOR, ms.to_string());
}

/// Toggle `bcmdhd` Wi-Fi power save via `iw dev wlan0 set power_save on|off`.
pub async fn set_wifi_power_save(enable: bool) {
    let mode = if enable { "on" } else { "off" };
    match tokio::process::Command::new("iw")
        .args(["dev", "wlan0", "set", "power_save", mode])
        .status()
        .await
    {
        Ok(status) if status.success() => eprintln!("[wifi] power_save={mode}"),
        Ok(status) => eprintln!("[wifi] iw set power_save {mode} exited with {status}"),
        Err(e) => eprintln!("[wifi] iw set power_save {mode} failed: {e}"),
    }
}

fn read_int(path: &str) -> i32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0)
}
