//! Watchfaces: "Observer" analog (Bauhaus sector dial, hollow Dauphine hands, 6h date,
//! battery arc) and "Telemetry" digital (60-min live pip bezel, chamfered split-flap
//! digits, link capsule, 10-cell battery bar). Pure #000 ground; everything stays inside
//! r ≤ 166 so the ±6px dock anti-burn-in shift never clips.

use crate::hw::power::PowerState;
use crate::ui::{draw_text_tracked, ClockFace, FontSet, TextAlign};
use chrono::{DateTime, Datelike, Local, Timelike};
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform,
};

const KAPPA: f32 = 0.552_284_8;
const LOW_BATTERY_PCT: u8 = 15;

const TEAL: (u8, u8, u8) = (116, 197, 178);
const BLE_BLUE: (u8, u8, u8) = (96, 175, 255);
const AMBER: (u8, u8, u8) = (246, 193, 111);
const VERMILION: (u8, u8, u8) = (232, 93, 63);
const IVORY: (u8, u8, u8) = (244, 239, 226);
const BANNER: (u8, u8, u8) = (240, 180, 70);

const AOD_PRIMARY: (u8, u8, u8) = (148, 146, 138);
const AOD_SECONDARY: (u8, u8, u8) = (108, 114, 110);
const AOD_DIM: (u8, u8, u8) = (72, 78, 76);
const AOD_LOW_BAT: (u8, u8, u8) = (168, 82, 62);
const AOD_LOW_BATTERY_PCT: u8 = 20;

#[allow(clippy::too_many_arguments)]
pub fn draw(
    pixmap: &mut Pixmap,
    font: &FontSet,
    medium: &FontSet,
    face: ClockFace,
    power: &PowerState,
    power_saver: bool,
    status_banner: Option<&str>,
    aod: bool,
) {
    draw_at(pixmap, font, medium, face, power, power_saver, status_banner, aod, &Local::now());
}

#[allow(clippy::too_many_arguments)]
fn draw_at(
    pixmap: &mut Pixmap,
    font: &FontSet,
    medium: &FontSet,
    face: ClockFace,
    power: &PowerState,
    power_saver: bool,
    status_banner: Option<&str>,
    aod: bool,
    now: &DateTime<Local>,
) {
    // Gentle ±6px OLED anti-burn-in pixel shift when always-on in dock or wrist AOD mode
    let (dx, dy) = if power.docked || aod {
        let m = now.minute() as i32;
        (((m % 5) - 2) as f32 * 3.0, (((m / 5) % 5) - 2) as f32 * 3.0)
    } else {
        (0.0, 0.0)
    };

    let f = Faces {
        regular: font,
        medium,
        cx: 180.0 + dx,
        cy: 180.0 + dy,
        power,
        power_saver,
        status_banner,
    };
    match (face, aod) {
        (ClockFace::Analog, true) => f.observer_aod(pixmap, now),
        (ClockFace::Digital, true) => f.telemetry_aod(pixmap, now),
        (ClockFace::Analog, false) => f.observer(pixmap, now),
        (ClockFace::Digital, false) => f.telemetry(pixmap, now),
    }
}

struct Faces<'a> {
    regular: &'a FontSet,
    medium: &'a FontSet,
    cx: f32,
    cy: f32,
    power: &'a PowerState,
    power_saver: bool,
    status_banner: Option<&'a str>,
}

