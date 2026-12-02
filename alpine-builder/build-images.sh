#!/bin/sh
# Build a pure Alpine aarch64 flash package (user.img + rootfs.img -> r800-alpine-base.tar.md5)
# for the Samsung Galaxy Watch SM-R800.
#
# Uses mke2fs -d (no loop mount required; works inside an Alpine arm64 container or native Linux).
# NEVER writes sboot.bin, cm.bin, dzImage, dzImage-recovery, or csa.
set -eu

ALPINE_BRANCH="v3.21"
ALPINE_VERSION="3.21.10"
ALPINE_MIRROR="https://dl-cdn.alpinelinux.org/alpine"
ROOTFS_SIZE_MB=192
USER_SIZE_MB=48

WIFI_CONF=""
SSH_PUBKEY=""
WATCH_CONFIG=""
TZ_NAME="UTC"
BLOBS_DIR="blobs"
OUT_DIR="build/out"

usage() {
    cat <<EOF
Usage: $0 --wifi <wpa_supplicant.conf> --ssh-key <id_ed25519.pub> [options]
  --wifi <file>      wpa_supplicant.conf to install in /etc/wpa_supplicant/
  --ssh-key <file>   SSH public key for /root/.ssh/authorized_keys
  --config <file>    Optional orb-watch.toml to install in /etc/orb-watch.toml
  --tz <zone>        Timezone name from tzdata (default: UTC)
  --blobs <dir>      Directory from extract-blobs.sh (default: blobs)
  --out <dir>        Output directory (default: build/out)
EOF
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --wifi)    WIFI_CONF="$2"; shift 2 ;;
        --ssh-key) SSH_PUBKEY="$2"; shift 2 ;;
        --config)  WATCH_CONFIG="$2"; shift 2 ;;
        --tz)      TZ_NAME="$2"; shift 2 ;;
        --blobs)   BLOBS_DIR="$2"; shift 2 ;;
        --out)     OUT_DIR="$2"; shift 2 ;;
        *)         usage ;;
    esac
done

[ -n "$WIFI_CONF" ] && [ -f "$WIFI_CONF" ] || { echo "error: --wifi file missing"; usage; }
[ -n "$SSH_PUBKEY" ] && [ -f "$SSH_PUBKEY" ] || { echo "error: --ssh-key file missing"; usage; }
[ -x "$BLOBS_DIR/bin/busybox" ] || { echo "error: run extract-blobs.sh first ($BLOBS_DIR/bin/busybox missing)"; exit 1; }
[ -d "$BLOBS_DIR/fw" ] && [ -n "$(ls -A "$BLOBS_DIR/fw" 2>/dev/null)" ] || {
    echo "error: missing Wi-Fi firmware blobs in $BLOBS_DIR/fw"; exit 1
}
command -v mke2fs >/dev/null 2>&1 || { echo "error: mke2fs (e2fsprogs) required"; exit 1; }
command -v e2fsck >/dev/null 2>&1 || { echo "error: e2fsck (e2fsprogs) required"; exit 1; }
tar --version 2>/dev/null | grep -qi gnu || { echo "error: GNU tar required for --format=ustar"; exit 1; }

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$OUT_DIR" "$WORK/p17/r800dev" "$WORK/rootfs"

echo "[1/6] Staging p17 (user.img) boot glue..."
for blob in "$BLOBS_DIR"/*; do
    [ "${blob##*/}" = tzlite.tar.gz ] || cp -a "$blob" "$WORK/p17/r800dev/"
done
install -m 755 "$SCRIPT_DIR/overlay/p17/start.sh" "$WORK/p17/r800dev/start.sh"

echo "[2/6] Downloading Alpine ${ALPINE_VERSION} aarch64 minirootfs..."
MINI="alpine-minirootfs-${ALPINE_VERSION}-aarch64.tar.gz"
curl -fL "${ALPINE_MIRROR}/${ALPINE_BRANCH}/releases/aarch64/${MINI}" -o "$WORK/$MINI"
tar -xzf "$WORK/$MINI" -C "$WORK/rootfs"

