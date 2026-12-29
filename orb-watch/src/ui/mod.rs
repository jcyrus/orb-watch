pub mod ai_orb;
pub mod clock;
pub mod drawer;
pub mod nfc;
pub mod settings;
pub mod shade;
pub mod translate;
pub mod update_mode;

use crate::config::LanguagePair;
use crate::hw::fb::{HEIGHT, WIDTH};
use crate::hw::nfc::KeyCardUiState;
use crate::hw::power::PowerState;
use crate::hw::update_mode::UpdateModeSnapshot;
use crate::settings::SettingsView;
use crate::translate::TranslatorState;
use fontdue::Font;
use std::time::Instant;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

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
    Listening { hands_free: bool },
    Thinking,
    Speaking,
    Error,
}

#[derive(Debug, Clone)]
pub enum ScreenView {
    Clock(ClockFace),
    Drawer { selected: usize },
    Translate,
    Timer([String; 3]),
    Settings(SettingsView),
    UpdateMode,
    Notice { title: String, body: String, hint: String },
    Quick {
        brightness: u32,
        reveal: i32,
        face: ClockFace,
        power_saver: bool,
        focus: Option<usize>,
    },
    Level(Option<(i32, i32)>),
    KeyCard,
    Ai { phase: AiPhase, rms: f32, tick: u32 },
    Transcript { scroll: i32 },
    /// Critical battery countdown before graceful poweroff.
    Shutdown,
}

pub struct FontSet {
    pub primary: Option<Font>,
    pub fallback: Option<Font>,
}

impl FontSet {
    pub fn load(font_path: &str, fallback_path: &str) -> Self {
        let primary = std::fs::read(font_path)
            .ok()
            .and_then(|bytes| Font::from_bytes(bytes, fontdue::FontSettings::default()).ok());
        if primary.is_some() {
            eprintln!("[ui] loaded primary font from {font_path}");
        } else {
            eprintln!("[ui] no primary font at {font_path}; using minimal built-in glyphs");
        }
        let fallback = if fallback_path.is_empty() {
            None
        } else {
            std::fs::read(fallback_path)
                .ok()
                .and_then(|bytes| Font::from_bytes(bytes, fontdue::FontSettings::default()).ok())
        };
        if fallback.is_some() {
            eprintln!("[ui] loaded fallback font from {fallback_path}");
        }
        Self { primary, fallback }
    }

    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            primary: None,
            fallback: None,
        }
    }

    pub fn has_any(&self) -> bool {
        self.primary.is_some() || self.fallback.is_some()
    }

    fn pick(&self, ch: char) -> Option<&Font> {
        if let Some(p) = self.primary.as_ref() {
            if p.lookup_glyph_index(ch) != 0 {
                return Some(p);
            }
        }
        if let Some(fb) = self.fallback.as_ref() {
            if fb.lookup_glyph_index(ch) != 0 {
                return Some(fb);
            }
        }
        self.primary.as_ref().or(self.fallback.as_ref())
    }

    pub fn advance_width(&self, ch: char, px: f32) -> f32 {
        if let Some(font) = self.pick(ch) {
            let w = font.metrics(ch, px).advance_width;
            if w > 0.0 {
                return w;
            }
        }
        if is_wide_glyph(ch) {
            px
        } else {
            px * 0.58
        }
    }
}

pub struct RenderContext<'a> {
    pub power: &'a PowerState,
    pub power_saver: bool,
    pub last_reply: &'a str,
    pub status_banner: Option<&'a str>,
    pub drawer_pair_badge: &'a str,
    pub timer: Option<Instant>,
    pub translator: &'a TranslatorState,
    pub active_pair: &'a LanguagePair,
    pub key_card: &'a KeyCardUiState,
    pub update_mode: Option<&'a UpdateModeSnapshot>,
    pub aod: bool,
}

