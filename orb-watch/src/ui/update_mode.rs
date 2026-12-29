//! Circular 360x360 "Ready for Update" (Update Mode) status UI with animated/determinate progress ring.

use super::{draw_arc, draw_text_centered, fill_pill, FontSet};
use crate::hw::update_mode::{format_countdown, UpdateModeSnapshot};
use tiny_skia::{Color, Pixmap};

const TEAL: (u8, u8, u8) = (116, 197, 178);
const AMBER: (u8, u8, u8) = (246, 193, 111);
const SKY: (u8, u8, u8) = (96, 175, 255);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateModeHit {
    Exit,
}

pub fn hit_test(x: i32, y: i32) -> Option<UpdateModeHit> {
    if (72..=288).contains(&x) && (212..=278).contains(&y) {
        return Some(UpdateModeHit::Exit);
    }
    None
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

pub fn draw(pixmap: &mut Pixmap, fonts: &FontSet, snap: &UpdateModeSnapshot) {
    let connecting = !snap.wifi_up || snap.ip == "None";
    let accent = if snap.progress.is_some() || (!connecting && snap.ssh_connected) {
        TEAL
    } else if connecting {
        SKY
    } else {
        AMBER
    };

    // Base circular track (r = 160 stays inside 360x360 safe bezel)
    draw_arc(
        pixmap,
        180.0,
        180.0,
        160.0,
        0.0,
        0.999,
        5.0,
        Color::from_rgba8(28, 38, 42, 255),
    );

    // Outer progress / countdown ring
    if let Some(pct) = snap.progress.as_ref().and_then(|p| p.percent) {
        if pct >= 100 {
            draw_arc(
                pixmap,
                180.0,
                180.0,
                160.0,
                0.0,
                0.999,
                5.5,
                Color::from_rgba8(TEAL.0, TEAL.1, TEAL.2, 255),
            );
        } else {
            let frac = (pct as f32 / 100.0).max(0.03);
            draw_arc(
                pixmap,
                180.0,
                180.0,
                160.0,
                0.0,
                frac,
                5.5,
                Color::from_rgba8(TEAL.0, TEAL.1, TEAL.2, 255),
            );
            let phase = (snap.tick % 40) as f32 / 40.0;
            draw_arc(
                pixmap,
                180.0,
                180.0,
                160.0,
                phase,
                phase + 0.14,
                6.0,
                Color::from_rgba8(TEAL.0, TEAL.1, TEAL.2, 110),
            );
        }
    } else if snap.ssh_connected || snap.progress.is_some() {
        let phase = (snap.tick % 36) as f32 / 36.0;
        draw_arc(
            pixmap,
            180.0,
            180.0,
            160.0,
            phase + 0.86,
            phase + 1.0,
            5.0,
            Color::from_rgba8(TEAL.0, TEAL.1, TEAL.2, 90),
        );
        draw_arc(
            pixmap,
            180.0,
            180.0,
            160.0,
            phase,
            phase + 0.34,
            5.5,
            Color::from_rgba8(TEAL.0, TEAL.1, TEAL.2, 255),
        );
    } else if connecting {
        let phase = (snap.tick % 44) as f32 / 44.0;
        draw_arc(
            pixmap,
            180.0,
            180.0,
            160.0,
            phase,
            phase + 0.28,
            5.5,
            Color::from_rgba8(SKY.0, SKY.1, SKY.2, 255),
        );
    } else {
        let frac = (snap.remaining_secs as f32 / snap.timeout_secs.max(1) as f32).clamp(0.0, 0.999);
        draw_arc(
            pixmap,
            180.0,
            180.0,
            160.0,
            0.0,
            frac,
            5.0,
            Color::from_rgba8(AMBER.0, AMBER.1, AMBER.2, 255),
        );
    }

    // Header
    draw_text_centered(pixmap, fonts, "UPDATE MODE", 180.0, 66.0, 14.0, accent);

    // Live status line
    let (status_text, status_rgb) = if let Some(prog) = snap.progress.as_ref() {
        let short = truncate_chars(&prog.label, 24);
        let text = match prog.percent {
            Some(p) if p < 100 && !short.contains('%') => format!("{short} · {p}%"),
            _ => short,
        };
        (text, TEAL)
    } else if connecting {
        ("Connecting Wi-Fi...".into(), SKY)
    } else if snap.ssh_connected {
        ("SSH Connected".into(), TEAL)
    } else {
        ("Waiting for SSH...".into(), AMBER)
    };
    draw_text_centered(pixmap, fonts, &status_text, 180.0, 100.0, 15.0, status_rgb);

    // Primary IPv4 readout
    let (ip_text, ip_rgb) = if connecting {
        ("---.---.---.---", (108, 126, 130))
    } else {
        (snap.ip.as_str(), (246, 248, 246))
    };
    draw_text_centered(pixmap, fonts, ip_text, 180.0, 146.0, 24.0, ip_rgb);

    // Sub-line (pause notice or countdown)
    let (sub_text, sub_rgb) = if snap
        .progress
        .as_ref()
        .is_some_and(|p| p.percent == Some(100))
    {
        ("Update complete".into(), TEAL)
    } else if snap.ssh_connected || snap.progress.is_some() {
        ("Port 22 · Timer paused".into(), (142, 212, 196))
    } else {
        (
            format!("Port 22 · Auto-off {}", format_countdown(snap.remaining_secs)),
            (164, 182, 184),
        )
    };
    draw_text_centered(pixmap, fonts, &sub_text, 180.0, 184.0, 14.5, sub_rgb);

    // Exit pill
    fill_pill(
        pixmap,
        180.0,
        242.0,
        186.0,
        44.0,
        Color::from_rgba8(44, 22, 24, 255),
        Some(Color::from_rgba8(220, 108, 96, 235)),
    );
    draw_text_centered(
        pixmap,
        fonts,
        "Tap to Exit",
        180.0,
        242.0,
        16.0,
        (250, 244, 242),
    );

    // Footer hint
    draw_text_centered(
        pixmap,
        fonts,
        "Bottom to exit · Swipe: Clock",
        180.0,
        292.0,
        12.5,
        (116, 134, 136),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::update_mode::UpdateProgress;

    #[test]
    fn hit_test_matches_exit_pill_only() {
        assert_eq!(hit_test(180, 242), Some(UpdateModeHit::Exit));
        assert_eq!(hit_test(72, 212), Some(UpdateModeHit::Exit));
        assert_eq!(hit_test(288, 278), Some(UpdateModeHit::Exit));
        assert_eq!(hit_test(180, 146), None);
        assert_eq!(hit_test(20, 242), None);
    }

    #[test]
    fn renders_all_update_mode_states_without_panicking() {
        let mut pix = Pixmap::new(360, 360).unwrap();
        let fonts = FontSet::empty();

        let snaps = [
            // Connecting Wi-Fi
            UpdateModeSnapshot {
                wifi_up: false,
                ip: "None".into(),
                ssh_connected: false,
                remaining_secs: 900,
                timeout_secs: 900,
                progress: None,
                tick: 12,
            },
            // Waiting for SSH
            UpdateModeSnapshot {
                wifi_up: true,
                ip: "192.168.1.42".into(),
                ssh_connected: false,
                remaining_secs: 645,
                timeout_secs: 900,
                progress: None,
                tick: 0,
            },
            // SSH Connected (animated ring)
            UpdateModeSnapshot {
                wifi_up: true,
                ip: "192.168.1.42".into(),
                ssh_connected: true,
                remaining_secs: 900,
                timeout_secs: 900,
                progress: None,
                tick: 24,
            },
            // Determinate 45%
            UpdateModeSnapshot {
                wifi_up: true,
                ip: "192.168.1.42".into(),
                ssh_connected: true,
                remaining_secs: 900,
                timeout_secs: 900,
                progress: Some(UpdateProgress {
                    percent: Some(45),
                    label: "Uploading orb-watch".into(),
                }),
                tick: 18,
            },
            // Complete 100%
            UpdateModeSnapshot {
                wifi_up: true,
                ip: "192.168.1.42".into(),
                ssh_connected: false,
                remaining_secs: 895,
                timeout_secs: 900,
                progress: Some(UpdateProgress {
                    percent: Some(100),
                    label: "orb-watch updated".into(),
                }),
                tick: 30,
            },
        ];

        for s in &snaps {
            pix.fill(Color::BLACK);
            draw(&mut pix, &fonts, s);
        }
    }
}
