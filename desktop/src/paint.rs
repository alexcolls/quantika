//! Draws a screen's cells as pixels.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent, Weight, fontdb,
};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};
use unicode_width::UnicodeWidthStr;
use vt100::{Color, CursorStyle};

use crate::tab::{Look, Picture, Rgb};

const FAMILY: &str = "Fira Code";
const LIGHT: &[u8] = include_bytes!("../fonts/FiraCode-Light.ttf");
const BOLD: &[u8] = include_bytes!("../fonts/FiraCode-Bold.ttf");
/// A row's height, over the font's own.
const LINE_HEIGHT: f32 = 1.3;
/// Fira Code's, in ems: above the baseline, below it, and across a character.
const ASCENT: f32 = 0.935;
const DESCENT: f32 = 0.265;
const ADVANCE: f32 = 0.6;

/// A picture of the window, its colors already multiplied by their opacity.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Canvas {
        Canvas {
            width,
            height,
            pixels: vec![[0; 4]; width * height],
        }
    }

    /// Puts `color` over a pixel, `cover` of 255 parts of it. Off the canvas, nothing.
    fn blend(&mut self, x: i32, y: i32, [r, g, b]: Rgb, cover: u8) {
        let inside = x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height;
        if !inside || cover == 0 {
            return;
        }
        let pixel = &mut self.pixels[y as usize * self.width + x as usize];
        let (over, under) = (u32::from(cover), 255 - u32::from(cover));
        for (to, from) in pixel.iter_mut().zip([r, g, b, 255]) {
            *to = ((u32::from(from) * over + u32::from(*to) * under + 127) / 255) as u8;
        }
    }

    fn fill(&mut self, x: Range<i32>, y: Range<i32>, color: Rgb) {
        for y in y {
            for x in x.clone() {
                self.blend(x, y, color, 255);
            }
        }
    }

    /// The window's own background, over rows of pixels: `look`'s, or its gradient, at `opacity`.
    pub fn background(&mut self, rows: Range<usize>, look: &Look, opacity: f32) {
        for y in rows.start..rows.end.min(self.height) {
            let color = match look.gradient {
                None => look.background,
                Some([top, middle, bottom]) => {
                    let at = 2.0 * y as f32 / self.height.max(2) as f32;
                    match at < 1.0 {
                        true => mix(top, middle, at),
                        false => mix(middle, bottom, at - 1.0),
                    }
                }
            };
            let part = |channel: u8| (f32::from(channel) * opacity).round() as u8;
            let [r, g, b] = color.map(part);
            let row = y * self.width;
            self.pixels[row..row + self.width].fill([r, g, b, part(255)]);
        }
    }
}

/// `part` of `b` in `a`.
fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| {
        let (a, b) = (f32::from(a[i]), f32::from(b[i]));
        (a + (b - a) * part).round() as u8
    })
}

/// A character's pixels, placed from its cell's top left.
struct Glyph {
    x: i32,
    y: i32,
    width: usize,
    /// How much of each pixel it covers, or with a color of its own, as emoji have.
    pixels: Vec<(Option<Rgb>, u8)>,
}

/// Where the cursor is in a row, its shape, and whether the window has the focus.
pub type Cursor = (u16, CursorStyle, bool);

pub struct Painter {
    /// Ours, then the system's too but for emoji, then all: each is read once a character isn't in
    /// the one before. Emoji last, as some have signs such as ✔, which are text here.
    fonts: [Option<FontSystem>; 3],
    swash: SwashCache,
    glyphs: HashMap<(String, bool, bool), Rc<Vec<Glyph>>>,
    size: f32,
    /// A cell's size in pixels.
    pub cell: (u32, u32),
}

fn fonts(which: usize) -> FontSystem {
    let mut db = fontdb::Database::new();
    for font in [LIGHT, BOLD] {
        db.load_font_source(fontdb::Source::Binary(Arc::new(font)));
    }
    if which > 0 {
        db.load_system_fonts();
    }
    if which == 1 {
        let emoji: Vec<_> = (db.faces())
            .filter(|face| face.families.iter().any(|(name, _)| name.contains("Emoji")))
            .map(|face| face.id)
            .collect();
        emoji.into_iter().for_each(|id| db.remove_face(id));
    }
    db.set_monospace_family(FAMILY);
    FontSystem::new_with_locale_and_db("en-US".into(), db)
}

