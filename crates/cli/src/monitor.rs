//! The Monitor pane: a tab per chart, one symbol at a timeframe of the row above it, as candles or
//! a line, a tab per backtest run, with its numbers, equity, drawdown and fills, and one for the
//! live run, with its account, open orders, equity and log.
//!
//! A chart's bars come from Yahoo or a venue on a worker thread, and are fetched again once they
//! are as old as one bar. Until they come, or when the fetch fails, the catalog's series shows.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::SyncSender;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use quantika_core::num::SCALE;
use quantika_core::time::{fmt_date, fmt_ts, now};
use quantika_core::{Bar, Interval, Price, Ts};
use quantika_data::oanda::Env;
use quantika_data::yahoo::format_price;
use quantika_data::{Catalog, FillRow, RunInfo};
use quantika_engine::indicators::LowPass;
use quantika_engine::stats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};
use serde_json::{Value, json};

use crate::app::Event;
use crate::chart::{self, Mark, Plot, Series};
use crate::commands;
use crate::live::{Run, Update};
use crate::media::{self, Shown};
use crate::oanda::{self, Act};
use crate::theme::{FALL, MUTED, RISE};
use crate::ui::{self, TabHits, action_row, tab_line};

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
/// The fewest bars a chart zooms in to.
const FEWEST: usize = 10;
/// The live run the Live tab offers first.
pub const LIVE_SPEC: &str = "sma_cross --symbols binance:BTCUSDT --paper fast=20 slow=100";

#[derive(Clone, Debug, PartialEq)]
pub enum Tab {
    Chart {
        /// As the command line names it: `SPY`, `binance:BTCUSDT`.
        symbol: String,
        timeframe: usize,
        candles: bool,
        /// The period of the low-pass filter over its closes, if it has one.
        lowpass: Option<usize>,
        view: View,
    },
    Run(i64),
    /// Every run, to sort and compare.
    Runs,
    Live,
    /// An OANDA account's positions, trades and orders.
    Oanda(Env),
}

impl Tab {
    fn title(&self, index: usize) -> String {
        match self {
            Tab::Chart {
                symbol, timeframe, ..
            } => format!("{} {symbol} {}", index + 1, TIMEFRAMES[*timeframe].0),
            Tab::Run(id) => format!("{} run #{id}", index + 1),
            Tab::Runs => format!("{} runs", index + 1),
            Tab::Live => format!("{} live", index + 1),
            Tab::Oanda(env) => format!("{} oanda {}", index + 1, env.name()),
        }
    }
}

/// What part of a chart shows: how many bars, a column each until zoomed, how many of the newest
/// are scrolled off to the right, and the bar the cursor is on, counted from the oldest.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    pub bars: Option<usize>,
    pub end: usize,
    pub cursor: Option<usize>,
}

impl View {
    /// Of `len` bars, with `columns` of room: the first shown and how many.
    pub fn window(&self, len: usize, columns: usize) -> (usize, usize) {
        let count = self.bars.unwrap_or(columns).min(len).max(FEWEST.min(len));
        let end = self.end.min(len - count);
        (len - end - count, count)
    }

    /// Zooms, scrolls or moves the cursor over `len` bars with `columns` of room, by `code`.
    /// Returns whether it was one of those keys.
    fn on_key(&mut self, code: KeyCode, len: usize, columns: usize) -> bool {
        if len == 0 {
            return false;
        }
        let (start, count) = self.window(len, columns);
        match code {
            KeyCode::Char('+' | '=') => self.bars = Some((count * 4 / 5).max(FEWEST)),
            KeyCode::Char('-') => self.bars = Some((count * 5 / 4 + 1).min(len)),
            KeyCode::PageUp => self.end += count / 2,
            KeyCode::PageDown => self.end = self.end.min(len - count).saturating_sub(count / 2),
            KeyCode::Home => self.end = len,
            KeyCode::End => self.end = 0,
            KeyCode::Esc => self.cursor = None,
            KeyCode::Left | KeyCode::Right if len > 0 => {
                let at = self.cursor.unwrap_or(start + count - 1);
                let at = match code {
                    KeyCode::Left => at.saturating_sub(1),
                    _ => (at + 1).min(len - 1),
                };
                // The view follows the cursor out of it.
                let end = len - 1 - at;
                self.end = self
                    .end
                    .min(len - count)
                    .clamp(end.saturating_sub(count - 1), end);
                self.cursor = Some(at);
            }
            _ => return false,
        }
        let (_, count) = self.window(len, columns);
        self.end = self.end.min(len - count);
        true
    }
}

/// What a key or click in the Monitor asks of the app.
pub enum Cmd {
    None,
    /// Ask for a symbol to chart.
    NewChart,
    /// Ask for the period of the chart's low-pass filter, which is this one's.
    AskLowPass(Option<usize>),
    /// The run's backtest, to edit and run again.
    EditRun(i64),
    DeleteRun(i64),
    /// The live run to start, to edit.
    EditLive,
    /// Start the live run, or attach to the one going.
    StartLive,
    StopLive,
    /// The actions that didn't fit their row.
    More,
    /// Close or cancel something on an OANDA account, once asked.
    OandaAct(Env, Act),
}

/// Bars for one symbol and interval, with how many decimals its prices have, and when they were
/// fetched: `None` for the catalog's, which are worth fetching fresh.
struct Bars {
    bars: Vec<Bar>,
    decimals: usize,
    at: Option<Instant>,
}

type Key = (String, Interval);

/// A run tab's data, read from the catalog when it shows.
struct RunView {
    id: i64,
    equity: Vec<(Ts, f64)>,
    fills: Vec<FillRow>,
    /// Its first symbol, as the command line names it, and its bars over the run, if the
    /// catalog has them.
    symbol: String,
    bars: Vec<Bar>,
}

impl RunView {
    fn read(catalog: &Catalog, run: &RunInfo) -> RunView {
        let words: Vec<String> = run.spec.split_whitespace().map(str::to_owned).collect();
        let spec = commands::parse_spec(&words).ok();
        let symbol = (spec.as_ref())
            .and_then(|spec| spec.symbols.first().cloned())
            .unwrap_or_default();
        let bars = spec.and_then(|spec| {
            let (venue, name) = commands::split_symbol(&symbol).ok()?;
            let (id, _) = catalog.instrument(name, venue).ok()??;
            let series = catalog.open_series(id, spec.interval).ok()?;
            let bars = series.bars();
            let from = bars.partition_point(|bar| bar.ts < run.from);
            let to = bars.partition_point(|bar| bar.ts <= run.to);
            Some(bars[from..to].to_vec())
        });
        RunView {
            id: run.id,
            equity: catalog.run_equity(run.id).unwrap_or_default(),
            fills: catalog.run_fills(run.id).unwrap_or_default(),
            symbol,
            bars: bars.unwrap_or_default(),
        }
    }
}

/// A picture of lines with its labels, for [`Monitor::draw_lines`].
struct Lines<'a> {
    /// The row over it, if it has one.
    title: Option<Line<'static>>,
    series: Vec<Series>,
    marks: Vec<Mark>,
    /// How a value down its right reads.
    label: &'a dyn Fn(f64) -> String,
    /// Which of the pictures it is, and what it shows, to draw it again only when that changes.
    slot: usize,
    key: String,
}

/// The Runs tab's columns it sorts by, each with its metric: the newest first, else the best.
const SORTS: [(&str, &str); 5] = [
    ("#", ""),
    ("return", "total_return"),
    ("sharpe", "sharpe"),
    ("max dd", "max_drawdown"),
    ("trades", "trades"),
];

/// The colors of the runs compared on the Runs tab, in the order they were marked.
const COMPARED: [Color; 6] = [
    Color::Cyan,
    Color::Yellow,
    Color::Magenta,
    Color::LightBlue,
    Color::LightGreen,
    Color::LightRed,
];

