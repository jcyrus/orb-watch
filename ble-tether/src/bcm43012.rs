//! BCM43012 Bluetooth hardware bring-up on SM-R800 (`/dev/ttySAC5` + rfkill + Broadcom `.hcd`).

use anyhow::{bail, Context, Result};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_UART_PATH: &str = "/dev/ttySAC5";
pub const DEFAULT_HCD_PATH: &str = "/vendor/data/r800dev/fw/bt/BCM43012B0_002.001.021.0153.0156.hcd";
pub const DEFAULT_BD_ADDR_PATH: &str = "/run/bt_addr";

const HCI_PACKET_CMD: u8 = 0x01;
const HCI_PACKET_EVT: u8 = 0x04;
const EVT_CMD_COMPLETE: u8 = 0x0E;

const OPCODE_HCI_RESET: u16 = 0x0C03;
const OPCODE_LE_WRITE_DEF_DATA_LEN: u16 = 0x2024;
const OPCODE_BCM_WRITE_BD_ADDR: u16 = 0xFC01;
const OPCODE_BCM_UPDATE_BAUDRATE: u16 = 0xFC18;
const OPCODE_BCM_DOWNLOAD_MINIDRV: u16 = 0xFC2E;

const TARGET_BAUD_RATE: u32 = 3_000_000;
const FW_PATCH_SETTLEMENT_DELAY: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HcdRecord {
    pub opcode: u16,
    pub params: Vec<u8>,
}

/// Parses a Broadcom `.hcd` firmware patch file into sequential HCI command records.
///
/// Each record is `[opcode_lo, opcode_hi, param_len, params[param_len]]`.
pub fn parse_hcd(bytes: &[u8]) -> Result<Vec<HcdRecord>> {
    let mut records = Vec::new();
    let mut off = 0usize;
    while off < bytes.len() {
        if off + 3 > bytes.len() {
            bail!(
                "truncated HCD header at offset {off} ({} bytes remaining)",
                bytes.len() - off
            );
        }
        let opcode = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
        let len = bytes[off + 2] as usize;
        off += 3;
        if off + len > bytes.len() {
            bail!(
                "truncated HCD payload for opcode {opcode:#06x} at offset {off}: need {len}, have {}",
                bytes.len() - off
            );
        }
        records.push(HcdRecord {
            opcode,
            params: bytes[off..off + len].to_vec(),
        });
        off += len;
    }
    if records.is_empty() {
        bail!("HCD file contains no records");
    }
    Ok(records)
}

/// Parses a Bluetooth address string (`"AA:BB:CC:DD:EE:FF"` or `"AABBCCDDEEFF"`)
/// into **LSB-first** `[u8; 6]` as required by HCI `0xFC01` and `trouble-host` `BdAddr`.
pub fn parse_bd_addr_str(s: &str) -> Result<[u8; 6]> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        bail!("expected 12 hex digits for BD_ADDR, got {:?}", s.trim());
    }
    let mut msb = [0u8; 6];
    for i in 0..6 {
        msb[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("invalid hex byte in BD_ADDR {:?}", s.trim()))?;
    }
    if msb == [0; 6] || msb == [0xFF; 6] {
        bail!("invalid all-zero or broadcast BD_ADDR {:?}", s.trim());
    }
    Ok([msb[5], msb[4], msb[3], msb[2], msb[1], msb[0]])
}

/// Reads the factory BD_ADDR from `path` (LSB-first), or falls back to a deterministic
/// locally-administered address if the file is absent.
pub fn load_bd_addr_or_fallback(path: &str) -> [u8; 6] {
    match fs::read_to_string(path) {
        Ok(raw) => match parse_bd_addr_str(&raw) {
            Ok(addr) => return addr,
            Err(e) => log::warn!("ignoring invalid BD_ADDR in {path}: {e}; using fallback"),
        },
        Err(e) => log::warn!("could not read {path}: {e}; using fallback BD_ADDR"),
    }
    // Fallback locally-administered static address ("02:52:38:30:30:01" -> LSB-first)
    [0x01, 0x30, 0x30, 0x38, 0x52, 0x02]
}

