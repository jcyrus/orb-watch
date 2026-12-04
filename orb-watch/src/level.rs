//! On-demand SSP accelerometer. Restore only the enable bit acquired by this view.
use anyhow::{anyhow, Result};
use evdev::{InputEventKind, RelativeAxisType};
use std::{fs, time::Duration};
use tokio::sync::mpsc;
const ENABLE: &str = "/sys/class/sensors/ssp_sensor/enable";
fn mask() -> Result<u64> {
    Ok(fs::read_to_string(ENABLE)?.trim().parse()?)
}
struct Enabled(bool);
impl Drop for Enabled {
    fn drop(&mut self) {
        if self.0 {
            if let Ok(m) = mask() {
                let _ = fs::write(ENABLE, (m & !1).to_string());
            }
        }
    }
}
struct GpsStandbyGuard;
impl Drop for GpsStandbyGuard {
    fn drop(&mut self) {
        crate::hw::switches::force_gps_standby();
    }
}

pub async fn run(tx: mpsc::Sender<(i32, i32)>) -> Result<()> {
    if !crate::hw::switches::gps_hub_enabled() {
        anyhow::bail!("GPS & Sensors off");
    }
    let _standby = GpsStandbyGuard;
    // Closing the child's input on view exit releases its loader and mounts.
    let helper = "/usr/local/bin/orb-sensor-session";
    let mut session = None;
    if std::path::Path::new(helper).exists()
        && std::path::Path::new("/opt/orb-watch/tzlite/usr/bin/lhd").exists()
    {
        use tokio::io::AsyncBufReadExt;
        let mut child = tokio::process::Command::new(helper)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let mut reply = String::new();
        tokio::time::timeout(
            Duration::from_secs(18),
            tokio::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut reply),
        )
        .await??;
        anyhow::ensure!(reply.trim() == "ready", "Hub unavailable");
        session = Some(child);
    }
    let _session = session;
    let device = evdev::enumerate()
        .find(|(_, d)| d.name() == Some("accelerometer_sensor"))
        .ok_or_else(|| anyhow!("No accelerometer"))?
        .1;
    let mut stream = device.into_event_stream()?;
    let m = mask()?;
    let _enabled = Enabled(m & 1 == 0);
    if m & 1 == 0 {
        fs::write(ENABLE, (m | 1).to_string())?;
    }
    let mut axes = [0; 2];
    let mut last = std::time::Instant::now() - Duration::from_secs(1);
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(2), stream.next_event()).await??;
        match ev.kind() {
            InputEventKind::RelAxis(RelativeAxisType::REL_X) => axes[0] = ev.value(),
            InputEventKind::RelAxis(RelativeAxisType::REL_Y) => axes[1] = ev.value(),
            InputEventKind::Synchronization(_) => {
                if last.elapsed() >= Duration::from_millis(100) {
                    let _ = tx.try_send((axes[0], axes[1]));
                    last = std::time::Instant::now();
                }
                axes = [0; 2];
            }
            _ => {}
        }
    }
}