impl Faces<'_> {
    fn battery_low(&self) -> bool {
        self.power.battery_known && self.power.battery_pct <= LOW_BATTERY_PCT && !self.power.docked
    }

    /// Dock charge caption, matching the previous face's wording.
    fn charge_label(&self) -> String {
        if self.power.charging_full {
            "CHARGED".into()
        } else if self.power.battery_known {
            format!("CHG {}%", self.power.battery_pct)
        } else {
            "ON DOCK".into()
        }
    }

    /// Link colour: teal = Wi-Fi, sky blue = BLE tether, amber = Power Saver with no link.
    fn link(&self) -> Option<(&'static str, (u8, u8, u8))> {
        if self.power.wifi_up {
            Some(("WIFI", TEAL))
        } else if self.power.ble_up {
            Some(("BLE", BLE_BLUE))
        } else if self.power_saver {
            Some(("SAVE", AMBER))
        } else {
            None
        }
    }

    // ========================================================================
    // ANALOG — OBSERVER
    // ========================================================================

    fn observer(&self, pixmap: &mut Pixmap, now: &DateTime<Local>) {
        let (cx, cy) = (self.cx, self.cy);

        // 1. Architectural crosshair stubs inside the inner sector
        for a in [0.0, FRAC_PI_2, PI, 3.0 * FRAC_PI_2] {
            line(
                pixmap,
                (cx + 26.0 * a.cos(), cy + 26.0 * a.sin()),
                (cx + 46.0 * a.cos(), cy + 46.0 * a.sin()),
                1.0,
                c(32, 39, 37),
                LineCap::Butt,
            );
        }

        // 2. Inner sector hairline ring
        stroke_circle(pixmap, cx, cy, 110.0, 1.0, c(36, 42, 40));

        // 3. Outer 60-minute railway track (r = 156..165)
        for m in 0..60 {
            let a = m as f32 * TAU / 60.0 - FRAC_PI_2;
            let (r0, w, col) = if m % 5 == 0 {
                let col = if m == 0 { rgb(TEAL) } else { c(142, 148, 142) };
                (156.0, if m % 15 == 0 { 1.8 } else { 1.4 }, col)
            } else {
                (160.0, 1.0, c(52, 60, 56))
            };
            line(
                pixmap,
                (cx + r0 * a.cos(), cy + r0 * a.sin()),
                (cx + 165.0 * a.cos(), cy + 165.0 * a.sin()),
                w,
                col,
                LineCap::Butt,
            );
        }

        // 4. Numerals at 12/3/9, twin teal batons at 12, tapered batons elsewhere
        let numeral = (238, 232, 219);
        for h in 0..12 {
            let a = h as f32 * TAU / 12.0 - FRAC_PI_2;
            match h {
                0 => {
                    for off in [-3.4, 3.4] {
                        fill_poly(
                            pixmap,
                            &[
                                hand_pt(cx, cy, a, 152.0, off - 1.1),
                                hand_pt(cx, cy, a, 152.0, off + 1.1),
                                hand_pt(cx, cy, a, 166.0, off + 1.1),
                                hand_pt(cx, cy, a, 166.0, off - 1.1),
                            ],
                            rgb(TEAL),
                        );
                    }
                    text(pixmap, self.medium, "12", cx, cy - 134.0, 20.0, numeral, TextAlign::Center, 0.5);
                }
                3 => text(pixmap, self.medium, "3", cx + 135.0, cy, 20.0, numeral, TextAlign::Center, 0.0),
                9 => text(pixmap, self.medium, "9", cx - 135.0, cy, 20.0, numeral, TextAlign::Center, 0.0),
                6 => fill_poly(
                    pixmap,
                    &[
                        hand_pt(cx, cy, a, 146.0, -1.5),
                        hand_pt(cx, cy, a, 146.0, 1.5),
                        hand_pt(cx, cy, a, 155.0, 2.2),
                        hand_pt(cx, cy, a, 155.0, -2.2),
                    ],
                    c(195, 192, 182),
                ),
                _ => fill_poly(
                    pixmap,
                    &[
                        hand_pt(cx, cy, a, 138.0, -1.3),
                        hand_pt(cx, cy, a, 138.0, 1.3),
                        hand_pt(cx, cy, a, 153.0, 2.4),
                        hand_pt(cx, cy, a, 153.0, -2.4),
                    ],
                    c(210, 206, 196),
                ),
            }
        }

        // 5. Battery reserve micro-arc on the inner ring (7–8 o'clock)
        let (bat_start, bat_end) = (0.58, 0.72);
        arc(pixmap, cx, cy, 110.0, bat_start, bat_end, 3.0, c(28, 36, 34));
        if self.power.battery_known {
            let frac = (self.power.battery_pct as f32 / 100.0).clamp(0.03, 1.0);
            let col = if self.battery_low() { rgb(VERMILION) } else { rgb(TEAL) };
            arc(pixmap, cx, cy, 110.0, bat_start, bat_start + (bat_end - bat_start) * frac, 3.0, col);
            if !self.power.docked {
                text(
                    pixmap,
                    self.regular,
                    &format!("{}%", self.power.battery_pct),
                    cx - 52.0,
                    cy + 65.0,
                    11.0,
                    (142, 166, 158),
                    TextAlign::Center,
                    0.4,
                );
            }
        }

        // 6. 6 o'clock weekday + recessed date aperture
        let weekday = now.format("%a").to_string().to_uppercase();
        text(pixmap, self.medium, &weekday, cx, cy + 45.0, 11.0, (142, 150, 146), TextAlign::Center, 1.2);
        stroke_rounded_rect(pixmap, cx, cy + 68.0, 34.0, 24.0, 4.0, 1.2, c(82, 94, 90));
        text(
            pixmap,
            self.medium,
            &format!("{:02}", now.day()),
            cx,
            cy + 68.0,
            15.0,
            (240, 236, 224),
            TextAlign::Center,
            0.5,
        );

        // Bottom caption: status banner > dock charge > saver hint
        if let Some(msg) = self.status_banner {
            text(pixmap, self.medium, msg, cx, cy + 96.0, 11.0, BANNER, TextAlign::Center, 0.8);
        } else if self.power.docked {
            text(pixmap, self.medium, &self.charge_label(), cx, cy + 95.0, 10.5, TEAL, TextAlign::Center, 0.8);
        }

        if let Some((_, col)) = self.link() {
            fill_circle(pixmap, cx, cy - 114.0, 2.4, rgb(col));
        }

        // 7. Two-facet hollow-spine Dauphine hands
        let h_frac = ((now.hour() % 12) as f32 + now.minute() as f32 / 60.0) / 12.0;
        let m_frac = now.minute() as f32 / 60.0;
        dauphine_hand(pixmap, cx, cy, h_frac * TAU - FRAC_PI_2, 86.0, 17.0, 7.6);
        dauphine_hand(pixmap, cx, cy, m_frac * TAU - FRAC_PI_2, 134.0, 21.0, 5.4);

        // 8. Layered pinion
        fill_circle(pixmap, cx, cy, 6.5, rgb(IVORY));
        fill_circle(pixmap, cx, cy, 4.2, Color::BLACK);
        fill_circle(pixmap, cx, cy, 2.0, rgb(TEAL));
    }

    // ========================================================================
    // DIGITAL — TELEMETRY
    // ========================================================================

    fn telemetry(&self, pixmap: &mut Pixmap, now: &DateTime<Local>) {
        let (cx, cy) = (self.cx, self.cy);
        let minute = now.minute();
        let hour = now.hour();

        // 1. 60-minute micro-bezel; only the current minute pip is lit vermilion
        for m in 0..60u32 {
            let a = m as f32 * TAU / 60.0 - FRAC_PI_2;
            let (r0, r1, w, col, cap) = if m == minute {
                (154.0, 166.0, 3.0, rgb(VERMILION), LineCap::Round)
            } else if m % 5 == 0 {
                (158.0, 165.0, 1.4, c(72, 82, 86), LineCap::Butt)
            } else {
                (161.0, 165.0, 1.0, c(34, 41, 44), LineCap::Butt)
            };
            line(
                pixmap,
                (cx + r0 * a.cos(), cy + r0 * a.sin()),
                (cx + r1 * a.cos(), cy + r1 * a.sin()),
                w,
                col,
                cap,
            );
        }

        // 2. Hairlines bounding the three-zone grid
        let rule = c(38, 48, 52);
        line(pixmap, (cx - 108.0, cy - 64.0), (cx + 108.0, cy - 64.0), 1.0, rule, LineCap::Butt);
        line(pixmap, (cx - 108.0, cy + 54.0), (cx + 108.0, cy + 54.0), 1.0, rule, LineCap::Butt);

        // 3. Top zone: date + link capsule
        let date = now.format("%a %d %b").to_string().to_uppercase();
        text(pixmap, self.medium, &date, cx - 100.0, cy - 86.0, 14.0, (182, 190, 186), TextAlign::Left, 1.0);
        if let Some((label, col)) = self.link() {
            stroke_rounded_rect(pixmap, cx + 77.0, cy - 86.0, 46.0, 20.0, 10.0, 1.1, rgb(col));
            text(pixmap, self.medium, label, cx + 77.0, cy - 86.0, 10.5, col, TextAlign::Center, 0.8);
        }

        // 4. Hero zone: chamfered digits HH:MM with vermilion colon bars + split-flap slit
        let digit_y = cy - 5.0;
        let (dw, dh, sw) = (40.0, 74.0, 6.2);
        let silver = c(200, 208, 204);
        telemetry_digit(pixmap, hour / 10, cx - 88.0, digit_y, dw, dh, sw, rgb(IVORY));
        telemetry_digit(pixmap, hour % 10, cx - 34.0, digit_y, dw, dh, sw, rgb(IVORY));
        fill_rounded_rect(pixmap, cx, digit_y - 14.0, 4.5, 11.0, 2.0, rgb(VERMILION));
        fill_rounded_rect(pixmap, cx, digit_y + 14.0, 4.5, 11.0, 2.0, rgb(VERMILION));
        telemetry_digit(pixmap, minute / 10, cx + 34.0, digit_y, dw, dh, sw, silver);
        telemetry_digit(pixmap, minute % 10, cx + 88.0, digit_y, dw, dh, sw, silver);
        line(pixmap, (cx - 115.0, digit_y), (cx + 115.0, digit_y), 1.2, Color::BLACK, LineCap::Butt);

        // 5. Bottom zone: 10-cell battery bar + readout
        let bar_y = cy + 78.0;
        let lit_cells = if self.power.battery_known {
            (self.power.battery_pct as usize + 5) / 10
        } else {
            0
        };
        let cell_col = if self.battery_low() { rgb(VERMILION) } else { rgb(TEAL) };
        for i in 0..10 {
            let bx = cx - 96.0 + i as f32 * 11.0;
            if i < lit_cells {
                fill_rounded_rect(pixmap, bx, bar_y, 7.2, 13.0, 1.5, cell_col);
            } else {
                stroke_rounded_rect(pixmap, bx, bar_y, 7.2, 13.0, 1.5, 1.0, c(52, 62, 66));
            }
        }
        let (bat_text, bat_rgb) = if self.power.docked {
            (self.charge_label(), TEAL)
        } else if self.power.battery_known {
            (format!("{}%", self.power.battery_pct), (196, 204, 200))
        } else {
            ("--%".to_string(), (196, 204, 200))
        };
        text(pixmap, self.medium, &bat_text, cx + 100.0, bar_y, 13.5, bat_rgb, TextAlign::Right, 0.6);

        // Below the grid: status banner, or SAVER when the capsule is busy showing a link
        if let Some(msg) = self.status_banner {
            text(pixmap, self.medium, msg, cx, cy + 108.0, 12.0, BANNER, TextAlign::Center, 0.8);
        } else if self.power_saver && !self.power.docked && self.power.net_up() {
            text(pixmap, self.medium, "SAVER", cx, cy + 108.0, 11.0, AMBER, TextAlign::Center, 1.2);
        }
    }

    // ========================================================================
    // ALWAYS-ON DISPLAY — ULTRA-SPARSE (<5% OPR)
    // ========================================================================

    fn observer_aod(&self, pixmap: &mut Pixmap, now: &DateTime<Local>) {
        let (cx, cy) = (self.cx, self.cy);

        // 1. Minimal cardinal ticks only (twin ticks at 12, single at 3/6/9)
        for h in [0u32, 3, 6, 9] {
            let a = h as f32 * TAU / 12.0 - FRAC_PI_2;
            if h == 0 {
                for off in [-3.2f32, 3.2] {
                    line(
                        pixmap,
                        hand_pt(cx, cy, a, 152.0, off),
                        hand_pt(cx, cy, a, 162.0, off),
                        1.5,
                        rgb(AOD_SECONDARY),
                        LineCap::Butt,
                    );
                }
            } else {
                line(
                    pixmap,
                    hand_pt(cx, cy, a, 152.0, 0.0),
                    hand_pt(cx, cy, a, 162.0, 0.0),
                    1.5,
                    rgb(AOD_DIM),
                    LineCap::Butt,
                );
            }
        }

        // 2. Low-battery whisper only when approaching auto-off threshold (16-20%)
        if self.power.battery_known && self.power.battery_pct <= AOD_LOW_BATTERY_PCT {
            text(
                pixmap,
                self.regular,
                &format!("{}%", self.power.battery_pct),
                cx,
                cy + 84.0,
                11.0,
                AOD_LOW_BAT,
                TextAlign::Center,
                0.6,
            );
        }

        // 3. Hollow outline-only Dauphine hands (zero fill keeps OPR ~2%)
        let h_frac = ((now.hour() % 12) as f32 + now.minute() as f32 / 60.0) / 12.0;
        let m_frac = now.minute() as f32 / 60.0;
        dauphine_hand_outline(pixmap, cx, cy, h_frac * TAU - FRAC_PI_2, 86.0, 17.0, 7.2, 1.7, rgb(AOD_SECONDARY));
        dauphine_hand_outline(pixmap, cx, cy, m_frac * TAU - FRAC_PI_2, 132.0, 20.0, 5.2, 1.7, rgb(AOD_PRIMARY));

        // 4. Hollow center pinion
        fill_circle(pixmap, cx, cy, 4.5, Color::BLACK);
        stroke_circle(pixmap, cx, cy, 4.5, 1.5, rgb(AOD_PRIMARY));
    }

    fn telemetry_aod(&self, pixmap: &mut Pixmap, now: &DateTime<Local>) {
        let (cx, cy) = (self.cx, self.cy);
        let minute = now.minute();
        let hour = now.hour();

        // 1. Thin-stroke chamfered digits (2.6 px stroke vs 6.2 px active)
        let digit_y = cy - 10.0;
        let (dw, dh, sw) = (40.0, 74.0, 2.6);
        telemetry_digit(pixmap, hour / 10, cx - 88.0, digit_y, dw, dh, sw, rgb(AOD_PRIMARY));
        telemetry_digit(pixmap, hour % 10, cx - 34.0, digit_y, dw, dh, sw, rgb(AOD_PRIMARY));
        line(pixmap, (cx, digit_y - 18.0), (cx, digit_y - 10.0), 2.4, rgb(AOD_DIM), LineCap::Round);
        line(pixmap, (cx, digit_y + 10.0), (cx, digit_y + 18.0), 2.4, rgb(AOD_DIM), LineCap::Round);
        telemetry_digit(pixmap, minute / 10, cx + 34.0, digit_y, dw, dh, sw, rgb(AOD_SECONDARY));
        telemetry_digit(pixmap, minute % 10, cx + 88.0, digit_y, dw, dh, sw, rgb(AOD_SECONDARY));

        // 2. Compact muted date
        let date = now.format("%a %d").to_string().to_uppercase();
        text(pixmap, self.medium, &date, cx, cy + 48.0, 12.0, AOD_DIM, TextAlign::Center, 1.2);

        // 3. Low-battery whisper only when approaching auto-off threshold (16-20%)
        if self.power.battery_known && self.power.battery_pct <= AOD_LOW_BATTERY_PCT {
            text(
                pixmap,
                self.regular,
                &format!("{}%", self.power.battery_pct),
                cx,
                cy + 74.0,
                11.0,
                AOD_LOW_BAT,
                TextAlign::Center,
                0.6,
            );
        }
    }
}

