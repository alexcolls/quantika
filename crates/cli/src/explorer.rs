//! The Explorer pane: Watchlist (live Yahoo quotes), Data (the catalog's series) and Venues (where
//! data comes from and orders go). Each tab is drawn as kalipso's Files pane draws its own: a
//! row of tabs, a row of actions, then the list.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use quantika_core::Interval;
use quantika_core::time::fmt_date;
use quantika_data::SeriesInfo;
use quantika_data::oanda::Env;
use quantika_data::yahoo::{self, Quote};
use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState};

use crate::commands;
use crate::monitor;
use crate::theme::{self, MUTED, RISE};
use crate::ui::{self, TabHits, action_row, tab_line};

pub const TABS: [&str; 3] = ["Watchlist", "Data", "Venues"];
pub const WATCHLIST: usize = 0;
pub const DATA: usize = 1;
pub const VENUES: usize = 2;

/// Where data comes from and orders go: name, venue as symbols are prefixed with it, what it
/// does, and whether it's here yet. The website reads these rows.
const VENUE_ROWS: [(&str, &str, &str, bool); 8] = [
    ("Yahoo Finance", "", "quotes, bars", true),
    ("Binance spot", "binance", "bars, live feed, orders", true),
    (
        "Binance USDⓈ-M",
        "binance-usdm",
        "bars, live feed, orders",
        true,
    ),
    (
        "Hyperliquid perps",
        "hyperliquid",
        "bars, live feed, orders",
        true,
    ),
    (
        "Alpaca US stocks",
        "alpaca",
        "bars, live feed, orders",
        true,
    ),
    (
        "Oanda practice",
        "oanda",
        "bars, live feed, orders, account",
        true,
    ),
    (
        "Oanda live",
        "oanda",
        "bars, live feed, orders, account",
        true,
    ),
    ("IBKR US stocks", "ibkr", "bars, live bars, orders", true),
];

/// The variable with each venue row's key, if it needs one.
const VENUE_KEYS: [&str; 8] = [
    "",
    "QUANTIKA_BINANCE_KEY",
    "QUANTIKA_BINANCE_KEY",
    "QUANTIKA_HYPERLIQUID_SECRET_FILE",
    "QUANTIKA_ALPACA_KEY",
    Env::Practice.token_var(),
    Env::Live.token_var(),
    "",
];

/// The OANDA environment of venue row `at`, if it's one.
fn row_env(at: usize) -> Option<Env> {
    let var = *VENUE_KEYS.get(at)?;
    Env::ALL.into_iter().find(|env| env.token_var() == var)
}

/// What a key or click in the Explorer asks of the app.
pub enum Cmd {
    None,
    /// Chart this symbol in the Monitor, at this timeframe if given, and whether to go there.
    Chart(String, Option<usize>, bool),
    AskWatch,
    Unwatch(String),
    Fetch(String, Interval),
    AskFetch,
    Refresh,
    /// The watchlist's change over a longer timeframe, or a shorter one.
    Timeframe(isize),
    /// A backtest to edit before it runs.
    AskBacktest(String),
    /// The actions that didn't fit their row.
    More,
    /// An OANDA account's tab, in the Monitor.
    Account(Env),
}

#[derive(Default)]
pub struct Explorer {
    pub tab: usize,
    tabs: TabHits,
    pub actions: TabHits,
    pub quotes: Vec<Quote>,
    /// Whether the last request for quotes failed.
    pub offline: bool,
    watch: TableState,
    pub series: Vec<SeriesInfo>,
    data: TableState,
    venues: TableState,
    /// Where the list's first row was drawn, for clicks.
    rows_at: Rect,
}

impl Explorer {
    pub fn set_quotes(&mut self, quotes: Vec<Quote>) {
        self.quotes = quotes;
        clamp(&mut self.watch, self.quotes.len());
    }

    pub fn set_series(&mut self, series: Vec<SeriesInfo>) {
        self.series = series;
        clamp(&mut self.data, self.series.len());
    }

