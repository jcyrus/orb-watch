pub mod ai_orb;
pub mod clock;
pub mod shade;

use crate::hw::fb::{HEIGHT, WIDTH};
use crate::hw::power::PowerState;
use fontdue::Font;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockFace {
    Digital,
    Analog,
}

impl ClockFace {
    pub fn next(self) -> Self {
        match self {
            Self::Digital => Self::Analog,
            Self::Analog => Self::Digital,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiPhase {
    Listening,
    Thinking,
    Speaking,
    Error,
}

#[derive(Debug, Clone)]
pub enum ScreenView {
    Clock(ClockFace),
    Settings([String;3]),
    Quick { brightness:u32, volume:u32, reveal:i32, face:ClockFace },
    Level(Option<(i32,i32)>),
    Ai { phase: AiPhase, rms: f32, tick: u32 },
    Transcript { scroll: i32 },
    /// Critical battery countdown before graceful poweroff.
    Shutdown,
}

pub struct Renderer {
    font: Option<Font>,
    pixmap: Pixmap,
}

impl Renderer {
    pub fn new(font_path: &str) -> Self {
        let font = std::fs::read(font_path)
            .ok()
            .and_then(|bytes| Font::from_bytes(bytes, fontdue::FontSettings::default()).ok());
        if font.is_some() {
            eprintln!("[ui] loaded TTF font from {font_path}");
        } else {
            eprintln!("[ui] no TTF font at {font_path}; using minimal built-in glyphs");
        }
        Self {
            font,
            pixmap: Pixmap::new(WIDTH as u32, HEIGHT as u32).expect("360x360 pixmap"),
        }
    }

    pub fn render(
        &mut self,
        view: &ScreenView,
        power: &PowerState,
        last_reply: &str,
        status_banner: Option<&str>,
    ) -> &Pixmap {
        self.pixmap.fill(Color::BLACK);

        match view {
            ScreenView::Clock(face) => {
                clock::draw(&mut self.pixmap, self.font.as_ref(), *face, power, status_banner);
            }
            ScreenView::Ai { phase, rms, tick } => {
                ai_orb::draw(&mut self.pixmap, self.font.as_ref(), *phase, *rms, *tick, last_reply);
            }
            ScreenView::Transcript { scroll } => {
                ai_orb::draw_transcript(&mut self.pixmap, self.font.as_ref(), last_reply, *scroll);
            }
            ScreenView::Quick{brightness,volume,reveal,face}=>{
                if *reveal<360 {clock::draw(&mut self.pixmap,self.font.as_ref(),*face,power,status_banner);}
                shade::draw(&mut self.pixmap,self.font.as_ref(),*reveal,*brightness,*volume,power);
            }
            ScreenView::Level(position)=>{
                draw_arc(&mut self.pixmap,180.,180.,92.,0.,0.999,2.,Color::from_rgba8(98,130,128,255));
                draw_arc(&mut self.pixmap,180.,180.,14.,0.,0.999,2.,Color::WHITE);
                if let Some((x,y))=position{
                    let dx=*x as f32/4096.;let dy=*y as f32/4096.;let scale=85./dx.hypot(dy).max(1.);
                    draw_arc(&mut self.pixmap,180.+dx*scale,180.+dy*scale,7.,0.,0.999,7.,Color::from_rgba8(146,220,197,255));
                }
                draw_text_centered(&mut self.pixmap,self.font.as_ref(),if position.is_some(){"Bubble level"}else{"Reading sensor"},180.,60.,18.,(180,204,202));
            }
            ScreenView::Settings(lines) => {
                for (i,line) in lines.iter().enumerate() {
                    draw_text_centered(&mut self.pixmap,self.font.as_ref(),line,180.,[104.,180.,244.][i],if i==1 { 28. } else { 19. }, if i==1 {(245,245,245)} else {(146,195,192)});
                }
            }
            ScreenView::Shutdown => {
                draw_arc(&mut self.pixmap, 180.0, 180.0, 150.0, 0.0, 0.999, 8.0, Color::from_rgba8(235, 80, 70, 230));
                draw_text_centered(&mut self.pixmap, self.font.as_ref(), "LOW BATTERY", 180.0, 160.0, 28.0, (255, 190, 185));
                draw_text_centered(&mut self.pixmap, self.font.as_ref(), "SHUTTING DOWN", 180.0, 204.0, 20.0, (220, 160, 160));
            }
        }

        &self.pixmap
    }
}

/// Draw an anti-aliased circular arc centered at (cx, cy), where 0 rad = 12 o'clock clockwise.
pub fn draw_arc(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    start_frac: f32,
    end_frac: f32,
    width: f32,
    color: Color,
) {
    let span = (end_frac - start_frac).clamp(0.0, 1.0);
    if span <= 0.001 {
        return;
    }
    let steps = ((span * 96.0).ceil() as usize).max(4);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = start_frac + span * (i as f32 / steps as f32);
        let angle = t * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
        let x = cx + radius * angle.cos();
        let y = cy + radius * angle.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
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

/// Draw centered text using `fontdue` when available, or a simple 7-segment/block fallback.
pub fn draw_text_centered(
    pixmap: &mut Pixmap,
    font: Option<&Font>,
    text: &str,
    cx: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
) {
    let Some(font) = font else {
        draw_fallback_text(pixmap, text, cx, cy, (px / 10.0).max(2.0) as i32, rgb);
        return;
    };

    let mut glyphs = Vec::with_capacity(text.len());
    let mut total_w = 0.0f32;
    let mut max_h = 0usize;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        total_w += metrics.advance_width;
        max_h = max_h.max(metrics.height);
        glyphs.push((metrics, bitmap));
    }

    let mut cursor_x = cx - total_w / 2.0;
    let baseline_y = cy + (max_h as f32) / 2.0;
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();

    for (m, bmp) in glyphs {
        let gx = cursor_x.round() as i32 + m.xmin;
        let gy = baseline_y.round() as i32 - m.height as i32 - m.ymin;
        for row in 0..m.height {
            for col in 0..m.width {
                let alpha = bmp[row * m.width + col] as u16;
                if alpha == 0 {
                    continue;
                }
                let x = gx + col as i32;
                let y = gy + row as i32;
                if x < 0 || x >= w || y < 0 || y >= h {
                    continue;
                }
                let idx = ((y * w + x) * 4) as usize;
                let inv = 255 - alpha;
                data[idx] = ((rgb.0 as u16 * alpha + data[idx] as u16 * inv) / 255) as u8;
                data[idx + 1] = ((rgb.1 as u16 * alpha + data[idx + 1] as u16 * inv) / 255) as u8;
                data[idx + 2] = ((rgb.2 as u16 * alpha + data[idx + 2] as u16 * inv) / 255) as u8;
                data[idx + 3] = 255;
            }
        }
        cursor_x += m.advance_width;
    }
}

/// Minimal built-in 5x7 pixel font for digits/uppercase so boot works even without a TTF installed.
fn draw_fallback_text(
    pixmap: &mut Pixmap,
    text: &str,
    cx: f32,
    cy: f32,
    scale: i32,
    rgb: (u8, u8, u8),
) {
    let char_w = 6 * scale;
    let char_h = 7 * scale;
    let total_w = (text.chars().count() as i32) * char_w;
    let start_x = cx as i32 - total_w / 2;
    let start_y = cy as i32 - char_h / 2;
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();

    for (ci, ch) in text.chars().enumerate() {
        let rows = glyph_5x7(ch.to_ascii_uppercase());
        let ox = start_x + (ci as i32) * char_w;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 == 0 {
                    continue;
                }
                for sy in 0..scale {
                    for sx in 0..scale {
                        let x = ox + rx * scale + sx;
                        let y = start_y + (ry as i32) * scale + sy;
                        if x >= 0 && x < w && y >= 0 && y < h {
                            let idx = ((y * w + x) * 4) as usize;
                            data[idx] = rgb.0;
                            data[idx + 1] = rgb.1;
                            data[idx + 2] = rgb.2;
                            data[idx + 3] = 255;
                        }
                    }
                }
            }
        }
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '%' => [0x19, 0x1A, 0x02, 0x04, 0x08, 0x0B, 0x13],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        _ => [0; 7],
    }
}