/// Locates `/sys/class/rfkill/rfkill*` whose `type` is `"bluetooth"`.
pub fn find_bluetooth_rfkill() -> Result<PathBuf> {
    let entries = fs::read_dir("/sys/class/rfkill").context("reading /sys/class/rfkill")?;
    for entry in entries.flatten() {
        let dir = entry.path();
        let ty = fs::read_to_string(dir.join("type")).unwrap_or_default();
        if ty.trim() == "bluetooth" {
            return Ok(dir);
        }
    }
    bail!("no bluetooth rfkill device found in /sys/class/rfkill")
}

/// Power-cycles the BCM43012 via `r800-bt-power` rfkill (`0` -> `1`).
pub fn power_cycle_rfkill(rfkill_dir: &Path) -> Result<()> {
    let state_path = rfkill_dir.join("state");
    fs::write(&state_path, b"0\n")
        .with_context(|| format!("blocking rfkill at {}", state_path.display()))?;
    thread::sleep(Duration::from_millis(100));
    fs::write(&state_path, b"1\n")
        .with_context(|| format!("unblocking rfkill at {}", state_path.display()))?;
    // r800-bt-power sleeps 100 ms internally; give UART lines an extra 50 ms to settle.
    thread::sleep(Duration::from_millis(50));
    Ok(())
}

/// Opens a serial port in raw 8N1 mode with hardware RTS/CTS flow control.
pub fn open_uart_raw(path: &str, baud: libc::speed_t) -> Result<OwnedFd> {
    let c_path = std::ffi::CString::new(path).context("UART path contains NUL")?;
    let raw_fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("opening UART {path}"));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    set_uart_baud(fd.as_raw_fd(), baud)?;
    Ok(fd)
}

/// Configures an open UART fd for raw HCI H4 with hardware RTS/CTS at `baud`.
pub fn set_uart_baud(fd: RawFd, baud: libc::speed_t) -> Result<()> {
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut tio) } != 0 {
        return Err(std::io::Error::last_os_error()).context("tcgetattr");
    }
    unsafe { libc::cfmakeraw(&mut tio) };
    tio.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::CSTOPB);
    tio.c_cflag |= libc::CS8 | libc::CLOCAL | libc::CREAD | libc::CRTSCTS;
    tio.c_cc[libc::VMIN] = 1;
    tio.c_cc[libc::VTIME] = 0;

    if unsafe { libc::cfsetspeed(&mut tio, baud) } != 0 {
        return Err(std::io::Error::last_os_error()).context("cfsetspeed");
    }
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &tio) } != 0 {
        return Err(std::io::Error::last_os_error()).context("tcsetattr");
    }
    unsafe { libc::tcflush(fd, libc::TCIOFLUSH) };
    Ok(())
}

#[cfg(target_os = "linux")]
fn target_high_baud() -> libc::speed_t {
    libc::B3000000
}

#[cfg(not(target_os = "linux"))]
fn target_high_baud() -> libc::speed_t {
    libc::B115200
}

/// Sets or clears `O_NONBLOCK` on an open file descriptor.
pub fn set_nonblocking(fd: RawFd, nonblocking: bool) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error()).context("fcntl(F_GETFL)");
    }
    let next = if nonblocking {
        flags | libc::O_NONBLOCK
    } else {
        flags & !libc::O_NONBLOCK
    };
    if unsafe { libc::fcntl(fd, libc::F_SETFL, next) } < 0 {
        return Err(std::io::Error::last_os_error()).context("fcntl(F_SETFL)");
    }
    Ok(())
}

