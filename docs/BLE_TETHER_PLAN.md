# SM-R800 BLE iPhone Tethering (`orb-ble-tether` + `OrbBridge`)

Always-on, low-power Bluetooth Low Energy (BLE 4.2) tethering between the **Samsung Galaxy Watch SM-R800** (Alpine Linux `aarch64`) and an **iPhone** running the **OrbBridge** companion app — providing transparent Linux internet access (`tun0`) without Wi-Fi and without rebuilding or reflashing the Linux 4.19 kernel.

---

## Architecture (Phase 1)

* **Zero-kernel-flash userspace BLE stack:** The SM-R800 kernel disables `CONFIG_BT` while enabling `CONFIG_TUN=y` and `CONFIG_RFKILL=y` (`r800-bt-power`). `orb-ble-tether` runs in userspace, power-cycles `/sys/class/rfkill/rfkill*` (`bcm43012`), uploads `BCM43012B0_002.001.021.0153.0156.hcd` over `/dev/ttySAC5` at 115200 baud, switches UART5 to **3,000,000 baud** (`CRTSCTS`), programs the factory `BD_ADDR` from `/run/bt_addr` (read-only from `p1`), and runs `trouble-host` (BLE 4.2 Peripheral + LESC Bonding + GATT + L2CAP CoC).
* **Userspace TCP/UDP over L2CAP CoC (`CBL2CAPChannel`):**
  * `tun0` (`10.42.0.2/24`, MTU `1280`): uses `metric 500` backup while Wi-Fi is `COMPLETED` so `wlan0` (`metric 310`) is preferred, and automatically promotes to `metric 50` (plus `/etc/resolv.conf` `/32` nameserver routes) within ~1 s when Wi-Fi disconnects.
  * `smoltcp` (`any_ip = true`) terminates local TCP connections and forwards multiplexed stream frames (`TCP_OPEN`, `TCP_DATA`, `TCP_WINDOW`, `TCP_FIN`, `TCP_RST`, `UDP_SEND`/`UDP_RECV`, `DNS_QUERY`/`DNS_RESP`, `PING`/`PONG`) over L2CAP CoC SPSM `0x0081`.
  * **Transparent DNS:** `orb-ble-tether` intercepts all UDP port `53` traffic on `tun0` regardless of destination IP (so stale LAN router entries in `/etc/resolv.conf` still resolve over cellular via `OrbBridge` -> `1.1.1.1:53` / `8.8.8.8:53`).
* **iOS Background Persistence (`OrbBridge`):**
  * Uses `UIBackgroundModes: ["bluetooth-central"]`, `CBCentralManagerOptionRestoreIdentifierKey`, and a never-expiring pending `centralManager.connect(peripheral)` so iOS auto-reconnects across watch reboots and out-of-range events.
  * When outbound or active L2CAP traffic occurs (including while `CBL2CAPChannel` stays open during iOS background suspension), the watch proactively sends GATT Notifications (`0x01`) on `Control/Wake` (`6E400003-...`), waking `OrbBridge` to drain or re-open L2CAP CoC `0x0081`.
  * Dynamic connection intervals: `15–30 ms` during active traffic, scaling back to `180–240 ms` (`latency = 4`) after 15 s idle.
* **Wi-Fi Scan Pause When Away:** When BLE-tethered on the wrist (`!docked`) with `wlan0` down for >= 60 s, `orb-ble-tether` sends `DISABLE_NETWORK all` (without saving config) to pause `wpa_supplicant` background scanning. Opening **Settings -> Wi-Fi -> Find networks** still scans on demand, and docking or losing BLE auto-resumes Wi-Fi (`ENABLE_NETWORK all` + `REASSOCIATE`).

### GATT & Protocol Constants

| Item | Value |
|---|---|
| Peripheral Name | `orb-watch` |
| Service UUID | `6E400001-5B9C-4F18-9A12-0FB7A1C30000` |
| `PSM` Characteristic (Read, Encrypted) | `6E400002-5B9C-4F18-9A12-0FB7A1C30000` -> `[0x81, 0x00]` |
| `Control/Wake` Characteristic (Notify + WriteNoRsp, Encrypted) | `6E400003-5B9C-4F18-9A12-0FB7A1C30000` (`0x01` = wake) |
| `TimeSync` Characteristic (Write, Encrypted) | `6E400004-5B9C-4F18-9A12-0FB7A1C30000` (`[u64 epoch_ms LE, i32 tz_sec LE]`) |
| L2CAP CoC SPSM | `0x0081` (MTU 1024, MPS 247) |

---

## Deploying to Watch & iPhone

### 1. Watch Deployment (via Wi-Fi SSH, No Reflash Required)

If your watch already runs Alpine from an earlier build, copy the updated `/sbin/alpine-init` in addition to deploying both Rust binaries:

```sh
# 1. Deploy ble-tether daemon (/usr/local/bin/orb-ble-tether)
./ble-tether/deploy.sh <watch-ip>

# 2. Deploy updated orb-watch UI/power binary (/usr/local/bin/orb-watch)
./orb-watch/deploy.sh <watch-ip>

# 3. Install updated /sbin/alpine-init (adds /run/bt_addr RO read + orb-ble-tether supervisor)
ssh root@<watch-ip> 'cat > /sbin/alpine-init.new && chmod 755 /sbin/alpine-init.new && mv /sbin/alpine-init.new /sbin/alpine-init && reboot' \
  < alpine-builder/overlay/rootfs/sbin/alpine-init
```

### 2. iPhone Companion App (`OrbBridge`)

