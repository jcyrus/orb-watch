//! Local Unix domain socket server bridging `orb-watch` AI turns directly onto the BLE L2CAP mux.

use crate::mux::{Frame, FrameDecoder, FrameKind};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch, Mutex, Notify};

pub const DEFAULT_AI_SOCK_PATH: &str = "/run/orb-ble/ai.sock";

enum ClientEvent {
    IncomingBytes {
        client_id: u64,
        data: Vec<u8>,
        tx: mpsc::UnboundedSender<Frame>,
    },
    ReadEof {
        client_id: u64,
    },
    WriteFailed {
        client_id: u64,
    },
}

struct SessionOwner {
    client_id: u64,
    tx: mpsc::UnboundedSender<Frame>,
    up_ended: bool,
}

/// Runs the local `/run/orb-ble/ai.sock` relay server until shutdown or channel closure.
pub async fn run_ai_relay_server(
    sock_path: PathBuf,
    ai_to_ble_tx: mpsc::Sender<Frame>,
    ai_from_ble_rx: mpsc::Receiver<Frame>,
    ble_reset_rx: mpsc::Receiver<bool>,
    boost_notify: Arc<Notify>,
    l2cap_open_rx: watch::Receiver<bool>,
) -> Result<()> {
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating parent dir for {}", sock_path.display()))?;
    }
    let _ = fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)
        .with_context(|| format!("binding AI relay socket {}", sock_path.display()))?;
    log::info!("AI relay listening on {}", sock_path.display());

    let (client_tx, client_rx) = mpsc::channel::<UnixStream>(32);
    let accept_task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    if client_tx.send(stream).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    log::warn!("AI relay accept failed: {e}");
                }
            }
        }
    });

    let res = run_ai_relay_core(
        client_rx,
        ai_to_ble_tx,
        ai_from_ble_rx,
        ble_reset_rx,
        boost_notify,
        l2cap_open_rx,
    )
    .await;
    accept_task.abort();
    res
}

