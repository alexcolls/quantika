//! Charts in pixels, drawn with tiny-skia for `media` to show: prices as candles or a line,
//! with the volume under them, the last price dashed across and a cursor's line; and lines over
//! time, like a run's equity, with its fills marked. Transparent behind, so the theme shows
//! through. The labels around them are the caller's, as terminal text.

use image::RgbaImage;
use quantika_core::Bar;
use ratatui::style::Color;
use resvg::tiny_skia::{
    FillRule, Paint, PathBuilder, Pixmap, Rect as Area, Stroke, StrokeDash, Transform,
};

use crate::theme::{self, FALL, MUTED, RISE};

/// An indicator's line over the prices: yellow, apart from the candles' green and red.
pub const OVERLAY: Color = Color::Yellow;

/// The share of the height the volume takes, at the bottom.
const VOLUME: f32 = 0.18;

/// What a chart shows: its bars, as candles or a line of closes, an indicator's line over them,
/// a value a bar or none, the bar the cursor is on, if any, and the prices from its bottom to its
/// top.
pub struct Plot<'a> {
    pub bars: &'a [Bar],
    pub candles: bool,
    pub overlay: &'a [f64],
    pub cursor: Option<usize>,
    pub range: (f64, f64),
}

/// The prices `bars` span, low and high, with a little room over and under them.
pub fn range(bars: &[Bar]) -> (f64, f64) {
    let lows = bars.iter().map(|bar| bar.low.to_f64());
    let highs = bars.iter().map(|bar| bar.high.to_f64());
    let (low, high) = (
        lows.fold(f64::INFINITY, f64::min),
        highs.fold(f64::NEG_INFINITY, f64::max),
    );
    padded(low, high)
}

/// `low` to `high`, with a little room over and under.
fn padded(low: f64, high: f64) -> (f64, f64) {
    if !low.is_finite() || !high.is_finite() {
        return (0.0, 1.0);
    }
    let room = ((high - low) * 0.05).max(high.abs() * 1e-4).max(1e-9);
    (low - room, high + room)
}

/// A line through `points`, x then y, and whether the area between it and zero, or the bottom
/// when zero is off the chart, is filled faintly.
pub struct Series {
    pub points: Vec<(f64, f64)>,
    pub color: Color,
    pub fill: bool,
}

/// A fill, at `x` and its price `y`: ▲ under a buy, ▼ over a sell.
pub struct Mark {
    pub x: f64,
    pub y: f64,
    pub buy: bool,
}

/// The x that `series` span, and the y, with a little room over and under.
pub fn bounds(series: &[Series]) -> ((f64, f64), (f64, f64)) {
    let points = || series.iter().flat_map(|series| series.points.iter());
    let low = |values: &mut dyn Iterator<Item = f64>| values.fold(f64::INFINITY, f64::min);
    let high = |values: &mut dyn Iterator<Item = f64>| values.fold(f64::NEG_INFINITY, f64::max);
    let (x0, x1) = (
        low(&mut points().map(|p| p.0)),
        high(&mut points().map(|p| p.0)),
    );
    let x = match (x0.is_finite(), x1 > x0) {
        (false, _) => (0.0, 1.0),
        (true, true) => (x0, x1),
        (true, false) => (x0, x0 + 1.0),
    };
    (
        x,
        padded(
            low(&mut points().map(|p| p.1)),
            high(&mut points().map(|p| p.1)),
        ),
    )
}

