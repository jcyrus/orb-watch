//! Power, battery, dock detection, Wi-Fi status, haptics, and low-battery shutdown for SM-R800.

use std::fs;
use std::time::Duration;

const AC_ONLINE: &str = "/sys/class/power_supply/ac/online";
const USB_ONLINE: &str = "/sys/class/power_supply/usb/online";
const BAT_CAP: &str = "/sys/class/power_supply/battery/capacity";
const BAT_STATUS: &str = "/sys/class/power_supply/battery/status";
const BAT_VOLTAGE: &str = "/sys/class/power_supply/battery/voltage_now";
const VIBRATOR: &str = "/sys/class/timed_output/vibrator/enable";
pub const BLE_STATUS_PATH: &str = "/run/orb-ble/status.json";

/// Test hook: write `"<pct> [<millivolts>]"` here (tmpfs, cleared on reboot) to simulate battery
/// readings, e.g. `echo "6 3700" > /tmp/orb-watch-fake-battery`. Delete the file to stop.
const FAKE_BATTERY: &str = "/tmp/orb-watch-fake-battery";

/// Warn with a banner + haptic at or below this percentage.
pub const LOW_PCT: u8 = 10;
/// Refuse Push-to-Talk (Wi-Fi TX + speaker amp current spikes) at or below this percentage.
pub const NO_AI_PCT: u8 = 7;
/// Graceful shutdown at or below this percentage.
pub const CRITICAL_PCT: u8 = 4;
/// Graceful shutdown below this cell voltage regardless of the reported percentage.
pub const CRITICAL_MV: u32 = 3450;

#[derive(Debug, Clone, Default)]
pub struct PowerState {
    pub docked: bool,
    pub battery_pct: u8,
    /// False when the fuel gauge capacity could not be read (never treated as 0%).
    pub battery_known: bool,
    /// Cell voltage in millivolts, 0 when unavailable.
    pub voltage_mv: u32,
    pub charging_full: bool,
    pub wifi_up: bool,
    pub ble_up: bool,
    pub ble_l2cap_open: bool,
    pub ble_bonded: bool,
}

impl PowerState {
    /// True when the watch has internet reachability via either Wi-Fi or BLE tethering.
    pub fn net_up(&self) -> bool {
        self.wifi_up || self.ble_up
    }
}

#[derive(Debug, Clone, Copy, serde::Deserialize, Default)]
pub struct BleStatusSnapshot {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub l2cap_open: bool,
    #[serde(default)]
    pub bonded: bool,
    #[serde(default)]
    pub updated_epoch_ms: u64,
}

pub fn parse_ble_status_str(raw: &str, now_epoch_ms: u64) -> (bool, bool, bool) {
    let Ok(s) = serde_json::from_str::<BleStatusSnapshot>(raw) else {
        return (false, false, false);
    };
    let same_era = (now_epoch_ms >= 1_700_000_000_000) == (s.updated_epoch_ms >= 1_700_000_000_000);
    let fresh = !same_era || now_epoch_ms.abs_diff(s.updated_epoch_ms) <= 30_000;
    let connected = s.connected && fresh;
    (connected, s.bonded, connected && s.l2cap_open)
}

pub fn read_ble_status(path: &str) -> (bool, bool, bool) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (false, false, false);
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    parse_ble_status_str(&raw, now_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BatteryLevel {
    Ok,
    Low,
    NoAi,
    Critical,
}

pub fn read_power_state() -> PowerState {
    let docked = read_int(AC_ONLINE).unwrap_or(0) > 0 || read_int(USB_ONLINE).unwrap_or(0) > 0;
    let mut capacity = read_int(BAT_CAP);
    let mut voltage_mv = read_int(BAT_VOLTAGE)
        .filter(|uv| *uv > 0)
        .map(|uv| (uv / 1000) as u32)
        .unwrap_or(0);

    if let Ok(fake) = fs::read_to_string(FAKE_BATTERY) {
        let mut parts = fake.split_whitespace();
        if let Some(pct) = parts.next().and_then(|s| s.parse::<i64>().ok()) {
            capacity = Some(pct);
        }
        if let Some(mv) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
            voltage_mv = mv;
        }
    }

    let status = fs::read_to_string(BAT_STATUS).unwrap_or_default();
    let charging_full = status.trim().eq_ignore_ascii_case("Full");
    let wifi_up = fs::read_to_string("/sys/class/net/wlan0/operstate")
        .map(|s| s.trim() == "up")
        .unwrap_or(false);
    let (ble_up, ble_bonded, ble_l2cap_open) = read_ble_status(BLE_STATUS_PATH);

    PowerState {
        docked,
        battery_pct: capacity.unwrap_or(0).clamp(0, 100) as u8,
        battery_known: capacity.is_some(),
        voltage_mv,
        charging_full,
        wifi_up,
        ble_up,
        ble_l2cap_open,
        ble_bonded,
    }
}