impl Painter {
    /// With characters `size` pixels high.
    pub fn new(size: f32) -> Painter {
        let mut painter = Painter {
            fonts: [None, None, None],
            swash: SwashCache::new(),
            glyphs: HashMap::new(),
            size: 0.0,
            cell: (1, 1),
        };
        painter.resize(size);
        painter
    }

    pub fn resize(&mut self, size: f32) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.glyphs.clear();
        let cell = (size * ADVANCE, size * (ASCENT + DESCENT) * LINE_HEIGHT);
        self.cell = (
            (cell.0.round() as u32).max(1),
            (cell.1.round() as u32).max(1),
        );
    }

    fn baseline(&self) -> i32 {
        let spare = self.cell.1 as f32 - self.size * (ASCENT + DESCENT);
        (spare / 2.0 + self.size * ASCENT).round() as i32
    }

    fn glyph(&mut self, text: &str, bold: bool, italic: bool) -> Rc<Vec<Glyph>> {
        let key = (text.to_owned(), bold, italic);
        if let Some(glyph) = self.glyphs.get(&key) {
            return glyph.clone();
        }
        let only = text.chars().next().filter(|c| c.len_utf8() == text.len());
        let drawn = only.and_then(|c| lines(c, self.cell, self.size));
        let glyphs = Rc::new(match drawn {
            Some(glyph) => vec![glyph],
            None => self.shape(text, bold, italic),
        });
        self.glyphs.insert(key, glyphs.clone());
        glyphs
    }

    /// `text` in our font, or else in the first of the system's that has it.
    fn shape(&mut self, text: &str, bold: bool, italic: bool) -> Vec<Glyph> {
        // What takes two cells is emoji if any font has it as one, and so is what says it is.
        let emoji = text.width() > 1 || text.contains('\u{FE0F}');
        let order: &[usize] = if emoji { &[0, 2] } else { &[0, 1, 2] };
        for &which in order {
            if let Some(glyphs) = self.shape_with(which, text, bold, italic) {
                return glyphs;
            }
        }
        match text {
            "?" => Vec::new(),
            _ => self.shape("?", bold, italic), // No font has it.
        }
    }

    /// `text` in `fonts[which]`, or `None` if they haven't got it.
    fn shape_with(
        &mut self,
        which: usize,
        text: &str,
        bold: bool,
        italic: bool,
    ) -> Option<Vec<Glyph>> {
        let baseline = self.baseline();
        let room = self.cell.0 as f32 * text.width().max(1) as f32;
        let fonts = self.fonts[which].get_or_insert_with(|| fonts(which));
        let attrs = Attrs::new().family(Family::Name(FAMILY)).weight(if bold {
            Weight::BOLD
        } else {
            Weight::LIGHT
        });
        let mut size = self.size;
        let found = loop {
            let mut buffer = Buffer::new(fonts, Metrics::new(size, size));
            buffer.set_text(text, &attrs, Shaping::Advanced, None);
            buffer.shape_until_scroll(fonts, false);
            let glyphs: Vec<_> = (buffer.layout_runs())
                .flat_map(|run| run.glyphs.iter().cloned())
                .collect();
            if glyphs.iter().any(|glyph| glyph.glyph_id == 0) {
                return None;
            }
            // Another font's may be too wide for its cells. An icon isn't made smaller, as those
            // who use them leave a space after it.
            let wide: f32 = glyphs.iter().map(|glyph| glyph.w).sum();
            let icon = text.starts_with(|c| matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..));
            if which > 0 && !icon && size == self.size && wide > room * 1.05 {
                size *= room / wide;
                continue;
            }
            break glyphs;
        };
        let mut glyphs = Vec::new();
        for glyph in found {
            let glyph = glyph.physical((0.0, 0.0), 1.0);
            let image = self.swash.get_image_uncached(fonts, glyph.cache_key);
            let Some(image) = image else { continue };
            let pixels = match image.content {
                SwashContent::Mask => image.data.iter().map(|&cover| (None, cover)).collect(),
                SwashContent::Color | SwashContent::SubpixelMask => (image.data.as_chunks::<4>().0)
                    .iter()
                    .map(|&[r, g, b, a]| (Some([r, g, b]), a))
                    .collect(),
            };
            glyphs.push(Glyph {
                x: glyph.x + image.placement.left,
                y: baseline + glyph.y - image.placement.top,
                width: image.placement.width as usize,
                pixels,
            });
        }
        if italic {
            glyphs.iter_mut().for_each(|glyph| slant(glyph, baseline));
        }
        Some(glyphs)
    }

    /// Draws a row of cells with its top left at `x` and `y`, over the background.
    #[allow(clippy::too_many_arguments)]
    pub fn row(
        &mut self,
        canvas: &mut Canvas,
        (x, y): (u32, u32),
        row: u16,
        cells: &[vt100::Cell],
        look: &Look,
        pictures: &HashMap<char, Picture>,
        cursor: Option<Cursor>,
    ) {
        let (width, height) = (self.cell.0 as i32, self.cell.1 as i32);
        let (left, top) = (x as i32, y as i32);
        let line = (self.size / 14.0).round().max(1.0) as i32;
        // Behind every character first: some reach into the next cell.
        for (column, cell) in cells.iter().enumerate() {
            let at = left + column as i32 * width;
            let (_, background) = colors(cell, look);
            if let Some(background) = background {
                canvas.fill(at..at + width, top..top + height, background);
            }
            let mark = cell.contents().chars().next();
            if let Some(picture) = mark.and_then(|mark| pictures.get(&mark)) {
                let from = (
                    (column as u16).saturating_sub(picture.column) as i32 * width,
                    row.saturating_sub(picture.row) as i32 * height,
                );
                for (dy, dx) in (0..height).flat_map(|dy| (0..width).map(move |dx| (dy, dx))) {
                    let pixel = (picture.image)
                        .get_pixel_checked((from.0 + dx) as u32, (from.1 + dy) as u32);
                    if let Some(&image::Rgba([r, g, b, a])) = pixel {
                        canvas.blend(at + dx, top + dy, [r, g, b], a);
                    }
                }
            }
        }
        for (column, cell) in cells.iter().enumerate() {
            let at = left + column as i32 * width;
            let wide = if cell.is_wide() { 2 * width } else { width };
            let (mut color, _) = colors(cell, look);
            if let Some((_, style, focused)) = cursor.filter(|cursor| cursor.0 as usize == column) {
                use CursorStyle::*;
                let (across, down) = (at..at + wide, top..top + height);
                match style {
                    _ if !focused => {
                        for y in [down.start..down.start + line, down.end - line..down.end] {
                            canvas.fill(across.clone(), y, look.cursor);
                        }
                        for x in [
                            across.start..across.start + line,
                            across.end - line..across.end,
                        ] {
                            canvas.fill(x, down.clone(), look.cursor);
                        }
                    }
                    BlinkUnderline | SteadyUnderline => {
                        canvas.fill(across, down.end - 2 * line..down.end, look.cursor);
                    }
                    BlinkVerticalBar | SteadyVerticalBar => {
                        canvas.fill(at..at + 2 * line, down, look.cursor)
                    }
                    _ => {
                        canvas.fill(across, down, look.cursor);
                        color = look.background;
                    }
                }
            }
            let text = cell.contents();
            if cell.underline() {
                let under = top + self.baseline() + 2 * line;
                canvas.fill(at..at + wide, under..under + line, color);
            }
            let marked = |c: char| pictures.contains_key(&c);
            if text.is_empty() || text == " " || text.starts_with(marked) {
                continue;
            }
            for glyph in self.glyph(text, cell.bold(), cell.italic()).iter() {
                for (index, &(own, cover)) in glyph.pixels.iter().enumerate() {
                    let (dx, dy) = (index % glyph.width, index / glyph.width);
                    let y = glyph.y + dy as i32;
                    // Its row's own pixels only: the others' may not be drawn again.
                    if (0..height).contains(&y) {
                        let x = at + glyph.x + dx as i32;
                        canvas.blend(x, top + y, own.unwrap_or(color), cover);
                    }
                }
            }
        }
    }
}