async fn run_ai_relay_core(
    mut client_rx: mpsc::Receiver<UnixStream>,
    ai_to_ble_tx: mpsc::Sender<Frame>,
    mut ai_from_ble_rx: mpsc::Receiver<Frame>,
    mut ble_reset_rx: mpsc::Receiver<bool>,
    boost_notify: Arc<Notify>,
    l2cap_open_rx: watch::Receiver<bool>,
) -> Result<()> {
    let (client_ev_tx, mut client_ev_rx) = mpsc::channel::<ClientEvent>(256);
    let mut next_client_id: u64 = 1;
    let mut decoders: HashMap<u64, FrameDecoder> = HashMap::new();
    let mut sessions: HashMap<u16, SessionOwner> = HashMap::new();

    loop {
        tokio::select! {
            maybe_stream = client_rx.recv() => {
                let Some(stream) = maybe_stream else {
                    return Ok(());
                };
                let client_id = next_client_id;
                next_client_id = next_client_id.wrapping_add(1).max(1);
                let (tx, rx) = mpsc::unbounded_channel::<Frame>();
                decoders.insert(client_id, FrameDecoder::default());
                spawn_client_io(client_id, stream, tx, rx, client_ev_tx.clone());
            }
            Some(ev) = client_ev_rx.recv() => {
                match ev {
                    ClientEvent::IncomingBytes { client_id, data, tx } => {
                        let Some(dec) = decoders.get_mut(&client_id) else {
                            continue;
                        };
                        match dec.push(&data) {
                            Ok(frames) => {
                                for frame in frames {
                                    match frame.kind {
                                        FrameKind::AiWarm => {
                                            boost_notify.notify_one();
                                            if *l2cap_open_rx.borrow() {
                                                let _ = ai_to_ble_tx.try_send(Frame::ai_warm());
                                            }
                                        }
                                        FrameKind::AiStart => {
                                            sessions.insert(
                                                frame.stream_id,
                                                SessionOwner {
                                                    client_id,
                                                    tx: tx.clone(),
                                                    up_ended: false,
                                                },
                                            );
                                            boost_notify.notify_one();
                                            if ai_to_ble_tx.send(frame).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                        FrameKind::AiAudioUp => {
                                            if ai_to_ble_tx.send(frame).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                        FrameKind::AiAudioUpEnd => {
                                            if let Some(owner) = sessions.get_mut(&frame.stream_id) {
                                                owner.up_ended = true;
                                            }
                                            if ai_to_ble_tx.send(frame).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                        FrameKind::AiEnd => {
                                            sessions.remove(&frame.stream_id);
                                            if ai_to_ble_tx.send(frame).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                        other => {
                                            log::debug!("ignoring non-AI frame {other:?} on ai.sock");
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                log::warn!("AI relay decode error from client {client_id}: {e}");
                                decoders.remove(&client_id);
                                cleanup_client_sessions(client_id, false, &mut sessions, &ai_to_ble_tx).await;
                            }
                        }
                    }
                    ClientEvent::ReadEof { client_id } => {
                        decoders.remove(&client_id);
                        cleanup_client_sessions(client_id, true, &mut sessions, &ai_to_ble_tx).await;
                    }
                    ClientEvent::WriteFailed { client_id } => {
                        decoders.remove(&client_id);
                        cleanup_client_sessions(client_id, false, &mut sessions, &ai_to_ble_tx).await;
                    }
                }
            }
            Some(frame) = ai_from_ble_rx.recv() => {
                let sid = frame.stream_id;
                let is_end = frame.kind == FrameKind::AiEnd;
                let tx = if is_end {
                    sessions.remove(&sid).map(|o| o.tx)
                } else {
                    sessions.get(&sid).map(|o| o.tx.clone())
                };
                if let Some(tx) = tx {
                    let _ = tx.send(frame);
                }
            }
            Some(link_up) = ble_reset_rx.recv() => {
                if !link_up {
                    for (sid, owner) in sessions.drain() {
                        let _ = owner.tx.send(Frame::ai_end(sid, 1, "BLE link dropped"));
                    }
                }
            }
        }
    }
}

async fn cleanup_client_sessions(
    client_id: u64,
    only_if_upload_open: bool,
    sessions: &mut HashMap<u16, SessionOwner>,
    ai_to_ble_tx: &mpsc::Sender<Frame>,
) {
    let orphaned: Vec<u16> = sessions
        .iter()
        .filter_map(|(&sid, owner)| {
            (owner.client_id == client_id && (!only_if_upload_open || !owner.up_ended))
                .then_some(sid)
        })
        .collect();
    for sid in orphaned {
        sessions.remove(&sid);
        let _ = ai_to_ble_tx.try_send(Frame::ai_end(sid, 2, "cancelled"));
    }
}

fn spawn_client_io(
    client_id: u64,
    stream: UnixStream,
    tx: mpsc::UnboundedSender<Frame>,
    mut rx: mpsc::UnboundedReceiver<Frame>,
    ev_tx: mpsc::Sender<ClientEvent>,
) {
    let (mut reader, mut writer) = stream.into_split();
    let writer_closed = Arc::new(Mutex::new(false));
    let writer_closed_r = writer_closed.clone();
    let ev_tx_w = ev_tx.clone();

    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let Ok(encoded) = frame.encode() else {
                continue;
            };
            if writer.write_all(&encoded).await.is_err() {
                let _ = ev_tx_w.send(ClientEvent::WriteFailed { client_id }).await;
                break;
            }
        }
        *writer_closed.lock().await = true;
    });

    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ev_tx
                        .send(ClientEvent::IncomingBytes {
                            client_id,
                            data: buf[..n].to_vec(),
                            tx: tx.clone(),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
            if *writer_closed_r.lock().await {
                break;
            }
        }
        let _ = ev_tx.send(ClientEvent::ReadEof { client_id }).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn routes_warm_start_audio_and_disconnect_cleanup() {
        let (client_tx, client_rx) = mpsc::channel::<UnixStream>(8);
        let (ai_to_ble_tx, mut ai_to_ble_rx) = mpsc::channel::<Frame>(32);
        let (ai_from_ble_tx, ai_from_ble_rx) = mpsc::channel::<Frame>(32);
        let (_ble_reset_tx, ble_reset_rx) = mpsc::channel::<bool>(8);
        let boost = Arc::new(Notify::new());
        let (_l2cap_tx, l2cap_rx) = watch::channel(true);

        let boost_srv = boost.clone();
        let srv = tokio::spawn(async move {
            let _ = run_ai_relay_core(
                client_rx,
                ai_to_ble_tx,
                ai_from_ble_rx,
                ble_reset_rx,
                boost_srv,
                l2cap_rx,
            )
            .await;
        });

        let (mut client, server_end) = UnixStream::pair().expect("UnixStream::pair");
        client_tx.send(server_end).await.unwrap();

        // 1. AiWarm
        let warm = Frame::ai_warm().encode().unwrap();
        client.write_all(&warm).await.unwrap();
        let got_warm = tokio::time::timeout(Duration::from_secs(1), ai_to_ble_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got_warm.kind, FrameKind::AiWarm);

        // 2. AiStart -> AiAudioDown -> AiEnd
        let start = Frame::new(FrameKind::AiStart, 42, b"\x01{\"mode\":\"live\"}".to_vec());
        client.write_all(&start.encode().unwrap()).await.unwrap();
        let got_start = tokio::time::timeout(Duration::from_secs(1), ai_to_ble_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got_start, start);

        let down = Frame::new(FrameKind::AiAudioDown, 42, vec![10, 20, 30, 40]);
        ai_from_ble_tx.send(down.clone()).await.unwrap();
        ai_from_ble_tx
            .send(Frame::ai_end(42, 0, ""))
            .await
            .unwrap();

        let mut dec = FrameDecoder::default();
        let mut received = Vec::new();
        let mut buf = [0u8; 256];
        while received.len() < 2 {
            let n = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            received.extend(dec.push(&buf[..n]).unwrap());
        }
        assert_eq!(received[0], down);
        assert_eq!(received[1].kind, FrameKind::AiEnd);
        assert_eq!(received[1].stream_id, 42);

        // 3. Disconnect while a session is active emits AiEnd cancel
        let start2 = Frame::new(FrameKind::AiStart, 43, b"\x01{}".to_vec());
        client.write_all(&start2.encode().unwrap()).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(1), ai_to_ble_rx.recv())
            .await
            .unwrap()
            .unwrap();
        drop(client);
        let cancelled = tokio::time::timeout(Duration::from_secs(1), ai_to_ble_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.kind, FrameKind::AiEnd);
        assert_eq!(cancelled.stream_id, 43);

        srv.abort();
    }

    #[tokio::test]
    async fn survives_client_write_half_close_after_audio_up_end() {
        let (client_tx, client_rx) = mpsc::channel::<UnixStream>(8);
        let (ai_to_ble_tx, mut ai_to_ble_rx) = mpsc::channel::<Frame>(32);
        let (ai_from_ble_tx, ai_from_ble_rx) = mpsc::channel::<Frame>(32);
        let (_ble_reset_tx, ble_reset_rx) = mpsc::channel::<bool>(8);
        let boost = Arc::new(Notify::new());
        let (_l2cap_tx, l2cap_rx) = watch::channel(true);

        let srv = tokio::spawn(async move {
            let _ = run_ai_relay_core(
                client_rx,
                ai_to_ble_tx,
                ai_from_ble_rx,
                ble_reset_rx,
                boost,
                l2cap_rx,
            )
            .await;
        });

        let (mut client, server_end) = UnixStream::pair().expect("UnixStream::pair");
        client_tx.send(server_end).await.unwrap();

        client
            .write_all(&Frame::new(FrameKind::AiStart, 77, b"\x01{}".to_vec()).encode().unwrap())
            .await
            .unwrap();
        client
            .write_all(&Frame::new(FrameKind::AiAudioUp, 77, vec![1, 2, 3, 4]).encode().unwrap())
            .await
            .unwrap();
        client
            .write_all(&Frame::new(FrameKind::AiAudioUpEnd, 77, Vec::new()).encode().unwrap())
            .await
            .unwrap();
        client.shutdown().await.unwrap();

        for expected in [FrameKind::AiStart, FrameKind::AiAudioUp, FrameKind::AiAudioUpEnd] {
            let f = tokio::time::timeout(Duration::from_secs(1), ai_to_ble_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(f.kind, expected);
        }

        // Server must NOT emit a cancel AiEnd after client write half-close
        assert!(
            tokio::time::timeout(Duration::from_millis(80), ai_to_ble_rx.recv())
                .await
                .is_err()
        );

        let down = Frame::new(FrameKind::AiAudioDown, 77, vec![9, 8, 7, 6]);
        ai_from_ble_tx.send(down.clone()).await.unwrap();
        ai_from_ble_tx.send(Frame::ai_end(77, 0, "")).await.unwrap();

        let mut dec = FrameDecoder::default();
        let mut received = Vec::new();
        let mut buf = [0u8; 256];
        while received.len() < 2 {
            let n = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            received.extend(dec.push(&buf[..n]).unwrap());
        }
        assert_eq!(received[0], down);
        assert_eq!(received[1].kind, FrameKind::AiEnd);

        srv.abort();
    }
}
