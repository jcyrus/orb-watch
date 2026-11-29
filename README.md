# SM-R800 Watch Mod (`r800-alpine`)

Experiments and build plans for repurposing a spare **Samsung Galaxy Watch 46 mm Bluetooth (SM-R800, Exynos 9110)** into a **Pure Alpine Linux (`aarch64`) + Lean Rust** hybrid minimalist watch and direct-cloud Push-to-Talk AI companion.

## Current Status
- **Bootloader & Kernel:** Already flashed with the `galaxy-watch-wearos` custom Linux 4.19 ARM64 kernel (`p11`), Samsung combination bootloader (`sboot.bin`), and untouched Download (Wireless) recovery (`p12`).
- **Next Milestone:** Phase 0–2 of [`ALPINE_RUST_PLAN.md`](ALPINE_RUST_PLAN.md) — extract the ~5 MB hardware blobs, build the minimal Alpine `user.img` + `rootfs.img` package, flash once via `netodin.py`, and iterate on the Rust watch app over Wi-Fi SSH.

## Repository Layout
```text
.
├── ALPINE_RUST_PLAN.md          # Complete self-contained architecture & build plan
├── docs/
│   └── WEAROS_FLASH_PLAN.md     # Archived Wear OS dev-mode install notes & history
└── tools/
    └── wearos-dev/              # Clean helper scripts used for the initial Wear OS dev flash
        ├── mkdev_userimg.sh
        └── repack.py
```

## Resuming on Another Machine (Linux / macOS / Windows)

Firmware binaries, upstream clones, and credentials are intentionally git-ignored. On a fresh machine:

1. **Clone this repo** and fetch the upstream Wear OS repo (for `installer/netodin.py` and hardware reference):
   ```bash
   git clone https://github.com/Depth118/galaxy-watch-wearos
   ```
2. **Download the upstream v1.0 release** (`R800-WearOS.zip`) into `release/` and verify its SHA-256:
   ```text
   0c081e7ee9935d130b9d4ec0e30a5d6bcc6bb2c49de7851bc270eacead10f7b8
   ```
3. **Follow [`ALPINE_RUST_PLAN.md`](ALPINE_RUST_PLAN.md)** starting at **Phase 0**.

## Safety Rules
- **Never flash `cm.bin`**, and **never write to `p1` (`csa`)** or **`p12` (`dzImage-recovery`)**.
- Never commit Wi-Fi credentials (`wpa.conf`, `*ssid*`, `*pass*`), API keys (`r800-watch.toml`), or redistributed Samsung/Google firmware images.
