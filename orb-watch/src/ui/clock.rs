use crate::hw::power::PowerState;
use crate::ui::{draw_arc, draw_text_centered, ClockFace};
use chrono::{Local, Timelike};
use fontdue::Font;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub fn draw(
    pixmap: &mut Pixmap,
    font: Option<&Font>,
    face: ClockFace,
    power: &PowerState,
    status_banner: Option<&str>,
) {
    let now = Local::now();

    // Gentle ±6px OLED anti-burn-in pixel shift when always-on in dock mode
    let (dx, dy) = if power.docked {
        let m = now.minute() as i32;
        (((m % 5) - 2) as f32 * 3.0, (((m / 5) % 5) - 2) as f32 * 3.0)
    } else {
        (0.0, 0.0)
    };

    let cx = 180.0 + dx;
    let cy = 180.0 + dy;

    // Subtle outer battery / charging arc (also shifted gently in dock mode to avoid burn-in)
    let bat_frac = (power.battery_pct as f32) / 100.0;
    let ring_col = if power.docked {
        Color::from_rgba8(76, 217, 100, 220)
    } else if power.battery_pct <= 15 {
        Color::from_rgba8(230, 75, 60, 220)
    } else {
        Color::from_rgba8(90, 120, 160, 160)
    };
    draw_arc(pixmap, 180.0 + dx * 0.5, 180.0 + dy * 0.5, 167.0, 0.0, bat_frac, 4.0, ring_col);

    // Tiny Wi-Fi status dot at 12 o'clock
    let wifi_col = if power.wifi_up {
        Color::from_rgba8(80, 200, 255, 220)
    } else {
        Color::from_rgba8(90, 90, 90, 180)
    };
    draw_dot(pixmap, 180.0 + dx, 24.0 + dy, 4.0, wifi_col);

    match face {
        ClockFace::Digital => {
            let time_str = now.format("%H:%M").to_string();
            let date_str = now.format("%a %d %b").to_string().to_uppercase();
            draw_text_centered(pixmap, font, &time_str, cx, cy - 10.0, 84.0, (245, 245, 248));
            draw_text_centered(pixmap, font, &date_str, cx, cy + 56.0, 22.0, (150, 160, 175));

            let meta = if power.docked && power.charging_full {
                "DOCK FULL".to_string()
            } else if power.docked {
                format!("DOCK {}%", power.battery_pct)
            } else {
                format!("{}%", power.battery_pct)
            };
            draw_text_centered(pixmap, font, &meta, cx, cy + 92.0, 18.0, (110, 120, 130));
        }
        ClockFace::Analog => {
            draw_analog_hands(pixmap, cx, cy, now.hour(), now.minute(), now.second());
        }
    }

    if let Some(msg) = status_banner {
        draw_text_centered(pixmap, font, msg, 180.0, 315.0, 16.0, (240, 180, 70));
    }
}

fn draw_analog_hands(pixmap: &mut Pixmap, cx: f32, cy: f32, hour: u32, min: u32, sec: u32) {
    // 12 minimal hour ticks
    for i in 0..12 {
        let a = (i as f32) * std::f32::consts::TAU / 12.0 - std::f32::consts::FRAC_PI_2;
        let inner = if i % 3 == 0 { 134.0 } else { 144.0 };
        draw_line(
            pixmap,
            cx + inner * a.cos(),
            cy + inner * a.sin(),
            cx + 156.0 * a.cos(),
            cy + 156.0 * a.sin(),
            if i % 3 == 0 { 3.5 } else { 1.8 },
            Color::from_rgba8(140, 145, 155, 220),
        );
    }

    let h_frac = ((hour % 12) as f32 + (min as f32) / 60.0) / 12.0;
    let m_frac = (min as f32 + (sec as f32) / 60.0) / 60.0;
    let s_frac = (sec as f32) / 60.0;

    draw_hand(pixmap, cx, cy, h_frac, 82.0, 6.5, Color::from_rgba8(240, 240, 245, 255));
    draw_hand(pixmap, cx, cy, m_frac, 122.0, 4.0, Color::from_rgba8(240, 240, 245, 255));
    draw_hand(pixmap, cx, cy, s_frac, 134.0, 1.8, Color::from_rgba8(80, 195, 255, 230));
    draw_dot(pixmap, cx, cy, 5.5, Color::from_rgba8(240, 240, 245, 255));
}

fn draw_hand(pixmap: &mut Pixmap, cx: f32, cy: f32, frac: f32, len: f32, width: f32, color: Color) {
    let a = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
    draw_line(pixmap, cx, cy, cx + len * a.cos(), cy + len * a.sin(), width, color);
}

fn draw_line(pixmap: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: tiny_skia::LineCap::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_dot(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
    let Some(path) = PathBuilder::from_circle(cx, cy, radius) else { return };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, tiny_skia::FillRule::Winding, Transform::identity(), None);
}
