//! The TUI: Markets (live Yahoo quotes), Data (the catalog's series as candles), Backtest
//! (runs, their numbers, equity and fills) and Live (a live run's account, orders and log).
//! Fetches, backtests and the live run work on threads, each with its own catalog connection,
//! and report back through the event channel.

use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crossterm::event::{Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use quantika_core::num::SCALE;
use quantika_core::time::{fmt_date, now, parse_date};
use quantika_core::{Event, Interval, Order, OrderKind, Price, Qty, Ts};
use quantika_data::yahoo::{self, Quote};
use quantika_data::{Catalog, FillRow, RunInfo, Series, SeriesInfo, Watch};
use quantika_engine::{Ctx, stats};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState};

use crate::commands;
use crate::ui::{self, ACCENT, FALL, MUTED, NOTE};

pub enum Msg {
    Input(TermEvent),
    /// Quotes of a timeframe, or `None` when Yahoo couldn't be reached.
    Quotes(usize, Option<Vec<Quote>>),
    /// A job finished: what to say, and the run it made, if any.
    Done(Result<(String, Option<i64>), String>),
    /// A line for the live log, and whether it's an error.
    Said(String, bool),
    /// The live run's account now.
    Snap(Snapshot),
    /// The live run ended: its report, or why it failed.
    LiveDone(Result<String, String>),
}

const TABS: [&str; 4] = ["Markets", "Data", "Backtest", "Live"];
const MARKETS: usize = 0;
const DATA: usize = 1;
const BACKTEST: usize = 2;
const LIVE: usize = 3;
/// How often quotes refresh.
const EVERY: Duration = Duration::from_secs(60);
/// How often, at most, a busy live run sends its account between fills and bars.
const SNAP_EVERY: Duration = Duration::from_millis(100);
/// How many lines the live log keeps.
const LOG_LINES: usize = 1000;
const LIVE_SPEC: &str = "sma_cross --symbols binance:BTCUSDT --paper fast=20 slow=100";

#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    Watch,
    Fetch,
    Spec,
    Live,
    Mainnet,
}

impl Prompt {
    fn label(self) -> &'static str {
        match self {
            Prompt::Watch => "watch symbol: ",
            Prompt::Fetch => "fetch SYMBOL [interval] [from YYYY-MM-DD]: ",
            Prompt::Spec => "backtest: ",
            Prompt::Live => "live: ",
            Prompt::Mainnet => "--mainnet trades real money. Type yes to start: ",
        }
    }
}

/// A live run's account at a moment, taken on the engine's thread.
pub struct Snapshot {
    equity: f64,
    /// Whether a traded bar just closed, making this a point of the equity curve.
    closed: bool,
    /// How long the last market trade took to reach us, by the two clocks.
    lag: Option<Ts>,
    holdings: Vec<Holding>,
    orders: Vec<(String, Order)>,
}

struct Holding {
    symbol: String,
    qty: Qty,
    entry: Price,
    /// The quote's middle, or the last close before a quote came.
    mark: f64,
    pnl: f64,
}

impl Snapshot {
    fn of(ctx: &Ctx, closed: bool, lag: Option<Ts>) -> Snapshot {
        let holdings = (ctx.traded().iter())
            .map(|&id| {
                let instrument = ctx.instrument(id);
                let (qty, entry) = (ctx.position(id), ctx.entry(id));
                let mark = match ctx.quote(id) {
                    Some(quote) => (quote.bid.to_f64() + quote.ask.to_f64()) / 2.0,
                    None => ctx.bars(id).last().map_or(0.0, |bar| bar.close.to_f64()),
                };
                let pnl = match qty.is_zero() {
                    true => 0.0,
                    false => (mark - entry.to_f64()) * qty.to_f64() * instrument.multiplier as f64,
                };
                Holding {
                    symbol: instrument.symbol.clone(),
                    qty,
                    entry,
                    mark,
                    pnl,
                }
            })
            .collect();
        let orders = (ctx.traded().iter())
            .flat_map(|&id| {
                let symbol = &ctx.instrument(id).symbol;
                ctx.open_orders(id).iter().map(|o| (symbol.clone(), *o))
            })
            .collect();
        Snapshot {
            equity: ctx.equity(),
            closed,
            lag,
            holdings,
            orders,
        }
    }
}

/// The live run this app started, and what it has said.
struct LiveRun {
    spec: String,
    stop: Arc<AtomicBool>,
    started: Instant,
    running: bool,
    snap: Option<Snapshot>,
    /// The first snapshot's equity: the cash the run started with.
    start: Option<f64>,
    /// Equity at each traded bar's close.
    equity: Vec<(f64, f64)>,
    log: Vec<(String, bool)>,
}

impl LiveRun {
    fn say(&mut self, line: String, error: bool) {
        self.log.push((line, error));
        if self.log.len() > LOG_LINES * 2 {
            self.log.drain(..LOG_LINES);
        }
    }
}

type RunView = (i64, Vec<(Ts, f64)>, Vec<FillRow>);

pub struct App {
    catalog: Catalog,
    home: PathBuf,
    tx: Sender<Msg>,
    pub quit: bool,
    /// Quit once the live run has stopped.
    quitting: bool,
    pub dirty: bool,
    tab: usize,
    /// The last message, and whether it was an error.
    status: (String, bool),
    /// The job running, if one is.
    busy: Option<String>,
    input: Option<(Prompt, String)>,

