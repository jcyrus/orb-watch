//! Pure-userspace BLE peripheral (`trouble-host` + `bt-hci` H4 over `/dev/ttySAC5`).
//!
//! Exposes:
//! - Service `6E400001-5B9C-4F18-9A12-0FB7A1C30000`
//!   - `PSM`          `6E400002-...` (Read, encrypted) -> `[0x81, 0x00]` (0x0081 LE)
//!   - `Control/Wake` `6E400003-...` (Notify + WriteWithoutResponse, encrypted)
//!   - `TimeSync`     `6E400004-...` (Write, encrypted) -> `[u64 epoch_ms LE, i32 tz_offset_sec LE]`
//! - L2CAP CoC on SPSM `0x0081` carrying binary `mux::Frame`s.

use crate::{bcm43012, companion, mux::FrameKind};
use crate::mux::{Frame, FrameDecoder};
use anyhow::{Context, Result};
use bt_hci::controller::ExternalController;
use bt_hci::transport::{PacketKind, PacketToController, PacketToHost, Transport};
use embedded_io::{Error as IoError, ErrorKind, ErrorType, ReadExactError};
use embedded_io_async::{Read as AsyncRead, Write as AsyncWrite};
use std::cell::Cell;
use std::fs;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, Mutex, Notify};
use trouble_host::l2cap::L2capChannelWriter;
use trouble_host::prelude::*;

pub const L2CAP_SPSM: u16 = 0x0081;

/// `6E400001-5B9C-4F18-9A12-0FB7A1C30000` in BLE little-endian byte order for AD data.
pub const SERVICE_UUID_LE: [u8; 16] = [
    0x00, 0x00, 0xC3, 0xA1, 0xB7, 0x0F, 0x12, 0x9A, 0x18, 0x4F, 0x9C, 0x5B, 0x01, 0x00, 0x40, 0x6E,
];

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 4;
const IDLE_CI_THRESHOLD: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct BleTelemetry {
    pub connected: bool,
    pub l2cap_open: bool,
    pub bonded: bool,
    pub peer: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

impl Default for BleTelemetry {
    fn default() -> Self {
        Self {
            connected: false,
            l2cap_open: false,
            bonded: false,
            peer: String::new(),
            rx_bytes: 0,
            tx_bytes: 0,
        }
    }
}

#[gatt_server]
struct OrbServer {
    tether: OrbTetherService,
}

#[gatt_service(uuid = "6e400001-5b9c-4f18-9a12-0fb7a1c30000")]
struct OrbTetherService {
    #[characteristic(
        uuid = "6e400002-5b9c-4f18-9a12-0fb7a1c30000",
        read,
        permissions(read = encrypted),
        value = [0x81, 0x00]
    )]
    psm: [u8; 2],

    #[characteristic(
        uuid = "6e400003-5b9c-4f18-9a12-0fb7a1c30000",
        notify,
        write_without_response,
        permissions(write = encrypted, cccd = encrypted),
        value = [0x00]
    )]
    control_wake: [u8; 1],

    #[characteristic(
        uuid = "6e400004-5b9c-4f18-9a12-0fb7a1c30000",
        write,
        permissions(write = encrypted),
        value = [0u8; 12]
    )]
    time_sync: [u8; 12],
}

/// Separate read/write `AsyncFd` halves via `try_clone()` (`dup`) so HCI RX and TX never deadlock.
struct H4UartTransport {
    rx: Mutex<UartHalf>,
    tx: Mutex<UartHalf>,
}

struct UartHalf {
    fd: AsyncFd<OwnedFd>,
}

#[derive(Debug)]
struct UartIoError(std::io::Error);

impl core::fmt::Display for UartIoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "UART I/O error: {}", self.0)
    }
}

impl std::error::Error for UartIoError {}

impl IoError for UartIoError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

impl From<std::io::Error> for UartIoError {
    fn from(e: std::io::Error) -> Self {
        Self(e)
    }
}

impl ErrorType for UartHalf {
    type Error = UartIoError;
}

impl AsyncRead for UartHalf {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        loop {
            let mut guard = self.fd.readable().await.map_err(UartIoError)?;
            match guard.try_io(|inner| {
                let n = unsafe {
                    libc::read(
                        inner.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            }) {
                Ok(res) => return res.map_err(UartIoError),
                Err(_would_block) => continue,
            }
        }
    }
}

impl AsyncWrite for UartHalf {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        loop {
            let mut guard = self.fd.writable().await.map_err(UartIoError)?;
            match guard.try_io(|inner| {
                let n = unsafe {
                    libc::write(
                        inner.as_raw_fd(),
                        buf.as_ptr() as *const libc::c_void,
                        buf.len(),
                    )
                };
                if n < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(n as usize)
                }
            }) {
                Ok(res) => return res.map_err(UartIoError),
                Err(_would_block) => continue,
            }
        }
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[derive(Debug)]
enum H4Error {
    Io(UartIoError),
    Hci(bt_hci_transport::ReadHciError<UartIoError>),
}

impl core::fmt::Display for H4Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Hci(e) => write!(f, "H4 read error: {e}"),
        }
    }
}

impl std::error::Error for H4Error {}

