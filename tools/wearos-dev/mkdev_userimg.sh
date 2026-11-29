#!/bin/sh
# Turn the release user.img (p17) into a developer-mode image:
#   + /r800dev/android/DEV           (empty flag: setup skipped, Wi-Fi forced on, root telnet :23)
#   + /r800dev/wpa.conf              (wpa_supplicant config for the home network, 0600)
#   + /r800dev/wifi.pass             (plain passphrase for Android's connect-network, 0600)
#   ~ /r800dev/android-helper.sh     (fix: SSID sed replacement was a 0x01 byte instead of \1, so SSID was never extracted)
# Usage (WSL): mkdev_userimg.sh <user.img> <ssid.txt> <wifi.pass.txt>
# The passphrase is never printed.
set -eu
IMG=$1; SSIDF=$2; PASSF=$3
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
d() { debugfs -R "$1" "$IMG" 2>/dev/null; }

SSID=$(tr -d '\r\n' < "$SSIDF")
tr -d '\r\n' < "$PASSF" | sed 's/^\xEF\xBB\xBF//' > "$W/wifi.pass"   # drop CR/LF and any UTF-8 BOM
PLEN=$(wc -c < "$W/wifi.pass")
[ -n "$SSID" ] || { echo "empty SSID"; exit 1; }
[ "$PLEN" -ge 8 ] && [ "$PLEN" -le 63 ] || { echo "passphrase must be 8-63 chars (got $PLEN)"; exit 1; }
case "$SSID" in *\"*) echo "SSID contains a double quote; not supported"; exit 1;; esac
grep -q '"' "$W/wifi.pass" && { echo "passphrase contains a double quote; not supported"; exit 1; }

{ echo "ctrl_interface=/var/run/wpa_supplicant"
  echo "update_config=0"
  echo "network={"
  echo "    ssid=\"$SSID\""
  printf '    psk="%s"\n' "$(cat "$W/wifi.pass")"
  echo "    key_mgmt=WPA-PSK"
  echo "}"; } > "$W/wpa.conf"
: > "$W/DEV"

# Patch the shipped helper (not the repo copy) and show the diff
d "dump /r800dev/android-helper.sh $W/helper.orig"
python3 - "$W/helper.orig" "$W/android-helper.sh" <<'PY'
import sys
s = open(sys.argv[1], 'rb').read()
old = b"[[:space:]]*$/\x01/p' /oem/r800dev/wpa.conf"   # shipped bug: \1 became a literal 0x01 byte
new = b"[[:space:]]*$/\\1/p' /oem/r800dev/wpa.conf"
assert s.count(old) == 1, "expected exactly one match, got %d" % s.count(old)
open(sys.argv[2], 'wb').write(s.replace(old, new))
PY
echo "== helper diff"; diff "$W/helper.orig" "$W/android-helper.sh" || true
[ "$(diff "$W/helper.orig" "$W/android-helper.sh" | grep -c '^[<>]')" -eq 2 ] || { echo "helper patch did not apply exactly once"; exit 1; }
# Self-test the fixed extraction on our wpa.conf
GOT=$(sed -n 's/^[[:space:]]*ssid="\(.*\)"[[:space:]]*$/\1/p' "$W/wpa.conf" | head -1)
[ "$GOT" = "$SSID" ] || { echo "SSID extraction self-test failed"; exit 1; }
echo "SSID extraction self-test: OK ($GOT)"

debugfs -w "$IMG" <<EOF >/dev/null 2>&1
cd /r800dev
rm android-helper.sh
write $W/android-helper.sh android-helper.sh
sif android-helper.sh mode 0100755
sif android-helper.sh uid 0
sif android-helper.sh gid 0
rm wpa.conf
write $W/wpa.conf wpa.conf
sif wpa.conf mode 0100600
sif wpa.conf uid 0
sif wpa.conf gid 0
rm wifi.pass
write $W/wifi.pass wifi.pass
sif wifi.pass mode 0100600
sif wifi.pass uid 0
sif wifi.pass gid 0
cd /r800dev/android
rm DEV
write $W/DEV DEV
sif DEV mode 0100644
sif DEV uid 0
sif DEV gid 0
EOF

echo "== result"
d "ls -l /r800dev" | grep -E 'android-helper|wpa.conf|wifi.pass'
d "ls -l /r800dev/android" | grep -E ' DEV$'
d "cat /r800dev/android-helper.sh" | grep -n 'SSID=\$'
d "dump /r800dev/android-helper.sh $W/helper.check"
cmp "$W/helper.check" "$W/android-helper.sh" && echo "helper written byte-exact"
d "dump /r800dev/wpa.conf $W/wpa.check"; cmp "$W/wpa.check" "$W/wpa.conf" && echo "wpa.conf written byte-exact"
d "dump /r800dev/wifi.pass $W/pass.check"; cmp "$W/pass.check" "$W/wifi.pass" && echo "wifi.pass written byte-exact"
echo "== fsck"
e2fsck -fn "$IMG"