// ============================================================================
// Glyph + hand geometry
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn dauphine_hand_outline(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    angle: f32,
    len: f32,
    tail: f32,
    half_w: f32,
    stroke_w: f32,
    color: Color,
) {
    let tip = hand_pt(cx, cy, angle, len, 0.0);
    let left_sh = hand_pt(cx, cy, angle, 12.0, -half_w);
    let butt = hand_pt(cx, cy, angle, -tail, 0.0);
    let right_sh = hand_pt(cx, cy, angle, 12.0, half_w);

    let mut pb = PathBuilder::new();
    pb.move_to(tip.0, tip.1);
    pb.line_to(left_sh.0, left_sh.1);
    pb.line_to(butt.0, butt.1);
    pb.line_to(right_sh.0, right_sh.1);
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint(Color::BLACK), FillRule::Winding, Transform::identity(), None);
        let stroke = Stroke {
            width: stroke_w,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    }
}

fn dauphine_hand(pixmap: &mut Pixmap, cx: f32, cy: f32, angle: f32, len: f32, tail: f32, half_w: f32) {
    let tip = hand_pt(cx, cy, angle, len, 0.0);
    let butt = hand_pt(cx, cy, angle, -tail, 0.0);
    let left_sh = hand_pt(cx, cy, angle, 12.0, -half_w);
    let right_sh = hand_pt(cx, cy, angle, 12.0, half_w);
    let spine_tip = hand_pt(cx, cy, angle, len - 4.0, 0.0);
    let spine_butt = hand_pt(cx, cy, angle, -tail + 4.0, 0.0);

    // Bright ivory facet + cool titanium facet
    fill_poly(pixmap, &[tip, left_sh, butt, spine_butt], rgb(IVORY));
    fill_poly(pixmap, &[tip, spine_tip, butt, right_sh], c(146, 154, 150));

    // Hollow black diamond cut-out keeps the lit OLED area low
    fill_poly(
        pixmap,
        &[
            hand_pt(cx, cy, angle, len * 0.70, 0.0),
            hand_pt(cx, cy, angle, 14.0, half_w * 0.50),
            hand_pt(cx, cy, angle, 4.0, 0.0),
            hand_pt(cx, cy, angle, 14.0, -half_w * 0.50),
        ],
        Color::BLACK,
    );
}