    watch: Arc<Mutex<Vec<Watch>>>,
    timeframe: Arc<AtomicUsize>,
    watcher: Thread,
    quotes: Vec<Quote>,
    /// Whether the last quote request failed.
    offline: bool,
    market: TableState,

    series: Vec<SeriesInfo>,
    data: TableState,
    /// The selected series' bars: its instrument id, interval and map.
    bars: Option<(i64, Interval, Series)>,

    /// The next backtest to run, as the command line takes it.
    spec: String,
    runs: Vec<RunInfo>,
    run: TableState,
    /// The selected run's id, equity curve and fills.
    view: Option<RunView>,

    /// The next live run, as the command line takes it.
    live_spec: String,
    live: Option<LiveRun>,
}

impl App {
    pub fn new(catalog: Catalog, tx: Sender<Msg>) -> App {
        let notes = tx.clone();
        quantika_data::send_notes(move |text| drop(notes.send(Msg::Said(text, true))));
        let watch = Arc::new(Mutex::new(catalog.watchlist().unwrap_or_default()));
        let timeframe = Arc::new(AtomicUsize::new(yahoo::D1));
        let watcher = watch_quotes(tx.clone(), watch.clone(), timeframe.clone());
        let mut app = App {
            home: catalog.home().to_owned(),
            catalog,
            tx,
            quit: false,
            quitting: false,
            dirty: true,
            tab: MARKETS,
            status: (String::new(), false),
            busy: None,
            input: None,
            watch,
            timeframe,
            watcher,
            quotes: Vec::new(),
            offline: false,
            market: TableState::default().with_selected(Some(0)),
            series: Vec::new(),
            data: TableState::default().with_selected(Some(0)),
            bars: None,
            spec: String::new(),
            runs: Vec::new(),
            run: TableState::default().with_selected(Some(0)),
            view: None,
            live_spec: LIVE_SPEC.into(),
            live: None,
        };
        app.reload();
        let daily: Vec<_> = (app.series.iter())
            .filter(|s| s.interval == Interval::D1)
            .map(|s| commands::label(&s.instrument))
            .take(3)
            .collect();
        app.spec = match (app.runs.first(), daily.is_empty()) {
            (Some(run), _) => run.spec.clone(),
            (None, false) => format!("sma_cross --symbols {} fast=20 slow=100", daily.join(",")),
            (None, true) => "sma_cross --symbols SPY fast=20 slow=100".into(),
        };
        app
    }

    /// Reads the catalog's series and runs again.
    fn reload(&mut self) {
        match (self.catalog.series(), self.catalog.runs()) {
            (Ok(series), Ok(runs)) => (self.series, self.runs) = (series, runs),
            (Err(err), _) | (_, Err(err)) => self.say(format!("catalog: {err}"), true),
        }
        clamp(&mut self.data, self.series.len());
        clamp(&mut self.run, self.runs.len());
    }

    fn say(&mut self, message: String, error: bool) {
        self.status = (message, error);
    }

