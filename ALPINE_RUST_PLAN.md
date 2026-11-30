# `orb-watch`: Pure Alpine Linux + Lean Rust AI Watch (SM-R800)

**Target Hardware:** Samsung Galaxy Watch 46 mm Bluetooth (**SM-R800**, Exynos 9110 dual-core ARM64, 768 MB RAM, 4 GB eMMC, 360×360 round AMOLED, physical rotating bezel, speaker + DMIC, haptics, wireless charging)  
**Starting State (2026-11-30):** Watch is already running the `galaxy-watch-wearos` custom Linux 4.19 ARM64 kernel (`p11`), Samsung combination bootloader (`sboot.bin`), and untouched recovery (`p12` — Download Wireless works over `netodin.py`).  
**Goal:** Replace Wear OS completely with a **pure Alpine Linux `aarch64`** OS + a single static **Rust** binary providing:
1. **Hybrid Auto-Dock Mode** (sleep-friendly minimalist wrist watch off charger; auto-rotated, dimmed always-on clock + AI orb on the wireless dock).
2. **Push-to-Talk Direct-Cloud AI** (hold Top button → live circular mic waveform → Gemini Live API native audio-to-audio over Wi-Fi → spoken reply + scrollable transcript; Groq Free Tier as modular backup).
3. **Zero-reflash live iteration** over Wi-Fi SSH (`scp` binary + restart service in ~2 seconds).

---

## 1. Hardware & Kernel Contract (Verified from `galaxy-watch-wearos`)

We keep the existing `p11` Linux 4.19 ARM64 kernel (`CONFIG_ARM64=y`, `CONFIG_COMPAT=y`, `CONFIG_EXT4_FS=y`, `CONFIG_SQUASHFS=y`, `CONFIG_OVERLAY_FS=y`, `CONFIG_TUN=y`, `CONFIG_INPUT_EVDEV=y`, `CONFIG_FB=y`, `CONFIG_SND_SOC_SAMSUNG_ABOX=y`) and `p12` Download Wireless recovery **completely untouched**.

### Partition Map & What We Touch
| Partition | Odin Image Name | Size | Role in `r800-alpine` | Touched? |
|---|---|---:|---|---|
| `p1` | `csa` | small | Factory Wi-Fi MAC (`/csa/.mac.info`), BT MAC, calibration | **NEVER WRITE** (mount RO only) |
| `p7` | `ramdisk-recovery.img` | small | Tizen Wireless Download ramdisk | Keep untouched |
| `p10` | `cm.bin` | small | Secure storage | **NEVER FLASH** |
| `p11` | `dzImage` | ~15 MB | Custom Linux 4.19 ARM64 kernel + initramfs ([init.c](galaxy-watch-wearos/src/initramfs/init.c)) | Keep untouched |
| `p12` | `dzImage-recovery` | ~15 MB | Stock recovery kernel for Download (Wireless) | **Keep untouched** (safety net) |
| `p15` | `csc.img` | ~180 MB | Unused once Wear OS is removed (optional spare ext4) | Optional |
| **`p17`** | **`user.img`** | **~1.9 GB** | Boot glue (`/data/r800dev/`: `start.sh`, `fw/`, `charger/wpcd`, `bin/busybox`, `wpa.conf`) | **Flash once** |
| **`p18`** | **`rootfs.img`** | **~1.4 GB** | **Alpine Linux `aarch64` rootfs** (ext4, label `r800alpine`) | **Flash once** |

> **Why flashing is fast & safe:** `installer/netodin.py` only flashes the images included in the `.tar.md5`. Packing **only `user.img` + `rootfs.img`** (~40–80 MB total instead of 2.3 GB) flashes in ~15 seconds over Wi-Fi and never touches `sboot.bin`, `cm.bin`, `dzImage`, or `dzImage-recovery`.

### Exact Hardware Interfaces & Gotchas