1. Generate `ios-bridge/OrbBridge.xcodeproj` with `xcodegen generate --spec ios-bridge/project.yml` (`brew install xcodegen`), then open it in Xcode.
2. Select target **OrbBridge -> Signing & Capabilities**, choose your Apple Developer Team (and customize the Bundle Identifier if needed), and confirm **Background Modes -> Uses Bluetooth LE accessories** is checked.
3. Build & run onto your iPhone over USB/Wi-Fi.
4. Tap **Pair orb-watch** in `OrbBridge` and accept the iOS Bluetooth pairing prompt.

---

## Hardware Verification Checklist (Phases A–D)

1. **Phase A — BCM43012 Hardware Bring-up:**
   * `ssh root@<watch-ip> "dmesg | grep r800-bt"` confirms rfkill power-on.
   * `ssh root@<watch-ip> "cat /tmp/orb-ble-tether.log"` confirms 88 KB HCD upload, `HCI_Reset`, `3000000` baud switch, and factory `BD_ADDR`.
2. **Phase B — iOS L2CAP CoC & Background Wake:**
   * Pair in `OrbBridge`, lock the iPhone screen for 10+ minutes, reboot the watch, and confirm `OrbBridge` reconnects automatically and `TimeSync` updates the watch clock.
   * Measure sustained foreground vs locked-screen L2CAP throughput before designing Phase 2.
3. **Phase C — Transparent `tun0` Internet & Failover:**
   * Verify `ip route` shows `wlan0` (`metric 310`) preferred over `tun0` (`via 10.42.0.1 dev tun0 metric 500`) while on Wi-Fi.
   * Run `wpa_cli -i wlan0 disconnect` in a timed recovery subshell (before `wpa_cli -i wlan0 reconnect`) and verify `orb-ble-tether` promotes `tun0` to `metric 50` and `curl -sS https://api.ipify.org` succeeds over iPhone BLE.
4. **Phase D — `orb-watch` Field Test:**
   * Walk away from Wi-Fi with iPhone locked in pocket -> digital clock dot turns sky-blue, Quick settings shows `Bluetooth · Tethered`.
   * Test **Translate (`TEXT` mode)** and **Assistant (`VOICE` mode)** over BLE, and monitor 60 s Wi-Fi scan pause (`wpa_cli status`) + overnight wrist battery drain.

---

## Phase 2 — Compressed Gemini Live & REST AI Relay (`0x30..=0x36`)

### Why Phase 2 Was Needed

The SM-R800's **BCM43012** supports **BLE 4.2 (1M PHY + DLE 251 bytes)** without BLE 5.0 2M PHY. Practical iOS `CBL2CAPChannel` throughput is:
* **Foreground (`15 ms` CI):** ~35–55 KB/s (~280–440 kbps)
* **Background / locked iPhone (`30 ms` CI):** ~20–35 KB/s (~160–280 kbps)

By contrast, `orb-watch`'s direct Gemini Live WebSocket (`gemini_live.rs`) sends base64-encoded 16 kHz PCM upstream (**~45 KB/s**) and receives base64-encoded 24 kHz PCM downstream (**~68 KB/s**), which outruns BLE 4.2 and starves `aplay` on the watch speaker.

### Implemented Architecture

1. **4-bit Intel/DVI IMA-ADPCM Codec (`adpcm.rs` + `ImaAdpcm.swift`):**
   * Compresses 16 kHz PCM upstream to **8 KB/s** and 24 kHz PCM downstream to **12 KB/s** (~5.6×–8.5× reduction including Base64/TLS elimination).
   * Self-contained block framing (`[i16 sample0 LE, u8 step_index, u8 flags, packed nibbles...]`) keeps the decoder resilient and bit-exact between Rust and Swift.
2. **Local AI Relay Socket (`/run/orb-ble/ai.sock`) & `OrbBridge` `AiRelay`:**
   * `orb-ble-tether` exposes `/run/orb-ble/ai.sock`, prioritizes AI mux frames (`0x30 AI_WARM`, `0x31 AI_START`, `0x32 AI_AUDIO_UP`, `0x33 AI_AUDIO_UP_END`, `0x34 AI_AUDIO_DOWN`, `0x35 AI_TRANSCRIPT`, `0x36 AI_END`) over bulk TCP/UDP, and packs queued frames into `<= 980 B` L2CAP SDUs.
   * `OrbBridge` (`AiRelay.swift`) terminates the Gemini Live `URLSessionWebSocketTask` and Gemini Flash REST `generateContent` requests directly over iPhone cellular/Wi-Fi, handles Base64/JSON natively, and streams ADPCM + UTF-8 transcript deltas back with a `20 s` idle watchdog.
3. **BLE Link Hardening & Pre-Send / Pre-Receive Prep:**
   * `orb-ble-tether` re-applies BLE 4.2 Data Length Extension (`251 octets / 2120 us`) *after* `trouble-host`'s `HCI_Reset`, widens L2CAP credits (`initial_credits = 24`, `Every(2)`), extends idle CI hold to `45 s`, and suppresses redundant GATT wake notifications during active RX.
   * `orb-watch` sends `AiWarm` as soon as Translate/Assistant opens or PTT starts, captures mic audio into an unbounded turn buffer (30 s cap) so speech during cold setup is never dropped, pre-arms `audio-ctl.sh spk-on` + `aplay` during `Thinking`/`Translating`, and runs `SpeakerPlayer` on a background Tokio task with transport-aware pre-buffering (`150 ms` on Wi-Fi, `350 ms` on BLE AI Relay, and collect-then-play fallback over raw `tun0`).
4. **Fallback:** Phase 1 `tun0` remains active for all general Linux networking (`ntpd`, `curl`, `ssh`) and as fallback when `/run/orb-ble/ai.sock` is unavailable.
