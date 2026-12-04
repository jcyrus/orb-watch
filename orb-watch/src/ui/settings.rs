//! Circular watch Settings UI renderer and positional hit-testing for 360x360 AMOLED.

use super::{
    draw_arc, draw_line, draw_text_centered, draw_text_left, draw_text_right, fill_circle,
    fill_pill, FontSet,
};
use crate::settings::{RowControl, SettingsRow, SettingsView};
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    PrevRow,
    Center,
    NextRow,
}

pub fn hit_test(x: i32, y: i32) -> Option<SettingsHit> {
    if (78..=134).contains(&y) && (56..=304).contains(&x) {
        return Some(SettingsHit::PrevRow);
    }
    if (140..=222).contains(&y) && (36..=324).contains(&x) {
        return Some(SettingsHit::Center);
    }
    if (228..=284).contains(&y) && (56..=304).contains(&x) {
        return Some(SettingsHit::NextRow);
    }
    None
}

pub fn draw(pixmap: &mut Pixmap, fonts: &FontSet, view: &SettingsView) {
    match view {
        SettingsView::List {
            section,
            items,
            selected,
            hint,
        } => draw_list(pixmap, fonts, section, items, *selected, hint),
        SettingsView::Dial {
            title,
            value_label,
            fraction,
            accent,
            hint,
        } => draw_dial(pixmap, fonts, title, value_label, *fraction, *accent, hint),
        SettingsView::Password {
            len,
            char_label,
            hint,
        } => draw_password(pixmap, fonts, *len, char_label, hint),
        SettingsView::Info {
            title,
            rows,
            scroll,
        } => draw_info(pixmap, fonts, title, rows, *scroll),
        SettingsView::Busy { title, note } => draw_busy(pixmap, fonts, title, note),
        SettingsView::Confirm {
            title,
            prompt,
            destructive,
        } => draw_confirm(pixmap, fonts, title, prompt, *destructive),
        SettingsView::Message { title, note } => draw_message(pixmap, fonts, title, note),
    }
}

fn draw_list(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    section: &str,
    items: &[SettingsRow],
    selected: usize,
    hint: &str,
) {
    if items.is_empty() {
        draw_text_centered(pixmap, fonts, section, 180.0, 160.0, 18.0, (146, 195, 192));
        return;
    }
    let idx = selected.min(items.len() - 1);
    let count = items.len();

    // Top section header + position counter
    draw_text_centered(pixmap, fonts, section, 180.0, 48.0, 14.0, (138, 178, 174));
    draw_text_centered(
        pixmap,
        fonts,
        &format!("{}/{}", idx + 1, count),
        180.0,
        68.0,
        12.0,
        (98, 114, 118),
    );

    // Right-rim bezel scroll track + active thumb
    if count > 1 {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            168.0,
            0.16,
            0.34,
            3.0,
            Color::from_rgba8(32, 42, 46, 220),
        );
        let span = 0.18;
        let thumb_len = (span / count as f32).max(0.03);
        let travel = span - thumb_len;
        let start = 0.16 + travel * (idx as f32 / (count - 1) as f32);
        draw_arc(
            pixmap,
            180.0,
            180.0,
            168.0,
            start,
            start + thumb_len,
            3.5,
            Color::from_rgba8(116, 197, 178, 240),
        );
    }

    // Ghost previous & next rows (circular wheel wrap)
    if count > 1 {
        let prev_idx = (idx + count - 1) % count;
        draw_ghost_row(pixmap, fonts, &items[prev_idx], 106.0);
        if count > 2 || prev_idx != (idx + 1) % count {
            let next_idx = (idx + 1) % count;
            draw_ghost_row(pixmap, fonts, &items[next_idx], 254.0);
        }
    }

    // Focused center pill card
    let row = &items[idx];
    let border_col = match &row.control {
        RowControl::Toggle {
            on: true,
            accent: (r, g, b),
        } => Color::from_rgba8(*r, *g, *b, 235),
        _ => Color::from_rgba8(68, 122, 118, 225),
    };
    fill_pill(
        pixmap,
        180.0,
        180.0,
        286.0,
        64.0,
        Color::from_rgba8(16, 23, 26, 255),
        Some(border_col),
    );

    draw_text_left(pixmap, fonts, &row.title, 60.0, 168.0, 17.0, (244, 247, 245));
    let sub_rgb = match &row.control {
        RowControl::Toggle {
            on: true,
            accent: rgb,
        } => *rgb,
        _ => (134, 152, 154),
    };
    draw_text_left(pixmap, fonts, &row.subtitle, 60.0, 194.0, 13.0, sub_rgb);

    match &row.control {
        RowControl::Toggle { on, accent } => {
            draw_toggle_switch(pixmap, 280.0, 180.0, *on, *accent);
        }
        RowControl::Chevron => {
            draw_chevron(pixmap, 290.0, 180.0, Color::from_rgba8(152, 176, 174, 255));
        }
        RowControl::Value(val) => {
            draw_text_right(pixmap, fonts, val, 296.0, 180.0, 16.0, (230, 242, 238));
        }
    }

    draw_text_centered(pixmap, fonts, hint, 180.0, 312.0, 13.0, (112, 130, 132));
}

