# `alpine-builder`

Builds a minimal, one-time `netodin.py` flash package (`r800-alpine-base.tar.md5`) containing **only** `user.img` (`p17`) and `rootfs.img` (`p18`, Alpine Linux `aarch64`).

Bootloader (`sboot.bin`), kernel (`p11`), recovery (`p12` — Download Wireless), factory data (`p1` `csa`), and `cm.bin` are **never touched**.

## Prerequisites
* Native **Linux** (recommended) or **Apple Silicon macOS** with **OrbStack** (`--platform linux/arm64`)
* `e2fsprogs` (`mke2fs`, `debugfs`, `e2fsck`), GNU `tar`, `curl`, `md5sum`
* Upstream `release/R800-WearOS.tar.md5` extracted from `R800-WearOS.zip`

## Usage

### 1. Extract ~5 MB of hardware blobs (once)
On native Linux:
```bash
./alpine-builder/extract-blobs.sh release/R800-WearOS.tar.md5
```
On Apple Silicon macOS (inside an OrbStack `alpine:3.21` `arm64` container):
```bash
docker run --rm --platform linux/arm64 \
  -v "$PWD:/work" -w /work alpine:3.21 \
  sh -c "apk add --no-cache e2fsprogs e2fsprogs-extra tar && ./alpine-builder/extract-blobs.sh release/R800-WearOS.tar.md5"
```
This populates `blobs/` (git-ignored) with `fw/`, `charger/`, `bin/busybox`, and `splash.raw`.

### 2. Create local credentials (git-ignored)
```bash
cp alpine-builder/overlay/rootfs/etc/wpa_supplicant.conf.example alpine-builder/wpa_supplicant.conf
cp alpine-builder/overlay/rootfs/etc/orb-watch.toml.example alpine-builder/orb-watch.toml
# Edit both files with your Wi-Fi SSID/password and Gemini API key.
```

### 3. Build `r800-alpine-base.tar.md5`
On native Linux:
```bash
./alpine-builder/build-images.sh \
  --wifi alpine-builder/wpa_supplicant.conf \
  --ssh-key ~/.ssh/id_ed25519.pub \
  --config alpine-builder/orb-watch.toml \
  --tz UTC
```

On Apple Silicon macOS via **OrbStack** (runs natively at ARM64 speed inside Alpine):
```bash
docker run --rm --platform linux/arm64 \
  -v "$PWD:/work" \
  -v "$HOME/.ssh/id_ed25519.pub:/tmp/ssh_pubkey.pub:ro" \
  -w /work alpine:3.21 \
  sh -c "apk add --no-cache e2fsprogs e2fsprogs-extra curl tar gcc musl-dev linux-headers && \
         ./alpine-builder/build-images.sh \
           --wifi alpine-builder/wpa_supplicant.conf \
           --ssh-key /tmp/ssh_pubkey.pub \
           --config alpine-builder/orb-watch.toml \
           --tz UTC"
```
*(You can change the timezone anytime later over SSH with `ln -sf /usr/share/zoneinfo/<Region/City> /etc/localtime && echo <Region/City> > /etc/timezone`.)*

### 4. Flash once over Wi-Fi (`netodin.py`)
Put the watch in **Download (Wireless)** → AP mode (`SM-R800-xxxx`), join its Wi-Fi from your host, and run:
```bash
python3 galaxy-watch-wearos/installer/netodin.py --ap build/out/r800-alpine-base.tar.md5
```
After reboot, connect over SSH (`ssh root@<watch-ip>`) and deploy `orb-watch` updates with `orb-watch/deploy.sh`.
