//! Virtual IPv4 network stack (`tun0` + `smoltcp` `any_ip` TCP termination + DNS:53 & UDP forwarding).

use crate::mux::{
    parse_ping_pong, parse_tcp_open_ack, parse_tcp_window, parse_udp_payload, FlowWindow, Frame,
    FrameKind, INITIAL_TCP_WINDOW, MAX_PAYLOAD_LEN, TX_CHUNK_LEN,
};
use anyhow::{bail, Result};
#[cfg(target_os = "linux")]
use anyhow::Context;
use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp::{self, SocketBuffer as TcpSocketBuffer, State as TcpState};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpListenEndpoint, Ipv4Address};
use std::collections::{HashMap, VecDeque};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
pub const TUN_DEV_NAME: &str = "tun0";
pub const TUN_LOCAL_IP: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 2);
pub const TUN_PEER_IP: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 1);
pub const TUN_MTU: usize = 1280;
pub const TUN_ROUTE_METRIC_PRIMARY: u32 = 50;
pub const TUN_ROUTE_METRIC_BACKUP: u32 = 500;
const MAX_TCP_SOCKETS: usize = 32;
const TCP_BUF_SIZE: usize = 32_768;
const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleRouteMode {
    Off,
    Backup,
    Primary,
}

/// Computes the desired `tun0` default route policy given BLE link and Wi-Fi association state.
pub fn desired_ble_route_mode(ble_connected: bool, wifi_up: bool) -> BleRouteMode {
    match (ble_connected, wifi_up) {
        (false, _) => BleRouteMode::Off,
        (true, true) => BleRouteMode::Backup,
        (true, false) => BleRouteMode::Primary,
    }
}

