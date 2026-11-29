# orb-watch

> Turning a spare **Samsung Galaxy Watch 46 mm (SM-R800)** into a pure **Alpine Linux (`aarch64`) + Rust** minimalist watch and direct-cloud Push-to-Talk AI orb.

No Tizen. No Wear OS. No phone pairing required. Just a lean ~30 MB RAM Alpine Linux base, a single static Rust binary rendering straight to the 360×360 round AMOLED (`/dev/fb0`), and live native voice-to-voice AI over Wi-Fi.

---

## Highlights

* **Pure Alpine Linux `aarch64`:** Boots directly from the custom Linux 4.19 ARM64 kernel into Alpine on `p18` (~1.4 GB ext4) with Wi-Fi + SSH (`dropbear`) for ~2-second `scp` deploys — no more reflashing during app dev.
* **Lean Static Rust Stack (`aarch64-unknown-linux-musl`):** Pure-Rust rendering (`tiny-skia` + `fontdue` → `/dev/fb0`), `evdev` inputs, `tokio-tungstenite` + `rustls` WebSockets, and zero-FFI ALSA pipes (`arecord`/`aplay` + `amixer`) for frictionless cross-compilation from Linux, macOS, or Windows via `cargo-zigbuild`.
* **Hybrid Auto-Dock Mode:**
  * **Wrist:** Pure-black minimalist OLED clock that sleeps cleanly (`FB_BLANK_POWERDOWN`) and wakes on button, bezel, or touch.
  * **Dock:** Auto-detects the Samsung wireless charger, rotates 90° upright, dims with subtle OLED anti-burn-in pixel shift, and keeps the AI orb ready.
* **Direct-Cloud Push-to-Talk AI:** Hold the top button to speak into the watch's built-in mic → live circular waveform → streams 16 kHz PCM over WebSocket to **Gemini Live API** (pluggable backend with Groq Free Tier fallback) → plays 24 kHz voice reply through the watch speaker + scrollable on-screen transcript.

---

## Controls

| Input | Action |
|---|---|
| **Hold Top Button** (`gpio_keys`) | Push-to-Talk AI *(no PMIC hardware reset on long hold)* |
| **Short Press Bottom Button** (`s2mpw02-power-keys`) | Wake / sleep (wrist) or dim / bright (dock); cancel active reply |
| **Double Press Bottom Button** | View last AI transcript / system status ring |
| **Rotating Bezel** (`tizen_detent`) | Cycle minimalist faces, adjust speaker volume, or scroll transcript |

---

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
| Phase 0–2: Extract ~5 MB hardware blobs, build Alpine `user.img` + `rootfs.img`, flash once | Next |
| Phase 3–4: Cross-compile `orb-watch` Rust app (hybrid clock + Gemini Live PTT) | Planned |

---

## Repository Layout

```text
orb-watch/
├── README.md
├── ALPINE_RUST_PLAN.md          # Complete self-contained blueprint & phased checklist
├── docs/
│   └── WEAROS_FLASH_PLAN.md     # Archived initial Wear OS dev-mode install notes
└── tools/
    └── wearos-dev/              # Clean helper scripts from the initial Wear OS dev flash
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