/// Classify battery state. Always `Ok` while docked/charging or when no reading is available.
pub fn battery_level(p: &PowerState) -> BatteryLevel {
    if p.docked {
        return BatteryLevel::Ok;
    }
    let pct_critical = p.battery_known && p.battery_pct <= CRITICAL_PCT;
    let mv_critical = p.voltage_mv > 0 && p.voltage_mv < CRITICAL_MV;
    if pct_critical || mv_critical {
        BatteryLevel::Critical
    } else if p.battery_known && p.battery_pct <= NO_AI_PCT {
        BatteryLevel::NoAi
    } else if p.battery_known && p.battery_pct <= LOW_PCT {
        BatteryLevel::Low
    } else {
        BatteryLevel::Ok
    }
}

/// Flush and protect the root filesystem, then cut power. Never returns.
pub fn graceful_poweroff() -> ! {
    eprintln!("[power] critical battery: syncing, remounting / read-only, powering off");
    unsafe { libc::sync() };
    let remounted = std::process::Command::new("mount")
        .args(["-o", "remount,ro", "/"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !remounted {
        eprintln!("[power] remount ro failed; using sysrq emergency sync + remount");
        let _ = fs::write("/proc/sysrq-trigger", "s");
        let _ = fs::write("/proc/sysrq-trigger", "u");
        std::thread::sleep(Duration::from_millis(800));
    }
    unsafe {
        libc::sync();
        #[cfg(target_os = "linux")]
        libc::reboot(libc::RB_POWER_OFF);
    }
    eprintln!("[power] reboot(RB_POWER_OFF) returned; halting event loop");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// Trigger a short haptic click (milliseconds) on the SM-R800 ZTM620 vibration motor.
pub fn vibrate_ms(ms: u32) {
    let _ = fs::write(VIBRATOR, ms.to_string());
}

/// Trigger a non-critical UI/PTT haptic click only when haptics are enabled in settings.
pub fn vibrate_ui_ms(ms: u32, haptics_enabled: bool) {
    if haptics_enabled {
        vibrate_ms(ms);
    }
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

fn read_int(path: &str) -> Option<i64> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pct: u8, known: bool, mv: u32, docked: bool) -> PowerState {
        PowerState {
            docked,
            battery_pct: pct,
            battery_known: known,
            voltage_mv: mv,
            ..PowerState::default()
        }
    }

    #[test]
    fn healthy_battery_is_ok() {
        assert_eq!(battery_level(&state(80, true, 3950, false)), BatteryLevel::Ok);
        assert_eq!(battery_level(&state(11, true, 3700, false)), BatteryLevel::Ok);
    }

    #[test]
    fn percentage_tiers() {
        assert_eq!(battery_level(&state(10, true, 3700, false)), BatteryLevel::Low);
        assert_eq!(battery_level(&state(8, true, 3700, false)), BatteryLevel::Low);
        assert_eq!(battery_level(&state(7, true, 3700, false)), BatteryLevel::NoAi);
        assert_eq!(battery_level(&state(5, true, 3700, false)), BatteryLevel::NoAi);
        assert_eq!(battery_level(&state(4, true, 3700, false)), BatteryLevel::Critical);
        assert_eq!(battery_level(&state(0, true, 3700, false)), BatteryLevel::Critical);
    }

    #[test]
    fn low_voltage_is_critical_even_with_high_percentage() {
        assert_eq!(battery_level(&state(40, true, 3449, false)), BatteryLevel::Critical);
        assert_eq!(battery_level(&state(40, true, 3450, false)), BatteryLevel::Ok);
    }

    #[test]
    fn docked_is_always_ok() {
        assert_eq!(battery_level(&state(1, true, 3300, true)), BatteryLevel::Ok);
    }

    #[test]
    fn unreadable_gauge_never_triggers_shutdown() {
        assert_eq!(battery_level(&state(0, false, 0, false)), BatteryLevel::Ok);
        assert_eq!(battery_level(&state(0, false, 3400, false)), BatteryLevel::Critical);
    }

    #[test]
    fn net_up_allows_wifi_or_ble() {
        let mut p = PowerState::default();
        assert!(!p.net_up());
        p.ble_up = true;
        assert!(p.net_up());
        p.ble_up = false;
        p.wifi_up = true;
        assert!(p.net_up());
        p.ble_up = true;
        assert!(p.net_up());
    }

    #[test]
    fn ble_status_parser_checks_freshness() {
        let json = r#"{"connected":true,"l2cap_open":true,"bonded":true,"updated_epoch_ms":1764650000000}"#;
        assert_eq!(parse_ble_status_str(json, 1764650005000), (true, true, true));
        assert_eq!(parse_ble_status_str(json, 1764650060000), (false, true, false));
        assert_eq!(parse_ble_status_str("not-json", 1764650005000), (false, false, false));
    }
}
