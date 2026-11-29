# Wear OS on Galaxy Watch SM-R800: Implementation Plan

Source project: https://github.com/Depth118/galaxy-watch-wearos (release v1.0, 20 Nov 2026)
Target: Samsung Galaxy Watch 46 mm Bluetooth, **SM-R800** (Exynos 9110)
Status: Completed (dev-mode Wear OS flashed 2026-11-29; archived for reference).

---

## Review summary

**What it is:** Wear OS 3.5 (Android 11, from Pixel Watch build RWDC.230905.003) on a custom Linux 4.19 kernel. It replaces Tizen. Samsung's bootloader stays, but the installer rewrites it using the **COMBINATION-FT40_R800XXU1ARI2** (factory/combination) bootloader and partitions.

**How it installs:** The watch has no USB data port, so the installer flashes over Wi-Fi with `installer/netodin.py`. That script is a fork of prakashdivyy/py-netodin. The watch goes into *Download (Wireless)* mode and opens an open AP. The PC joins that AP and pushes `R800-WearOS.tar.md5` (2.3 GB).

**What the author says works:** display, touch, buttons, bezel, AOD, Wi-Fi and BT (factory MACs), phone pairing, Play Store, Gemini, speaker and mic, HR, steps, IMU, barometer, light sensor, GPS, wireless charging, and OTA reflash over Wi-Fi. Deep sleep works only partially.