    /// The tab's actions, each its key and name, and the key it presses.
    pub fn actions(&self) -> &'static [(&'static str, KeyCode)] {
        use KeyCode::Char;
        match self.tab {
            WATCHLIST => &[
                ("↵ Chart", KeyCode::Enter),
                ("a Add", Char('a')),
                ("d Remove", Char('d')),
                ("f Fetch", Char('f')),
                ("r Refresh", Char('r')),
                ("→ Longer", KeyCode::Right),
                ("← Shorter", KeyCode::Left),
            ],
            DATA => &[
                ("↵ Chart", KeyCode::Enter),
                ("n New", Char('n')),
                ("f Update", Char('f')),
                ("b Backtest", Char('b')),
            ],
            _ => &[("↵ Account", KeyCode::Enter)],
        }
    }

    /// How many of the tab's actions its row shows, before the … for the rest.
    pub fn actions_shown(&self) -> usize {
        let all = self.actions().len();
        (self.actions.0.iter())
            .filter(|&&(index, _)| index < all)
            .count()
    }

    fn state(&mut self) -> (&mut TableState, usize) {
        match self.tab {
            WATCHLIST => (&mut self.watch, self.quotes.len()),
            DATA => (&mut self.data, self.series.len()),
            _ => (&mut self.venues, VENUE_ROWS.len()),
        }
    }

    fn step(&mut self, by: isize) {
        let (state, len) = self.state();
        if len > 0 {
            let at = state.selected().unwrap_or(0) as isize;
            let at = at.saturating_add(by).clamp(0, len as isize - 1);
            state.select(Some(at as usize));
        }
    }

    pub fn cycle(&mut self, delta: isize) {
        self.tab = (self.tab as isize + delta).rem_euclid(TABS.len() as isize) as usize;
    }

    fn quote(&self) -> Option<&Quote> {
        self.watch.selected().and_then(|at| self.quotes.get(at))
    }

    fn series_at(&self) -> Option<&SeriesInfo> {
        self.data.selected().and_then(|at| self.series.get(at))
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Cmd {
        match (key.modifiers, key.code) {
            (KeyModifiers::SHIFT, KeyCode::Left) => self.cycle(-1),
            (KeyModifiers::SHIFT, KeyCode::Right) => self.cycle(1),
            (_, KeyCode::Up | KeyCode::Char('k')) => self.step(-1),
            (_, KeyCode::Down | KeyCode::Char('j')) => self.step(1),
            (_, KeyCode::PageUp) => self.step(-10),
            (_, KeyCode::PageDown) => self.step(10),
            (_, KeyCode::Home) => self.step(isize::MIN / 2),
            (_, KeyCode::End) => self.step(isize::MAX / 2),
            (_, code) => return self.act(code, true),
        }
        Cmd::None
    }

    /// The tab's action for `code`. `go` says whether a chart takes the focus.
    fn act(&self, code: KeyCode, go: bool) -> Cmd {
        match (self.tab, code) {
            (WATCHLIST, KeyCode::Enter) => self
                .quote()
                .map_or(Cmd::None, |q| Cmd::Chart(q.symbol.clone(), None, go)),
            (WATCHLIST, KeyCode::Char('a')) => Cmd::AskWatch,
            (WATCHLIST, KeyCode::Char('d') | KeyCode::Delete) => self
                .quote()
                .map_or(Cmd::None, |q| Cmd::Unwatch(q.symbol.clone())),
            (WATCHLIST, KeyCode::Char('f')) => self
                .quote()
                .map_or(Cmd::None, |q| Cmd::Fetch(q.symbol.clone(), Interval::D1)),
            (WATCHLIST, KeyCode::Char('r')) => Cmd::Refresh,
            (WATCHLIST, KeyCode::Left | KeyCode::Char('[')) => Cmd::Timeframe(-1),
            (WATCHLIST, KeyCode::Right | KeyCode::Char(']')) => Cmd::Timeframe(1),
            (DATA, KeyCode::Enter) => self.series_at().map_or(Cmd::None, |s| {
                let timeframe = (monitor::TIMEFRAMES.iter())
                    .position(|&(_, interval, factor)| interval == s.interval && factor == 1);
                Cmd::Chart(commands::label(&s.instrument), timeframe, go)
            }),
            (DATA, KeyCode::Char('n')) => Cmd::AskFetch,
            (DATA, KeyCode::Char('f')) => self.series_at().map_or(Cmd::None, |s| {
                Cmd::Fetch(commands::label(&s.instrument), s.interval)
            }),
            (VENUES, KeyCode::Enter) => (self.venues.selected())
                .and_then(row_env)
                .map_or(Cmd::None, Cmd::Account),
            (DATA, KeyCode::Char('b')) => self.series_at().map_or(Cmd::None, |s| {
                Cmd::AskBacktest(format!(
                    "sma_cross --symbols {} --interval {} fast=20 slow=100",
                    commands::label(&s.instrument),
                    s.interval.name()
                ))
            }),
            _ => Cmd::None,
        }
    }

    /// A click on a tab or an action, or on a row, which charts it and keeps the focus here.
    pub fn on_mouse(&mut self, mouse: MouseEvent) -> Cmd {
        match mouse.kind {
            MouseEventKind::ScrollUp => self.step(-1),
            MouseEventKind::ScrollDown => self.step(1),
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(tab) = self.tabs.at(mouse.column, mouse.row) {
                    self.tab = tab;
                } else if let Some(index) = self.actions.at(mouse.column, mouse.row) {
                    return match self.actions().get(index) {
                        Some(&(_, code)) => self.act(code, false),
                        None => Cmd::More,
                    };
                } else if self.rows_at.contains((mouse.column, mouse.row).into()) {
                    let row = (mouse.row - self.rows_at.y) as usize;
                    let (state, len) = self.state();
                    let at = state.offset() + row;
                    if at < len {
                        state.select(Some(at));
                        return self.act(KeyCode::Enter, false);
                    }
                }
            }
            _ => {}
        }
        Cmd::None
    }

    /// `timeframe` is the watchlist's change's, an index into `yahoo::TIMEFRAMES`.
    pub fn draw(&mut self, frame: &mut Frame, area: Rect, focused: bool, timeframe: usize) {
        if area.height < 3 {
            return;
        }
        let (line, hits) = tab_line(&TABS.map(str::to_owned), &[], self.tab, area);
        self.tabs = hits;
        frame.render_widget(Paragraph::new(line), Rect { height: 1, ..area });
        let titles: Vec<&str> = self.actions().iter().map(|(title, _)| *title).collect();
        let row = Rect {
            y: area.y + 1,
            height: 1,
            ..area
        };
        let (buttons, hits) = action_row(&titles, row);
        self.actions = hits;
        frame.render_widget(Paragraph::new(buttons), row);
        let body = Rect {
            y: area.y + 2,
            height: area.height - 2,
            ..area
        };
        self.rows_at = Rect {
            y: body.y + 1,
            height: body.height.saturating_sub(1),
            ..body
        };
        let highlight = match focused {
            true => Style::new()
                .fg(ratatui::style::Color::Black)
                .bg(theme::accent()),
            false => Style::new().add_modifier(Modifier::REVERSED),
        };
        let muted = Style::new().fg(MUTED);
        match self.tab {
            WATCHLIST => {
                let rows = self.quotes.iter().map(|q| {
                    let color = ui::direction_color(f64::from(q.direction()));
                    let dot = match q.open {
                        true => Span::styled("●", Style::new().fg(RISE)),
                        false => Span::styled("○", muted),
                    };
                    Row::new([
                        Cell::from(q.label.clone()),
                        Cell::from(Line::from(q.price_text()).right_aligned()),
                        Cell::from(Line::styled(q.change_text(), color).right_aligned()),
                        Cell::from(dot),
                    ])
                });
                let header = ["", "price", yahoo::TIMEFRAMES[timeframe].0, ""]
                    .map(|h| Cell::from(Line::from(h).right_aligned()));
                let widths = [
                    Constraint::Min(6),
                    Constraint::Length(12),
                    Constraint::Length(9),
                    Constraint::Length(1),
                ];
                let table = Table::new(rows, widths)
                    .header(Row::new(header).style(muted))
                    .row_highlight_style(highlight);
                frame.render_stateful_widget(table, body, &mut self.watch);
                if self.quotes.is_empty() {
                    let text = match self.offline {
                        true => "Yahoo can't be reached. r tries again.",
                        false => "Loading quotes…",
                    };
                    frame.render_widget(Paragraph::new(text).style(muted), self.rows_at);
                }
            }
            DATA => {
                let rows = self.series.iter().map(|s| {
                    Row::new([
                        Cell::from(commands::label(&s.instrument)),
                        Cell::from(s.interval.name()),
                        Cell::from(Line::from(s.count.to_string()).right_aligned()),
                        Cell::from(Span::styled(fmt_date(s.last), muted)),
                    ])
                });
                let header =
                    Row::new(["symbol", "int", "bars", "last"].map(Cell::from)).style(muted);
                let widths = [
                    Constraint::Min(8),
                    Constraint::Length(4),
                    Constraint::Length(7),
                    Constraint::Length(10),
                ];
                let table = Table::new(rows, widths)
                    .header(header)
                    .row_highlight_style(highlight);
                frame.render_stateful_widget(table, body, &mut self.data);
                if self.series.is_empty() {
                    let hint =
                        "No series yet. n fetches one, like SPY, BTC-USD 1h or binance:BTCUSDT 1m.";
                    frame.render_widget(
                        Paragraph::new(hint)
                            .style(muted)
                            .wrap(ratatui::widgets::Wrap { trim: true }),
                        self.rows_at,
                    );
                }
            }
            _ => {
                let rows =
                    (VENUE_ROWS.iter().zip(VENUE_KEYS)).map(|(&(name, _, does, here), var)| {
                        let (dot, state) = match (here, var) {
                            (false, _) => ("○", "phase 4"),
                            (true, "") if self.offline => ("○", "offline"),
                            (true, "") => ("●", "online"),
                            (true, var) if std::env::var_os(var).is_some() => ("●", "keys set"),
                            (true, _) => ("●", "no keys"),
                        };
                        let color = match (here, state) {
                            (true, "online" | "keys set") => RISE,
                            (true, _) => theme::NOTE,
                            (false, _) => MUTED,
                        };
                        Row::new([
                            Cell::from(Span::styled(dot, Style::new().fg(color))),
                            Cell::from(name),
                            Cell::from(Span::styled(does, muted)),
                            Cell::from(Span::styled(state, Style::new().fg(color))),
                        ])
                    });
                let header = Row::new(["", "venue", "does", ""].map(Cell::from)).style(muted);
                let widths = [
                    Constraint::Length(1),
                    Constraint::Length(15),
                    Constraint::Min(10),
                    Constraint::Length(8),
                ];
                let table = Table::new(rows, widths)
                    .header(header)
                    .row_highlight_style(highlight);
                frame.render_stateful_widget(table, body, &mut self.venues);
            }
        }
    }
}

