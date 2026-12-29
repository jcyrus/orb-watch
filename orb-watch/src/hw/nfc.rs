//! Pure-Rust userspace NXP PN80T NCI 1.0 + NFC Forum Type 4 Tag (NDEF) driver
//! over `/dev/i2c-4` (0x2b) + GPIO chardev v1.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::JoinHandle,
    time::Instant,
};
use tokio::sync::mpsc;

pub const CARDS_STORE_PATH: &str = "/etc/orb-watch/nfc-cards.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NfcCardProfile {
    pub name: String,
    pub url: String,
}

fn default_uid_hex() -> String {
    "12345678".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NfcCardDeck {
    #[serde(default)]
    pub selected: usize,
    #[serde(default = "default_uid_hex")]
    pub uid_hex: String,
    pub cards: Vec<NfcCardProfile>,
}

impl Default for NfcCardDeck {
    fn default() -> Self {
        Self {
            selected: 0,
            uid_hex: default_uid_hex(),
            cards: vec![
                NfcCardProfile {
                    name: "Portfolio".into(),
                    url: "https://github.com".into(),
                },
                NfcCardProfile {
                    name: "LinkedIn".into(),
                    url: "https://linkedin.com".into(),
                },
                NfcCardProfile {
                    name: "Email".into(),
                    url: "mailto:hello@example.com".into(),
                },
            ],
        }
    }
}

impl NfcCardDeck {
    pub fn current(&self) -> &NfcCardProfile {
        static FALLBACK: OnceLock<NfcCardProfile> = OnceLock::new();
        if self.cards.is_empty() {
            return FALLBACK.get_or_init(|| NfcCardProfile {
                name: "Portfolio".into(),
                url: "https://github.com".into(),
            });
        }
        let idx = self.selected.min(self.cards.len() - 1);
        &self.cards[idx]
    }

    pub fn step(&mut self, delta: i32) {
        if self.cards.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.cards.len() as i32;
        self.selected = (self.selected as i32 + delta.signum()).rem_euclid(len) as usize;
    }
}

pub fn load_card_deck() -> NfcCardDeck {
    let Ok(raw) = fs::read_to_string(CARDS_STORE_PATH) else {
        let def = NfcCardDeck::default();
        save_card_deck(&def);
        return def;
    };
    let Ok(mut deck) = serde_json::from_str::<NfcCardDeck>(&raw) else {
        return NfcCardDeck::default();
    };
    if deck.cards.is_empty() {
        deck.cards = NfcCardDeck::default().cards;
    }
    deck.selected = deck.selected.min(deck.cards.len() - 1);
    if let Some(uid) = parse_uid_hex(&deck.uid_hex) {
        deck.uid_hex = uid.iter().map(|b| format!("{b:02X}")).collect();
    } else {
        deck.uid_hex = default_uid_hex();
    }
    deck
}

pub fn save_card_deck(deck: &NfcCardDeck) {
    if let Some(parent) = Path::new(CARDS_STORE_PATH).parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(deck) {
        let tmp = format!("{CARDS_STORE_PATH}.local");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(tmp, CARDS_STORE_PATH);
        }
    }
}

pub fn display_url(url: &str) -> String {
    let trimmed = url.trim();
    let stripped = trimmed
        .strip_prefix("https://www.")
        .or_else(|| trimmed.strip_prefix("http://www."))
        .or_else(|| trimmed.strip_prefix("https://"))
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("mailto:"))
        .or_else(|| trimmed.strip_prefix("tel:"))
        .unwrap_or(trimmed);
    let stripped = stripped.trim_end_matches('/');
    if stripped.chars().count() > 26 {
        let head: String = stripped.chars().take(23).collect();
        format!("{head}...")
    } else {
        stripped.to_string()
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum NfcEvent {
    Ready,
    Field(bool),
    Shared,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct KeyCardUiState {
    pub deck: NfcCardDeck,
    pub ready: bool,
    pub field_on: bool,
    pub shared_until: Option<Instant>,
    pub share_count: u32,
    pub error: Option<String>,
    pub tick: u32,
}

impl KeyCardUiState {
    pub fn new(deck: NfcCardDeck) -> Self {
        Self {
            deck,
            ready: false,
            field_on: false,
            shared_until: None,
            share_count: 0,
            error: None,
            tick: 0,
        }
    }
}

pub fn parse_uid_hex(s: &str) -> Option<Vec<u8>> {
    let clean: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' '))
        .collect();
    if clean.len() != 8 && clean.len() != 14 {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_bytes().chunks_exact(2) {
        let hex = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(hex, 16).ok()?);
    }
    Some(out)
}

