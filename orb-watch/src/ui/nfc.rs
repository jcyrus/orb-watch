//! Multi-profile NFC Card (Type 4 NDEF URL) renderer and touch hit-testing.

use crate::hw::nfc::{display_url, KeyCardUiState};
use crate::ui::{draw_arc, draw_text_centered, fill_pill, wrap_text_px, FontSet};
use std::time::Instant;
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCardHit {
    TopPill,
    Center,
    BottomPill,
}

pub fn hit_test(x: i32, y: i32) -> Option<KeyCardHit> {
    if (96..=264).contains(&x) && (24..=88).contains(&y) {
        return Some(KeyCardHit::TopPill);
    }
    if (96..=264).contains(&x) && (272..=338).contains(&y) {
        return Some(KeyCardHit::BottomPill);
    }
    let dx = x as f32 - 180.0;
    let dy = y as f32 - 180.0;
    if (90..=270).contains(&y) && dx.hypot(dy) <= 120.0 {
        return Some(KeyCardHit::Center);
    }
    None
}

fn draw_wrapped_arc(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    start_frac: f32,
    span_frac: f32,
    width: f32,
    color: Color,
) {
    let s = start_frac.rem_euclid(1.0);
    let e = s + span_frac.clamp(0.0, 0.999);
    if e <= 1.0 {
        draw_arc(pixmap, cx, cy, radius, s, e, width, color);
    } else {
        draw_arc(pixmap, cx, cy, radius, s, 0.999, width, color);
        draw_arc(pixmap, cx, cy, radius, 0.0, e - 1.0, width, color);
    }
}

pub fn draw(pixmap: &mut Pixmap, fonts: &FontSet, st: &KeyCardUiState) {
    let just_shared = st.shared_until.is_some_and(|t| Instant::now() < t);

    // Outer status ring
    if st.error.is_some() {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            0.0,
            0.999,
            6.0,
            Color::from_rgba8(235, 85, 80, 235),
        );
    } else if !st.ready {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            0.0,
            0.999,
            5.0,
            Color::from_rgba8(75, 88, 92, 200),
        );
    } else if just_shared {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            0.0,
            0.999,
            10.0,
            Color::from_rgba8(82, 255, 138, 255),
        );
    } else if st.field_on {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            0.0,
            0.999,
            8.0,
            Color::from_rgba8(110, 240, 195, 245),
        );
    } else {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            0.0,
            0.999,
            5.5,
            Color::from_rgba8(52, 178, 124, 210),
        );
        let head = (st.tick as f32 * 0.03) % 1.0;
        draw_wrapped_arc(
            pixmap,
            180.0,
            180.0,
            152.0,
            head,
            0.14,
            7.0,
            Color::from_rgba8(136, 255, 196, 240),
        );
    }

    // Top card-counter pill
    let total = st.deck.cards.len().max(1);
    let idx = st.deck.selected.min(total - 1) + 1;
    let top_label = format!("CARD {idx}/{total}");
    fill_pill(
        pixmap,
        180.0,
        56.0,
        152.0,
        34.0,
        Color::from_rgba8(16, 34, 28, 255),
        Some(Color::from_rgba8(92, 224, 158, 210)),
    );
    draw_text_centered(
        pixmap,
        fonts,
        &top_label,
        180.0,
        56.0,
        15.0,
        (182, 250, 214),
    );

    // Center content
    if let Some(err) = &st.error {
        draw_text_centered(pixmap, fonts, "NFC ERROR", 180.0, 134.0, 20.0, (248, 120, 114));
        let lines = wrap_text_px(fonts, err, 15.0, 230.0);
        for (i, line) in lines.iter().take(3).enumerate() {
            draw_text_centered(
                pixmap,
                fonts,
                line,
                180.0,
                172.0 + i as f32 * 22.0,
                15.0,
                (230, 195, 195),
            );
        }
        draw_text_centered(pixmap, fonts, "Tap to retry", 180.0, 242.0, 14.0, (165, 175, 178));
    } else if !st.ready {
        draw_text_centered(
            pixmap,
            fonts,
            "STARTING NFC...",
            180.0,
            164.0,
            21.0,
            (225, 236, 238),
        );
        draw_text_centered(
            pixmap,
            fonts,
            "PN80T @ 0x2b",
            180.0,
            200.0,
            15.0,
            (138, 162, 168),
        );
    } else {
        let (badge, badge_col) = if just_shared {
            ("CARD SHARED!", (130, 255, 168))
        } else if st.field_on {
            ("PHONE DETECTED", (142, 245, 214))
        } else {
            ("TAP TO SHARE", (116, 224, 174))
        };
        draw_text_centered(pixmap, fonts, badge, 180.0, 126.0, 16.0, badge_col);

        let card = st.deck.current();
        let name_px = if card.name.chars().count() > 13 { 22.0 } else { 28.0 };
        draw_text_centered(pixmap, fonts, &card.name, 180.0, 166.0, name_px, (248, 250, 248));

        let url_label = display_url(&card.url);
        draw_text_centered(pixmap, fonts, &url_label, 180.0, 204.0, 15.0, (124, 218, 188));

        let hint = if st.share_count > 0 {
            format!("Shared {}x · Top edge", st.share_count)
        } else {
            "Top edge to phone · Bezel: next".to_string()
        };
        draw_text_centered(pixmap, fonts, &hint, 180.0, 236.0, 13.0, (132, 152, 150));
    }

    // Bottom action pill
    let bot_label = if total > 1 { "NEXT CARD" } else { "BACK" };
    fill_pill(
        pixmap,
        180.0,
        304.0,
        152.0,
        34.0,
        Color::from_rgba8(18, 30, 28, 255),
        Some(Color::from_rgba8(92, 224, 158, 200)),
    );
    draw_text_centered(
        pixmap,
        fonts,
        bot_label,
        180.0,
        304.0,
        15.0,
        (176, 242, 208),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_covers_pills_and_center() {
        assert_eq!(hit_test(180, 56), Some(KeyCardHit::TopPill));
        assert_eq!(hit_test(180, 304), Some(KeyCardHit::BottomPill));
        assert_eq!(hit_test(180, 180), Some(KeyCardHit::Center));
        assert_eq!(hit_test(20, 180), None);
    }
}