/// Leans a glyph to the right, as our font has no italics.
fn slant(glyph: &mut Glyph, baseline: i32) {
    if glyph.width == 0 {
        return;
    }
    let lean = |row: usize| (baseline - glyph.y - row as i32).max(0) as usize / 5;
    let width = glyph.width + lean(0);
    let mut pixels = vec![(None, 0); glyph.pixels.len() / glyph.width * width];
    for (index, &pixel) in glyph.pixels.iter().enumerate() {
        let (x, y) = (index % glyph.width, index / glyph.width);
        pixels[y * width + x + lean(y)] = pixel;
    }
    (glyph.width, glyph.pixels) = (width, pixels);
}

/// A cell's text color, and its background's unless it's the window's own.
fn colors(cell: &vt100::Cell, look: &Look) -> (Rgb, Option<Rgb>) {
    let rgb = |color| match color {
        Color::Default => None,
        Color::Rgb(r, g, b) => Some([r, g, b]),
        Color::Idx(index @ 0..16) => Some(look.palette[index as usize]),
        Color::Idx(index @ 16..232) => {
            let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
            let index = index - 16;
            Some([index / 36, index / 6 % 6, index % 6].map(level))
        }
        Color::Idx(gray) => Some([8 + 10 * (gray - 232); 3]),
    };
    let text = match cell.fgcolor() {
        Color::Idx(index @ 0..8) if cell.bold() => Color::Idx(index + 8),
        color => color,
    };
    let (mut text, mut background) = (rgb(text).unwrap_or(look.foreground), rgb(cell.bgcolor()));
    if cell.inverse() {
        let behind = background.unwrap_or(look.background);
        (text, background) = (behind, Some(text));
    }
    if cell.dim() {
        text = mix(text, background.unwrap_or(look.background), 0.4);
    }
    (text, background)
}

