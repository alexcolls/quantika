//! Colors and widgets for the TUI: tab rows, key hints, line charts and candles. The colors are
//! kalipso's footer colors, which read on every theme of the WezTerm config.

use quantika_core::Bar;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, BorderType, Chart, Dataset, GraphType, Paragraph};

/// The highlight color.
pub const ACCENT: Color = Color::Cyan;
/// Text that matters less, like labels. A mid gray, so it reads on a light terminal too.
pub const MUTED: Color = Color::Rgb(0x8A, 0x90, 0xA2);
/// Up, or down.
pub const RISE: Color = Color::Green;
pub const FALL: Color = Color::LightRed;
/// Work in progress and messages.
pub const NOTE: Color = Color::Yellow;

pub fn block(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(MUTED))
        .title(title)
}

/// A row of titles with the active one highlighted, as kalipso's tabs are.
pub fn tabs(titles: &[&str], active: usize) -> Line<'static> {
    let spans = (titles.iter().enumerate()).map(|(index, title)| {
        let style = match index == active {
            true => Style::new()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
            false => Style::new().fg(Color::Gray),
        };
        Span::styled(format!(" {title} "), style)
    });
    Line::from(spans.collect::<Vec<_>>())
}

/// Keys and what they do, each key in the accent color: `[("a", "add"), …]`.
pub fn keys(pairs: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::with_capacity(pairs.len() * 2);
    for (key, label) in pairs {
        spans.push(Span::styled(
            format!(" {key}"),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label} "),
            Style::new().fg(Color::Gray),
        ));
    }
    Line::from(spans)
}

pub fn direction_color(change: f64) -> Color {
    if change > 0.0 {
        RISE
    } else if change < 0.0 {
        FALL
    } else {
        MUTED
    }
}

/// A braille line of `points` in `area`, with its low and high on the y axis and `x_labels`
/// under it. From kalipso's Markets chart.
pub fn line(
    frame: &mut Frame,
    area: Rect,
    title: Line<'static>,
    points: &[(f64, f64)],
    color: Color,
    y_label: impl Fn(f64) -> String,
    x_labels: [String; 2],
) {
    let (Some(&(start, _)), Some(&(end, _))) = (points.first(), points.last()) else {
        frame.render_widget(
            Paragraph::new("no data")
                .style(Style::new().fg(MUTED))
                .block(block(title)),
            area,
        );
        return;
    };
    let (low, high) = (points.iter()).fold((f64::MAX, f64::MIN), |(low, high), &(_, y)| {
        (low.min(y), high.max(y))
    });
    // A flat line in the middle, rather than none.
    let pad = if high > low {
        0.0
    } else {
        high.abs().max(1.0) / 100.0
    };
    let muted = Style::new().fg(MUTED);
    let data = Dataset::default()
        .marker(Marker::Braille)
        .graph_type(GraphType::Line)
        .style(Style::new().fg(color))
        .data(points);
    let chart = Chart::new(vec![data])
        .block(block(title))
        .x_axis(
            Axis::default()
                .bounds([start, end.max(start + 1.0)])
                .labels(x_labels)
                .style(muted),
        )
        .y_axis(
            Axis::default()
                .bounds([low - pad, high + pad])
                .labels([y_label(low - pad), y_label(high + pad)])
                .style(muted),
        );
    frame.render_widget(chart, area);
}

/// Candles of the last bars that fit in `area`, one a column: a `│` wick from low to high and a
/// `█` body from open to close, green when it closed up. Prices go on the left.
pub fn candles(frame: &mut Frame, area: Rect, title: Line<'static>, bars: &[Bar], decimals: usize) {
    let outer = block(title);
    let inner = outer.inner(area);
    frame.render_widget(outer, area);
    let labels = 12;
    if bars.is_empty() || inner.height < 3 || inner.width <= labels + 2 {
        return;
    }
    let shown = &bars[bars.len().saturating_sub((inner.width - labels) as usize)..];
    let low = shown
        .iter()
        .map(|b| b.low.to_f64())
        .fold(f64::MAX, f64::min);
    let high = shown
        .iter()
        .map(|b| b.high.to_f64())
        .fold(f64::MIN, f64::max);
    let rows = f64::from(inner.height - 1);
    let row = |price: f64| -> u16 {
        let share = if high > low {
            (high - price) / (high - low)
        } else {
            0.5
        };
        inner.y + (share * rows).round().clamp(0.0, rows) as u16
    };
    let buf = frame.buffer_mut();
    let muted = Style::new().fg(MUTED);
    for (y, price) in [
        (inner.y, high),
        (inner.y + inner.height / 2, (high + low) / 2.0),
        (inner.bottom() - 1, low),
    ] {
        buf.set_string(
            inner.x,
            y,
            format!(
                "{:>11}",
                quantika_data::yahoo::format_price(price, decimals)
            ),
            muted,
        );
    }
    for (column, bar) in shown.iter().enumerate() {
        let x = inner.x + labels + column as u16;
        let (open, close) = (bar.open.to_f64(), bar.close.to_f64());
        let color = if close >= open { RISE } else { FALL };
        for y in row(bar.high.to_f64())..=row(bar.low.to_f64()) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char('│').set_fg(color);
            }
        }
        for y in row(open.max(close))..=row(open.min(close)) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char('█').set_fg(color);
            }
        }
    }
}