/// Initializes the BCM43012 over `/dev/ttySAC5`, loads the `.hcd` firmware patch,
/// switches to 3 Mbps, programs the factory `BD_ADDR`, enables BLE 4.2 DLE,
/// and returns the UART fd (blocking mode until `AsyncFd` sets non-blocking) and LSB-first `bd_addr`.
pub fn init_controller(
    uart_path: &str,
    hcd_path: &str,
    bd_addr_path: &str,
) -> Result<(OwnedFd, [u8; 6])> {
    let rfkill_dir = find_bluetooth_rfkill()?;
    log::info!("power-cycling Bluetooth rfkill at {}", rfkill_dir.display());
    power_cycle_rfkill(&rfkill_dir)?;

    let mut uart = open_uart_raw(uart_path, libc::B115200)?;

    log::info!("sending initial HCI_Reset at 115200 baud");
    send_hci_cmd(&mut uart, OPCODE_HCI_RESET, &[], Duration::from_secs(2))
        .context("initial HCI_Reset")?;

    let hcd_bytes =
        fs::read(hcd_path).with_context(|| format!("reading Broadcom HCD patch {hcd_path}"))?;
    let records = parse_hcd(&hcd_bytes)?;
    log::info!(
        "downloading Broadcom HCD ({} bytes, {} HCI records)...",
        hcd_bytes.len(),
        records.len()
    );

    send_hci_cmd(
        &mut uart,
        OPCODE_BCM_DOWNLOAD_MINIDRV,
        &[],
        Duration::from_secs(2),
    )
    .context("HCI_VSC_DOWNLOAD_MINIDRV (0xFC2E)")?;
    thread::sleep(Duration::from_millis(50));

    for (idx, rec) in records.iter().enumerate() {
        send_hci_cmd(&mut uart, rec.opcode, &rec.params, Duration::from_secs(2)).with_context(
            || {
                format!(
                    "HCD record {idx}/{} opcode {:#06x}",
                    records.len(),
                    rec.opcode
                )
            },
        )?;
    }

    log::info!(
        "HCD download complete; settling {} ms",
        FW_PATCH_SETTLEMENT_DELAY.as_millis()
    );
    thread::sleep(FW_PATCH_SETTLEMENT_DELAY);
    unsafe { libc::tcflush(uart.as_raw_fd(), libc::TCIOFLUSH) };

    // Post-HCD launch resets controller baud rate back to 115200.
    send_hci_cmd(&mut uart, OPCODE_HCI_RESET, &[], Duration::from_secs(2))
        .context("post-HCD HCI_Reset")?;

    let mut baud_payload = [0u8; 6];
    baud_payload[2..6].copy_from_slice(&TARGET_BAUD_RATE.to_le_bytes());
    send_hci_cmd(
        &mut uart,
        OPCODE_BCM_UPDATE_BAUDRATE,
        &baud_payload,
        Duration::from_secs(2),
    )
    .context("HCI_VSC_UPDATE_BAUDRATE (3 Mbps)")?;

    set_uart_baud(uart.as_raw_fd(), target_high_baud())?;
    thread::sleep(Duration::from_millis(20));
    log::info!("UART5 switched to {TARGET_BAUD_RATE} baud");

    // Verify communication at 3 Mbps before setting address.
    let bd_addr = load_bd_addr_or_fallback(bd_addr_path);
    send_hci_cmd(
        &mut uart,
        OPCODE_BCM_WRITE_BD_ADDR,
        &bd_addr,
        Duration::from_secs(2),
    )
    .context("HCI_VSC_WRITE_BD_ADDR (0xFC01)")?;
    log::info!(
        "BD_ADDR set to {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        bd_addr[5],
        bd_addr[4],
        bd_addr[3],
        bd_addr[2],
        bd_addr[1],
        bd_addr[0]
    );

    // Enable BLE 4.2 Data Length Extension (251 octets, 2120 us) if supported.
    let mut dle_params = [0u8; 4];
    dle_params[0..2].copy_from_slice(&251u16.to_le_bytes());
    dle_params[2..4].copy_from_slice(&2120u16.to_le_bytes());
    if let Err(e) = send_hci_cmd(
        &mut uart,
        OPCODE_LE_WRITE_DEF_DATA_LEN,
        &dle_params,
        Duration::from_secs(1),
    ) {
        log::warn!("LE_Write_Suggested_Default_Data_Length skipped: {e}");
    }

    Ok((uart, bd_addr))
}

fn send_hci_cmd(fd: &mut OwnedFd, opcode: u16, params: &[u8], timeout: Duration) -> Result<()> {
    if params.len() > u8::MAX as usize {
        bail!("HCI command {opcode:#06x} params too long: {}", params.len());
    }
    let mut pkt = Vec::with_capacity(4 + params.len());
    pkt.push(HCI_PACKET_CMD);
    pkt.extend_from_slice(&opcode.to_le_bytes());
    pkt.push(params.len() as u8);
    pkt.extend_from_slice(params);

    let mut file = unsafe { fs::File::from_raw_fd(fd.as_raw_fd()) };
    let write_res = file.write_all(&pkt).and_then(|_| file.flush());
    std::mem::forget(file);
    write_res.with_context(|| format!("writing HCI cmd {opcode:#06x}"))?;

    let deadline = Instant::now() + timeout;
    loop {
        let evt = read_hci_event(fd.as_raw_fd(), deadline)?;
        if evt.len() >= 5 && evt[0] == EVT_CMD_COMPLETE {
            let evt_opcode = u16::from_le_bytes([evt[3], evt[4]]);
            if evt_opcode == opcode {
                let status = evt.get(5).copied().unwrap_or(0xFF);
                if status != 0 {
                    bail!("HCI cmd {opcode:#06x} failed with status {status:#04x}");
                }
                return Ok(());
            }
        }
    }
}