/// The arms of U+2500 to U+257F from the cell's middle: up, right, down and left, two bits each,
/// for none, light, heavy and double. 0 for dashes, curves and diagonals.
#[rustfmt::skip]
const ARMS: [u8; 128] = [
    0x44, 0x88, 0x11, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x14, 0x18, 0x24, 0x28,
    0x50, 0x90, 0x60, 0xA0, 0x05, 0x09, 0x06, 0x0A, 0x41, 0x81, 0x42, 0x82, 0x15, 0x19, 0x16, 0x25,
    0x26, 0x1A, 0x29, 0x2A, 0x51, 0x91, 0x52, 0x61, 0x62, 0x92, 0xA1, 0xA2, 0x54, 0x94, 0x58, 0x98,
    0x64, 0xA4, 0x68, 0xA8, 0x45, 0x85, 0x49, 0x89, 0x46, 0x86, 0x4A, 0x8A, 0x55, 0x95, 0x59, 0x99,
    0x56, 0x65, 0x66, 0x96, 0x5A, 0xA5, 0x69, 0x9A, 0xA9, 0xA6, 0x6A, 0xAA, 0x00, 0x00, 0x00, 0x00,
    0xCC, 0x33, 0x1C, 0x34, 0x3C, 0xD0, 0x70, 0xF0, 0x0D, 0x07, 0x0F, 0xC1, 0x43, 0xC3, 0x1D, 0x37,
    0x3F, 0xD1, 0x73, 0xF3, 0xDC, 0x74, 0xFC, 0xCD, 0x47, 0xCF, 0xDD, 0x77, 0xFF, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x40, 0x01, 0x04, 0x10, 0x80, 0x02, 0x08, 0x20, 0x48, 0x21, 0x84, 0x12,
];