/// Chamfered single-stroke technical digit in a `w`×`h` cell centred on (`cx`, `cy`).
#[allow(clippy::too_many_arguments)]
fn telemetry_digit(pixmap: &mut Pixmap, digit: u32, cx: f32, cy: f32, w: f32, h: f32, stroke_w: f32, color: Color) {
    let x0 = cx - w * 0.5;
    let y0 = cy - h * 0.5;
    let px = |u: f32| x0 + u * w;
    let py = |v: f32| y0 + v * h;
    let mut pb = PathBuilder::new();

    let chamfer_rect = |pb: &mut PathBuilder, u0: f32, v0: f32, u1: f32, v1: f32| {
        let cu = 0.22 * (u1 - u0);
        let cv = 0.22 * 0.6 * (v1 - v0);
        pb.move_to(px(u0 + cu), py(v0));
        pb.line_to(px(u1 - cu), py(v0));
        pb.line_to(px(u1), py(v0 + cv));
        pb.line_to(px(u1), py(v1 - cv));
        pb.line_to(px(u1 - cu), py(v1));
        pb.line_to(px(u0 + cu), py(v1));
        pb.line_to(px(u0), py(v1 - cv));
        pb.line_to(px(u0), py(v0 + cv));
        pb.close();
    };
    let polyline = |pb: &mut PathBuilder, pts: &[(f32, f32)]| {
        pb.move_to(px(pts[0].0), py(pts[0].1));
        for &(u, v) in &pts[1..] {
            pb.line_to(px(u), py(v));
        }
    };

    match digit {
        0 => chamfer_rect(&mut pb, 0.08, 0.04, 0.92, 0.96),
        1 => {
            polyline(&mut pb, &[(0.24, 0.20), (0.56, 0.04), (0.56, 0.96)]);
            polyline(&mut pb, &[(0.22, 0.96), (0.84, 0.96)]);
        }
        2 => polyline(
            &mut pb,
            &[(0.10, 0.22), (0.26, 0.04), (0.76, 0.04), (0.92, 0.18), (0.92, 0.38), (0.10, 0.84), (0.10, 0.96), (0.94, 0.96)],
        ),
        3 => {
            polyline(
                &mut pb,
                &[(0.10, 0.14), (0.24, 0.04), (0.78, 0.04), (0.92, 0.16), (0.92, 0.40), (0.76, 0.49), (0.34, 0.49)],
            );
            polyline(
                &mut pb,
                &[(0.76, 0.49), (0.92, 0.58), (0.92, 0.84), (0.78, 0.96), (0.24, 0.96), (0.10, 0.86)],
            );
        }
        4 => polyline(&mut pb, &[(0.74, 0.96), (0.74, 0.04), (0.10, 0.64), (0.94, 0.64)]),
        5 => polyline(
            &mut pb,
            &[(0.90, 0.04), (0.14, 0.04), (0.14, 0.45), (0.76, 0.45), (0.92, 0.57), (0.92, 0.84), (0.76, 0.96), (0.22, 0.96), (0.10, 0.86)],
        ),
        6 => polyline(
            &mut pb,
            &[
                (0.86, 0.14), (0.74, 0.04), (0.26, 0.04), (0.08, 0.18), (0.08, 0.84), (0.24, 0.96),
                (0.76, 0.96), (0.92, 0.84), (0.92, 0.58), (0.76, 0.47), (0.08, 0.47),
            ],
        ),
        7 => polyline(&mut pb, &[(0.08, 0.04), (0.92, 0.04), (0.92, 0.16), (0.44, 0.96)]),
        8 => {
            chamfer_rect(&mut pb, 0.08, 0.04, 0.92, 0.96);
            polyline(&mut pb, &[(0.10, 0.49), (0.90, 0.49)]);
        }
        9 => polyline(
            &mut pb,
            &[
                (0.14, 0.86), (0.26, 0.96), (0.76, 0.96), (0.92, 0.82), (0.92, 0.16), (0.76, 0.04),
                (0.24, 0.04), (0.08, 0.16), (0.08, 0.42), (0.24, 0.53), (0.92, 0.53),
            ],
        ),
        _ => return,
    }

    let Some(path) = pb.finish() else { return };
    let stroke = Stroke {
        width: stroke_w,
        line_cap: LineCap::Round,
        line_join: LineJoin::Bevel,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
}

// ============================================================================
// Drawing primitives
// ============================================================================

fn c(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgba8(r, g, b, 255)
}

fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    c(r, g, b)
}

