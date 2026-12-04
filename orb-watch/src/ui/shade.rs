//! Quick settings geometry in logical framebuffer coordinates.
use super::{draw_arc, draw_text_centered, FontSet};
use std::time::{Duration, Instant};
use tiny_skia::{Color, Paint, Pixmap, Rect, Transform};

pub const HEIGHT: i32 = 360;
pub fn shortcut(x: i32, y: i32) -> Option<usize> {
    match (x, y) {
        (48..=174, 81..=196) => Some(2),
        (186..=312, 81..=196) => Some(4),
        (56..=304, 204..=255) => Some(0),
        (84..=276, 258..=311) => Some(5),
        _ => None,
    }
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
    volume: u32,
    power: &crate::hw::power::PowerState,
) {
    let top = (reveal - HEIGHT) as f32;
    let mut paint = Paint::default();
    let mut rect = |x, y, w, h, color| {
        paint.set_color(color);
        if let Some(r) = Rect::from_xywh(x, y + top, w, h) {
            p.fill_rect(r, &paint, Transform::identity(), None);
        }
    };
    rect(0., 0., 360., 360., Color::from_rgba8(5, 10, 12, 255));
    rect(84., 203., 192., 1., Color::from_rgba8(45, 58, 60, 255));
    rect(100., 257., 160., 1., Color::from_rgba8(45, 58, 60, 255));
    rect(158., 324., 44., 3., Color::from_rgba8(130, 151, 152, 255));
    draw_text_centered(
        p,
        font,
        "Quick settings",
        180.,
        top + 54.,
        22.,
        (198, 215, 213),
    );
    if power.battery_known {
        draw_text_centered(
            p,
            font,
            &format!("Battery {}%", power.battery_pct),
            180.,
            top + 78.,
            15.,
            (155, 180, 172),
        );
    }
    for (x, label, value, fraction, color) in [
        (
            111.,
            "Brightness",
            (bright * 100 + 127) / 255,
            bright as f32 / 255.,
            Color::from_rgba8(246, 193, 111, 255),
        ),
        (
            249.,
            "Volume",
            volume,
            volume as f32 / 150.,
            Color::from_rgba8(110, 215, 194, 255),
        ),
    ] {
        draw_arc(
            p,
            x,
            top + 132.,
            49.,
            -0.37,
            0.37,
            5.,
            Color::from_rgba8(41, 56, 58, 255),
        );
        draw_arc(
            p,
            x,
            top + 132.,
            49.,
            -0.37,
            -0.37 + 0.74 * fraction.clamp(0., 1.),
            5.,
            color,
        );
        draw_text_centered(
            p,
            font,
            &format!("{value}%"),
            x,
            top + 132.,
            27.,
            (245, 247, 244),
        );
        draw_text_centered(p, font, label, x, top + 180., 18., (199, 212, 209));
    }
    let (net_title, net_status, net_color) = if power.wifi_up {
        ("Wi-Fi", "Connected", (158, 202, 191))
    } else if power.ble_up {
        ("Bluetooth", "Tethered", (96, 175, 255))
    } else if !crate::wifi::is_enabled() {
        ("Wi-Fi", "Off", (158, 202, 191))
    } else {
        ("Wi-Fi", "Offline", (158, 202, 191))
    };
    draw_text_centered(p, font, net_title, 115., top + 229., 21., (242, 245, 240));
    draw_text_centered(
        p,
        font,
        net_status,
        221.,
        top + 229.,
        18.,
        net_color,
    );
    draw_text_centered(
        p,
        font,
        "Full settings",
        180.,
        top + 284.,
        21.,
        (232, 240, 235),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dial_gap_is_inactive() {
        assert_eq!(shortcut(180, 130), None);
        assert_eq!(shortcut(111, 130), Some(2));
        assert_eq!(shortcut(249, 130), Some(4));
        assert_eq!(shortcut(180, 230), Some(0));
        assert_eq!(shortcut(180, 280), Some(5));
    }
    #[test]
    fn release_reaches_target() {
        let s = Settle::new(120, true);
        assert_eq!(s.sample(s.start), (120, false));
        assert_eq!(s.sample(s.start + Duration::from_secs(1)), (360, true));
    }
}
