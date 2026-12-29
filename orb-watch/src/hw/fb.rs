//! Direct Linux `/dev/fb0` framebuffer driver for SM-R800 (360x360 32-bit XRGB, Exynos DECON).
//!
//! IMPORTANT: Keep the `Framebuffer` open for the entire lifetime of the process (and keep the
//! boot `fb0` holder alive) — closing the last `/dev/fb0` fd powers down DSI irreversibly.

use anyhow::{bail, Context, Result};
use memmap2::MmapMut;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use tiny_skia::Pixmap;

pub const WIDTH: usize = 360;
pub const HEIGHT: usize = 360;

const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
const FBIOPAN_DISPLAY: libc::c_ulong = 0x4606;
const FBIOBLANK: libc::c_ulong = 0x4611;
const S3CFB_POWER_MODE: libc::c_ulong = 0x4004_46DF; // _IOW('F', 223, u32)

const FB_BLANK_UNBLANK: libc::c_int = 0;
const FB_BLANK_POWERDOWN: libc::c_int = 4;

const DISP_PWR_DOZE: u32 = 1;
const DISP_PWR_DOZE_SUSPEND: u32 = 3;

const BACKLIGHT_PATH: &str = "/sys/class/backlight/exynos_panel/brightness";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayPower {
    Off,
    Doze,
    DozeSuspend,
    On,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FbVarScreeninfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    _rest: [u8; 132],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FbFixScreeninfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    type_: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    _pad: u16,
    line_length: u32,
    _rest: [u8; 28],
}

pub struct Framebuffer {
    file: File,
    mmap: MmapMut,
    var: FbVarScreeninfo,
    line_px: usize,
    power: DisplayPower,
    doze_supported: bool,
}

impl Framebuffer {
    pub fn open(path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .with_context(|| format!("opening {path}"))?;

        let mut var: FbVarScreeninfo = unsafe { std::mem::zeroed() };
        let mut fix: FbFixScreeninfo = unsafe { std::mem::zeroed() };

        unsafe {
            if libc::ioctl(file.as_raw_fd(), FBIOGET_VSCREENINFO as _, &mut var) < 0 {
                bail!("FBIOGET_VSCREENINFO failed");
            }
            if libc::ioctl(file.as_raw_fd(), FBIOGET_FSCREENINFO as _, &mut fix) < 0 {
                bail!("FBIOGET_FSCREENINFO failed");
            }
        }

        if var.bits_per_pixel != 32 {
            bail!("expected 32bpp framebuffer, got {}", var.bits_per_pixel);
        }

        let line_px = (fix.line_length / 4) as usize;
        let required = HEIGHT * line_px * 4;
        if line_px < WIDTH || required > fix.smem_len as usize {
            bail!(
                "framebuffer geometry mismatch: line_px={line_px}, smem_len={}",
                fix.smem_len
            );
        }

        let mmap = unsafe {
            memmap2::MmapOptions::new()
                .len(fix.smem_len as usize)
                .map_mut(&file)
                .context("mmap /dev/fb0")?
        };

        let mut fb = Self {
            file,
            mmap,
            var,
            line_px,
            power: DisplayPower::Off,
            doze_supported: true,
        };
        fb.set_power(true)?;
        Ok(fb)
    }

    pub fn power(&self) -> DisplayPower {
        self.power
    }

    /// True when the display has visible content (`On`, `Doze`, or `DozeSuspend`).
    pub fn is_on(&self) -> bool {
        self.power != DisplayPower::Off
    }

    /// True only in normal full-brightness active mode (`On`).
    pub fn is_active(&self) -> bool {
        self.power == DisplayPower::On
    }

    /// True while in hardware AOD (`Doze` or `DozeSuspend`).
    pub fn is_dozing(&self) -> bool {
        matches!(self.power, DisplayPower::Doze | DisplayPower::DozeSuspend)
    }