/// Box lines, blocks and braille dots, drawn to fill their cell, so they meet the next one's: a
/// font's leave gaps between rows this far apart.
fn lines(c: char, (width, height): (u32, u32), size: f32) -> Option<Glyph> {
    let code = u32::from(c);
    let (w, h) = (width as f32, height as f32);
    let mut pixmap = Pixmap::new(width, height)?;
    let mut paint = Paint::default();
    let mut fill = |x0: f32, y0: f32, x1: f32, y1: f32, cover: u8| {
        paint.set_color_rgba8(255, 255, 255, cover);
        paint.anti_alias = false;
        // Clearing is how a double line's gap is cut.
        paint.blend_mode = match cover {
            0 => tiny_skia::BlendMode::Clear,
            _ => tiny_skia::BlendMode::SourceOver,
        };
        if let Some(rect) = Rect::from_ltrb(x0.round(), y0.round(), x1.round(), y1.round()) {
            pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    };
    let light = (size / 14.0).round().max(1.0);
    // The light line's left and top, whole pixels, for a curve's ends to meet it.
    let (cx, cy) = (((w - light) / 2.0).floor(), ((h - light) / 2.0).floor());
    match code {
        0x2500..0x2580 if ARMS[code as usize - 0x2500] != 0 => {
            let arms: [u8; 4] =
                std::array::from_fn(|arm| ARMS[code as usize - 0x2500] >> (2 * arm) & 3);
            // An arm `out` pixels thicker than the light line on each side, past the middle by that.
            let mut arm = |which: usize, out: f32, cover: u8| {
                let (x0, x1, y0, y1) = (cx - out, cx + light + out, cy - out, cy + light + out);
                match which {
                    0 => fill(x0, 0.0, x1, y1, cover),
                    1 => fill(x0, y0, w, y1, cover),
                    2 => fill(x0, y0, x1, h, cover),
                    _ => fill(0.0, y0, x1, y1, cover),
                }
            };
            for (weight, out, cover) in
                [(3, light, 255), (3, 0.0, 0), (2, light, 255), (1, 0.0, 255)]
            {
                for which in (0..4).filter(|&which| arms[which] == weight) {
                    arm(which, out, cover);
                }
            }
        }
        // ╭ ╮ ╯ ╰ and ╱ ╲ ╳
        0x256D..=0x2573 => {
            let (mx, my) = (cx + light / 2.0, cy + light / 2.0);
            let mut path = PathBuilder::new();
            if code <= 0x2570 {
                let side = if matches!(code, 0x256D | 0x2570) {
                    w
                } else {
                    0.0
                };
                let end = if matches!(code, 0x256D | 0x256E) {
                    h
                } else {
                    0.0
                };
                let round = (w - mx).min(h - my).min(mx).min(my);
                path.move_to(mx, end);
                path.line_to(mx, my + (end - my).signum() * round);
                path.quad_to(mx, my, mx + (side - mx).signum() * round, my);
                path.line_to(side, my);
            }
            if matches!(code, 0x2571 | 0x2573) {
                path.move_to(0.0, h);
                path.line_to(w, 0.0);
            }
            if matches!(code, 0x2572 | 0x2573) {
                path.move_to(0.0, 0.0);
                path.line_to(w, h);
            }
            let stroke = Stroke {
                width: light,
                ..Stroke::default()
            };
            paint.set_color_rgba8(255, 255, 255, 255);
            pixmap.stroke_path(
                &path.finish()?,
                &paint,
                &stroke,
                Transform::identity(),
                None,
            );
        }
        0x2580 => fill(0.0, 0.0, w, h / 2.0, 255),
        0x2581..=0x2588 => fill(0.0, h - h * (code - 0x2580) as f32 / 8.0, w, h, 255),
        0x2589..=0x258F => fill(0.0, 0.0, w * (0x2590 - code) as f32 / 8.0, h, 255),
        0x2590 => fill(w / 2.0, 0.0, w, h, 255),
        0x2591..=0x2593 => fill(0.0, 0.0, w, h, (64 * (code - 0x2590)) as u8),
        0x2594 => fill(0.0, 0.0, w, h / 8.0, 255),
        0x2595 => fill(w * 7.0 / 8.0, 0.0, w, h, 255),
        // Quarters: upper left, upper right, lower left and lower right.
        0x2596..=0x259F => {
            let quarters = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][code as usize - 0x2596];
            for quarter in (0..4).filter(|quarter| quarters >> quarter & 1 == 1) {
                let (x, y) = (
                    (quarter % 2) as f32 * w / 2.0,
                    (quarter / 2) as f32 * h / 2.0,
                );
                fill(x, y, x + w / 2.0, y + h / 2.0, 255);
            }
        }
        0x2800..=0x28FF => {
            let radius = (w / 4.0).min(h / 8.0) * 0.6;
            let mut path = PathBuilder::new();
            // The first six dots go down the left column, then the right, and the last two below.
            let dots = [
                (0, 0),
                (0, 1),
                (0, 2),
                (1, 0),
                (1, 1),
                (1, 2),
                (0, 3),
                (1, 3),
            ];
            for (_, (x, y)) in (dots.iter().enumerate()).filter(|(dot, _)| code >> dot & 1 == 1) {
                path.push_circle(
                    (*x as f32 + 0.5) * w / 2.0,
                    (*y as f32 + 0.5) * h / 4.0,
                    radius,
                );
            }
            if let Some(path) = path.finish() {
                paint.set_color_rgba8(255, 255, 255, 255);
                paint.anti_alias = true;
                let whole = Transform::identity();
                pixmap.fill_path(&path, &paint, FillRule::Winding, whole, None);
            }
        }
        _ => return None,
    }
    Some(Glyph {
        x: 0,
        y: 0,
        width: width as usize,
        pixels: pixmap
            .pixels()
            .iter()
            .map(|pixel| (None, pixel.alpha()))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of `text` drawn at `size`, opaque, and the painter.
    fn draw(text: &str, (rows, columns): (u16, u16)) -> (Canvas, Painter) {
        let size = |n| std::num::NonZeroU16::new(n).unwrap();
        let mut parser = vt100::Parser::new(size(rows), size(columns), 0);
        parser.process(text.as_bytes());
        let mut painter = Painter::new(16.0);
        let (width, height) = painter.cell;
        let (w, h) = (width * u32::from(columns), height * u32::from(rows));
        let mut canvas = Canvas::new(w as usize, h as usize);
        let look = Look {
            gradient: None,
            ..Look::default()
        };
        canvas.background(0..h as usize, &look, 1.0);
        for row in 0..rows {
            let cells: Vec<_> = (0..columns)
                .map(|column| parser.screen().cell(row, column).unwrap().clone())
                .collect();
            let at = (0, u32::from(row) * height);
            painter.row(&mut canvas, at, row, &cells, &look, &HashMap::new(), None);
        }
        (canvas, painter)
    }

    #[test]
    fn a_box_has_no_gaps_and_its_curves_meet_its_lines() {
        for text in [
            "╭─╮\r\n│ │\r\n╰─╯",
            "┏━┓\r\n┃ ┃\r\n┗━┛",
            "┌─┐\r\n│ │\r\n└─┘",
        ] {
            let (canvas, painter) = draw(text, (3, 3));
            let (width, height) = (painter.cell.0 as usize, painter.cell.1 as usize);
            let ink =
                |x: usize, y: usize| canvas.pixels[y * canvas.width + x][..3] != [0x0E, 0x11, 0x16];
            let (left, middle) = (0..width, height / 2..canvas.height - height / 2);
            for y in middle {
                assert!(
                    left.clone().any(|x| ink(x, y)),
                    "{text}: the left side, at {y}"
                );
            }
            for x in width / 2..canvas.width - width / 2 {
                assert!((0..height).any(|y| ink(x, y)), "{text}: the top, at {x}");
            }
            assert!(
                !ink(width + width / 2, height + height / 2),
                "{text}: empty inside"
            );
        }
    }

    #[test]
    fn text_is_drawn_in_its_colors_and_bold_is_heavier() {
        let ink = |text: &str| {
            let (canvas, _) = draw(text, (1, 2));
            (canvas.pixels.iter()).map(|p| u64::from(p[0])).sum::<u64>()
        };
        let empty = ink("");
        assert!(ink("M") > empty);
        assert!(ink("\x1b[1mM") > ink("M"));
        assert_ne!(ink("\x1b[31mM"), ink("\x1b[32mM"));
        let (canvas, _) = draw("\x1b[48;2;1;2;3m ", (1, 2));
        assert_eq!(canvas.pixels[0], [1, 2, 3, 255]);
    }

    #[test]
    fn the_background_lets_the_desktop_through() {
        let mut canvas = Canvas::new(1, 3);
        canvas.background(0..3, &Look::default(), 0.5);
        assert_eq!(canvas.pixels[0], [0x0B, 0x0D, 0x11, 128], "half of #151A21");
        canvas.blend(0, 0, [255; 3], 255);
        assert_eq!(canvas.pixels[0], [255; 4], "text is solid");
    }
}
