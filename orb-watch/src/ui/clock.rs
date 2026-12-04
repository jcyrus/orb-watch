use crate::hw::power::PowerState;
use crate::ui::{draw_text_centered, ClockFace, FontSet};
use chrono::{Local, Timelike};
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub fn draw(
    pixmap: &mut Pixmap,
    font: &FontSet,
    face: ClockFace,
    power: &PowerState,
    power_saver: bool,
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

    match face {
        ClockFace::Digital => {
            // Four fixed cells keep time centered across narrow and wide digits.
            let digits = [
                now.hour() / 10,
                now.hour() % 10,
                now.minute() / 10,
                now.minute() % 10,
            ];
            for (digit, offset) in digits.into_iter().zip([-111., -48., 48., 111.]) {
                let mut buf = [0u8; 4];
                let ch = char::from_digit(digit, 10).unwrap();
                draw_text_centered(
                    pixmap,
                    font,
                    ch.encode_utf8(&mut buf),
                    cx + offset,
                    cy - 12.,
                    100.,
                    (244, 239, 226),
                );
            }
            let teal = Color::from_rgba8(116, 197, 178, 255);
            for offset in [-25., 2.] {
                draw_dot(pixmap, cx, cy + offset, 4., teal);
            }
            let date = now.format("%a %d %b").to_string().to_uppercase();
            draw_text_centered(pixmap, font, &date, cx, cy + 59., 23., (188, 190, 181));
            if status_banner.is_none() && power.docked {
                let charge = if power.charging_full {
                    "CHARGED".into()
                } else if power.battery_known {
                    format!("CHARGING  {}%", power.battery_pct)
                } else {
                    "ON DOCK".into()
                };
                draw_text_centered(pixmap, font, &charge, cx, cy + 106., 16., (139, 169, 158));
            }
        }
        ClockFace::Analog => draw_analog_hands(pixmap, cx, cy, now.hour(), now.minute()),
    }

    if let Some(msg) = status_banner {
        draw_text_centered(pixmap, font, msg, cx, cy + 106.0, 16.0, (240, 180, 70));
    } else if power_saver && !power.docked && matches!(face, ClockFace::Digital) {
        draw_text_centered(pixmap, font, "SAVER", cx, cy + 106.0, 13.0, (246, 193, 111));
    }

    // Subtle network indicator dot near top of dial (teal=Wi-Fi, sky-blue=BLE tether, amber=Saver)
    let net_dot = if power.wifi_up {
        Some(Color::from_rgba8(116, 197, 178, 255))
    } else if power.ble_up {
        Some(Color::from_rgba8(96, 175, 255, 255))
    } else if power_saver {
        Some(Color::from_rgba8(246, 193, 111, 220))
    } else {
        None
    };
    if let Some(color) = net_dot {
        let dot_y = if matches!(face, ClockFace::Digital) {
            cy - 118.0
        } else {
            cy + 52.0
        };
        draw_dot(pixmap, cx, dot_y, 3.5, color);
    }
}

fn draw_analog_hands(pixmap: &mut Pixmap, cx: f32, cy: f32, hour: u32, min: u32) {
    // 12 minimal hour ticks
    for i in 0..12 {
        let a = (i as f32) * std::f32::consts::TAU / 12.0 - std::f32::consts::FRAC_PI_2;
        let inner = if i % 3 == 0 { 132.0 } else { 146.0 };
        draw_line(
            pixmap,
            cx + inner * a.cos(),
            cy + inner * a.sin(),
            cx + 156.0 * a.cos(),
            cy + 156.0 * a.sin(),
            if i % 3 == 0 { 5.0 } else { 2.5 },
            if i == 0 {
                Color::from_rgba8(116, 197, 178, 255)
            } else if i % 3 == 0 {
                Color::from_rgba8(215, 209, 194, 255)
            } else {
                Color::from_rgba8(143, 146, 135, 255)
            },
        );
    }

    let h_frac = ((hour % 12) as f32 + (min as f32) / 60.0) / 12.0;
    let ivory = Color::from_rgba8(244, 239, 226, 255);
    draw_hand(pixmap, cx, cy, h_frac, 78., 10., ivory);
    draw_hand(pixmap, cx, cy, min as f32 / 60., 125., 4.5, ivory);
    draw_dot(pixmap, cx, cy, 7., ivory);
    draw_dot(pixmap, cx, cy, 2.5, Color::BLACK);
}

fn draw_hand(pixmap: &mut Pixmap, cx: f32, cy: f32, frac: f32, len: f32, width: f32, color: Color) {
    let a = frac * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
    draw_line(
        pixmap,
        cx,
        cy,
        cx + len * a.cos(),
        cy + len * a.sin(),
        width,
        color,
    );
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
    let Some(path) = PathBuilder::from_circle(cx, cy, radius) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        Transform::identity(),
        None,
    );
}
