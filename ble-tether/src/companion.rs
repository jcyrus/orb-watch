//! Session-scoped settings. Only advertised on authenticated, bonded links.
use crate::mux::{Frame, FrameKind};
use serde_json::{json, Value};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

const DIR: &str = "/etc/orb-watch";
const MAX: usize = 65536;
// Notify the UI only when state changes. No background polling or passcode files.
pub fn notify_watch(event: &[u8]) {
    let result = std::os::unix::net::UnixDatagram::unbound().and_then(|socket| {
        socket.set_nonblocking(true)?;
        socket.send_to(event, "/run/orb-watch/companion.sock")
    });
    if let Err(err) = result {
        log::warn!("Watch UI notification unavailable: {err}");
    }
}

pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("pending");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

pub fn telemetry(seq: u64, trusted: bool) -> Frame {
    let mut f = Frame::pong(seq, super::read_battery_pct());
    let charging = match fs::read_to_string("/sys/class/power_supply/battery/status")
        .unwrap_or_default()
        .trim()
    {
        "Charging" | "Full" => 1,
        "Discharging" | "Not charging" => 0,
        _ => 2,
    };
    f.payload.extend([1, charging, trusted as u8, 1]);
    f
}

#[derive(Default)]
pub struct Transfer {
    id: u16,
    index: u8,
    data: Vec<u8>,
}
impl Transfer {
    pub fn receive(&mut self, f: Frame) -> Option<Vec<u8>> {
        let [index, last, chunk @ ..] = f.payload.as_slice() else {
            return None;
        };
        if *index == 0 {
            *self = Self {
                id: f.stream_id,
                ..Self::default()
            };
        }
        if self.id != f.stream_id
            || *index != self.index
            || self.data.len() + chunk.len() > MAX
            || self.index >= 80
        {
            *self = Self::default();
            return None;
        }
        self.data.extend(chunk);
        self.index += 1;
        if *last != 1 {
            return None;
        }
        self.index = 0;
        Some(std::mem::take(&mut self.data))
    }
}

// Run long Wi-Fi scans on the watch process, never on the Bluetooth event loop.
pub async fn respond(id: u16, bytes: Vec<u8>, replies: tokio::sync::mpsc::Sender<Frame>) {
    let result = match serde_json::from_slice::<Value>(&bytes) {
        Ok(req) if req["op"] == "remote" => remote(&bytes).await,
        Ok(req) => handle(Path::new(DIR), req),
        Err(e) => Err(e.into()),
    }
    .unwrap_or_else(|_| json!({"error":"Watch unavailable. Check software and refresh."}));
    let out = serde_json::to_vec(&result).unwrap();
    for frame in fragments(id, &out) {
        if replies.send(frame).await.is_err() {
            break;
        }
    }
}