| Subsystem | Device / Sysfs Path | Critical Gotchas & Verified Details |
|---|---|---|
| **Display** | `/dev/fb0` (360×360, 32-bit XRGB `0xAARRGGBB`, `FBIOPAN_DISPLAY`) | **NO DRM/KMS, NO VT/fbcon.** **Must keep an fd open on `/dev/fb0` at all times** (a background holder in `start.sh` or inside the daemon), otherwise DECON powers off the DSI panel and cannot re-init until reboot. |
| **Screen Sleep** | `ioctl(fb, FBIOBLANK, FB_BLANK_POWERDOWN / FB_BLANK_UNBLANK)` | Write `0` to `/sys/module/decon/parameters/r800_keep_panel_on` first so `FB_BLANK_POWERDOWN` actually turns the panel off. Keep `/dev/fb0` fd open while blanked. |
| **Brightness** | `/sys/class/backlight/exynos_panel/brightness` | Integer value (e.g., `110` normal, `20–35` dock ambient dim). |
| **Top Button** | `/dev/input/event*` name **`gpio_keys`** (`KEY_BACK`) | **Use for Push-to-Talk!** Unlike the bottom button, holding Top does NOT trigger a PMIC hardware reset — safe to hold as long as you want. |
| **Bottom Button** | `/dev/input/event*` name **`s2mpw02-power-keys`** (`KEY_POWER`) | Holding ~8–10 s triggers hardware PMIC reset / S-Boot menu. Use for short press (wake/sleep) and double press (face/transcript). |
| **Rotating Bezel** | `/dev/input/event*` name **`tizen_detent`** (`EV_REL` / `REL_WHEEL`) | Physical magnetic detents. Great for volume, scrolling AI replies, cycling faces/settings. |
| **Touchscreen** | `/dev/input/event*` name **`sec_touchscreen`** | Standard multitouch (`ABS_MT_*`). Useful for wake/tap-to-talk/dismiss. |
| **Haptics** | `/sys/class/timed_output/vibrator/enable` | Write duration in ms (e.g., `echo 25 > .../enable` for a crisp PTT click). |
| **Wireless Charger** | `/data/r800dev/charger/wpcd loop 5` | **MUST run in background!** Without `wpcd` keep-alives, Samsung's wireless charging puck latches a red-LED fault after ~180 s until unplugged. |
| **Power / Dock State** | `/sys/class/power_supply/ac/online`, `usb/online`, `battery/capacity`, `battery/status` | Docked when `ac/online > 0` or `usb/online > 0`. On Samsung's stand the watch rests 90° clockwise (`rot = 1` in `r800charger.c`: `sx = y; sy = 359 - x`). |
| **Watchdog** | `/proc/r800_deadman` | Kernel resets after ~60 s unless fed `echo pet > /proc/r800_deadman` every ~10 s, OR disabled via `echo off > /proc/r800_deadman`. **Best practice:** keep petting during boot until Wi-Fi + SSH are up, then switch to `off` (or pet from the daemon) so a broken boot auto-recovers! |
| **Wi-Fi** | `wlan0` (`bcmdhd` + `nl80211`) | 1) Symlink `/vendor -> /` (or place firmware at `/vendor/data/r800dev/fw/*`) so `bcmdhd` finds its blobs.<br>2) Read factory MAC from `p1` (`/csa/.mac.info`) and write lowercase `xx:xx:xx:xx:xx:xx` to `/sys/module/bcmdhd/parameters/r800_mac` before `ip link set wlan0 up`. |
| **Bluetooth** | Disabled in kernel (`# CONFIG_BT is not set`) | Out of scope for v1 (Wi-Fi only). Re-enabling requires a kernel rebuild with `CONFIG_BT=y` + `CONFIG_BT_HCIUART=y`. |
| **Speaker (ALSA)** | Card `0`, Device `0` (`hw:0,0`), **48 kHz, stereo, S16_LE** | ABOX DSP finishes booting ~16 s after power-on; retry `aplay` if opened earlier. |
| **Mic (ALSA)** | Card `0`, Device `9` (`hw:0,9`), **48 kHz, stereo (mono on L), S16_LE** | Mic sits behind a small port — requires the high ADC gain (`234`) & DMIC volume (`3`) below. |

### Exact ALSA Mixer Commands (from `src/hal/audio_r800.c`)

