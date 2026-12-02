# orb-watch

> Turning a spare **Samsung Galaxy Watch 46 mm (SM-R800)** into a pure **Alpine Linux (`aarch64`) + Rust** minimalist watch and direct-cloud Push-to-Talk AI orb.

No Tizen. No Wear OS. No phone pairing required. Just a lean ~30 MB RAM Alpine Linux base, a single static Rust binary rendering straight to the 360×360 round AMOLED (`/dev/fb0`), and live native voice-to-voice AI over Wi-Fi.

---

## Highlights

* **Pure Alpine Linux `aarch64`:** Boots directly from the custom Linux 4.19 ARM64 kernel into Alpine on `p18` (~1.4 GB ext4) with Wi-Fi + SSH (`dropbear`) for fast SSH streaming deploys (`deploy.sh`) — no more reflashing during app dev.
* **Lean Static Rust Stack (`aarch64-unknown-linux-musl`):** Pure-Rust rendering (`tiny-skia` + `fontdue` → `/dev/fb0`), `evdev` inputs, `tokio-tungstenite` + `rustls` WebSockets, and zero-FFI ALSA pipes (`arecord`/`aplay` + `amixer`) for frictionless cross-compilation from Linux, macOS, or Windows via `cargo-zigbuild` or OrbStack (`rust:alpine`).
* **Hybrid Auto-Dock Mode:**
  * **Wrist:** Pure-black minimalist OLED clock that sleeps cleanly (`FB_BLANK_POWERDOWN`) and wakes on button, bezel, or touch.
  * **Dock:** Auto-detects the Samsung wireless charger, rotates 90° upright, dims with subtle OLED anti-burn-in pixel shift, and keeps the AI orb ready.
* **Direct-Cloud Push-to-Talk AI:** Hold the top button to speak into the watch's built-in mic → live circular waveform → streams 16 kHz PCM over WebSocket to **Gemini Live API** (pluggable backend with Groq Free Tier fallback) → plays 24 kHz voice reply through the watch speaker + scrollable on-screen transcript.
* **Always-On BLE iPhone Tethering (`ble-tether/` + `ios-bridge/`):** Userspace BLE 4.2 L2CAP CoC bridge (`orb-ble-tether` over `/dev/ttySAC5` + `trouble-host` + `tun0`/`smoltcp`) paired with the **OrbBridge** SwiftUI iOS companion app gives the watch seamless internet access when away from Wi-Fi and auto-pauses background Wi-Fi scanning. See [`docs/BLE_TETHER_PLAN.md`](docs/BLE_TETHER_PLAN.md).

---

## Controls

| Input | Action |
|---|---|
| **Hold Top Button** (`gpio_keys`) | Push-to-Talk AI *(no PMIC hardware reset on long hold)* |
| **Short Press Bottom Button** (`s2mpw02-power-keys`) | Wake / sleep (wrist) or dim / bright (dock); cancel active reply |
| **Double Press Bottom Button** | View last AI transcript / system status ring |
| **Rotating Bezel** (`tizen_detent`) | Cycle minimalist faces, adjust speaker volume, or scroll transcript |

---

### App Drawer & Translator

Swipe up or tap the awake clock to open the **App Drawer** (`Translate`, `Assistant`, `Timer`, `Level`, `Settings`). Turn the bezel to focus an app, tap the center or rim icon to open it, and swipe down or press the bottom button to return to the clock.

* **Translate:** Dedicated bidirectional Gemini translator (defaults to `EN <-> VI` and `EN <-> ZH` in `/etc/orb-watch.toml`), completely separate from the AI Assistant button and transcript. Hold the top button (or tap the center) to speak in either language with automatic detection:
  * **VOICE** mode uses **Gemini Live** for real-time speech-to-speech + text.
  * **TEXT** mode uses **Gemini Flash REST** (`gemini-2.5-flash-lite`) for low-cost text-only screen output (~78% lower token cost).
  * Tap the top pill (or turn the bezel when idle) to switch language pairs; tap the bottom pill to toggle `VOICE` / `TEXT`.
  * For Chinese (`ZH`) or other non-Latin scripts, copy a Noto Sans CJK/fallback `.ttf` to `/etc/orb-watch/font-fallback.ttf` on the watch (`display.fallback_font_path`).
* **On-watch settings:** Drag down on the awake clock to reveal Quick settings (`Brightness`, `Volume`, `Wi-Fi`, `Full settings`), or open `Settings` from the App Drawer. Wrist brightness, dock brightness, speaker volume, and translator pair/mode persist across reboots.

  In **Wi-Fi**, select a saved network or **Find networks** to scan. For a new WPA2-Personal network, turn the bezel through printable characters and tap to enter each one. **Delete** and **Join** sit next to **Space** at the ends of the wheel. An IP address confirms the local connection. The updated Alpine init script starts the DHCP client with its PID file so the app can request a fresh lease when switching networks. Existing installations need both the binary and the updated init script active.

* **Timer & Bubble level:** Located directly in the App Drawer. **Timer** takes a duration in minutes and vibrates when it expires, including with the display blanked. **Bubble level** starts the recovered Tizen sensor loader on demand, waits for the hub, then reads the accelerometer. Leaving the view releases the sensor session. The image builder includes the runtime when the extracted blobs contain `tzlite.tar.gz`.

## Architecture at a Glance