fn draw_ghost_row(pixmap: &mut Pixmap, fonts: &FontSet, row: &SettingsRow, cy: f32) {
    draw_text_centered(pixmap, fonts, &row.title, 180.0, cy, 15.0, (98, 112, 116));
    if let RowControl::Toggle { on, accent } = row.control {
        let dot_col = if on {
            Color::from_rgba8(accent.0, accent.1, accent.2, 210)
        } else {
            Color::from_rgba8(54, 64, 68, 210)
        };
        fill_circle(pixmap, 278.0, cy, 4.0, dot_col);
    }
}

fn draw_toggle_switch(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    on: bool,
    accent: (u8, u8, u8),
) {
    let (r, g, b) = accent;
    if on {
        fill_pill(
            pixmap,
            cx,
            cy,
            42.0,
            24.0,
            Color::from_rgba8(r, g, b, 255),
            None,
        );
        fill_circle(pixmap, cx + 9.0, cy, 9.0, Color::from_rgba8(248, 250, 248, 255));
    } else {
        fill_pill(
            pixmap,
            cx,
            cy,
            42.0,
            24.0,
            Color::from_rgba8(28, 36, 40, 255),
            Some(Color::from_rgba8(70, 84, 88, 255)),
        );
        fill_circle(pixmap, cx - 9.0, cy, 8.0, Color::from_rgba8(130, 144, 148, 255));
    }
}

fn draw_chevron(pixmap: &mut Pixmap, cx: f32, cy: f32, col: Color) {
    draw_line(pixmap, cx - 4.0, cy - 6.0, cx + 3.0, cy, 2.2, col);
    draw_line(pixmap, cx + 3.0, cy, cx - 4.0, cy + 6.0, 2.2, col);
}

fn draw_dial(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    title: &str,
    value_label: &str,
    fraction: f32,
    accent: (u8, u8, u8),
    hint: &str,
) {
    draw_arc(
        pixmap,
        180.0,
        180.0,
        130.0,
        -0.37,
        0.37,
        8.0,
        Color::from_rgba8(34, 46, 50, 255),
    );
    draw_arc(
        pixmap,
        180.0,
        180.0,
        130.0,
        -0.37,
        -0.37 + 0.74 * fraction.clamp(0.0, 1.0),
        8.0,
        Color::from_rgba8(accent.0, accent.1, accent.2, 255),
    );
    draw_text_centered(pixmap, fonts, title, 180.0, 114.0, 15.0, accent);
    draw_text_centered(
        pixmap,
        fonts,
        value_label,
        180.0,
        178.0,
        40.0,
        (246, 248, 246),
    );
    draw_text_centered(pixmap, fonts, hint, 180.0, 248.0, 14.0, (124, 142, 144));
}