/// Parses non-loopback, non-tun0 IPv4 nameservers from `/etc/resolv.conf` preserving order.
pub fn parse_resolv_conf_ipv4_nameservers(raw: &str) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let stripped = line.split(['#', ';']).next().unwrap_or("");
        let mut parts = stripped.split_whitespace();
        if parts.next() == Some("nameserver") {
            if let Some(ip_str) = parts.next() {
                if let Ok(ip) = ip_str.parse::<Ipv4Addr>() {
                    if !ip.is_loopback()
                        && ip.octets()[0..3] != [10, 42, 0]
                        && !out.contains(&ip)
                    {
                        out.push(ip);
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdpPacketInfo {
    pub src_ip: Ipv4Addr,
    pub src_port: u16,
    pub dst_ip: Ipv4Addr,
    pub dst_port: u16,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TcpTuple {
    pub src_ip: Ipv4Addr,
    pub src_port: u16,
    pub dst_ip: Ipv4Addr,
    pub dst_port: u16,
}

/// Inspects a raw IPv4 packet; if it is a non-fragmented UDP datagram, returns its endpoints and payload.
pub fn extract_ipv4_udp(pkt: &[u8]) -> Option<UdpPacketInfo> {
    if pkt.len() < 28 || (pkt[0] >> 4) != 4 {
        return None;
    }
    let ihl = ((pkt[0] & 0x0F) as usize) * 4;
    if ihl < 20 || pkt.len() < ihl + 8 {
        return None;
    }
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl + 8 || total_len > pkt.len() {
        return None;
    }
    let frag = u16::from_be_bytes([pkt[6], pkt[7]]);
    if (frag & 0x3FFF) != 0 {
        return None; // ignore fragments
    }
    if pkt[9] != 17 {
        return None; // not UDP
    }
    let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
    let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
    let udp = &pkt[ihl..total_len];
    let src_port = u16::from_be_bytes([udp[0], udp[1]]);
    let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if udp_len < 8 || udp_len > udp.len() {
        return None;
    }
    Some(UdpPacketInfo {
        src_ip,
        src_port,
        dst_ip,
        dst_port,
        payload: udp[8..udp_len].to_vec(),
    })
}

/// Inspects a raw IPv4 packet; if it is an initial TCP SYN (SYN=1, ACK=0), returns its 4-tuple.
pub fn extract_ipv4_tcp_syn(pkt: &[u8]) -> Option<TcpTuple> {
    if pkt.len() < 40 || (pkt[0] >> 4) != 4 {
        return None;
    }
    let ihl = ((pkt[0] & 0x0F) as usize) * 4;
    if ihl < 20 || pkt.len() < ihl + 20 || pkt[9] != 6 {
        return None;
    }
    let tcp = &pkt[ihl..];
    let flags = tcp[13];
    if (flags & 0x02) != 0 && (flags & 0x10) == 0 {
        let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
        let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
        let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
        let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
        return Some(TcpTuple {
            src_ip,
            src_port,
            dst_ip,
            dst_port,
        });
    }
    None
}

/// Builds a valid IPv4 + UDP packet with computed IPv4 and UDP RFC 1071 checksums.
pub fn build_ipv4_udp_reply(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let total_len = 20 + udp_len;
    let mut pkt = vec![0u8; total_len];

    pkt[0] = 0x45; // IPv4, IHL=5
    pkt[1] = 0;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
    pkt[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // DF
    pkt[8] = 64; // TTL
    pkt[9] = 17; // UDP
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());

    let ip_sum = inet_checksum(&pkt[0..20]);
    pkt[10..12].copy_from_slice(&ip_sum.to_be_bytes());

    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[24..26].copy_from_slice(&(udp_len as u16).to_be_bytes());
    pkt[28..].copy_from_slice(payload);

    let udp_sum = udp_checksum(src_ip, dst_ip, &pkt[20..]);
    pkt[26..28].copy_from_slice(&udp_sum.to_be_bytes());
    pkt
}

pub fn inet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn udp_checksum(src: Ipv4Addr, dst: Ipv4Addr, udp_segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for chunk in src.octets().chunks_exact(2) {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    for chunk in dst.octets().chunks_exact(2) {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    sum += 17u32;
    sum += udp_segment.len() as u32;

    let mut i = 0;
    while i + 1 < udp_segment.len() {
        if i != 6 {
            sum += u16::from_be_bytes([udp_segment[i], udp_segment[i + 1]]) as u32;
        }
        i += 2;
    }
    if i < udp_segment.len() {
        sum += (udp_segment[i] as u32) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let res = !(sum as u16);
    if res == 0 {
        0xFFFF
    } else {
        res
    }
}

/// Virtual IP device bridging Linux `tun0` packets into `smoltcp`.
struct VirtualTunDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
}

impl VirtualTunDevice {
    fn new() -> Self {
        Self {
            rx_queue: VecDeque::with_capacity(64),
            tx_queue: VecDeque::with_capacity(64),
        }
    }
}

struct VirtRxToken(Vec<u8>);
impl RxToken for VirtRxToken {
    fn consume<R, F>(mut self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&mut self.0)
    }
}

struct VirtTxToken<'a>(&'a mut VecDeque<Vec<u8>>);
impl<'a> TxToken for VirtTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let r = f(&mut buf);
        self.0.push_back(buf);
        r
    }
}

impl Device for VirtualTunDevice {
    type RxToken<'a>
        = VirtRxToken
    where
        Self: 'a;
    type TxToken<'a>
        = VirtTxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((VirtRxToken(pkt), VirtTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VirtTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = TUN_MTU;
        caps
    }
}

struct TcpStreamEntry {
    handle: SocketHandle,
    tuple: TcpTuple,
    remote_open: bool,
    remote_fin_sent: bool,
    local_fin_sent: bool,
    pending_tx_to_ble: VecDeque<u8>,
    pending_rx_from_ble: VecDeque<u8>,
    window: FlowWindow,
}

struct DnsPendingEntry {
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    created: Instant,
}

struct UdpFlowEntry {
    src_ip: Ipv4Addr,
    src_port: u16,
    last_active: Instant,
}

/// Core packet/stream multiplexer engine (OS-independent; testable without `/dev/net/tun`).
pub struct NetEngine {
    dev: VirtualTunDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    tcp_streams: HashMap<u16, TcpStreamEntry>,
    tcp_by_tuple: HashMap<TcpTuple, u16>,
    dns_pending: HashMap<u16, DnsPendingEntry>,
    udp_flows_by_src: HashMap<(Ipv4Addr, u16), u16>,
    udp_flows_by_id: HashMap<u16, UdpFlowEntry>,
    next_stream_id: u16,
    start_instant: Instant,
}

impl Default for NetEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl NetEngine {
    pub fn new() -> Self {
        let mut dev = VirtualTunDevice::new();
        let mut cfg = IfaceConfig::new(HardwareAddress::Ip);
        cfg.random_seed = 0x4F52_4257_4154_4348;
        let now = SmolInstant::from_millis(0);
        let mut iface = Interface::new(cfg, &mut dev, now);
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(
                IpAddress::Ipv4(Ipv4Address::from_octets(TUN_PEER_IP.octets())),
                24,
            ));
        });
        iface.set_any_ip(true);
        let _ = iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::from_octets(TUN_LOCAL_IP.octets()));

        Self {
            dev,
            iface,
            sockets: SocketSet::new(vec![]),
            tcp_streams: HashMap::new(),
            tcp_by_tuple: HashMap::new(),
            dns_pending: HashMap::new(),
            udp_flows_by_src: HashMap::new(),
            udp_flows_by_id: HashMap::new(),
            next_stream_id: 1,
            start_instant: Instant::now(),
        }
    }

    pub fn active_tcp_count(&self) -> usize {
        self.tcp_streams.len()
    }

    pub fn reset_all_streams(&mut self) {
        let handles: Vec<SocketHandle> = self.tcp_streams.values().map(|s| s.handle).collect();
        for h in handles {
            self.sockets.remove(h);
        }
        self.tcp_streams.clear();
        self.tcp_by_tuple.clear();
        self.dns_pending.clear();
        self.udp_flows_by_src.clear();
        self.udp_flows_by_id.clear();
    }

    fn alloc_stream_id(&mut self) -> u16 {
        loop {
            let id = self.next_stream_id;
            self.next_stream_id = self.next_stream_id.wrapping_add(1);
            if self.next_stream_id == 0 {
                self.next_stream_id = 1;
            }
            if !self.tcp_streams.contains_key(&id)
                && !self.dns_pending.contains_key(&id)
                && !self.udp_flows_by_id.contains_key(&id)
            {
                return id;
            }
        }
    }

    fn smol_now(&self) -> SmolInstant {
        let ms = self.start_instant.elapsed().as_millis().min(i64::MAX as u128) as i64;
        SmolInstant::from_millis(ms)
    }

    /// Handles an outbound IPv4 packet read from `tun0`.
    pub fn on_tun_packet(&mut self, pkt: Vec<u8>, out_frames: &mut Vec<Frame>) {
        // 1. Intercept UDP (port 53 -> DNS_QUERY, others -> UDP_SEND)
        if let Some(udp) = extract_ipv4_udp(&pkt) {
            if udp.dst_port == 53 {
                let id = self.alloc_stream_id();
                self.dns_pending.insert(
                    id,
                    DnsPendingEntry {
                        src_ip: udp.src_ip,
                        src_port: udp.src_port,
                        dst_ip: udp.dst_ip,
                        created: Instant::now(),
                    },
                );
                if udp.payload.len() <= MAX_PAYLOAD_LEN {
                    out_frames.push(Frame::dns_query(id, udp.payload));
                }
                return;
            }

            if udp.payload.len() + 7 <= MAX_PAYLOAD_LEN {
                let id = if let Some(&existing) = self.udp_flows_by_src.get(&(udp.src_ip, udp.src_port))
                {
                    if let Some(flow) = self.udp_flows_by_id.get_mut(&existing) {
                        flow.last_active = Instant::now();
                    }
                    existing
                } else {
                    let id = self.alloc_stream_id();
                    self.udp_flows_by_src.insert((udp.src_ip, udp.src_port), id);
                    self.udp_flows_by_id.insert(
                        id,
                        UdpFlowEntry {
                            src_ip: udp.src_ip,
                            src_port: udp.src_port,
                            last_active: Instant::now(),
                        },
                    );
                    id
                };
                out_frames.push(Frame::udp_send(id, udp.dst_ip, udp.dst_port, &udp.payload));
            }
            return;
        }

        // 2. Intercept new TCP SYNs and create a dynamic listening socket in smoltcp
        if let Some(tuple) = extract_ipv4_tcp_syn(&pkt) {
            if !self.tcp_by_tuple.contains_key(&tuple) && self.tcp_streams.len() < MAX_TCP_SOCKETS {
                let stream_id = self.alloc_stream_id();
                let mut sock = tcp::Socket::new(
                    TcpSocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                    TcpSocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
                );
                sock.set_nagle_enabled(false);
                let listen_ep = IpListenEndpoint {
                    addr: Some(IpAddress::Ipv4(Ipv4Address::from_octets(tuple.dst_ip.octets()))),
                    port: tuple.dst_port,
                };
                if sock.listen(listen_ep).is_ok() {
                    let handle = self.sockets.add(sock);
                    self.tcp_by_tuple.insert(tuple, stream_id);
                    self.tcp_streams.insert(
                        stream_id,
                        TcpStreamEntry {
                            handle,
                            tuple,
                            remote_open: false,
                            remote_fin_sent: false,
                            local_fin_sent: false,
                            pending_tx_to_ble: VecDeque::new(),
                            pending_rx_from_ble: VecDeque::new(),
                            window: FlowWindow::new(INITIAL_TCP_WINDOW),
                        },
                    );
                    out_frames.push(Frame::tcp_open(stream_id, tuple.dst_ip, tuple.dst_port));
                }
            }
        }

        // 3. Feed packet into smoltcp and poll immediately so Listen -> SynReceived updates tuple
        self.dev.rx_queue.push_back(pkt);
        let now = self.smol_now();
        self.iface.poll(now, &mut self.dev, &mut self.sockets);
    }

    /// Handles an inbound mux frame received from iOS `OrbBridge`.
    pub fn on_ble_frame(
        &mut self,
        frame: Frame,
        out_frames: &mut Vec<Frame>,
        tun_tx_packets: &mut Vec<Vec<u8>>,
        battery_pct: u8,
    ) {
        match frame.kind {
            FrameKind::TcpOpenAck => {
                if let Ok((status, init_win)) = parse_tcp_open_ack(&frame.payload) {
                    if let Some(entry) = self.tcp_streams.get_mut(&frame.stream_id) {
                        if status == 0 {
                            entry.remote_open = true;
                            entry.window.peer_credit = init_win;
                        } else {
                            let sock = self.sockets.get_mut::<tcp::Socket>(entry.handle);
                            sock.abort();
                        }
                    }
                }
            }
            FrameKind::TcpData => {
                if let Some(entry) = self.tcp_streams.get_mut(&frame.stream_id) {
                    entry.pending_rx_from_ble.extend(frame.payload);
                }
            }
            FrameKind::TcpWindow => {
                if let Ok(delta) = parse_tcp_window(&frame.payload) {
                    if let Some(entry) = self.tcp_streams.get_mut(&frame.stream_id) {
                        entry.window.add_peer_credit(delta);
                    }
                }
            }
            FrameKind::TcpFin => {
                if let Some(entry) = self.tcp_streams.get_mut(&frame.stream_id) {
                    entry.remote_fin_sent = true;
                }
            }
            FrameKind::TcpRst => {
                if let Some(entry) = self.tcp_streams.get_mut(&frame.stream_id) {
                    let sock = self.sockets.get_mut::<tcp::Socket>(entry.handle);
                    sock.abort();
                }
            }
            FrameKind::DnsResp => {
                if let Some(req) = self.dns_pending.remove(&frame.stream_id) {
                    tun_tx_packets.push(build_ipv4_udp_reply(
                        req.dst_ip,
                        53,
                        req.src_ip,
                        req.src_port,
                        &frame.payload,
                    ));
                }
            }
            FrameKind::UdpRecv => {
                if let Ok((remote_ip, remote_port, data)) = parse_udp_payload(&frame.payload) {
                    if let Some(flow) = self.udp_flows_by_id.get_mut(&frame.stream_id) {
                        flow.last_active = Instant::now();
                        tun_tx_packets.push(build_ipv4_udp_reply(
                            remote_ip,
                            remote_port,
                            flow.src_ip,
                            flow.src_port,
                            data,
                        ));
                    }
                }
            }
            FrameKind::Ping => {
                if let Ok((seq, _)) = parse_ping_pong(&frame.payload) {
                    out_frames.push(Frame::pong(seq, battery_pct));
                }
            }
            _ => {}
        }
    }

    /// Drives `smoltcp` timers, drains socket buffers into mux frames, and collects packets for `tun0`.
    pub fn poll(&mut self, out_frames: &mut Vec<Frame>, tun_tx_packets: &mut Vec<Vec<u8>>) {
        self.poll_with_backpressure(out_frames, tun_tx_packets, true);
    }

    /// Same as [`Self::poll`], but pauses emitting `TCP_DATA` chunks when the BLE outbound queue is backed up.
    pub fn poll_with_backpressure(
        &mut self,
        out_frames: &mut Vec<Frame>,
        tun_tx_packets: &mut Vec<Vec<u8>>,
        can_emit_tx_data: bool,
    ) {
        let now = self.smol_now();
        self.iface.poll(now, &mut self.dev, &mut self.sockets);

        let mut closed_ids = Vec::new();
        for (&id, entry) in self.tcp_streams.iter_mut() {
            let sock = self.sockets.get_mut::<tcp::Socket>(entry.handle);

            // 1. Write incoming BLE data into smoltcp socket (drain across wrapped VecDeque slices)
            while !entry.pending_rx_from_ble.is_empty() && sock.can_send() {
                let (head, _) = entry.pending_rx_from_ble.as_slices();
                let to_write = head.len().min(sock.send_capacity() - sock.send_queue());
                if to_write == 0 {
                    break;
                }
                match sock.send_slice(&head[..to_write]) {
                    Ok(sent) if sent > 0 => {
                        entry.pending_rx_from_ble.drain(..sent);
                        if let Some(ack) = entry.window.note_local_consumed(sent) {
                            out_frames.push(Frame::tcp_window(id, ack));
                        }
                    }
                    _ => break,
                }
            }

            // If remote closed write side and all queued BLE bytes are flushed to smoltcp, close local write half
            if entry.remote_fin_sent && entry.pending_rx_from_ble.is_empty() {
                let state = sock.state();
                if matches!(state, TcpState::Established | TcpState::CloseWait) {
                    sock.close();
                }
            }

            // 2. Read outbound data from smoltcp socket to queue for BLE
            if sock.can_recv() && entry.pending_tx_to_ble.len() < TCP_BUF_SIZE {
                let _ = sock.recv(|buf| {
                    let take = buf.len().min(TCP_BUF_SIZE - entry.pending_tx_to_ble.len());
                    entry.pending_tx_to_ble.extend(&buf[..take]);
                    (take, ())
                });
            }

            // 3. Emit TCP_DATA frames within peer flow credit when BLE queue has headroom
            if entry.remote_open && can_emit_tx_data {
                while !entry.pending_tx_to_ble.is_empty() {
                    let chunk_len = entry
                        .pending_tx_to_ble
                        .len()
                        .min(TX_CHUNK_LEN)
                        .min(entry.window.peer_credit as usize);
                    if chunk_len == 0 {
                        break;
                    }
                    let chunk: Vec<u8> = entry.pending_tx_to_ble.drain(..chunk_len).collect();
                    entry.window.consume_send(chunk_len);
                    out_frames.push(Frame::tcp_data(id, chunk));
                }
            }

            // 4. Propagate local FIN (app closed write side) once pending tx data drains
            if !entry.local_fin_sent
                && entry.pending_tx_to_ble.is_empty()
                && !sock.can_recv()
                && matches!(
                    sock.state(),
                    TcpState::CloseWait | TcpState::LastAck | TcpState::Closing | TcpState::Closed
                )
            {
                entry.local_fin_sent = true;
                out_frames.push(Frame::tcp_fin(id));
            }

            if sock.state() == TcpState::Closed && entry.pending_tx_to_ble.is_empty() {
                if !entry.local_fin_sent {
                    out_frames.push(Frame::tcp_rst(id));
                }
                closed_ids.push(id);
            }
        }

        for id in closed_ids {
            if let Some(entry) = self.tcp_streams.remove(&id) {
                self.tcp_by_tuple.remove(&entry.tuple);
                self.sockets.remove(entry.handle);
            }
        }

        // Poll smoltcp again if we queued socket sends/closes
        let now2 = self.smol_now();
        self.iface.poll(now2, &mut self.dev, &mut self.sockets);

        while let Some(pkt) = self.dev.tx_queue.pop_front() {
            tun_tx_packets.push(pkt);
        }

        // Prune stale DNS/UDP state
        let now_inst = Instant::now();
        self.dns_pending
            .retain(|_, v| now_inst.duration_since(v.created) < Duration::from_secs(10));
        let stale_udp: Vec<u16> = self
            .udp_flows_by_id
            .iter()
            .filter_map(|(&id, v)| {
                (now_inst.duration_since(v.last_active) > UDP_IDLE_TIMEOUT).then_some(id)
            })
            .collect();
        for id in stale_udp {
            if let Some(flow) = self.udp_flows_by_id.remove(&id) {
                self.udp_flows_by_src.remove(&(flow.src_ip, flow.src_port));
            }
        }
    }

    pub fn has_pending_work(&self) -> bool {
        !self.tcp_streams.is_empty()
            || !self.dns_pending.is_empty()
            || !self.udp_flows_by_id.is_empty()
    }

    pub fn next_poll_delay(&mut self) -> Option<Duration> {
        let now = self.smol_now();
        match self.iface.poll_delay(now, &self.sockets) {
            Some(d) => Some(Duration::from_millis(d.total_millis().max(1).min(50))),
            None if self.has_pending_work() => Some(Duration::from_secs(5)),
            None => None,
        }
    }
}