async fn remote(bytes: &[u8]) -> anyhow::Result<Value> {
    use std::os::unix::fs::PermissionsExt;
    anyhow::ensure!(bytes.len() <= 2048);
    struct ReplySocket(std::path::PathBuf);
    impl Drop for ReplySocket {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let path = std::path::PathBuf::from(format!(
        "/run/orb-ble/settings-{:016x}.sock",
        rand::random::<u64>()
    ));
    let socket = tokio::net::UnixDatagram::bind(&path)?;
    let cleanup = ReplySocket(path);
    fs::set_permissions(&cleanup.0, fs::Permissions::from_mode(0o600))?;
    socket
        .send_to(bytes, "/run/orb-watch/companion.sock")
        .await?;
    let mut buf = vec![0; MAX];
    let n =
        tokio::time::timeout(std::time::Duration::from_secs(36), socket.recv(&mut buf)).await??;
    Ok(serde_json::from_slice(&buf[..n])?)
}

fn fragments(id: u16, out: &[u8]) -> Vec<Frame> {
    let parts = out.chunks(900);
    let count = parts.len();
    parts
        .enumerate()
        .map(|(i, c)| {
            let mut data = vec![i as u8, (i + 1 == count) as u8];
            data.extend(c);
            Frame::new(FrameKind::SettingsReply, id, data)
        })
        .collect()
}

fn valid(deck: &Value) -> bool {
    let Some(cards) = deck["cards"].as_array() else {
        return false;
    };
    cards.len() <= 32
        && deck["selected"]
            .as_u64()
            .is_some_and(|v| v < cards.len() as u64)
        && cards.iter().all(|c| {
            let n = c["name"].as_str().unwrap_or_default();
            let u = c["url"].as_str().unwrap_or_default();
            !n.trim().is_empty()
                && n.chars().count() <= 48
                && u.len() <= 1014
                && !u.chars().any(char::is_whitespace)
                && ["https://", "http://", "tel:", "mailto:"]
                    .iter()
                    .any(|prefix| u.strip_prefix(prefix).is_some_and(|v| !v.is_empty()))
        })
        && deck.to_string().len() < 30000
}

fn handle(dir: &Path, req: Value) -> anyhow::Result<Value> {
    let keys = dir.join("companion-keys.json");
    let path = dir.join("nfc-cards.json");
    match req["op"].as_str() {
        Some("copy") => {
            let mut out = json!({});
            for k in ["assistant", "translate"] {
                if let Some(v) = req[k].as_str() {
                    anyhow::ensure!(
                        !v.is_empty() && v.len() <= 256 && v.bytes().all(|b| b.is_ascii_graphic())
                    );
                    out[k] = json!(v);
                }
            }
            anyhow::ensure!(out != json!({}));
            write_private(&keys, &serde_json::to_vec(&out)?)?;
        }
        Some("remove") => {
            if keys.exists() {
                fs::remove_file(&keys)?;
            }
        }
        Some("get" | "set") => {
            fs::create_dir_all(dir)?;
            let lock = fs::File::open(dir)?;
            lock.lock()?;
            let mut current = if path.exists() {
                serde_json::from_slice::<Value>(&fs::read(&path)?)?
            } else {
                Value::Null
            };
            if !current.is_null() {
                current
                    .as_object_mut()
                    .ok_or_else(|| anyhow::anyhow!("invalid deck"))?
                    .remove("uid_hex");
                anyhow::ensure!(valid(&current));
            }
            if req["op"] == "set" {
                if current != req["base"] {
                    return Ok(
                        json!({"error":"Cards changed on watch. Reload before syncing.","deck":current}),
                    );
                }
                let mut next = req["deck"].clone();
                anyhow::ensure!(valid(&next));
                let uid = if path.exists() {
                    serde_json::from_slice::<Value>(&fs::read(&path)?)?["uid_hex"].clone()
                } else {
                    Value::Null
                };
                current = json!({"cards":next["cards"],"selected":next["selected"]});
                next = current.clone();
                if !uid.is_null() {
                    next["uid_hex"] = uid;
                }
                write_private(&path, &serde_json::to_vec(&next)?)?;
                if dir == Path::new(DIR) {
                    notify_watch(b"deck");
                }
            }
            return Ok(json!({"deck":current,"copied":keys.exists()}));
        }
        _ => anyhow::bail!("unsupported operation"),
    }
    Ok(json!({"copied":keys.exists()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn round_trip_keeps_uid_and_refuses_stale_deck() {
        let dir = std::env::temp_dir().join(format!("deck-{}", rand::random::<u64>()));
        let path = dir.join("nfc-cards.json");
        let deck = json!({"selected":0,"cards":[{"name":"Contact","url":"mailto:a@example.com"}]});
        let mut on_disk = deck.clone();
        on_disk["uid_hex"] = json!("ABCDEF12");
        write_private(&path, &serde_json::to_vec(&on_disk).unwrap()).unwrap();
        assert_eq!(handle(&dir, json!({"op":"get"})).unwrap()["deck"], deck);
        let mut updated = deck.clone();
        updated["cards"][0]["name"] = json!("Email");
        let req = json!({"op":"set","base":deck,"deck":updated});
        assert_eq!(handle(&dir, req.clone()).unwrap()["deck"], updated);
        assert!(handle(&dir, req).unwrap()["error"].is_string());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["uid_hex"],
            "ABCDEF12"
        );
        assert!(!valid(&json!({"selected":0,"cards":[]})));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copies_are_private_and_never_echoed() {
        let dir = std::env::temp_dir().join(format!("keys-{}", rand::random::<u64>()));
        let keys = dir.join("companion-keys.json");
        let resp = handle(&dir, json!({"op":"copy","assistant":"test-secret"})).unwrap();
        assert_eq!(resp, json!({"copied":true}));
        assert_eq!(
            fs::metadata(&keys).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(handle(&dir, json!({"op":"copy","translate":""})).is_err());
        assert_eq!(
            handle(&dir, json!({"op":"remove"})).unwrap()["copied"],
            false
        );
        assert!(!keys.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fragments_do_not_cross_requests() {
        let mut t = Transfer::default();
        let frame = |id, idx| Frame::new(FrameKind::Settings, id, vec![idx, 0, 42]);
        assert!(t.receive(frame(7, 0)).is_none());
        assert_eq!(t.data.len(), 1);
        assert!(t.receive(frame(8, 1)).is_none());
        assert!(t.data.is_empty());
        t.receive(frame(9, 0));
        t.receive(frame(9, 2));
        assert!(t.data.is_empty());
    }
}