echo "[3/6] Installing Alpine packages into rootfs..."
# Works natively on aarch64 hosts/containers (e.g. Apple Silicon OrbStack --platform linux/arm64)
# or on x86_64 Linux with qemu-aarch64-static / apk.static.
if command -v apk >/dev/null 2>&1; then
    [ -d /etc/apk/keys ] || { echo "error: /etc/apk/keys missing on build host"; exit 1; }
    mkdir -p "$WORK/rootfs/etc/apk"
    cp -a /etc/apk/keys "$WORK/rootfs/etc/apk/keys"
    cp /etc/resolv.conf "$WORK/rootfs/etc/resolv.conf" 2>/dev/null || true
    apk --root "$WORK/rootfs" --arch aarch64 --initdb \
        --repository "${ALPINE_MIRROR}/${ALPINE_BRANCH}/main" \
        --repository "${ALPINE_MIRROR}/${ALPINE_BRANCH}/community" \
        add \
        alpine-base wpa_supplicant iw iproute2 dropbear alsa-utils ca-certificates tzdata curl e2fsprogs-extra font-inter
    printf 'nameserver 1.1.1.1\n' > "$WORK/rootfs/etc/resolv.conf"
else
    echo "error: 'apk' not found on host. Run this script inside an Alpine linux/arm64 container (see alpine-builder/README.md)."
    exit 1
fi

echo "[4/6] Applying orb-watch rootfs overlay & credentials..."
mkdir -p "$WORK/rootfs/sbin" \
         "$WORK/rootfs/usr/local/bin" \
         "$WORK/rootfs/etc/wpa_supplicant" \
         "$WORK/rootfs/etc/dropbear" \
         "$WORK/rootfs/etc/orb-watch" \
         "$WORK/rootfs/etc/orb-ble" \
         "$WORK/rootfs/root/.ssh" \
         "$WORK/rootfs/opt/r800dev" \
         "$WORK/rootfs/vendor/data/r800dev/fw"

install -m 755 "$SCRIPT_DIR/overlay/rootfs/sbin/alpine-init" "$WORK/rootfs/sbin/alpine-init"
install -m 755 "$SCRIPT_DIR/overlay/rootfs/usr/local/bin/orb-sensor-session" "$WORK/rootfs/usr/local/bin/orb-sensor-session"
if [ -f "$BLOBS_DIR/tzlite.tar.gz" ]; then
    mkdir -p "$WORK/rootfs/opt/orb-watch"
    tar xzf "$BLOBS_DIR/tzlite.tar.gz" -C "$WORK/rootfs/opt/orb-watch"
fi
install -m 755 "$SCRIPT_DIR/overlay/rootfs/usr/local/bin/audio-ctl.sh" "$WORK/rootfs/usr/local/bin/audio-ctl.sh"
install -m 600 "$WIFI_CONF" "$WORK/rootfs/etc/wpa_supplicant/wpa_supplicant.conf"
install -m 600 "$SSH_PUBKEY" "$WORK/rootfs/root/.ssh/authorized_keys"
chmod 700 "$WORK/rootfs/root/.ssh"

if [ -n "$WATCH_CONFIG" ] && [ -f "$WATCH_CONFIG" ]; then
    install -m 600 "$WATCH_CONFIG" "$WORK/rootfs/etc/orb-watch.toml"
else
    install -m 644 "$SCRIPT_DIR/overlay/rootfs/etc/orb-watch.toml.example" "$WORK/rootfs/etc/orb-watch.toml"
fi

if [ -f "$WORK/rootfs/usr/share/fonts/inter/Inter-Regular.otf" ]; then
    ln -sf /usr/share/fonts/inter/Inter-Regular.otf "$WORK/rootfs/etc/orb-watch/font.ttf"
fi

if [ -f "$WORK/rootfs/usr/share/zoneinfo/$TZ_NAME" ]; then
    ln -sf "/usr/share/zoneinfo/$TZ_NAME" "$WORK/rootfs/etc/localtime"
    echo "$TZ_NAME" > "$WORK/rootfs/etc/timezone"
