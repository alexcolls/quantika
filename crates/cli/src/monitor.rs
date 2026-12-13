//! The Monitor pane: a tab per chart, one symbol at a timeframe of the row above it, as candles or
//! a line, and a tab per backtest run, with its numbers, equity, drawdown and fills.
//!
//! A chart's bars come from Yahoo or Binance on a worker thread, and are fetched again once they
//! are as old as one bar. Until they come, or when the fetch fails, the catalog's series shows.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use quantika_core::num::SCALE;
use quantika_core::time::{fmt_date, fmt_ts, now};
use quantika_core::{Bar, Interval, Price, Ts};
use quantika_data::yahoo::format_price;
use quantika_data::{Catalog, FillRow, RunInfo};
use quantika_engine::stats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};
use serde_json::{Value, json};

use crate::app::Event;
use crate::commands;
use crate::theme::{FALL, MUTED, RISE};
use crate::ui::{self, TabHits, tab_line};

/// A chart's timeframes: the interval its bars are fetched at, and how many of those make one.
pub const TIMEFRAMES: [(&str, Interval, usize); 8] = [
    ("1m", Interval::M1, 1),
    ("5m", Interval::M5, 1),
    ("15m", Interval::M15, 1),
    ("30m", Interval::M30, 1),
    ("1h", Interval::H1, 1),
    ("4h", Interval::H1, 4),
    ("1d", Interval::D1, 1),
    ("1wk", Interval::W1, 1),
];
/// Where a new chart starts.
pub const DAILY: usize = 6;
/// The bars a chart asks for: more than fit across a wide pane.
const BARS: i64 = 600;
/// The soonest a chart is fetched again, however short its bars.
const REFRESH: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum Tab {
    Chart {
        /// As the command line names it: `SPY`, `binance:BTCUSDT`.
        symbol: String,
        timeframe: usize,
        candles: bool,
    },
    Run(i64),
}

impl Tab {
    fn title(&self, index: usize) -> String {
        match self {
            Tab::Chart {
                symbol, timeframe, ..
            } => format!("{} {symbol} {}", index + 1, TIMEFRAMES[*timeframe].0),
            Tab::Run(id) => format!("{} run #{id}", index + 1),
        }
    }
}

/// What a key or click in the Monitor asks of the app.
pub enum Cmd {
    None,
    /// Ask for a symbol to chart.
    NewChart,
    /// The run's backtest, to edit and run again.
    EditRun(i64),
    DeleteRun(i64),
}

/// Bars for one symbol and interval, with how many decimals its prices have, and when they were
/// fetched: `None` for the catalog's, which are worth fetching fresh.
struct Bars {
    bars: Vec<Bar>,
    decimals: usize,
    at: Option<Instant>,
}

type Key = (String, Interval);
/// A run tab's run, equity curve and fills.
type RunView = (i64, Vec<(Ts, f64)>, Vec<FillRow>);

#[derive(Default)]
pub struct Monitor {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Where the tabs and the timeframes were drawn, for clicks.
    hits: TabHits,
    frames: TabHits,
    bars: HashMap<Key, Bars>,
    pending: HashSet<Key>,
    /// Why a fetch failed, and when, to try again after [`REFRESH`] rather than every second.
    failed: HashMap<Key, (String, Instant)>,
    /// The run tab's equity curve and fills, read from the catalog when it shows.
    run: Option<RunView>,
}

impl Monitor {
    /// Shows `symbol`'s chart, at `timeframe` if given: its tab if it has one, else a new one.
    pub fn open_chart(&mut self, symbol: &str, timeframe: Option<usize>) {
        let found = self.tabs.iter().position(|tab| match tab {
            Tab::Chart { symbol: s, .. } => s == symbol,
            Tab::Run(_) => false,
        });
        let at = found.unwrap_or_else(|| {
            self.tabs.push(Tab::Chart {
                symbol: symbol.to_owned(),
                timeframe: DAILY,
                candles: true,
            });
            self.tabs.len() - 1
        });
        if let (Some(new), Tab::Chart { timeframe, .. }) = (timeframe, &mut self.tabs[at]) {
            *timeframe = new;
        }
        self.active = at;
    }