#[derive(Default)]
pub struct Monitor {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// Where the tabs, the actions and the timeframes were drawn, for clicks.
    hits: TabHits,
    pub actions: TabHits,
    frames: TabHits,
    bars: HashMap<Key, Bars>,
    pending: HashSet<Key>,
    /// Why a fetch failed, and when, to try again after [`REFRESH`] rather than every second.
    failed: HashMap<Key, (String, Instant)>,
    /// The run tab's data, read from the catalog when it shows.
    run: Option<RunView>,
    /// The live run attached to, and the stream to send it `stop` on while it runs.
    pub live: Option<Run>,
    live_conn: Option<UnixStream>,
    /// The next live run, as `quantika-cli live` takes it.
    pub live_spec: String,
    /// The tab a press on the tab row picked up, to drop on another.
    dragging: Option<usize>,
    /// The pictures shown, each with what it was drawn from, to draw it again only when that
    /// changes: a chart's or a run's prices, then a run's or the live run's equity, or the runs
    /// compared, then a run's drawdown.
    pictures: [Option<(String, Shown)>; 3],
    /// Where the active chart's bars were drawn, the first shown and how many, for clicks; and
    /// how many it has and the columns they had, for its keys.
    plot: Option<(Rect, usize, usize)>,
    chart_size: (usize, usize),
    /// The tabs that closed, the last last, for Alt+Shift+T.
    closed: Vec<Tab>,
    /// The Runs tab: the column its rows are sorted by, the row selected and the runs marked to
    /// compare, in the order they were; their equity curves; and the runs in the order their
    /// rows were drawn, and where, for keys and clicks.
    sort: usize,
    selected: usize,
    marked: Vec<i64>,
    curves: HashMap<i64, Vec<(Ts, f64)>>,
    order: Vec<i64>,
    rows: TabHits,
    /// The OANDA account tabs', practice's and live's.
    oanda: [oanda::View; 2],
}

impl Monitor {
    /// Shows `symbol`'s chart, at `timeframe` if given: its tab if it has one, else a new one.
    pub fn open_chart(&mut self, symbol: &str, timeframe: Option<usize>) {
        let found = self.tabs.iter().position(|tab| match tab {
            Tab::Chart { symbol: s, .. } => s == symbol,
            _ => false,
        });
        let at = found.unwrap_or_else(|| {
            self.tabs.push(Tab::Chart {
                view: View::default(),
                symbol: symbol.to_owned(),
                timeframe: DAILY,
                candles: true,
                lowpass: None,
            });
            self.tabs.len() - 1
        });
        if let (Some(new), Tab::Chart { timeframe, .. }) = (timeframe, &mut self.tabs[at]) {
            *timeframe = new;
        }
        self.active = at;
    }

    /// Draws a low-pass filter of `period` bars over the active chart, or none.
    pub fn set_lowpass(&mut self, period: Option<usize>) {
        if let Some(Tab::Chart { lowpass, .. }) = self.tabs.get_mut(self.active) {
            *lowpass = period;
        }
    }

    pub fn open_run(&mut self, id: i64) {
        self.open(Tab::Run(id));
    }

    pub fn open_runs(&mut self) {
        self.open(Tab::Runs);
    }

    pub fn open_live(&mut self) {
        self.open(Tab::Live);
    }

    pub fn open_oanda(&mut self, env: Env) {
        self.open(Tab::Oanda(env));
    }

    /// Reads `env`'s account again as soon as its tab shows.
    pub fn refresh_oanda(&mut self, env: Env) {
        self.oanda[env as usize].on_key(KeyCode::Char('r'));
    }

    /// Takes `env`'s account as it was read.
    pub fn on_oanda(&mut self, env: Env, read: Result<Value, String>) {
        self.oanda[env as usize].set(read);
    }

