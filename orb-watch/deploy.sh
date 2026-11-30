#!/bin/sh
# Cross-compile orb-watch for Alpine aarch64 and deploy over Wi-Fi SSH in ~2 seconds.
# Usage: ./orb-watch/deploy.sh <watch-ip>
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

BIN="target/aarch64-unknown-linux-musl/release/orb-watch"
echo "[2/3] Streaming $BIN ($(du -h "$BIN" | cut -f1)) to root@${WATCH_IP}..."
ssh "root@${WATCH_IP}" 'cat > /usr/local/bin/orb-watch.new && chmod 755 /usr/local/bin/orb-watch.new && mv /usr/local/bin/orb-watch.new /usr/local/bin/orb-watch && (killall orb-watch 2>/dev/null || true)' < "$BIN"

echo "[3/3] Waiting for alpine-init supervisor to respawn orb-watch..."
sleep 3
ssh "root@${WATCH_IP}" "ps | grep '[o]rb-watch' || true"
echo "Deployed! Watch logs with: ssh root@${WATCH_IP} tail -f /tmp/orb-watch.log"
