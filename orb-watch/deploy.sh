#!/bin/sh
# Cross-compile orb-watch for Alpine aarch64 and deploy over Wi-Fi SSH in ~2 seconds.
# Usage: ./orb-watch/deploy.sh <watch-ip>
set -eu

WATCH_IP="${1:-}"
[ -n "$WATCH_IP" ] || { echo "usage: $0 <watch-ip>"; exit 2; }

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

echo "[1/3] Building static aarch64-unknown-linux-musl release binary..."
cargo zigbuild --target aarch64-unknown-linux-musl --release

BIN="target/aarch64-unknown-linux-musl/release/orb-watch"
echo "[2/3] Deploying $BIN ($(du -h "$BIN" | cut -f1)) to root@${WATCH_IP}..."
scp "$BIN" "root@${WATCH_IP}:/usr/local/bin/orb-watch.new"

echo "[3/3] Atomically swapping binary and restarting daemon..."
ssh "root@${WATCH_IP}" 'chmod 755 /usr/local/bin/orb-watch.new && mv /usr/local/bin/orb-watch.new /usr/local/bin/orb-watch && killall orb-watch 2>/dev/null || true'
echo "Deployed! Watch logs with: ssh root@${WATCH_IP} tail -f /tmp/orb-watch.log"
