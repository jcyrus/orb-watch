mod ai_relay;
mod bcm43012;
mod ble;
mod mux;
mod net;
mod wifi_coord;

use crate::ai_relay::DEFAULT_AI_SOCK_PATH;
use crate::bcm43012::{DEFAULT_BD_ADDR_PATH, DEFAULT_HCD_PATH, DEFAULT_UART_PATH};
use crate::ble::BleTelemetry;
use crate::mux::Frame;
use crate::wifi_coord::{apply_wpa_action, WifiPausePolicy};
use anyhow::{Context, Result};
use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const DEFAULT_BOND_FILE: &str = "/etc/orb-ble/bond.json";
const DEFAULT_STATUS_FILE: &str = "/run/orb-ble/status.json";

#[derive(Serialize)]
struct StatusFile<'a> {
    connected: bool,
    l2cap_open: bool,
    bonded: bool,
    wifi_paused: bool,
    peer: &'a str,
    rx_bytes: u64,
    tx_bytes: u64,
    updated_epoch_ms: u64,
}

struct CliArgs {
    uart: String,
    hcd: String,
    bd_addr: String,
    bond_file: PathBuf,
    status_file: PathBuf,
    ai_sock: PathBuf,
}

impl CliArgs {
    fn parse() -> Self {
        let mut args = std::env::args().skip(1);
        let mut cfg = Self {
            uart: DEFAULT_UART_PATH.to_string(),
            hcd: DEFAULT_HCD_PATH.to_string(),
            bd_addr: DEFAULT_BD_ADDR_PATH.to_string(),
            bond_file: PathBuf::from(DEFAULT_BOND_FILE),
            status_file: PathBuf::from(DEFAULT_STATUS_FILE),
            ai_sock: PathBuf::from(DEFAULT_AI_SOCK_PATH),
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--uart" => {
                    if let Some(v) = args.next() {
                        cfg.uart = v;
                    }
                }
                "--hcd" => {
                    if let Some(v) = args.next() {
                        cfg.hcd = v;
                    }
                }
                "--bd-addr" => {
                    if let Some(v) = args.next() {
                        cfg.bd_addr = v;
                    }
                }
                "--bond-file" => {
                    if let Some(v) = args.next() {
                        cfg.bond_file = PathBuf::from(v);
                    }
                }
                "--status-file" => {
                    if let Some(v) = args.next() {
                        cfg.status_file = PathBuf::from(v);
                    }
                }
                "--ai-sock" => {
                    if let Some(v) = args.next() {
                        cfg.ai_sock = PathBuf::from(v);
                    }
                }
                _ => {}
            }
        }
        cfg
    }
}

fn read_battery_pct() -> u8 {
    fs::read_to_string("/sys/class/power_supply/battery/capacity")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(0, 100) as u8
}

fn read_docked() -> bool {
    let read_flag = |p| {
        fs::read_to_string(p)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0)
            > 0
    };
    read_flag("/sys/class/power_supply/ac/online") || read_flag("/sys/class/power_supply/usb/online")
}

fn debounced_ble_route_mode(
    ble_connected: bool,
    wifi_up: bool,
    wifi_down_streak: &mut u8,
) -> net::BleRouteMode {
    if !ble_connected {
        *wifi_down_streak = 0;
        return net::BleRouteMode::Off;
    }
    if wifi_up {
        *wifi_down_streak = 0;
        return net::BleRouteMode::Backup;
    }
    *wifi_down_streak = wifi_down_streak.saturating_add(1);
    if *wifi_down_streak >= 3 {
        net::BleRouteMode::Primary
    } else {
        net::BleRouteMode::Backup
    }
}

fn read_wifi_up() -> bool {
    let oper_up = fs::read_to_string("/sys/class/net/wlan0/operstate")
        .map(|s| s.trim() == "up")
        .unwrap_or(false);
    if !oper_up {
        return false;
    }
    let carrier_up = fs::read_to_string("/sys/class/net/wlan0/carrier")
        .map(|s| s.trim() == "1")
        .unwrap_or(true);
    if !carrier_up {
        return false;
    }
    wifi_coord::is_wpa_completed().unwrap_or(true)
}