pub struct Renderer {
    fonts: FontSet,
    /// Optional medium-weight face for watchface numerals/labels; falls back to `fonts`.
    medium: Option<FontSet>,
    pixmap: Pixmap,
}

impl Renderer {
    pub fn new(font_path: &str, fallback_font_path: &str, medium_font_path: &str) -> Self {
        let medium = if medium_font_path.is_empty() {
            None
        } else {
            let set = FontSet::load(medium_font_path, fallback_font_path);
            set.primary.is_some().then_some(set)
        };
        Self {
            fonts: FontSet::load(font_path, fallback_font_path),
            medium,
            pixmap: Pixmap::new(WIDTH as u32, HEIGHT as u32).expect("360x360 pixmap"),
        }
    }

    pub fn fonts(&self) -> &FontSet {
        &self.fonts
    }

    pub fn render(&mut self, view: &ScreenView, ctx: &RenderContext<'_>) -> &Pixmap {
        self.pixmap.fill(Color::BLACK);

        match view {
            ScreenView::Clock(face) => {
                clock::draw(
                    &mut self.pixmap,
                    &self.fonts,
                    self.medium.as_ref().unwrap_or(&self.fonts),
                    *face,
                    ctx.power,
                    ctx.power_saver,
                    ctx.status_banner,
                    ctx.aod,
                );
            }
            ScreenView::Drawer { selected } => {
                drawer::draw(
                    &mut self.pixmap,
                    &self.fonts,
                    *selected,
                    ctx.drawer_pair_badge,
                    ctx.timer,
                );
            }
            ScreenView::Translate => {
                translate::draw(
                    &mut self.pixmap,
                    &self.fonts,
                    ctx.translator,
                    ctx.active_pair,
                );
            }
            ScreenView::KeyCard => {
                nfc::draw(&mut self.pixmap, &self.fonts, ctx.key_card);
            }
            ScreenView::Timer(lines) => {
                let accent = (246, 193, 111);
                for (i, line) in lines.iter().enumerate() {
                    draw_text_centered(
                        &mut self.pixmap,
                        &self.fonts,
                        line,
                        180.,
                        [104., 180., 244.][i],
                        if i == 1 { 28. } else { 19. },
                        if i == 1 { (245, 245, 245) } else { accent },
                    );
                }
            }
            ScreenView::Settings(view) => {
                settings::draw(&mut self.pixmap, &self.fonts, view);
            }
            ScreenView::UpdateMode => {
                if let Some(snap) = ctx.update_mode {
                    update_mode::draw(&mut self.pixmap, &self.fonts, snap);
                } else {
                    draw_text_centered(
                        &mut self.pixmap,
                        &self.fonts,
                        "UPDATE MODE",
                        180.,
                        180.,
                        20.,
                        (116, 197, 178),
                    );
                }
            }
            ScreenView::Notice { title, body, hint } => {
                draw_text_centered(&mut self.pixmap, &self.fonts, title, 180., 104., 19., (146, 195, 192));
                draw_text_centered(&mut self.pixmap, &self.fonts, body, 180., 180., 24., (245, 245, 245));
                draw_text_centered(&mut self.pixmap, &self.fonts, hint, 180., 244., 16., (146, 195, 192));
            }
            ScreenView::Ai { phase, rms, tick } => {
                ai_orb::draw(&mut self.pixmap, &self.fonts, *phase, *rms, *tick, ctx.last_reply);
            }
            ScreenView::Transcript { scroll } => {
                ai_orb::draw_transcript(&mut self.pixmap, &self.fonts, ctx.last_reply, *scroll);
            }
            ScreenView::Quick {
                brightness,
                reveal,
                face,
                power_saver,
                focus,
            } => {
                if *reveal < 360 {
                    clock::draw(
                        &mut self.pixmap,
                        &self.fonts,
                        self.medium.as_ref().unwrap_or(&self.fonts),
                        *face,
                        ctx.power,
                        ctx.power_saver,
                        ctx.status_banner,
                        false,
                    );
                }
                shade::draw(
                    &mut self.pixmap,
                    &self.fonts,
                    *reveal,
                    *brightness,
                    ctx.power,
                    *power_saver,
                    *focus,
                );
            }
            ScreenView::Level(position) => {
                draw_arc(&mut self.pixmap, 180., 180., 92., 0., 0.999, 2., Color::from_rgba8(98, 130, 128, 255));
                draw_arc(&mut self.pixmap, 180., 180., 14., 0., 0.999, 2., Color::WHITE);
                if let Some((x, y)) = position {
                    let dx = *x as f32 / 4096.;
                    let dy = *y as f32 / 4096.;
                    let scale = 85. / dx.hypot(dy).max(1.);
                    draw_arc(
                        &mut self.pixmap,
                        180. + dx * scale,
                        180. + dy * scale,
                        7.,
                        0.,
                        0.999,
                        7.,
                        Color::from_rgba8(146, 220, 197, 255),
                    );
                }
                draw_text_centered(
                    &mut self.pixmap,
                    &self.fonts,
                    if position.is_some() { "Bubble level" } else { "Reading sensor" },
                    180.,
                    60.,
                    18.,
                    (180, 204, 202),
                );
            }
            ScreenView::Shutdown => {
                draw_arc(&mut self.pixmap, 180.0, 180.0, 150.0, 0.0, 0.999, 8.0, Color::from_rgba8(235, 80, 70, 230));
                draw_text_centered(&mut self.pixmap, &self.fonts, "LOW BATTERY", 180.0, 160.0, 28.0, (255, 190, 185));
                draw_text_centered(&mut self.pixmap, &self.fonts, "SHUTTING DOWN", 180.0, 204.0, 20.0, (220, 160, 160));
            }
        }

        &self.pixmap
    }
}