#[cfg(target_os = "linux")]
pub mod linux_tun {
    use super::*;
    use std::fs;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::path::Path;
    use std::process::Command;
    use tokio::io::unix::AsyncFd;

    const TUNSETIFF: libc::Ioctl = 0x4004_54CAu32 as libc::Ioctl;
    const IFF_TUN: libc::c_short = 0x0001;
    const IFF_NO_PI: libc::c_short = 0x1000;

    #[repr(C)]
    struct IfReq {
        ifr_name: [libc::c_char; libc::IFNAMSIZ],
        ifr_flags: libc::c_short,
        _pad: [u8; 22],
    }

    pub struct TunDevice {
        async_fd: AsyncFd<OwnedFd>,
    }

    impl TunDevice {
        pub fn open_and_configure() -> Result<Self> {
            let path = std::ffi::CString::new("/dev/net/tun")?;
            let raw = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            if raw < 0 {
                return Err(std::io::Error::last_os_error()).context("opening /dev/net/tun");
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };

            let mut req = IfReq {
                ifr_name: [0; libc::IFNAMSIZ],
                ifr_flags: IFF_TUN | IFF_NO_PI,
                _pad: [0; 22],
            };
            for (i, b) in TUN_DEV_NAME.bytes().enumerate() {
                req.ifr_name[i] = b as libc::c_char;
            }
            if unsafe { libc::ioctl(fd.as_raw_fd(), TUNSETIFF, &mut req) } < 0 {
                return Err(std::io::Error::last_os_error()).context("ioctl(TUNSETIFF)");
            }

            crate::bcm43012::set_nonblocking(fd.as_raw_fd(), true)?;
            enable_ignore_routes_with_linkdown();

            run_ip(&[
                "addr",
                "replace",
                &format!("{TUN_LOCAL_IP}/24"),
                "dev",
                TUN_DEV_NAME,
            ])?;
            run_ip(&[
                "link",
                "set",
                "dev",
                TUN_DEV_NAME,
                "mtu",
                &TUN_MTU.to_string(),
                "up",
            ])?;

            Ok(Self {
                async_fd: AsyncFd::new(fd)?,
            })
        }

