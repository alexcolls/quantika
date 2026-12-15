//! Widgets the panes share: kalipso's tab rows and action rows, with where each tab or button
//! landed for mouse clicks, and quantika's line charts and candles.

use std::time::{Duration, Instant};

use quantika_core::Bar;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, BorderType, Chart, Dataset, GraphType, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::theme::{FALL, MUTED, RISE};

/// Clickable tab positions from the last draw.
#[derive(Default)]
pub struct TabHits(pub Vec<(usize, Rect)>);

impl TabHits {
    pub fn at(&self, column: u16, row: u16) -> Option<usize> {
        let pos = Position::new(column, row);
        self.0
            .iter()
            .find(|(_, rect)| rect.contains(pos))
            .map(|(index, _)| *index)
    }

    /// Where the `index`th tab or button is.
    pub fn rect(&self, index: usize) -> Option<Rect> {
        self.0
            .iter()
            .find(|(i, _)| *i == index)
            .map(|&(_, rect)| rect)
    }
}

/// Tells a double click from two clicks: the same thing clicked again within half a second.
pub struct Clicks<T>(Option<(T, Instant)>);

impl<T> Default for Clicks<T> {
    fn default() -> Self {
        Clicks(None)
    }
}

impl<T: PartialEq> Clicks<T> {
    /// Notes a click on `target`. Returns whether it makes a double click, which a third click
    /// doesn't continue.
    pub fn double(&mut self, target: T) -> bool {
        let double = (self.0.as_ref())
            .is_some_and(|(last, at)| *last == target && at.elapsed() < Duration::from_millis(500));
        self.0 = (!double).then(|| (target, Instant::now()));
        double
    }
}

/// A row of tab titles, scrolled so the active one is always visible. A … stands for the tabs
/// cut off on either side, and a click on it goes to the nearest of them. A tab with a mark in
/// `marks` shows it after its title, in the mark's colors unless the tab is the active one, on
/// whose light ground only a mark with its own background keeps them.
pub fn tab_line(
    titles: &[String],
    marks: &[Span<'static>],
    active: usize,
    area: Rect,
) -> (Line<'static>, TabHits) {
    let mark = |index: usize| marks.get(index).filter(|mark| !mark.content.is_empty());
    let width_of =
        |index: usize| titles[index].width() + 2 + mark(index).map_or(0, |m| m.width() + 1);
    let room = area.width as usize;
    // The tabs shown from `first`: as many as fit, leaving a column for each … needed.
    let shown = |first: usize| {
        let mut used = usize::from(first > 0);
        let mut end = first;
        while end < titles.len() {
            let more = usize::from(end + 1 < titles.len());
            if used + width_of(end) + more > room {
                break;
            }
            used += width_of(end);
            end += 1;
        }
        end
    };
    let mut first = 0;
    while first < active && shown(first) <= active {
        first += 1;
    }
    let end = shown(first).max(first);
    let more = Style::new().fg(Color::Gray);
    let mut spans = Vec::new();
    let mut hits = Vec::new();
    let mut x = area.x;
    if first > 0 && room > 0 {
        spans.push(Span::styled(MORE, more));
        hits.push((first - 1, Rect::new(x, area.y, 1, 1)));
        x += 1;
    }
    for (index, title) in titles.iter().enumerate().take(end).skip(first) {
        let width = width_of(index) as u16;
        let style = if index == active {
            Style::new().fg(Color::Black).bg(Color::Gray)
        } else {
            Style::new().fg(Color::Gray)
        };
        spans.push(Span::styled(format!(" {title} "), style));
        if let Some(mark) = mark(index) {
            let colors = match index == active && mark.style.bg.is_none() {
                true => style,
                false => style.patch(mark.style),
            };
            spans.push(Span::styled(mark.content.clone(), colors));
            spans.push(Span::styled(" ", style));
        }
        hits.push((index, Rect::new(x, area.y, width, 1)));
        x += width;
    }
    if end < titles.len() && x < area.right() {
        spans.push(Span::styled(MORE, more));
        hits.push((end, Rect::new(x, area.y, 1, 1)));
    }
    (Line::from(spans), TabHits(hits))
}

const MORE: &str = "…";

/// A pane's actions on one row of `area`, each its key in the accent color and then its name,
/// as many as fit. When some don't, a … ends the row and stands for them: its hit is
/// `titles.len()`, and the hits before it are the first actions, in order.
pub fn action_row(titles: &[&str], area: Rect) -> (Line<'static>, TabHits) {
    const GAP: u16 = 2;
    let key_style = Style::new()
        .fg(crate::theme::accent())
        .add_modifier(Modifier::BOLD);
    let label_style = Style::new().fg(Color::Gray);
    let widths: Vec<u16> = titles.iter().map(|title| title.width() as u16).collect();
    let all = widths.iter().sum::<u16>() + GAP * (widths.len() as u16).saturating_sub(1);
    let room = if all <= area.width {
        area.width
    } else {
        area.width.saturating_sub(GAP + MORE.width() as u16)
    };
    let (mut line, mut hits, mut end) = (Line::default(), Vec::new(), 0);
    for (index, (title, width)) in titles.iter().zip(widths).enumerate() {
        let x = if index == 0 { 0 } else { end + GAP };
        if x + width > room {
            break;
        }
        if index > 0 {
            line.spans.push(Span::raw(" ".repeat(GAP as usize)));
        }
        hits.push((index, Rect::new(area.x + x, area.y, width, 1)));
        let (key, label) = title.split_once(' ').unwrap_or((title, ""));
        line.spans.push(Span::styled(key.to_owned(), key_style));
        line.spans
            .push(Span::styled(format!(" {label}"), label_style));
        end = x + width;
    }
    if hits.len() < titles.len() {
        let x = if hits.is_empty() { 0 } else { end + GAP };
        line.spans.push(Span::raw(" ".repeat((x - end) as usize)));
        line.spans.push(Span::styled(MORE, key_style));
        // The space before it takes clicks too, so it isn't a one-cell target.
        let left = x.saturating_sub(1).max(end);
        hits.push((
            titles.len(),
            Rect::new(area.x + left, area.y, x + 1 - left, 1),
        ));
    }
    (line, TabHits(hits))
}

pub fn block(title: impl Into<Line<'static>>) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(MUTED))
        .title(title)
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