fn draw_password(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    len: usize,
    char_label: &str,
    hint: &str,
) {
    draw_text_centered(
        pixmap,
        fonts,
        &format!("PASSWORD · {len}"),
        180.0,
        104.0,
        16.0,
        (146, 195, 192),
    );
    fill_pill(
        pixmap,
        180.0,
        180.0,
        180.0,
        64.0,
        Color::from_rgba8(18, 26, 29, 255),
        Some(Color::from_rgba8(116, 197, 178, 220)),
    );
    draw_text_centered(
        pixmap,
        fonts,
        char_label,
        180.0,
        180.0,
        28.0,
        (246, 248, 246),
    );
    draw_text_centered(pixmap, fonts, hint, 180.0, 248.0, 14.0, (124, 142, 144));
}

fn draw_info(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    title: &str,
    rows: &[(String, String)],
    scroll: usize,
) {
    draw_text_centered(pixmap, fonts, title, 180.0, 50.0, 14.0, (138, 178, 174));

    let visible = 4usize;
    let max_scroll = rows.len().saturating_sub(visible);
    let start = scroll.min(max_scroll);

    if rows.len() > visible {
        draw_arc(
            pixmap,
            180.0,
            180.0,
            168.0,
            0.16,
            0.34,
            3.0,
            Color::from_rgba8(32, 42, 46, 220),
        );
        let span = 0.18;
        let thumb_len = (span * (visible as f32 / rows.len() as f32)).max(0.04);
        let travel = span - thumb_len;
        let thumb_start = if max_scroll > 0 {
            0.16 + travel * (start as f32 / max_scroll as f32)
        } else {
            0.16
        };
        draw_arc(
            pixmap,
            180.0,
            180.0,
            168.0,
            thumb_start,
            thumb_start + thumb_len,
            3.5,
            Color::from_rgba8(116, 197, 178, 240),
        );
    }

    for (i, (k, v)) in rows.iter().skip(start).take(visible).enumerate() {
        let y = 104.0 + i as f32 * 44.0;
        draw_text_left(pixmap, fonts, k, 58.0, y, 15.0, (148, 168, 170));
        draw_text_right(pixmap, fonts, v, 302.0, y, 15.0, (240, 245, 243));
        if i + 1 < visible {
            draw_line(
                pixmap,
                68.0,
                y + 22.0,
                292.0,
                y + 22.0,
                1.0,
                Color::from_rgba8(30, 40, 44, 255),
            );
        }
    }

    draw_text_centered(
        pixmap,
        fonts,
        "Bezel · Bottom to return",
        180.0,
        310.0,
        13.0,
        (112, 130, 132),
    );
}

fn draw_busy(pixmap: &mut Pixmap, fonts: &FontSet, title: &str, note: &str) {
    draw_arc(
        pixmap,
        180.0,
        180.0,
        136.0,
        0.0,
        0.999,
        3.0,
        Color::from_rgba8(44, 72, 74, 220),
    );
    draw_text_centered(pixmap, fonts, title, 180.0, 128.0, 16.0, (146, 195, 192));
    draw_text_centered(pixmap, fonts, note, 180.0, 180.0, 22.0, (244, 247, 245));
    draw_text_centered(
        pixmap,
        fonts,
        "Bottom to cancel",
        180.0,
        240.0,
        14.0,
        (124, 142, 144),
    );
}