/// Keeps a table's selection within `len` rows.
fn clamp(state: &mut TableState, len: usize) {
    let at = state.selected().unwrap_or(0);
    state.select(Some(at.min(len.saturating_sub(1))));
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantika_core::{AssetClass, Instrument, InstrumentId, Price, Qty};

    fn series(symbol: &str, venue: &str, interval: Interval) -> SeriesInfo {
        SeriesInfo {
            id: 1,
            instrument: Instrument {
                id: InstrumentId(0),
                symbol: symbol.into(),
                venue: venue.into(),
                asset_class: AssetClass::Crypto,
                currency: "USDT".into(),
                tick: Price::from_f64(0.01),
                lot: Qty::from_f64(0.001),
                multiplier: 1,
                name: symbol.into(),
            },
            interval,
            first: 0,
            last: 0,
            count: 10,
            updated_at: 0,
        }
    }

    #[test]
    fn data_rows_chart_at_their_interval_and_prefill_a_backtest() {
        let mut explorer = Explorer {
            tab: DATA,
            ..Explorer::default()
        };
        explorer.set_series(vec![series("BTCUSDT", "binance", Interval::H1)]);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let Cmd::Chart(symbol, timeframe, true) = explorer.on_key(enter) else {
            panic!("Enter charts the series");
        };
        assert_eq!(symbol, "binance:BTCUSDT");
        assert_eq!(timeframe.map(|t| monitor::TIMEFRAMES[t].0), Some("1h"));
        let b = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
        let Cmd::AskBacktest(spec) = explorer.on_key(b) else {
            panic!("b asks for a backtest");
        };
        assert!(
            spec.contains("--symbols binance:BTCUSDT --interval 1h"),
            "{spec}"
        );
        explorer.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(explorer.tab, VENUES);
        explorer.venues.select(Some(6));
        assert!(matches!(explorer.on_key(enter), Cmd::Account(Env::Live)));
        explorer.venues.select(Some(1));
        assert!(
            matches!(explorer.on_key(enter), Cmd::None),
            "Binance has no account tab"
        );
        explorer.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(explorer.tab, WATCHLIST, "round to the first");
        assert!(matches!(explorer.on_key(enter), Cmd::None), "no quote yet");
    }
}