**Red flags:**
| # | Concern | Impact |
|---|---|---|
| 1 | One author, one test watch, 2 commits, repo about 9 days old | Not validated on other devices |
| 2 | **Retail bootloader is untested** (README; issue #9, a stock watch on R800XXU1GUJ3) | A normal retail watch may hit a bootloader mismatch or downgrade |
| 3 | Writes the combination (factory) bootloader | Possible anti-rollback or binary-version conflict with newer stock firmware; going back to Tizen may need a matching version |
| 4 | Recovery is only "flash stock firmware with Odin", with no steps or file | **Biggest risk:** no tested way back |
| 5 | Issue #12: BT dropouts, then controller startup timeouts | Phone link may be unreliable |
| 6 | Issue #3: cpuidle / deep sleep | Battery life likely poor |
| 7 | LTE and battery life are not covered | Expect a short battery life |
| 8 | The flash AP has no password; the dev build has an unauthenticated root telnet shell | Flash somewhere private and never run a DEV build on untrusted networks |
| 9 | "Never flash cm.bin" is not explained | Follow it strictly |
| 10 | Redistributes Google and Samsung images | Licensing is grey; personal use only |

**Verdict:** It looks feasible, but this is a one-way trip until we have proved we can restore Tizen. The plan below puts that proof first.

---

## Decision (2026-11-29)
Spare watch, used for experimenting, so we go ahead with the Wear OS port, subject to the Phase 0 and Phase 1 gates.
**Phone constraint:** the owner uses an iPhone. Wear OS 3.x cannot pair with iOS, so first-time setup needs a borrowed or cheap Android phone. After setup the watch runs standalone on Wi-Fi only.

## Findings, 2026-11-29 (from repo issues #2 and #9; unverified)
- The Download screen on this watch shows no version text. Samsung's firmware server and the samfw and sammobile sites block automated lookups (403).
- The author says "The R800 is fused at U1" and that the ARI2 combination "went on fine over a GWE2 retail watch". Issue #9 reports a retail watch on R800XXU1GUJ3, which is also revision 1. **A revision above 1 looks unlikely**, but our watch is not confirmed.
- **Critical (#2):** Download (Wireless) runs from the boot kernel. On an R815U, flashing a custom boot kernel while the *retail* bootloader was still in place gave "Secure block: Fail (boot)", and Wireless Download stopped working. The SM-R800 has no USB data, so that state would be very hard to recover.
  -> Before flashing, check that `sboot.bin` (the combination bootloader) comes **first** in the tar, before any boot or kernel image. Never flash a partial package that contains only the kernel.
- A mismatched `cm.bin` gives "SECURE CHECK FAIL: CM" and the watch will not boot. The release supposedly leaves it out. Verify the tar's entries.

## Phase 0: Inventory and gating (no writes to the watch)
- [ ] Confirm the model is **SM-R800** (Settings > About watch). Not R805/R810/R815.
- [ ] Record the current **firmware/build number** (e.g. `R800XXU1GUJ3`) and the **bootloader binary revision**: the digit in position 5 from the end of the build string.
- [ ] Compare with the combination firmware (`...U1ARI2`, binary rev **1**). If the watch's binary rev is greater than 1, **stop**: the combination bootloader is a downgrade and may be refused or brick the watch. Ask on issue #9 or the author first.
- [ ] Read the four open issues and four open PRs in full (#2, #3, #9, #12), especially any retail-bootloader reports.
- [ ] Note the Wi-Fi and BT MAC addresses and the serial number (About watch) as a reference for checking factory data later.
- [ ] Pick a go/no-go: proceed only if the restore path (Phase 1) can be shown to work.

## Phase 1: Recovery path (must be ready before flashing)
- [ ] Get the **stock Tizen firmware** for SM-R800 that matches the current build and CSC region (e.g. via SamFirm/Frija/Bifrost-style tools or SamMobile). Verify the checksums.
- [ ] Get a standalone copy of **netodin** (upstream prakashdivyy/py-netodin) as an independent restore tool.
- [ ] Check how stock firmware is packaged: AP/BL/CSC `.tar.md5` files. We may have to merge them into one tar, because netodin pushes a single tar.
- [ ] Write down the exact restore commands in `RESTORE.md` and keep the files offline on this PC.
- [x] 2026-11-29: the `netodin.py --reboot-only` probe passed (watch at 192.168.49.1, handshake LOKE, protocol v3, rebooted, nothing written). The wireless Odin channel works from this Windows PC.
  To enter the menu: hold the bottom button until "Rebooting...", release, then keep tapping through the first logo.
- [ ] Optional, lower risk: do a **dry run** that reflashes the *same stock* firmware over netodin. This proves the wireless flash path works on this watch before any Wear OS bits touch it.

## Phase 2: Environment setup (PC)
- [ ] Install Python 3, plus Git and `gh` (`gh` is not installed now) or just clone with git.
- [ ] Clone the repo into `galaxy-watch-wearos`.
- [ ] Review `installer/netodin.py` and `installer/nzit.py` line by line before running them.
- [x] 2026-11-29: release verified in `release\`. The zip SHA-256 matches, the inner MD5 trailer passes, and the tar holds 12 files with **`sboot.bin` first** (its version string is R800XXU1ARI2, so bootloader revision 1). There is no `cm.bin`, no `.pit`, and no efs or factory-data partition.
- [x] Download `R800-WearOS.zip` from Releases and check its SHA-256:
  `0c081e7ee9935d130b9d4ec0e30a5d6bcc6bb2c49de7851bc270eacead10f7b8`
  (`Get-FileHash R800-WearOS.zip -Algorithm SHA256`)
- [ ] Unzip to get `R800-WearOS.tar.md5`. List the tar's entries and confirm there is **no `cm.bin`**.
- [ ] Make sure the PC can join Wi-Fi without the internet (it loses internet while connected to the watch). Turn off VPNs and firewall rules that block the local subnet.

## Phase 2b: Developer-mode package (built 2026-11-29)
No Android phone is available (iPhone only), so we use the port's developer mode instead of pairing.
- `devbuild\R800-WearOS-dev.tar.md5` (md5 4916127235c5cc3854c0c5427c7982ce). It differs from the release **only in user.img**; the other 11 partitions are byte-identical and in the same order.
- Changes in user.img (/r800dev): `android/DEV` was added, plus `wpa.conf` and `wifi.pass` (both 0600). The SSID line in `android-helper.sh` was fixed: the shipped sed replacement was a 0x01 byte instead of `\1`, so the SSID was never read. e2fsck is clean.
- Built with `tools/wearos-dev/mkdev_userimg.sh` (WSL, debugfs) and `tools/wearos-dev/repack.py`.
- Result: setup is skipped, Wi-Fi joins the home network, and there is an **unauthenticated root telnet on port 23** (trusted LAN only). Play Store and Google sign-in are probably unavailable.
- To return to normal user mode later, reflash the stock release `release\R800-WearOS.tar.md5`.

## Phase 3: Flash
1. Charge the watch above 50 %, ideally to 100 %. Do this in a private location.
2. Hold the bottom button about 10 s until *Select REBOOT MODE* appears, then choose **Download (Wireless)**.
3. Double-press the bottom button to switch from WPS to **AP mode**. The watch broadcasts `SM-R800-xxxx`.
4. Join that network from the PC, then run:
   `python installer/netodin.py --ap R800-WearOS.tar.md5`
5. If it errors **after** the bootloader step, enter Download Wireless again and run the same command again (as documented).
6. First boot takes 1 to 2 minutes. Pair with the Wear OS app on the phone.

## Phase 4: Validation checklist
| Area | Test | Result |
|---|---|---|
| Boot | Cold boot, reboot, and wdownload reboot | |
| Factory data | Wi-Fi and BT MACs and serial match Phase 0 | |
| Pairing | Wear OS app pairing, notifications, internet over phone | |
| BT stability | 24 h soak; check for issue #12 dropouts | |
| Battery | Overnight idle drain %/h; deep sleep (issue #3) | |
| Sensors | HR, steps, baro, light, GPS fix | |
| Input | Bezel, both buttons, touch, AOD | |
| Audio | Speaker, mic, "Hey Google" | |
| Charging | Samsung wireless charger | |
| Update path | `reboot wdownload`, then reflash the same image | |

## Phase 5: Optional follow-ups
- Report results on the repo, especially the retail bootloader version, to help issue #9.
- Investigate battery and BT fixes (issues #3, #12) using the build scripts in `build/` and `src/kernel`.
- Keep a local copy of the release and the stock firmware in case the repo disappears.

---

## Open questions
1. Is this watch on a retail bootloader, and which binary revision? (This decides go or no-go.)
2. Can Tizen be restored over netodin with stock firmware after the combination bootloader is written? This is unproven. Ask the author or watch issue #9.
3. Is it acceptable to give up LTE-free battery life and Samsung Health features?
