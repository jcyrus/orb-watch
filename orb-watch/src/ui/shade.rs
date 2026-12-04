//! Quick settings shade geometry, 2x2 hardware switches, and hit-testing for 360x360 AMOLED.

use super::{draw_arc, draw_line, draw_text_centered, fill_circle, fill_pill, FontSet};
use crate::hw::switches::{ble_is_enabled, gps_hub_enabled, gps_pwr_active};
use std::time::{Duration, Instant};
use tiny_skia::{Color, Paint, Pixmap, Rect, Transform};

pub const HEIGHT: i32 = 360;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadeHit {
    Wifi,
    Bluetooth,
    GpsHub,
    PowerSaver,
    Brightness,
    Settings,
}

pub const FOCUS_ORDER: [ShadeHit; 6] = [
    ShadeHit::Wifi,
    ShadeHit::Bluetooth,
    ShadeHit::GpsHub,
    ShadeHit::PowerSaver,
    ShadeHit::Brightness,
    ShadeHit::Settings,
];

const TILE_R: f32 = 27.0;
const TILE_HIT_R: f32 = 38.0;

fn tile_center(hit: ShadeHit) -> (f32, f32) {
    match hit {
        ShadeHit::Wifi => (116.0, 118.0),
        ShadeHit::Bluetooth => (244.0, 118.0),
        ShadeHit::GpsHub => (116.0, 200.0),
        ShadeHit::PowerSaver => (244.0, 200.0),
        ShadeHit::Brightness => (122.0, 282.0),
        ShadeHit::Settings => (238.0, 282.0),
    }
}

pub fn hit_test(x: i32, y: i32) -> Option<ShadeHit> {
    let px = x as f32;
    let py = y as f32;
    for hit in [
        ShadeHit::Wifi,
        ShadeHit::Bluetooth,
        ShadeHit::GpsHub,
        ShadeHit::PowerSaver,
    ] {
        let (cx, cy) = tile_center(hit);
        if (px - cx).hypot(py - cy) <= TILE_HIT_R {
            return Some(hit);
        }
    }
    if (256..=312).contains(&y) {
        if (60..=174).contains(&x) {
            return Some(ShadeHit::Brightness);
        }
        if (186..=300).contains(&x) {
            return Some(ShadeHit::Settings);
        }
    }
    None
}

pub struct Settle {
    start: Instant,
    from: i32,
    to: i32,
}

impl Settle {
    pub fn new(from: i32, open: bool) -> Self {
        Self {
            start: Instant::now(),
            from,
            to: if open { HEIGHT } else { 0 },
        }
    }

    pub fn sample(&self, now: Instant) -> (i32, bool) {
        let t = (now.duration_since(self.start).as_secs_f32()
            / Duration::from_millis(180).as_secs_f32())
        .min(1.);
        (
            self.to + ((self.from - self.to) as f32 * (1. - t).powi(3)).round() as i32,
            t >= 1.,
        )
    }
}