        pub async fn read_packet(&self, buf: &mut [u8]) -> Result<usize> {
            loop {
                let mut guard = self.async_fd.readable().await?;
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
                    Ok(res) => return res.context("reading tun0"),
                    Err(_would_block) => continue,
                }
            }
        }

        pub async fn write_packet(&self, pkt: &[u8]) -> Result<()> {
            loop {
                let mut guard = self.async_fd.writable().await?;
                match guard.try_io(|inner| {
                    let n = unsafe {
                        libc::write(
                            inner.as_raw_fd(),
                            pkt.as_ptr() as *const libc::c_void,
                            pkt.len(),
                        )
                    };
                    if n < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                }) {
                    Ok(res) => return res.context("writing tun0"),
                    Err(_would_block) => continue,
                }
            }
        }
    }

    pub struct BleRouteManager {
        mode: BleRouteMode,
        dns_overrides: Vec<Ipv4Addr>,
    }

    impl BleRouteManager {
        pub fn new() -> Self {
            Self {
                mode: BleRouteMode::Off,
                dns_overrides: Vec::new(),
            }
        }

        pub fn sync(&mut self, next: BleRouteMode) {
            if self.mode == next {
                return;
            }
            let gw = TUN_PEER_IP.to_string();
            let primary_metric = TUN_ROUTE_METRIC_PRIMARY.to_string();
            let backup_metric = TUN_ROUTE_METRIC_BACKUP.to_string();

            match next {
                BleRouteMode::Off => {
                    self.clear_dns_overrides();
                    Self::del_default(&gw, TUN_ROUTE_METRIC_PRIMARY);
                    Self::del_default(&gw, TUN_ROUTE_METRIC_BACKUP);
                    log::info!("tun0 default route removed");
                }
                BleRouteMode::Backup => {
                    self.clear_dns_overrides();
                    if let Err(e) = run_ip(&[
                        "route",
                        "replace",
                        "default",
                        "via",
                        &gw,
                        "dev",
                        TUN_DEV_NAME,
                        "metric",
                        &backup_metric,
                    ]) {
                        log::warn!("failed setting tun0 backup default route: {e}");
                    } else {
                        log::info!("tun0 default route installed (metric 500, Wi-Fi preferred)");
                    }
                    Self::del_default(&gw, TUN_ROUTE_METRIC_PRIMARY);
                }
                BleRouteMode::Primary => {
                    if let Err(e) = run_ip(&[
                        "route",
                        "replace",
                        "default",
                        "via",
                        &gw,
                        "dev",
                        TUN_DEV_NAME,
                        "metric",
                        &primary_metric,
                    ]) {
                        log::warn!("failed promoting tun0 primary default route: {e}");
                    } else {
                        log::info!("tun0 default route promoted (metric 50, Wi-Fi down)");
                    }
                    Self::del_default(&gw, TUN_ROUTE_METRIC_BACKUP);
                    self.clear_dns_overrides();
                    if let Ok(raw) = fs::read_to_string("/etc/resolv.conf") {
                        for ip in parse_resolv_conf_ipv4_nameservers(&raw) {
                            let host_cidr = format!("{ip}/32");
                            if run_ip(&[
                                "route",
                                "replace",
                                &host_cidr,
                                "via",
                                &gw,
                                "dev",
                                TUN_DEV_NAME,
                                "metric",
                                &primary_metric,
                            ])
                            .is_ok()
                            {
                                self.dns_overrides.push(ip);
                            }
                        }
                    }
                }
            }
            self.mode = next;
        }

        fn clear_dns_overrides(&mut self) {
            let gw = TUN_PEER_IP.to_string();
            let metric = TUN_ROUTE_METRIC_PRIMARY.to_string();
            for ip in self.dns_overrides.drain(..) {
                let host_cidr = format!("{ip}/32");
                let _ = Command::new("ip")
                    .args([
                        "route",
                        "del",
                        &host_cidr,
                        "via",
                        &gw,
                        "dev",
                        TUN_DEV_NAME,
                        "metric",
                        &metric,
                    ])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }

        fn del_default(gw: &str, metric: u32) {
            let m = metric.to_string();
            let _ = Command::new("ip")
                .args(["route", "del", "default", "via", gw, "dev", TUN_DEV_NAME, "metric", &m])
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    fn enable_ignore_routes_with_linkdown() {
        let paths = [
            "/proc/sys/net/ipv4/conf/all/ignore_routes_with_linkdown",
            "/proc/sys/net/ipv4/conf/default/ignore_routes_with_linkdown",
            "/proc/sys/net/ipv4/conf/wlan0/ignore_routes_with_linkdown",
        ];
        for path in paths {
            if !Path::new(path).exists() {
                continue;
            }
            match fs::write(path, b"1\n") {
                Ok(()) => log::info!("enabled IPv4 linkdown route failover: {path}"),
                Err(e) => log::warn!("failed setting {path}: {e}"),
            }
        }
    }

    fn run_ip(args: &[&str]) -> Result<()> {
        let status = Command::new("ip")
            .args(args)
            .status()
            .with_context(|| format!("running `ip {}`", args.join(" ")))?;
        if !status.success() {
            bail!("`ip {}` exited with {status}", args.join(" "));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
pub mod linux_tun {
    use super::*;
    pub struct TunDevice;
    impl TunDevice {
        pub fn open_and_configure() -> Result<Self> {
            bail!("TUN device is only supported on Linux")
        }
        pub async fn read_packet(&self, _buf: &mut [u8]) -> Result<usize> {
            std::future::pending().await
        }
        pub async fn write_packet(&self, _pkt: &[u8]) -> Result<()> {
            Ok(())
        }
    }
    pub struct BleRouteManager;
    impl BleRouteManager {
        pub fn new() -> Self {
            Self
        }
        pub fn sync(&mut self, _next: BleRouteMode) {}
    }
}

/// Runs the network/TUN event loop until shutdown.
pub async fn run_net_loop(
    mut from_ble_rx: mpsc::Receiver<Frame>,
    to_ble_tx: mpsc::Sender<Frame>,
    mut ble_reset_rx: mpsc::Receiver<bool>,
    battery_rx: tokio::sync::watch::Receiver<u8>,
    mut route_mode_rx: tokio::sync::watch::Receiver<BleRouteMode>,
) -> Result<()> {
    let tun = linux_tun::TunDevice::open_and_configure()?;
    let mut route_mgr = linux_tun::BleRouteManager::new();
    route_mgr.sync(*route_mode_rx.borrow());
    let mut engine = NetEngine::new();
    let mut pkt_buf = [0u8; 2048];
    let mut out_frames = Vec::new();
    let mut pending_ble_out: VecDeque<Frame> = VecDeque::new();
    let mut tun_tx = Vec::new();

    loop {
        let delay: Option<Duration> = if !pending_ble_out.is_empty() {
            Some(Duration::from_millis(5))
        } else {
            engine.next_poll_delay()
        };
        tokio::select! {
            res = tun.read_packet(&mut pkt_buf) => {
                let n = res?;
                engine.on_tun_packet(pkt_buf[..n].to_vec(), &mut out_frames);
            }
            Some(frame) = from_ble_rx.recv() => {
                let bat = *battery_rx.borrow();
                engine.on_ble_frame(frame, &mut out_frames, &mut tun_tx, bat);
            }
            Some(connected) = ble_reset_rx.recv() => {
                if !connected {
                    engine.reset_all_streams();
                    pending_ble_out.clear();
                }
            }
            Ok(()) = route_mode_rx.changed() => {
                route_mgr.sync(*route_mode_rx.borrow());
            }
            _ = async {
                match delay {
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending().await,
                }
            } => {}
        }

        let can_emit_tx_data = pending_ble_out.len() < 16;
        engine.poll_with_backpressure(&mut out_frames, &mut tun_tx, can_emit_tx_data);

        for pkt in tun_tx.drain(..) {
            if let Err(e) = tun.write_packet(&pkt).await {
                log::warn!("tun0 write failed: {e}");
            }
        }
        pending_ble_out.extend(out_frames.drain(..));
        while let Some(frame) = pending_ble_out.pop_front() {
            match to_ble_tx.try_send(frame) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(returned)) => {
                    pending_ble_out.push_front(returned);
                    break;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    pending_ble_out.clear();
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_dns_query_and_builds_valid_reply() {
        let dns_q = [0xAB, 0xCD, 0x01, 0x00, 0x00, 0x01];
        let pkt = build_ipv4_udp_reply(
            Ipv4Addr::new(10, 42, 0, 2),
            51234,
            Ipv4Addr::new(192, 168, 1, 1), // stale router IP in resolv.conf
            53,
            &dns_q,
        );
        assert_eq!(inet_checksum(&pkt[0..20]), 0);

        let info = extract_ipv4_udp(&pkt).expect("extract UDP");
        assert_eq!(info.src_ip, Ipv4Addr::new(10, 42, 0, 2));
        assert_eq!(info.src_port, 51234);
        assert_eq!(info.dst_ip, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(info.dst_port, 53);
        assert_eq!(info.payload, dns_q);

        // Engine intercepts port 53 regardless of destination IP and emits DNS_QUERY
        let mut engine = NetEngine::new();
        let mut out = Vec::new();
        engine.on_tun_packet(pkt, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, FrameKind::DnsQuery);
        assert_eq!(out[0].payload, dns_q);

        let mut tun_tx = Vec::new();
        engine.on_ble_frame(
            Frame::new(FrameKind::DnsResp, out[0].stream_id, vec![0xAB, 0xCD, 0x81, 0x80]),
            &mut out,
            &mut tun_tx,
            90,
        );
        assert_eq!(tun_tx.len(), 1);
        let reply_info = extract_ipv4_udp(&tun_tx[0]).expect("valid reply packet");
        assert_eq!(reply_info.src_ip, Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(reply_info.src_port, 53);
        assert_eq!(reply_info.dst_ip, Ipv4Addr::new(10, 42, 0, 2));
        assert_eq!(reply_info.dst_port, 51234);
        assert_eq!(inet_checksum(&tun_tx[0][0..20]), 0);
    }

    #[test]
    fn syn_detection_handles_tcp_syn_only() {
        let mut syn = vec![0u8; 40];
        syn[0] = 0x45;
        syn[2..4].copy_from_slice(&40u16.to_be_bytes());
        syn[9] = 6;
        syn[12..16].copy_from_slice(&[10, 42, 0, 2]);
        syn[16..20].copy_from_slice(&[1, 1, 1, 1]);
        syn[20..22].copy_from_slice(&55000u16.to_be_bytes());
        syn[22..24].copy_from_slice(&443u16.to_be_bytes());
        syn[33] = 0x02; // SYN

        let t = extract_ipv4_tcp_syn(&syn).expect("SYN");
        assert_eq!(t.dst_ip, Ipv4Addr::new(1, 1, 1, 1));
        assert_eq!(t.dst_port, 443);

        syn[33] = 0x12; // SYN+ACK
        assert!(extract_ipv4_tcp_syn(&syn).is_none());
    }

    #[test]
    fn smoltcp_any_ip_emits_tcp_open_and_syn_ack() {
        let mut pkt = vec![0u8; 40];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&40u16.to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 6; // TCP
        let src = Ipv4Addr::new(10, 42, 0, 2);
        let dst = Ipv4Addr::new(142, 250, 72, 10);
        pkt[12..16].copy_from_slice(&src.octets());
        pkt[16..20].copy_from_slice(&dst.octets());
        let ip_sum = inet_checksum(&pkt[0..20]);
        pkt[10..12].copy_from_slice(&ip_sum.to_be_bytes());

        pkt[20..22].copy_from_slice(&51234u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&443u16.to_be_bytes());
        pkt[24..28].copy_from_slice(&1000u32.to_be_bytes()); // SEQ
        pkt[32] = 0x50; // data offset 5 (20 bytes)
        pkt[33] = 0x02; // SYN
        pkt[34..36].copy_from_slice(&65535u16.to_be_bytes());

        // TCP checksum
        let mut pseudo = Vec::with_capacity(32);
        pseudo.extend_from_slice(&src.octets());
        pseudo.extend_from_slice(&dst.octets());
        pseudo.push(0);
        pseudo.push(6);
        pseudo.extend_from_slice(&20u16.to_be_bytes());
        pseudo.extend_from_slice(&pkt[20..40]);
        let tcp_sum = inet_checksum(&pseudo);
        pkt[36..38].copy_from_slice(&tcp_sum.to_be_bytes());

        let mut engine = NetEngine::new();
        let mut out_frames = Vec::new();
        let mut tun_tx = Vec::new();
        engine.on_tun_packet(pkt, &mut out_frames);
        engine.poll(&mut out_frames, &mut tun_tx);

        assert_eq!(engine.active_tcp_count(), 1);
        assert_eq!(out_frames.len(), 1);
        assert_eq!(out_frames[0].kind, FrameKind::TcpOpen);
        assert_eq!(tun_tx.len(), 1);
        // Verify smoltcp synthesized SYN+ACK from 142.250.72.10:443 -> 10.42.0.2:51234
        assert_eq!(tun_tx[0][9], 6);
        assert_eq!(&tun_tx[0][12..16], &dst.octets());
        assert_eq!(&tun_tx[0][16..20], &src.octets());
        assert_eq!(tun_tx[0][33] & 0x12, 0x12);
    }

    #[test]
    fn desired_route_mode_switches_on_ble_and_wifi() {
        assert_eq!(desired_ble_route_mode(false, true), BleRouteMode::Off);
        assert_eq!(desired_ble_route_mode(false, false), BleRouteMode::Off);
        assert_eq!(desired_ble_route_mode(true, true), BleRouteMode::Backup);
        assert_eq!(desired_ble_route_mode(true, false), BleRouteMode::Primary);
    }

    #[test]
    fn parses_resolv_conf_ipv4_nameservers_filtering_local_and_dups() {
        let raw = "\
# comment
nameserver 127.0.0.1
nameserver 10.42.0.1
nameserver 192.168.1.1 ; inline
nameserver 192.168.1.1
nameserver 1.1.1.1
nameserver ::1
";
        assert_eq!(
            parse_resolv_conf_ipv4_nameservers(raw),
            vec![Ipv4Addr::new(192, 168, 1, 1), Ipv4Addr::new(1, 1, 1, 1)]
        );
    }

    #[test]
    fn poll_with_backpressure_holds_tcp_data_without_loss() {
        let mut engine = NetEngine::new();
        let tuple = TcpTuple {
            src_ip: TUN_LOCAL_IP,
            src_port: 50000,
            dst_ip: Ipv4Addr::new(1, 1, 1, 1),
            dst_port: 443,
        };
        let mut sock = tcp::Socket::new(
            TcpSocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
            TcpSocketBuffer::new(vec![0u8; TCP_BUF_SIZE]),
        );
        sock.set_nagle_enabled(false);
        let handle = engine.sockets.add(sock);
        let mut pending_tx = VecDeque::new();
        let expected: Vec<u8> = (0..2500).map(|i| (i % 251) as u8).collect();
        pending_tx.extend(expected.iter().copied());
        engine.tcp_streams.insert(
            7,
            TcpStreamEntry {
                handle,
                tuple,
                remote_open: true,
                remote_fin_sent: false,
                local_fin_sent: false,
                pending_tx_to_ble: pending_tx,
                pending_rx_from_ble: VecDeque::new(),
                window: FlowWindow::new(INITIAL_TCP_WINDOW),
            },
        );

        let mut out = Vec::new();
        let mut tun_tx = Vec::new();
        engine.poll_with_backpressure(&mut out, &mut tun_tx, false);
        assert!(out.is_empty(), "TCP_DATA should stay queued while backpressured");

        engine.poll_with_backpressure(&mut out, &mut tun_tx, true);
        let delivered: Vec<u8> = out
            .into_iter()
            .filter(|f| f.kind == FrameKind::TcpData && f.stream_id == 7)
            .flat_map(|f| f.payload)
            .collect();
        assert_eq!(delivered, expected);
    }

    #[test]
    fn next_poll_delay_is_none_when_idle_and_some_with_pending_work() {
        let mut engine = NetEngine::new();
        assert_eq!(engine.next_poll_delay(), None);

        // Insert a DNS query (no TCP socket timer needed, only stale-entry pruning)
        let dns_q = [0x12, 0x34, 0x01, 0x00, 0x00, 0x01];
        let pkt = build_ipv4_udp_reply(
            Ipv4Addr::new(10, 42, 0, 2),
            51234,
            Ipv4Addr::new(1, 1, 1, 1),
            53,
            &dns_q,
        );
        let mut out = Vec::new();
        engine.on_tun_packet(pkt, &mut out);
        assert!(engine.has_pending_work());
        assert_eq!(engine.next_poll_delay(), Some(Duration::from_secs(5)));

        // Resetting clears work back to 0 Hz idle
        engine.reset_all_streams();
        assert!(!engine.has_pending_work());
        assert_eq!(engine.next_poll_delay(), None);
    }
}