fn paint(color: Color) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(color);
    p.anti_alias = true;
    p
}

#[allow(clippy::too_many_arguments)]
fn text(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    s: &str,
    x: f32,
    cy: f32,
    px: f32,
    color: (u8, u8, u8),
    align: TextAlign,
    tracking: f32,
) {
    draw_text_tracked(pixmap, fonts, s, x, cy, px, color, align, tracking);
}

/// Polar offset relative to a hand angle: `along` the axis, `perp` to its right.
fn hand_pt(cx: f32, cy: f32, angle: f32, along: f32, perp: f32) -> (f32, f32) {
    let (sin_a, cos_a) = angle.sin_cos();
    (cx + along * cos_a - perp * sin_a, cy + along * sin_a + perp * cos_a)
}

fn line(pixmap: &mut Pixmap, a: (f32, f32), b: (f32, f32), width: f32, color: Color, cap: LineCap) {
    let mut pb = PathBuilder::new();
    pb.move_to(a.0, a.1);
    pb.line_to(b.0, b.1);
    let Some(path) = pb.finish() else { return };
    let stroke = Stroke {
        width,
        line_cap: cap,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
        pixmap.fill_path(&path, &paint(color), FillRule::Winding, Transform::identity(), None);
    }
}

fn stroke_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, width: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    }
}

