#!/bin/sh
# Extract the ~5 MB of hardware blobs needed by orb-watch from the upstream
# R800-WearOS.tar.md5 (specifically its user.img member) into blobs/.
#
# Requires: tar, debugfs (from e2fsprogs). No root or loop mount needed!
# Usage: ./alpine-builder/extract-blobs.sh release/R800-WearOS.tar.md5
set -eu

TAR_MD5="${1:-release/R800-WearOS.tar.md5}"
OUT_DIR="${2:-blobs}"

[ -f "$TAR_MD5" ] || { echo "error: $TAR_MD5 not found"; exit 1; }
command -v debugfs >/dev/null 2>&1 || { echo "error: debugfs (e2fsprogs) is required"; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "[1/3] Extracting user.img from $TAR_MD5..."
tar -xf "$TAR_MD5" -C "$WORK" user.img

echo "[2/3] Dumping r800dev hardware blobs via debugfs..."
rm -rf "$OUT_DIR/fw" "$OUT_DIR/charger"
mkdir -p "$OUT_DIR/bin"

debugfs -R "rdump /r800dev/fw $OUT_DIR" "$WORK/user.img" >/dev/null
debugfs -R "rdump /r800dev/charger $OUT_DIR" "$WORK/user.img" >/dev/null
debugfs -R "dump /r800dev/bin/busybox $OUT_DIR/bin/busybox" "$WORK/user.img" >/dev/null
debugfs -R "dump /r800dev/splash.raw $OUT_DIR/splash.raw" "$WORK/user.img" >/dev/null 2>&1 || true

# Keep the proprietary sensor runtime alongside the ignored firmware artifacts.
debugfs -R "rdump /r800dev/tzlite $WORK" "$WORK/user.img" >/dev/null
if [ -x "$WORK/tzlite/usr/bin/lhd" ]; then
    tar czf "$OUT_DIR/tzlite.tar.gz" -C "$WORK" tzlite
fi

chmod 755 "$OUT_DIR/bin/busybox"
[ -f "$OUT_DIR/charger/wpcd" ] && chmod 755 "$OUT_DIR/charger/wpcd"
[ -f "$OUT_DIR/charger/r800charger" ] && chmod 755 "$OUT_DIR/charger/r800charger"
[ -f "$OUT_DIR/charger/r800wdui" ] && chmod 755 "$OUT_DIR/charger/r800wdui"

echo "[3/3] Verifying extracted blobs..."
[ -d "$OUT_DIR/fw" ] && [ ! -d "$OUT_DIR/fw/fw" ] && [ -n "$(ls -A "$OUT_DIR/fw" 2>/dev/null)" ] || {
    echo "error: missing or nested Wi-Fi firmware blobs in $OUT_DIR/fw"
    exit 1
}
[ ! -d "$OUT_DIR/charger/charger" ] || {
    echo "error: nested charger directory in $OUT_DIR/charger/charger"
    exit 1
}
for req in "$OUT_DIR/bin/busybox" "$OUT_DIR/charger/wpcd"; do
    [ -s "$req" ] || { echo "error: missing expected blob $req"; exit 1; }
done
ls -la "$OUT_DIR/fw" "$OUT_DIR/charger" "$OUT_DIR/bin"
echo "Done! Blobs written to $OUT_DIR/ ($(du -sh "$OUT_DIR" | cut -f1))"
