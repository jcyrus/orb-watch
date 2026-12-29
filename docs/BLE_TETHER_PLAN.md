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
4. Update both watch binaries before making a new pairing. Install `orb-watch` first so it can show the passcode requested by the new `orb-ble-tether`.
5. Keep the watch awake, tap **Find a watch** in OrbBridge, select the nearby device and enter the six digits displayed on the watch. Only pair with a watch you recognize.
6. If an existing pairing can tether but shows a passcode warning, forget the watch in OrbBridge and in iPhone Bluetooth settings. Choose **Settings → Bluetooth Pair → Re-pair iPhone** on the watch, then pair again. Clearing the watch bond also disconnects a previously paired phone. Sync any pending cards before changing a working pairing.

### Companion features

- **Share** loads the active deck after a verified connection. Edit up to 32 web, phone or email cards. Selecting a card changes the local preview. Tap **Sync changes to watch** to commit. To pick up a bezel change, refresh. If the watch changed during editing, either reload its deck or explicitly replace it with the iPhone version. The watch keeps its NFC UID.
- **Battery** stores up to 30 days of readings locally per watch. Samples come from the existing 20-second keepalive, saved on changes or about every five minutes. Disconnected periods have no backfill. A legacy tether cannot distinguish charging from discharge and can report 100% for a sensor read failure. Update the tether before interpreting trends. Alerts require notification permission and a live reading.
- **Settings → AI Services** stores Gemini keys in the device-only iPhone Keychain. A feature override takes priority over the shared key. Without a phone key, the relay can still use the original watch configuration. The model-access test contacts Gemini without audio. It does not validate each model or voice.
- **Copy keys to watch** replaces the standalone Gemini overrides in `/etc/orb-watch/companion-keys.json` (mode 0600, unencrypted at rest). This is optional. Remove the copies before handing off a watch. Removing a copy restores the original watch configuration. Forgetting a watch, changing a phone key or removing a copy does not revoke the provider key. The BLE relay continues to accept legacy watch-supplied keys. The separate Groq assistant configuration is unaffected.
- **Offline Languages** describes future work. Voice translation still requires internet access.

### Settings protocol v1

OrbBridge appends ASCII `ORB1` to the 9-byte PING. An updated tether returns the usual PONG plus three bytes for version (1), charging (0 off, 1 charging or full, 2 unknown), and bonded authenticated encryption (0 or 1). An unknown battery level is 255. The phone also requires a successful encrypted PSM read and a matching saved peripheral. Older tethers return the short PONG, so OrbBridge sends them no settings commands.

Settings requests (0x22) and replies (0x23) use the stream ID as request ID. Each payload starts with the zero-based fragment number and a final flag, followed by up to 900 bytes of UTF-8 JSON. Reassembly is bounded to 64 KiB per request. The phone waits up to 12 seconds for confirmation. Operations are `get`, `set` (base plus replacement deck), `copy` (effective feature keys) and `remove`. Responses exclude credentials. Deck writes compare the last read deck under an exclusive directory lock before atomic replacement. The tether signals changes and pairing codes over a private local datagram socket at `/run/orb-watch/companion.sock`. When NFC is open the watch refreshes its deck on a change notification. Otherwise it reads the deck on the next open. Battery telemetry reads the sensor on a PING without a separate battery polling loop.

### Remote watch settings

Open **Watch → Watch settings** or **Settings → Watch settings** after updating both watch binaries and pairing with a passcode. The first update must still be enabled on the watch. The management path uses the existing authenticated Bluetooth link even if Wi-Fi is off. Docking keeps the radios awake when enabled. A disconnected watch cannot be awakened by the phone.

- Open the screen or pull to refresh to request a snapshot. Cached values are read-only after disconnect. Scanning is explicit. Network passwords go only to the watch for joining, never into the settings snapshot or the iPhone cache.
- Use **Ready for Update** on a trusted network. Wait for the watch to report its Wi-Fi association, IPv4 address and SSH service, then tap the IP to copy. This indicates local service status, not a connectivity test from the deployment computer. Status refreshes every six seconds while the page is visible in update mode. Stop it manually after SSH disconnects or let it time out.
- Power Saver shuts off Bluetooth along with other radios. Power Saver, turning Bluetooth off, clearing the bond and power-off require confirmation and can require physical access to recover. The reply acknowledges acceptance before disconnection. Network changes and disconnecting actions are blocked while updating or during an active SSH session.

Byte 12 of the extended PONG advertises remote support (1). Missing capability keeps remote controls unavailable. The settings request uses `op=remote` and a named action. The authenticated tether passes it through the local companion socket. Wi-Fi operations run off the UI loop and use the existing watch supplicant. Remote requests allow 40 seconds for a response. Replies contain only the settings snapshot and optional network list, an error, or a disconnect acknowledgement.

### Companion hardware checks

1. Confirm the watch displays a passcode and that an earlier unauthenticated bond cannot edit settings. Reconnect with the iPhone locked.
2. Sync several long links, verify an NFC read and turn the bezel during a pending edit. Confirm the conflict prompt. Disconnect mid-transfer, then reconnect and refresh.
3. Verify charging transitions, battery history gaps, low-battery notifications and history clearing.
4. Test Assistant, Translate Voice and Translate Text over BLE with no configured watch key. Copy keys deliberately, test standalone Wi-Fi, then remove the copies and verify fallback. Check that diagnostics contain no keys.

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