```text
S-Boot (combination) ─▶ p11 Linux 4.19 ARM64 ─▶ p17 start.sh (wpcd, factory MAC, fb0 holder)
                                                     │
                                                     ▼ switch_root
                                                p18 Alpine aarch64
                                                ├── Wi-Fi (bcmdhd) + Dropbear SSH + NTP
                                                └── /usr/local/bin/orb-watch (static Rust)
                                                      ├── /dev/fb0 (360×360 XRGB, tiny-skia)
                                                      ├── /dev/input/event* (buttons, bezel, touch)
                                                      ├── ALSA hw:0,9 mic / hw:0,0 speaker
                                                      └── Gemini Live WSS (16 kHz in / 24 kHz out)
```

---

## Project Status

| Milestone | Status |
|---|---|
| Combination bootloader + Linux 4.19 kernel + `netodin.py` wireless flash verified | Done |
| Architecture, hardware interfaces, ALSA routes & Rust stack documented | Done ([`ALPINE_RUST_PLAN.md`](ALPINE_RUST_PLAN.md)) |
| Project scaffolded (`alpine-builder/` + `orb-watch/` Rust codebase) | Done |
| Phase 0–2 (`alpine-builder` + one-time `netodin.py` flash + hardware bring-up) | **Done** |
| Phase 3–4 (`orb-watch` Rust UI, `evdev` inputs, ALSA audio, `models/gemini-3.8-live` PTT voice) | **Done** |
| Phase 5 (Wi-Fi power save, offline/timeout UX, log rotation, graceful low-battery shutdown) | **Done** |

---

## Repository Layout

```text
orb-watch/
├── README.md
├── ALPINE_RUST_PLAN.md              # Complete self-contained blueprint & phased checklist
├── alpine-builder/                  # One-time Alpine aarch64 flash image builder (p17 + p18)
│   ├── README.md
│   ├── extract-blobs.sh             # Extracts ~5 MB fw/wpcd/busybox from R800-WearOS.tar.md5
│   ├── build-images.sh              # Builds user.img + rootfs.img -> r800-alpine-base.tar.md5
│   └── overlay/
│       ├── p17/start.sh             # Boot glue (wdownload recovery, wpcd, factory MAC, fb0 holder)
│       └── rootfs/                  # /sbin/alpine-init, ALSA audio-ctl.sh, wdownload.c, fbmsg.c, *.example configs
├── orb-watch/                       # Lean pure-Rust static binary (aarch64-unknown-linux-musl)
│   ├── Cargo.toml
│   ├── deploy.sh                    # Cross-compile (cargo-zigbuild or OrbStack) + SSH deploy & restart
│   └── src/
│       ├── main.rs                  # Hybrid dock/wrist event loop + app & PTT orchestrator
│       ├── apps.rs                  # App Drawer registry & selection state
│       ├── config.rs                # /etc/orb-watch.toml loader
│       ├── settings.rs              # On-watch settings, Wi-Fi menu, Timer picker & prefs
│       ├── translate.rs             # Translator state, token-minimized prompts & silence gate
│       ├── hw/                      # fb.rs (/dev/fb0), input.rs (evdev), power.rs, audio.rs (ALSA pipes)
│       ├── ui/                      # clock.rs, drawer.rs, translate.rs, shade.rs, ai_orb.rs
│       └── ai/                      # gemini_live.rs (WSS audio), gemini_rest.rs (Flash REST), groq.rs (stub)
├── docs/
│   └── WEAROS_FLASH_PLAN.md         # Archived initial Wear OS dev-mode install notes
└── tools/
    └── wearos-dev/                  # Clean helper scripts from the initial Wear OS dev flash
        ├── mkdev_userimg.sh
        └── repack.py
```

---

## Resuming on Another Machine (Linux / macOS / Windows)

Large firmware images, upstream repos, and credentials are intentionally git-ignored. On a fresh machine (**native Linux** or **Apple Silicon macOS** recommended):

1. **Clone `orb-watch` and fetch the upstream Wear OS repo** (used for `installer/netodin.py` and hardware reference):
   ```bash
   git clone https://github.com/Depth118/galaxy-watch-wearos
   ```
2. **Download the upstream v1.0 release** (`R800-WearOS.zip`) into `release/` and verify its SHA-256:
   ```text
   0c081e7ee9935d130b9d4ec0e30a5d6bcc6bb2c49de7851bc270eacead10f7b8
   ```
3. **Follow [`ALPINE_RUST_PLAN.md`](ALPINE_RUST_PLAN.md)** starting from **Phase 0**.

---

## Safety & Hygiene

* **Never flash `cm.bin`**, and **never write to `p1` (`csa`)** or **`p12` (`dzImage-recovery`)** — keeping `p12` intact guarantees Download (Wireless) recovery always works.
* Never commit Wi-Fi credentials (`wpa.conf`, `*ssid*`, `*pass*`), API keys (`orb-watch.toml`), or redistributed Google/Samsung firmware images.

## Credits

* Custom SM-R800 Linux 4.19 kernel, device tree, `wpcd`, and ALSA/hardware bring-up: [Depth118/galaxy-watch-wearos](https://github.com/Depth118/galaxy-watch-wearos)
* Wireless Odin protocol implementation: [prakashdivyy/py-netodin](https://github.com/prakashdivyy/py-netodin)
