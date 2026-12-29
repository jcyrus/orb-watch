//! Radial bezel App Drawer renderer and hit-testing for the 360x360 round AMOLED.

use crate::apps::{self, AppId};
use crate::ui::{draw_arc, draw_line, draw_text_centered, fill_circle, FontSet};
use std::time::Instant;
use tiny_skia::{Color, Pixmap};

const RING_R: f32 = 126.0;
const NODE_R: f32 = 24.0;
const SELECTED_R: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawerHit {
    Center,
    App(usize),
}

fn node_center(idx: usize, count: usize) -> (f32, f32) {
    let angle = (idx as f32 / count.max(1) as f32) * std::f32::consts::TAU
        - std::f32::consts::FRAC_PI_2;
    (180.0 + RING_R * angle.cos(), 180.0 + RING_R * angle.sin())
}

pub fn hit_test(x: i32, y: i32, count: usize) -> Option<DrawerHit> {
    let dx = x as f32 - 180.0;
    let dy = y as f32 - 180.0;
    if dx.hypot(dy) < 72.0 {
        return Some(DrawerHit::Center);
    }
    let mut best: Option<(usize, f32)> = None;
    for i in 0..count {
        let (nx, ny) = node_center(i, count);
        let d = (x as f32 - nx).hypot(y as f32 - ny);
        if d <= 36.0 && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.map(|(i, _)| DrawerHit::App(i))
}

pub fn draw(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    selected: usize,
    pair_badge: &str,
    timer: Option<Instant>,
) {
    let count = apps::ALL.len();
    let active_idx = selected.min(count.saturating_sub(1));
    let active_app = apps::ALL[active_idx];
    let (ar, ag, ab) = active_app.accent_rgb();

    // Subtle circular track
    draw_arc(
        pixmap,
        180.0,
        180.0,
        RING_R,
        0.0,
        0.999,
        2.0,
        Color::from_rgba8(38, 48, 52, 190),
    );

    // Outer highlight arc for the active app's sector
    let sector = 1.0 / count as f32;
    let center_frac = active_idx as f32 * sector;
    let half = sector * 0.36;
    draw_wrapped_arc(
        pixmap,
        180.0,
        180.0,
        168.0,
        center_frac - half,
        center_frac + half,
        4.0,
        Color::from_rgba8(ar, ag, ab, 235),
    );

    // App nodes around the ring
    for (i, app) in apps::ALL.iter().enumerate() {
        let (nx, ny) = node_center(i, count);
        let is_sel = i == active_idx;
        let (r, g, b) = app.accent_rgb();
        let rad = if is_sel { SELECTED_R } else { NODE_R };

        let fill = if is_sel {
            Color::from_rgba8(r / 4, g / 4, b / 4, 255)
        } else {
            Color::from_rgba8(18, 24, 27, 255)
        };
        fill_circle(pixmap, nx, ny, rad, fill);

        let ring = if is_sel {
            Color::from_rgba8(r, g, b, 255)
        } else {
            Color::from_rgba8(58, 72, 76, 200)
        };
        draw_arc(
            pixmap,
            nx,
            ny,
            rad,
            0.0,
            0.999,
            if is_sel { 2.5 } else { 1.5 },
            ring,
        );

        let icon_col = if is_sel {
            Color::from_rgba8(245, 248, 248, 255)
        } else {
            Color::from_rgba8(r, g, b, 205)
        };
        draw_icon(pixmap, *app, nx, ny, icon_col);
    }

    // Center focus readout
    draw_text_centered(
        pixmap,
        fonts,
        active_app.title(),
        180.0,
        166.0,
        26.0,
        (244, 247, 246),
    );
    let sub = active_app.subtitle(pair_badge, timer);
    draw_text_centered(
        pixmap,
        fonts,
        &sub,
        180.0,
        198.0,
        15.0,
        (ar, ag, ab),
    );
}

fn draw_wrapped_arc(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    r: f32,
    start: f32,
    end: f32,
    w: f32,
    color: Color,
) {
    let s = start.rem_euclid(1.0);
    let e = end.rem_euclid(1.0);
    if e >= s {
        draw_arc(pixmap, cx, cy, r, s, e, w, color);
    } else {
        draw_arc(pixmap, cx, cy, r, s, 0.999, w, color);
        draw_arc(pixmap, cx, cy, r, 0.0, e, w, color);
    }
}

fn draw_icon(pixmap: &mut Pixmap, app: AppId, cx: f32, cy: f32, col: Color) {
    match app {
        AppId::Translate => {
            // Top arrow ->
            draw_line(pixmap, cx - 9.0, cy - 4.5, cx + 9.0, cy - 4.5, 2.2, col);
            draw_line(pixmap, cx + 4.0, cy - 8.5, cx + 9.0, cy - 4.5, 2.2, col);
            draw_line(pixmap, cx + 4.0, cy - 0.5, cx + 9.0, cy - 4.5, 2.2, col);
            // Bottom arrow <-
            draw_line(pixmap, cx - 9.0, cy + 4.5, cx + 9.0, cy + 4.5, 2.2, col);
            draw_line(pixmap, cx - 4.0, cy + 0.5, cx - 9.0, cy + 4.5, 2.2, col);
            draw_line(pixmap, cx - 4.0, cy + 8.5, cx - 9.0, cy + 4.5, 2.2, col);
        }
        AppId::Assistant => {
            draw_arc(pixmap, cx, cy, 10.0, 0.0, 0.999, 2.2, col);
            fill_circle(pixmap, cx, cy, 4.0, col);
        }
        AppId::Timer => {
            draw_arc(pixmap, cx, cy + 1.0, 10.0, 0.0, 0.999, 2.2, col);
            draw_line(pixmap, cx - 3.0, cy - 11.0, cx + 3.0, cy - 11.0, 2.2, col);
            draw_line(pixmap, cx, cy + 1.0, cx, cy - 5.0, 2.2, col);
            draw_line(pixmap, cx, cy + 1.0, cx + 5.0, cy + 3.0, 2.0, col);
        }
        AppId::Level => {
            draw_arc(pixmap, cx, cy, 10.0, 0.0, 0.999, 2.0, col);
            draw_line(pixmap, cx - 12.0, cy, cx + 12.0, cy, 1.5, col);
            draw_line(pixmap, cx, cy - 12.0, cx, cy + 12.0, 1.5, col);
            fill_circle(pixmap, cx + 3.0, cy - 2.0, 3.0, col);
        }
        AppId::KeyCard => {
            draw_line(pixmap, cx - 9.0, cy - 6.0, cx + 9.0, cy - 6.0, 2.0, col);
            draw_line(pixmap, cx + 9.0, cy - 6.0, cx + 9.0, cy + 6.0, 2.0, col);
            draw_line(pixmap, cx + 9.0, cy + 6.0, cx - 9.0, cy + 6.0, 2.0, col);
            draw_line(pixmap, cx - 9.0, cy + 6.0, cx - 9.0, cy - 6.0, 2.0, col);
            fill_circle(pixmap, cx - 4.0, cy + 1.0, 2.2, col);
            draw_arc(pixmap, cx + 2.0, cy, 4.5, 0.08, 0.42, 1.8, col);
        }
        AppId::Settings => {
            for (dy, knob_dx) in [(-6.5f32, -4.0f32), (0.0, 4.5), (6.5, -2.0)] {
                draw_line(pixmap, cx - 9.5, cy + dy, cx + 9.5, cy + dy, 2.0, col);
                fill_circle(pixmap, cx + knob_dx, cy + dy, 3.0, col);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_covers_center_all_nodes_and_dead_zone() {
        let count = apps::ALL.len();
        assert_eq!(hit_test(180, 180, count), Some(DrawerHit::Center));
        for i in 0..count {
            let (nx, ny) = node_center(i, count);
            assert_eq!(
                hit_test(nx.round() as i32, ny.round() as i32, count),
                Some(DrawerHit::App(i))
            );
        }
        // Corner outside bezel ring
        assert_eq!(hit_test(12, 12, count), None);
    }
}