    /// Transition panel/DECON into `DOZE` so frames can be pushed at low power.
    pub fn enter_doze(&mut self) -> bool {
        if self.power == DisplayPower::Doze {
            return true;
        }
        if !self.doze_supported {
            self.set_brightness(5);
            let _ = self.set_power(true);
            return false;
        }
        let pwr = DISP_PWR_DOZE;
        let rc = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                S3CFB_POWER_MODE as _,
                &pwr as *const u32,
            )
        };
        if rc == 0 {
            self.power = DisplayPower::Doze;
            true
        } else {
            eprintln!("[fb] S3CFB_POWER_MODE(DOZE) failed; disabling hardware doze");
            self.doze_supported = false;
            self.set_brightness(5);
            false
        }
    }

    /// Suspend DECON/DSIM after the frame settles in the panel's internal GRAM.
    pub fn enter_doze_suspend(&mut self) -> bool {
        if self.power == DisplayPower::DozeSuspend {
            return true;
        }
        if !self.doze_supported || self.power != DisplayPower::Doze {
            return false;
        }
        let pwr = DISP_PWR_DOZE_SUSPEND;
        let rc = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                S3CFB_POWER_MODE as _,
                &pwr as *const u32,
            )
        };
        if rc == 0 {
            self.power = DisplayPower::DozeSuspend;
            true
        } else {
            eprintln!("[fb] S3CFB_POWER_MODE(DOZE_SUSPEND) failed");
            false
        }
    }

    pub fn set_power(&mut self, on: bool) -> Result<()> {
        if on {
            if self.power == DisplayPower::On {
                return Ok(());
            }
            let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOBLANK as _, FB_BLANK_UNBLANK) };
            if rc < 0 {
                eprintln!("[fb] FBIOBLANK({FB_BLANK_UNBLANK}) failed");
            }
            self.power = DisplayPower::On;
        } else {
            if self.power == DisplayPower::Off {
                return Ok(());
            }
            // DECON is off during DOZE_SUSPEND; wake to DOZE before clear_black() calls FBIOPAN_DISPLAY.
            if self.power == DisplayPower::DozeSuspend {
                self.enter_doze();
            }
            self.clear_black();
            self.set_brightness(0);
            let rc =
                unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOBLANK as _, FB_BLANK_POWERDOWN) };
            if rc < 0 {
                eprintln!("[fb] FBIOBLANK({FB_BLANK_POWERDOWN}) failed");
            }
            self.power = DisplayPower::Off;
        }
        Ok(())
    }

    fn clear_black(&mut self) {
        let dst_u32: &mut [u32] = unsafe {
            std::slice::from_raw_parts_mut(
                self.mmap.as_mut_ptr() as *mut u32,
                self.mmap.len() / 4,
            )
        };
        for y in 0..HEIGHT {
            let row_off = y * self.line_px;
            for x in 0..WIDTH {
                dst_u32[row_off + x] = 0xff00_0000;
            }
        }
        self.var.yoffset = 0;
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), FBIOPAN_DISPLAY as _, &self.var);
        }
    }

    pub fn set_brightness(&self, level: u32) {
        let _ = std::fs::write(BACKLIGHT_PATH, level.to_string());
    }

    /// Blit a 360x360 `tiny-skia` RGBA Pixmap to `/dev/fb0` (XRGB) with optional 0/90/180/270° rotation.
    pub fn present(&mut self, pixmap: &Pixmap, rot: u8) {
        if self.power == DisplayPower::DozeSuspend {
            self.enter_doze();
        }
        let src = pixmap.data();
        let dst_u32: &mut [u32] = unsafe {
            std::slice::from_raw_parts_mut(
                self.mmap.as_mut_ptr() as *mut u32,
                self.mmap.len() / 4,
            )
        };

        let r = rot & 3;
        for y in 0..HEIGHT {
            let row_off = y * self.line_px;
            for x in 0..WIDTH {
                let (sx, sy) = match r {
                    1 => (y, WIDTH - 1 - x),
                    2 => (WIDTH - 1 - x, HEIGHT - 1 - y),
                    3 => (HEIGHT - 1 - y, x),
                    _ => (x, y),
                };
                let i = (sy * WIDTH + sx) * 4;
                let red = src[i] as u32;
                let green = src[i + 1] as u32;
                let blue = src[i + 2] as u32;
                dst_u32[row_off + x] = 0xff00_0000 | (red << 16) | (green << 8) | blue;
            }
        }

        self.var.yoffset = 0;
        unsafe {
            libc::ioctl(self.file.as_raw_fd(), FBIOPAN_DISPLAY as _, &self.var);
        }
    }
}
