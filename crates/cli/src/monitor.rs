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
use quantika_engine::stats;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, Wrap};
use serde_json::{Value, json};

use crate::app::Event;
use crate::chart::{self, Plot};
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
        view: View,
    },
    Run(i64),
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

/// What a chart's picture was drawn from, to draw it again only when one of them changes.
#[derive(PartialEq)]
struct Drawn {
    key: Key,
    candles: bool,
    last: Option<Bar>,
    window: (usize, usize),
    cursor: Option<usize>,
    pixels: (u32, u32),
}

/// What a key or click in the Monitor asks of the app.
pub enum Cmd {
    None,
    /// Ask for a symbol to chart.
    NewChart,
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
/// A run tab's run, equity curve and fills.
type RunView = (i64, Vec<(Ts, f64)>, Vec<FillRow>);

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
    /// The run tab's equity curve and fills, read from the catalog when it shows.
    run: Option<RunView>,
    /// The live run attached to, and the stream to send it `stop` on while it runs.
    pub live: Option<Run>,
    live_conn: Option<UnixStream>,
    /// The next live run, as `quantika-cli live` takes it.
    pub live_spec: String,
    /// The tab a press on the tab row picked up, to drop on another.
    dragging: Option<usize>,
    /// The active chart's picture, and what it was drawn from.
    picture: Option<(Drawn, Shown)>,
    /// Where the active chart's bars were drawn, the first shown and how many, for clicks; and
    /// how many it has and the columns they had, for its keys.
    plot: Option<(Rect, usize, usize)>,
    chart_size: (usize, usize),
    /// The tabs that closed, the last last, for Alt+Shift+T.
    closed: Vec<Tab>,
    /// The OANDA account tabs', practice's and live's.
    oanda: [oanda::View; 2],
}

impl Monitor {
    /// Shows `symbol`'s chart, at `timeframe` if given: its tab if it has one, else a new one.
    pub fn open_chart(&mut self, symbol: &str, timeframe: Option<usize>) {
        let found = self.tabs.iter().position(|tab| match tab {
            Tab::Chart { symbol: s, .. } => s == symbol,
            Tab::Run(_) | Tab::Live | Tab::Oanda(_) => false,
        });
        let at = found.unwrap_or_else(|| {
            self.tabs.push(Tab::Chart {
                view: View::default(),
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
        self.open(Tab::Run(id));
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
                    ..
                } => json!({
                    "chart": symbol,
                    "timeframe": TIMEFRAMES[*timeframe].0,
                    "candles": candles,
                }),
                Tab::Run(id) => json!({"run": id}),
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
            Tab::Run(_) | Tab::Live | Tab::Oanda(_) => None,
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
                ("+ Zoom in", Char('+')),
                ("- Zoom out", Char('-')),
                ("r Refresh", Char('r')),
            ],
            Some(Tab::Chart { .. }) => &[
                ("[ Shorter", Char('[')),
                ("] Longer", Char(']')),
                ("c Candles", Char('c')),
                ("+ Zoom in", Char('+')),
                ("- Zoom out", Char('-')),
                ("r Refresh", Char('r')),
            ],
            Some(Tab::Run(_)) => &[("e Edit", Char('e')), ("x Delete", Char('x'))],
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

    /// Shift+←/→ switch tabs. On a chart `[`/`]` change its timeframe, `c` its kind and `r`
    /// fetch it again, ←/→ move its cursor (Esc hides it), `+`/`-` zoom, PgUp/PgDn scroll and
    /// Home/End go to its oldest and newest bars. `e` and `x` work the run; `e`, Enter and `s`
    /// the live run; ↑/↓, `x` and `r` an OANDA account.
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
        self.plot = None;
        match self.tabs[self.active].clone() {
            Tab::Chart {
                symbol,
                timeframe,
                candles,
                view,
            } => self.draw_chart(frame, body, &symbol, timeframe, candles, view),
            Tab::Run(id) => self.draw_run(frame, body, catalog, runs, id),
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
        candles: bool,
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
        frame.render_widget(Paragraph::new(Line::from(values)), info);

        // The picture, drawn again only when what it shows changed.
        let range = chart::range(shown);
        let (width, height) = media::cell_size();
        let pixels = (
            u32::from(picture.width) * u32::from(width),
            u32::from(picture.height) * u32::from(height),
        );
        let drawn = Drawn {
            key,
            candles,
            last: Some(*last),
            window: (start, count),
            cursor,
            pixels,
        };
        if self.picture.as_ref().is_none_or(|(was, _)| *was != drawn) {
            let plot = Plot {
                bars: shown,
                candles,
                cursor: cursor.map(|at| at - start),
                range,
            };
            // ponytail: draws and sends the whole picture again on each change; keep a picture
            // of the bars and draw only the cursor over it if moving it gets slow.
            self.picture = chart::render(&plot, pixels.0, pixels.1)
                .map(|image| (drawn, Shown::new(image::DynamicImage::ImageRgba8(image))));
        }
        if let Some((_, shown)) = &mut self.picture {
            media::draw(frame, picture, shown);
        }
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
            .block(ui::block(title));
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

    /// The live run: its spec, then its account and open orders beside its equity and log when
    /// there's room, else all four one under the other.
    fn draw_live(&self, frame: &mut Frame, area: Rect) {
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

        let mut points: Vec<(f64, f64)> = (run.equity.iter())
            .map(|&(ts, equity)| (ts as f64, equity))
            .collect();
        if let Some(snap) = &run.snap {
            points.push((snap.at as f64, snap.equity));
        }
        let span = match (points.first(), points.last()) {
            (Some(first), Some(last)) => (last.0 - first.0) / 1e9,
            _ => 0.0,
        };
        ui::line(
            frame,
            curve,
            Line::from(" Equity "),
            &points,
            ui::direction_color(pnl),
            money,
            [format!("{} ago", ago(span)), "now".into()],
        );

        let shown = log.height.saturating_sub(2) as usize;
        let lines: Vec<Line> = (run.log[run.log.len().saturating_sub(shown)..].iter())
            .map(|(line, error)| match error {
                true => Line::styled(line.clone(), Style::new().fg(FALL)),
                false => Line::from(line.clone()),
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).block(ui::block(" Log ")), log);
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