pub fn build_emulate_set_config(uid: &[u8], sak: u8) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(18 + uid.len());
    pkt.extend_from_slice(&[
        0x20,
        0x02,
        0x00, // length filled below
        0x05, // 5 TLVs
        0x80,
        0x01,
        0x01, // RF_FIELD_INFO = 1
        0x30,
        0x01,
        0x04, // LA_BIT_FRAME_SDD
        0x31,
        0x01,
        0x00, // LA_PLATFORM_CONFIG
        0x32,
        0x01,
        sak, // LA_SEL_INFO
        0x33,
        uid.len() as u8, // LA_NFCID1
    ]);
    pkt.extend_from_slice(uid);
    pkt[2] = (pkt.len() - 3) as u8;
    pkt
}

/// Encodes a URL/URI as an NFC Forum Type 4 Tag NDEF file (`[NLEN_hi, NLEN_lo, NDEF_record...]`).
pub fn encode_ndef_uri_file(url: &str) -> Vec<u8> {
    let (prefix_code, rest) = if let Some(r) = url.strip_prefix("https://www.") {
        (0x02u8, r)
    } else if let Some(r) = url.strip_prefix("http://www.") {
        (0x01u8, r)
    } else if let Some(r) = url.strip_prefix("https://") {
        (0x04u8, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (0x03u8, r)
    } else if let Some(r) = url.strip_prefix("tel:") {
        (0x05u8, r)
    } else if let Some(r) = url.strip_prefix("mailto:") {
        (0x06u8, r)
    } else {
        (0x00u8, url)
    };

    let rest_bytes = rest.as_bytes();
    let payload_len = 1 + rest_bytes.len();
    let mut record = Vec::with_capacity(8 + payload_len);
    if payload_len <= 255 {
        record.push(0xD1); // MB=1, ME=1, SR=1, TNF=0x01 (NFC Forum well-known)
        record.push(0x01); // TYPE_LENGTH = 1
        record.push(payload_len as u8);
    } else {
        record.push(0xC1); // MB=1, ME=1, SR=0, TNF=0x01
        record.push(0x01);
        record.extend_from_slice(&(payload_len as u32).to_be_bytes());
    }
    record.push(0x55); // 'U' URI RTD
    record.push(prefix_code);
    record.extend_from_slice(rest_bytes);

    let nlen = (record.len() as u16).to_be_bytes();
    let mut file = Vec::with_capacity(2 + record.len());
    file.extend_from_slice(&nlen);
    file.extend_from_slice(&record);
    file
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectedFile {
    None,
    App,
    Cc,
    Ndef,
}

/// Minimal read-only NFC Forum Type 4 Tag v2.0 ISO-DEP APDU state machine.
pub struct Type4NdefTag {
    selected: SelectedFile,
}

impl Default for Type4NdefTag {
    fn default() -> Self {
        Self::new()
    }
}

impl Type4NdefTag {
    /// 15-byte Type 4 Tag v2.0 Capability Container (MLe=240, MLc=240, NDEF file E104 max 1024B, RO).
    const CC_FILE: [u8; 15] = [
        0x00, 0x0F, 0x20, 0x00, 0xF0, 0x00, 0xF0, 0x04, 0x06, 0xE1, 0x04, 0x04, 0x00, 0x00, 0xFF,
    ];
    const NDEF_AID: [u8; 7] = [0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01];

    pub fn new() -> Self {
        Self {
            selected: SelectedFile::None,
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn reset(&mut self) {
        self.selected = SelectedFile::None;
    }

    /// Processes a single ISO 7816-4 C-APDU and returns `(R-APDU, completed_ndef_read)`.
    pub fn handle_apdu(&mut self, apdu: &[u8], ndef_file: &[u8]) -> (Vec<u8>, bool) {
        if apdu.len() >= 5 && apdu[0] == 0x00 && apdu[1] == 0xA4 && apdu[2] == 0x04 {
            let lc = apdu[4] as usize;
            if apdu.len() >= 5 + lc && &apdu[5..5 + lc] == Self::NDEF_AID {
                self.selected = SelectedFile::App;
                return (vec![0x90, 0x00], false);
            }
            return (vec![0x6A, 0x82], false);
        }

        if apdu.len() >= 7 && apdu[0] == 0x00 && apdu[1] == 0xA4 && apdu[2] == 0x00 && apdu[4] == 0x02
        {
            if self.selected == SelectedFile::None {
                return (vec![0x69, 0x86], false);
            }
            match (apdu[5], apdu[6]) {
                (0xE1, 0x03) => {
                    self.selected = SelectedFile::Cc;
                    return (vec![0x90, 0x00], false);
                }
                (0xE1, 0x04) => {
                    self.selected = SelectedFile::Ndef;
                    return (vec![0x90, 0x00], false);
                }
                _ => return (vec![0x6A, 0x82], false),
            }
        }

        if apdu.len() >= 4 && apdu[0] == 0x00 && apdu[1] == 0xB0 {
            let file: &[u8] = match self.selected {
                SelectedFile::Cc => &Self::CC_FILE,
                SelectedFile::Ndef => ndef_file,
                SelectedFile::None | SelectedFile::App => return (vec![0x69, 0x86], false),
            };
            let offset = ((apdu[2] as usize) << 8) | (apdu[3] as usize);
            if offset >= file.len() {
                return (vec![0x6B, 0x00], false);
            }
            let le = match apdu.get(4).copied() {
                Some(0) | None => 240,
                Some(n) => (n as usize).min(240),
            };
            let end = (offset + le).min(file.len());
            let mut rsp = Vec::with_capacity((end - offset) + 2);
            rsp.extend_from_slice(&file[offset..end]);
            rsp.extend_from_slice(&[0x90, 0x00]);
            let completed = matches!(self.selected, SelectedFile::Ndef)
                && end >= file.len()
                && file.len() > 2
                && !(offset == 0 && end == 2);
            return (rsp, completed);
        }

        if apdu.len() >= 2 && apdu[0] == 0x00 && apdu[1] == 0xD6 {
            return (vec![0x69, 0x82], false);
        }

        (vec![0x6A, 0x82], false)
    }
}

#[allow(dead_code)]
#[repr(C)]
struct GpioHandleRequest {
    lineoffsets: [u32; 64],
    flags: u32,
    default_values: [u8; 64],
    consumer_label: [u8; 32],
    lines: u32,
    fd: i32,
}

#[allow(dead_code)]
#[repr(C)]
struct GpioHandleData {
    values: [u8; 64],
}

#[allow(dead_code)]
#[repr(C)]
struct I2cMsg {
    addr: u16,
    flags: u16,
    len: u16,
    buf: *mut u8,
}

#[allow(dead_code)]
#[repr(C)]
struct I2cRdwrIoctlData {
    msgs: *mut I2cMsg,
    nmsgs: u32,
}

pub struct NfcSession {
    stop: Arc<AtomicBool>,
    ndef_file: Arc<Mutex<Vec<u8>>>,
    handle: Option<JoinHandle<()>>,
}

impl NfcSession {
    pub fn start(
        uid_hex: String,
        initial_url: &str,
        tx: mpsc::UnboundedSender<NfcEvent>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let ndef_file = Arc::new(Mutex::new(encode_ndef_uri_file(initial_url)));
        let stop_worker = Arc::clone(&stop);
        let ndef_worker = Arc::clone(&ndef_file);
        let handle = std::thread::Builder::new()
            .name("nfc-nci".into())
            .spawn(move || {
                run_worker(uid_hex, ndef_worker, stop_worker, tx);
            })
            .ok();
        Self {
            stop,
            ndef_file,
            handle,
        }
    }

    pub fn set_url(&self, url: &str) {
        let encoded = encode_ndef_uri_file(url);
        if let Ok(mut guard) = self.ndef_file.lock() {
            *guard = encoded;
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for NfcSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn force_nfc_power_off() {}

#[cfg(target_os = "linux")]
pub fn force_nfc_power_off() {
    linux_hw::force_power_off();
}

#[cfg(not(target_os = "linux"))]
fn run_worker(
    _uid_hex: String,
    _ndef_file: Arc<Mutex<Vec<u8>>>,
    _stop: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<NfcEvent>,
) {
    let _ = tx.send(NfcEvent::Error("NFC hardware is Linux-only".into()));
}

#[cfg(target_os = "linux")]
fn run_worker(
    uid_hex: String,
    ndef_file: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<NfcEvent>,
) {
    if let Err(err) = linux_hw::run_session(&uid_hex, &ndef_file, &stop, &tx) {
        eprintln!("[nfc] session error: {err:#}");
        let _ = tx.send(NfcEvent::Error(format!("{err:#}")));
    }
}

#[cfg(target_os = "linux")]
mod linux_hw {
    use super::*;
    use anyhow::{bail, Context, Result};
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::Duration,
    };

    const NFC_I2C_DEV: &str = "/dev/i2c-4";
    const NFC_I2C_ADDR: u16 = 0x2b;
    const GPIOCHIP_IRQ: &str = "/dev/gpiochip0";
    const GPIOCHIP_PWR: &str = "/dev/gpiochip41";
    const GPIOCHIP_ESE: &str = "/dev/gpiochip42";

    const GPIO_GET_LINEHANDLE_IOCTL: u32 = 0xC16CB403;
    const GPIOHANDLE_GET_LINE_VALUES_IOCTL: u32 = 0xC040B408;
    const GPIOHANDLE_SET_LINE_VALUES_IOCTL: u32 = 0xC040B409;
    const GPIOHANDLE_REQUEST_INPUT: u32 = 0x01;
    const GPIOHANDLE_REQUEST_OUTPUT: u32 = 0x02;
    const I2C_RDWR: u32 = 0x0707;
    const I2C_M_RD: u16 = 0x0001;

    struct NfcHardware {
        ven_fd: OwnedFd,
        irq_fd: OwnedFd,
        i2c_fd: OwnedFd,
    }

    impl NfcHardware {
        fn open() -> Result<Self> {
            let ven_fd = request_gpio_lines(
                GPIOCHIP_PWR,
                &[0, 1],
                GPIOHANDLE_REQUEST_OUTPUT,
                &[0, 0],
                "orb_nfc_pwr",
            )?;
            let irq_fd = request_gpio_lines(
                GPIOCHIP_IRQ,
                &[6],
                GPIOHANDLE_REQUEST_INPUT,
                &[],
                "orb_nfc_irq",
            )?;
            let i2c_path = CString::new(NFC_I2C_DEV)?;
            let raw_i2c = unsafe { libc::open(i2c_path.as_ptr(), libc::O_RDWR) };
            if raw_i2c < 0 {
                bail!("open({NFC_I2C_DEV}): {}", std::io::Error::last_os_error());
            }
            let i2c_fd = unsafe { OwnedFd::from_raw_fd(raw_i2c) };
            Ok(Self {
                ven_fd,
                irq_fd,
                i2c_fd,
            })
        }

        fn set_ven_firm(&self, ven: u8, firm: u8) -> Result<()> {
            let mut data = GpioHandleData { values: [0; 64] };
            data.values[0] = ven;
            data.values[1] = firm;
            let rc = unsafe {
                libc::ioctl(
                    self.ven_fd.as_raw_fd(),
                    GPIOHANDLE_SET_LINE_VALUES_IOCTL as libc::Ioctl,
                    &mut data,
                )
            };
            if rc < 0 {
                bail!("set VEN/FIRM failed: {}", std::io::Error::last_os_error());
            }
            Ok(())
        }

        fn read_irq(&self) -> Result<bool> {
            let mut data = GpioHandleData { values: [0; 64] };
            let rc = unsafe {
                libc::ioctl(
                    self.irq_fd.as_raw_fd(),
                    GPIOHANDLE_GET_LINE_VALUES_IOCTL as libc::Ioctl,
                    &mut data,
                )
            };
            if rc < 0 {
                bail!("read IRQ failed: {}", std::io::Error::last_os_error());
            }
            Ok(data.values[0] != 0)
        }

        fn i2c_write(&self, buf: &[u8]) -> Result<()> {
            let mut tmp = buf.to_vec();
            for attempt in 0..3 {
                let mut msg = I2cMsg {
                    addr: NFC_I2C_ADDR,
                    flags: 0,
                    len: tmp.len() as u16,
                    buf: tmp.as_mut_ptr(),
                };
                let mut rdwr = I2cRdwrIoctlData {
                    msgs: &mut msg,
                    nmsgs: 1,
                };
                let rc = unsafe {
                    libc::ioctl(
                        self.i2c_fd.as_raw_fd(),
                        I2C_RDWR as libc::Ioctl,
                        &mut rdwr,
                    )
                };
                if rc >= 0 {
                    return Ok(());
                }
                let err = std::io::Error::last_os_error();
                let raw = err.raw_os_error();
                if attempt < 2 && (raw == Some(libc::ENXIO) || raw == Some(libc::EREMOTEIO)) {
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                bail!("I2C write failed: {err}");
            }
            unreachable!()
        }

        fn i2c_read(&self, buf: &mut [u8]) -> Result<()> {
            let mut msg = I2cMsg {
                addr: NFC_I2C_ADDR,
                flags: I2C_M_RD,
                len: buf.len() as u16,
                buf: buf.as_mut_ptr(),
            };
            let mut rdwr = I2cRdwrIoctlData {
                msgs: &mut msg,
                nmsgs: 1,
            };
            let rc = unsafe {
                libc::ioctl(
                    self.i2c_fd.as_raw_fd(),
                    I2C_RDWR as libc::Ioctl,
                    &mut rdwr,
                )
            };
            if rc < 0 {
                bail!("I2C read failed: {}", std::io::Error::last_os_error());
            }
            Ok(())
        }

        fn read_nci_packet(&self) -> Result<Vec<u8>> {
            let mut hdr = [0u8; 3];
            self.i2c_read(&mut hdr)?;
            let plen = hdr[2] as usize;
            let mut pkt = Vec::with_capacity(3 + plen);
            pkt.extend_from_slice(&hdr);
            if plen > 0 {
                let mut payload = vec![0u8; plen];
                self.i2c_read(&mut payload)?;
                pkt.extend_from_slice(&payload);
            }
            Ok(pkt)
        }

        fn nci_txrx(
            &self,
            cmd: &[u8],
            label: &str,
            stop: &AtomicBool,
        ) -> Result<Vec<u8>> {
            self.i2c_write(cmd).with_context(|| label.to_string())?;
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                if !self.read_irq()? {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                let pkt = self.read_nci_packet()?;
                let mt = pkt[0] & 0xE0;
                if mt == 0x60 {
                    continue;
                }
                if mt == 0x40 {
                    if pkt.len() < 4 || pkt[3] != 0x00 {
                        let st = pkt.get(3).copied().unwrap_or(0xFF);
                        bail!("{label} error status=0x{st:02x}");
                    }
                    return Ok(pkt);
                }
            }
            if stop.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            bail!("{label} timed out")
        }
    }

    impl Drop for NfcHardware {
        fn drop(&mut self) {
            let deact_idle = [0x21u8, 0x06, 0x01, 0x00];
            if self.i2c_write(&deact_idle).is_ok() {
                let dl = Instant::now() + Duration::from_millis(120);
                while Instant::now() < dl {
                    if self.read_irq().unwrap_or(false) {
                        let _ = self.read_nci_packet();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let _ = self.set_ven_firm(0, 0);
        }
    }

    fn request_gpio_lines(
        chip_path: &str,
        offsets: &[u32],
        flags: u32,
        defaults: &[u8],
        label: &str,
    ) -> Result<OwnedFd> {
        let cpath = CString::new(chip_path)?;
        let raw_chip = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY) };
        if raw_chip < 0 {
            bail!("open({chip_path}): {}", std::io::Error::last_os_error());
        }
        let chip_fd = unsafe { OwnedFd::from_raw_fd(raw_chip) };
        let mut req = GpioHandleRequest {
            lineoffsets: [0; 64],
            flags,
            default_values: [0; 64],
            consumer_label: [0; 32],
            lines: offsets.len() as u32,
            fd: -1,
        };
        for (i, &off) in offsets.iter().enumerate() {
            req.lineoffsets[i] = off;
            req.default_values[i] = defaults.get(i).copied().unwrap_or(0);
        }
        let bytes = label.as_bytes();
        let copy_len = bytes.len().min(31);
        req.consumer_label[..copy_len].copy_from_slice(&bytes[..copy_len]);

        let rc = unsafe {
            libc::ioctl(
                chip_fd.as_raw_fd(),
                GPIO_GET_LINEHANDLE_IOCTL as libc::Ioctl,
                &mut req,
            )
        };
        if rc < 0 || req.fd < 0 {
            bail!(
                "GPIO_GET_LINEHANDLE_IOCTL({chip_path}): {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(unsafe { OwnedFd::from_raw_fd(req.fd) })
    }

    pub fn force_power_off() {
        if let Ok(ven_fd) = request_gpio_lines(
            GPIOCHIP_PWR,
            &[0, 1],
            GPIOHANDLE_REQUEST_OUTPUT,
            &[0, 0],
            "orb_nfc_off",
        ) {
            let mut data = GpioHandleData { values: [0; 64] };
            unsafe {
                libc::ioctl(
                    ven_fd.as_raw_fd(),
                    GPIOHANDLE_SET_LINE_VALUES_IOCTL as libc::Ioctl,
                    &mut data,
                );
            }
        }
        if let Ok(ese_fd) = request_gpio_lines(
            GPIOCHIP_ESE,
            &[0],
            GPIOHANDLE_REQUEST_OUTPUT,
            &[0],
            "orb_ese_off",
        ) {
            let mut data = GpioHandleData { values: [0; 64] };
            unsafe {
                libc::ioctl(
                    ese_fd.as_raw_fd(),
                    GPIOHANDLE_SET_LINE_VALUES_IOCTL as libc::Ioctl,
                    &mut data,
                );
            }
        }
    }

    fn fmt_hex(pkt: &[u8]) -> String {
        pkt.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn run_session(
        uid_hex: &str,
        ndef_file: &Arc<Mutex<Vec<u8>>>,
        stop: &AtomicBool,
        tx: &mpsc::UnboundedSender<NfcEvent>,
    ) -> Result<()> {
        eprintln!("[nfc] start Type-4 NDEF card uid={uid_hex}");
        let hw = NfcHardware::open()?;
        hw.set_ven_firm(0, 0)?;
        std::thread::sleep(Duration::from_millis(30));
        hw.set_ven_firm(1, 0)?;
        std::thread::sleep(Duration::from_millis(100));

        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        hw.nci_txrx(&[0x20, 0x00, 0x01, 0x00], "CORE_RESET", stop)?;
        hw.nci_txrx(&[0x20, 0x01, 0x00], "CORE_INIT", stop)?;
        let _ = hw.nci_txrx(&[0x2F, 0x02, 0x00], "NXP_ACT_PROP_EXTN", stop);
        hw.nci_txrx(&[0x2F, 0x00, 0x01, 0x00], "NXP_CORE_STANDBY(OFF)", stop)?;

        let uid = parse_uid_hex(uid_hex)
            .ok_or_else(|| anyhow::anyhow!("Invalid saved UID {uid_hex}"))?;
        let set_cfg = build_emulate_set_config(&uid, 0x20);
        hw.nci_txrx(&set_cfg, "CORE_SET_CONFIG", stop)?;
        hw.nci_txrx(
            &[
                0x21, 0x01, 0x0C, 0x00, 0x02, 0x01, 0x03, 0x00, 0x01, 0x04, 0x00, 0x03, 0x00,
                0x01, 0x00,
            ],
            "RF_SET_LISTEN_MODE_ROUTING",
            stop,
        )?;
        hw.nci_txrx(
            &[0x21, 0x00, 0x07, 0x02, 0x04, 0x03, 0x02, 0x02, 0x01, 0x01],
            "RF_DISCOVER_MAP",
            stop,
        )?;
        hw.nci_txrx(&[0x21, 0x03, 0x03, 0x01, 0x80, 0x01], "RF_DISCOVER(LISTEN_A)", stop)?;

        eprintln!("[nfc] type4 NDEF card ready");
        let _ = tx.send(NfcEvent::Ready);
        let mut tag = Type4NdefTag::new();

        while !stop.load(Ordering::Relaxed) {
            if !hw.read_irq()? {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let pkt = hw.read_nci_packet()?;
            if (pkt[0] & 0xE0) == 0x00 && pkt.len() >= 3 {
                let apdu = &pkt[3..];
                let ndef = ndef_file
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| encode_ndef_uri_file("https://github.com"));
                let (rsp, shared) = tag.handle_apdu(apdu, &ndef);
                let mut tx_pkt = Vec::with_capacity(3 + rsp.len());
                tx_pkt.extend_from_slice(&[0x00, 0x00, rsp.len() as u8]);
                tx_pkt.extend_from_slice(&rsp);
                hw.i2c_write(&tx_pkt)?;
                eprintln!(
                    "[nfc] APDU rx={} -> tx={} (shared={shared})",
                    fmt_hex(apdu),
                    fmt_hex(&rsp)
                );
                if shared {
                    let _ = tx.send(NfcEvent::Shared);
                }
            } else if pkt[0] == 0x61 && pkt[1] == 0x05 {
                eprintln!("[nfc] RF_INTF_ACTIVATED_NTF: {}", fmt_hex(&pkt));
                tag.reset();
                let _ = tx.send(NfcEvent::Field(true));
            } else if pkt[0] == 0x61 && pkt[1] == 0x06 {
                eprintln!("[nfc] RF_DEACTIVATE_NTF: {}", fmt_hex(&pkt));
                tag.reset();
                let _ = tx.send(NfcEvent::Field(false));
            } else if pkt.len() >= 4 && pkt[0] == 0x61 && pkt[1] == 0x07 {
                let on = pkt[3] != 0;
                eprintln!("[nfc] RF_FIELD_INFO_NTF field_on={on}");
                if !on {
                    tag.reset();
                }
                let _ = tx.send(NfcEvent::Field(on));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn linux_ioctl_struct_sizes_match_kernel_abi() {
        assert_eq!(size_of::<GpioHandleRequest>(), 364);
        assert_eq!(size_of::<GpioHandleData>(), 64);
        assert_eq!(size_of::<I2cMsg>(), 16);
        assert_eq!(size_of::<I2cRdwrIoctlData>(), 16);
    }

    #[test]
    fn uid_parse_and_deck_step_work() {
        assert_eq!(parse_uid_hex("12:34:56:78"), Some(vec![0x12, 0x34, 0x56, 0x78]));
        assert_eq!(parse_uid_hex("1234"), None);

        let mut deck = NfcCardDeck::default();
        assert_eq!(deck.current().name, "Portfolio");
        deck.step(1);
        assert_eq!(deck.current().name, "LinkedIn");
        deck.step(1);
        assert_eq!(deck.current().name, "Email");
        deck.step(1);
        assert_eq!(deck.current().name, "Portfolio");
        deck.step(-1);
        assert_eq!(deck.current().name, "Email");
    }

    #[test]
    fn display_url_strips_schemes_and_truncates() {
        assert_eq!(display_url("https://www.github.com/user/"), "github.com/user");
        assert_eq!(display_url("mailto:hi@test.io"), "hi@test.io");
        assert_eq!(
            display_url("https://very-long-domain-name.example.com/profile"),
            "very-long-domain-name.e..."
        );
    }

    #[test]
    fn encode_ndef_uri_file_uses_rtd_prefix_codes() {
        let f = encode_ndef_uri_file("https://github.com");
        // NLEN = 15 (0x00 0x0f), D1 01 0b 55 04 "github.com"
        assert_eq!(
            f,
            [
                0x00, 0x0f, 0xD1, 0x01, 0x0B, 0x55, 0x04, b'g', b'i', b't', b'h', b'u', b'b',
                b'.', b'c', b'o', b'm'
            ]
        );
    }

    #[test]
    fn type4_ndef_tag_handles_full_ios_apdu_transcript() {
        let ndef = encode_ndef_uri_file("https://github.com");
        let mut tag = Type4NdefTag::new();

        // 1. iOS probes NDEF Type 4 AID (v1.0 unknown -> 6A82, then v2.0 -> 9000)
        let (r0, s0) = tag.handle_apdu(
            &[0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x00],
            &ndef,
        );
        assert_eq!(r0, [0x6A, 0x82]);
        assert!(!s0);

        let (r1, s1) = tag.handle_apdu(
            &[0x00, 0xA4, 0x04, 0x00, 0x07, 0xD2, 0x76, 0x00, 0x00, 0x85, 0x01, 0x01],
            &ndef,
        );
        assert_eq!(r1, [0x90, 0x00]);
        assert!(!s1);

        // 2. Select CC (E103) and Read Binary
        let (r2, _) = tag.handle_apdu(&[0x00, 0xA4, 0x00, 0x0C, 0x02, 0xE1, 0x03], &ndef);
        assert_eq!(r2, [0x90, 0x00]);
        let (r3, s3) = tag.handle_apdu(&[0x00, 0xB0, 0x00, 0x00, 0x0F], &ndef);
        assert!(!s3);
        assert_eq!(r3.len(), 17);
        assert_eq!(&r3[15..], [0x90, 0x00]);

        // 3. Select NDEF (E104), read 2-byte NLEN, then read payload
        let (r4, _) = tag.handle_apdu(&[0x00, 0xA4, 0x00, 0x0C, 0x02, 0xE1, 0x04], &ndef);
        assert_eq!(r4, [0x90, 0x00]);
        let (r5, s5) = tag.handle_apdu(&[0x00, 0xB0, 0x00, 0x00, 0x02], &ndef);
        assert!(!s5);
        assert_eq!(r5, [0x00, 0x0F, 0x90, 0x00]);

        let (r6, s6) = tag.handle_apdu(&[0x00, 0xB0, 0x00, 0x02, 0x0F], &ndef);
        assert!(s6);
        assert_eq!(&r6[..15], &ndef[2..]);
        assert_eq!(&r6[15..], [0x90, 0x00]);
    }

    #[test]
    fn build_emulate_set_config_encodes_tlvs() {
        let pkt = build_emulate_set_config(&[0x12, 0x34, 0x56, 0x78], 0x20);
        assert_eq!(
            pkt,
            vec![
                0x20, 0x02, 19, 0x05, 0x80, 0x01, 0x01, 0x30, 0x01, 0x04, 0x31, 0x01, 0x00, 0x32,
                0x01, 0x20, 0x33, 0x04, 0x12, 0x34, 0x56, 0x78
            ]
        );
    }
}