/// `series` and `marks` drawn `width` by `height` pixels over `bounds`, x then y.
pub fn lines(
    series: &[Series],
    marks: &[Mark],
    ((x0, x1), (low, high)): ((f64, f64), (f64, f64)),
    width: u32,
    height: u32,
) -> Option<RgbaImage> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let (w, h) = (width as f32, height as f32);
    let x = |x: f64| ((x - x0) / (x1 - x0)) as f32 * w;
    let y = |y: f64| ((high - y) / (high - low)) as f32 * h;
    let base = if (low..=high).contains(&0.0) {
        y(0.0)
    } else {
        h
    };
    for line in series {
        let mut path = PathBuilder::new();
        for (index, &(px, py)) in line.points.iter().enumerate() {
            match index {
                0 => path.move_to(x(px), y(py)),
                _ => path.line_to(x(px), y(py)),
            }
        }
        if let Some(stroked) = path.clone().finish() {
            let stroke = Stroke {
                width: 1.5,
                ..Stroke::default()
            };
            let paint = solid(line.color, 255);
            pixmap.stroke_path(&stroked, &paint, &stroke, Transform::identity(), None);
        }
        if let (true, Some(first), Some(last)) =
            (line.fill, line.points.first(), line.points.last())
        {
            path.line_to(x(last.0), base);
            path.line_to(x(first.0), base);
            path.close();
            if let Some(area) = path.finish() {
                let paint = solid(line.color, 40);
                pixmap.fill_path(
                    &area,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
    }
    let size = (w / 120.0).clamp(6.0, 10.0);
    for mark in marks {
        let (middle, tip) = (x(mark.x), y(mark.y));
        let base = if mark.buy { tip + size } else { tip - size };
        let mut path = PathBuilder::new();
        path.move_to(middle, tip);
        path.line_to(middle - size / 2.0, base);
        path.line_to(middle + size / 2.0, base);
        path.close();
        if let Some(path) = path.finish() {
            let paint = solid(if mark.buy { RISE } else { FALL }, 255);
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }
    RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take_demultiplied())
}

/// How many of `height`'s pixels, from the top, the prices take: the volume is under them.
pub fn prices_height(height: u32) -> f32 {
    height as f32 * (1.0 - VOLUME)
}

/// `plot` drawn `width` by `height` pixels.
pub fn render(plot: &Plot, width: u32, height: u32) -> Option<RgbaImage> {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1))?;
    let bars = plot.bars;
    if let (Some(first), Some(last)) = (bars.first(), bars.last()) {
        let (w, h) = (width as f32, height as f32);
        let prices = prices_height(height);
        let step = w / bars.len() as f32;
        let x = |index: usize| (index as f32 + 0.5) * step;
        let (low, high) = plot.range;
        let y = |price: f64| ((high - price) / (high - low)) as f32 * prices;
        let color = |bar: &Bar| if bar.close >= bar.open { RISE } else { FALL };
        let body = (step * 0.7).max(1.0);

        let most = (bars.iter())
            .map(|bar| bar.volume.to_f64())
            .fold(0.0, f64::max);
        if most > 0.0 {
            let room = (h - prices) * 0.9;
            for (index, bar) in bars.iter().enumerate() {
                let tall = (bar.volume.to_f64() / most) as f32 * room;
                fill(
                    &mut pixmap,
                    x(index) - body / 2.0,
                    h - tall,
                    body,
                    tall,
                    color(bar),
                    90,
                );
            }
        }

        if plot.candles {
            for (index, bar) in bars.iter().enumerate() {
                let (open, close) = (y(bar.open.to_f64()), y(bar.close.to_f64()));
                let (top, bottom) = (y(bar.high.to_f64()), y(bar.low.to_f64()));
                let wick = (step * 0.12).clamp(1.0, 2.0);
                let paint = color(bar);
                fill(
                    &mut pixmap,
                    x(index) - wick / 2.0,
                    top,
                    wick,
                    bottom - top,
                    paint,
                    255,
                );
                let (from, to) = (open.min(close), open.max(close));
                fill(
                    &mut pixmap,
                    x(index) - body / 2.0,
                    from,
                    body,
                    to - from,
                    paint,
                    255,
                );
            }
        } else {
            let mut path = PathBuilder::new();
            for (index, bar) in bars.iter().enumerate() {
                let point = (x(index), y(bar.close.to_f64()));
                match index {
                    0 => path.move_to(point.0, point.1),
                    _ => path.line_to(point.0, point.1),
                }
            }
            let paint = if last.close >= first.open { RISE } else { FALL };
            if let Some(line) = path.clone().finish() {
                let stroke = Stroke {
                    width: 1.5,
                    ..Stroke::default()
                };
                pixmap.stroke_path(
                    &line,
                    &solid(paint, 255),
                    &stroke,
                    Transform::identity(),
                    None,
                );
            }
            // The area under it, faint.
            path.line_to(x(bars.len() - 1), prices);
            path.line_to(x(0), prices);
            path.close();
            if let Some(area) = path.finish() {
                let fill = solid(paint, 40);
                pixmap.fill_path(&area, &fill, FillRule::Winding, Transform::identity(), None);
            }
        }

        let mut path = PathBuilder::new();
        for (index, &value) in plot.overlay.iter().enumerate() {
            match index {
                0 => path.move_to(x(index), y(value)),
                _ => path.line_to(x(index), y(value)),
            }
        }
        if let Some(overlay) = path.finish() {
            let stroke = Stroke {
                width: 1.5,
                ..Stroke::default()
            };
            let paint = solid(OVERLAY, 255);
            pixmap.stroke_path(&overlay, &paint, &stroke, Transform::identity(), None);
        }

        let last_y = y(last.close.to_f64());
        line(&mut pixmap, (0.0, last_y), (w, last_y), MUTED, 170, true);
        if let Some(cursor) = plot.cursor.filter(|&cursor| cursor < bars.len()) {
            line(
                &mut pixmap,
                (x(cursor), 0.0),
                (x(cursor), h),
                MUTED,
                200,
                false,
            );
        }
    }
    RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take_demultiplied())
}

fn solid(color: Color, alpha: u8) -> Paint<'static> {
    let [r, g, b] = theme::pixel(color);
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, alpha);
    paint.anti_alias = true;
    paint
}

/// A rectangle, at least a pixel each way, so the flattest candle still shows.
fn fill(pixmap: &mut Pixmap, x: f32, y: f32, width: f32, height: f32, color: Color, alpha: u8) {
    if let Some(area) = Area::from_xywh(x, y, width.max(1.0), height.max(1.0)) {
        pixmap.fill_rect(area, &solid(color, alpha), Transform::identity(), None);
    }
}

fn line(
    pixmap: &mut Pixmap,
    from: (f32, f32),
    to: (f32, f32),
    color: Color,
    alpha: u8,
    dashed: bool,
) {
    let mut path = PathBuilder::new();
    path.move_to(from.0, from.1);
    path.line_to(to.0, to.1);
    let Some(path) = path.finish() else {
        return;
    };
    let stroke = Stroke {
        width: 1.0,
        dash: dashed
            .then(|| StrokeDash::new(vec![4.0, 4.0], 0.0))
            .flatten(),
        ..Stroke::default()
    };
    pixmap.stroke_path(
        &path,
        &solid(color, alpha),
        &stroke,
        Transform::identity(),
        None,
    );
}

#[cfg(test)]
#[path = "../tests/unit/chart.rs"]
mod tests;
