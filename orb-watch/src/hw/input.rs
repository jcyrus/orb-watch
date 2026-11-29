//! Async Linux `/dev/input/event*` watcher for SM-R800 physical buttons, rotating bezel, and touch.
//!
//! Verified device names on SM-R800 Linux 4.19:
//!   - `gpio_keys`          -> Top button (`KEY_BACK`): safe to hold indefinitely -> Push-to-Talk
//!   - `s2mpw02-power-keys` -> Bottom button (`KEY_POWER`): short press = wake/sleep, double = view
//!   - `tizen_detent`       -> Magnetic rotating bezel (`REL_WHEEL`)
//!   - `sec_touchscreen`    -> Capacitive touch wake / tap

use evdev::{Device, InputEventKind, Key, RelativeAxisType};
use std::path::PathBuf;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    TopDown,
    TopUp,
    BottomDown,
    BottomUp,
    Bezel(i32),
    TouchDown,
}

pub fn spawn_input_watchers() -> mpsc::Receiver<InputEvent> {
    let (tx, rx) = mpsc::channel(64);

    let targets = [
        "gpio_keys",
        "s2mpw02-power-keys",
        "tizen_detent",
        "sec_touchscreen",
    ];

    for (path, dev) in find_devices(&targets) {
        let name = dev.name().unwrap_or("unknown").to_string();
        let tx = tx.clone();
        eprintln!("[input] watching {} ({})", path.display(), name);

        tokio::spawn(async move {
            let Ok(mut stream) = dev.into_event_stream() else {
                eprintln!("[input] failed to create async stream for {name}");
                return;
            };
            while let Ok(ev) = stream.next_event().await {
                let mapped = match (name.as_str(), ev.kind(), ev.value()) {
                    ("gpio_keys", InputEventKind::Key(Key::KEY_BACK), 1) => Some(InputEvent::TopDown),
                    ("gpio_keys", InputEventKind::Key(Key::KEY_BACK), 0) => Some(InputEvent::TopUp),
                    ("s2mpw02-power-keys", InputEventKind::Key(Key::KEY_POWER), 1) => Some(InputEvent::BottomDown),
                    ("s2mpw02-power-keys", InputEventKind::Key(Key::KEY_POWER), 0) => Some(InputEvent::BottomUp),
                    ("tizen_detent", InputEventKind::RelAxis(RelativeAxisType::REL_WHEEL), v) if v != 0 => {
                        Some(InputEvent::Bezel(v))
                    }
                    ("sec_touchscreen", InputEventKind::Key(Key::BTN_TOUCH), 1) => Some(InputEvent::TouchDown),
                    _ => None,
                };
                if let Some(msg) = mapped {
                    let _ = tx.send(msg).await;
                }
            }
        });
    }

    rx
}

fn find_devices(wanted: &[&str]) -> Vec<(PathBuf, Device)> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let fname = entry.file_name();
        if !fname.to_string_lossy().starts_with("event") {
            continue;
        }
        if let Ok(dev) = Device::open(&path) {
            if let Some(name) = dev.name() {
                if wanted.contains(&name) {
                    found.push((path, dev));
                }
            }
        }
    }
    found
}