fn read_hci_event(fd: RawFd, deadline: Instant) -> Result<Vec<u8>> {
    loop {
        let ptype = read_exact_timeout(fd, 1, deadline)?[0];
        if ptype != HCI_PACKET_EVT {
            bail!("unexpected HCI packet type {ptype:#04x} while waiting for event");
        }
        let hdr = read_exact_timeout(fd, 2, deadline)?;
        let evt_code = hdr[0];
        let plen = hdr[1] as usize;
        let payload = if plen > 0 {
            read_exact_timeout(fd, plen, deadline)?
        } else {
            Vec::new()
        };
        let mut full = Vec::with_capacity(2 + plen);
        full.push(evt_code);
        full.push(hdr[1]);
        full.extend_from_slice(&payload);
        return Ok(full);
    }
}

fn read_exact_timeout(fd: RawFd, len: usize, deadline: Instant) -> Result<Vec<u8>> {
    let mut out = vec![0u8; len];
    let mut got = 0usize;
    while got < len {
        let now = Instant::now();
        if now >= deadline {
            bail!("HCI UART read timeout (got {got}/{len} bytes)");
        }
        let rem_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("poll UART");
        }
        if rc == 0 {
            bail!("HCI UART read timeout waiting for {len} bytes");
        }
        let mut file = unsafe { fs::File::from_raw_fd(fd) };
        let read_res = file.read(&mut out[got..]);
        std::mem::forget(file);
        let n = read_res.context("reading UART")?;
        if n == 0 {
            bail!("unexpected EOF on HCI UART");
        }
        got += n;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_hcd_records() {
        // Record 1: 0xFC4C (len=2, [0x01, 0x02]); Record 2: 0xFC4E (len=4, [0xFF; 4])
        let blob = [
            0x4C, 0xFC, 0x02, 0x01, 0x02,
            0x4E, 0xFC, 0x04, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        let records = parse_hcd(&blob).expect("parse synthetic HCD");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].opcode, 0xFC4C);
        assert_eq!(records[0].params, vec![0x01, 0x02]);
        assert_eq!(records[1].opcode, 0xFC4E);
        assert_eq!(records[1].params, vec![0xFF, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn parses_real_bcm43012_hcd_blob() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../blobs/fw/bt/BCM43012B0_002.001.021.0153.0156.hcd");
        if !path.exists() {
            return;
        }
        let raw = fs::read(&path).expect("read BCM43012 HCD blob");
        let records = parse_hcd(&raw).expect("parse HCD records");
        assert!(records.len() > 100);
        assert_eq!(records[0].opcode, 0xFC4C);
        let last = records.last().expect("non-empty");
        assert_eq!(last.opcode, 0xFC4E);
        assert_eq!(last.params, vec![0xFF, 0xFF, 0xFF, 0xFF]);
    }

    #[test]
    fn rejects_truncated_hcd() {
        assert!(parse_hcd(&[]).is_err());
        assert!(parse_hcd(&[0x4C, 0xFC]).is_err());
        assert!(parse_hcd(&[0x4C, 0xFC, 0x04, 0x01, 0x02]).is_err());
    }

    #[test]
    fn parses_bd_addr_into_lsb_order() {
        let addr = parse_bd_addr_str("AA:BB:CC:DD:EE:FF\n").expect("valid mac");
        assert_eq!(addr, [0xFF, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA]);
        let compact = parse_bd_addr_str("112233445566").expect("compact hex");
        assert_eq!(compact, [0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
        assert!(parse_bd_addr_str("00:00:00:00:00:00").is_err());
        assert!(parse_bd_addr_str("ZZ:BB:CC:DD:EE:FF").is_err());
    }
}