fn write_status(path: &PathBuf, tel: &BleTelemetry, wifi_paused: bool) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let updated_epoch_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let payload = StatusFile {
        connected: tel.connected,
        l2cap_open: tel.l2cap_open,
        bonded: tel.bonded,
        wifi_paused,
        peer: &tel.peer,
        rx_bytes: tel.rx_bytes,
        tx_bytes: tel.tx_bytes,
        updated_epoch_ms,
    };
    if let Ok(json) = serde_json::to_string(&payload) {
        let tmp = path.with_extension("json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cfg = CliArgs::parse();

    let (uart_fd, _bd_addr) = bcm43012::init_controller(&cfg.uart, &cfg.hcd, &cfg.bd_addr)
        .context("initializing BCM43012 controller")?;

    let (to_ble_tx, to_ble_rx) = mpsc::channel::<Frame>(128);
    let (from_ble_tx, from_ble_rx) = mpsc::channel::<Frame>(128);
    let (ai_to_ble_tx, ai_to_ble_rx) = mpsc::channel::<Frame>(128);
    let (ai_from_ble_tx, ai_from_ble_rx) = mpsc::channel::<Frame>(128);
    let (ble_reset_tx, ble_reset_rx) = mpsc::channel::<bool>(16);
    let (ai_ble_reset_tx, ai_ble_reset_rx) = mpsc::channel::<bool>(16);
    let (telemetry_tx, mut telemetry_rx) = tokio::sync::watch::channel(BleTelemetry::default());
    let (l2cap_open_tx, l2cap_open_rx) = tokio::sync::watch::channel(false);
    let (battery_tx, battery_rx) = tokio::sync::watch::channel(read_battery_pct());
    let (route_mode_tx, route_mode_rx) = tokio::sync::watch::channel(net::BleRouteMode::Off);
    let boost_notify = Arc::new(tokio::sync::Notify::new());
    let repair_flag = Arc::new(AtomicBool::new(false));
    let repair_notify = Arc::new(tokio::sync::Notify::new());
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown_notify = Arc::new(tokio::sync::Notify::new());

    // Spawn SIGUSR1 (re-pair) and SIGTERM/SIGINT (clean shutdown) listeners
    #[cfg(unix)]
    {
        let repair_sig = repair_flag.clone();
        let repair_notify_sig = repair_notify.clone();
        tokio::spawn(async move {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
            {
                while sig.recv().await.is_some() {
                    repair_sig.store(true, Ordering::SeqCst);
                    repair_notify_sig.notify_one();
                }
            }
        });

        let shutdown_term = shutdown_flag.clone();
        let shutdown_notify_term = shutdown_notify.clone();
        tokio::spawn(async move {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                if sig.recv().await.is_some() {
                    shutdown_term.store(true, Ordering::SeqCst);
                    shutdown_notify_term.notify_waiters();
                }
            }
        });

        let shutdown_int = shutdown_flag.clone();
        let shutdown_notify_int = shutdown_notify.clone();
        tokio::spawn(async move {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
            {
                if sig.recv().await.is_some() {
                    shutdown_int.store(true, Ordering::SeqCst);
                    shutdown_notify_int.notify_waiters();
                }
            }
        });
    }

    // Spawn dedicated single-threaded LocalSet runtime for !Send trouble-host stack
    let bond_path = cfg.bond_file.clone();
    let boost_notify_ble = boost_notify.clone();
    let repair_notify_ble = repair_notify.clone();
    let shutdown_flag_ble = shutdown_flag.clone();
    let shutdown_notify_ble = shutdown_notify.clone();
    let ble_thread = std::thread::Builder::new()
        .name("orb-ble-host".into())
        .spawn(move || -> Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let local = tokio::task::LocalSet::new();
            local.block_on(&rt, async move {
                ble::run_ble_local(
                    uart_fd,
                    &bond_path,
                    to_ble_rx,
                    from_ble_tx,
                    ai_to_ble_rx,
                    ai_from_ble_tx,
                    ble_reset_tx,
                    ai_ble_reset_tx,
                    boost_notify_ble,
                    telemetry_tx,
                    repair_flag,
                    repair_notify_ble,
                    shutdown_flag_ble,
                    shutdown_notify_ble,
                )
                .await
            })
        })
        .context("spawning BLE host thread")?;

    // Spawn network/TUN loop
    let net_task = tokio::spawn(async move {
        if let Err(e) = net::run_net_loop(
            from_ble_rx,
            to_ble_tx,
            ble_reset_rx,
            battery_rx,
            route_mode_rx,
        )
        .await
        {
            log::error!("network loop exited: {e:#}");
        }
    });

    // Spawn local Unix socket AI relay server
    let ai_sock_path = cfg.ai_sock.clone();
    let ai_relay_task = tokio::spawn(async move {
        if let Err(e) = ai_relay::run_ai_relay_server(
            ai_sock_path,
            ai_to_ble_tx,
            ai_from_ble_rx,
            ai_ble_reset_rx,
            boost_notify,
            l2cap_open_rx,
        )
        .await
        {
            log::error!("AI relay server exited: {e:#}");
        }
    });

    // Status writer + Wi-Fi scan pause coordinator (adaptive cadence to avoid idle wakeups)
    const IDLE_TICK: Duration = Duration::from_secs(10);
    const TRANSITION_TICK: Duration = Duration::from_secs(2);
    const STATUS_HEARTBEAT: Duration = Duration::from_secs(15);

    let status_file = cfg.status_file.clone();
    let ai_sock_cleanup = cfg.ai_sock.clone();
    let mut wifi_policy = WifiPausePolicy::new();
    let mut wifi_down_streak: u8 = 0;
    let mut last_status_snapshot: Option<(bool, bool, bool, bool, u64, u64)> = None;
    let mut last_status_write = Instant::now() - STATUS_HEARTBEAT;

    loop {
        let tel_now = telemetry_rx.borrow().clone();
        let next_cadence = if (1..3).contains(&wifi_down_streak)
            || (tel_now.connected && !tel_now.l2cap_open)
        {
            TRANSITION_TICK
        } else {
            IDLE_TICK
        };
        tokio::select! {
            _ = shutdown_notify.notified() => {
                log::info!("SIGTERM/SIGINT received: clearing tun0 routes and exiting");
                let _ = route_mode_tx.send(net::BleRouteMode::Off);
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = fs::remove_file(&status_file);
                let _ = fs::remove_file(&ai_sock_cleanup);
                return Ok(());
            }
            _ = tokio::time::sleep(next_cadence) => {
                let _ = battery_tx.send(read_battery_pct());
                let tel = telemetry_rx.borrow().clone();
                let _ = l2cap_open_tx.send(tel.l2cap_open);
                let wifi_up = read_wifi_up();
                let _ = route_mode_tx.send(debounced_ble_route_mode(
                    tel.connected,
                    wifi_up,
                    &mut wifi_down_streak,
                ));
                let action = wifi_policy.update(tel.connected, read_docked(), wifi_up, Instant::now());
                apply_wpa_action(action);
                let paused = wifi_policy.is_paused();
                let snap = (tel.connected, tel.l2cap_open, tel.bonded, paused, tel.rx_bytes, tel.tx_bytes);
                if last_status_snapshot != Some(snap) || last_status_write.elapsed() >= STATUS_HEARTBEAT {
                    write_status(&status_file, &tel, paused);
                    last_status_snapshot = Some(snap);
                    last_status_write = Instant::now();
                }
                if ble_thread.is_finished() || net_task.is_finished() || ai_relay_task.is_finished() {
                    break;
                }
            }
            Ok(()) = telemetry_rx.changed() => {
                let tel = telemetry_rx.borrow().clone();
                let _ = l2cap_open_tx.send(tel.l2cap_open);
                let wifi_up = read_wifi_up();
                let _ = route_mode_tx.send(debounced_ble_route_mode(
                    tel.connected,
                    wifi_up,
                    &mut wifi_down_streak,
                ));
                let action = wifi_policy.update(tel.connected, read_docked(), wifi_up, Instant::now());
                apply_wpa_action(action);
                let paused = wifi_policy.is_paused();
                let snap = (tel.connected, tel.l2cap_open, tel.bonded, paused, tel.rx_bytes, tel.tx_bytes);
                if last_status_snapshot != Some(snap) || last_status_write.elapsed() >= STATUS_HEARTBEAT {
                    write_status(&status_file, &tel, paused);
                    last_status_snapshot = Some(snap);
                    last_status_write = Instant::now();
                }
            }
        }
    }

    if ble_thread.is_finished() {
        match ble_thread.join() {
            Ok(Ok(())) => log::warn!("BLE host thread exited cleanly"),
            Ok(Err(e)) => {
                log::error!("BLE host thread failed: {e:#}");
                return Err(e);
            }
            Err(_) => anyhow::bail!("BLE host thread panicked"),
        }
    }
    if net_task.is_finished() {
        log::error!("network task exited unexpectedly");
        anyhow::bail!("network task exited unexpectedly");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_mode_debounces_three_wifi_down_ticks_before_primary() {
        let mut streak = 0u8;
        assert_eq!(
            debounced_ble_route_mode(true, true, &mut streak),
            net::BleRouteMode::Backup
        );
        assert_eq!(streak, 0);

        assert_eq!(
            debounced_ble_route_mode(true, false, &mut streak),
            net::BleRouteMode::Backup
        );
        assert_eq!(streak, 1);

        assert_eq!(
            debounced_ble_route_mode(true, false, &mut streak),
            net::BleRouteMode::Backup
        );
        assert_eq!(streak, 2);

        assert_eq!(
            debounced_ble_route_mode(true, false, &mut streak),
            net::BleRouteMode::Primary
        );
        assert_eq!(streak, 3);

        // Wi-Fi recovery switches immediately back to Backup
        assert_eq!(
            debounced_ble_route_mode(true, true, &mut streak),
            net::BleRouteMode::Backup
        );
        assert_eq!(streak, 0);

        // BLE disconnect resets streak and switches immediately Off
        streak = 3;
        assert_eq!(
            debounced_ble_route_mode(false, false, &mut streak),
            net::BleRouteMode::Off
        );
        assert_eq!(streak, 0);
    }
}