pub fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, radius: f32, color: Color) {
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

pub fn draw_line(
    pixmap: &mut Pixmap,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    width: f32,
    color: Color,
) {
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

pub fn fill_pill(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    w: f32,
    h: f32,
    fill: Color,
    border: Option<Color>,
) {
    let r = h / 2.0;
    let x0 = cx - w / 2.0;
    let y0 = cy - r;
    let inner_w = (w - h).max(0.0);
    let mut paint = Paint::default();
    paint.set_color(fill);
    paint.anti_alias = true;
    if let Some(rect) = Rect::from_xywh(x0 + r, y0, inner_w, h) {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
    fill_circle(pixmap, x0 + r, cy, r, fill);
    fill_circle(pixmap, x0 + w - r, cy, r, fill);

    if let Some(stroke_col) = border {
        draw_line(pixmap, x0 + r, y0 + 1.0, x0 + w - r, y0 + 1.0, 1.5, stroke_col);
        draw_line(
            pixmap,
            x0 + r,
            y0 + h - 1.0,
            x0 + w - r,
            y0 + h - 1.0,
            1.5,
            stroke_col,
        );
        draw_arc(pixmap, x0 + r, cy, r - 0.75, 0.5, 1.0, 1.5, stroke_col);
        draw_arc(pixmap, x0 + w - r, cy, r - 0.75, 0.0, 0.5, 1.5, stroke_col);
    }
}

fn is_wide_glyph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xAC00..=0xD7AF
    )
}

/// Wraps UTF-8 text (including Vietnamese diacritics and spaceless CJK scripts) by pixel width.
pub fn wrap_text_px(fonts: &FontSet, text: &str, px: f32, max_width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0.0f32;
        let space_w = fonts.advance_width(' ', px);

        for word in trimmed.split_whitespace() {
            let word_w: f32 = word.chars().map(|c| fonts.advance_width(c, px)).sum();
            if word_w > max_width {
                if !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                    cur_w = 0.0;
                }
                for ch in word.chars() {
                    let cw = fonts.advance_width(ch, px);
                    if !cur.is_empty() && cur_w + cw > max_width {
                        lines.push(std::mem::take(&mut cur));
                        cur_w = 0.0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
                continue;
            }
            if !cur.is_empty() && cur_w + space_w + word_w > max_width {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0.0;
            }
            if !cur.is_empty() {
                cur.push(' ');
                cur_w += space_w;
            }
            cur.push_str(word);
            cur_w += word_w;
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines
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

#[derive(Clone, Copy)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

/// Draw text using `FontSet` (`primary` + optional `fallback`), or a simple 5x7 fallback.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_aligned(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    text: &str,
    anchor_x: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
    align: TextAlign,
) {
    draw_text_tracked(pixmap, fonts, text, anchor_x, cy, px, rgb, align, 0.0);
}

/// Like [`draw_text_aligned`] with extra letter spacing (`tracking` px) between glyphs.
#[allow(clippy::too_many_arguments)]
pub fn draw_text_tracked(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    text: &str,
    anchor_x: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
    align: TextAlign,
    tracking: f32,
) {
    if !fonts.has_any() {
        let char_w = 6.0 * (px / 10.0).max(2.0);
        let total_w = (text.chars().count() as f32) * char_w;
        let cx = match align {
            TextAlign::Left => anchor_x + total_w / 2.0,
            TextAlign::Center => anchor_x,
            TextAlign::Right => anchor_x - total_w / 2.0,
        };
        draw_fallback_text(pixmap, text, cx, cy, (px / 10.0).max(2.0) as i32, rgb);
        return;
    }

    let mut glyphs = Vec::with_capacity(text.len());
    let mut total_w = 0.0f32;
    let mut max_h = 0usize;
    for ch in text.chars() {
        let Some(font) = fonts.pick(ch) else {
            continue;
        };
        let (metrics, bitmap) = font.rasterize(ch, px);
        total_w += metrics.advance_width;
        max_h = max_h.max(metrics.height);
        glyphs.push((metrics, bitmap));
    }
    let glyph_count = glyphs.len();
    if glyph_count > 1 {
        total_w += tracking * (glyph_count - 1) as f32;
    }

    let mut cursor_x = match align {
        TextAlign::Left => anchor_x,
        TextAlign::Center => anchor_x - total_w / 2.0,
        TextAlign::Right => anchor_x - total_w,
    };
    let baseline_y = cy + (max_h as f32) / 2.0;
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();

    for (i, (m, bmp)) in glyphs.into_iter().enumerate() {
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
        if i + 1 < glyph_count {
            cursor_x += tracking;
        }
    }
}

pub fn draw_text_centered(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    text: &str,
    cx: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
) {
    draw_text_aligned(pixmap, fonts, text, cx, cy, px, rgb, TextAlign::Center);
}

pub fn draw_text_left(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    text: &str,
    x: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
) {
    draw_text_aligned(pixmap, fonts, text, x, cy, px, rgb, TextAlign::Left);
}

pub fn draw_text_right(
    pixmap: &mut Pixmap,
    fonts: &FontSet,
    text: &str,
    x: f32,
    cy: f32,
    px: f32,
    rgb: (u8, u8, u8),
) {
    draw_text_aligned(pixmap, fonts, text, x, cy, px, rgb, TextAlign::Right);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_text_px_handles_english_vietnamese_and_cjk() {
        let fonts = FontSet::empty();
        let en = wrap_text_px(&fonts, "Where is the closest train station?", 22.0, 240.0);
        assert!(en.len() >= 2);

        let vi = wrap_text_px(&fonts, "Tiếng Việt rất đẹp và rõ ràng", 22.0, 240.0);
        assert!(vi.len() >= 2);
        assert!(vi.iter().all(|l| !l.is_empty()));

        let zh = wrap_text_px(&fonts, "请问最近的地铁站在哪里，需要走多久？", 22.0, 220.0);
        assert!(zh.len() >= 2);
        assert_eq!(zh.concat(), "请问最近的地铁站在哪里，需要走多久？");
    }
}
