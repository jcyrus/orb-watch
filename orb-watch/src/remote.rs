//! Commands from the authenticated tether. Keep the live preferences owned by the UI.
//! Only Wi-Fi work and status probes run on the blocking pool.
use crate::{
    config::Config,
    hw::{
        power::PowerState,
        switches::*,
        update_mode::{uptime_secs_now, UpdateModeManager},
    },
    settings::{self, RuntimePrefs},
    wifi,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::atomic::AtomicBool};

#[derive(Deserialize)]
pub struct Request {
    pub action: String,
    #[serde(default)]
    pub value: Option<u32>,
    #[serde(default)]
    pub confirmed: bool,
    network: Option<Network>,
    password: Option<String>,
}
#[derive(Deserialize)]
struct Network {
    name: String,
    security: String,
    id: Option<u32>,
}

impl Request {
    pub fn parse(raw: &[u8]) -> Option<Self> {
        serde_json::from_slice(raw).ok()
    }
    pub fn allowed(&self, updating: bool, ssh: bool, busy: bool) -> Result<(), &'static str> {
        let a = self.action.as_str();
        if a == "read" {
            return Ok(());
        }
        if busy {
            return Err("Watch busy. Try again after the current task.");
        }
        if matches!(
            a,
            "update" | "saver" | "powerOff" | "bluetoothOff" | "repair"
        ) && !self.confirmed
        {
            return Err("Confirmation required.");
        }
        if (ssh || updating)
            && matches!(
                a,
                "wifi" | "join" | "scan" | "saver" | "powerOff" | "bluetoothOff" | "repair"
            )
        {
            return Err("Finish the update and SSH session first.");
        }
        if a == "update" && ssh && self.value != Some(1) {
            return Err("SSH session in use. Disconnect before stopping.");
        }
        if a == "update" && !matches!(self.value, Some(0 | 1)) {
            return Err("Invalid update mode.");
        }
        Ok(())
    }

    pub fn apply(&self, cfg: &mut Config, prefs: &mut RuntimePrefs) -> Result<(), &'static str> {
        let v = self.value.unwrap_or(u32::MAX);
        let mut next = cfg.clone();
        let mut p = prefs.clone();
        let on = v == 1;
        let failed = "Could not apply watch setting.";
        match self.action.as_str() {
            "read" | "wifi" | "scan" | "join" | "update" => return Ok(()),
            "wrist" if (5..=255).contains(&v) => next.display.wrist_brightness = v,
            "dock" if (5..=255).contains(&v) => next.display.dock_brightness = v,
            "volume" if v <= 150 => next.audio.speaker_volume = v as f32 / 100.,
            "timeout" if matches!(v, 5 | 10 | 15 | 30) => next.display.wrist_sleep_secs = v.into(),
            "aod" if v <= 2 => {
                p.aod_enabled = v != 0;
                p.aod_hlpm = v == 2;
            }
            "pair" if (v as usize) < cfg.translator.pairs.len() => p.translate_pair = v as usize,
            "voice" if v <= 1 => p.translate_voice = on,
            "haptics" if v <= 1 => p.haptics_enabled = on,
            "idle" if v <= 1 => p.auto_idle_enabled = on,
            "deep" if v <= 1 => return set_deep_idle_enabled(on).then_some(()).ok_or(failed),
            "sleep" if v <= 1 => return set_suspend_ram_enabled(on).then_some(()).ok_or(failed),
            "gps" if v <= 1 => return set_gps_hub_enabled(on).then_some(()).ok_or(failed),
            "nfc" if v <= 1 => return set_nfc_enabled(on).then_some(()).ok_or(failed),
            "saver" if v <= 1 => {
                toggle_power_saver(on, &mut next, &mut p.power_saver);
            }
            "bluetoothOff" => return set_ble_enabled(false).then_some(()).ok_or(failed),
            "repair" => {
                return std::process::Command::new("killall")
                    .args(["-USR1", "orb-ble-tether"])
                    .status()
                    .ok()
                    .filter(|s| s.success())
                    .map(|_| ())
                    .ok_or(failed)
            }
            _ => return Err("Unknown setting or invalid value."),
        }
        if !settings::save_prefs(&next, &p) {
            return Err("Could not save preferences.");
        }
        *cfg = next;
        *prefs = p;
        if self.action == "aod" {
            apply_aod_hlpm(prefs.aod_hlpm);
        }
        Ok(())
    }

    fn network_work(self) -> Result<Option<Vec<Value>>, &'static str> {
        match self.action.as_str() {
            "wifi" => {
                let on = self
                    .value
                    .filter(|&v| v <= 1)
                    .ok_or("Invalid Wi-Fi setting.")?
                    == 1;
                wifi::set_enabled(on).map_err(|_| "Wi-Fi change failed.")?;
                if wifi::is_enabled() != on {
                    return Err("Wi-Fi change failed.");
                }
            }
            "scan" | "join" if !wifi::is_enabled() => return Err("Enable watch Wi-Fi first."),
            "scan" => {
                let list =
                    wifi::list(true).map_err(|_| "Could not scan. Wait for Wi-Fi and retry.")?;
                return Ok(Some(
                    list.into_iter()
                        .take(64)
                        .map(|n| json!({"name":n.name,"id":n.id,"security":n.security}))
                        .collect(),
                ));
            }
            "join" => {
                let n = self.network.ok_or("Select a network.")?;
                let password = self.password.unwrap_or_default();
                let security = match (n.id, n.security.as_str()) {
                    (Some(id), "Saved" | "Connected") => {
                        if !wifi::list(false)
                            .map_err(|_| "Cannot read saved networks.")?
                            .iter()
                            .any(|x| x.id == Some(id) && x.name == n.name)
                        {
                            return Err("Network changed. Scan again.");
                        }
                        "Saved"
                    }
                    (None, "Password")
                        if (8..=63).contains(&password.len())
                            && !password.chars().any(char::is_control) =>
                    {
                        "Password"
                    }
                    (None, "Open") => "Open",
                    _ => return Err("Unsupported network or invalid password."),
                };
                if !(1..=32).contains(&n.name.len()) || n.name.chars().any(char::is_control) {
                    return Err("Invalid network name.");
                }
                wifi::join(
                    wifi::Network {
                        name: n.name,
                        id: n.id,
                        security,
                    },
                    password,
                    &AtomicBool::new(false),
                    &|| {},
                )
                .map_err(|_| "Join failed. Check the password and signal.")?;
            }
            _ => {}
        }
        Ok(None)
    }
}