impl IoError for H4Error {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

impl From<UartIoError> for H4Error {
    fn from(value: UartIoError) -> Self {
        Self::Io(value)
    }
}

impl From<bt_hci_transport::ReadHciError<UartIoError>> for H4Error {
    fn from(value: bt_hci_transport::ReadHciError<UartIoError>) -> Self {
        Self::Hci(value)
    }
}

impl From<bt_hci_transport::ReadHciError<core::convert::Infallible>> for H4Error {
    fn from(value: bt_hci_transport::ReadHciError<core::convert::Infallible>) -> Self {
        let mapped = match value {
            bt_hci_transport::ReadHciError::BufferTooSmall => {
                bt_hci_transport::ReadHciError::BufferTooSmall
            }
            bt_hci_transport::ReadHciError::InvalidValue => {
                bt_hci_transport::ReadHciError::InvalidValue
            }
            bt_hci_transport::ReadHciError::Read(ReadExactError::UnexpectedEof) => {
                bt_hci_transport::ReadHciError::Read(ReadExactError::UnexpectedEof)
            }
            bt_hci_transport::ReadHciError::Read(ReadExactError::Other(infallible)) => {
                match infallible {}
            }
        };
        Self::Hci(mapped)
    }
}

impl From<ReadExactError<UartIoError>> for H4Error {
    fn from(value: ReadExactError<UartIoError>) -> Self {
        Self::Hci(bt_hci_transport::ReadHciError::Read(value))
    }
}

impl ErrorType for H4UartTransport {
    type Error = H4Error;
}

impl H4UartTransport {
    fn new(fd: OwnedFd) -> Result<Self> {
        bcm43012::set_nonblocking(fd.as_raw_fd(), true)?;
        let tx_dup = fd.try_clone().context("dup UART fd")?;
        Ok(Self {
            rx: Mutex::new(UartHalf {
                fd: AsyncFd::new(fd)?,
            }),
            tx: Mutex::new(UartHalf {
                fd: AsyncFd::new(tx_dup)?,
            }),
        })
    }
}

/// Drops post-disconnect encryption error events (`0x08` EncryptionChangeV1, `0x30` EncryptionKeyRefreshComplete)
/// that race with local/remote disconnection and otherwise cause `trouble-host` 0.8.0's
/// `security_manager::handle_hci_event` to abort `runner.run()` with `Error::Disconnected`.
fn should_drop_hci_event(ev: &[u8]) -> bool {
    if ev.len() < 3 {
        return false;
    }
    let evt_code = ev[0];
    let plen = ev[1] as usize;
    if ev.len() < 2 + plen {
        return false;
    }
    if (evt_code == 0x08 && plen >= 4) || (evt_code == 0x30 && plen >= 3) {
        let status = ev[2];
        // 0x08 ConnTimeout, 0x13 RemoteUserTerm, 0x16 LocalHostTerm, 0x22 LLRespTimeout, 0x3E ConnFailedToEstablish
        if matches!(status, 0x08 | 0x13 | 0x16 | 0x22 | 0x3E) {
            log::warn!(
                "[hci] dropping post-disconnect encryption event {evt_code:#04x} status={status:#04x}"
            );
            return true;
        }
    }
    false
}

fn sanitize_hci_event(ev: &mut [u8]) {
    if ev.len() < 2 {
        return;
    }
    let evt_code = ev[0];
    let plen = ev[1] as usize;
    if ev.len() < 2 + plen {
        return;
    }
    // 0x0E = Command Complete: [evt_code, plen, num_hci_cmd, op_lo, op_hi, status, ...]
    if evt_code == 0x0E && plen >= 4 {
        let opcode = u16::from_le_bytes([ev[3], ev[4]]);
        let status = ev[5];
        if status != 0 {
            log::warn!("[hci] CmdComplete opcode={opcode:#06x} status={status:#04x}");
            // Optional LL-Privacy resolving-list opcodes: fall back cleanly to host-side IRK resolution
            if matches!(opcode, 0x2027 | 0x2028 | 0x2029 | 0x202D | 0x204E) {
                log::warn!(
                    "[hci] absorbing LL-Privacy opcode {opcode:#06x} error {status:#04x} (using host-side IRK)"
                );
                ev[5] = 0x00;
            }
        }
    } else if evt_code == 0x0F && plen >= 4 && ev[2] != 0 {
        // 0x0F = Command Status: [evt_code, plen, status, num_hci_cmd, op_lo, op_hi]
        let opcode = u16::from_le_bytes([ev[4], ev[5]]);
        let status = ev[2];
        log::warn!("[hci] CmdStatus opcode={opcode:#06x} status={status:#04x}");
    }
}

impl Transport for H4UartTransport {
    async fn read<'a, P: PacketToHost<'a>>(&self, rx: &'a mut [u8]) -> Result<P, Self::Error> {
        let mut reader = self.rx.lock().await;
        loop {
            let kind = PacketKind::read_async(&mut *reader).await?;
            if kind == PacketKind::Event {
                let mut ev = [0u8; 258];
                reader.read_exact(&mut ev[..2]).await?;
                let plen = ev[1] as usize;
                if plen > 0 {
                    reader.read_exact(&mut ev[2..2 + plen]).await?;
                }
                if should_drop_hci_event(&ev[..2 + plen]) {
                    continue;
                }
                sanitize_hci_event(&mut ev[..2 + plen]);
                let mut slice: &[u8] = &ev[..2 + plen];
                return Ok(P::read_hci(kind, &mut slice, rx)?);
            }
            let pkt = P::read_hci_async(kind, &mut *reader, rx).await?;
            return Ok(pkt);
        }
    }

    async fn write<P: PacketToController>(&self, tx: &P) -> Result<(), Self::Error> {
        let mut writer = self.tx.lock().await;
        let framed = bt_hci::transport::WithIndicator::new(tx);
        framed
            .write_hci_async(&mut *writer)
            .await
            .map_err(H4Error::Io)
    }
}

fn load_bonds(path: &Path) -> Vec<BondInformation> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Vec<BondInformation>>(&raw) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("ignoring corrupt bond store {}: {e}", path.display());
            Vec::new()
        }
    }
}

fn save_bonds(path: &Path, bonds: &[BondInformation]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(bonds) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, json).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn maybe_sync_system_clock(payload: &[u8]) {
    if payload.len() < 12 {
        return;
    }
    let epoch_ms = u64::from_le_bytes(payload[0..8].try_into().unwrap_or([0; 8]));
    let _tz_offset_sec = i32::from_le_bytes(payload[8..12].try_into().unwrap_or([0; 4]));
    if epoch_ms < 1_700_000_000_000 {
        return;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if now_ms.abs_diff(epoch_ms) <= 5_000 {
        return;
    }

    let ts = libc::timespec {
        tv_sec: (epoch_ms / 1000) as _,
        tv_nsec: ((epoch_ms % 1000) * 1_000_000) as _,
    };
    let rc = unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &ts) };
    if rc == 0 {
        log::info!("system clock synced from iOS TimeSync ({epoch_ms} ms)");
    } else {
        log::warn!(
            "clock_settime failed: {}",
            std::io::Error::last_os_error()
        );
    }
}