pub fn draw(
    p: &mut Pixmap,
    font: &FontSet,
    reveal: i32,
    bright: u32,
    power: &crate::hw::power::PowerState,
    power_saver: bool,
    focus: Option<usize>,
) {
    let top = (reveal - HEIGHT) as f32;
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(5, 10, 12, 255));
    if let Some(r) = Rect::from_xywh(0., top, 360., 360.) {
        p.fill_rect(r, &paint, Transform::identity(), None);
    }

    // Top battery arc (-0.16..+0.16 around 12 o'clock)
    draw_arc(
        p,
        180.0,
        top + 180.0,
        166.0,
        -0.16,
        0.16,
        4.0,
        Color::from_rgba8(32, 44, 48, 255),
    );
    if power.battery_known {
        let frac = (power.battery_pct as f32 / 100.0).clamp(0.02, 1.0);
        let bat_col = if power.battery_pct <= 10 && !power.docked {
            Color::from_rgba8(235, 80, 70, 255)
        } else if power.battery_pct <= 20 && !power.docked {
            Color::from_rgba8(246, 193, 111, 255)
        } else {
            Color::from_rgba8(116, 197, 178, 255)
        };
        draw_arc(
            p,
            180.0,
            top + 180.0,
            166.0,
            -0.16,
            -0.16 + 0.32 * frac,
            4.0,
            bat_col,
        );
    }

    // Battery readout header
    let bat_label = if power.docked {
        if power.charging_full {
            "CHARGED".to_string()
        } else if power.battery_known {
            format!("CHARGING {}%", power.battery_pct)
        } else {
            "DOCKED".to_string()
        }
    } else if power.battery_known && power.voltage_mv > 0 {
        format!("{}% · {:.2}V", power.battery_pct, power.voltage_mv as f32 / 1000.0)
    } else if power.battery_known {
        format!("BATTERY {}%", power.battery_pct)
    } else {
        "QUICK CONTROLS".to_string()
    };
    let bat_rgb = if power.battery_known && power.battery_pct <= 10 && !power.docked {
        (240, 145, 138)
    } else {
        (162, 192, 186)
    };
    draw_text_centered(p, font, &bat_label, 180.0, top + 52.0, 15.0, bat_rgb);

    // 2x2 Hardware Switch Tiles
    let wifi_on = crate::wifi::is_enabled();
    let bt_on = ble_is_enabled();
    let gps_on = gps_hub_enabled();
    let gps_active = gps_pwr_active() == Some(true);

    let tiles = [
        (
            ShadeHit::Wifi,
            "Wi-Fi",
            wifi_on,
            if power.wifi_up {
                (116, 197, 178)
            } else {
                (76, 142, 132)
            },
        ),
        (ShadeHit::Bluetooth, "BT", bt_on, (96, 175, 255)),
        (
            ShadeHit::GpsHub,
            "GPS",
            gps_on,
            if gps_active {
                (116, 220, 190)
            } else {
                (116, 197, 178)
            },
        ),
        (ShadeHit::PowerSaver, "Saver", power_saver, (246, 193, 111)),
    ];

    let focused_hit = focus.and_then(|idx| FOCUS_ORDER.get(idx).copied());

    for (hit, label, on, (ar, ag, ab)) in tiles {
        let (cx, cy) = tile_center(hit);
        let cy = top + cy;
        let is_focused = focused_hit == Some(hit);

        let fill = if on {
            Color::from_rgba8(ar / 5, ag / 5, ab / 5, 255)
        } else {
            Color::from_rgba8(18, 24, 27, 255)
        };
        let border = if is_focused {
            Color::from_rgba8(244, 247, 245, 255)
        } else if on {
            Color::from_rgba8(ar, ag, ab, 245)
        } else {
            Color::from_rgba8(52, 64, 68, 220)
        };
        let icon_col = if on {
            Color::from_rgba8(242, 248, 246, 255)
        } else {
            Color::from_rgba8(110, 124, 128, 255)
        };
        let label_rgb = if on {
            (ar, ag, ab)
        } else {
            (116, 130, 134)
        };

        fill_circle(p, cx, cy, TILE_R, fill);
        draw_arc(
            p,
            cx,
            cy,
            TILE_R,
            0.0,
            0.999,
            if is_focused { 2.8 } else { 1.8 },
            border,
        );
        draw_tile_icon(p, hit, cx, cy, icon_col);
        draw_text_centered(p, font, label, cx, cy + 38.0, 13.0, label_rgb);
    }

    // Bottom utility pills: Brightness + Full Settings
    let bright_pct = (bright * 100 + 127) / 255;
    let bright_focused = focused_hit == Some(ShadeHit::Brightness);
    let settings_focused = focused_hit == Some(ShadeHit::Settings);

    fill_pill(
        p,
        122.0,
        top + 282.0,
        106.0,
        34.0,
        Color::from_rgba8(26, 22, 16, 255),
        Some(if bright_focused {
            Color::from_rgba8(248, 248, 245, 255)
        } else {
            Color::from_rgba8(246, 193, 111, 210)
        }),
    );
    draw_sun_icon(p, 92.0, top + 282.0, Color::from_rgba8(246, 193, 111, 255));
    draw_text_centered(
        p,
        font,
        &format!("{bright_pct}%"),
        134.0,
        top + 282.0,
        15.0,
        (246, 232, 200),
    );

    fill_pill(
        p,
        238.0,
        top + 282.0,
        106.0,
        34.0,
        Color::from_rgba8(18, 26, 29, 255),
        Some(if settings_focused {
            Color::from_rgba8(248, 248, 245, 255)
        } else {
            Color::from_rgba8(78, 128, 124, 210)
        }),
    );
    draw_text_centered(
        p,
        font,
        "Settings",
        238.0,
        top + 282.0,
        15.0,
        (225, 238, 236),
    );

    // Drag handle
    paint.set_color(Color::from_rgba8(110, 128, 130, 255));
    if let Some(r) = Rect::from_xywh(158., top + 324., 44., 3.) {
        p.fill_rect(r, &paint, Transform::identity(), None);
    }
}