else
    echo "error: timezone '$TZ_NAME' not found in /usr/share/zoneinfo"
    exit 1
fi

# Unlock root password field for key-only Dropbear SSH if Alpine locked it with '!'
if grep -q '^root:!' "$WORK/rootfs/etc/shadow"; then
    sed -i 's/^root:![^:]*/root:*/' "$WORK/rootfs/etc/shadow"
fi

# Compile static reboot-wdownload & fbmsg helpers (required on aarch64 build hosts)
if [ "$(uname -m)" = "aarch64" ]; then
    command -v gcc >/dev/null 2>&1 || { echo "error: gcc required on aarch64 to compile helpers"; exit 1; }
    gcc -Os -static "$SCRIPT_DIR/overlay/rootfs/usr/local/bin/wdownload.c" \
        -o "$WORK/rootfs/usr/local/bin/reboot-wdownload"
    chmod 755 "$WORK/rootfs/usr/local/bin/reboot-wdownload"
    gcc -Os -static "$SCRIPT_DIR/overlay/rootfs/usr/local/bin/fbmsg.c" \
        -o "$WORK/rootfs/usr/local/bin/fbmsg"
    chmod 755 "$WORK/rootfs/usr/local/bin/fbmsg"
else
    echo "note: skipping reboot-wdownload/fbmsg compile (run on aarch64 container or compile later)"
fi

# Pre-pack invariant assertions
[ -x "$WORK/rootfs/usr/share/udhcpc/default.script" ] || {
    echo "error: /usr/share/udhcpc/default.script missing or not executable"; exit 1
}
! grep -q '^root:!' "$WORK/rootfs/etc/shadow" || {
    echo "error: root account is locked in /etc/shadow (Dropbear will reject pubkey auth)"; exit 1
}
if [ "$(uname -m)" = "aarch64" ]; then
    [ -x "$WORK/rootfs/usr/local/bin/reboot-wdownload" ] || {
        echo "error: reboot-wdownload missing"; exit 1
    }
    [ -x "$WORK/rootfs/usr/local/bin/fbmsg" ] || {
        echo "error: fbmsg missing"; exit 1
    }
fi

echo "[5/6] Building ext4 partition images (user.img + rootfs.img)..."
rm -f "$WORK/user.img" "$WORK/rootfs.img"
truncate -s "${USER_SIZE_MB}M" "$WORK/user.img"
mke2fs -q -t ext4 -b 4096 -L r800boot -O ^metadata_csum,^64bit,^orphan_file \
    -d "$WORK/p17" "$WORK/user.img"
e2fsck -fn "$WORK/user.img" >/dev/null

truncate -s "${ROOTFS_SIZE_MB}M" "$WORK/rootfs.img"
mke2fs -q -t ext4 -b 4096 -L r800alpine -O ^metadata_csum,^64bit,^orphan_file \
    -d "$WORK/rootfs" "$WORK/rootfs.img"
e2fsck -fn "$WORK/rootfs.img" >/dev/null

echo "[6/6] Packing Odin ustar archive + MD5 trailer..."
TAR_NAME="r800-alpine-base.tar"
PKG="$OUT_DIR/${TAR_NAME}.md5"
( cd "$WORK" && tar --format=ustar -cf "$TAR_NAME" user.img rootfs.img )
cp "$WORK/$TAR_NAME" "$PKG"
MD5="$(md5sum "$WORK/$TAR_NAME" | cut -d' ' -f1)"
printf '%s  %s\n' "$MD5" "$TAR_NAME" >> "$PKG"

MEMBERS="$(tar -tf "$PKG")"
EXPECTED="$(printf 'user.img\nrootfs.img')"
[ "$MEMBERS" = "$EXPECTED" ] || {
    echo "error: unexpected archive members in $PKG:"
    echo "$MEMBERS"
    exit 1
}

echo "Built: $PKG ($(du -h "$PKG" | cut -f1), md5=$MD5)"
echo "Members:"
echo "$MEMBERS"