enum SendL2capOutcome {
    Ok,
    Err(String),
    Timeout,
}

enum L2capSessionExit {
    ChannelClosed,
    BleDisconnected,
    Shutdown,
}

async fn send_l2cap_encoded<C: bt_hci::controller::Controller>(
    ch: &mut L2capChannelWriter<'_, DefaultPacketPool>,
    stack: &Stack<'_, C, DefaultPacketPool>,
    encoded: &[u8],
) -> SendL2capOutcome {
    let max_chunk = (ch.peer_mtu() as usize).min(980).max(23);
    for chunk in encoded.chunks(max_chunk) {
        match tokio::time::timeout(Duration::from_secs(5), ch.send(stack, chunk)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return SendL2capOutcome::Err(format!("{e:?}")),
            Err(_) => return SendL2capOutcome::Timeout,
        }
    }
    SendL2capOutcome::Ok
}

/// Packs `first` plus any immediately queued frames (AI prioritized over TCP/UDP) into one L2CAP SDU.
fn collect_coalesced_batch(
    first: Frame,
    max_sdu: usize,
    ai_rx: &mut mpsc::Receiver<Frame>,
    net_rx: &mut mpsc::Receiver<Frame>,
    staged: &mut Option<Frame>,
) -> Result<Vec<u8>> {
    let mut buf = first.encode()?;
    while buf.len() < max_sdu {
        let next = match ai_rx.try_recv() {
            Ok(f) => f,
            Err(_) => match net_rx.try_recv() {
                Ok(f) => f,
                Err(_) => break,
            },
        };
        let encoded = match next.encode() {
            Ok(e) => e,
            Err(_) => continue,
        };
        if buf.len() + encoded.len() <= max_sdu {
            buf.extend_from_slice(&encoded);
        } else {
            *staged = Some(next);
            break;
        }
    }
    Ok(buf)
}

