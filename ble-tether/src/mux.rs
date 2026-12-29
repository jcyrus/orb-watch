//! Binary multiplexing protocol shared identically with iOS `OrbBridge` (`MuxProtocol.swift`).
//!
//! Frame layout over L2CAP CoC:
//! `[u8 kind][u16 stream_id LE][u16 payload_len LE][payload (<= MAX_PAYLOAD_LEN)]`

use anyhow::{bail, Result};
use std::net::Ipv4Addr;

pub const FRAME_HEADER_LEN: usize = 5;
pub const MAX_PAYLOAD_LEN: usize = 1024;
pub const TX_CHUNK_LEN: usize = 960;
pub const INITIAL_TCP_WINDOW: u32 = 32_768;
pub const WINDOW_REPLENISH_THRESHOLD: u32 = 8_192;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    TcpOpen = 0x01,
    TcpOpenAck = 0x02,
    TcpData = 0x03,
    TcpWindow = 0x04,
    TcpFin = 0x05,
    TcpRst = 0x06,
    UdpSend = 0x10,
    UdpRecv = 0x11,
    DnsQuery = 0x12,
    DnsResp = 0x13,
    Ping = 0x20,
    Pong = 0x21,
    Settings = 0x22,
    SettingsReply = 0x23,
    AiWarm = 0x30,
    AiStart = 0x31,
    AiAudioUp = 0x32,
    AiAudioUpEnd = 0x33,
    AiAudioDown = 0x34,
    AiTranscript = 0x35,
    AiEnd = 0x36,
}

