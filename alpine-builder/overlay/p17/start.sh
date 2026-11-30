#!/bin/sh
# SM-R800 p17 boot script for orb-watch (Pure Alpine Linux aarch64).
# Invoked by /init (src/initramfs/init.c) as: /data/r800dev/bin/busybox sh /data/r800dev/start.sh
B=/data/r800dev/bin/busybox
$B mkdir -p /bin && $B --install -s /bin
export PATH=/bin:/sbin:/data/r800dev/bin
log() { echo "<0>orb-boot: $*" > /dev/kmsg; }
logfile() { while read -r l; do log "$1$l"; done; }
log "start.sh pid=$$"

# ---- 1. Off-mode charging (watch powered off & placed on charger) ----
CHG=/data/r800dev/charger
if $B grep -q "charging-mode" /proc/cmdline && [ -x "$CHG/r800charger" ] && [ ! -f "$CHG/DISABLE" ]; then
    log "off-mode charger"
    exec "$CHG/r800charger"
fi

# ---- 2. Download (Wireless) mode (MUST stay intact for netodin.py recovery!) ----
WDM=$($B sed -n 's/.*bootmode=\(wireless-[a-z]*\).*/\1/p' /proc/cmdline)
if [ -n "$WDM" ] && [ -x "$CHG/wpcd" ]; then
    $B setsid "$CHG/wpcd" loop 5 >/dev/null 2>&1 </dev/null &
fi
if [ -n "$WDM" ] && $B mkdir -p /wd/lo /wd/rw /wd/root &&
    $B mount -t ext4 -o ro /dev/mmcblk0p7 /wd/lo; then
    log "$WDM: p7 ramdisk mounted"
    ( while :; do echo pet > /proc/r800_deadman; $B sleep 10; done ) 2>/dev/null &
    $B mount -t tmpfs tmpfs /wd/rw && $B mkdir -p /wd/rw/u /wd/rw/w
    $B mount -t overlay overlay -o lowerdir=/wd/lo,upperdir=/wd/rw/u,workdir=/wd/rw/w /wd/root
    R=/wd/root
    $B mount -t devtmpfs devtmpfs $R/dev
    $B mkdir -p $R/dev/pts; $B mount -t devpts devpts $R/dev/pts
    $B mount -t proc proc $R/proc
    $B mount -t sysfs sysfs $R/sys
    $B mount -t sysfs sysfs $R/system-ro
    $B mount -t tmpfs tmpfs $R/sys/module
    for m in $R/system-ro/module/*; do $B ln -s /system-ro/module/${m##*/} $R/sys/module/${m##*/}; done
    $B ln -s /system-ro/module/bcmdhd $R/sys/module/dhd
    $B mkdir -p $R/vendor/data/r800dev/fw && $B mount --bind /data/r800dev/fw $R/vendor/data/r800dev/fw
    $B mount -t tmpfs tmpfs $R/run -o mode=755
    $B mount -t tmpfs tmpfs $R/tmp -o mode=1777
    [ -x "$CHG/r800wdui" ] &&
        $B setsid "$CHG/r800wdui" $R/csa/wd/wd_log >/dev/null 2>&1 </dev/null &
    XDG_RUNTIME_DIR=/var/run TBM_DISPLAY_SERVER=1 PATH=/usr/bin:/bin:/usr/sbin:/sbin \
        $B chroot $R /sbin/${WDM}-init 2>&1 | logfile "$WDM: "
    $B sync; $B umount $R/csa 2>/dev/null
    $B reboot -f
    while :; do $B sleep 1; done
fi

# ---- 3. Early hardware setup ----
# Keep wireless charging puck alive (prevents red-LED fault after ~180s)
if [ -x "$CHG/wpcd" ]; then
    $B setsid "$CHG/wpcd" loop 5 >/dev/null 2>&1 </dev/null &
    log "wpcd started"
fi

# Load factory Wi-Fi MAC from CSA (p1, mounted RO)
WMAC=""
$B mkdir -p /csa && $B mount -t ext4 -o ro /dev/mmcblk0p1 /csa 2>/dev/null &&
    WMAC=$($B head -c 17 /csa/.mac.info 2>/dev/null | $B tr 'A-F' 'a-f') &&
    $B umount /csa 2>/dev/null
if echo "$WMAC" | $B grep -qE '^[0-9a-f]{2}(:[0-9a-f]{2}){5}$' && [ "$WMAC" != 00:00:00:00:00:00 ]; then
    echo "$WMAC" > /sys/module/bcmdhd/parameters/r800_mac
    log "wlan0 factory MAC applied"
fi

# Keep /dev/fb0 open across switch_root: closing last fd powers down DSI irreversibly
$B setsid $B sh -c 'exec 9<>/dev/fb0; while :; do /data/r800dev/bin/busybox sleep 3600; done' >/dev/null 2>&1 </dev/null &
log "fb0 holder pid=$!"

# Pet watchdog during handover (alpine-init takes over or turns it off once SSH+Wi-Fi are up)
echo pet > /proc/r800_deadman

# ---- 4. Switch root into Alpine Linux (p18) ----
$B mkdir -p /newroot
if $B mount -t ext4 -o rw,noatime /dev/mmcblk0p18 /newroot && [ -x /newroot/sbin/alpine-init ]; then
    $B mkdir -p /newroot/opt/r800dev /newroot/vendor/data/r800dev/fw /newroot/dev /newroot/proc /newroot/sys
    $B mount --bind /data/r800dev /newroot/opt/r800dev
    $B mount --bind /data/r800dev/fw /newroot/vendor/data/r800dev/fw
    $B umount /dev/pts 2>/dev/null || true
    $B umount /sys 2>/dev/null || true
    $B umount /proc 2>/dev/null || true
    $B mount -t devtmpfs devtmpfs /newroot/dev
    log "exec switch_root -> /sbin/alpine-init"
    exec $B switch_root /newroot /sbin/alpine-init
fi

log "FATAL: failed to mount Alpine rootfs on p18; watchdog will reboot"
while :; do $B sleep 5; done
