#!/bin/sh
# Cross-compile orb-ble-tether for Alpine aarch64 and deploy over Wi-Fi SSH.
# Usage: ./ble-tether/deploy.sh <watch-ip>
set -eu

WATCH_IP="${1:-}"
[ -n "$WATCH_IP" ] || { echo "usage: $0 <watch-ip>"; exit 2; }

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

echo "[1/3] Building static aarch64-unknown-linux-musl release binary..."
if command -v cargo-zigbuild >/dev/null 2>&1; then
    cargo zigbuild --target aarch64-unknown-linux-musl --release
elif command -v docker >/dev/null 2>&1; then
    docker run --rm --platform linux/arm64 \
        -v "$SCRIPT_DIR:/work" \
        -v orb-watch-cargo-cache:/usr/local/cargo/registry \
        -w /work rust:alpine \
        sh -c "apk add --no-cache musl-dev >/dev/null && cargo build --target aarch64-unknown-linux-musl --release"
else
    echo "error: install cargo-zigbuild or OrbStack (docker) to cross-compile for aarch64-unknown-linux-musl"
    exit 1
fi

BIN="target/aarch64-unknown-linux-musl/release/orb-ble-tether"
echo "[2/3] Streaming $BIN ($(du -h "$BIN" | cut -f1)) to root@${WATCH_IP}..."
if ! ssh -o ConnectTimeout=8 "root@${WATCH_IP}" 'if [ -f /run/orb-watch/update-mode ]; then echo "30 Uploading ble-tether" > /run/orb-watch/update-progress; fi; mkdir -p /etc/orb-ble && cat > /usr/local/bin/orb-ble-tether.new && chmod 755 /usr/local/bin/orb-ble-tether.new && mv /usr/local/bin/orb-ble-tether.new /usr/local/bin/orb-ble-tether && (if [ -f /run/orb-watch/update-mode ]; then echo "75 Restarting ble-tether" > /run/orb-watch/update-progress; fi) && (killall orb-ble-tether 2>/dev/null || true)' < "$BIN"; then
    echo "hint: enable Settings -> System -> Ready for Update on the watch first" >&2
    exit 1
fi

echo "[3/3] Waiting for alpine-init supervisor to respawn orb-ble-tether..."
sleep 3
ssh -o ConnectTimeout=8 "root@${WATCH_IP}" "if [ -f /run/orb-watch/update-mode ]; then echo '100 ble-tether updated' > /run/orb-watch/update-progress; fi; ps | grep '[o]rb-ble-tether' || true"
echo "Deployed! Watch logs with: ssh root@${WATCH_IP} tail -f /tmp/orb-ble-tether.log"