    pub fn open_run(&mut self, id: i64) {
        self.active = match self.tabs.iter().position(|tab| *tab == Tab::Run(id)) {
            Some(at) => at,
            None => {
                self.tabs.push(Tab::Run(id));
                self.tabs.len() - 1
            }
        };
    }

    /// Closes run `id`'s tab, as when the run is deleted.
    pub fn forget_run(&mut self, id: i64) {
        if let Some(at) = self.tabs.iter().position(|tab| *tab == Tab::Run(id)) {
            self.tabs.remove(at);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        self.run = None;
    }

    pub fn close_tab(&mut self) {
        if self.active < self.tabs.len() {
            self.tabs.remove(self.active);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
    }

    pub fn cycle(&mut self, delta: isize) {
        if !self.tabs.is_empty() {
            let count = self.tabs.len() as isize;
            self.active = (self.active as isize + delta).rem_euclid(count) as usize;
        }
    }

    pub fn show(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
        }
    }

    /// The tabs as a session saves them.
    pub fn saved(&self) -> Vec<Value> {
        (self.tabs.iter())
            .map(|tab| match tab {
                Tab::Chart {
                    symbol,
                    timeframe,
                    candles,
                } => json!({
                    "chart": symbol,
                    "timeframe": TIMEFRAMES[*timeframe].0,
                    "candles": candles,
                }),
                Tab::Run(id) => json!({"run": id}),
            })
            .collect()
    }

    /// Reopens the tabs `saved` gave, skipping any it can't read.
    pub fn restore(&mut self, saved: &[Value], active: usize) {
        self.tabs = (saved.iter())
            .filter_map(|tab| {
                if let Some(id) = tab["run"].as_i64() {
                    return Some(Tab::Run(id));
                }
                let timeframe = (TIMEFRAMES.iter())
                    .position(|(name, ..)| tab["timeframe"] == *name)
                    .unwrap_or(DAILY);
                Some(Tab::Chart {
                    symbol: tab["chart"].as_str()?.to_owned(),
                    timeframe,
                    candles: tab["candles"].as_bool().unwrap_or(true),
                })
            })
            .collect();
        self.active = active.min(self.tabs.len().saturating_sub(1));
    }

    /// The bars the active chart shows: its symbol and interval.
    fn wanted(&self) -> Option<Key> {
        match self.tabs.get(self.active)? {
            Tab::Chart {
                symbol, timeframe, ..
            } => Some((symbol.clone(), TIMEFRAMES[*timeframe].1)),
            Tab::Run(_) => None,
        }
    }

    /// Fetches the active chart's bars when it has none or they're a bar old, unless they're
    /// on their way or just failed. Shows the catalog's meanwhile.
    pub fn tend(&mut self, catalog: &Catalog, tx: &SyncSender<Event>) -> bool {
        let Some(key) = self.wanted() else {
            return false;
        };
        let mut changed = false;
        if !self.bars.contains_key(&key)
            && let Some(stored) = stored(catalog, &key)
        {
            self.bars.insert(key.clone(), stored);
            changed = true;
        }
        let interval = key.1.nanos() as u64;
        let fresh = (self.bars.get(&key))
            .and_then(|bars| bars.at)
            .is_some_and(|at| at.elapsed() < REFRESH.max(Duration::from_nanos(interval)));
        let failed = (self.failed.get(&key)).is_some_and(|(_, at)| at.elapsed() < REFRESH);
        if fresh || failed || self.pending.contains(&key) {
            return changed;
        }
        self.pending.insert(key.clone());
        let (tx, (symbol, interval)) = (tx.clone(), key);
        // Enough for the widest timeframe made of these bars, 4h of 1h.
        let most = TIMEFRAMES.iter().filter(|t| t.1 == interval).map(|t| t.2);
        let span = BARS * most.max().unwrap_or(1) as i64 * interval.nanos();
        thread::spawn(move || {
            let result = commands::history(&symbol, interval, now() - span, now())
                .map(|history| (history.bars, decimals(history.instrument.tick)));
            let _ = tx.send(Event::Bars {
                symbol,
                interval,
                result,
            });
        });
        true
    }

    pub fn on_bars(
        &mut self,
        symbol: String,
        interval: Interval,
        result: Result<(Vec<Bar>, usize), String>,
    ) {
        let key = (symbol, interval);
        self.pending.remove(&key);
        match result {
            Ok((bars, decimals)) => {
                self.failed.remove(&key);
                let at = Some(Instant::now());
                self.bars.insert(key, Bars { bars, decimals, at });
            }
            Err(err) => drop(self.failed.insert(key, (err, Instant::now()))),
        }
    }

    /// Shift+←/→ switch tabs. ←/→, `c` and `r` work the chart; `e` and `x` the run.
    pub fn on_key(&mut self, key: KeyEvent) -> Cmd {
        match (key.modifiers, key.code) {
            (KeyModifiers::SHIFT, KeyCode::Left) => self.cycle(-1),
            (KeyModifiers::SHIFT, KeyCode::Right) => self.cycle(1),
            (_, KeyCode::Enter) if self.tabs.is_empty() => return Cmd::NewChart,
            (_, code) => match self.tabs.get_mut(self.active) {
                Some(Tab::Chart {
                    symbol,
                    timeframe,
                    candles,
                }) => match code {
                    KeyCode::Left | KeyCode::Char('[') => *timeframe = timeframe.saturating_sub(1),
                    KeyCode::Right | KeyCode::Char(']') => {
                        *timeframe = (*timeframe + 1).min(TIMEFRAMES.len() - 1)
                    }
                    KeyCode::Char('c') => *candles = !*candles,
                    KeyCode::Char('r') => {
                        let key = (symbol.clone(), TIMEFRAMES[*timeframe].1);
                        self.failed.remove(&key);
                        if let Some(bars) = self.bars.get_mut(&key) {
                            bars.at = None;
                        }
                    }
                    _ => {}
                },
                Some(Tab::Run(id)) => match code {
                    KeyCode::Char('e') => return Cmd::EditRun(*id),
                    KeyCode::Char('x') | KeyCode::Delete => return Cmd::DeleteRun(*id),
                    _ => {}
                },
                None => {}
            },
        }
        Cmd::None
    }

    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        if let Some(tab) = self.hits.at(mouse.column, mouse.row) {
            self.show(tab);
        } else if let Some(frame) = self.frames.at(mouse.column, mouse.row)
            && let Some(Tab::Chart { timeframe, .. }) = self.tabs.get_mut(self.active)
        {
            *timeframe = frame;
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, catalog: &Catalog, runs: &[RunInfo]) {
        (self.hits, self.frames) = (TabHits::default(), TabHits::default());
        if area.height < 2 || area.width == 0 {
            return;
        }
        if self.tabs.is_empty() {
            let hint = Paragraph::new(
                "No chart open. Enter on a symbol in the Watchlist or Data charts it, Alt+T or \
                 Enter here asks for one, and the Runs button opens backtests.",
            )
            .wrap(ratatui::widgets::Wrap { trim: true })
            .style(Style::new().fg(MUTED));
            frame.render_widget(hint, area);
            return;
        }
        let titles: Vec<String> = (self.tabs.iter().enumerate())
            .map(|(index, tab)| tab.title(index))
            .collect();
        let (line, hits) = tab_line(&titles, self.active, area);
        self.hits = hits;
        frame.render_widget(Paragraph::new(line), Rect { height: 1, ..area });
        let body = Rect {
            y: area.y + 1,
            height: area.height - 1,
            ..area
        };
        match self.tabs[self.active].clone() {
            Tab::Chart {
                symbol,
                timeframe,
                candles,
            } => self.draw_chart(frame, body, &symbol, timeframe, candles),
            Tab::Run(id) => self.draw_run(frame, body, catalog, runs, id),
        }
    }

    fn draw_chart(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        symbol: &str,
        timeframe: usize,
        candles: bool,
    ) {
        let [frames, chart] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        let labels = TIMEFRAMES.map(|(name, ..)| name.to_owned());
        let (mut line, hits) = tab_line(&labels, timeframe, frames);
        self.frames = hits;
        let style = if candles { "  candles" } else { "  line" };
        line.spans.push(Span::styled(style, Style::new().fg(MUTED)));
        frame.render_widget(Paragraph::new(line), frames);

        let (name, interval, factor) = TIMEFRAMES[timeframe];
        let key = (symbol.to_owned(), interval);
        let Some(Bars { bars, decimals, at }) = self.bars.get(&key) else {
            let text = match self.failed.get(&key) {
                Some((err, _)) => format!("Can't chart {symbol}: {err}"),
                None => format!("Fetching {symbol} {name}…"),
            };
            let style = Style::new().fg(MUTED);
            frame.render_widget(Paragraph::new(text).style(style), chart);
            return;
        };
        let decimals = *decimals;
        let bars = match factor {
            1 => bars.clone(),
            _ => resample(bars, interval.nanos() * factor as i64),
        };
        // What the chart shows, for the title's change to be over it: candles a column each,
        // after 12 for the prices and 2 for the border.
        let fits = match candles {
            true => usize::from(chart.width.saturating_sub(14)),
            false => BARS as usize,
        };
        let shown = &bars[bars.len().saturating_sub(fits)..];
        let (first, last) = (shown.first(), shown.last());
        let change = match (first, last) {
            (Some(first), Some(last)) if first.open.0 != 0 => {
                (last.close.to_f64() / first.open.to_f64() - 1.0) * 100.0
            }
            _ => 0.0,
        };
        let mut title = vec![Span::raw(format!(" {symbol} · {name} "))];
        if let Some(last) = last {
            title.push(Span::raw(format!(
                "· {} ",
                format_price(last.close.to_f64(), decimals)
            )));
            let arrow = if change >= 0.0 { "▲" } else { "▼" };
            title.push(Span::styled(
                format!("{arrow}{:.2}% ", change.abs()),
                Style::new().fg(ui::direction_color(change)),
            ));
        }
        let source = match (at, self.pending.contains(&key)) {
            (_, true) => "· updating ",
            (None, false) => "· from the catalog ",
            (Some(_), false) => "",
        };
        title.push(Span::styled(source, Style::new().fg(MUTED)));
        let title = Line::from(title);
        if candles {
            return ui::candles(frame, chart, title, shown, decimals);
        }
        let points: Vec<(f64, f64)> = (shown.iter())
            .map(|bar| (bar.ts as f64, bar.close.to_f64()))
            .collect();
        let when = |bar: Option<&Bar>| match bar {
            Some(bar) if interval < Interval::D1 => fmt_ts(bar.ts),
            Some(bar) => fmt_date(bar.ts),
            None => String::new(),
        };
        let color = ui::direction_color(change);
        let price = |v| format_price(v, decimals);
        ui::line(
            frame,
            chart,
            title,
            &points,
            color,
            price,
            [when(first), when(last)],
        );
    }

    fn draw_run(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        catalog: &Catalog,
        runs: &[RunInfo],
        id: i64,
    ) {
        let Some(run) = runs.iter().find(|run| run.id == id) else {
            let gone = Paragraph::new(format!("Run #{id} isn't in the catalog any more."))
                .style(Style::new().fg(MUTED));
            return frame.render_widget(gone, area);
        };
        if self.run.as_ref().is_none_or(|(shown, ..)| *shown != id) {
            let equity = catalog.run_equity(id).unwrap_or_default();
            let fills = catalog.run_fills(id).unwrap_or_default();
            self.run = Some((id, equity, fills));
        }
        let Some((_, equity, fills)) = &self.run else {
            return;
        };
        let metric = |name: &str| {
            (run.metrics.iter())
                .find(|(n, _)| n == name)
                .map_or(f64::NAN, |m| m.1)
        };
        let half = run.metrics.len().div_ceil(2) as u16;
        // The fills beside the numbers when there's room for both, else under the drawdown.
        let wide = area.width >= 58 + 52;
        let [top, curve, drawdown, below] = Layout::vertical([
            Constraint::Length(half + 2),
            Constraint::Min(6),
            Constraint::Length(8),
            Constraint::Length(if wide { 0 } else { 8 }),
        ])
        .areas(area);
        let (numbers, trades) = match wide {
            true => {
                let [numbers, trades] =
                    Layout::horizontal([Constraint::Length(58), Constraint::Min(20)]).areas(top);
                (numbers, trades)
            }
            false => (top, below),
        };

        let pairs: Vec<_> = (run.metrics.iter())
            .map(|(name, value)| (name.replace('_', " "), stats::format(name, *value)))
            .collect();
        let (left, right) = pairs.split_at(half as usize);
        let rows = (0..left.len()).map(|i| {
            let cell = |pair: Option<&(String, String)>| match pair {
                Some((name, value)) => [
                    Cell::from(Span::styled(name.clone(), Style::new().fg(MUTED))),
                    Cell::from(Line::from(value.clone()).right_aligned()),
                ],
                None => [Cell::from(""), Cell::from("")],
            };
            let [a, b] = cell(left.get(i));
            let [c, d] = cell(right.get(i));
            Row::new([a, b, c, d])
        });
        let title = format!(
            " #{} · {} to {} ",
            run.id,
            fmt_date(run.from),
            fmt_date(run.to)
        );
        let table = Table::new(rows, [18, 9, 17, 9].map(Constraint::Length))
            .column_spacing(1)
            .block(ui::block(title).title_bottom(Line::styled(
                " e edit and run again · x delete ",
                Style::new().fg(MUTED),
            )));
        frame.render_widget(table, numbers);

        let rows = fills.iter().rev().map(|f| {
            let color = if f.side == "buy" { RISE } else { FALL };
            Row::new([
                Cell::from(fmt_date(f.ts)),
                Cell::from(f.symbol.clone()),
                Cell::from(Span::styled(f.side.clone(), Style::new().fg(color))),
                Cell::from(Line::from(short(f.qty.to_f64())).right_aligned()),
                Cell::from(Line::from(short(f.price.to_f64())).right_aligned()),
            ])
        });
        let table = Table::new(rows, [10, 12, 4, 10, 11].map(Constraint::Length))
            .block(ui::block(format!(" Fills · {} ", fills.len())));
        frame.render_widget(table, trades);

        let points: Vec<(f64, f64)> = (equity.iter())
            .map(|&(ts, value)| (ts as f64, value))
            .collect();
        let dates = match (equity.first(), equity.last()) {
            (Some(first), Some(last)) => [fmt_date(first.0), fmt_date(last.0)],
            _ => [String::new(), String::new()],
        };
        let title = Line::from(format!(" Equity · {} ", run.spec));
        let color = ui::direction_color(metric("total_return"));
        let money = |v| format_price(v, 0);
        ui::line(frame, curve, title, &points, color, money, dates.clone());
        let mut peak = f64::MIN;
        let under: Vec<(f64, f64)> = (points.iter())
            .map(|&(x, value)| {
                peak = peak.max(value);
                let down = if peak > 0.0 {
                    (value / peak - 1.0) * 100.0
                } else {
                    0.0
                };
                (x, down)
            })
            .collect();
        let percent = |v| format!("{v:.1}%");
        ui::line(
            frame,
            drawdown,
            " Drawdown ".into(),
            &under,
            FALL,
            percent,
            dates,
        );
    }
}

/// `symbol`'s bars of `interval` in the catalog, the last that a chart shows, if it has them.
fn stored(catalog: &Catalog, (symbol, interval): &Key) -> Option<Bars> {
    let (venue, name) = commands::split_symbol(symbol).ok()?;
    let (id, instrument) = catalog.instrument(name, venue).ok()??;
    let series = catalog.open_series(id, *interval).ok()?;
    let bars = series.bars();
    let keep = (BARS * 4) as usize; // Enough for 4h of 1h.
    Some(Bars {
        bars: bars[bars.len().saturating_sub(keep)..].to_vec(),
        decimals: decimals(instrument.tick),
        at: None,
    })
}

/// `bars` merged into bars `span` long, each starting on a multiple of it since 1970 (UTC):
/// the first's open, the highest high, the lowest low, the last's close and all the volume.
pub fn resample(bars: &[Bar], span: Ts) -> Vec<Bar> {
    let mut out: Vec<Bar> = Vec::with_capacity(bars.len() / 2 + 1);
    for bar in bars {
        let ts = bar.ts - bar.ts.rem_euclid(span);
        match out.last_mut() {
            Some(last) if last.ts == ts => {
                last.high = last.high.max(bar.high);
                last.low = last.low.min(bar.low);
                last.close = bar.close;
                last.volume += bar.volume;
            }
            _ => out.push(Bar { ts, ..*bar }),
        }
    }
    out
}

/// How many decimals a tick has: 2 for 0.01.
pub fn decimals(tick: Price) -> usize {
    let (mut step, mut decimals) = (tick.0.max(1), 0);
    while step < SCALE && decimals < 9 {
        step *= 10;
        decimals += 1;
    }
    decimals
}

/// A price or quantity in a narrow column: whole numbers as they are, others with 2 decimals
/// from 100 up and 4 under it, grouped by thousands.
fn short(x: f64) -> String {
    let decimals = match () {
        _ if (x - x.round()).abs() < 1e-9 => 0,
        _ if x.abs() >= 100.0 => 2,
        _ => 4,
    };
    format_price(x, decimals)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantika_core::Qty;
    use quantika_core::time::HOUR;

    fn bar(hour: i64, open: f64, high: f64, low: f64, close: f64) -> Bar {
        Bar {
            ts: hour * HOUR,
            open: Price::from_f64(open),
            high: Price::from_f64(high),
            low: Price::from_f64(low),
            close: Price::from_f64(close),
            volume: Qty::from_f64(1.0),
        }
    }

    #[test]
    fn four_hours_of_hourly_bars_make_one() {
        let hourly = [
            bar(3, 9.0, 9.5, 8.0, 9.2), // The end of the 0:00 bar.
            bar(4, 10.0, 11.0, 9.0, 10.5),
            bar(5, 10.5, 12.0, 10.0, 11.0),
            bar(7, 11.0, 11.5, 8.5, 9.0), // 6:00 is missing, as when a market is shut.
            bar(8, 9.0, 9.0, 9.0, 9.0),
        ];
        let four = resample(&hourly, 4 * HOUR);
        assert_eq!(four.len(), 3);
        assert_eq!(four[0], Bar { ts: 0, ..hourly[0] });
        let middle = four[1];
        assert_eq!(middle.ts, 4 * HOUR);
        assert_eq!(middle.open, Price::from_f64(10.0));
        assert_eq!(middle.high, Price::from_f64(12.0));
        assert_eq!(middle.low, Price::from_f64(8.5));
        assert_eq!(middle.close, Price::from_f64(9.0));
        assert_eq!(middle.volume, Qty::from_f64(3.0));
        assert_eq!(four[2].ts, 8 * HOUR);
    }

    #[test]
    fn ticks_give_decimals_and_columns_stay_short() {
        assert_eq!(decimals(Price::from_f64(0.01)), 2);
        assert_eq!(decimals(Price::from_f64(1.0)), 0);
        assert_eq!(decimals(Price::from_f64(0.00001)), 5);
        assert_eq!(decimals(Price(1)), 9);
        assert_eq!(short(1_465.780_805), "1,465.78");
        assert_eq!(short(152.0), "152");
        assert_eq!(short(5.548_685_953), "5.5487");
    }

    #[test]
    fn tabs_open_once_and_survive_a_session() {
        let mut monitor = Monitor::default();
        monitor.open_chart("SPY", None);
        monitor.open_run(4);
        monitor.open_chart("binance:BTCUSDT", Some(4));
        monitor.open_chart("SPY", Some(5));
        assert_eq!(monitor.tabs.len(), 3, "SPY's tab is reused");
        assert_eq!(monitor.active, 0);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        monitor.on_key(key(KeyCode::Char('c')));
        monitor.on_key(key(KeyCode::Right));

        let mut again = Monitor::default();
        again.restore(&monitor.saved(), monitor.active);
        assert_eq!(again.tabs, monitor.tabs);
        assert_eq!(
            again.tabs[0],
            Tab::Chart {
                symbol: "SPY".into(),
                timeframe: 6,
                candles: false
            }
        );
        again.forget_run(4);
        assert_eq!(again.tabs.len(), 2);
    }
}