    /// Shows `tab`, opening it if it isn't open.
    fn open(&mut self, tab: Tab) {
        self.active = match self.tabs.iter().position(|open| *open == tab) {
            Some(at) => at,
            None => {
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
    }

    /// Follows the live run behind `conn`, opening its tab, though not showing it, if it's shut.
    pub fn on_attached(&mut self, run: Run, conn: UnixStream) {
        (self.live, self.live_conn) = (Some(run), Some(conn));
        if !self.tabs.contains(&Tab::Live) {
            self.tabs.push(Tab::Live);
        }
    }

    /// Takes what the live run says. Returns what to tell when it has ended.
    pub fn on_live(&mut self, update: Update) -> Option<String> {
        let ended = match &update {
            Update::Done(Ok(_)) => Some("The live run stopped".to_owned()),
            Update::Done(Err(err)) => Some(format!("Live: {err}")),
            _ => None,
        };
        if ended.is_some() {
            self.live_conn = None;
        }
        if let Some(run) = &mut self.live {
            run.apply(update);
        }
        ended
    }

    pub fn live_running(&self) -> bool {
        self.live.as_ref().is_some_and(|run| run.running)
    }

    /// Asks the live run to stop, which keeps it in the catalog. Returns what to tell.
    pub fn stop_live(&mut self) -> String {
        let running = self.live_running();
        match &mut self.live_conn {
            Some(conn) => match writeln!(conn, "stop") {
                Ok(()) => "Stopping the live run".into(),
                Err(err) => format!("Couldn't reach the live run: {err}"),
            },
            None if running => "The live run is still starting".into(),
            None => "No live run to stop".into(),
        }
    }

    /// Closes run `id`'s tab, as when the run is deleted.
    pub fn forget_run(&mut self, id: i64) {
        if let Some(at) = self.tabs.iter().position(|tab| *tab == Tab::Run(id)) {
            self.tabs.remove(at);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
        self.closed.retain(|tab| *tab != Tab::Run(id));
        self.run = None;
    }

    pub fn close_tab(&mut self) {
        if self.active < self.tabs.len() {
            self.closed.push(self.tabs.remove(self.active));
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
    }

    /// Alt+Shift+T: opens again the tab that closed last. Returns whether there was one.
    pub fn reopen(&mut self) -> bool {
        let tab = self.closed.pop();
        tab.map(|tab| self.open(tab)).is_some()
    }

    /// Alt+Shift+D: a copy of the active chart beside it, to see it at another timeframe.
    /// Returns whether the active tab is a chart, the only kind that has copies.
    pub fn duplicate(&mut self) -> bool {
        let Some(tab @ Tab::Chart { .. }) = self.tabs.get(self.active).cloned() else {
            return false;
        };
        self.active += 1;
        self.tabs.insert(self.active, tab);
        true
    }

    /// The active tab's title, as its tab shows it.
    pub fn title(&self) -> Option<String> {
        (self.tabs.get(self.active)).map(|tab| tab.title(self.active))
    }

    /// The tab at `column`, `row` in the last draw.
    pub fn tab_at(&self, column: u16, row: u16) -> Option<usize> {
        (self.hits.at(column, row)).filter(|&tab| tab < self.tabs.len())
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
                    lowpass,
                    ..
                } => json!({
                    "chart": symbol,
                    "timeframe": TIMEFRAMES[*timeframe].0,
                    "candles": candles,
                    "lowpass": lowpass,
                }),
                Tab::Run(id) => json!({"run": id}),
                Tab::Runs => json!({"runs": true}),
                Tab::Live => json!({"live": true}),
                Tab::Oanda(env) => json!({"oanda": env.name()}),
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
                if tab["live"] == true {
                    return Some(Tab::Live);
                }
                if tab["runs"] == true {
                    return Some(Tab::Runs);
                }
                if let Some(env) = tab["oanda"].as_str() {
                    return Env::parse(env).map(Tab::Oanda);
                }
                let timeframe = (TIMEFRAMES.iter())
                    .position(|(name, ..)| tab["timeframe"] == *name)
                    .unwrap_or(DAILY);
                Some(Tab::Chart {
                    symbol: tab["chart"].as_str()?.to_owned(),
                    timeframe,
                    candles: tab["candles"].as_bool().unwrap_or(true),
                    lowpass: (tab["lowpass"].as_u64()).and_then(|n| usize::try_from(n).ok()),
                    view: View::default(),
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
            _ => None,
        }
    }

    /// Fetches the active chart's bars when it has none or they're a bar old, unless they're
    /// on their way or just failed. Shows the catalog's meanwhile.
    pub fn tend(&mut self, catalog: &Catalog, tx: &SyncSender<Event>) -> bool {
        if let Some(&Tab::Oanda(env)) = self.tabs.get(self.active)
            && self.oanda[env as usize].due()
        {
            let tx = tx.clone();
            thread::spawn(move || drop(tx.send(Event::Oanda(env, oanda::fetch(env)))));
            return true;
        }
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

    /// The active tab's actions, each its key and name, and the key it presses.
    pub fn actions(&self) -> &'static [(&'static str, KeyCode)] {
        use KeyCode::{Char, Enter};
        match self.tabs.get(self.active) {
            None => &[("↵ Chart", Enter)],
            Some(Tab::Chart { candles: true, .. }) => &[
                ("[ Shorter", Char('[')),
                ("] Longer", Char(']')),
                ("c Line", Char('c')),
                ("l Low-pass", Char('l')),
                ("+ Zoom in", Char('+')),
                ("- Zoom out", Char('-')),
                ("r Refresh", Char('r')),
            ],
            Some(Tab::Chart { .. }) => &[
                ("[ Shorter", Char('[')),
                ("] Longer", Char(']')),
                ("c Candles", Char('c')),
                ("l Low-pass", Char('l')),
                ("+ Zoom in", Char('+')),
                ("- Zoom out", Char('-')),
                ("r Refresh", Char('r')),
            ],
            Some(Tab::Run(_)) => &[("e Edit", Char('e')), ("x Delete", Char('x'))],
            Some(Tab::Runs) => &[
                ("↵ Open", Enter),
                ("␣ Compare", Char(' ')),
                ("s Sort", Char('s')),
            ],
            Some(Tab::Live) => &[
                ("e Edit", Char('e')),
                ("↵ Start", Enter),
                ("s Stop", Char('s')),
            ],
            Some(Tab::Oanda(_)) => &[("x Close/cancel", Char('x')), ("r Refresh", Char('r'))],
        }
    }

    /// How many of the tab's actions its row shows, before the … for the rest.
    pub fn actions_shown(&self) -> usize {
        let all = self.actions().len();
        (self.actions.0.iter())
            .filter(|&&(index, _)| index < all)
            .count()
    }

    /// Shift+←/→ switch tabs. On a chart `[`/`]` change its timeframe, `c` its kind, `l` asks
    /// for its low-pass filter's period and `r` fetches it again, ←/→ move its cursor (Esc hides it), `+`/`-` zoom, PgUp/PgDn scroll and
    /// Home/End go to its oldest and newest bars. `e` and `x` work the run. On the runs ↑/↓
    /// select one, Enter opens it, Space marks it to compare and `s` sorts by the next column.
    /// `e`, Enter and `s` work the live run; ↑/↓, `x` and `r` an OANDA account.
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
                    lowpass,
                    view,
                }) => match code {
                    _ if view.on_key(code, self.chart_size.0, self.chart_size.1) => {}
                    // Another timeframe's bars are others: its view starts afresh.
                    KeyCode::Char('[') => {
                        *timeframe = timeframe.saturating_sub(1);
                        *view = View::default();
                    }
                    KeyCode::Char(']') => {
                        *timeframe = (*timeframe + 1).min(TIMEFRAMES.len() - 1);
                        *view = View::default();
                    }
                    KeyCode::Char('c') => *candles = !*candles,
                    KeyCode::Char('l') => return Cmd::AskLowPass(*lowpass),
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
                Some(Tab::Runs) => {
                    let id = self.order.get(self.selected).copied();
                    match code {
                        KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                        KeyCode::Down => {
                            let last = self.order.len().saturating_sub(1);
                            self.selected = (self.selected + 1).min(last);
                        }
                        KeyCode::Char('s') => self.sort = (self.sort + 1) % SORTS.len(),
                        KeyCode::Char(' ') => {
                            if let Some(id) = id {
                                match self.marked.iter().position(|marked| *marked == id) {
                                    Some(at) => drop(self.marked.remove(at)),
                                    None => self.marked.push(id),
                                }
                            }
                        }
                        KeyCode::Enter => {
                            if let Some(id) = id {
                                self.open_run(id);
                            }
                        }
                        _ => {}
                    }
                }
                Some(Tab::Live) => match code {
                    KeyCode::Char('e') => return Cmd::EditLive,
                    KeyCode::Enter | KeyCode::Char('r') => return Cmd::StartLive,
                    KeyCode::Char('s') => return Cmd::StopLive,
                    _ => {}
                },
                Some(&mut Tab::Oanda(env)) => {
                    if let Some(act) = self.oanda[env as usize].on_key(code) {
                        return Cmd::OandaAct(env, act);
                    }
                }
                None => {}
            },
        }
        Cmd::None
    }

    /// A click on a tab, an action, a timeframe or a chart's bar, which puts the cursor on it.
    /// The wheel over a chart zooms. A tab dropped on another moves there.
    pub fn on_mouse(&mut self, mouse: MouseEvent) -> Cmd {
        let tab = self.tab_at(mouse.column, mouse.row);
        if let Some((area, start, count)) = self.plot
            && area.contains((mouse.column, mouse.row).into())
            && let Some(Tab::Chart { view, .. }) = self.tabs.get_mut(self.active)
        {
            let (len, columns) = self.chart_size;
            match mouse.kind {
                MouseEventKind::ScrollUp => drop(view.on_key(KeyCode::Char('+'), len, columns)),
                MouseEventKind::ScrollDown => drop(view.on_key(KeyCode::Char('-'), len, columns)),
                MouseEventKind::Down(MouseButton::Left) => {
                    let column = usize::from(mouse.column - area.x);
                    let at = column * count / usize::from(area.width.max(1));
                    view.cursor = Some(start + at.min(count.saturating_sub(1)));
                }
                _ => {}
            }
            return Cmd::None;
        }
        // A click selects a run's row, and a click on the selected one opens it.
        if let (MouseEventKind::Down(MouseButton::Left), Some(row)) =
            (mouse.kind, self.rows.at(mouse.column, mouse.row))
        {
            match (row == self.selected, self.order.get(row)) {
                (true, Some(&id)) => self.open_run(id),
                _ => self.selected = row,
            }
            return Cmd::None;
        }
        match mouse.kind {
            MouseEventKind::Up(MouseButton::Left) => {
                if let (Some(from), Some(to)) = (self.dragging.take(), tab)
                    && from != to
                    && from < self.tabs.len()
                {
                    let moved = self.tabs.remove(from);
                    self.tabs.insert(to, moved);
                    self.active = to;
                }
                return Cmd::None;
            }
            MouseEventKind::Down(MouseButton::Left) => self.dragging = tab,
            _ => return Cmd::None,
        }
        if let Some(tab) = tab {
            self.show(tab);
        } else if let Some(index) = self.actions.at(mouse.column, mouse.row) {
            return match self.actions().get(index) {
                Some(&(_, code)) => self.on_key(KeyEvent::new(code, KeyModifiers::NONE)),
                None => Cmd::More,
            };
        } else if let Some(frame) = self.frames.at(mouse.column, mouse.row)
            && let Some(Tab::Chart {
                timeframe, view, ..
            }) = self.tabs.get_mut(self.active)
        {
            *timeframe = frame;
            *view = View::default();
        }
        Cmd::None
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, catalog: &Catalog, runs: &[RunInfo]) {
        (self.hits, self.frames) = (TabHits::default(), TabHits::default());
        if area.height < 3 || area.width == 0 {
            return;
        }
        let [tabs, actions, body] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(area);
        let titles: Vec<&str> = self.actions().iter().map(|(title, _)| *title).collect();
        let (line, hits) = action_row(&titles, actions);
        self.actions = hits;
        frame.render_widget(Paragraph::new(line), actions);
        if self.tabs.is_empty() {
            let hint = "Nothing open. Enter on a Watchlist symbol charts it; Runs ▴ opens runs.";
            frame.render_widget(Paragraph::new(hint).style(Style::new().fg(MUTED)), tabs);
            return;
        }
        let titles: Vec<String> = (self.tabs.iter().enumerate())
            .map(|(index, tab)| tab.title(index))
            .collect();
        let (line, hits) = tab_line(&titles, &[], self.active, tabs);
        self.hits = hits;
        frame.render_widget(Paragraph::new(line), tabs);
        (self.plot, self.rows) = (None, TabHits::default());
        match self.tabs[self.active].clone() {
            Tab::Chart {
                symbol,
                timeframe,
                candles,
                lowpass,
                view,
            } => self.draw_chart(frame, body, &symbol, timeframe, (candles, lowpass), view),
            Tab::Run(id) => self.draw_run(frame, body, catalog, runs, id),
            Tab::Runs => self.draw_runs(frame, body, catalog, runs),
            Tab::Live => self.draw_live(frame, body),
            Tab::Oanda(env) => self.oanda[env as usize].draw(frame, body, env),
        }
    }

    /// A chart: its timeframes, its title and the bar under the cursor, then the picture, with
    /// prices on its right and times under it.
    fn draw_chart(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        symbol: &str,
        timeframe: usize,
        (candles, lowpass): (bool, Option<usize>),
        view: View,
    ) {
        let [frames, heading, info, plot, times] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let labels = TIMEFRAMES.map(|(name, ..)| name.to_owned());
        let (line, hits) = tab_line(&labels, &[], timeframe, frames);
        self.frames = hits;
        frame.render_widget(Paragraph::new(line), frames);

        let (name, interval, factor) = TIMEFRAMES[timeframe];
        let key = (symbol.to_owned(), interval);
        let muted = Style::new().fg(MUTED);
        let Some(Bars { bars, decimals, at }) = self.bars.get(&key) else {
            let text = match self.failed.get(&key) {
                Some((err, _)) => format!("Can't chart {symbol}: {err}"),
                None => format!("Fetching {symbol} {name}…"),
            };
            frame.render_widget(Paragraph::new(text).style(muted), heading);
            return;
        };
        let (decimals, fetched) = (*decimals, at.is_some());
        let bars = match factor {
            1 => bars.clone(),
            _ => resample(bars, interval.nanos() * factor as i64),
        };
        if bars.is_empty() || plot.height == 0 {
            return;
        }
        let price = |value: f64| format_price(value, decimals);
        // Room on the right for the widest price.
        let (low, high) = chart::range(&bars);
        let axis = (price(high).len().max(price(low).len()) + 1) as u16;
        let picture = Rect {
            width: plot.width.saturating_sub(axis),
            ..plot
        };
        let columns = usize::from(picture.width);
        let (start, count) = view.window(bars.len(), columns);
        self.chart_size = (bars.len(), columns);
        let shown = &bars[start..start + count];
        let (first, last) = (&shown[0], &shown[count - 1]);
        let change = match first.open.0 {
            0 => 0.0,
            _ => (last.close.to_f64() / first.open.to_f64() - 1.0) * 100.0,
        };

        let arrow = if change >= 0.0 { "▲" } else { "▼" };
        let mut title = vec![
            Span::raw(format!(
                "{symbol} · {name} · {} ",
                price(last.close.to_f64())
            )),
            Span::styled(
                format!("{arrow}{:.2}%", change.abs()),
                Style::new().fg(ui::direction_color(change)),
            ),
        ];
        let source = match (fetched, self.pending.contains(&key)) {
            (_, true) => " · updating",
            (false, false) => " · from the catalog",
            (true, false) => "",
        };
        title.push(Span::styled(source, muted));
        frame.render_widget(Paragraph::new(Line::from(title)), heading);

        // The bar under the cursor, else the newest.
        let cursor = view.cursor.filter(|at| (start..start + count).contains(at));
        let under = &bars[cursor.unwrap_or(start + count - 1)];
        let when = |bar: &Bar| match interval < Interval::D1 {
            true => fmt_ts(bar.ts),
            false => fmt_date(bar.ts),
        };
        let mut values = vec![Span::styled(when(under), muted)];
        let ohlc = [
            ("O", under.open),
            ("H", under.high),
            ("L", under.low),
            ("C", under.close),
        ];
        for (label, value) in ohlc {
            values.push(Span::styled(format!("  {label} "), muted));
            values.push(Span::raw(price(value.to_f64())));
        }
        values.push(Span::styled("  V ", muted));
        values.push(Span::raw(compact(under.volume.to_f64())));
        // Over every bar, so the filter has settled by the first one shown.
        let filtered: Vec<f64> = lowpass.map_or_else(Vec::new, |period| {
            let mut filter = LowPass::new(period);
            (bars.iter())
                .map(|bar| {
                    filter.update(bar.close.to_f64());
                    filter.value().unwrap_or_default()
                })
                .collect()
        });
        if let (Some(period), Some(value)) = (lowpass, filtered.get(start + count - 1)) {
            let value = cursor.map_or(*value, |at| filtered[at]);
            values.push(Span::styled(format!("  LP{period} "), muted));
            values.push(Span::styled(price(value), Style::new().fg(chart::OVERLAY)));
        }
        frame.render_widget(Paragraph::new(Line::from(values)), info);

        // The picture, drawn again only when what it shows changed.
        let range = chart::range(shown);
        let drawn =
            format!("chart {key:?} {candles} {lowpass:?} {last:?} {start} {count} {cursor:?}");
        let candles = Plot {
            bars: shown,
            candles,
            overlay: filtered.get(start..start + count).unwrap_or_default(),
            cursor: cursor.map(|at| at - start),
            range,
        };
        // ponytail: draws and sends the whole picture again on each change; keep a picture
        // of the bars and draw only the cursor over it if moving it gets slow.
        let pixels = self.picture(frame, picture, (0, drawn), |width, height| {
            chart::render(&candles, width, height)
        });
        let (_, height) = media::cell_size();
        self.plot = Some((picture, start, count));

        // Prices down the right, on every few rows of the prices' part, and the last one.
        let rows = (chart::prices_height(pixels.1) / f32::from(height.max(1))) as u16;
        let price_at = |row: u16| {
            let middle =
                (f32::from(row) + 0.5) * f32::from(height) / chart::prices_height(pixels.1);
            range.1 - f64::from(middle) * (range.1 - range.0)
        };
        let gap = (rows / 5).max(2);
        let x = picture.right();
        for row in (0..rows).step_by(usize::from(gap)) {
            let label = Paragraph::new(price(price_at(row)))
                .style(muted)
                .right_aligned();
            frame.render_widget(label, Rect::new(x, plot.y + row, axis, 1));
        }
        let fraction = (range.1 - last.close.to_f64()) / (range.1 - range.0);
        let row = (fraction * f64::from(chart::prices_height(pixels.1)) / f64::from(height)) as u16;
        if row < plot.height {
            let style = Style::new()
                .fg(ratatui::style::Color::Black)
                .bg(ui::direction_color(change));
            let label = Paragraph::new(price(last.close.to_f64()))
                .style(style)
                .right_aligned();
            frame.render_widget(label, Rect::new(x, plot.y + row, axis, 1));
        }

        // Times along the bottom, as far apart as they are wide.
        let sample = when(last);
        let spacing = (sample.len() + 3) as u16;
        let mut column = 0;
        while column + spacing <= picture.width {
            let at = start + usize::from(column) * count / columns.max(1);
            let label = Paragraph::new(when(&bars[at])).style(muted);
            let room = Rect::new(times.x + column, times.y, spacing, 1);
            frame.render_widget(label, room);
            column += spacing;
        }
    }

    /// A run: its numbers, then its first symbol's prices with the fills marked, its equity
    /// beside holding that symbol and its drawdown, with the fills on the right when there's
    /// room, else under them.
    fn draw_run(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        catalog: &Catalog,
        runs: &[RunInfo],
        id: i64,
    ) {
        let muted = Style::new().fg(MUTED);
        let Some(run) = runs.iter().find(|run| run.id == id) else {
            let gone = Paragraph::new(format!("Run #{id} isn't in the catalog any more."));
            return frame.render_widget(gone.style(muted), area);
        };
        if self.run.as_ref().is_none_or(|view| view.id != id) {
            self.run = Some(RunView::read(catalog, run));
        }
        // Out while drawing, which needs the rest of the Monitor.
        let Some(view) = self.run.take() else {
            return;
        };
        let metric = |name: &str| {
            (run.metrics.iter())
                .find(|(n, _)| n == name)
                .map_or(f64::NAN, |m| m.1)
        };

        // The four numbers that tell most, then the rest in as many columns as fit.
        const KEY: [(&str, &str); 4] = [
            ("Return", "total_return"),
            ("Sharpe", "sharpe"),
            ("Max drawdown", "max_drawdown"),
            ("Trades", "trades"),
        ];
        let rest: Vec<_> = (run.metrics.iter())
            .filter(|(name, _)| KEY.iter().all(|(_, key)| key != name))
            .collect();
        let columns = usize::from(area.width / 30).clamp(1, 4);
        let grid = rest.len().div_ceil(columns) as u16;
        let wide = area.width >= 70 + 54;
        let [heading, key, numbers, _, body, fills] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(grid),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(if wide { 0 } else { 8 }),
        ])
        .areas(area);
        let (charts, fills) = match wide {
            true => {
                let [charts, _, fills] = Layout::horizontal([
                    Constraint::Min(0),
                    Constraint::Length(2),
                    Constraint::Length(52),
                ])
                .areas(body);
                (charts, fills)
            }
            false => (body, fills),
        };

        let title = Line::from(vec![
            Span::raw(format!("#{} ", run.id)),
            Span::styled(
                format!(
                    "· {} to {} · {}",
                    fmt_date(run.from),
                    fmt_date(run.to),
                    run.spec
                ),
                muted,
            ),
        ]);
        frame.render_widget(Paragraph::new(title), heading);
        let mut spans = Vec::new();
        for (label, name) in KEY {
            let value = metric(name);
            let color = match name {
                "total_return" | "sharpe" => ui::direction_color(value),
                "max_drawdown" if value > 0.0 => FALL,
                _ => ratatui::style::Color::Reset,
            };
            spans.push(Span::styled(format!("{label} "), muted));
            let bold = Style::new().fg(color).add_modifier(Modifier::BOLD);
            spans.push(Span::styled(stats::format(name, value), bold));
            spans.push(Span::raw("    "));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), key);
        let rows = (0..usize::from(grid)).map(|row| {
            Row::new((0..columns).flat_map(
                |column| match rest.get(column * usize::from(grid) + row) {
                    Some((name, value)) => [
                        Cell::from(Span::styled(name.replace('_', " "), muted)),
                        Cell::from(Line::from(stats::format(name, *value)).right_aligned()),
                    ],
                    None => [Cell::from(""), Cell::from("")],
                },
            ))
        });
        let widths = [Constraint::Length(17), Constraint::Length(10)].repeat(columns);
        frame.render_widget(Table::new(rows, widths).column_spacing(2), numbers);

        // The fills, newest first.
        let [fills_title, fills] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(fills);
        let title = Paragraph::new(format!("Fills · {}", view.fills.len()));
        frame.render_widget(title, fills_title);
        let rows = view.fills.iter().rev().map(|f| {
            let color = if f.side == "buy" { RISE } else { FALL };
            Row::new([
                Cell::from(Span::styled(fmt_date(f.ts), muted)),
                Cell::from(f.symbol.clone()),
                Cell::from(Span::styled(f.side.clone(), Style::new().fg(color))),
                Cell::from(Line::from(short(f.qty.to_f64())).right_aligned()),
                Cell::from(Line::from(short(f.price.to_f64())).right_aligned()),
            ])
        });
        let table = Table::new(rows, [10, 12, 4, 10, 11].map(Constraint::Length));
        frame.render_widget(table, fills);

        // The prices, if the catalog has them, then the equity and the drawdown.
        let shares: &[u16] = match view.bars.is_empty() {
            true => &[0, 3, 2],
            false => &[4, 3, 2],
        };
        let [prices, equity, drawdown] =
            Layout::vertical(shares.iter().map(|&share| Constraint::Fill(share))).areas(charts);
        if !view.bars.is_empty() {
            let closes = (view.bars.iter())
                .map(|bar| (bar.ts as f64, bar.close.to_f64()))
                .collect();
            let marks = (view.fills.iter())
                .filter(|fill| fill.symbol.eq_ignore_ascii_case(&view.symbol))
                .map(|fill| Mark {
                    x: fill.ts as f64,
                    y: fill.price.to_f64(),
                    buy: fill.side == "buy",
                })
                .collect();
            let title = Line::from(vec![
                Span::raw(format!("{} ", view.symbol)),
                Span::styled("▲", Style::new().fg(RISE)),
                Span::styled(" buys ", muted),
                Span::styled("▼", Style::new().fg(FALL)),
                Span::styled(" sells", muted),
            ]);
            let lines = Lines {
                title: Some(title),
                series: vec![Series {
                    points: closes,
                    color: Color::Gray,
                    fill: false,
                }],
                marks,
                label: &short,
                slot: 0,
                key: format!("run {id} prices"),
            };
            self.draw_lines(frame, prices, lines);
        }

        let color = ui::direction_color(metric("total_return"));
        let points: Vec<(f64, f64)> = (view.equity.iter())
            .map(|&(ts, value)| (ts as f64, value))
            .collect();
        let mut series = vec![Series {
            points: points.clone(),
            color,
            fill: true,
        }];
        let mut title = vec![
            Span::raw("Equity "),
            Span::styled("━ this run", Style::new().fg(color)),
        ];
        let held = benchmark(&view.equity, &view.bars);
        if !held.is_empty() {
            series.push(Series {
                points: held,
                color: MUTED,
                fill: false,
            });
            title.push(Span::styled(format!("  ━ {} held", view.symbol), muted));
        }
        let lines = Lines {
            title: Some(Line::from(title)),
            series,
            marks: Vec::new(),
            label: &|value| format_price(value, 0),
            slot: 1,
            key: format!("run {id} equity"),
        };
        self.draw_lines(frame, equity, lines);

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
        let lines = Lines {
            title: Some(Line::from("Drawdown")),
            series: vec![Series {
                points: under,
                color: FALL,
                fill: true,
            }],
            marks: Vec::new(),
            label: &|value| format!("{value:.1}%"),
            slot: 2,
            key: format!("run {id} drawdown"),
        };
        self.draw_lines(frame, drawdown, lines);
        self.run = Some(view);
    }

    /// Every run as a row, sorted by a column, and the equity of those marked to compare, in
    /// percent, under them.
    fn draw_runs(&mut self, frame: &mut Frame, area: Rect, catalog: &Catalog, runs: &[RunInfo]) {
        let muted = Style::new().fg(MUTED);
        if runs.is_empty() {
            let hint = "No runs yet. Runs ▴ then New backtest… makes one.";
            return frame.render_widget(Paragraph::new(hint).style(muted), area);
        }
        self.order = sorted(runs, self.sort);
        self.selected = self.selected.min(self.order.len() - 1);
        let order = &self.order;
        self.marked.retain(|id| order.contains(id));
        let compared = !self.marked.is_empty();
        let [table, _, below] = Layout::vertical(match compared {
            true => [
                Constraint::Length((runs.len() as u16 + 1).min(area.height / 2)),
                Constraint::Length(1),
                Constraint::Min(0),
            ],
            false => [
                Constraint::Min(0),
                Constraint::Length(0),
                Constraint::Length(1),
            ],
        })
        .areas(area);
        // The dates when there's room for them.
        let dates = table.width >= 90;
        let newest = if self.sort == 0 { "▼#" } else { "#" };
        let names = ["", newest, "strategy", "symbols", "", "from", "to"];
        let header = (names.into_iter().take(if dates { 7 } else { 5 }))
            .map(|name| Cell::from(name.to_owned()))
            .chain(SORTS[1..].iter().enumerate().map(|(index, (name, _))| {
                let arrow = if self.sort == index + 1 { "▼" } else { "" };
                Cell::from(Line::from(format!("{arrow}{name}")).right_aligned())
            }));
        let header = Row::new(header).style(muted);
        let by_id: HashMap<i64, &RunInfo> = runs.iter().map(|run| (run.id, run)).collect();
        let rows = self.order.iter().map(|id| {
            let run = by_id[id];
            let words: Vec<String> = run.spec.split_whitespace().map(str::to_owned).collect();
            let (symbols, interval) = match commands::parse_spec(&words) {
                Ok(spec) => (spec.symbols.join(","), spec.interval.name()),
                Err(_) => (String::new(), ""),
            };
            let mark = match self.marked.iter().position(|marked| marked == id) {
                Some(at) => Span::styled("●", Style::new().fg(COMPARED[at % COMPARED.len()])),
                None => Span::raw(""),
            };
            let value = |name: &str| {
                let value = (run.metrics.iter()).find(|(n, _)| n == name);
                value.map_or(f64::NAN, |m| m.1)
            };
            let number = |name: &str, color: Option<f64>| {
                let text = Line::from(stats::format(name, value(name))).right_aligned();
                match color {
                    Some(sign) => {
                        Cell::from(text.style(Style::new().fg(ui::direction_color(sign))))
                    }
                    None => Cell::from(text),
                }
            };
            let mut cells = vec![
                Cell::from(mark),
                Cell::from(format!("#{id}")),
                Cell::from(run.strategy.clone()),
                Cell::from(symbols),
                Cell::from(interval),
            ];
            if dates {
                cells.extend([fmt_date(run.from), fmt_date(run.to)].map(Cell::from));
            }
            cells.extend([
                number("total_return", Some(value("total_return"))),
                number("sharpe", None),
                number("max_drawdown", None),
                number("trades", None),
            ]);
            Row::new(cells)
        });
        let mut widths = vec![1, 4, 10, 12, 3];
        if dates {
            widths.extend([10, 10]);
        }
        widths.extend([9, 7, 8, 6]);
        let widths = widths.into_iter().map(Constraint::Length);
        let selected = Style::new().add_modifier(Modifier::REVERSED);
        let mut state = TableState::default().with_selected(Some(self.selected));
        let list = Table::new(rows, widths)
            .header(header)
            .row_highlight_style(selected);
        frame.render_stateful_widget(list, table, &mut state);
        let shown = (table.height.saturating_sub(1)) as usize;
        self.rows = TabHits(
            (state.offset()..(state.offset() + shown).min(self.order.len()))
                .map(|index| {
                    let y = table.y + 1 + (index - state.offset()) as u16;
                    (index, Rect::new(table.x, y, table.width, 1))
                })
                .collect(),
        );

        if !compared {
            let hint = "Space marks runs to compare their equity here; s sorts by the next column";
            return frame.render_widget(Paragraph::new(hint).style(muted), below);
        }
        for id in &self.marked {
            if !self.curves.contains_key(id) {
                self.curves
                    .insert(*id, catalog.run_equity(*id).unwrap_or_default());
            }
        }
        let mut title = vec![Span::raw("Equity, % ")];
        let series = (self.marked.iter().enumerate())
            .map(|(at, id)| {
                let color = COMPARED[at % COMPARED.len()];
                title.push(Span::styled(format!(" ━ #{id}"), Style::new().fg(color)));
                let curve = &self.curves[id];
                let first = curve.first().map_or(1.0, |point| point.1);
                let points = (curve.iter())
                    .map(|&(ts, value)| (ts as f64, (value / first - 1.0) * 100.0))
                    .collect();
                Series {
                    points,
                    color,
                    fill: false,
                }
            })
            .collect();
        let lines = Lines {
            title: Some(Line::from(title)),
            series,
            marks: Vec::new(),
            label: &|value| format!("{value:+.0}%"),
            slot: 1,
            key: format!("runs {:?}", self.marked),
        };
        self.draw_lines(frame, below, lines);
    }

    /// Shows in `area` the picture in `slot`, which `render` draws given its size in pixels,
    /// only when `key`, what it shows, or that size changed. Returns the size.
    fn picture(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        (slot, key): (usize, String),
        render: impl FnOnce(u32, u32) -> Option<image::RgbaImage>,
    ) -> (u32, u32) {
        let (width, height) = media::cell_size();
        let pixels = (
            u32::from(area.width) * u32::from(width),
            u32::from(area.height) * u32::from(height),
        );
        let key = format!("{key} {pixels:?}");
        if self.pictures[slot]
            .as_ref()
            .is_none_or(|(was, _)| *was != key)
        {
            self.pictures[slot] = render(pixels.0, pixels.1)
                .map(|image| (key, Shown::new(image::DynamicImage::ImageRgba8(image))));
        }
        if let Some((_, shown)) = &mut self.pictures[slot] {
            media::draw(frame, area, shown);
        }
        pixels
    }

    /// `lines` in `area`: its title, then its picture, with values down its right and times
    /// along its bottom.
    fn draw_lines(&mut self, frame: &mut Frame, area: Rect, lines: Lines) {
        let muted = Style::new().fg(MUTED);
        let [heading, plot, times] = Layout::vertical([
            Constraint::Length(u16::from(lines.title.is_some())),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        if let Some(title) = lines.title {
            frame.render_widget(Paragraph::new(title), heading);
        }
        if plot.height == 0 || lines.series.iter().all(|series| series.points.is_empty()) {
            return frame.render_widget(Paragraph::new("no data").style(muted), plot);
        }
        let bounds = chart::bounds(&lines.series);
        let ((first, last), (low, high)) = bounds;
        let label = lines.label;
        let axis = (label(low).len().max(label(high).len()) + 1) as u16;
        let picture = Rect {
            width: plot.width.saturating_sub(axis),
            ..plot
        };
        let (series, marks) = (&lines.series, &lines.marks);
        self.picture(frame, picture, (lines.slot, lines.key), |width, height| {
            chart::lines(series, marks, bounds, width, height)
        });

        // Values down the right, on every few rows.
        let gap = (plot.height / 4).max(2);
        for row in (0..plot.height).step_by(usize::from(gap)) {
            let value = high - (f64::from(row) + 0.5) / f64::from(plot.height) * (high - low);
            let text = Paragraph::new(label(value)).style(muted).right_aligned();
            frame.render_widget(text, Rect::new(picture.right(), plot.y + row, axis, 1));
        }
        // Times along the bottom, as far apart as they are wide: dates, or times within days.
        let when = |ts: f64| match last - first < 2.0 * Interval::D1.nanos() as f64 {
            true => fmt_ts(ts as Ts),
            false => fmt_date(ts as Ts),
        };
        let spacing = (when(first).len() + 3) as u16;
        let mut column = 0;
        while column + spacing <= picture.width {
            let ts = first + f64::from(column) / f64::from(picture.width) * (last - first);
            let text = Paragraph::new(when(ts)).style(muted);
            frame.render_widget(text, Rect::new(times.x + column, times.y, spacing, 1));
            column += spacing;
        }
    }

    /// The live run: its spec, then its account and open orders beside its equity and log when
    /// there's room, else all four one under the other.
    fn draw_live(&mut self, frame: &mut Frame, area: Rect) {
        let [spec, rest] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);
        let Some(run) = &self.live else {
            let block = ui::block(" Next live run ");
            frame.render_widget(Paragraph::new(self.live_spec.as_str()).block(block), spec);
            let hint = Paragraph::new(
                "No live run yet. Enter starts the one above in a process of its own, which goes \
                 on after Quantika quits. --paper fills on the simulator, without it the venue's \
                 testnet or paper account takes the orders (its keys must be set, as docs/live.md \
                 says), and --mainnet trades real money within --budget and --max-drawdown.",
            )
            .wrap(Wrap { trim: true })
            .style(Style::new().fg(MUTED));
            frame.render_widget(hint.block(ui::block(" Live ")), rest);
            return;
        };

        let mut title = vec![Span::raw(" Live · ")];
        title.push(match run.running {
            true => Span::styled(
                format!("running {}", ago((now() - run.started) as f64 / 1e9)),
                Style::new().fg(RISE),
            ),
            false => Span::styled("stopped", Style::new().fg(MUTED)),
        });
        if let Some(lag) = run.snap.as_ref().and_then(|snap| snap.lag) {
            title.push(Span::raw(format!(" · lag {} ms", lag / 1_000_000)));
        }
        title.push(Span::raw(" "));
        let text = match run.running {
            true => &run.spec,
            false => &self.live_spec,
        };
        let block = ui::block(Line::from(title));
        frame.render_widget(Paragraph::new(text.as_str()).block(block), spec);

        let holdings = run.snap.as_ref().map_or(&[][..], |snap| &snap.holdings);
        let open = run.snap.as_ref().map_or(&[][..], |snap| &snap.orders);
        let [account, orders, curve, log] = match rest.width >= 68 + 40 {
            true => {
                let [left, right] =
                    Layout::horizontal([Constraint::Length(68), Constraint::Min(30)]).areas(rest);
                let [account, orders] =
                    Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(left);
                let [curve, log] =
                    Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).areas(right);
                [account, orders, curve, log]
            }
            false => Layout::vertical([
                Constraint::Length(holdings.len() as u16 + 3),
                Constraint::Length(open.len().clamp(1, 4) as u16 + 2),
                Constraint::Fill(1),
                Constraint::Fill(1),
            ])
            .areas(rest),
        };

        let (equity, pnl) = match (&run.snap, run.start) {
            (Some(snap), Some(start)) => (snap.equity, snap.equity - start),
            _ => (f64::NAN, f64::NAN),
        };
        let title = Line::from(vec![
            Span::raw(format!(" Account · equity {} · P&L ", money(equity))),
            Span::styled(
                format!("{} ", money(pnl)),
                Style::new().fg(ui::direction_color(pnl)),
            ),
        ]);
        let right = |text: String| Cell::from(Line::from(text).right_aligned());
        let rows = holdings.iter().map(|h| {
            Row::new([
                Cell::from(h.symbol.clone()),
                right(short(h.qty)),
                right(if h.qty == 0.0 {
                    String::new()
                } else {
                    short(h.entry)
                }),
                right(short(h.mark)),
                Cell::from(
                    Line::styled(money(h.pnl), Style::new().fg(ui::direction_color(h.pnl)))
                        .right_aligned(),
                ),
            ])
        });
        let header = Row::new(["", "position", "entry", "mark", "P&L"].map(|h| right(h.into())))
            .style(Style::new().fg(MUTED));
        let table = Table::new(rows, [14, 12, 12, 12, 11].map(Constraint::Length))
            .header(header)
            .block(ui::block(title));
        frame.render_widget(table, account);

        let rows = open.iter().map(|order| {
            let (side, color) = match order.buy {
                true => ("buy", RISE),
                false => ("sell", FALL),
            };
            Row::new([
                Cell::from(format!("#{}", order.id)),
                Cell::from(order.symbol.clone()),
                Cell::from(Span::styled(side, Style::new().fg(color))),
                right(short(order.qty)),
                Cell::from(order.kind.clone()),
            ])
        });
        let table = Table::new(rows, [6, 14, 4, 12, 20].map(Constraint::Length))
            .block(ui::block(format!(" Open orders · {} ", open.len())));
        frame.render_widget(table, orders);

        let shown = log.height.saturating_sub(2) as usize;
        let lines: Vec<Line> = (run.log[run.log.len().saturating_sub(shown)..].iter())
            .map(|(line, error)| match error {
                true => Line::styled(line.clone(), Style::new().fg(FALL)),
                false => Line::from(line.clone()),
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).block(ui::block(" Log ")), log);

        let mut points: Vec<(f64, f64)> = (run.equity.iter())
            .map(|&(ts, equity)| (ts as f64, equity))
            .collect();
        if let Some(snap) = &run.snap {
            points.push((snap.at as f64, snap.equity));
        }
        let block = ui::block(" Equity ");
        let inner = block.inner(curve);
        frame.render_widget(block, curve);
        // ponytail: drawn and sent again on each new equity; draw it once a second if that's
        // too often.
        let lines = Lines {
            title: None,
            key: format!("live {} {:?}", points.len(), points.last()),
            series: vec![Series {
                points,
                color: ui::direction_color(pnl),
                fill: true,
            }],
            marks: Vec::new(),
            label: &money,
            slot: 1,
        };
        self.draw_lines(frame, inner, lines);
    }
}

