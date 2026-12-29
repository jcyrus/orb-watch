use crate::ui::{draw_arc, draw_text_centered, wrap_text_px, AiPhase, FontSet};
use tiny_skia::{Color, Pixmap};

pub fn draw(
    pixmap: &mut Pixmap,
    font: &FontSet,
    phase: AiPhase,
    rms: f32,
    tick: u32,
    transcript: &str,
) {
    match phase {
        AiPhase::Listening { hands_free } => {
            // Dynamic glowing ring driven by real-time mic RMS amplitude
            let boost = (rms * 4.5).clamp(0.0, 1.0);
            let outer_r = 110.0 + boost * 42.0;
            let stroke_w = 8.0 + boost * 14.0;
            draw_arc(
                pixmap,
                180.0,
                180.0,
                outer_r,
                0.0,
                0.999,
                stroke_w,
                Color::from_rgba8(64, 196, 255, 235),
            );
            draw_arc(
                pixmap,
                180.0,
                180.0,
                outer_r - 22.0,
                0.0,
                0.999,
                3.0,
                Color::from_rgba8(140, 225, 255, 130),
            );
            draw_text_centered(pixmap, font, "LISTENING", 180.0, 168.0, 26.0, (230, 245, 255));
            draw_text_centered(
                pixmap,
                font,
                if hands_free {
                    "Auto · Tap send"
                } else {
                    "Release to send"
                },
                180.0,
                206.0,
                15.0,
                (145, 210, 240),
            );
        }
        AiPhase::Thinking => {
            let start = ((tick % 60) as f32) / 60.0;
            let end = (start + 0.35) % 1.0;
            if end > start {
                draw_arc(pixmap, 180.0, 180.0, 138.0, start, end, 9.0, Color::from_rgba8(170, 120, 255, 240));
            } else {
                draw_arc(pixmap, 180.0, 180.0, 138.0, start, 0.999, 9.0, Color::from_rgba8(170, 120, 255, 240));
                draw_arc(pixmap, 180.0, 180.0, 138.0, 0.0, end, 9.0, Color::from_rgba8(170, 120, 255, 240));
            }
            draw_text_centered(pixmap, font, "THINKING", 180.0, 180.0, 26.0, (220, 205, 255));
        }
        AiPhase::Speaking => {
            let pulse = ((tick as f32 * 0.18).sin() * 0.5 + 0.5) * 14.0;
            draw_arc(
                pixmap,
                180.0,
                180.0,
                156.0 - pulse * 0.4,
                0.0,
                0.999,
                6.0 + pulse * 0.3,
                Color::from_rgba8(80, 230, 165, 225),
            );
            if transcript.is_empty() {
                draw_text_centered(pixmap, font, "SPEAKING", 180.0, 180.0, 26.0, (210, 255, 235));
            } else {
                draw_wrapped_lines(pixmap, font, transcript, 0, 22.0);
            }
        }
        AiPhase::Error => {
            draw_arc(pixmap, 180.0, 180.0, 145.0, 0.0, 0.999, 8.0, Color::from_rgba8(235, 80, 70, 230));
            draw_text_centered(pixmap, font, "AI ERROR", 180.0, 148.0, 26.0, (255, 190, 185));
            if !transcript.is_empty() {
                for (idx, line) in wrap_text_px(font, transcript, 18.0, 230.0)
                    .into_iter()
                    .take(3)
                    .enumerate()
                {
                    let y = 192.0 + (idx as f32) * 24.0;
                    draw_text_centered(pixmap, font, &line, 180.0, y, 18.0, (235, 175, 175));
                }
            }
        }
    }
}

pub fn draw_transcript(pixmap: &mut Pixmap, font: &FontSet, text: &str, scroll: i32) {
    draw_arc(pixmap, 180.0, 180.0, 171.0, 0.0, 0.999, 2.5, Color::from_rgba8(70, 80, 95, 160));
    if text.is_empty() {
        draw_text_centered(pixmap, font, "NO REPLY YET", 180.0, 166.0, 22.0, (165, 180, 195));
        draw_text_centered(pixmap, font, "Tap or press top", 180.0, 202.0, 16.0, (110, 155, 185));
    } else {
        draw_wrapped_lines(pixmap, font, text, scroll, 22.0);
    }
}

fn draw_wrapped_lines(pixmap: &mut Pixmap, font: &FontSet, text: &str, scroll: i32, px: f32) {
    let lines = wrap_text_px(font, text, px, 252.0);
    let start = scroll.clamp(0, lines.len().saturating_sub(1) as i32) as usize;
    let visible = lines.iter().skip(start).take(6);
    for (idx, line) in visible.enumerate() {
        let y = 104.0 + (idx as f32) * 30.0;
        draw_text_centered(pixmap, font, line, 180.0, y, px, (235, 240, 245));
    }
}