**Enable Speaker (`hw:0,0`):**
```sh
amixer -c 0 cset "name='ABOX SPUS IN0'" 'RDMA'
amixer -c 0 cset "name='ABOX SPUS OUT0'" 'SIFS0'
amixer -c 0 cset "name='ABOX UAIF0 SPK'" 'SIFS0'
amixer -c 0 cset "name='Codec Enable'" 1
amixer -c 0 cset "name='SPK SPK On'" 1
amixer -c 0 cset "name='DAC Gain'" 160,160
amixer -c 0 cset "name='DAC Soft Mute'" 0
```
**Disable Speaker (after playback — saves power & stops amp hiss):**
```sh
amixer -c 0 cset "name='SPK SPK On'" 0
```

**Enable Mic (`hw:0,9`):**
```sh
amixer -c 0 cset "name='ABOX UAIF0 width'" 16
amixer -c 0 cset "name='ABOX UAIF0 channel'" 2
amixer -c 0 cset "name='ABOX UAIF0 rate'" 48000
amixer -c 0 cset "name='ABOX SPUM ASRC1'" 'On'
amixer -c 0 cset "name='ABOX RECP PIFS0'" 1
amixer -c 0 cset "name='ABOX SIFM0'" 'WDMA'
amixer -c 0 cset "name='ABOX NSRC0'" 'UAIF0'
amixer -c 0 cset "name='Codec Enable'" 1
amixer -c 0 cset "name='DMIC Bias'" 1
amixer -c 0 cset "name='DMIC1 Switch'" 1
amixer -c 0 cset "name='DMIC1 DMIC1 On'" 1
amixer -c 0 cset "name='ADC Digital Mute'" 0
amixer -c 0 cset "name='ADC Left Gain'" 234
amixer -c 0 cset "name='ADC Right Gain'" 234
amixer -c 0 cset "name='DMIC1 Volume'" '3'
```
**Disable Mic (immediately after PTT release):**
```sh
amixer -c 0 cset "name='DMIC1 DMIC1 On'" 0
amixer -c 0 cset "name='DMIC1 Switch'" 0
```

---

## 2. Recommended Development Environment

| Machine | Phase 1 (One-Time Alpine Image + `netodin.py` Flash) | Phase 2 (Daily Rust App Dev + SSH Deploy) | Verdict |
|---|---|---|---|
| **Native Linux laptop (with Wi-Fi)** | Best: native `e2fsprogs` (`mke2fs -d`), native Wi-Fi AP join for `netodin.py`. | Best: native `cargo-zigbuild`, instant `ssh`/`scp`. | **#1 Overall** |
| **Apple Silicon macOS (M1–M4)** | Good: pack `ext4` images inside Docker/OrbStack (`linux/arm64`, **native speed, no QEMU**), then run `netodin.py` natively on macOS Wi-Fi. | Awesome: native `cargo-zigbuild`, plus native-speed `alpine` `arm64` Docker testing. | **#2 (Great for Phase 2)** |
| **Windows PC + WSL2** | Works: pack `ext4` images in WSL2, run `netodin.py` from Windows PowerShell (already verified working on this PC). | Good: native Windows Rust + `cargo-zigbuild` + OpenSSH. | **#3 (Solid fallback)** |

**Recommended workflow:** Move this entire `watch_mod/` directory (via Git or zip) to your **Linux laptop** or **Apple Silicon Mac**. Once Phase 2 (`netodin.py` flash) succeeds once, **you never need `netodin.py` again** unless you break `start.sh` — all app development is `cargo zigbuild` → `scp` → `rc-service orb-watch restart`.

---

## 3. Direct-Cloud AI Architecture & Auth

### Subscription vs. API Auth Reality
* Consumer plans (**Google One AI Pro**, **ChatGPT Plus**, **Claude Pro**) are strictly separated from developer APIs — consumer logins cannot be used as programmatic OAuth tokens for custom voice hardware.
* Instead, use sanctioned developer APIs that offer **generous free tiers** (or pennies/day pay-as-you-go):

### Primary Backend: Gemini Live API (Google AI Studio)
* **Auth:** API key from Google AI Studio (Free Tier works out of the box for personal PTT usage; attach Cloud Billing later if you want higher limits and zero training on prompts).
* **Protocol:** Single bidirectional WebSocket (`WSS`):
  ```
  wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key=<API_KEY>
  ```
