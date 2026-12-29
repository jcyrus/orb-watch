//! Dedicated Gemini Translator screen renderer and touch hit-testing.

use crate::config::LanguagePair;
use crate::translate::{TranslateOutput, TranslatePhase, TranslatorState};
use crate::ui::{draw_arc, draw_text_centered, fill_pill, wrap_text_px, FontSet};
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslateHit {
    TopPill,
    Center,
    BottomPill,
}

pub fn hit_test(x: i32, y: i32) -> Option<TranslateHit> {
    if (100..=260).contains(&x) && (28..=86).contains(&y) {
        return Some(TranslateHit::TopPill);
    }
    if (106..=254).contains(&x) && (274..=334).contains(&y) {
        return Some(TranslateHit::BottomPill);
    }
    let dx = x as f32 - 180.0;
    let dy = y as f32 - 180.0;
    if (90..=270).contains(&y) && dx.hypot(dy) <= 120.0 {
        return Some(TranslateHit::Center);
    }
    None
}

pub fn draw(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    state: &TranslatorState,
    pair: &LanguagePair,
) {
    let picking = matches!(state.phase, TranslatePhase::PickPair);
    let badge = pair.badge();

    // Top language-pair pill
    let top_fill = if picking {
        Color::from_rgba8(58, 45, 22, 255)
    } else {
        Color::from_rgba8(18, 30, 32, 255)
    };
    let top_border = if picking {
        Color::from_rgba8(246, 193, 111, 245)
    } else {
        Color::from_rgba8(74, 152, 140, 210)
    };
    fill_pill(pixmap, 180.0, 56.0, 144.0, 34.0, top_fill, Some(top_border));
    draw_text_centered(
        pixmap,
        fonts,
        &badge,
        180.0,
        56.0,
        18.0,
        if picking { (252, 220, 150) } else { (220, 245, 240) },
    );

    // Center stage
    match state.phase {
        TranslatePhase::PickPair => {
            draw_text_centered(pixmap, fonts, "LANGUAGE PAIR", 180.0, 126.0, 15.0, (165, 185, 182));
            draw_text_centered(pixmap, fonts, &badge, 180.0, 166.0, 28.0, (248, 248, 244));
            draw_text_centered(
                pixmap,
                fonts,
                &pair.subtitle(),
                180.0,
                204.0,
                16.0,
                (136, 216, 196),
            );
            draw_text_centered(
                pixmap,
                fonts,
                "Bezel · Tap to use",
                180.0,
                238.0,
                14.0,
                (140, 154, 156),
            );
        }
        TranslatePhase::Listening { tap_mode } => {
            let boost = (state.rms * 4.5).clamp(0.0, 1.0);
            let outer_r = 84.0 + boost * 28.0;
            let stroke_w = 6.0 + boost * 10.0;
            draw_arc(
                pixmap,
                180.0,
                180.0,
                outer_r,
                0.0,
                0.999,
                stroke_w,
                Color::from_rgba8(88, 224, 198, 235),
            );
            draw_text_centered(pixmap, fonts, "LISTENING", 180.0, 170.0, 24.0, (230, 250, 245));
            draw_text_centered(
                pixmap,
                fonts,
                if tap_mode { "Auto · Tap send" } else { "Release top" },
                180.0,
                204.0,
                15.0,
                (146, 210, 198),
            );
        }
        TranslatePhase::Translating => {
            let start = ((state.tick % 60) as f32) / 60.0;
            let end = (start + 0.35) % 1.0;
            let spin_col = Color::from_rgba8(246, 193, 111, 240);
            if end > start {
                draw_arc(pixmap, 180.0, 180.0, 92.0, start, end, 7.0, spin_col);
            } else {
                draw_arc(pixmap, 180.0, 180.0, 92.0, start, 0.999, 7.0, spin_col);
                draw_arc(pixmap, 180.0, 180.0, 92.0, 0.0, end, 7.0, spin_col);
            }
            draw_text_centered(pixmap, fonts, "TRANSLATING", 180.0, 180.0, 21.0, (250, 228, 175));
        }
        TranslatePhase::Error => {
            draw_arc(
                pixmap,
                180.0,
                180.0,
                104.0,
                0.0,
                0.999,
                6.0,
                Color::from_rgba8(235, 80, 70, 230),
            );
            draw_text_centered(pixmap, fonts, "TRANSLATE", 180.0, 144.0, 20.0, (255, 185, 180));
            for (idx, line) in wrap_text_px(fonts, &state.error, 17.0, 210.0)
                .into_iter()
                .take(3)
                .enumerate()
            {
                draw_text_centered(
                    pixmap,
                    fonts,
                    &line,
                    180.0,
                    182.0 + idx as f32 * 22.0,
                    17.0,
                    (238, 175, 175),
                );
            }
        }
        TranslatePhase::Speaking | TranslatePhase::Idle => {
            let speaking = matches!(state.phase, TranslatePhase::Speaking);
            if speaking {
                let pulse = ((state.tick as f32 * 0.18).sin() * 0.5 + 0.5) * 10.0;
                draw_arc(
                    pixmap,
                    180.0,
                    180.0,
                    168.0,
                    0.0,
                    0.999,
                    3.0 + pulse * 0.25,
                    Color::from_rgba8(80, 230, 165, 215),
                );
            }

            if !state.last_text.is_empty() {
                let lines = wrap_text_px(fonts, &state.last_text, 22.0, 248.0);
                let visible_cap = 5usize;
                let max_scroll = lines.len().saturating_sub(visible_cap) as i32;
                let start = state.scroll.clamp(0, max_scroll) as usize;
                let shown: Vec<&String> = lines.iter().skip(start).take(visible_cap).collect();
                let block_h = (shown.len().saturating_sub(1) as f32) * 28.0;
                let y0 = 180.0 - block_h / 2.0;
                for (i, line) in shown.iter().enumerate() {
                    draw_text_centered(
                        pixmap,
                        fonts,
                        line,
                        180.0,
                        y0 + i as f32 * 28.0,
                        22.0,
                        (242, 247, 245),
                    );
                }
                if lines.len() > visible_cap {
                    let frac_start = 0.16 + (start as f32 / lines.len() as f32) * 0.18;
                    let frac_len = ((visible_cap as f32 / lines.len() as f32) * 0.18).max(0.04);
                    draw_arc(
                        pixmap,
                        180.0,
                        180.0,
                        166.0,
                        frac_start,
                        (frac_start + frac_len).min(0.34),
                        3.5,
                        Color::from_rgba8(116, 197, 178, 220),
                    );
                }
            } else if speaking {
                draw_text_centered(pixmap, fonts, "SPEAKING", 180.0, 180.0, 24.0, (205, 255, 232));
            } else {
                draw_arc(
                    pixmap,
                    180.0,
                    180.0,
                    82.0,
                    0.0,
                    0.999,
                    2.5,
                    Color::from_rgba8(48, 86, 82, 220),
                );
                draw_text_centered(pixmap, fonts, "TAP OR TOP", 180.0, 160.0, 22.0, (232, 245, 242));
                draw_text_centered(pixmap, fonts, "Auto-send", 180.0, 190.0, 17.0, (124, 212, 192));
                draw_text_centered(pixmap, fonts, "Auto-detect", 180.0, 218.0, 14.0, (130, 150, 152));
            }
        }
    }

    // Bottom mode pill (VOICE vs TEXT)
    let is_voice = state.output == TranslateOutput::Voice;
    let bot_fill = if is_voice {
        Color::from_rgba8(18, 34, 32, 255)
    } else {
        Color::from_rgba8(42, 34, 18, 255)
    };
    let bot_border = if is_voice {
        Color::from_rgba8(88, 224, 198, 210)
    } else {
        Color::from_rgba8(246, 193, 111, 210)
    };
    fill_pill(pixmap, 180.0, 304.0, 128.0, 32.0, bot_fill, Some(bot_border));
    draw_text_centered(
        pixmap,
        fonts,
        if is_voice { "VOICE" } else { "TEXT" },
        180.0,
        304.0,
        16.0,
        if is_voice { (164, 242, 222) } else { (248, 212, 138) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_separates_pills_and_center() {
        assert_eq!(hit_test(180, 56), Some(TranslateHit::TopPill));
        assert_eq!(hit_test(180, 304), Some(TranslateHit::BottomPill));
        assert_eq!(hit_test(180, 180), Some(TranslateHit::Center));
        assert_eq!(hit_test(20, 180), None);
    }
}