/// Runs the BLE peripheral stack on the current single-threaded Tokio `LocalSet`.
#[allow(clippy::too_many_arguments)]
pub async fn run_ble_local(
    uart_fd: OwnedFd,
    bond_path: &Path,
    mut to_ble_rx: mpsc::Receiver<Frame>,
    from_ble_tx: mpsc::Sender<Frame>,
    mut ai_to_ble_rx: mpsc::Receiver<Frame>,
    ai_from_ble_tx: mpsc::Sender<Frame>,
    ble_reset_tx: mpsc::Sender<bool>,
    ai_ble_reset_tx: mpsc::Sender<bool>,
    boost_notify: Arc<Notify>,
    telemetry_tx: tokio::sync::watch::Sender<BleTelemetry>,
    repair_flag: Arc<AtomicBool>,
    repair_notify: Arc<tokio::sync::Notify>,
    shutdown_flag: Arc<AtomicBool>,
    shutdown_notify: Arc<tokio::sync::Notify>,
) -> Result<()> {
    let transport = H4UartTransport::new(uart_fd)?;
    let controller: ExternalController<H4UartTransport, 20> = ExternalController::new(transport);

    let mut resources: HostResources<DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX> =
        HostResources::new();
    let stack = trouble_host::new(controller, &mut resources)
        .register_l2cap_spsm(L2CAP_SPSM)
        .set_io_capabilities(IoCapabilities::DisplayOnly)
        .build();

    let mut bonds = load_bonds(bond_path);
    for b in &bonds {
        if let Err(e) = stack.add_bond_information(b.clone()) {
            log::warn!("failed restoring bond: {e:?}");
        }
    }
    if !bonds.is_empty() {
        log::info!("restored {} BLE bond(s)", bonds.len());
    }

    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server = OrbServer::new_with_config(GapConfig::Peripheral(PeripheralConfig {
        name: "orb-watch",
        appearance: &appearance::watch::SMARTWATCH,
    }))
    .map_err(|e| anyhow::anyhow!("creating GATT server: {e:?}"))?;

    let mut adv_data = [0u8; 31];
    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteServiceUuids128(&[SERVICE_UUID_LE]),
        ],
        &mut adv_data,
    )
    .map_err(|e| anyhow::anyhow!("encoding ADV data: {e:?}"))?;

    let mut scan_data = [0u8; 31];
    let scan_len = AdStructure::encode_slice(
        &[AdStructure::CompleteLocalName(b"orb-watch")],
        &mut scan_data,
    )
    .map_err(|e| anyhow::anyhow!("encoding scan response: {e:?}"))?;

    let mut rx_bytes_total: u64 = 0;
    let mut tx_bytes_total: u64 = 0;
    let mut fast_adv = true;

    let app_fut = async {
        loop {
            if shutdown_flag.load(Ordering::SeqCst) {
                log::info!("BLE host shutting down cleanly");
                return Ok(());
            }
            if repair_flag.swap(false, Ordering::SeqCst) {
                log::info!("SIGUSR1 re-pair requested: clearing saved BLE bonds");
                for b in bonds.drain(..) {
                    let _ = stack.remove_bond_information(b.identity);
                }
                let _ = fs::remove_file(bond_path);
                fast_adv = true;
            }

            let mut tel = BleTelemetry {
                connected: false,
                l2cap_open: false,
                bonded: !bonds.is_empty(),
                peer: String::new(),
                rx_bytes: rx_bytes_total,
                tx_bytes: tx_bytes_total,
            };
            let _ = telemetry_tx.send(tel.clone());
            let _ = ble_reset_tx.send(false).await;
            let _ = ai_ble_reset_tx.send(false).await;

            // Drain stale outbound frames while disconnected
            while to_ble_rx.try_recv().is_ok() {}
            while ai_to_ble_rx.try_recv().is_ok() {}

            let (adv_min_ms, adv_max_ms, adv_timeout_secs) = if fast_adv {
                (100, 200, 60)
            } else {
                (800, 1200, 300)
            };
            log::info!(
                "advertising as 'orb-watch' (bonded={}, fast={fast_adv}, {adv_min_ms}-{adv_max_ms}ms)",
                !bonds.is_empty()
            );
            let adv_params = AdvertisementParameters {
                interval_min: embassy_time::Duration::from_millis(adv_min_ms),
                interval_max: embassy_time::Duration::from_millis(adv_max_ms),
                ..Default::default()
            };
            let acceptor = peripheral
                .advertise(
                    &adv_params,
                    Advertisement::ConnectableScannableUndirected {
                        adv_data: &adv_data[..adv_len],
                        scan_data: &scan_data[..scan_len],
                    },
                )
                .await
                .map_err(|e| anyhow::anyhow!("advertise failed: {e:?}"))?;

            let conn = tokio::select! {
                res = acceptor.accept() => {
                    fast_adv = true;
                    res.map_err(|e| anyhow::anyhow!("accept failed: {e:?}"))?
                }
                _ = repair_notify.notified() => {
                    fast_adv = true;
                    continue;
                }
                _ = shutdown_notify.notified() => {
                    log::info!("shutdown requested while advertising");
                    return Ok(());
                }
                _ = tokio::time::sleep(Duration::from_secs(adv_timeout_secs)) => {
                    if fast_adv {
                        fast_adv = false;
                        log::info!("stepping down BLE advertising to slow idle interval (800-1200ms)");
                    } else {
                        log::info!("refreshing BLE advertising");
                    }
                    continue;
                }
            };
            let _ = conn.set_bondable(true);
            let peer_str = format!("{:?}", conn.peer_address());
            log::info!("BLE connected: peer={peer_str}");

            let gatt_conn = conn
                .clone()
                .with_attribute_server(&server)
                .map_err(|e| anyhow::anyhow!("with_attribute_server: {e:?}"))?;

            // Arm L2CAP CoC listener immediately before any `.await` so incoming requests are never rejected.
            let l2cap_listener = L2capChannel::listen(&stack, &conn);
            let l2cap_cfg = L2capChannelConfig {
                mtu: Some(980),
                mps: Some(247),
                flow_policy: CreditFlowPolicy::Every(2),
                initial_credits: Some(24),
            };

            // Enforce BLE 4.2 Data Length Extension (251 octets) after trouble-host's HCI_Reset.
            match tokio::time::timeout(
                Duration::from_secs(2),
                conn.update_data_length(&stack, 251, 2120),
            )
            .await
            {
                Ok(Ok(())) => log::info!("BLE DLE updated (251 octets / 2120 us)"),
                Ok(Err(e)) => log::warn!("BLE DLE update skipped: {e:?}"),
                Err(_) => log::warn!("BLE DLE update timed out"),
            }

            tel.connected = true;
            tel.peer = peer_str.clone();
            let _ = telemetry_tx.send(tel.clone());
            let _ = ble_reset_tx.send(true).await;
            let _ = ai_ble_reset_tx.send(true).await;

            let active_params = RequestedConnParams {
                min_connection_interval: embassy_time::Duration::from_millis(15),
                max_connection_interval: embassy_time::Duration::from_millis(30),
                max_latency: 0,
                supervision_timeout: embassy_time::Duration::from_millis(4000),
                min_event_length: embassy_time::Duration::from_millis(0),
                max_event_length: embassy_time::Duration::from_millis(0),
            };
            let idle_params = RequestedConnParams {
                min_connection_interval: embassy_time::Duration::from_millis(180),
                max_connection_interval: embassy_time::Duration::from_millis(240),
                max_latency: 4,
                supervision_timeout: embassy_time::Duration::from_millis(6000),
                min_event_length: embassy_time::Duration::from_millis(0),
                max_event_length: embassy_time::Duration::from_millis(0),
            };

            let mut pending_ai_out: Vec<Frame> = Vec::new();
            let mut pending_out: Vec<Frame> = Vec::new();
            let mut last_traffic = Instant::now();
            let mut l2cap_closed_since = Instant::now();
            let mut send_timeouts: u8 = 0;
            let mut is_idle_ci = false;
            let mut last_wake_sent = Instant::now() - Duration::from_secs(10);
            let mut ci_tick = tokio::time::interval(Duration::from_secs(5));

            loop {
                if shutdown_flag.load(Ordering::SeqCst) {
                    log::info!("shutdown requested: disconnecting BLE");
                    conn.disconnect();
                    return Ok(());
                }
                if !conn.is_connected() {
                    log::info!("BLE link no longer active; exiting connection loop");
                    break;
                }
                if repair_flag.load(Ordering::SeqCst) {
                    log::info!("SIGUSR1 re-pair requested while connected: disconnecting");
                    conn.disconnect();
                    break;
                }

                // Wait for L2CAP CoC to open while keeping GATT alive and buffering outbound frames.
                let opened_ch = tokio::select! {
                    _ = shutdown_notify.notified() => {
                        log::info!("shutdown requested: disconnecting BLE");
                        conn.disconnect();
                        return Ok(());
                    }
                    _ = repair_notify.notified() => {
                        log::info!("SIGUSR1 re-pair notified while connected: disconnecting");
                        conn.disconnect();
                        break;
                    }
                    ev = gatt_conn.next() => {
                        match ev {
                            GattConnectionEvent::Disconnected { reason } => {
                                log::info!("BLE disconnected: {reason:?}");
                                break;
                            }
                            GattConnectionEvent::PassKeyDisplay(key) => {
                                companion::notify_watch(format!("{:06}", key.value()).as_bytes());
                            }
                            GattConnectionEvent::PairingComplete { security_level, bond } => {
                                companion::notify_watch(b"done");
                                log::info!("pairing complete: {security_level:?}, bonded={}", bond.is_some());
                                if let Some(b) = bond {
                                    bonds.retain(|x| x.identity != b.identity);
                                    bonds.push(b);
                                    save_bonds(bond_path, &bonds);
                                    tel.bonded = true;
                                    let _ = telemetry_tx.send(tel.clone());
                                }
                            }
                            GattConnectionEvent::PairingFailed(e) => {
                                log::warn!("pairing failed: {e:?}");
                            }
                            GattConnectionEvent::BondLost => {
                                log::warn!("peer lost bond; requesting security again");
                                let _ = conn.request_security();
                            }
                            GattConnectionEvent::Gatt { event } => {
                                match event {
                                    GattEvent::Write(w) => {
                                        if w.handle() == server.tether.time_sync.handle {
                                            if let Ok(bytes) = w.value(&server.tether.time_sync) {
                                                maybe_sync_system_clock(&bytes);
                                            }
                                        }
                                        if let Ok(reply) = w.accept() {
                                            reply.send().await;
                                        }
                                    }
                                    other => {
                                        if let Ok(reply) = other.accept() {
                                            reply.send().await;
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        None
                    }
                    pending = l2cap_listener.next() => {
                        match pending {
                            Ok(p) => {
                                if p.spsm() == L2CAP_SPSM {
                                    match p.accept(&stack, &l2cap_cfg).await {
                                        Ok(ch) => Some(ch),
                                        Err(e) => {
                                            log::warn!("L2CAP accept failed: {e:?}");
                                            if !conn.is_connected() {
                                                break;
                                            }
                                            None
                                        }
                                    }
                                } else {
                                    log::warn!("rejecting unexpected L2CAP SPSM {:#06x}", p.spsm());
                                    let _ = p.reject(&stack, LeCreditConnResultCode::SpsmNotSupported).await;
                                    None
                                }
                            }
                            Err(e) => {
                                log::info!("L2CAP listener ended ({e:?}); exiting connection loop");
                                break;
                            }
                        }
                    }
                    _ = boost_notify.notified() => {
                        last_traffic = Instant::now();
                        if last_wake_sent.elapsed() >= Duration::from_secs(3) {
                            last_wake_sent = Instant::now();
                            let _ = tokio::time::timeout(
                                Duration::from_millis(800),
                                server.tether.control_wake.notify(&gatt_conn, &[0x01], false),
                            )
                            .await;
                        }
                        if is_idle_ci {
                            is_idle_ci = false;
                            let _ = tokio::time::timeout(
                                Duration::from_millis(800),
                                conn.update_connection_params(&stack, &active_params),
                            )
                            .await;
                            if !conn.is_connected() {
                                break;
                            }
                        }
                        None
                    }
                    Some(frame) = ai_to_ble_rx.recv() => {
                        last_traffic = Instant::now();
                        if last_wake_sent.elapsed() >= Duration::from_secs(2) {
                            last_wake_sent = Instant::now();
                            let _ = tokio::time::timeout(
                                Duration::from_millis(800),
                                server.tether.control_wake.notify(&gatt_conn, &[0x01], false),
                            )
                            .await;
                        }
                        if is_idle_ci {
                            is_idle_ci = false;
                            let _ = tokio::time::timeout(
                                Duration::from_millis(800),
                                conn.update_connection_params(&stack, &active_params),
                            )
                            .await;
                            if !conn.is_connected() {
                                break;
                            }
                        }
                        if pending_ai_out.len() < 64 {
                            pending_ai_out.push(frame);
                        }
                        None
                    }
                    Some(frame) = to_ble_rx.recv() => {
                        last_traffic = Instant::now();
                        if last_wake_sent.elapsed() >= Duration::from_secs(2) {
                            last_wake_sent = Instant::now();
                            match tokio::time::timeout(
                                Duration::from_millis(800),
                                server.tether.control_wake.notify(&gatt_conn, &[0x01], false),
                            )
                            .await
                            {
                                Ok(Ok(())) => {
                                    log::info!("sent GATT WAKE notification to iOS OrbBridge");
                                }
                                Ok(Err(e)) => {
                                    log::debug!("wake notify skipped: {e:?}");
                                }
                                Err(_) => {
                                    log::warn!("GATT WAKE notify timed out");
                                }
                            }
                        }
                        if is_idle_ci {
                            is_idle_ci = false;
                            let _ = tokio::time::timeout(
                                Duration::from_millis(800),
                                conn.update_connection_params(&stack, &active_params),
                            )
                            .await;
                            if !conn.is_connected() {
                                break;
                            }
                        }
                        if pending_out.len() < 64 {
                            pending_out.push(frame);
                        }
                        None
                    }
                    _ = ci_tick.tick() => {
                        tel.rx_bytes = rx_bytes_total;
                        tel.tx_bytes = tx_bytes_total;
                        let _ = telemetry_tx.send(tel.clone());
                        if l2cap_closed_since.elapsed() >= Duration::from_secs(10) {
                            log::warn!("L2CAP channel did not open within 10s; disconnecting BLE to recover");
                            conn.disconnect();
                            break;
                        }
                        if !is_idle_ci && last_traffic.elapsed() >= IDLE_CI_THRESHOLD {
                            is_idle_ci = true;
                            let _ = tokio::time::timeout(
                                Duration::from_secs(2),
                                conn.update_connection_params(&stack, &idle_params),
                            )
                            .await;
                            if !conn.is_connected() {
                                break;
                            }
                            log::debug!("BLE link idle -> switched to low-power 180-240ms CI");
                        }
                        None
                    }
                };

                let Some(ch) = opened_ch else {
                    continue;
                };

                log::info!(
                    "L2CAP CoC opened (spsm={:#06x}, mtu={}, peer_mtu={})",
                    ch.spsm(),
                    ch.mtu(),
                    ch.peer_mtu()
                );
                let now_open = Instant::now();
                last_traffic = now_open;
                tel.l2cap_open = true;
                let _ = telemetry_tx.send(tel.clone());

                let max_sdu = (ch.peer_mtu() as usize).min(980).max(23);
                let (mut l2cap_tx, mut l2cap_rx) = ch.split();
                let rx_bytes_delta = AtomicU64::new(0);
                let last_rx_cell = Cell::new(now_open);
                let last_traffic_cell = Cell::new(last_traffic);
                let rx_activity_notify = tokio::sync::Notify::new();
                let rx_closed_notify = tokio::sync::Notify::new();
                let ctrl_done_notify = tokio::sync::Notify::new();
                let rx_abort_flag = AtomicBool::new(false);

                // Dedicated uncancellable RX task: L2capChannelReader::receive() is NOT cancel-safe
                // because `trouble-host` pops the SDU before awaiting async credit `flow_control()`.
                let (replies, mut settings_rx) = mpsc::channel(96);
                let rx_fut = async {
                    let mut transfer = companion::Transfer::default();
                    let limit = Arc::new(tokio::sync::Semaphore::new(1));
                    let mut decoder = FrameDecoder::default();
                    let mut l2cap_rx_buf = [0u8; 2048];
                    loop {
                        let recv_res = tokio::select! {
                            biased;
                            _ = ctrl_done_notify.notified() => break,
                            r = l2cap_rx.receive(&stack, &mut l2cap_rx_buf) => r,
                        };
                        match recv_res {
                            Ok(n) if n > 0 => {
                                rx_bytes_delta.fetch_add(n as u64, Ordering::Relaxed);
                                let now = Instant::now();
                                last_rx_cell.set(now);
                                last_traffic_cell.set(now);
                                rx_activity_notify.notify_one();
                                match decoder.push(&l2cap_rx_buf[..n]) {
                                    Ok(frames) => {
                                        for f in frames {
                                            if matches!(f.kind, FrameKind::Ping | FrameKind::Settings) {
                                                let trusted = conn.is_bonded_peer() && matches!(
                                                    conn.security_level(),
                                                    Ok(trouble_host::connection::SecurityLevel::EncryptedAuthenticated)
                                                );
                                                if f.kind == FrameKind::Settings {
                                                    if trusted {
                                                        let id = f.stream_id;
                                                        if let Some(bytes) = transfer.receive(f) {
                                                            if let Ok(permit) = limit.clone().try_acquire_owned() {
                                                                let tx = replies.clone();
                                                                tokio::spawn(async move {
                                                                    let _permit = permit;
                                                                    companion::respond(id, bytes, tx).await;
                                                                });
                                                            }
                                                        }
                                                    }
                                                    continue;
                                                }
                                                if f.payload.get(9..) == Some(b"ORB1") {
                                                    if let Ok((seq, _)) = crate::mux::parse_ping_pong(&f.payload) {
                                                        let _ = replies.try_send(companion::telemetry(seq, trusted));
                                                    }
                                                    continue;
                                                }
                                            }
                                            let res = if f.kind.is_ai() {
                                                ai_from_ble_tx.send(f).await
                                            } else {
                                                from_ble_tx.send(f).await
                                            };
                                            if res.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!("mux decode error: {e}; closing L2CAP channel");
                                        l2cap_rx.disconnect();
                                        break;
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(e) => {
                                if !rx_abort_flag.load(Ordering::Relaxed) {
                                    log::info!("L2CAP CoC closed: {e:?}");
                                }
                                break;
                            }
                        }
                    }
                    rx_closed_notify.notify_one();
                };

                let mut l2cap_ci_tick = tokio::time::interval(Duration::from_secs(10));
                let ctrl_tx_fut = async {
                    let mut exit_reason: Option<L2capSessionExit> = None;
                    let mut staged_tx: Option<Frame> = None;

                    for frame in pending_ai_out.drain(..).chain(pending_out.drain(..)) {
                        if let Ok(encoded) = frame.encode() {
                            tx_bytes_total += encoded.len() as u64;
                            match send_l2cap_encoded(&mut l2cap_tx, &stack, &encoded).await {
                                SendL2capOutcome::Ok => {
                                    send_timeouts = 0;
                                }
                                SendL2capOutcome::Err(e) => {
                                    log::warn!("L2CAP send failed: {e}");
                                    exit_reason = Some(if !conn.is_connected() {
                                        log::info!("BLE disconnected during L2CAP flush");
                                        L2capSessionExit::BleDisconnected
                                    } else {
                                        L2capSessionExit::ChannelClosed
                                    });
                                    break;
                                }
                                SendL2capOutcome::Timeout => {
                                    log::warn!("L2CAP send timed out; closing channel");
                                    send_timeouts = send_timeouts.saturating_add(1);
                                    if (send_timeouts >= 2
                                        && last_rx_cell.get().elapsed() >= Duration::from_secs(12))
                                        || !conn.is_connected()
                                    {
                                        log::warn!("L2CAP stalled with no RX; disconnecting BLE to recover");
                                        conn.disconnect();
                                        exit_reason = Some(L2capSessionExit::BleDisconnected);
                                    } else {
                                        exit_reason = Some(L2capSessionExit::ChannelClosed);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    let exit = if let Some(r) = exit_reason {
                        r
                    } else {
                        loop {
                            if shutdown_flag.load(Ordering::SeqCst) {
                                log::info!("shutdown requested: disconnecting BLE");
                                conn.disconnect();
                                break L2capSessionExit::Shutdown;
                            }
                            if !conn.is_connected() {
                                log::info!("BLE link no longer active; exiting connection loop");
                                break L2capSessionExit::BleDisconnected;
                            }
                            if repair_flag.load(Ordering::SeqCst) {
                                log::info!("SIGUSR1 re-pair requested while connected: disconnecting");
                                conn.disconnect();
                                break L2capSessionExit::BleDisconnected;
                            }

                            let next_outbound = if let Some(frame) = staged_tx.take() {
                                Some(frame)
                            } else {
                                tokio::select! {
                                    biased;
                                    _ = shutdown_notify.notified() => {
                                        log::info!("shutdown requested: disconnecting BLE");
                                        conn.disconnect();
                                        break L2capSessionExit::Shutdown;
                                    }
                                    _ = repair_notify.notified() => {
                                        log::info!("SIGUSR1 re-pair notified while connected: disconnecting");
                                        conn.disconnect();
                                        break L2capSessionExit::BleDisconnected;
                                    }
                                    _ = rx_closed_notify.notified() => {
                                        if !conn.is_connected() {
                                            log::info!("BLE disconnected during L2CAP I/O");
                                            break L2capSessionExit::BleDisconnected;
                                        }
                                        break L2capSessionExit::ChannelClosed;
                                    }
                                    _ = boost_notify.notified() => {
                                        last_traffic_cell.set(Instant::now());
                                        if last_rx_cell.get().elapsed() >= Duration::from_secs(3)
                                            && last_wake_sent.elapsed() >= Duration::from_secs(3)
                                        {
                                            last_wake_sent = Instant::now();
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(800),
                                                server.tether.control_wake.notify(&gatt_conn, &[0x01], false),
                                            )
                                            .await;
                                        }
                                        if is_idle_ci {
                                            is_idle_ci = false;
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(800),
                                                conn.update_connection_params(&stack, &active_params),
                                            )
                                            .await;
                                            if !conn.is_connected() {
                                                break L2capSessionExit::BleDisconnected;
                                            }
                                        }
                                        None
                                    }
                                    Some(frame) = settings_rx.recv() => Some(frame),
                                    Some(frame) = ai_to_ble_rx.recv() => Some(frame),
                                    Some(frame) = to_ble_rx.recv() => Some(frame),
                                    _ = rx_activity_notify.notified() => {
                                        send_timeouts = 0;
                                        if is_idle_ci {
                                            is_idle_ci = false;
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(800),
                                                conn.update_connection_params(&stack, &active_params),
                                            )
                                            .await;
                                            if !conn.is_connected() {
                                                break L2capSessionExit::BleDisconnected;
                                            }
                                        }
                                        None
                                    }
                                    ev = gatt_conn.next() => {
                                        match ev {
                                            GattConnectionEvent::Disconnected { reason } => {
                                                log::info!("BLE disconnected: {reason:?}");
                                                break L2capSessionExit::BleDisconnected;
                                            }
                                            GattConnectionEvent::PassKeyDisplay(key) => {
                                                companion::notify_watch(format!("{:06}", key.value()).as_bytes());
                                            }
                                            GattConnectionEvent::PairingComplete { security_level, bond } => {
                                                companion::notify_watch(b"done");
                                                log::info!("pairing complete: {security_level:?}, bonded={}", bond.is_some());
                                                if let Some(b) = bond {
                                                    bonds.retain(|x| x.identity != b.identity);
                                                    bonds.push(b);
                                                    save_bonds(bond_path, &bonds);
                                                    tel.bonded = true;
                                                    let _ = telemetry_tx.send(tel.clone());
                                                }
                                            }
                                            GattConnectionEvent::PairingFailed(e) => {
                                                log::warn!("pairing failed: {e:?}");
                                            }
                                            GattConnectionEvent::BondLost => {
                                                log::warn!("peer lost bond; requesting security again");
                                                let _ = conn.request_security();
                                            }
                                            GattConnectionEvent::Gatt { event } => {
                                                match event {
                                                    GattEvent::Write(w) => {
                                                        if w.handle() == server.tether.time_sync.handle {
                                                            if let Ok(bytes) = w.value(&server.tether.time_sync) {
                                                                maybe_sync_system_clock(&bytes);
                                                            }
                                                        }
                                                        if let Ok(reply) = w.accept() {
                                                            reply.send().await;
                                                        }
                                                    }
                                                    other => {
                                                        if let Ok(reply) = other.accept() {
                                                            reply.send().await;
                                                        }
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                        None
                                    }
                                    _ = l2cap_ci_tick.tick() => {
                                        let next_rx = rx_bytes_total + rx_bytes_delta.load(Ordering::Relaxed);
                                        if tel.rx_bytes != next_rx || tel.tx_bytes != tx_bytes_total {
                                            tel.rx_bytes = next_rx;
                                            tel.tx_bytes = tx_bytes_total;
                                            let _ = telemetry_tx.send(tel.clone());
                                        }
                                        if !is_idle_ci && last_traffic_cell.get().elapsed() >= IDLE_CI_THRESHOLD {
                                            is_idle_ci = true;
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(800),
                                                conn.update_connection_params(&stack, &idle_params),
                                            )
                                            .await;
                                            if !conn.is_connected() {
                                                break L2capSessionExit::BleDisconnected;
                                            }
                                            log::debug!("BLE link idle -> switched to low-power 180-240ms CI");
                                        }
                                        None
                                    }
                                }
                            };

                            let Some(frame) = next_outbound else {
                                continue;
                            };

                            last_traffic_cell.set(Instant::now());
                            if last_rx_cell.get().elapsed() >= Duration::from_secs(4)
                                && last_wake_sent.elapsed() >= Duration::from_secs(3)
                            {
                                last_wake_sent = Instant::now();
                                match tokio::time::timeout(
                                    Duration::from_millis(800),
                                    server.tether.control_wake.notify(&gatt_conn, &[0x01], false),
                                )
                                .await
                                {
                                    Ok(Ok(())) => {
                                        log::info!("sent GATT WAKE notification to iOS OrbBridge");
                                    }
                                    Ok(Err(e)) => {
                                        log::debug!("wake notify skipped: {e:?}");
                                    }
                                    Err(_) => {
                                        log::warn!("GATT WAKE notify timed out");
                                    }
                                }
                            }
                            if is_idle_ci {
                                is_idle_ci = false;
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(800),
                                    conn.update_connection_params(&stack, &active_params),
                                )
                                .await;
                                if !conn.is_connected() {
                                    break L2capSessionExit::BleDisconnected;
                                }
                            }
                            if let Ok(encoded) = collect_coalesced_batch(
                                frame,
                                max_sdu,
                                &mut ai_to_ble_rx,
                                &mut to_ble_rx,
                                &mut staged_tx,
                            ) {
                                tx_bytes_total += encoded.len() as u64;
                                match send_l2cap_encoded(&mut l2cap_tx, &stack, &encoded).await {
                                    SendL2capOutcome::Ok => {
                                        send_timeouts = 0;
                                    }
                                    SendL2capOutcome::Err(e) => {
                                        log::warn!("L2CAP send failed: {e}");
                                        if !conn.is_connected() {
                                            log::info!("BLE disconnected during L2CAP I/O");
                                            break L2capSessionExit::BleDisconnected;
                                        }
                                        break L2capSessionExit::ChannelClosed;
                                    }
                                    SendL2capOutcome::Timeout => {
                                        log::warn!("L2CAP send timed out; closing channel");
                                        send_timeouts = send_timeouts.saturating_add(1);
                                        if (send_timeouts >= 2
                                            && last_rx_cell.get().elapsed() >= Duration::from_secs(12))
                                            || !conn.is_connected()
                                        {
                                            log::warn!("L2CAP stalled with no RX; disconnecting BLE to recover");
                                            conn.disconnect();
                                            break L2capSessionExit::BleDisconnected;
                                        }
                                        break L2capSessionExit::ChannelClosed;
                                    }
                                }
                            }
                        }
                    };

                    rx_abort_flag.store(true, Ordering::Relaxed);
                    l2cap_tx.disconnect();
                    ctrl_done_notify.notify_one();
                    exit
                };

                let ((), session_exit) = tokio::join!(rx_fut, ctrl_tx_fut);

                rx_bytes_total += rx_bytes_delta.load(Ordering::Relaxed);
                last_traffic = last_traffic_cell.get();
                l2cap_closed_since = Instant::now();
                tel.l2cap_open = false;
                tel.rx_bytes = rx_bytes_total;
                tel.tx_bytes = tx_bytes_total;
                let _ = telemetry_tx.send(tel.clone());

                match session_exit {
                    L2capSessionExit::Shutdown => return Ok(()),
                    L2capSessionExit::BleDisconnected => {
                        let _ = ai_ble_reset_tx.send(false).await;
                        break;
                    }
                    L2capSessionExit::ChannelClosed => {
                        let _ = ai_ble_reset_tx.send(false).await;
                    }
                }
            }
        }
    };

    tokio::select! {
        r = runner.run() => {
            r.map_err(|e| anyhow::anyhow!("trouble runner exited: {e:?}"))
        }
        r = app_fut => r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_uuid_adv_fits_legacy_31_byte_packet() {
        let mut adv = [0u8; 31];
        let adv_len = AdStructure::encode_slice(
            &[
                AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
                AdStructure::CompleteServiceUuids128(&[SERVICE_UUID_LE]),
            ],
            &mut adv,
        )
        .expect("ADV data fits in 31 bytes");
        assert!(adv_len <= 31);

        let mut scan = [0u8; 31];
        let scan_len = AdStructure::encode_slice(
            &[AdStructure::CompleteLocalName(b"orb-watch")],
            &mut scan,
        )
        .expect("scan response fits in 31 bytes");
        assert!(scan_len <= 31);
    }

    #[test]
    fn sanitize_hci_event_rewrites_ll_privacy_errors_only() {
        // 0x0E CmdComplete for LE_Set_Address_Resolution_Enable (0x202D) with status 0x17
        let mut ll_priv = [0x0E, 0x04, 0x01, 0x2D, 0x20, 0x17];
        sanitize_hci_event(&mut ll_priv);
        assert_eq!(ll_priv[5], 0x00);

        // 0x0E CmdComplete for LE_Long_Term_Key_Request_Reply (0x201A) must keep non-zero status
        let mut ltk_reply = [0x0E, 0x06, 0x01, 0x1A, 0x20, 0x17, 0x40, 0x00];
        sanitize_hci_event(&mut ltk_reply);
        assert_eq!(ltk_reply[5], 0x17);
    }

    #[test]
    fn should_drop_hci_event_filters_post_disconnect_encryption_events() {
        // 0x08 EncryptionChangeV1: status 0x16 (LocalHostTerm) & 0x13 (RemoteUserTerm) -> drop
        assert!(should_drop_hci_event(&[0x08, 0x04, 0x16, 0x40, 0x00, 0x00]));
        assert!(should_drop_hci_event(&[0x08, 0x04, 0x13, 0x40, 0x00, 0x00]));
        // 0x08 EncryptionChangeV1: status 0x00 (success) & 0x06 (PinOrKeyMissing) -> keep
        assert!(!should_drop_hci_event(&[0x08, 0x04, 0x00, 0x40, 0x00, 0x01]));
        assert!(!should_drop_hci_event(&[0x08, 0x04, 0x06, 0x40, 0x00, 0x00]));
        // 0x30 EncryptionKeyRefreshComplete: status 0x16 -> drop, status 0x00 -> keep
        assert!(should_drop_hci_event(&[0x30, 0x03, 0x16, 0x40, 0x00]));
        assert!(!should_drop_hci_event(&[0x30, 0x03, 0x00, 0x40, 0x00]));
    }

    #[test]
    fn coalesces_prioritized_ai_and_net_frames_into_single_sdu() {
        use crate::mux::FrameKind;
        let (ai_tx, mut ai_rx) = mpsc::channel(16);
        let (net_tx, mut net_rx) = mpsc::channel(16);

        let f_net_small = Frame::tcp_window(1, 8192);
        let f_ai_1 = Frame::new(FrameKind::AiAudioUp, 2, vec![0xAA; 200]);
        let f_ai_2 = Frame::new(FrameKind::AiAudioUpEnd, 2, Vec::new());
        let f_net_big = Frame::tcp_data(1, vec![0xBB; 900]);

        net_tx.try_send(f_net_small.clone()).unwrap();
        net_tx.try_send(f_net_big.clone()).unwrap();
        ai_tx.try_send(f_ai_2.clone()).unwrap();

        let mut staged = None;
        let batch = collect_coalesced_batch(
            f_ai_1.clone(),
            980,
            &mut ai_rx,
            &mut net_rx,
            &mut staged,
        )
        .expect("coalesce batch");

        // f_ai_1 (205) + f_ai_2 (5) + f_net_small (9) = 219 <= 980; f_net_big (905) overflows into staged
        assert_eq!(batch.len(), 205 + 5 + 9);
        assert_eq!(staged, Some(f_net_big.clone()));

        let mut dec = FrameDecoder::default();
        let decoded = dec.push(&batch).expect("decode coalesced");
        assert_eq!(decoded, vec![f_ai_1, f_ai_2, f_net_small]);
    }
}