fn draw_tile_icon(p: &mut Pixmap, hit: ShadeHit, cx: f32, cy: f32, col: Color) {
    match hit {
        ShadeHit::Wifi => {
            draw_arc(p, cx, cy + 7.0, 15.0, -0.14, 0.14, 2.2, col);
            draw_arc(p, cx, cy + 7.0, 9.5, -0.14, 0.14, 2.2, col);
            fill_circle(p, cx, cy + 7.0, 2.4, col);
        }
        ShadeHit::Bluetooth => {
            draw_line(p, cx, cy - 11.0, cx, cy + 11.0, 2.0, col);
            draw_line(p, cx, cy - 11.0, cx + 6.5, cy - 5.0, 2.0, col);
            draw_line(p, cx + 6.5, cy - 5.0, cx - 5.5, cy + 5.0, 2.0, col);
            draw_line(p, cx, cy + 11.0, cx + 6.5, cy + 5.0, 2.0, col);
            draw_line(p, cx + 6.5, cy + 5.0, cx - 5.5, cy - 5.0, 2.0, col);
        }
        ShadeHit::GpsHub => {
            draw_arc(p, cx, cy, 9.5, 0.0, 0.999, 2.0, col);
            draw_line(p, cx - 13.0, cy, cx - 7.5, cy, 1.8, col);
            draw_line(p, cx + 7.5, cy, cx + 13.0, cy, 1.8, col);
            draw_line(p, cx, cy - 13.0, cx, cy - 7.5, 1.8, col);
            draw_line(p, cx, cy + 7.5, cx, cy + 13.0, 1.8, col);
            fill_circle(p, cx, cy, 2.6, col);
        }
        ShadeHit::PowerSaver => {
            // Crisp lightning bolt
            draw_line(p, cx + 2.0, cy - 11.0, cx - 5.5, cy + 0.5, 2.3, col);
            draw_line(p, cx - 5.5, cy + 0.5, cx + 4.5, cy + 0.5, 2.3, col);
            draw_line(p, cx + 4.5, cy + 0.5, cx - 2.0, cy + 11.0, 2.3, col);
        }
        ShadeHit::Brightness | ShadeHit::Settings => {}
    }
}

fn draw_sun_icon(p: &mut Pixmap, cx: f32, cy: f32, col: Color) {
    draw_arc(p, cx, cy, 4.5, 0.0, 0.999, 1.8, col);
    for i in 0..8 {
        let a = (i as f32) * std::f32::consts::TAU / 8.0;
        draw_line(
            p,
            cx + 7.2 * a.cos(),
            cy + 7.2 * a.sin(),
            cx + 9.4 * a.cos(),
            cy + 9.4 * a.sin(),
            1.6,
            col,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::power::PowerState;

    #[test]
    fn hit_test_separates_all_six_controls_and_dead_zone() {
        assert_eq!(hit_test(180, 159), None); // center gap
        assert_eq!(hit_test(116, 118), Some(ShadeHit::Wifi));
        assert_eq!(hit_test(244, 118), Some(ShadeHit::Bluetooth));
        assert_eq!(hit_test(116, 200), Some(ShadeHit::GpsHub));
        assert_eq!(hit_test(244, 200), Some(ShadeHit::PowerSaver));
        assert_eq!(hit_test(122, 282), Some(ShadeHit::Brightness));
        assert_eq!(hit_test(238, 282), Some(ShadeHit::Settings));
    }

    #[test]
    fn release_reaches_target() {
        let s = Settle::new(120, true);
        assert_eq!(s.sample(s.start), (120, false));
        assert_eq!(s.sample(s.start + Duration::from_secs(1)), (360, true));
    }

    #[test]
    fn shade_draws_without_panicking() {
        let mut pix = Pixmap::new(360, 360).unwrap();
        let fonts = FontSet::empty();
        let power = PowerState {
            battery_pct: 75,
            battery_known: true,
            voltage_mv: 3920,
            ..PowerState::default()
        };
        draw(&mut pix, &fonts, 360, 110, &power, true, Some(2));
    }
}