impl FrameKind {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0x01 => Ok(Self::TcpOpen),
            0x02 => Ok(Self::TcpOpenAck),
            0x03 => Ok(Self::TcpData),
            0x04 => Ok(Self::TcpWindow),
            0x05 => Ok(Self::TcpFin),
            0x06 => Ok(Self::TcpRst),
            0x10 => Ok(Self::UdpSend),
            0x11 => Ok(Self::UdpRecv),
            0x12 => Ok(Self::DnsQuery),
            0x13 => Ok(Self::DnsResp),
            0x20 => Ok(Self::Ping),
            0x21 => Ok(Self::Pong),
            0x22 => Ok(Self::Settings),
            0x23 => Ok(Self::SettingsReply),
            0x30 => Ok(Self::AiWarm),
            0x31 => Ok(Self::AiStart),
            0x32 => Ok(Self::AiAudioUp),
            0x33 => Ok(Self::AiAudioUpEnd),
            0x34 => Ok(Self::AiAudioDown),
            0x35 => Ok(Self::AiTranscript),
            0x36 => Ok(Self::AiEnd),
            _ => bail!("unknown mux frame kind {v:#04x}"),
        }
    }

    pub fn is_ai(self) -> bool {
        matches!(
            self,
            Self::AiWarm
                | Self::AiStart
                | Self::AiAudioUp
                | Self::AiAudioUpEnd
                | Self::AiAudioDown
                | Self::AiTranscript
                | Self::AiEnd
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub stream_id: u16,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(kind: FrameKind, stream_id: u16, payload: Vec<u8>) -> Self {
        Self {
            kind,
            stream_id,
            payload,
        }
    }

    pub fn tcp_open(stream_id: u16, dst_ip: Ipv4Addr, dst_port: u16) -> Self {
        let mut payload = Vec::with_capacity(7);
        payload.push(4); // ip_ver = 4
        payload.extend_from_slice(&dst_ip.octets());
        payload.extend_from_slice(&dst_port.to_le_bytes());
        Self::new(FrameKind::TcpOpen, stream_id, payload)
    }

    pub fn tcp_data(stream_id: u16, data: Vec<u8>) -> Self {
        Self::new(FrameKind::TcpData, stream_id, data)
    }

    pub fn tcp_window(stream_id: u16, bytes_consumed: u32) -> Self {
        Self::new(
            FrameKind::TcpWindow,
            stream_id,
            bytes_consumed.to_le_bytes().to_vec(),
        )
    }

    pub fn tcp_fin(stream_id: u16) -> Self {
        Self::new(FrameKind::TcpFin, stream_id, Vec::new())
    }

    pub fn tcp_rst(stream_id: u16) -> Self {
        Self::new(FrameKind::TcpRst, stream_id, Vec::new())
    }

    pub fn udp_send(stream_id: u16, dst_ip: Ipv4Addr, dst_port: u16, data: &[u8]) -> Self {
        let mut payload = Vec::with_capacity(7 + data.len());
        payload.push(4);
        payload.extend_from_slice(&dst_ip.octets());
        payload.extend_from_slice(&dst_port.to_le_bytes());
        payload.extend_from_slice(data);
        Self::new(FrameKind::UdpSend, stream_id, payload)
    }

    pub fn dns_query(stream_id: u16, wire: Vec<u8>) -> Self {
        Self::new(FrameKind::DnsQuery, stream_id, wire)
    }

    pub fn ping(seq: u64, battery_pct: u8) -> Self {
        let mut payload = Vec::with_capacity(9);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(battery_pct);
        Self::new(FrameKind::Ping, 0, payload)
    }

    pub fn pong(seq: u64, battery_pct: u8) -> Self {
        let mut payload = Vec::with_capacity(9);
        payload.extend_from_slice(&seq.to_le_bytes());
        payload.push(battery_pct);
        Self::new(FrameKind::Pong, 0, payload)
    }

    pub fn ai_warm() -> Self {
        Self::new(FrameKind::AiWarm, 0, Vec::new())
    }

    pub fn ai_end(stream_id: u16, status: u8, msg: &str) -> Self {
        let mut payload = Vec::with_capacity(1 + msg.len().min(MAX_PAYLOAD_LEN - 1));
        payload.push(status);
        let max_msg = MAX_PAYLOAD_LEN - 1;
        let mut end = msg.len().min(max_msg);
        while !msg.is_char_boundary(end) {
            end -= 1;
        }
        payload.extend_from_slice(&msg.as_bytes()[..end]);
        Self::new(FrameKind::AiEnd, stream_id, payload)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.payload.len() > MAX_PAYLOAD_LEN {
            bail!(
                "mux payload too large: {} > {MAX_PAYLOAD_LEN}",
                self.payload.len()
            );
        }
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + self.payload.len());
        out.push(self.kind as u8);
        out.extend_from_slice(&self.stream_id.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }
}

pub fn parse_tcp_open_ack(payload: &[u8]) -> Result<(u8, u32)> {
    if payload.len() != 5 {
        bail!("invalid TCP_OPEN_ACK payload len {}", payload.len());
    }
    let status = payload[0];
    let window = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
    Ok((status, window))
}

pub fn parse_tcp_window(payload: &[u8]) -> Result<u32> {
    if payload.len() != 4 {
        bail!("invalid TCP_WINDOW payload len {}", payload.len());
    }
    Ok(u32::from_le_bytes([
        payload[0], payload[1], payload[2], payload[3],
    ]))
}

pub fn parse_udp_payload(payload: &[u8]) -> Result<(Ipv4Addr, u16, &[u8])> {
    if payload.len() < 7 || payload[0] != 4 {
        bail!("invalid UDP mux payload (len={})", payload.len());
    }
    let ip = Ipv4Addr::new(payload[1], payload[2], payload[3], payload[4]);
    let port = u16::from_le_bytes([payload[5], payload[6]]);
    Ok((ip, port, &payload[7..]))
}

pub fn parse_ping_pong(payload: &[u8]) -> Result<(u64, u8)> {
    if payload.len() < 9 {
        bail!("invalid PING/PONG payload len {}", payload.len());
    }
    let seq = u64::from_le_bytes(payload[0..8].try_into()?);
    Ok((seq, payload[8]))
}

/// Streaming frame reassembler for arbitrary L2CAP CoC byte chunks.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
}