    pub fn handle(&mut self, msg: Msg) {
        self.dirty = true;
        match msg {
            Msg::Input(TermEvent::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Msg::Input(_) => {}
            Msg::Quotes(timeframe, quotes) => {
                if timeframe != self.timeframe.load(Ordering::Relaxed) {
                    return; // Asked for before the timeframe changed.
                }
                self.offline = quotes.is_none();
                if let Some(quotes) = quotes {
                    self.quotes = quotes;
                    clamp(&mut self.market, self.quotes.len());
                }
            }
            Msg::Done(result) => {
                self.busy = None;
                self.reload();
                match result {
                    Ok((message, run)) => {
                        self.say(message, false);
                        if let Some(id) = run {
                            self.tab = BACKTEST;
                            let at = self.runs.iter().position(|r| r.id == id);
                            self.run.select(at.or(Some(0)));
                        }
                    }
                    Err(err) => self.say(err, true),
                }
            }
            Msg::Said(line, error) => match &mut self.live {
                Some(run) => run.say(line, error),
                None => self.say(line, error),
            },
            Msg::Snap(snap) => {
                if let Some(run) = &mut self.live {
                    run.start.get_or_insert(snap.equity);
                    if snap.closed {
                        run.equity.push((now() as f64, snap.equity));
                    }
                    run.snap = Some(snap);
                }
            }
            Msg::LiveDone(result) => {
                self.reload();
                let said = match &result {
                    Ok(_) => ("the live run stopped and was kept".to_owned(), false),
                    Err(err) => (format!("live: {err}"), true),
                };
                if let Some(run) = &mut self.live {
                    run.running = false;
                    match result {
                        Ok(report) => (report.lines()).for_each(|l| run.say(l.to_owned(), false)),
                        Err(err) => run.say(err, true),
                    }
                }
                self.say(said.0, said.1);
                self.quit |= self.quitting;
            }
        }
    }

    fn live_running(&self) -> bool {
        self.live.as_ref().is_some_and(|run| run.running)
    }

    fn key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if let Some((_, text)) = &mut self.input {
            match key.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    if let Some((prompt, text)) = self.input.take() {
                        self.submit(prompt, text.trim().to_owned());
                    }
                }
                KeyCode::Backspace => drop(text.pop()),
                KeyCode::Char('c') if ctrl => self.input = None,
                KeyCode::Char(c) if !ctrl && !alt => text.push(c),
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('c') if ctrl => self.close(),
            KeyCode::Char('q') => self.close(),
            KeyCode::Tab => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::BackTab => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Right if alt => self.tab = (self.tab + 1) % TABS.len(),
            KeyCode::Left if alt => self.tab = (self.tab + TABS.len() - 1) % TABS.len(),
            KeyCode::Char(c @ '1'..='4') => self.tab = c as usize - '1' as usize,
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::PageUp => self.step(-10),
            KeyCode::PageDown => self.step(10),
            KeyCode::Home => self.step(isize::MIN / 2),
            KeyCode::End => self.step(isize::MAX / 2),
            code => match self.tab {
                MARKETS => self.markets_key(code),
                DATA => self.data_key(code),
                BACKTEST => self.backtest_key(code),
                _ => self.live_key(code),
            },
        }
    }

    /// Quits, once a live run has stopped and been kept. Asked twice, quits at once.
    fn close(&mut self) {
        match &self.live {
            Some(run) if run.running && !self.quitting => {
                run.stop.store(true, Ordering::Relaxed);
                self.quitting = true;
                self.say(
                    "stopping the live run, then quitting; q again quits now".into(),
                    false,
                );
            }
            _ => self.quit = true,
        }
    }

    fn step(&mut self, by: isize) {
        let (state, len) = match self.tab {
            MARKETS => (&mut self.market, self.quotes.len()),
            DATA => (&mut self.data, self.series.len()),
            BACKTEST => (&mut self.run, self.runs.len()),
            _ => return,
        };
        if len > 0 {
            let at = state.selected().unwrap_or(0) as isize;
            state.select(Some(
                at.saturating_add(by).clamp(0, len as isize - 1) as usize
            ));
        }
    }

    fn markets_key(&mut self, code: KeyCode) {
        let selected = self
            .market
            .selected()
            .and_then(|at| self.quotes.get(at))
            .map(|q| q.symbol.clone());
        match code {
            KeyCode::Left | KeyCode::Char('[') => self.set_timeframe(-1),
            KeyCode::Right | KeyCode::Char(']') => self.set_timeframe(1),
            KeyCode::Char('a') => self.input = Some((Prompt::Watch, String::new())),
            KeyCode::Char('r') => self.watcher.unpark(),
            KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(symbol) = selected {
                    if let Err(err) = self.catalog.remove_watch(&symbol) {
                        return self.say(err.to_string(), true);
                    }
                    self.quotes.retain(|q| q.symbol != symbol);
                    clamp(&mut self.market, self.quotes.len());
                    self.watchlist_changed();
                    self.say(format!("{symbol} is off the watchlist"), false);
                }
            }
            KeyCode::Char('f') => {
                if let Some(symbol) = selected {
                    self.fetch(symbol, Interval::D1, None);
                }
            }
            _ => {}
        }
    }

    fn data_key(&mut self, code: KeyCode) {
        let selected = self
            .data
            .selected()
            .and_then(|at| self.series.get(at))
            .cloned();
        match code {
            KeyCode::Char('n') => self.input = Some((Prompt::Fetch, String::new())),
            KeyCode::Char('f') => {
                if let Some(s) = selected {
                    self.fetch(commands::label(&s.instrument), s.interval, None);
                }
            }
            KeyCode::Char('b') | KeyCode::Enter => {
                if let Some(s) = selected {
                    self.spec = format!(
                        "sma_cross --symbols {} --interval {} fast=20 slow=100",
                        commands::label(&s.instrument),
                        s.interval.name()
                    );
                    self.tab = BACKTEST;
                }
            }
            _ => {}
        }
    }

    fn backtest_key(&mut self, code: KeyCode) {
        let selected = self
            .run
            .selected()
            .and_then(|at| self.runs.get(at))
            .cloned();
        match code {
            KeyCode::Char('e') => self.input = Some((Prompt::Spec, self.spec.clone())),
            KeyCode::Char('r') | KeyCode::Enter => self.backtest(),
            KeyCode::Char('c') => {
                if let Some(run) = selected {
                    self.spec = run.spec;
                }
            }
            KeyCode::Char('x') | KeyCode::Delete => {
                if let Some(run) = selected {
                    match self.catalog.delete_run(run.id) {
                        Ok(()) => self.say(format!("run #{} deleted", run.id), false),
                        Err(err) => self.say(err.to_string(), true),
                    }
                    self.reload();
                }
            }
            _ => {}
        }
    }

    fn live_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('e') => self.input = Some((Prompt::Live, self.live_spec.clone())),
            KeyCode::Char('r') | KeyCode::Enter => self.go_live(false),
            KeyCode::Char('s') => match &self.live {
                Some(run) if run.running => {
                    run.stop.store(true, Ordering::Relaxed);
                    self.say("stopping the live run".into(), false);
                }
                _ => self.say("no live run to stop".into(), true),
            },
            _ => {}
        }
    }

    fn set_timeframe(&mut self, by: isize) {
        let now = self.timeframe.load(Ordering::Relaxed) as isize;
        let next = (now + by).clamp(0, yahoo::TIMEFRAMES.len() as isize - 1) as usize;
        if next as isize != now {
            self.timeframe.store(next, Ordering::Relaxed);
            self.watcher.unpark();
        }
    }

    fn watchlist_changed(&mut self) {
        let list = self.catalog.watchlist().unwrap_or_default();
        *self
            .watch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = list;
        self.watcher.unpark();
    }

    fn submit(&mut self, prompt: Prompt, text: String) {
        if text.is_empty() {
            return;
        }
        match prompt {
            Prompt::Watch => {
                let symbol = text.to_uppercase();
                let watch = Watch {
                    label: symbol.clone(),
                    name: symbol.clone(),
                    symbol,
                };
                match self.catalog.add_watch(&watch) {
                    Ok(()) => self.say(format!("watching {}", watch.symbol), false),
                    Err(err) => self.say(err.to_string(), true),
                }
                self.watchlist_changed();
            }
            Prompt::Fetch => {
                let words: Vec<&str> = text.split_whitespace().collect();
                let interval = match words.get(1) {
                    Some(name) => match Interval::parse(name) {
                        Some(interval) => interval,
                        None => return self.say(format!("no interval {name}"), true),
                    },
                    None => Interval::D1,
                };
                let from = match words.get(2) {
                    Some(date) => match parse_date(date) {
                        Some(ts) => Some(ts),
                        None => return self.say(format!("{date} isn't a YYYY-MM-DD date"), true),
                    },
                    None => None,
                };
                self.fetch(words[0].to_uppercase(), interval, from);
            }
            Prompt::Spec => {
                self.spec = text;
                self.backtest();
            }
            Prompt::Live => {
                self.live_spec = text;
                self.go_live(false);
            }
            Prompt::Mainnet if text == "yes" => self.go_live(true),
            Prompt::Mainnet => self.say("not started".into(), false),
        }
    }

    /// Runs `work` on a worker thread with its own catalog, unless a job is running already.
    fn start(
        &mut self,
        label: String,
        work: impl FnOnce(&Catalog) -> Result<(String, Option<i64>), String> + Send + 'static,
    ) {
        if let Some(busy) = &self.busy {
            return self.say(format!("still {busy}"), true);
        }
        self.busy = Some(label);
        let (home, tx) = (self.home.clone(), self.tx.clone());
        thread::spawn(move || {
            let result = Catalog::open(&home)
                .map_err(|err| err.to_string())
                .and_then(|catalog| work(&catalog));
            // The app may have quit meanwhile: then nobody needs the answer.
            let _ = tx.send(Msg::Done(result));
        });
    }

    fn fetch(&mut self, symbol: String, interval: Interval, from: Option<Ts>) {
        let label = format!("fetching {symbol} {}", interval.name());
        self.start(label, move |catalog| {
            commands::fetch(catalog, &symbol, interval, from).map(|said| (said, None))
        });
        self.tab = DATA;
    }

    fn backtest(&mut self) {
        let words: Vec<String> = self.spec.split_whitespace().map(str::to_owned).collect();
        let label = format!("running {}", words.first().map_or("", String::as_str));
        self.start(label, move |catalog| {
            let ran = commands::backtest(catalog, &words)?;
            let metric = |name| {
                ran.report
                    .metrics
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map_or(f64::NAN, |m| m.1)
            };
            let said = format!(
                "run #{}: return {}, sharpe {}, max drawdown {}, {} events in {:.1} ms",
                ran.id,
                stats::format("total_return", metric("total_return")),
                stats::format("sharpe", metric("sharpe")),
                stats::format("max_drawdown", metric("max_drawdown")),
                ran.report.events,
                ran.elapsed.as_secs_f64() * 1000.0
            );
            Ok((said, Some(ran.id)))
        });
    }

    /// Starts the live run `live_spec` describes on its own thread, unless one runs. A mainnet
    /// run starts once `confirmed`.
    ///
    /// ponytail: the run lives in this process, so quitting the app stops it. The daemon
    /// will keep runs going without the app, which will then attach to it.
    fn go_live(&mut self, confirmed: bool) {
        if self.live_running() {
            return self.say("a live run is going: s stops it".into(), true);
        }
        let words: Vec<String> = (self.live_spec.split_whitespace())
            .map(str::to_owned)
            .collect();
        if !confirmed && words.iter().any(|word| word == "--mainnet") {
            self.input = Some((Prompt::Mainnet, String::new()));
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.live = Some(LiveRun {
            spec: self.live_spec.clone(),
            stop: stop.clone(),
            started: Instant::now(),
            running: true,
            snap: None,
            start: None,
            equity: Vec::new(),
            log: Vec::new(),
        });
        self.tab = LIVE;
        self.say("starting the live run".into(), false);
        let (home, tx) = (self.home.clone(), self.tx.clone());
        thread::spawn(move || {
            let (said, snaps) = (tx.clone(), tx.clone());
            let (mut lag, mut sent) = (None, None::<Instant>);
            let run = || {
                let catalog = Catalog::open(&home).map_err(|err| err.to_string())?;
                commands::live(
                    &catalog,
                    &words,
                    &stop,
                    &mut |line| drop(said.send(Msg::Said(line, false))),
                    &mut |ctx, event| {
                        if let Some(Event::Trade { trade, .. }) = event {
                            lag = Some(now() - trade.ts);
                        }
                        let closed = matches!(event, Some(Event::Bar { id, .. }) if ctx.traded().contains(id));
                        let news = closed
                            || matches!(event, None | Some(Event::Fill(_) | Event::Closed { .. }));
                        if news || sent.is_none_or(|at| at.elapsed() >= SNAP_EVERY) {
                            sent = Some(Instant::now());
                            let _ = snaps.send(Msg::Snap(Snapshot::of(ctx, closed, lag)));
                        }
                    },
                )
            };
            // A panic here would otherwise leave the tab saying the run goes on.
            let result = panic::catch_unwind(AssertUnwindSafe(run))
                .unwrap_or_else(|_| Err("the live run crashed".into()));
            let _ = tx.send(Msg::LiveDone(result));
        });
    }

    // --- Drawing ---

    pub fn draw(&mut self, frame: &mut Frame) {
        let [top, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        let mut title = vec![Span::styled(
            " ◆ quantika ",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )];
        title.extend(ui::tabs(&TABS, self.tab).spans);
        frame.render_widget(Line::from(title), top);
        if let Some(busy) = &self.busy {
            let busy = Line::styled(format!("⟳ {busy}… "), Style::new().fg(NOTE)).right_aligned();
            frame.render_widget(busy, top);
        }
        match self.tab {
            MARKETS => self.draw_markets(frame, body),
            DATA => self.draw_data(frame, body),
            BACKTEST => self.draw_backtest(frame, body),
            _ => self.draw_live(frame, body),
        }
        self.draw_footer(frame, foot);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        if let Some((prompt, text)) = &self.input {
            let line = Line::from(vec![
                Span::styled(
                    format!(" {}", prompt.label()),
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(text.clone()),
                Span::styled("█", Style::new().fg(ACCENT)),
                Span::styled("   enter ok · esc cancel", Style::new().fg(MUTED)),
            ]);
            frame.render_widget(line, area);
            return;
        }
        let keys: &[(&str, &str)] = match self.tab {
            MARKETS => &[
                ("←→", "timeframe"),
                ("a", "add"),
                ("d", "remove"),
                ("f", "fetch daily"),
                ("r", "refresh"),
            ],
            DATA => &[("n", "new fetch"), ("f", "update"), ("b", "backtest it")],
            BACKTEST => &[
                ("e", "edit"),
                ("enter", "run"),
                ("c", "copy run"),
                ("x", "delete"),
            ],
            _ => &[("e", "edit"), ("enter", "start"), ("s", "stop")],
        };
        let mut line = ui::keys(keys);
        line.spans
            .extend(ui::keys(&[("tab", "next tab"), ("q", "quit")]).spans);
        let (message, error) = &self.status;
        let width = (message.chars().count() as u16 + 1).min(area.width / 2);
        let [left, right] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).areas(area);
        frame.render_widget(line, left);
        let color = if *error { FALL } else { MUTED };
        frame.render_widget(
            Line::styled(message.clone(), Style::new().fg(color)).right_aligned(),
            right,
        );
    }

    fn draw_markets(&mut self, frame: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Length(42), Constraint::Min(20)]).areas(area);
        let timeframe = self.timeframe.load(Ordering::Relaxed);
        let tf = yahoo::TIMEFRAMES[timeframe].0;
        let rows = self.quotes.iter().map(|q| {
            let color = ui::direction_color(f64::from(q.direction()));
            let dot = if q.open {
                Span::styled("●", Style::new().fg(ui::RISE))
            } else {
                Span::styled("○", Style::new().fg(MUTED))
            };
            Row::new([
                Cell::from(q.label.clone()),
                Cell::from(Line::from(q.price_text()).right_aligned()),
                Cell::from(Line::styled(q.change_text(), Style::new().fg(color)).right_aligned()),
                Cell::from(dot),
            ])
        });
        let title = match (self.quotes.is_empty(), self.offline) {
            (true, false) => " Markets · loading… ".to_owned(),
            (_, true) => " Markets · offline ".to_owned(),
            (false, false) => format!(" Markets · {} ", self.quotes.len()),
        };
        let header = Row::new([
            Cell::from(""),
            Cell::from(Line::from("price").right_aligned()),
            Cell::from(Line::from(tf).right_aligned()),
            Cell::from(""),
        ]);
        let table = Table::new(
            rows,
            [
                Constraint::Length(10),
                Constraint::Length(14),
                Constraint::Length(10),
                Constraint::Length(1),
            ],
        )
        .header(header.style(Style::new().fg(MUTED)))
        .block(ui::block(title))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(table, left, &mut self.market);

        let [tabs, chart] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(3)]).areas(right);
        let labels: Vec<&str> = yahoo::TIMEFRAMES.iter().map(|t| t.0).collect();
        frame.render_widget(ui::tabs(&labels, timeframe), tabs);
        let Some(quote) = self.market.selected().and_then(|at| self.quotes.get(at)) else {
            frame.render_widget(ui::block(" Chart "), chart);
            return;
        };
        let span = match (quote.chart.first(), quote.chart.last()) {
            (Some(first), Some(last)) => last.0 - first.0,
            _ => 0.0,
        };
        let title = Line::from(vec![
            Span::raw(format!(" {} · {} · {tf} ", quote.name, quote.symbol)),
            Span::styled(
                format!("{} ", quote.change_text()),
                Style::new().fg(ui::direction_color(f64::from(quote.direction()))),
            ),
        ]);
        let color = ui::direction_color(f64::from(quote.direction()));
        ui::line(
            frame,
            chart,
            title,
            &quote.chart,
            color,
            |p| quote.format(p),
            [format!("{} ago", ago(span)), "now".into()],
        );
    }

    fn draw_data(&mut self, frame: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Length(68), Constraint::Min(20)]).areas(area);
        if self.series.is_empty() {
            let hint =
                Paragraph::new("No series yet. Press n to fetch one, like SPY or BTC-USD 1h.")
                    .style(Style::new().fg(MUTED));
            frame.render_widget(hint.block(ui::block(" Series ")), left);
            frame.render_widget(ui::block(" Candles "), right);
            return;
        }
        let rows = self.series.iter().map(|s| {
            Row::new([
                Cell::from(commands::label(&s.instrument)),
                Cell::from(s.interval.name()),
                Cell::from(Line::from(s.count.to_string()).right_aligned()),
                Cell::from(fmt_date(s.first)),
                Cell::from(fmt_date(s.last)),
                Cell::from(Span::styled(
                    s.instrument.currency.clone(),
                    Style::new().fg(MUTED),
                )),
            ])
        });
        let header = Row::new(["symbol", "int", "bars", "first", "last", "ccy"].map(Cell::from))
            .style(Style::new().fg(MUTED));
        let widths = [20, 4, 7, 10, 10, 4].map(Constraint::Length);
        let table = Table::new(rows, widths)
            .header(header)
            .block(ui::block(format!(" Series · {} ", self.series.len())))
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(table, left, &mut self.data);

        let Some(selected) = self
            .data
            .selected()
            .and_then(|at| self.series.get(at))
            .cloned()
        else {
            return;
        };
        let current = matches!(&self.bars, Some((id, interval, _)) if *id == selected.id && *interval == selected.interval);
        if !current {
            self.bars = (self
                .catalog
                .open_series(selected.id, selected.interval)
                .ok())
            .map(|map| (selected.id, selected.interval, map));
        }
        let bars = self.bars.as_ref().map_or(&[][..], |(_, _, map)| map.bars());
        let decimals = decimals(selected.instrument.tick);
        let last = bars
            .last()
            .map(|bar| quantika_data::yahoo::format_price(bar.close.to_f64(), decimals));
        let title = format!(
            " {} {} · {} · last {} on {} ",
            commands::label(&selected.instrument),
            selected.interval.name(),
            selected.instrument.name,
            last.unwrap_or_default(),
            fmt_date(selected.last)
        );
        ui::candles(frame, right, Line::from(title), bars, decimals);
    }

    fn draw_backtest(&mut self, frame: &mut Frame, area: Rect) {
        let [spec, rest] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);
        let names: Vec<String> = quantika_strategies::ALL
            .iter()
            .map(|e| format!("{} {}", e.name, e.usage()).trim().to_owned())
            .collect();
        let block = ui::block(" Next run ").title_bottom(Line::styled(
            format!(" strategies: {} ", names.join(" · ")),
            Style::new().fg(MUTED),
        ));
        frame.render_widget(Paragraph::new(self.spec.clone()).block(block), spec);

        let [list, view] =
            Layout::horizontal([Constraint::Length(50), Constraint::Min(30)]).areas(rest);
        let metric = |run: &RunInfo, name: &str| {
            run.metrics
                .iter()
                .find(|(n, _)| n == name)
                .map_or(f64::NAN, |m| m.1)
        };
        let rows = self.runs.iter().map(|run| {
            let total = metric(run, "total_return");
            Row::new([
                Cell::from(format!("#{}", run.id)),
                Cell::from(run.strategy.clone()),
                Cell::from(
                    Line::styled(
                        stats::format("total_return", total),
                        Style::new().fg(ui::direction_color(total)),
                    )
                    .right_aligned(),
                ),
                Cell::from(
                    Line::from(stats::format("sharpe", metric(run, "sharpe"))).right_aligned(),
                ),
                Cell::from(
                    Line::from(stats::format("max_drawdown", metric(run, "max_drawdown")))
                        .right_aligned(),
                ),
            ])
        });
        let header = Row::new(
            ["run", "strategy", "return", "sharpe", "max dd"]
                .map(|h| Cell::from(Line::from(h).right_aligned())),
        )
        .style(Style::new().fg(MUTED));
        let table = Table::new(rows, [5, 10, 10, 7, 9].map(Constraint::Length))
            .header(header)
            .block(ui::block(format!(" Runs · {} ", self.runs.len())))
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        frame.render_stateful_widget(table, list, &mut self.run);

        let Some(run) = self
            .run
            .selected()
            .and_then(|at| self.runs.get(at))
            .cloned()
        else {
            let hint = Paragraph::new("No runs yet. Press e to write one, enter to run it.")
                .style(Style::new().fg(MUTED));
            frame.render_widget(hint.block(ui::block(" Run ")), view);
            return;
        };
        if self.view.as_ref().is_none_or(|(id, ..)| *id != run.id) {
            let equity = self.catalog.run_equity(run.id).unwrap_or_default();
            let fills = self.catalog.run_fills(run.id).unwrap_or_default();
            self.view = Some((run.id, equity, fills));
        }
        let Some((_, equity, fills)) = &self.view else {
            return;
        };
        let half = run.metrics.len().div_ceil(2) as u16;
        let [top, curve, drawdown] = Layout::vertical([
            Constraint::Length(half + 2),
            Constraint::Min(6),
            Constraint::Length(8),
        ])
        .areas(view);
        let [numbers, trades] =
            Layout::horizontal([Constraint::Length(58), Constraint::Min(20)]).areas(top);

        let pairs: Vec<_> = run
            .metrics
            .iter()
            .map(|(name, value)| (name.replace('_', " "), stats::format(name, *value)))
            .collect();
        let (first, second) = pairs.split_at(half as usize);
        let rows = (0..first.len()).map(|i| {
            let cell = |pair: Option<&(String, String)>| match pair {
                Some((name, value)) => [
                    Cell::from(Span::styled(name.clone(), Style::new().fg(MUTED))),
                    Cell::from(Line::from(value.clone()).right_aligned()),
                ],
                None => [Cell::from(""), Cell::from("")],
            };
            let [a, b] = cell(first.get(i));
            let [c, d] = cell(second.get(i));
            Row::new([a, b, c, d])
        });
        let table = Table::new(rows, [18, 9, 17, 9].map(Constraint::Length))
            .column_spacing(1)
            .block(ui::block(format!(
                " #{} · {} to {} ",
                run.id,
                fmt_date(run.from),
                fmt_date(run.to)
            )));
        frame.render_widget(table, numbers);

        let rows = fills.iter().rev().map(|f| {
            let color = if f.side == "buy" { ui::RISE } else { FALL };
            Row::new([
                Cell::from(fmt_date(f.ts)),
                Cell::from(f.symbol.clone()),
                Cell::from(Span::styled(f.side.clone(), Style::new().fg(color))),
                Cell::from(Line::from(short(f.qty.to_f64())).right_aligned()),
                Cell::from(Line::from(short(f.price.to_f64())).right_aligned()),
            ])
        });
        let table = Table::new(rows, [10, 9, 4, 10, 11].map(Constraint::Length))
            .block(ui::block(format!(" Fills · {} ", fills.len())));
        frame.render_widget(table, trades);

        let points: Vec<(f64, f64)> = equity
            .iter()
            .map(|&(ts, value)| (ts as f64, value))
            .collect();
        let dates = match (equity.first(), equity.last()) {
            (Some(first), Some(last)) => [fmt_date(first.0), fmt_date(last.0)],
            _ => [String::new(), String::new()],
        };
        let total = metric(&run, "total_return");
        let title = Line::from(format!(" Equity · {} ", run.spec));
        ui::line(
            frame,
            curve,
            title,
            &points,
            ui::direction_color(total),
            |v| quantika_data::yahoo::format_price(v, 0),
            dates.clone(),
        );
        let mut peak = f64::MIN;
        let under: Vec<(f64, f64)> = (points.iter())
            .map(|&(x, value)| {
                peak = peak.max(value);
                (
                    x,
                    if peak > 0.0 {
                        (value / peak - 1.0) * 100.0
                    } else {
                        0.0
                    },
                )
            })
            .collect();
        ui::line(
            frame,
            drawdown,
            Line::from(" Drawdown "),
            &under,
            FALL,
            |v| format!("{v:.1}%"),
            dates,
        );
    }

    fn draw_live(&mut self, frame: &mut Frame, area: Rect) {
        let [spec, rest] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);
        let hint = Line::styled(
            " --paper fills on the simulator · Binance's testnet otherwise, or --mainnet ",
            Style::new().fg(MUTED),
        );
        let Some(run) = &self.live else {
            let block = ui::block(" Next live run ").title_bottom(hint);
            frame.render_widget(Paragraph::new(self.live_spec.clone()).block(block), spec);
            let hint = Paragraph::new(
                "No live run yet. Press e to write one, enter to start it. A testnet run \
                 needs QUANTIKA_BINANCE_KEY and QUANTIKA_BINANCE_SECRET_FILE.",
            )
            .style(Style::new().fg(MUTED));
            frame.render_widget(hint.block(ui::block(" Live ")), rest);
            return;
        };

        let mut title = vec![Span::raw(" Live · ")];
        title.push(match run.running {
            true => Span::styled(
                format!("running {}", ago(run.started.elapsed().as_secs_f64())),
                Style::new().fg(ui::RISE),
            ),
            false => Span::styled("stopped", Style::new().fg(MUTED)),
        });
        if let Some(lag) = run.snap.as_ref().and_then(|snap| snap.lag) {
            title.push(Span::raw(format!(" · lag {} ms", lag / 1_000_000)));
        }
        title.push(Span::raw(" "));
        let block = ui::block(Line::from(title)).title_bottom(hint);
        let text = match run.running {
            true => run.spec.clone(),
            false => self.live_spec.clone(),
        };
        frame.render_widget(Paragraph::new(text).block(block), spec);

        let [left, right] =
            Layout::horizontal([Constraint::Length(68), Constraint::Min(30)]).areas(rest);
        let [account, orders] =
            Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(left);
        let [curve, log] =
            Layout::vertical([Constraint::Percentage(50), Constraint::Min(5)]).areas(right);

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
        let holdings = run.snap.as_ref().map_or(&[][..], |snap| &snap.holdings);
        let rows = holdings.iter().map(|h| {
            Row::new([
                Cell::from(h.symbol.clone()),
                Cell::from(Line::from(short(h.qty.to_f64())).right_aligned()),
                Cell::from(match h.qty.is_zero() {
                    true => Line::default(),
                    false => Line::from(short(h.entry.to_f64())).right_aligned(),
                }),
                Cell::from(Line::from(short(h.mark)).right_aligned()),
                Cell::from(
                    Line::styled(money(h.pnl), Style::new().fg(ui::direction_color(h.pnl)))
                        .right_aligned(),
                ),
            ])
        });
        let header = Row::new(
            ["", "position", "entry", "mark", "P&L"]
                .map(|h| Cell::from(Line::from(h).right_aligned())),
        )
        .style(Style::new().fg(MUTED));
        let table = Table::new(rows, [14, 12, 12, 12, 11].map(Constraint::Length))
            .header(header)
            .block(ui::block(title));
        frame.render_widget(table, account);

        let open = run.snap.as_ref().map_or(&[][..], |snap| &snap.orders);
        let rows = open.iter().map(|(symbol, order)| {
            let color = if order.side.sign() > 0 {
                ui::RISE
            } else {
                FALL
            };
            let kind = match order.kind {
                OrderKind::Market => "market".to_owned(),
                OrderKind::Limit(price) => format!("limit {}", short(price.to_f64())),
                OrderKind::Stop(price) => format!("stop {}", short(price.to_f64())),
            };
            Row::new([
                Cell::from(format!("#{}", order.id.0)),
                Cell::from(symbol.clone()),
                Cell::from(Span::styled(order.side.name(), Style::new().fg(color))),
                Cell::from(Line::from(short(order.qty.to_f64())).right_aligned()),
                Cell::from(kind),
            ])
        });
        let table = Table::new(rows, [6, 14, 4, 12, 20].map(Constraint::Length))
            .block(ui::block(format!(" Open orders · {} ", open.len())));
        frame.render_widget(table, orders);

        let mut points = run.equity.clone();
        if let Some(snap) = &run.snap {
            points.push((now() as f64, snap.equity));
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

/// Fetches the watchlist's quotes now and every [`EVERY`], or at once when unparked.
fn watch_quotes(
    tx: Sender<Msg>,
    watch: Arc<Mutex<Vec<Watch>>>,
    timeframe: Arc<AtomicUsize>,
) -> Thread {
    let watcher = thread::spawn(move || {
        loop {
            let list = watch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let at = timeframe.load(Ordering::Relaxed);
            if tx.send(Msg::Quotes(at, yahoo::quotes(&list, at))).is_err() {
                break; // The app quit.
            }
            thread::park_timeout(EVERY);
        }
    });
    watcher.thread().clone()
}

/// Keeps a table's selection within `len` rows.
fn clamp(state: &mut TableState, len: usize) {
    let at = state.selected().unwrap_or(0);
    state.select(Some(at.min(len.saturating_sub(1))));
}

/// How many decimals a tick has: 2 for 0.01.
fn decimals(tick: Price) -> usize {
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
    quantika_data::yahoo::format_price(x, decimals)
}

/// Money in a column: 2 decimals, grouped by thousands, and `-` while unknown.
fn money(x: f64) -> String {
    match x.is_finite() {
        true => quantika_data::yahoo::format_price(x, 2),
        false => "-".into(),
    }
}

/// How long `secs` seconds is, roughly: `45 min`, `4 h`, `30 d`, `10 y`. From kalipso.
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

    #[test]
    fn ticks_give_decimals() {
        assert_eq!(decimals(Price::from_f64(0.01)), 2);
        assert_eq!(decimals(Price::from_f64(1.0)), 0);
        assert_eq!(decimals(Price::from_f64(0.00001)), 5);
        assert_eq!(decimals(Price(1)), 9);
    }

    #[test]
    fn the_live_tab_follows_its_run_and_quits_after_it() {
        let home = std::env::temp_dir().join(format!("quantika-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(Catalog::open(&home).unwrap(), tx);
        app.live = Some(LiveRun {
            spec: LIVE_SPEC.into(),
            stop: Arc::new(AtomicBool::new(false)),
            started: Instant::now(),
            running: true,
            snap: None,
            start: None,
            equity: Vec::new(),
            log: Vec::new(),
        });
        let snap = |equity, closed| Snapshot {
            equity,
            closed,
            lag: Some(42_000_000),
            holdings: vec![Holding {
                symbol: "BTCUSDT".into(),
                qty: Qty::from_f64(0.5),
                entry: Price::from_f64(50_000.0),
                mark: 50_100.0,
                pnl: 50.0,
            }],
            orders: Vec::new(),
        };
        app.handle(Msg::Snap(snap(100_000.0, false)));
        app.handle(Msg::Snap(snap(100_050.0, true)));
        app.handle(Msg::Said("binance feed: reconnecting".into(), true));
        let run = app.live.as_ref().unwrap();
        assert_eq!((run.start, run.equity.len()), (Some(100_000.0), 1));

        app.tab = LIVE;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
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

        app.close();
        assert!(app.live.as_ref().unwrap().stop.load(Ordering::Relaxed) && !app.quit);
        app.handle(Msg::LiveDone(Ok("run #1".into())));
        assert!(app.quit && !app.live_running());
    }

    #[test]
    fn short_numbers_fit_their_column() {
        assert_eq!(short(1_465.780_805), "1,465.78");
        assert_eq!(short(152.0), "152");
        assert_eq!(short(5.548_685_953), "5.5487");
    }
}