/// Round-capped arc from `start` to `end` (fractions of a turn, 0 = 12 o'clock, clockwise).
#[allow(clippy::too_many_arguments)]
fn arc(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, start: f32, end: f32, width: f32, color: Color) {
    let span = end - start;
    if span.abs() <= 0.0005 {
        return;
    }
    let steps = ((span.abs() * 144.0).ceil() as usize).max(6);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = (start + span * i as f32 / steps as f32) * TAU - FRAC_PI_2;
        let (x, y) = (cx + radius * a.cos(), cy + radius * a.sin());
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    let Some(path) = pb.finish() else { return };
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
}

fn fill_poly(pixmap: &mut Pixmap, pts: &[(f32, f32)], color: Color) {
    if pts.len() < 3 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    for &(x, y) in &pts[1..] {
        pb.line_to(x, y);
    }
    pb.close();
    if let Some(path) = pb.finish() {
        pixmap.fill_path(&path, &paint(color), FillRule::Winding, Transform::identity(), None);
    }
}

fn rounded_rect_path(cx: f32, cy: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let (x, y) = (cx - w * 0.5, cy - h * 0.5);
    let r = r.min(w * 0.5).min(h * 0.5);
    let k = r * KAPPA;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(pixmap: &mut Pixmap, cx: f32, cy: f32, w: f32, h: f32, r: f32, stroke_w: f32, color: Color) {
    if let Some(path) = rounded_rect_path(cx, cy, w, h, r) {
        let stroke = Stroke {
            width: stroke_w,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    }
}

fn fill_rounded_rect(pixmap: &mut Pixmap, cx: f32, cy: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(path) = rounded_rect_path(cx, cy, w, h, r) {
        pixmap.fill_path(&path, &paint(color), FillRule::Winding, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_time(hour: u32, min: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 29, hour, min, 0)
            .single()
            .expect("valid local datetime")
    }

    fn lit_pixel_ratio(pixmap: &Pixmap) -> f32 {
        let data = pixmap.data();
        let mut lit = 0usize;
        for px in data.chunks_exact(4) {
            if px[0] > 0 || px[1] > 0 || px[2] > 0 {
                lit += 1;
            }
        }
        let circle_area = PI * 180.0 * 180.0;
        lit as f32 / circle_area
    }

    #[test]
    fn aod_faces_stay_below_five_percent_lit_pixels() {
        let fonts = FontSet::empty();
        let power = PowerState {
            battery_known: true,
            battery_pct: 65,
            ..PowerState::default()
        };
        for face in [ClockFace::Analog, ClockFace::Digital] {
            for (h, m) in [(8, 8), (12, 30), (10, 10), (23, 59)] {
                let mut pm = Pixmap::new(360, 360).expect("pixmap");
                pm.fill(Color::BLACK);
                draw_at(&mut pm, &fonts, &fonts, face, &power, false, None, true, &sample_time(h, m));
                let ratio = lit_pixel_ratio(&pm);
                assert!(
                    ratio < 0.055,
                    "{face:?} AOD at {h:02}:{m:02} exceeded 5.5% OPR: {:.2}%",
                    ratio * 100.0
                );
            }
        }
    }

    #[test]
    fn aod_pixel_shift_stays_within_circular_bounds() {
        let fonts = FontSet::empty();
        let power = PowerState {
            battery_known: true,
            battery_pct: 18,
            ..PowerState::default()
        };
        for face in [ClockFace::Analog, ClockFace::Digital] {
            for m in 0..25u32 {
                let mut pm = Pixmap::new(360, 360).expect("pixmap");
                pm.fill(Color::BLACK);
                draw_at(&mut pm, &fonts, &fonts, face, &power, false, None, true, &sample_time(12, m));
                let data = pm.data();
                for y in 0..360usize {
                    for x in 0..360usize {
                        let i = (y * 360 + x) * 4;
                        if data[i] > 0 || data[i + 1] > 0 || data[i + 2] > 0 {
                            let dx = x as f32 - 180.0;
                            let dy = y as f32 - 180.0;
                            let dist = (dx * dx + dy * dy).sqrt();
                            assert!(
                                dist <= 178.0,
                                "{face:?} AOD pixel ({x},{y}) at min={m} exceeds r<=178 ({dist:.1})"
                            );
                        }
                    }
                }
            }
        }
    }
}