impl FrameDecoder {
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Frame>> {
        self.buf.extend_from_slice(data);
        let mut frames = Vec::new();
        let mut consumed = 0usize;

        while self.buf.len() - consumed >= FRAME_HEADER_LEN {
            let hdr = &self.buf[consumed..consumed + FRAME_HEADER_LEN];
            let kind = FrameKind::from_u8(hdr[0])?;
            let stream_id = u16::from_le_bytes([hdr[1], hdr[2]]);
            let plen = u16::from_le_bytes([hdr[3], hdr[4]]) as usize;
            if plen > MAX_PAYLOAD_LEN {
                self.buf.clear();
                bail!("mux frame payload len {plen} exceeds max {MAX_PAYLOAD_LEN}");
            }
            if self.buf.len() - consumed < FRAME_HEADER_LEN + plen {
                break;
            }
            let payload_start = consumed + FRAME_HEADER_LEN;
            let payload = self.buf[payload_start..payload_start + plen].to_vec();
            frames.push(Frame {
                kind,
                stream_id,
                payload,
            });
            consumed = payload_start + plen;
        }

        if consumed > 0 {
            self.buf.drain(..consumed);
        }
        Ok(frames)
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// Tracks bidirectional per-stream credit-based flow control.
#[derive(Debug, Clone)]
pub struct FlowWindow {
    pub peer_credit: u32,
    pub local_consumed_pending: u32,
}

impl FlowWindow {
    pub fn new(initial_peer_credit: u32) -> Self {
        Self {
            peer_credit: initial_peer_credit,
            local_consumed_pending: 0,
        }
    }

    pub fn can_send(&self, bytes: usize) -> bool {
        self.peer_credit >= bytes as u32
    }

    pub fn consume_send(&mut self, bytes: usize) {
        self.peer_credit = self.peer_credit.saturating_sub(bytes as u32);
    }

    pub fn add_peer_credit(&mut self, delta: u32) {
        self.peer_credit = self.peer_credit.saturating_add(delta);
    }

    /// Records bytes delivered to local `smoltcp` socket; returns `Some(ack_bytes)`
    /// once `WINDOW_REPLENISH_THRESHOLD` is reached.
    pub fn note_local_consumed(&mut self, bytes: usize) -> Option<u32> {
        self.local_consumed_pending = self.local_consumed_pending.saturating_add(bytes as u32);
        if self.local_consumed_pending >= WINDOW_REPLENISH_THRESHOLD {
            let ack = self.local_consumed_pending;
            self.local_consumed_pending = 0;
            Some(ack)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip_and_split_reassembly() {
        let frames = vec![
            Frame::tcp_open(7, Ipv4Addr::new(142, 250, 72, 10), 443),
            Frame::tcp_data(7, b"GET / HTTP/1.1\r\n\r\n".to_vec()),
            Frame::tcp_window(7, 8192),
            Frame::tcp_fin(7),
            Frame::tcp_rst(8),
            Frame::udp_send(9, Ipv4Addr::new(129, 6, 15, 28), 123, &[0x1B; 48]),
            Frame::dns_query(10, vec![0x12, 0x34, 0x01, 0x00]),
            Frame::ping(42, 87),
        ];

        let mut wire = Vec::new();
        for f in &frames {
            wire.extend_from_slice(&f.encode().expect("encode"));
        }

        // Feed byte-by-byte to stress partial header & payload splitting
        let mut dec = FrameDecoder::default();
        let mut decoded = Vec::new();
        for byte in &wire {
            decoded.extend(dec.push(&[*byte]).expect("decode byte"));
        }
        assert_eq!(decoded, frames);
    }

    #[test]
    fn rejects_oversize_and_unknown_kind() {
        let big = Frame::tcp_data(1, vec![0u8; MAX_PAYLOAD_LEN + 1]);
        assert!(big.encode().is_err());

        let mut dec = FrameDecoder::default();
        assert!(dec.push(&[0xFF, 0x01, 0x00, 0x00, 0x00]).is_err());
        assert!(dec.push(&[0x03, 0x01, 0x00, 0x01, 0x04]).is_err());
    }

    #[test]
    fn flow_window_accounting() {
        let mut fw = FlowWindow::new(INITIAL_TCP_WINDOW);
        assert!(fw.can_send(1024));
        fw.consume_send(1024);
        assert_eq!(fw.peer_credit, INITIAL_TCP_WINDOW - 1024);
        fw.add_peer_credit(1024);
        assert_eq!(fw.peer_credit, INITIAL_TCP_WINDOW);

        assert_eq!(fw.note_local_consumed(4096), None);
        assert_eq!(fw.note_local_consumed(4096), Some(8192));
        assert_eq!(fw.local_consumed_pending, 0);
    }

    #[test]
    fn ai_frame_kinds_round_trip_and_classify() {
        let frames = vec![
            Frame::ai_warm(),
            Frame::new(FrameKind::AiStart, 3, b"\x01{\"mode\":\"live\"}".to_vec()),
            Frame::new(FrameKind::AiAudioUp, 3, vec![1, 2, 3, 4]),
            Frame::new(FrameKind::AiAudioUpEnd, 3, Vec::new()),
            Frame::new(FrameKind::AiAudioDown, 3, vec![5, 6, 7, 8]),
            Frame::new(FrameKind::AiTranscript, 3, b"Xin chao".to_vec()),
            Frame::ai_end(3, 1, "BLE link dropped"),
        ];

        let mut wire = Vec::new();
        for f in &frames {
            assert!(f.kind.is_ai());
            wire.extend_from_slice(&f.encode().expect("encode ai frame"));
        }
        assert!(!FrameKind::TcpData.is_ai());
        assert!(!FrameKind::Ping.is_ai());

        let mut dec = FrameDecoder::default();
        let decoded = dec.push(&wire).expect("decode ai frames");
        assert_eq!(decoded, frames);
    }
}