pub fn snapshot(
    c: &Config,
    p: &RuntimePrefs,
    power: &PowerState,
    update: &UpdateModeManager,
) -> Value {
    let now = uptime_secs_now();
    let mode = update.snapshot(now, power.wifi_up, String::new(), 0);
    json!({
        "wrist":c.display.wrist_brightness, "dock":c.display.dock_brightness, "timeout":c.display.wrist_sleep_secs,
        "volume":(c.audio.speaker_volume*100.).round() as u32, "aod":if p.aod_hlpm{2}else{u8::from(p.aod_enabled)},
        "saver":p.power_saver.is_some(),"idle":p.auto_idle_enabled,"haptics":p.haptics_enabled,
        "pair":p.translate_pair,"voice":p.translate_voice,"pairs":c.translator.pairs.iter().map(|v|v.subtitle()).collect::<Vec<_>>(),
        "aiVoice":c.ai.voice,"provider":c.ai.provider,"model":c.ai.model,
        "docked":power.docked,"voltage":power.voltage_mv,"current":power.current_ma,"tier":power.idle_label,"sleeps":power.ram_sleeps,
        "bonded":power.ble_bonded,"uptime":now,"update":update.is_active(),"remaining":mode.remaining_secs,
        "sshConnected":mode.ssh_connected,"progress":mode.progress.as_ref().map(|s| &s.label),"percent":mode.progress.and_then(|s|s.percent)
    })
}

pub fn reply(to: PathBuf, response: Value) {
    if let Ok(socket) = std::os::unix::net::UnixDatagram::unbound() {
        let _ = socket.send_to(response.to_string().as_bytes(), to);
    }
}

pub fn finish(to: PathBuf, req: Request, mut state: Value) {
    tokio::task::spawn_blocking(move || {
        let networks = match req.network_work() {
            Ok(n) => n,
            Err(e) => return reply(to, json!({"error":e})),
        };
        let ssid = wifi::current_ssid();
        let ip = wlan_ip_label();
        let extra = json!({"wifi":wifi::is_enabled(),"ssid":ssid,"ip":if ip=="None"{None}else{Some(ip)},
            "ssh":dropbear_running(),"alwaysSSH":ssh_always_on(),"deep":deep_idle_enabled(),"sleep":suspend_ram_enabled(),
            "bluetooth":ble_is_enabled(),"gps":gps_hub_enabled(),"nfc":nfc_enabled(),"gpsStatus":gps_status_label(),"nfcStatus":nfc_status_label()});
        state
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        reply(to, json!({"watch":state,"networks":networks}));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn req(action: &str, value: u32, confirmed: bool) -> Request {
        Request::parse(
            json!({"action":action,"value":value,"confirmed":confirmed})
                .to_string()
                .as_bytes(),
        )
        .unwrap()
    }
    #[test]
    fn maintenance_interlocks() {
        for a in ["saver", "repair", "bluetoothOff", "powerOff", "update"] {
            assert!(req(a, 1, false).allowed(false, false, false).is_err());
        }
        assert!(req("wifi", 0, false).allowed(true, false, false).is_err());
        assert!(req("update", 0, true).allowed(true, true, false).is_err());
        assert!(req("update", 1, true).allowed(false, false, false).is_ok());
        assert!(req("read", 0, false).allowed(true, true, true).is_ok());
    }
    #[test]
    fn invalid_writes_never_touch_preferences() {
        let mut c = Config::default();
        let mut p = RuntimePrefs::from_config(&c, 0, true);
        for (a, v) in [
            ("wrist", 256),
            ("dock", 0),
            ("timeout", 99),
            ("volume", 151),
            ("pair", 1234),
            ("haptics", 2),
            ("invalid", 0),
        ] {
            assert!(req(a, v, false).apply(&mut c, &mut p).is_err());
        }
    }

    #[tokio::test]
    async fn read_returns_state_without_credentials_over_local_socket() {
        let path = std::env::temp_dir().join(format!("orb-read-{}.sock", std::process::id()));
        let socket = tokio::net::UnixDatagram::bind(&path).unwrap();
        let mut cfg = Config::default();
        cfg.ai.api_key = "secret-that-must-not-be-in-settings".into();
        let prefs = RuntimePrefs::from_config(&cfg, 0, true);
        let power = PowerState {
            docked: true,
            voltage_mv: 4160,
            ..Default::default()
        };
        let state = snapshot(&cfg, &prefs, &power, &UpdateModeManager::new());
        finish(path.clone(), req("read", 0, false), state);
        let mut buf = [0; 8192];
        let n = tokio::time::timeout(std::time::Duration::from_secs(6), socket.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let reply: Value = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(reply["watch"]["docked"], true);
        assert_eq!(reply["watch"]["voltage"], 4160);
        assert_eq!(reply["watch"]["update"], false);
        assert!(reply["watch"]["wifi"].is_boolean());
        assert!(reply["watch"]["ssh"].is_boolean());
        assert!(!reply.to_string().contains(&cfg.ai.api_key));
    }
}