* **Model:** Configure in `/etc/orb-watch.toml` (e.g., `models/gemini-3.8-live`, or `models/gemini-3.8-live-extended-thinking` when you want deeper reasoning).
* **Audio Math (Exact Integer Ratios — Zero Heavy Resampler Needed!):**
  * **Watch Mic → Gemini:** `arecord` produces **48 kHz stereo S16_LE** (mono on left channel) → take left channel, 3-sample average decimation → **16 kHz mono S16_LE** (`audio/pcm;rate=16000`), base64-chunked in ~100 ms frames over WebSocket.
  * **Gemini → Watch Speaker:** Gemini streams **24 kHz mono S16_LE** base64 chunks + output transcription text → 2:1 linear interpolation + duplicate to L/R stereo → **48 kHz stereo S16_LE** piped straight into `aplay -D hw:0,0`.
* **Session Lifecycle (Clean & Cheap):** Open WebSocket on PTT press (or keep a short idle window of ~30 s for follow-up questions, then close cleanly so you aren't paying idle session tokens!).

### Secondary / Pluggable Backend: Groq API Free Tier (No Credit Card)
* Implemented behind the same Rust `AiProvider` trait so switching is a 1-line config change:
  1. POST WAV audio to Groq `whisper-large-v3-turbo` (`/openai/v1/audio/transcriptions`).
  2. POST transcript + short system prompt ("Reply in 1–2 concise spoken sentences") to Groq Chat Completions.
  3. POST reply to TTS endpoint (Groq Orpheus TTS / OpenAI TTS) and play PCM via `aplay`.

---

## 4. Lean Rust Stack (`orb-watch`)

Target: **`aarch64-unknown-linux-musl`** → single **~4–7 MB static binary**, **~6–12 MB RAM**, **zero C library dependencies** (no OpenSSL, no `libasound` FFI!).

### Crate Selection (`Cargo.toml`)
```toml
[package]
name = "orb-watch"
version = "0.1.0"
edition = "2021"

[dependencies]
# Display & rendering (100% pure Rust)
memmap2 = "0.9"
libc = "0.2"
tiny-skia = "0.11"
fontdue = "0.9"            # Embed 1 clean TTF (e.g. Inter/JetBrainsMono) with include_bytes!

# Input (buttons, rotating bezel, touchscreen)
evdev = "0.12"

# Async runtime & pure-Rust TLS WebSocket / HTTP
tokio = { version = "1", features = ["rt-multi-thread", "macros", "time", "net", "process", "sync", "io-util"] }
tokio-tungstenite = { version = "0.26", features = ["rustls-tls-webpki-roots"] }
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls-webpki-roots", "json", "multipart"] }
futures-util = "0.3"
base64 = "0.22"

# Config, time, logging
serde = { version = "1", features = ["derive"] }
serde_json = "1"
toml = "0.8"
chrono = "0.4"
anyhow = "1"

[profile.release]
opt-level = "z"
lto = true
codegen-units = 1
strip = true
```

### Why Zero-C-FFI Audio (`arecord` / `aplay` Pipes) Is the Secret Weapon
* Alpine's `alsa-utils` package is ~200 KB and already linked against Alpine's native `libasound`.
* Spawning `amixer`, `arecord -D hw:0,9 -f S16_LE -r 48000 -c 2 -t raw`, and `aplay -D hw:0,0 -f S16_LE -r 48000 -c 2 -t raw` via `tokio::process::Command` gives Rust live PCM byte streams over stdin/stdout while letting you cross-compile from **Linux, macOS, or Windows** with **one command and zero C sysroot**:
  ```bash
  rustup target add aarch64-unknown-linux-musl
  cargo install cargo-zigbuild
  cargo zigbuild --target aarch64-unknown-linux-musl --release
  ```

### Module Structure (`orb-watch/`)
```text
orb-watch/
├── Cargo.toml
├── assets/
│   └── font.ttf                # Embedded via include_bytes!
└── src/
    ├── main.rs                 # Event loop + state machine + watchdog/power polling
    ├── config.rs               # /etc/orb-watch.toml loader
    ├── hw/
    │   ├── fb.rs               # /dev/fb0 mmap, 0°/90° rotation, FBIOPAN_DISPLAY, FBIOBLANK, brightness
    │   ├── input.rs            # evdev watcher (gpio_keys, s2mpw02-power-keys, tizen_detent, touch)
    │   ├── power.rs            # battery %, charging/dock state, haptics (/sys/class/timed_output/vibrator)
    │   └── audio.rs            # amixer routes + arecord/aplay streaming + 48k<->16k/24k integer resampler + RMS meter
    ├── ui/
    │   ├── mod.rs              # Screen router (MinimalistClock, AiOrb, Transcript, SystemRing)
    │   ├── clock.rs            # Pure-black OLED minimalist faces + dock pixel-shift anti-burn-in
    │   └── ai_orb.rs           # Live circular mic waveform, thinking spinner, speaking pulse + text card
    └── ai/
        ├── mod.rs              # AiProvider trait + audio/text events
        ├── gemini_live.rs      # Gemini Live WebSocket client (BidiGenerateContent)
        └── groq.rs             # Optional Groq Whisper + LLM + TTS fallback
```

### UX & State Machine Design
1. **Wrist Mode (Off Charger):**
   * Displays ultra-clean pure-black minimalist OLED watch face (time, date, subtle battery arc, tiny Wi-Fi dot).
   * After `wrist_sleep_secs` (default `10s`) of inactivity → `FB_BLANK_POWERDOWN` (black, near-zero display draw).
   * Any button press, bezel tick, or tap → `FB_BLANK_UNBLANK` + immediate redraw.
2. **Dock Mode (On Wireless Charger):**
   * Auto-detected via `ac/online` or `usb/online`.
   * Automatically applies **90° rotation** (`rot = 1`) so it reads upright on the Samsung dock.
   * Stays awake at dimmed brightness (`brightness = 28`), shifting clock coordinates by ±6 px every minute to prevent OLED burn-in, with a thin charging progress ring around the outer edge.
3. **Controls Everywhere:**
   * **Hold Top Button (`gpio_keys`):** Haptic tick (25 ms) → open mic + show glowing circular waveform reacting to live RMS amplitude → release → haptic tick (15 ms) → thinking ring → play AI voice reply out speaker + display text transcript.
   * **Short Press Bottom Button:** Toggle sleep/wake (wrist) or dim/bright (dock), or cancel active AI reply.
   * **Double Press Bottom Button:** Open last AI transcript / system info ring (Wi-Fi IP, battery, RAM, uptime).
   * **Rotating Bezel (`tizen_detent`):**
     * On clock screen → cycle watch faces (Analog Minimal, Big Digital, Date+Status) or adjust brightness when docked.
     * During/after AI reply → scroll transcript text or adjust speaker volume (software gain scaling on PCM before `aplay`).

---

## 5. Alpine Linux Boot & OS Layout

### Required Blobs Extracted Once from `release/R800-WearOS.zip`
You do **not** need Samsung's combination firmware or Wear OS images after extraction — only ~5 MB from `R800-WearOS.tar.md5`'s `user.img`:
* `r800dev/fw/` — Broadcom `bcmdhd` Wi-Fi firmware & NVRAM/CLM blobs
* `r800dev/charger/wpcd` — Static wireless charging keep-alive binary
* `r800dev/charger/r800charger` + `*.rgb` (optional: off-mode charging screen when powered off on charger)
* `r800dev/bin/busybox` — Static BusyBox invoked directly by [init.c](galaxy-watch-wearos/src/initramfs/init.c#L120-L122)
* `r800dev/splash.raw` — Optional 360×360 boot logo

### Boot Sequence (`p17` `/data/r800dev/start.sh`)
[init.c](galaxy-watch-wearos/src/initramfs/init.c) always mounts `p17` at `/data` and runs `/data/r800dev/bin/busybox sh /data/r800dev/start.sh`. Our stripped-down `start.sh` does:
1. **Off-mode charging check** (`charging-mode` in `/proc/cmdline`) → runs `r800charger` (optional, kept from upstream).
2. **Download (Wireless) check** (`bootmode=wireless-*` in `/proc/cmdline`) → runs the exact upstream `p7` chroot block from [start.sh#L39-L80](galaxy-watch-wearos/payload/start.sh#L39-L80) **verbatim** so `reboot wdownload` ALWAYS works!
3. **Start `wpcd` early:** `/data/r800dev/charger/wpcd loop 5 &`.
4. **Load factory Wi-Fi MAC:** Mount `p1` RO, read `/csa/.mac.info`, write to `/sys/module/bcmdhd/parameters/r800_mac`, unmount `p1`.
5. **Feed watchdog** (`echo pet > /proc/r800_deadman` every 10 s in background until Alpine confirms SSH + Wi-Fi are up; if boot fails before SSH comes up, the watch auto-reboots instead of hanging silently!).
6. **Keep `/dev/fb0` open across `switch_root`:**
   ```sh
   ( exec 9<>/dev/fb0; while :; do /data/r800dev/bin/busybox sleep 3600; done ) &
   ```
7. **Mount Alpine rootfs (`p18` `/dev/mmcblk0p18`) at `/newroot`:**
   * Bind-mount `/data/r800dev` to `/newroot/opt/r800dev` (gives Alpine access to `fw/`, `wpcd`, `wpa.conf`).
   * Ensure `/newroot/vendor/data/r800dev/fw` resolves to `/opt/r800dev/fw` for `bcmdhd`.
   * Unmount `/proc` and `/sys`, mount `devtmpfs` at `/newroot/dev`, and run:
     ```sh
     exec /data/r800dev/bin/busybox switch_root /newroot /sbin/alpine-init
     ```
8. **Alpine Init (`/sbin/alpine-init` — simple OpenRC or lean shell init):**
   * Mounts `/proc`, `/sys`, `/dev/pts`, `/run`, `/tmp`.
   * Sets hostname `r800`, brings up `lo` and `wlan0`, launches `wpa_supplicant` (`/etc/wpa_supplicant/wpa_supplicant.conf`) + `udhcpc` (or `dhcpcd`).
   * Starts **Dropbear SSH** (or OpenSSH) with your SSH public key in `/root/.ssh/authorized_keys` (passwordless key auth, zero typing on watch!).
   * Syncs time via `ntpd -n -q -p pool.ntp.org` (critical for TLS certificates & clock!).
   * Disables/hands off `/proc/r800_deadman` once `wlan0` has an IP and SSH is listening.
   * Sets `/sys/module/decon/parameters/r800_keep_panel_on` to `0` and starts `/usr/local/bin/orb-watch` under a lightweight respawn loop.

### Alpine Packages to Pre-Install in `rootfs.img`
From `alpine-minirootfs-3.21.x-aarch64.tar.gz` (or latest 3.2x):
* `alpine-base`, `busybox-openrc` (optional)
* `wpa_supplicant`, `iw`, `iproute2`, `ca-certificates`
* `dropbear` (or `openssh`), `chrony` (or BusyBox `ntpd`)
* `alsa-utils` (`amixer`, `arecord`, `aplay`)
* `tzdata` (for local timezone in minimalist clock)
* `htop`, `curl` (handy for debugging over SSH)
* Plus a tiny static `reboot-wdownload` C/Rust helper calling `syscall(SYS_reboot, LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2, LINUX_REBOOT_CMD_RESTART2, "wdownload")` so you can enter Download Wireless over SSH anytime!

---

## 6. Step-by-Step Implementation Phases

### Phase 0 — Prepare Host & Extract Required Blobs
- [ ] Copy `watch_mod/` (including `galaxy-watch-wearos/` and `release/R800-WearOS.zip`) to your chosen dev machine (Linux laptop or Apple Silicon Mac).
- [ ] Verify `R800-WearOS.zip` integrity (`sha256sum`: `0c081e7ee9935d130b9d4ec0e30a5d6bcc6bb2c49de7851bc270eacead10f7b8`) and unzip `R800-WearOS.tar.md5`.
- [ ] Extract `user.img` from `R800-WearOS.tar.md5` and pull out the ~5 MB of hardware blobs (`r800dev/fw/`, `r800dev/charger/`, `r800dev/bin/busybox`, `r800dev/splash.raw`) into `alpine-builder/blobs/`.
- [ ] Keep `R800-WearOS.tar.md5` archived offline as your known-good Wear OS recovery image.

### Phase 1 — Build Minimal Bootable Alpine Image (`p17` + `p18`)
- [ ] Create `alpine-builder/build-images.sh` (runs natively on Linux, or inside `docker run --rm --platform linux/arm64 alpine:latest` on Apple Silicon macOS):
  1. Download `alpine-minirootfs-*-aarch64.tar.gz` and unpack into a staging dir.
  2. Install packages via `apk --root ...` (or chroot inside `linux/arm64` container): `wpa_supplicant`, `iw`, `dropbear`, `alsa-utils`, `ca-certificates`, `tzdata`, `curl`.
  3. Inject your Wi-Fi credentials (`/etc/wpa_supplicant/wpa_supplicant.conf`), your SSH public key (`/root/.ssh/authorized_keys`), timezone, `/sbin/alpine-init`, and `reboot-wdownload`.
  4. Pack `rootfs.img` (~256 MB ext4 labelled `r800alpine` with `mke2fs -t ext4 -b 4096 -L r800alpine -O ^metadata_csum,^64bit,^orphan_file -d rootfs_dir`, grown online to full 1.4 GB `p18` on first boot via `resize2fs /dev/mmcblk0p18` — or pre-sized to 512 MB).
  5. Pack `user.img` (ext4 containing only `r800dev/` with our lean `start.sh`, `fw/`, `charger/`, `bin/busybox`, `splash.raw`).
  6. Bundle **only `user.img` and `rootfs.img`** into `r800-alpine-base.tar.md5` (ustar format + MD5 trailer, matching [mkrelease.sh#L76-L80](galaxy-watch-wearos/build/mkrelease.sh#L76-L80)).

### Phase 2 — One-Time Flash & Hardware Smoke Test over SSH
- [ ] Charge watch >50%. Reboot into **Download (Wireless)** (`adb reboot wdownload` from Wear OS, or hold bottom button → Select REBOOT MODE → Download Wireless → double-press bottom button for AP mode `SM-R800-xxxx`).
- [ ] Join `SM-R800-xxxx` Wi-Fi AP from host and flash:
  ```bash
  python3 galaxy-watch-wearos/installer/netodin.py --ap r800-alpine-base.tar.md5
  ```
- [ ] Watch reboots → joins your home Wi-Fi → find IP on your router (or mDNS) and `ssh root@<watch-ip>`.
- [ ] **Hardware smoke-test checklist over SSH:**
  - [ ] `free -m` & `df -h` (confirm ~25–35 MB RAM used, `p18` mounted RW).
  - [ ] `date` (NTP synced — required for TLS).
  - [ ] `cat /sys/class/power_supply/battery/capacity` and dock `ac/online` / `usb/online`.
  - [ ] `echo 40 > /sys/class/timed_output/vibrator/enable` (confirm haptic buzz).
  - [ ] `evtest` or `hexdump` on `gpio_keys`, `s2mpw02-power-keys`, `tizen_detent`, `sec_touchscreen`.
  - [ ] Run ALSA mixer enable commands → test `arecord -D hw:0,9 -f S16_LE -r 48000 -c 2 -d 3 /tmp/test.wav` → `aplay -D hw:0,0 /tmp/test.wav` (verify mic gain & speaker clarity, then disable both mixer switches).
  - [ ] Confirm `wpcd` is running and watch charges >5 min on wireless puck without red LED.

### Phase 3 — Rust Display, Input & Minimalist Hybrid Clock (`orb-watch` v0.1)
- [ ] Initialize `orb-watch/` Cargo workspace and verify cross-compile:
  ```bash
  cargo zigbuild --target aarch64-unknown-linux-musl --release
  ```
- [ ] Implement `hw/fb.rs`: mmap `/dev/fb0`, software 0°/90° pixel rotation, `FBIOPAN_DISPLAY`, `FBIOBLANK`, brightness control.
- [ ] Implement `hw/input.rs` + `hw/power.rs`: async evdev readers for Top/Bottom buttons, rotating bezel, touchscreen + 2 s polling for battery/dock state + haptics helper.
- [ ] Implement `ui/clock.rs`:
  * Pure-black minimalist digital & analog clock faces rendered with `tiny-skia` + `fontdue`.
  * Wrist auto-sleep (`FB_BLANK_POWERDOWN` after 10 s) + instant wake.
  * Dock auto-rotate (90°), dimmed ambient mode, subtle charging arc, and 1-minute ±6 px anti-burn-in shift.
  * Bezel cycles faces/brightness.
- [ ] Deploy via 1-line script (`./deploy.sh <watch-ip>` = `cargo zigbuild` / OrbStack `rust:alpine` + SSH stream + remote restart).

### Phase 4 — Push-to-Talk Audio & Gemini Live AI (`orb-watch` v0.2)
- [ ] Implement `hw/audio.rs`:
  * Turn on/off ALSA mic & speaker mixer paths cleanly via `amixer`.
  * Capture 48 kHz stereo PCM from `arecord` → compute live RMS level (0.0–1.0) → 3:1 integer downsample to 16 kHz mono PCM.
  * Accept 24 kHz mono PCM → 2:1 integer upsample + volume scaling → stereo 48 kHz PCM into `aplay`.
- [ ] Implement `ai/gemini_live.rs`:
  * Load API key, model, voice, and concise watch system prompt from `/etc/orb-watch.toml`.
  * Connect `WSS` via `tokio-tungstenite` (`rustls`), send `setup` message (`responseModalities: ["AUDIO"]`, `outputAudioTranscription: {}`).
  * Stream 100 ms base64 `audio/pcm;rate=16000` chunks while Top button is held; send end-of-turn on release.
  * Stream incoming `audio/pcm;rate=24000` chunks directly to `hw/audio.rs` playback while updating the on-screen transcript buffer.
- [ ] Implement `ui/ai_orb.rs`:
  * **Listening:** Dynamic circular waveform ring pulsing with mic RMS + subtle haptic tick on press/release.
  * **Thinking:** Smooth 60 fps orbiting arc.
  * **Speaking:** Soft glowing ring + word-wrapped transcript scrollable via rotating bezel.
- [ ] Add optional `ai/groq.rs` fallback provider behind the same `AiProvider` trait.

### Phase 5 — Polish & Resilience
- [ ] Add multi-network `wpa_supplicant.conf` support (home Wi-Fi + phone hotspot).
- [ ] Add battery-friendly Wi-Fi power save (`iw dev wlan0 set power_save on`) when in wrist mode and off when docked/active.
- [ ] Add clean crash-respawn + error banner on screen (e.g., "No Wi-Fi" / "API timeout") so it never freezes silently.
- [ ] Optional: keep rootfs read-only + `overlayfs` (with `/etc/orb-watch.toml` on writable `p17`) so sudden battery drain never corrupts `ext4`.
  * **Decision:** replaced by a graceful low-battery shutdown in `orb-watch` (`hw/power.rs`). The rootfs is already `rw,noatime` with logs on tmpfs, so ext4 journaling covers abrupt power loss, while a read-only overlay would complicate every deploy and `apk add`. Tiers (off charger, 2 consecutive readings): ≤10% banner + haptic, ≤7% Push-to-Talk refused, ≤4% or <3.45 V → 3 s "SHUTTING DOWN" (dock to cancel) → `sync` → remount `/` read-only (sysrq fallback) → power off.

---

## 7. Safety & Recovery Reference

* **Never flash `cm.bin`** and **never touch `p1` (`csa`)** or **`p12` (`dzImage-recovery`)**.
* **If Alpine fails to boot or Wi-Fi breaks:**
  1. Hold the **bottom button ~10 s** until *Select REBOOT MODE* appears.
  2. Short-press to **Download (Wireless)**, long-press to select, double-press to enter AP mode (`SM-R800-xxxx`).
  3. Either flash a fixed `r800-alpine-base.tar.md5` (takes ~15 s) OR reflash the archived `release/R800-WearOS.tar.md5` to restore Wear OS completely.
* **Entering Download Wireless over SSH:** run `reboot-wdownload` (no button choreography needed).