/// What the equity's first value would be worth at each of its times held in the asset whose
/// `bars` these are: the buy-and-hold a run has to beat.
fn benchmark(equity: &[(Ts, f64)], bars: &[Bar]) -> Vec<(f64, f64)> {
    let close = |ts: Ts| {
        let at = bars.partition_point(|bar| bar.ts <= ts).checked_sub(1)?;
        Some(bars[at].close.to_f64())
    };
    let Some(&(first, cash)) = equity.first() else {
        return Vec::new();
    };
    let start = close(first).or_else(|| Some(bars.first()?.close.to_f64()));
    let Some(start) = start.filter(|start| *start > 0.0) else {
        return Vec::new();
    };
    (equity.iter())
        .filter_map(|&(ts, _)| Some((ts as f64, cash * close(ts)? / start)))
        .collect()
}

/// `runs`' ids sorted by `SORTS[sort]`: the newest first, else the best, a drawdown's best
/// being its least, and runs without the number last.
fn sorted(runs: &[RunInfo], sort: usize) -> Vec<i64> {
    let (_, name) = SORTS[sort % SORTS.len()];
    let sign = if name == "max_drawdown" { -1.0 } else { 1.0 };
    let key = |run: &RunInfo| match name {
        "" => run.id as f64,
        _ => (run.metrics.iter())
            .find(|(n, _)| n == name)
            .map(|m| m.1 * sign)
            .filter(|value| !value.is_nan())
            .unwrap_or(f64::NEG_INFINITY),
    };
    let mut ids: Vec<(f64, i64)> = runs.iter().map(|run| (key(run), run.id)).collect();
    ids.sort_by(|a, b| b.0.total_cmp(&a.0));
    ids.into_iter().map(|(_, id)| id).collect()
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

/// A count in a few columns: `950`, `12.3K`, `4.5M`, `9.2B`.
fn compact(x: f64) -> String {
    let units = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")];
    match units.into_iter().find(|(size, _)| x.abs() >= *size) {
        Some((size, unit)) => format!("{:.1}{unit}", x / size),
        None => format!("{x:.0}"),
    }
}

/// Money in a column: 2 decimals, grouped by thousands, and `-` while unknown.
fn money(x: f64) -> String {
    match x.is_finite() {
        true => format_price(x, 2),
        false => "-".into(),
    }
}

/// How long `secs` seconds is, roughly: `45 min`, `4 h`, `30 d`, `10 y`.
fn ago(secs: f64) -> String {
    let secs = secs as u64;
    match secs / 3600 {
        0 => format!("{} min", secs / 60),
        hours @ 1..24 => format!("{hours} h"),
        hours if hours < 365 * 24 => format!("{} d", hours / 24),
        hours => format!("{} y", hours / (365 * 24)),
    }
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
    fn a_run_is_set_beside_holding_its_symbol() {
        // 1000 of cash when the close was 10: 2000 at 20, 500 at 5. The equity at hour 0 is
        // before the bars, so it starts from the first close.
        let bars = [
            bar(1, 10.0, 10.0, 10.0, 10.0),
            bar(2, 20.0, 20.0, 20.0, 20.0),
        ];
        let bars = [bars[0], bars[1], bar(3, 5.0, 5.0, 5.0, 5.0)];
        let equity = [
            (0, 1000.0),
            (HOUR, 1000.0),
            (2 * HOUR, 1100.0),
            (3 * HOUR, 900.0),
        ];
        let held = benchmark(&equity, &bars);
        let x = |hour: i64| (hour * HOUR) as f64;
        assert_eq!(held, [(x(1), 1000.0), (x(2), 2000.0), (x(3), 500.0)]);
        assert!(benchmark(&equity, &[]).is_empty());
    }

    #[test]
    fn runs_sort_newest_first_or_best_first_with_the_least_drawdown_best() {
        let run = |id: i64, total_return: f64, max_drawdown: f64| RunInfo {
            id,
            created_at: 0,
            strategy: "sma_cross".into(),
            spec: "sma_cross --symbols SPY".into(),
            from: 0,
            to: 0,
            metrics: vec![
                ("total_return".into(), total_return),
                ("max_drawdown".into(), max_drawdown),
            ],
        };
        let runs = [run(1, 0.1, 0.3), run(2, f64::NAN, 0.1), run(3, 0.5, 0.2)];
        assert_eq!(sorted(&runs, 0), [3, 2, 1]);
        assert_eq!(sorted(&runs, 1), [3, 1, 2], "no return sorts last");
        assert_eq!(sorted(&runs, 3), [2, 3, 1]);

        // Enter opens the selected run; Space marks runs to compare, in the order they were.
        let mut monitor = Monitor::default();
        monitor.open_runs();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        let home = std::env::temp_dir().join(format!("quantika-runs-{}", std::process::id()));
        let catalog = Catalog::open(&home).unwrap();
        let draw = |monitor: &mut Monitor, terminal: &mut ratatui::Terminal<_>| {
            (terminal.draw(|frame| monitor.draw(frame, frame.area(), &catalog, &runs))).unwrap();
        };
        draw(&mut monitor, &mut terminal);
        assert_eq!(monitor.order, [3, 2, 1]);
        monitor.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        monitor.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        monitor.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        monitor.on_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
        assert_eq!(monitor.marked, [3, 1]);
        draw(&mut monitor, &mut terminal);
        let screen: String = (terminal.backend().buffer().content.iter())
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            screen.contains("━ #3 ━ #1"),
            "the runs compared are named over them"
        );
        monitor.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(monitor.tabs[monitor.active], Tab::Run(1));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_chart_s_zoom_scroll_and_cursor_stay_inside_its_bars() {
        use KeyCode::{Char, End, Esc, Home, Left, PageUp, Right};
        let mut view = View::default();
        let key = |view: &mut View, code| view.on_key(code, 100, 40);
        // 100 bars in 40 columns: the newest 40, one a column.
        assert_eq!(view.window(100, 40), (60, 40));
        assert_eq!(view.window(5, 40), (0, 5), "fewer bars than columns");
        key(&mut view, Char('+'));
        assert_eq!(view.window(100, 40), (68, 32));
        for _ in 0..20 {
            key(&mut view, Char('+'));
        }
        assert_eq!(view.window(100, 40), (90, FEWEST));
        for _ in 0..30 {
            key(&mut view, Char('-'));
        }
        assert_eq!(view.window(100, 40), (0, 100));

        let mut view = View::default();
        key(&mut view, PageUp);
        assert_eq!(view.window(100, 40), (40, 40));
        key(&mut view, Home);
        assert_eq!(view.window(100, 40), (0, 40));
        key(&mut view, End);
        assert_eq!(view.window(100, 40), (60, 40));
        // The cursor starts by the newest bar, and the view follows it out of the window.
        key(&mut view, Left);
        assert_eq!(view.cursor, Some(98));
        for _ in 0..50 {
            key(&mut view, Left);
        }
        let (start, count) = view.window(100, 40);
        assert_eq!(view.cursor, Some(48));
        assert!((start..start + count).contains(&48), "{start} {count}");
        for _ in 0..200 {
            key(&mut view, Right);
        }
        assert_eq!((view.cursor, view.window(100, 40)), (Some(99), (60, 40)));
        key(&mut view, Esc);
        assert_eq!(view.cursor, None);
        assert!(!View::default().on_key(Char('+'), 0, 40), "no bars yet");
    }

    #[test]
    fn ticks_give_decimals_and_columns_stay_short() {
        assert_eq!(
            [950.0, 12_345.0, 4.5e6, 9.2e9].map(compact),
            ["950", "12.3K", "4.5M", "9.2B"]
        );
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
        monitor.on_key(key(KeyCode::Char(']')));
        let asked = monitor.on_key(key(KeyCode::Char('l')));
        assert!(matches!(asked, Cmd::AskLowPass(None)), "none yet");
        monitor.set_lowpass(Some(30));
        monitor.open_oanda(Env::Live);
        monitor.open_oanda(Env::Live);
        monitor.show(0);

        let mut again = Monitor::default();
        again.restore(&monitor.saved(), monitor.active);
        assert_eq!(again.tabs, monitor.tabs);
        assert_eq!(again.tabs[3], Tab::Oanda(Env::Live), "opened once");
        assert_eq!(
            again.tabs[0],
            Tab::Chart {
                symbol: "SPY".into(),
                timeframe: 6,
                candles: false,
                lowpass: Some(30),
                view: View::default(),
            }
        );
        again.forget_run(4);
        assert_eq!(again.tabs.len(), 3);
    }

    #[test]
    fn the_action_row_follows_the_tab_and_its_buttons_click() {
        let home = std::env::temp_dir().join(format!("quantika-monitor-{}", std::process::id()));
        let catalog = Catalog::open(&home).unwrap();
        let mut monitor = Monitor::default();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
        let mut screen = |monitor: &mut Monitor| {
            terminal
                .draw(|frame| monitor.draw(frame, frame.area(), &catalog, &[]))
                .unwrap();
            (terminal.backend().buffer().content().iter())
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(screen(&mut monitor).contains("↵ Chart"));
        monitor.open_run(7);
        let shown = screen(&mut monitor);
        assert!(
            shown.contains("e Edit") && shown.contains("x Delete"),
            "{shown}"
        );
        let at = monitor.actions.rect(1).unwrap();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(monitor.on_mouse(click), Cmd::DeleteRun(7)));
        monitor.open_chart("SPY", None);
        assert!(screen(&mut monitor).contains("c Line"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn tabs_drop_where_dragged_and_closed_ones_come_back() {
        let mut monitor = Monitor::default();
        monitor.open_chart("SPY", None);
        monitor.open_run(3);
        monitor.open_chart("QQQ", None);
        monitor.hits = TabHits(
            (0..3)
                .map(|i| (i, Rect::new(i as u16 * 10, 0, 9, 1)))
                .collect(),
        );
        let mouse = |kind, column| MouseEvent {
            kind,
            column,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        monitor.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 25));
        monitor.on_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 12));
        monitor.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2));
        assert_eq!((monitor.tabs.len(), monitor.active), (3, 0));
        assert!(matches!(&monitor.tabs[0], Tab::Chart { symbol, .. } if symbol == "QQQ"));

        assert!(monitor.duplicate(), "a chart has copies");
        assert_eq!((monitor.tabs.len(), monitor.active), (4, 1));
        monitor.active = 3;
        assert!(!monitor.duplicate(), "a run hasn't");
        monitor.close_tab();
        monitor.forget_run(4);
        assert!(monitor.reopen());
        assert_eq!(monitor.tabs[monitor.active], Tab::Run(3));
        monitor.close_tab();
        monitor.forget_run(3);
        assert!(!monitor.reopen(), "a deleted run's tab doesn't come back");
    }

    #[test]
    fn the_live_tab_follows_its_run_and_stops_it() {
        use crate::live::{Holding, Snapshot};
        use std::io::{BufRead, BufReader};

        let mut monitor = Monitor::default();
        monitor.open_chart("SPY", None);
        let (conn, daemon) = UnixStream::pair().unwrap();
        monitor.on_attached(Run::new(LIVE_SPEC.into()), conn);
        assert_eq!((monitor.tabs[1].clone(), monitor.active), (Tab::Live, 0));
        let snap = |equity, closed| Snapshot {
            at: now(),
            equity,
            closed,
            lag: Some(42_000_000),
            holdings: vec![Holding {
                symbol: "BTCUSDT".into(),
                qty: 0.5,
                entry: 50_000.0,
                mark: 50_100.0,
                pnl: 50.0,
            }],
            orders: Vec::new(),
        };
        monitor.on_live(Update::Snap(snap(100_000.0, false)));
        monitor.on_live(Update::Snap(snap(100_050.0, true)));
        monitor.on_live(Update::Said("binance feed: reconnecting".into(), true));
        let run = monitor.live.as_ref().unwrap();
        assert_eq!((run.start, run.equity.len()), (Some(100_000.0), 1));

        // As narrow as the Monitor pane is by default.
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 40)).unwrap();
        terminal
            .draw(|frame| monitor.draw_live(frame, frame.area()))
            .unwrap();
        let screen: String = (terminal.backend().buffer().content().iter())
            .map(|cell| cell.symbol())
            .collect();
        for shown in [
            "lag 42 ms",
            "P&L 50.00",
            "BTCUSDT",
            "50,100",
            "reconnecting",
        ] {
            assert!(screen.contains(shown), "{shown} isn't on the screen");
        }

        let s = |monitor: &mut Monitor| {
            matches!(
                monitor.on_key(KeyEvent::from(KeyCode::Char('s'))),
                Cmd::StopLive
            )
        };
        assert!(!s(&mut monitor), "s on a chart isn't the live run's");
        monitor.active = 1;
        assert!(s(&mut monitor));
        assert_eq!(monitor.stop_live(), "Stopping the live run");
        let mut said = String::new();
        BufReader::new(daemon).read_line(&mut said).unwrap();
        assert_eq!(said, "stop\n");
        let ended = monitor.on_live(Update::Done(Ok("run #1".into())));
        assert_eq!(ended.as_deref(), Some("The live run stopped"));
        assert!(!monitor.live_running() && monitor.live_conn.is_none());
        assert_eq!(monitor.stop_live(), "No live run to stop");
    }
}
