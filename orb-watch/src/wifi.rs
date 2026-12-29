use anyhow::{anyhow, ensure, Result};
use std::{
    fs,
    os::unix::net::UnixDatagram,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

pub const WIFI_DISABLED_FLAG: &str = "/etc/orb-watch/wifi-disabled";

pub fn is_enabled() -> bool {
    !Path::new(WIFI_DISABLED_FLAG).exists()
}

fn teardown_runtime() {
    if let Ok(c) = Control::open() {
        let _ = c.cmd("DISABLE_NETWORK all");
    }
    let _ = Command::new("ip")
        .args(["link", "set", "wlan0", "down"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("killall")
        .args(["wpa_supplicant", "udhcpc"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_file("/run/orb-dhcp.pid");
    let _ = fs::remove_file("/var/run/wpa_supplicant/wlan0");
}

fn bringup_runtime() {
    let _ = Command::new("ip")
        .args(["link", "set", "wlan0", "up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    if !Path::new("/var/run/wpa_supplicant/wlan0").exists()
        && Path::new("/etc/wpa_supplicant/wpa_supplicant.conf").exists()
    {
        let _ = Command::new("wpa_supplicant")
            .args([
                "-B",
                "-i",
                "wlan0",
                "-D",
                "nl80211",
                "-c",
                "/etc/wpa_supplicant/wpa_supplicant.conf",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(500));
    }

    if let Ok(c) = Control::open() {
        let _ = c.cmd("ENABLE_NETWORK all");
        let _ = c.cmd("REASSOCIATE");
    }

    let dhcp_pid = fs::read_to_string("/run/orb-dhcp.pid")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid > 1 && Path::new(&format!("/proc/{pid}")).exists());
    if let Some(pid) = dhcp_pid {
        std::thread::spawn(move || {
            for _ in 0..24 {
                if fs::read_to_string("/sys/class/net/wlan0/carrier")
                    .map(|s| s.trim() == "1")
                    .unwrap_or(false)
                {
                    let _ = Command::new("kill")
                        .args(["-USR1", &pid.to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    } else {
        let _ = Command::new("udhcpc")
            .args([
                "-p",
                "/run/orb-dhcp.pid",
                "-i",
                "wlan0",
                "-b",
                "-t",
                "15",
                "-T",
                "2",
                "-x",
                "hostname:orb-watch",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Temporarily tear down Wi-Fi for Auto-Idle without changing the persisted user preference.
pub fn suspend_runtime() {
    teardown_runtime();
}

/// Bring Wi-Fi back up after Auto-Idle if the user has not explicitly disabled Wi-Fi.
pub fn resume_runtime() {
    if !is_enabled() {
        return;
    }
    bringup_runtime();
}

/// Ensure Wi-Fi is up transiently for Update Mode without mutating `/etc/orb-watch/wifi-disabled`.
/// Returns immediately if `wlan0` is already `up` with an IPv4 address so restarts during
/// `deploy.sh` never disrupt an active SSH transfer.
pub fn ensure_transient_up() {
    let oper_up = fs::read_to_string("/sys/class/net/wlan0/operstate")
        .map(|s| s.trim() == "up")
        .unwrap_or(false);
    if oper_up && crate::hw::switches::wlan_ip_label() != "None" {
        return;
    }
    bringup_runtime();
}

/// Tear down transient Wi-Fi brought up for Update Mode without mutating user preference.
pub fn teardown_transient() {
    teardown_runtime();
}

pub fn set_enabled(enable: bool) -> Result<()> {
    if !enable {
        fs::create_dir_all("/etc/orb-watch")?;
        fs::write(WIFI_DISABLED_FLAG, b"1\n")?;
        teardown_runtime();
        return Ok(());
    }

    let _ = fs::remove_file(WIFI_DISABLED_FLAG);
    bringup_runtime();
    Ok(())
}

pub struct Control {
    socket: UnixDatagram,
    path: String,
}
impl Drop for Control {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
impl Control {
    fn open() -> Result<Self> {
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let path = format!(
            "/run/orb-wpa-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        );
        let client = Self {
            socket: UnixDatagram::bind(&path)?,
            path,
        };
        client.socket.connect("/var/run/wpa_supplicant/wlan0")?;
        client
            .socket
            .set_read_timeout(Some(Duration::from_secs(2)))?;
        Ok(client)
    }
    fn cmd(&self, cmd: &str) -> Result<String> {
        self.socket.send(cmd.as_bytes())?;
        let mut buf = [0; 16384];
        let n = self.socket.recv(&mut buf)?;
        let s = String::from_utf8_lossy(&buf[..n]).trim_end().to_string();
        ensure!(!s.starts_with("FAIL"), "Network command failed");
        Ok(s)
    }
}
#[derive(Clone)]
pub struct Network {
    pub name: String,
    pub id: Option<u32>,
    pub security: &'static str,
}
pub fn list(scan: bool) -> Result<Vec<Network>> {
    if !is_enabled() {
        set_enabled(true)?;
        std::thread::sleep(Duration::from_millis(600));
    }
    let c = Control::open()?;
    let mut items = Vec::new();
    for line in c.cmd("LIST_NETWORKS")?.lines().skip(1) {
        let f: Vec<_> = line.split('\t').collect();
        if f.len() >= 4 {
            items.push(Network {
                name: f[1].into(),
                id: Some(f[0].parse()?),
                security: if f[3].contains("CURRENT") {
                    "Connected"
                } else {
                    "Saved"
                },
            });
        }
    }
    items.sort_by_key(|n| n.security != "Connected");
    if scan {
        let events = Control::open()?;
        events.cmd("ATTACH")?;
        events
            .socket
            .set_read_timeout(Some(Duration::from_secs(8)))?;
        if c.cmd("SCAN").is_err() {
            std::thread::sleep(Duration::from_millis(500));
            c.cmd("SCAN")?;
        }
        let mut event = [0; 1024];
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let len = events.socket.recv(&mut event)?;
            if String::from_utf8_lossy(&event[..len]).contains("CTRL-EVENT-SCAN-RESULTS") {
                break;
            }
            ensure!(std::time::Instant::now() < deadline, "Scan timeout");
        }
        for line in c.cmd("SCAN_RESULTS")?.lines().skip(1) {
            let f: Vec<_> = line.splitn(5, '\t').collect();
            if f.len() != 5 || f[4].is_empty() {
                continue;
            }
            let security = if f[3].contains("WPA2-PSK") {
                "Password"
            } else if f[3] == "[ESS]" {
                "Open"
            } else {
                "Unsupported"
            };
            if !items
                .iter()
                .any(|n| n.name == f[4] && n.security == security)
            {
                items.push(Network {
                    name: f[4].into(),
                    id: None,
                    security,
                });
            }
        }
    }
    Ok(items)
}
pub fn join(n: Network, pass: String, cancel: &AtomicBool, progress: &impl Fn()) -> Result<String> {
    let c = Control::open()?;
    static JOIN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = JOIN.try_lock().map_err(|_| anyhow!("Connection busy"))?;
    let status = c.cmd("STATUS")?;
    let previous = status
        .lines()
        .find_map(|s| s.strip_prefix("id="))
        .and_then(|v| v.parse::<u32>().ok());
    let id = match n.id {
        Some(id) => id,
        None => c.cmd("ADD_NETWORK")?.parse()?,
    };
    let result = (|| {
        if n.id.is_none() {
            ensure!(!n.name.contains('\\'), "Unsupported network name");
            let hex: String = n.name.bytes().map(|b| format!("{b:02x}")).collect();
            c.cmd(&format!("SET_NETWORK {id} ssid {hex}"))?;
            if n.security == "Open" {
                c.cmd(&format!("SET_NETWORK {id} key_mgmt NONE"))?;
            } else {
                ensure!((8..=63).contains(&pass.len()), "Check password length");
                c.cmd(&format!("SET_NETWORK {id} psk \"{pass}\""))?;
            }
        }
        c.cmd(&format!("SELECT_NETWORK {id}"))?;
        let mut renewed = false;
        for _ in 0..40 {
            ensure!(!cancel.load(Ordering::Relaxed), "Cancelled");
            let s = c.cmd("STATUS")?;
            if s.lines().any(|v| v == "wpa_state=COMPLETED")
                && s.lines().any(|v| v == format!("id={id}"))
            {
                if !renewed {
                    progress();
                    let pid = fs::read_to_string("/run/orb-dhcp.pid")?
                        .trim()
                        .parse::<i32>()?;
                    ensure!(pid > 1, "DHCP unavailable");
                    unsafe {
                        libc::kill(pid, libc::SIGUSR2);
                    }
                    std::thread::sleep(Duration::from_millis(300));
                    ensure!(
                        unsafe { libc::kill(pid, libc::SIGUSR1) } == 0,
                        "DHCP unavailable"
                    );
                    renewed = true;
                } else if let Some(ip) = s.lines().find_map(|l| l.strip_prefix("ip_address=")) {
                    c.cmd("ENABLE_NETWORK all")?;
                    c.cmd("SAVE_CONFIG")?;
                    return Ok(ip.to_string());
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(anyhow!("Connection timed out"))
    })();
    if result.is_err() {
        if n.id.is_none() {
            let _ = c.cmd(&format!("REMOVE_NETWORK {id}"));
        }
        if let Some(old) = previous {
            let _ = c.cmd(&format!("SELECT_NETWORK {old}"));
        }
        let _ = c.cmd("ENABLE_NETWORK all");
    }
    result
}

/// Query association without enabling Wi-Fi or triggering a scan.
pub fn current_ssid() -> Option<String> {
    let status = Control::open().ok()?.cmd("STATUS").ok()?;
    if !status.lines().any(|s| s == "wpa_state=COMPLETED") {
        return None;
    }
    status.lines().find_map(|s| s.strip_prefix("ssid=").map(str::to_owned))
}