fn draw_confirm(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    title: &str,
    prompt: &str,
    destructive: bool,
) {
    let accent = if destructive {
        (235, 80, 70)
    } else {
        (116, 197, 178)
    };
    draw_arc(
        pixmap,
        180.0,
        180.0,
        142.0,
        0.0,
        0.999,
        4.0,
        Color::from_rgba8(accent.0, accent.1, accent.2, 220),
    );
    draw_text_centered(pixmap, fonts, title, 180.0, 114.0, 16.0, accent);
    draw_text_centered(pixmap, fonts, prompt, 180.0, 162.0, 20.0, (245, 247, 245));
    fill_pill(
        pixmap,
        180.0,
        214.0,
        176.0,
        42.0,
        Color::from_rgba8(accent.0 / 4, accent.1 / 4, accent.2 / 4, 255),
        Some(Color::from_rgba8(accent.0, accent.1, accent.2, 240)),
    );
    draw_text_centered(
        pixmap,
        fonts,
        "Tap to confirm",
        180.0,
        214.0,
        16.0,
        (250, 245, 245),
    );
    draw_text_centered(
        pixmap,
        fonts,
        "Bottom to cancel",
        180.0,
        266.0,
        13.0,
        (132, 148, 150),
    );
}

fn draw_message(pixmap: &mut Pixmap, fonts: &FontSet, title: &str, note: &str) {
    draw_text_centered(pixmap, fonts, title, 180.0, 116.0, 16.0, (146, 195, 192));
    draw_text_centered(pixmap, fonts, note, 180.0, 180.0, 22.0, (245, 247, 245));
    draw_text_centered(
        pixmap,
        fonts,
        "Tap or bottom to return",
        180.0,
        244.0,
        14.0,
        (124, 142, 144),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_separates_rows() {
        assert_eq!(hit_test(180, 106), Some(SettingsHit::PrevRow));
        assert_eq!(hit_test(180, 180), Some(SettingsHit::Center));
        assert_eq!(hit_test(180, 254), Some(SettingsHit::NextRow));
        assert_eq!(hit_test(10, 180), None);
    }

    #[test]
    fn renders_all_settings_views_without_panicking() {
        let mut pix = Pixmap::new(360, 360).unwrap();
        let fonts = FontSet::empty();

        let views = [
            SettingsView::List {
                section: "HARDWARE & POWER".into(),
                items: vec![
                    SettingsRow {
                        title: "Power Saver".into(),
                        subtitle: "Normal profile".into(),
                        control: RowControl::Toggle {
                            on: false,
                            accent: (246, 193, 111),
                        },
                    },
                    SettingsRow {
                        title: "Wi-Fi".into(),
                        subtitle: "Connected".into(),
                        control: RowControl::Toggle {
                            on: true,
                            accent: (116, 197, 178),
                        },
                    },
                    SettingsRow {
                        title: "Hardware Info".into(),
                        subtitle: "NFC, GPS, voltage".into(),
                        control: RowControl::Chevron,
                    },
                ],
                selected: 1,
                hint: "Tap to toggle".into(),
            },
            SettingsView::Dial {
                title: "VOLUME".into(),
                value_label: "85%".into(),
                fraction: 0.56,
                accent: (116, 197, 178),
                hint: "Turn · Tap to save".into(),
            },
            SettingsView::Password {
                len: 4,
                char_label: "a".into(),
                hint: "Turn · Tap to enter".into(),
            },
            SettingsView::Info {
                title: "HARDWARE INFO".into(),
                rows: vec![
                    ("Battery".into(), "82% (3.98V)".into()),
                    ("NFC".into(), "Off (no driver)".into()),
                    ("GPS / Hub".into(), "Standby".into()),
                    ("Wi-Fi IP".into(), "192.168.1.42".into()),
                    ("Deep Idle".into(), "Off".into()),
                ],
                scroll: 1,
            },
            SettingsView::Busy {
                title: "WI-FI".into(),
                note: "Loading networks".into(),
            },
            SettingsView::Confirm {
                title: "POWER OFF".into(),
                prompt: "Shut down watch?".into(),
                destructive: true,
            },
            SettingsView::Message {
                title: "BLUETOOTH".into(),
                note: "Re-pair mode".into(),
            },
        ];

        for v in &views {
            draw(&mut pix, &fonts, v);
        }
    }
}
