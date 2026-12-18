//! The terminal app: kalipso's three panes, footer, popovers and themes, with quantika's Explorer
//! on the left, kalipso's Terminal in the middle and the Monitor on the right. From kalipso's
//! app.rs, adapted: no editor, files or git.

use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use quantika_core::time::{fmt_date, parse_date};
use quantika_core::{Bar, Interval, Ts};
use quantika_data::oanda::Env;
use quantika_data::yahoo::{self, Quote};
use quantika_data::{Catalog, RunInfo, Watch};
use quantika_engine::stats;
use quantika_run::project::{self, Info};
use ratatui::Frame;
use ratatui::buffer::Buffer as ScreenBuffer;
use ratatui::layout::{Constraint, Layout, Margin, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

use crate::claude;
use crate::commands;
use crate::explorer::{self, Explorer};
use crate::form::{self, Form};
use crate::git;
use crate::keymap::{self, Action, Command, Place, Popover};
use crate::live::{self, Run, Update};
use crate::modal::{Modal, Then, draw_modal, draw_shell, rank};
use crate::monitor::{self, Monitor};
use crate::oanda;
use crate::session;
use crate::skills;
use crate::term::{self, Kind, Terminals};
use crate::theme;
use crate::ui::{TabHits, tab_line};
use crate::usage;
use crate::welcome::{self, home};

/// Columns a pane keeps when the border beside it is dragged.
const MIN_PANE_WIDTH: u16 = 10;

// The popovers' settings, as their rows read. A row's text says what choosing it does.
const THEME: &str = "Theme: ";
const ACCENT: &str = "Accent: ";
const MODEL: &str = "Model: ";
const EFFORT: &str = "Effort: ";
/// The command whose row has a ✓ while zoomed.
const ZOOM: &str = "Zoom the focused pane";
const SHOW_EXPLORER: &str = "Show the Explorer pane";
const SHOW_MONITOR: &str = "Show the Monitor pane";
/// The Layout popover's arrangements: the Explorer and Monitor panes' shares of the width, 0 for
/// hidden. Each also shows the Monitor pane and ends a zoom. The first is the default.
const LAYOUTS: [(&str, f32, f32); 4] = [
    ("Layout: default", 0.2, 0.4),
    ("Layout: wide terminal", 0.15, 0.3),
    ("Layout: wide monitor", 0.15, 0.6),
    ("Layout: terminal and monitor, half each", 0.0, 0.5),
];
const SHOW_QUOTES: &str = "Show the watchlist's quotes in the footer";
/// Followed by a percent. Only in the Quantika window.
const OPACITY: &str = "Window opacity: ";
const OPACITIES: [u8; 5] = [40, 55, 70, 85, 100];
/// The window's own: its `OPACITY`.
const DEFAULT_OPACITY: u8 = 70;
// The Project popover's rows that aren't commands. Its recent projects are paths.
const SHELL: &str = "Switch from a shell: cd, then Ctrl+O";
const REVEAL_ROOT: &str = "Open the project in the file manager";
const COPY_ROOT: &str = "Copy the project's path";
/// The Runs popover's first row. The others start with their run's `#id`.
/// The right-click menu of a Terminal or Monitor tab: each row's label, and the command it runs.
const TAB_MENU: [(&str, &str); 5] = [
    ("New tab", "New tab in the focused pane"),
    ("Reopen the tab closed last", "Reopen the tab closed last"),
    ("Duplicate", "Duplicate the focused tab"),
    ("Rename", "Rename the focused tab"),
    ("Close", "Close the focused tab"),
];
/// A project tab's, on the Quantika window's tab row.
const PROJECT_TAB_MENU: [(&str, &str); 5] = [
    ("New project tab", "New project tab: the welcome"),
    (
        "Reopen the tab closed last",
        "Reopen the project tab closed last",
    ),
    ("Duplicate", "Duplicate the project tab"),
    ("Rename", "Rename the project tab"),
    ("Close", "Close the project tab"),
];
/// Ctrl+Q's choice in the Quantika window with other tabs, followed by how many there are.
const QUIT_ALL: &str = "Quit Quantika: all ";
/// The Layout popover's row for Alt+Enter in the Quantika window.
const FULL_SCREEN: &str = "Full screen, and back to the small window";
const NEW_BACKTEST: &str = "New backtest…";
/// The Runs popover's rows that type a research command at a new Terminal tab's prompt.
const SWEEP: &str = "Sweep the last backtest…";
const WALK: &str = "Walk the last backtest forward…";
const MONTE_CARLO: &str = "Monte Carlo of the last backtest…";
/// The Runs popover's row for the Live tab.
const LIVE_RUN: &str = "Live run…";
const ALL_RUNS: &str = "All runs, to sort and compare…";
/// Seconds before the footer's quotes move on by one, when they don't all fit.
const QUOTE_TURN: u32 = 3;
/// Seconds a status message shows, unless a key clears it first.
const MESSAGE_SECONDS: u32 = 5;
/// How old quotes are when the footer grays them out, as the requests keep failing.
const QUOTES_STALE: Duration = Duration::from_secs(3 * 60);
/// How often the watchlist's quotes refresh.
const QUOTES_EVERY: Duration = Duration::from_secs(60);
/// Seconds between checks of the project's git status, for the footer.
const GIT_CHECK_EVERY: u32 = 2;
/// The longest branch name the footer shows whole.
const BRANCH_CHARS: usize = 24;

/// Everything the main thread reacts to. Worker threads only ever send these.
pub enum Event {
    Input(TermEvent),
    Tick,
    PtyOutput {
        id: u64,
        bytes: Vec<u8>,
    },
    PtyExit {
        id: u64,
    },
    /// The watchlist's quotes and the timeframe of their changes, or `None` when Yahoo couldn't
    /// be reached.
    Quotes(usize, Option<Vec<Quote>>),
    /// A fetch or backtest finished: what to say, and the run it made, if any.
    Done(Result<(String, Option<i64>), String>),
    /// Quantika's strategies and the project's, now they're built, or why they weren't.
    Strategies(Result<Vec<Info>, String>),
    /// A chart's bars and their decimals, or why they couldn't be fetched.
    Bars {
        symbol: String,
        interval: Interval,
        result: Result<(Vec<Bar>, usize), String>,
    },
    /// The skills the Claude conversation with this id has called, from `skills::used`.
    SkillsUsed(String, HashSet<String>),
    /// Attached to a live run: the run so far, and the stream to send it `stop` on.
    Attached(Run, UnixStream),
    /// The project's git status, or `None` outside a repository.
    Git(Option<git::Status>),
    /// The Stats popover's Data rows, from `usage::collect`.
    Stats(Vec<String>),
    /// The Stats popover's charts, from `stats::watch`.
    Usage(usage::Usage),
    /// What the live run attached to says.
    Live(Update),
    /// An OANDA account as it was read, for its tab.
    Oanda(Env, Result<Value, String>),
    /// What closing or canceling something on an OANDA account came to.
    Acted(Env, Result<String, String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Explorer,
    Terminal,
    Monitor,
}

impl Focus {
    const ALL: [Focus; 3] = [Focus::Explorer, Focus::Terminal, Focus::Monitor];

    pub fn title(self) -> &'static str {
        match self {
            Focus::Explorer => " 1 Explorer ",
            Focus::Terminal => " 2 Terminal ",
            Focus::Monitor => " 3 Monitor ",
        }
    }
}

/// The folder a Project popover row names: a recent project, as `welcome::tilde` writes it.
fn project_in(item: &str) -> Option<PathBuf> {
    match item.strip_prefix('~') {
        Some(rest) => Some(home().join(rest.trim_start_matches('/'))),
        None => item.starts_with('/').then(|| PathBuf::from(item)),
    }
}

/// The run a Runs popover row opens.
/// The command line a Runs popover's research row types for the backtest `spec`, run by `exe`,
/// and what to edit in it.
fn research(item: &str, exe: &str, spec: &str) -> (String, &'static str) {
    let exe = match exe.contains(|c: char| !c.is_ascii_alphanumeric() && !"/._-".contains(c)) {
        true => format!("'{}'", exe.replace('\'', r"'\''")),
        false => exe.to_owned(),
    };
    let (command, more, hint) = match item {
        SWEEP => (
            "sweep",
            "",
            "Give parameters values to try, 5,10,20 or 10..50:10, then Enter",
        ),
        WALK => (
            "walk",
            " --train 3y --test 1y",
            "Give parameters values to try, and the spans, then Enter",
        ),
        _ => (
            "mc",
            " --paths 10000",
            "Enter draws its trades 10,000 times",
        ),
    };
    // Sweeps and walks replay bars, not ticks.
    let mut words = spec.split_whitespace();
    let mut kept = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "--ticks" if item != MONTE_CARLO => {}
            "--latency-ms" if item != MONTE_CARLO => drop(words.next()),
            word => kept.push(word),
        }
    }
    (format!("{exe} {command} {}{more}", kept.join(" ")), hint)
}

fn run_in(item: &str) -> Option<i64> {
    item.strip_prefix('#')?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// A symbol as typed, as the catalog and the connectors name it: `spy` is SPY, and
/// `binance:btcusdt` is binance:BTCUSDT.
fn symbol_text(text: &str) -> String {
    match text.trim().split_once(':') {
        Some((venue, symbol)) => format!("{}:{}", venue.to_lowercase(), symbol.to_uppercase()),
        None => text.trim().to_uppercase(),
    }
}

/// Where Alt+←/→ lands: `delta` tabs on from tab `at` of pane `from`, through the panes' tabs
/// in a row, the Explorer's then the Terminal's then the Monitor's, and round. `tabs` counts each
/// pane's; a pane with none is one stop, so the walk still reaches it.
pub fn walk(tabs: [usize; 3], from: Focus, at: usize, delta: isize) -> (Focus, usize) {
    let stops: Vec<(Focus, usize)> = (Focus::ALL.into_iter().zip(tabs))
        .flat_map(|(pane, count)| (0..count.max(1)).map(move |tab| (pane, tab)))
        .collect();
    let here = stops
        .iter()
        .position(|&stop| stop == (from, at))
        .unwrap_or(0);
    stops[(here as isize + delta).rem_euclid(stops.len() as isize) as usize]
}

/// Screen regions. A pane is an empty `Rect` when another pane is zoomed.
#[derive(Clone, Copy, Default, Debug)]
pub struct Areas {
    pub explorer: Rect,
    pub terminal: Rect,
    pub monitor: Rect,
    pub status: Rect,
}

impl Areas {
    /// `explorer` and `monitor` are those panes' shares of the width, from 0 to 1.
    pub fn compute(area: Rect, zoomed: Option<Focus>, explorer: f32, monitor: f32) -> Areas {
        let [main, status] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
        let mut areas = Areas {
            status,
            ..Areas::default()
        };
        if let Some(pane) = zoomed {
            *areas.get_mut(pane) = main;
            return areas;
        }
        let share = |share: f32| Constraint::Length((main.width as f32 * share).round() as u16);
        let [explorer, terminal, monitor] =
            Layout::horizontal([share(explorer), Constraint::Min(0), share(monitor)]).areas(main);
        Areas {
            explorer,
            terminal,
            monitor,
            status,
        }
    }

    pub fn get(&self, pane: Focus) -> Rect {
        match pane {
            Focus::Explorer => self.explorer,
            Focus::Terminal => self.terminal,
            Focus::Monitor => self.monitor,
        }
    }

    fn get_mut(&mut self, pane: Focus) -> &mut Rect {
        match pane {
            Focus::Explorer => &mut self.explorer,
            Focus::Terminal => &mut self.terminal,
            Focus::Monitor => &mut self.monitor,
        }
    }

    /// Where the pane right of a border starts, if the panes on both sides are shown. A border
    /// is named by the pane whose width it changes: Explorer or Monitor.
    fn edge(&self, border: Focus) -> Option<u16> {
        let (left, right) = match border {
            Focus::Explorer => (self.explorer, self.terminal),
            _ => (self.terminal, self.monitor),
        };
        (!left.is_empty() && !right.is_empty()).then_some(right.x)
    }

    /// The border a press is on, and how far left of its edge, so the border doesn't jump when
    /// grabbed.
    pub fn border_at(&self, column: u16, row: u16) -> Option<(Focus, u16)> {
        [Focus::Explorer, Focus::Monitor]
            .into_iter()
            .find_map(|border| {
                let edge = self.edge(border)?;
                let on = (edge - 1..=edge).contains(&column)
                    && (self.terminal.y..self.terminal.bottom()).contains(&row);
                on.then(|| (border, edge - column))
            })
    }

    pub fn pane_at(&self, column: u16, row: u16) -> Option<Focus> {
        let pos = Position::new(column, row);
        Focus::ALL
            .into_iter()
            .find(|&pane| self.get(pane).contains(pos))
    }
}

/// A mouse selection over what's on screen in the Terminal pane.
struct TextSelection {
    pane: Focus,
    start: (u16, u16),
    end: (u16, u16),
    /// Set when the mouse is released. The next draw reads the text and copies it.
    copy: bool,
    /// The text highlighted in the last draw, for Ctrl+C.
    text: String,
}

/// How backtest `id` did, by its metrics.
fn said(id: i64, metric: impl Fn(&str) -> f64) -> String {
    let [made, sharpe, drawdown] =
        ["total_return", "sharpe", "max_drawdown"].map(|name| stats::format(name, metric(name)));
    format!("Run #{id}: return {made}, sharpe {sharpe}, max drawdown {drawdown}")
}

/// Follows the live run behind `stream`, through the app's channel.
fn attach(tx: SyncSender<Event>, stream: UnixStream) {
    let updates = tx.clone();
    live::attach(
        stream,
        move |run, conn| tx.send(Event::Attached(run, conn)).is_ok(),
        move |update| updates.send(Event::Live(update)).is_ok(),
    );
}

/// Highlights the text between two screen positions and returns it. It runs like text:
/// to the end of the first row, whole rows, then up to the end position.
fn read_selection(buffer: &mut ScreenBuffer, rect: Rect, a: (u16, u16), b: (u16, u16)) -> String {
    let row_col = |(x, y): (u16, u16)| {
        (
            y.clamp(rect.y, rect.bottom() - 1),
            x.clamp(rect.x, rect.right() - 1),
        )
    };
    let (a, b) = (row_col(a), row_col(b));
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let mut text = String::new();
    for row in start.0..=end.0 {
        let from = if row == start.0 { start.1 } else { rect.x };
        let to = if row == end.0 {
            end.1
        } else {
            rect.right() - 1
        };
        let mut line = String::new();
        let mut skip = 0;
        for col in from..=to {
            let cell = &mut buffer[(col, row)];
            cell.modifier.insert(Modifier::REVERSED);
            if skip > 0 {
                skip -= 1; // The second half of a wide character.
                continue;
            }
            line.push_str(cell.symbol());
            skip = cell.symbol().width().saturating_sub(1);
        }
        text.push_str(line.trim_end());
        if row != end.0 {
            text.push('\n');
        }
    }
    text
}

pub struct App {
    pub root: PathBuf,
    tx: SyncSender<Event>,
    catalog: Catalog,
    /// Quantika's strategies and the project's, as they were last built.
    strategies: Vec<Info>,
    config_path: PathBuf,
    config: Value,
    pub focus: Focus,
    pub zoom: bool,
    hide_explorer: bool,
    hide_monitor: bool,
    /// The Explorer and Monitor panes' shares of the width. The Terminal gets the rest.
    explorer_width: f32,
    monitor_width: f32,
    /// The border being dragged, and the grab's offset from it.
    resizing: Option<(Focus, u16)>,
    /// Whether the widths changed since they were saved.
    resized: bool,
    pub areas: Areas,
    pub needs_draw: bool,
    pub should_quit: bool,
    /// Set on quitting to reopen in another folder, or on the welcome with `Some(None)` (Alt+O).
    pub switch: Option<Option<PathBuf>>,
    pub explorer: Explorer,
    pub terms: Terminals,
    pub monitor: Monitor,
    /// The catalog's backtest runs, newest first.
    runs: Vec<RunInfo>,
    pub modal: Option<Modal>,
    /// Shown in the footer until the next key press, or for [`MESSAGE_SECONDS`].
    pub message: Option<String>,
    /// The message the last tick saw, and for how many ticks it had shown.
    message_seen: (Option<String>, u32),
    selection: Option<TextSelection>,
    ticks: u32,
    /// Escape sequences for the terminal itself, such as a theme's colors, to write before the
    /// next frame.
    pub to_terminal: String,
    /// Whether a theme changed the terminal's colors, which then go back on quitting.
    pub themed: bool,
    /// What the footer's buttons and items run when clicked, from the last draw.
    footer: Vec<(&'static Command, Rect)>,
    /// Where the open popup is and its rows (positions in `shown`), from the last draw.
    modal_area: Rect,
    modal_hits: TabHits,
    /// The button the open popup came from, for the popup to open by it, as do any it leads to.
    /// `None` centers it.
    anchor: Option<Rect>,
    /// Whether a theme or accent is showing on trial, to put the saved one back.
    previewing: bool,
    /// The session as last saved, or as reopened, to save it again only when it changes.
    session: Value,
    /// The Skills popover's agents, skills and rows.
    skills: skills::View,
    /// What the quote watcher asks Yahoo for: the watchlist, and the timeframe of the changes,
    /// an index into `yahoo::TIMEFRAMES`.
    watch: Arc<Mutex<Vec<Watch>>>,
    timeframe: Arc<AtomicUsize>,
    watcher: Option<Thread>,
    quotes_at: Option<Instant>,
    /// Whether the footer shows the watchlist's quotes.
    show_quotes: bool,
    /// Where the mouse is over a footer item, to light it up.
    hover: Option<(u16, u16)>,
    /// The window's opacity in percent, and whether this runs in the Quantika window, which can
    /// change it.
    opacity: u8,
    pub in_window: bool,
    /// How many times the Quantika window was asked to do something, to tell each ask from the
    /// last.
    window_asks: u32,
    /// What the Quantika window was last told of the Terminal tabs: how many are blocked,
    /// working, done and failed, for this project's tab.
    agents_sent: [usize; 4],
    /// In the Quantika window: this tab's pane, and the window's tabs as its record last had
    /// them, which this draws on its top row, so a right-click on one opens its menu.
    window_pane: Option<u64>,
    window_tabs: Vec<session::WindowTab>,
    /// When the record last changed, to read it again only then.
    window_read: Option<std::time::SystemTime>,
    /// Where each of those tabs was drawn, and the + after them, at `window_tabs.len()`.
    window_hits: TabHits,
    /// The pane of the project tab whose menu is open.
    menu_pane: Option<u64>,
    /// The project tab the left button went down on: a release on it goes to it, and on
    /// another tab moves it there.
    window_drag: Option<usize>,
    /// Set for a second tab on a project, as a duplicate is: it starts afresh, and leaves the
    /// project's saved session to the first.
    pub fresh: bool,
    /// The fetch or backtest running, if one is.
    busy: Option<String>,
    /// The next backtest, as the command line takes it.
    spec: String,
    /// The project's git status, `None` outside a repository, and whether a check is running.
    git: Option<git::Status>,
    git_running: bool,
    /// The Stats popover's last Data rows, its tab (an index into `usage::TABS`), its charts, and
    /// where a popover's tabs were drawn, for clicks.
    stats: Vec<String>,
    stats_tab: usize,
    usage: usage::Usage,
    modal_tabs: TabHits,
}

impl App {
    pub fn new(root: PathBuf, catalog: Catalog, tx: SyncSender<Event>) -> App {
        let config_path = session::config_path();
        let config = session::load_config(&config_path);
        let (explorer_width, monitor_width) = saved_widths(&config);
        let watch = Arc::new(Mutex::new(catalog.watchlist().unwrap_or_default()));
        let mut app = App {
            terms: Terminals::new(root.clone(), tx.clone()),
            root,
            tx,
            catalog,
            strategies: Vec::new(),
            config_path,
            config,
            focus: Focus::Explorer,
            zoom: false,
            hide_explorer: false,
            hide_monitor: false,
            explorer_width,
            monitor_width,
            resizing: None,
            resized: false,
            areas: Areas::default(),
            needs_draw: true,
            should_quit: false,
            switch: None,
            explorer: Explorer::default(),
            monitor: Monitor::default(),
            runs: Vec::new(),
            modal: None,
            message: None,
            message_seen: (None, 0),
            selection: None,
            ticks: 0,
            to_terminal: String::new(),
            themed: false,
            footer: Vec::new(),
            modal_area: Rect::default(),
            modal_hits: TabHits::default(),
            anchor: None,
            previewing: false,
            session: Value::Null,
            skills: skills::View::default(),
            watch,
            timeframe: Arc::new(AtomicUsize::new(yahoo::D1)),
            watcher: None,
            quotes_at: None,
            show_quotes: true,
            hover: None,
            opacity: DEFAULT_OPACITY,
            // Off in tests, so they act the same inside the Quantika window as outside it.
            in_window: !cfg!(test) && std::env::var_os("QUANTIKA_APP").is_some(),
            window_asks: 0,
            agents_sent: [0; 4],
            window_pane: (std::env::var("QUANTIKA_PANE").ok()).and_then(|pane| pane.parse().ok()),
            window_tabs: Vec::new(),
            window_read: None,
            window_hits: TabHits::default(),
            menu_pane: None,
            window_drag: None,
            fresh: false,
            busy: None,
            git: None,
            git_running: false,
            stats: Vec::new(),
            stats_tab: usage::DATA,
            usage: usage::Usage::default(),
            modal_tabs: TabHits::default(),
            spec: String::new(),
        };
        app.monitor.live_spec = monitor::LIVE_SPEC.into();
        app.reload();
        // A live run started earlier goes on without Quantika: follow it again.
        if let Ok(stream) = UnixStream::connect(live::socket(app.catalog.home())) {
            attach(app.tx.clone(), stream);
        }
        let daily: Vec<_> = (app.explorer.series.iter())
            .filter(|s| s.interval == Interval::D1)
            .map(|s| commands::label(&s.instrument))
            .take(3)
            .collect();
        app.spec = match (app.runs.first(), daily.is_empty()) {
            (Some(run), _) => run.spec.clone(),
            (None, false) => format!("sma_cross --symbols {} fast=20 slow=100", daily.join(",")),
            (None, true) => "sma_cross --symbols SPY fast=20 slow=100".into(),
        };
        app.with_saved_settings()
    }

    /// Applies the settings chosen in an earlier session.
    fn with_saved_settings(mut self) -> App {
        let config = &self.config;
        if let Some(accent) = config["accent"].as_str() {
            theme::set_accent(accent);
        }
        if let Some(model) = config["claude_model"].as_str() {
            self.terms.model = model.to_owned();
        }
        if let Some(effort) = config["claude_effort"].as_str() {
            self.terms.effort = effort.to_owned();
        }
        self.show_quotes = config["market_quotes"].as_bool().unwrap_or(true);
        let timeframe = (yahoo::TIMEFRAMES.iter())
            .position(|(label, ..)| config["market_timeframe"] == *label)
            .unwrap_or(yahoo::D1);
        self.timeframe.store(timeframe, Ordering::Relaxed);
        let theme = config["theme"]
            .as_str()
            .unwrap_or(theme::DEFAULT)
            .to_owned();
        let opacity = theme::saved_opacity(config);
        self.set_theme(&theme);
        if let Some(percent) = opacity {
            self.set_opacity(percent);
        }
        self
    }

    /// Starts asking Yahoo for the watchlist's quotes, now and every [`QUOTES_EVERY`].
    pub fn watch_quotes(&mut self) {
        let (tx, watch) = (self.tx.clone(), self.watch.clone());
        let timeframe = self.timeframe.clone();
        let watcher = thread::spawn(move || {
            loop {
                let list = (watch.lock())
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let at = timeframe.load(Ordering::Relaxed);
                if tx
                    .send(Event::Quotes(at, yahoo::quotes(&list, at)))
                    .is_err()
                {
                    break; // The app quit.
                }
                thread::park_timeout(QUOTES_EVERY);
            }
        });
        self.watcher = Some(watcher.thread().clone());
    }

    fn refresh_quotes(&self) {
        if let Some(watcher) = &self.watcher {
            watcher.unpark();
        }
    }

    /// Reads the catalog's series and runs again.
    fn reload(&mut self) {
        match (self.catalog.series(), self.catalog.runs()) {
            (Ok(series), Ok(runs)) => {
                self.explorer.set_series(series);
                self.runs = runs;
            }
            (Err(err), _) | (_, Err(err)) => self.message = Some(format!("catalog: {err}")),
        }
    }

    fn watchlist_changed(&mut self) {
        let list = self.catalog.watchlist().unwrap_or_default();
        *(self.watch.lock()).unwrap_or_else(|poisoned| poisoned.into_inner()) = list;
        self.refresh_quotes();
    }

    /// The watchlist's change over the timeframe `by` steps on. The quotes shown until the new
    /// ones come are gone, as their changes are for the last one.
    fn step_timeframe(&mut self, by: isize) {
        let now = self.timeframe.load(Ordering::Relaxed);
        let next = now
            .saturating_add_signed(by)
            .min(yahoo::TIMEFRAMES.len() - 1);
        if next == now {
            return;
        }
        self.timeframe.store(next, Ordering::Relaxed);
        self.explorer.set_quotes(Vec::new());
        self.quotes_at = None;
        self.refresh_quotes();
        self.save_setting("market_timeframe", json!(yahoo::TIMEFRAMES[next].0));
    }

    fn set_theme(&mut self, name: &str) {
        if let Some(sequence) = theme::sequence(name) {
            self.to_terminal += &sequence;
            self.themed = name != theme::OWN;
        }
    }

    fn set_opacity(&mut self, percent: u8) {
        self.opacity = percent;
        self.to_terminal += &theme::opacity(percent);
    }

    /// Saves a setting, saying so in the footer if it can't.
    fn save_setting(&mut self, key: &str, value: Value) {
        // Over the file as it is now: another tab, or the welcome, may have saved one since.
        self.config = session::load_config(&self.config_path);
        self.config[key] = value;
        if let Err(err) = session::save_config(&self.config_path, &self.config) {
            self.message = Some(format!("Can't save the setting: {err}"));
        }
    }

    /// Opens `kind`'s popover above the footer item just clicked, or else above its button.
    fn open_popover(&mut self, kind: Popover) {
        let anchor = self.anchor.take().or_else(|| {
            (self.footer.iter())
                .find(|(command, _)| matches!(command.action, Action::Popover(k) if k == kind))
                .map(|&(_, rect)| rect)
        });
        let commands_where = |wanted: &dyn Fn(&Command) -> bool| -> Vec<String> {
            (keymap::COMMANDS.iter())
                .filter(|command| self.offers(command) && wanted(command))
                .map(Command::item)
                .collect()
        };
        let (title, items) = match kind {
            Popover::Project => {
                let command = |name| keymap::named(name).map(Command::item);
                let mut items = vec![SHELL.to_owned()];
                items.extend(command("Open another folder: the welcome"));
                if self.in_window {
                    items.extend(command("New project tab: the welcome"));
                    items.extend(command("New window: the welcome"));
                }
                items.extend([REVEAL_ROOT, COPY_ROOT].map(str::to_owned));
                items.extend(command("New terminal tab"));
                let home = home();
                let recent = session::recent(&self.config_path);
                items.extend(recent.iter().map(|root| welcome::tilde(root, &home)));
                (
                    format!("Project: {}", welcome::tilde(&self.root, &home)),
                    items,
                )
            }
            Popover::Keys => {
                let (focus, tab) = (self.focus, self.explorer.tab);
                let items = commands_where(&|command| match command.place {
                    Place::Here => !command.keys.is_empty(),
                    Place::Pane(pane) => pane == focus,
                    Place::Left(left) => focus == Focus::Explorer && left == tab,
                });
                (format!("Keys in {}", focus.title().trim()), items)
            }
            Popover::Runs => {
                let metric = |run: &RunInfo, name: &str| {
                    let value = (run.metrics.iter()).find(|(n, _)| n == name);
                    stats::format(name, value.map_or(f64::NAN, |m| m.1))
                };
                let mut items = [NEW_BACKTEST, SWEEP, WALK, MONTE_CARLO, LIVE_RUN, ALL_RUNS]
                    .map(str::to_owned)
                    .to_vec();
                items.extend(self.runs.iter().map(|run| {
                    format!(
                        "#{:<4} {:<12} {:>9}  sharpe {:>6}  dd {:>8}  {}",
                        run.id,
                        run.strategy,
                        metric(run, "total_return"),
                        metric(run, "sharpe"),
                        metric(run, "max_drawdown"),
                        fmt_date(run.created_at)
                    )
                }));
                let title = "Runs: Enter opens one in the Monitor".to_owned();
                (title, items)
            }
            Popover::Claude => {
                let mut items = commands_where(&|command| {
                    matches!(command.place, Place::Pane(Focus::Terminal))
                });
                items.extend(claude::MODELS.map(|model| format!("{MODEL}{model}")));
                items.extend(claude::EFFORTS.map(|effort| format!("{EFFORT}{effort}")));
                (
                    "Claude: model and effort are for new tabs".to_owned(),
                    items,
                )
            }
            Popover::Layout => {
                let panes = [
                    "Next tab, on into the next pane",
                    "Previous tab, back into the previous pane",
                    ZOOM,
                ];
                let mut items: Vec<String> = (panes.into_iter())
                    .filter_map(keymap::named)
                    .map(Command::item)
                    .collect();
                // A setting rather than Ctrl+B's command, which would move the focus first.
                items.push(keymap::row(SHOW_EXPLORER, "Ctrl+B"));
                items.push(SHOW_MONITOR.to_owned());
                items.extend(LAYOUTS.map(|(name, ..)| name.to_owned()));
                if self.in_window {
                    items.extend(keymap::named(FULL_SCREEN).map(Command::item));
                    items.extend(OPACITIES.map(|percent| match percent {
                        DEFAULT_OPACITY => format!("{OPACITY}{percent}% (default)"),
                        _ => format!("{OPACITY}{percent}%"),
                    }));
                }
                items.push(SHOW_QUOTES.to_owned());
                ("Layout".to_owned(), items)
            }
            Popover::Theme => {
                let themes = (theme::THEMES.iter().map(|theme| theme.0)).chain([theme::OWN]);
                let mut items: Vec<String> = themes.map(|name| format!("{THEME}{name}")).collect();
                items.extend((theme::ACCENTS.iter()).map(|(name, _)| format!("{ACCENT}{name}")));
                ("Theme and accent color".to_owned(), items)
            }
            Popover::Stats => {
                self.count_stats();
                (
                    format!("Stats: {}", self.project_name()),
                    self.stats_items(),
                )
            }
            Popover::Skills => {
                self.find_skills();
                let title = "Skills: Enter types it in its tab · Tab turns it on/off";
                (
                    title.to_owned(),
                    self.skills.rebuild(&self.terms.programs()),
                )
            }
            Popover::ProjectTab => {
                let tabs = &self.window_tabs;
                let at = tabs.iter().position(|tab| Some(tab.pane) == self.menu_pane);
                let title = at.map_or("Project tab".to_owned(), |at| {
                    format!("{}: {}", at + 1, tabs[at].title)
                });
                (
                    title,
                    self.menu(kind).into_iter().map(|(row, _)| row).collect(),
                )
            }
            Popover::Tab => {
                let title = match self.focus {
                    Focus::Monitor => self.monitor.title(),
                    _ => (self.terms.programs().into_iter())
                        .find(|tab| tab.active)
                        .map(|tab| tab.title),
                };
                let title = title.unwrap_or_else(|| format!("{} tab", self.focus.title().trim()));
                (
                    title,
                    self.menu(kind).into_iter().map(|(row, _)| row).collect(),
                )
            }
            Popover::Actions => {
                let (actions, shown, tab) = self.pane_actions();
                let items = (actions[shown..].iter())
                    .map(|(title, _)| {
                        let (key, label) = title.split_once(' ').unwrap_or((title, ""));
                        keymap::row(label, key)
                    })
                    .collect();
                (format!("More in {tab}"), items)
            }
        };
        let mut modal = Modal::popover(kind, title, items, anchor);
        if kind == Popover::Theme
            && let Modal::Pick {
                items, selected, ..
            } = &mut modal
        {
            // Starts on the saved theme.
            *selected = (items.iter())
                .position(|item| self.is_set(item) == Some(true))
                .unwrap_or(0);
        }
        self.modal = Some(modal);
    }

    /// A Project or Runs popover row that isn't a command or a setting.
    fn other_row(&mut self, item: &str) {
        match item {
            SHELL => self.open_shell(),
            REVEAL_ROOT => {
                self.modal = None;
                if let Err(err) = term::open_url(&self.root.to_string_lossy()) {
                    self.message = Some(format!("Can't open the file manager: {err}"));
                }
            }
            COPY_ROOT => {
                self.modal = None;
                let path = self.root.display().to_string();
                self.message = Some(format!("Copied {path}"));
                self.copy(path);
            }
            NEW_BACKTEST => self.backtest_form(&self.spec.clone()),
            SWEEP | WALK | MONTE_CARLO => {
                self.modal = None;
                let exe = std::env::current_exe().map(|path| path.display().to_string());
                let (line, hint) =
                    research(item, &exe.unwrap_or("quantika-cli".into()), &self.spec);
                match self.terms.new_tab(Kind::Shell, None) {
                    Ok(()) => {
                        // Typed ahead of the shell's prompt, to edit before Enter runs it.
                        self.terms.paste(&line);
                        self.set_focus(Focus::Terminal);
                        self.message = Some(hint.into());
                    }
                    Err(err) => self.message = Some(format!("Can't start a shell: {err}")),
                }
            }
            ALL_RUNS => {
                self.modal = None;
                self.monitor.open_runs();
                self.set_focus(Focus::Monitor);
            }
            LIVE_RUN => {
                self.modal = None;
                self.monitor.open_live();
                self.set_focus(Focus::Monitor);
            }
            _ => {
                if let Some(id) = run_in(item) {
                    self.modal = None;
                    self.monitor.open_run(id);
                    self.set_focus(Focus::Monitor);
                } else if let Some(dir) = project_in(item) {
                    self.open_project(dir);
                }
            }
        }
    }

    /// Asks for the backtest to run, in a form filled in from `spec`.
    fn backtest_form(&mut self, spec: &str) {
        self.open_form(form::Kind::Backtest, spec);
    }

    /// Opens the form for `kind`, and builds the project's strategies meanwhile, if it has any,
    /// for their parameters.
    fn open_form(&mut self, kind: form::Kind, spec: &str) {
        let mut strategies = project::unbuilt(&self.root);
        for info in &mut strategies {
            if let Some(known) = self.strategies.iter().find(|known| known.name == info.name) {
                *info = *known;
            }
        }
        self.modal = Some(Modal::Form(Box::new(Form::new(kind, spec, strategies))));
        if project::names(&self.root).is_empty() {
            return;
        }
        let (root, tx) = (self.root.clone(), self.tx.clone());
        thread::spawn(move || {
            let built = (std::env::current_exe().map_err(|err| err.to_string()))
                .and_then(|quantika| project::built(&quantika, &root));
            let _ = tx.send(Event::Strategies(built));
        });
    }

    /// Runs the form's backtest or starts its live run, if it checks out. Otherwise the form
    /// stays open, saying what's wrong under the field it's about.
    fn submit_form(&mut self) {
        let Some(Modal::Form(form)) = &mut self.modal else {
            return;
        };
        let Some(words) = form.check(&self.catalog) else {
            return;
        };
        let kind = form.kind;
        self.modal = None;
        match kind {
            form::Kind::Backtest => {
                self.spec = words.join(" ");
                self.backtest();
            }
            form::Kind::Live => {
                self.monitor.live_spec = words.join(" ");
                self.go_live(false);
            }
        }
    }

    /// Keeps the open popover's button, for what replaces it to open by the same one.
    fn keep_anchor(&mut self) {
        if let Some(Modal::Pick { anchor, .. }) = &self.modal {
            self.anchor = self.anchor.or(*anchor);
        }
    }

    /// The Project popover's shell, in the project, by the same button.
    fn open_shell(&mut self) {
        self.keep_anchor();
        self.modal = match self.terms.shell_in(&self.root) {
            Ok(term) => Some(Modal::Shell {
                term: Box::new(term),
                cwd: self.root.clone(),
            }),
            Err(err) => {
                self.message = Some(format!("Can't start a shell: {err}"));
                None
            }
        };
    }

    /// Reopens Quantika in `dir`, asking first if that would close tabs.
    fn open_project(&mut self, dir: PathBuf) {
        self.modal = None;
        if dir == self.root {
            self.message = Some("That's the project open now".into());
        } else {
            self.leave(Then::Switch(Some(dir)));
        }
    }

    fn skill_dirs(&self) -> skills::Dirs {
        skills::Dirs {
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default(),
            claude: claude::claude_dir(),
            root: self.root.clone(),
        }
    }

    /// Finds the skills of every agent the user has, and starts looking for those the active
    /// Claude tab has called.
    fn find_skills(&mut self) {
        let dirs = self.skill_dirs();
        let tabs = self.terms.programs();
        let open: Vec<&str> = tabs.iter().map(|tab| tab.kind.name()).collect();
        self.skills.agents = (skills::agents(&dirs, &open).into_iter())
            .map(|spec| (spec, skills::list(spec, &dirs)))
            .collect();
        self.scan_used();
    }

    /// Reads, in the background, which skills the active Claude tab's conversation called.
    fn scan_used(&mut self) {
        self.skills.used.clear();
        let active = self.terms.programs().into_iter().find(|tab| tab.active);
        let Some(session) = active.and_then(|tab| tab.session) else {
            return;
        };
        let transcript = claude::conversation(&claude::claude_dir(), &self.root, &session);
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::SkillsUsed(session, skills::used(&transcript)));
        });
    }

    /// Rebuilds the open Skills popover's rows, keeping what was typed and the selection.
    fn refresh_skills(&mut self) {
        let rows = self.skills.rebuild(&self.terms.programs());
        if let Some(Modal::Pick {
            then: Then::Popover(Popover::Skills),
            items,
            filter,
            shown,
            selected,
            ..
        }) = &mut self.modal
        {
            *shown = rank(&rows, filter);
            *items = rows;
            *selected = (*selected).min(shown.len().saturating_sub(1));
            self.needs_draw = true;
        }
    }

    /// The Skills popover's row `index`: a tab becomes the one skills go to, and a skill is typed
    /// into a tab of its agent.
    fn choose_skill(&mut self, index: usize) {
        match self.skills.rows.get(index) {
            Some(&skills::Row::Tab { number, .. }) => {
                self.terms.show(number);
                self.scan_used();
                self.refresh_skills();
            }
            Some(&skills::Row::Skill { agent, skill }) => {
                let (spec, skills) = &self.skills.agents[agent];
                let (spec, name) = (*spec, skills[skill].name.clone());
                self.type_skill(spec, &name);
            }
            _ => {}
        }
    }

    /// Types the call of skill `name` into a tab of `spec`'s agent, without Enter: the active
    /// tab if it runs that agent, else its newest tab, else a new one.
    fn type_skill(&mut self, spec: &'static skills::Spec, name: &str) {
        if spec.call.is_empty() {
            self.message = Some(format!("{} runs skills from its own menu", spec.label));
            return;
        }
        self.modal = None;
        self.set_focus(Focus::Terminal);
        let tabs = self.terms.programs();
        let runs = |tab: &&term::Running| tab.kind.name() == spec.program;
        if !tabs.iter().any(|tab| tab.active && runs(&tab)) {
            match tabs.iter().rev().find(runs) {
                Some(tab) => self.terms.show(tab.number),
                None => {
                    let kind = Kind::all().find(|kind| kind.name() == spec.program);
                    let kind = kind.expect("every skills agent has a tab");
                    if let Err(err) = self.terms.new_tab(kind, None) {
                        self.message = Some(format!("Can't start {}: {err}", spec.label));
                        return;
                    }
                }
            }
        }
        self.terms.paste(&spec.call.replace("{}", name));
    }

    /// Tab, or a click on the ✓, on a Skills popover row: turns that skill on or off for every
    /// new session of its agent, in the agent's own config.
    fn toggle_skill(&mut self) {
        let Some(Modal::Pick {
            then: Then::Popover(Popover::Skills),
            shown,
            selected,
            ..
        }) = &self.modal
        else {
            return;
        };
        let row = shown
            .get(*selected)
            .and_then(|&index| self.skills.rows.get(index));
        let Some(&skills::Row::Skill { agent, skill }) = row else {
            return;
        };
        let dirs = self.skill_dirs();
        let (spec, skills) = &mut self.skills.agents[agent];
        let skill = &mut skills[skill];
        if skill.locked {
            let plugin = skill.name.split(':').next().unwrap_or_default();
            self.message = Some(format!(
                "{} goes on and off with the {plugin} plugin, in Claude Code's /plugin",
                skill.name
            ));
            return;
        }
        match skills::set(spec, &dirs, &skill.name, !skill.on) {
            Ok(()) => {
                skill.on = !skill.on;
                let state = if skill.on { "on" } else { "off" };
                let label = spec.label;
                self.message = Some(format!(
                    "{} is {state} for {label} from its next session",
                    skill.name
                ));
                self.refresh_skills();
            }
            Err(err) => self.message = Some(err),
        }
    }

    /// Whether a popover row's setting is on or chosen, or `None` if the row isn't a setting.
    fn is_set(&self, item: &str) -> Option<bool> {
        let saved = |key: &str| self.config[key].as_str();
        if let Some(dir) = project_in(item) {
            Some(dir == self.root)
        } else if let Some(name) = item.strip_prefix(THEME) {
            Some(name == saved("theme").unwrap_or(theme::DEFAULT))
        } else if let Some(name) = item.strip_prefix(ACCENT) {
            Some(name == saved("accent").unwrap_or(theme::ACCENTS[0].0))
        } else if let Some(model) = item.strip_prefix(MODEL) {
            Some(model == self.terms.model)
        } else if let Some(effort) = item.strip_prefix(EFFORT) {
            Some(effort == self.terms.effort)
        } else if item == SHOW_QUOTES {
            Some(self.show_quotes)
        } else if let Some(percent) = opacity_in(item) {
            Some(percent == self.opacity)
        } else if item.starts_with(ZOOM) {
            Some(self.zoom)
        } else if item.starts_with(SHOW_EXPLORER) {
            Some(!self.hide_explorer)
        } else if item == SHOW_MONITOR {
            Some(!self.hide_monitor)
        } else if let Some(&(_, explorer, monitor)) = LAYOUTS.iter().find(|l| l.0 == item) {
            let near = |a: f32, b: f32| (a - b).abs() < 0.005;
            let (shown_explorer, shown_monitor) = self.shown_widths();
            Some(!self.zoom && near(shown_explorer, explorer) && near(shown_monitor, monitor))
        } else {
            None
        }
    }

    /// Changes the setting a popover row names, and saves it. Other rows do what they say.
    fn apply_setting(&mut self, item: &str) {
        let (key, value) = if let Some(name) = item.strip_prefix(THEME) {
            self.set_theme(name);
            ("theme", json!(name))
        } else if let Some(name) = item.strip_prefix(ACCENT) {
            theme::set_accent(name);
            ("accent", json!(name))
        } else if let Some(model) = item.strip_prefix(MODEL) {
            self.terms.model = model.to_owned();
            ("claude_model", json!(model))
        } else if let Some(effort) = item.strip_prefix(EFFORT) {
            self.terms.effort = effort.to_owned();
            ("claude_effort", json!(effort))
        } else if item == SHOW_QUOTES {
            self.show_quotes = !self.show_quotes;
            ("market_quotes", json!(self.show_quotes))
        } else if let Some(percent) = opacity_in(item) {
            self.set_opacity(percent);
            ("opacity", json!(percent))
        } else if item.starts_with(SHOW_EXPLORER) {
            return self.show_panes(self.hide_explorer, !self.hide_monitor);
        } else if item == SHOW_MONITOR {
            return self.show_panes(!self.hide_explorer, self.hide_monitor);
        } else if let Some(&(_, explorer, monitor)) = LAYOUTS.iter().find(|l| l.0 == item) {
            self.zoom = false;
            self.show_panes(explorer > 0.0, true);
            if explorer > 0.0 {
                self.explorer_width = explorer;
            }
            self.monitor_width = monitor;
            self.resized = true; // Saved on the next tick.
            return;
        } else {
            return self.other_row(item);
        };
        self.save_setting(key, value);
    }

    /// Shows the theme or accent under the Theme popover's selection, until one is chosen.
    fn preview(&mut self) {
        let Some(Modal::Pick {
            items,
            shown,
            selected,
            then: Then::Popover(Popover::Theme),
            ..
        }) = &self.modal
        else {
            return;
        };
        let Some(item) = shown.get(*selected).map(|&index| items[index].clone()) else {
            return;
        };
        if let Some(name) = item.strip_prefix(THEME) {
            self.set_theme(name);
        } else if let Some(name) = item.strip_prefix(ACCENT) {
            theme::set_accent(name);
        }
        self.previewing = true;
    }

    /// Closes the popup, putting back the saved colors if others were on trial.
    fn close_modal(&mut self) {
        self.modal = None;
        if std::mem::take(&mut self.previewing) {
            theme::set_accent(
                self.config["accent"]
                    .as_str()
                    .unwrap_or(theme::ACCENTS[0].0),
            );
            let name = self.config["theme"]
                .as_str()
                .unwrap_or(theme::DEFAULT)
                .to_owned();
            self.set_theme(&name);
        }
    }

    fn command_menu(&mut self) {
        let items = (keymap::COMMANDS.iter())
            .filter(|command| self.offers(command))
            .map(Command::item)
            .collect();
        let title = "Every command: type to filter, Enter runs it";
        self.modal = Some(Modal::pick(title, items, Then::Command));
    }

    /// Presses `command`'s keys where they belong.
    fn run_command(&mut self, command: &Command) {
        match command.place {
            Place::Here => {}
            Place::Pane(pane) => self.set_focus(pane),
            Place::Left(tab) => {
                self.set_focus(Focus::Explorer);
                self.explorer.tab = tab;
            }
        }
        match command.action {
            Action::Keys(keys) => {
                for &(code, modifiers) in keys {
                    self.press(KeyEvent::new(code, modifiers));
                }
            }
            Action::Popover(kind) => self.open_popover(kind),
            Action::Window(what) => self.window_command(what, self.window_pane),
        }
    }

    /// Reopens the tabs that were open here last time.
    pub fn restore_session(&mut self) {
        self.read_window(); // Before the first frame, which draws its tabs.
        if self.fresh {
            return;
        }
        let path = session::file(&self.config_path, &self.root);
        let Some(saved) =
            (fs::read(&path).ok()).and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            return;
        };
        self.message = session::restore(&saved, &self.root, &mut self.terms, &mut self.monitor);
        self.session = saved;
        self.needs_draw = true;
    }

    /// Saves what's open, when it has changed, so closing the window loses none of it.
    fn save_session(&mut self) {
        let now = session::save(&self.root, &self.terms, &self.monitor);
        if now == self.session || self.fresh {
            return;
        }
        let path = session::file(&self.config_path, &self.root);
        let saved = (path.parent().map_or(Ok(()), fs::create_dir_all))
            .and_then(|()| session::write_atomic(&path, now.to_string().as_bytes()));
        if let Err(err) = saved {
            self.message = Some(format!("Can't save the open tabs: {err}"));
        }
        self.session = now; // Tried once until it changes again.
    }

    pub fn handle(&mut self, event: Event) {
        let input = matches!(event, Event::Input(_));
        match event {
            Event::Input(TermEvent::Key(key)) if key.kind != KeyEventKind::Release => {
                self.press(key)
            }
            Event::Input(TermEvent::Mouse(mouse)) => self.on_mouse(mouse),
            Event::Input(TermEvent::Paste(text)) => self.on_paste(&text),
            Event::Input(TermEvent::Resize(..)) => self.needs_draw = true,
            Event::Input(_) => {}
            Event::Tick => {
                self.save_session();
                self.read_window();
                if self.ticks.is_multiple_of(GIT_CHECK_EVERY) {
                    self.check_git();
                }
                self.ticks = self.ticks.wrapping_add(1);
                if std::mem::take(&mut self.resized) {
                    self.save_widths();
                }
                // The quotes that don't fit take turns.
                let quotes = !self.explorer.quotes.is_empty();
                self.needs_draw |= quotes && self.ticks.is_multiple_of(QUOTE_TURN);
                self.expire_message();
                self.needs_draw |= self.terms.tick(Instant::now());
                self.tend_monitor();
            }
            // Those of a timeframe left before they came are dropped.
            Event::Quotes(timeframe, quotes) => {
                if timeframe == self.timeframe.load(Ordering::Relaxed) {
                    self.explorer.offline = quotes.is_none();
                    if let Some(quotes) = quotes {
                        self.explorer.set_quotes(quotes);
                        self.quotes_at = Some(Instant::now());
                    }
                    self.needs_draw = true;
                }
            }
            Event::Done(result) => {
                self.busy = None;
                self.reload();
                match result {
                    Ok((said, run)) => {
                        self.message = Some(said);
                        if let Some(id) = run {
                            self.monitor.open_run(id);
                        }
                    }
                    Err(err) => self.message = Some(err),
                }
                self.needs_draw = true;
            }
            Event::Bars {
                symbol,
                interval,
                result,
            } => {
                self.monitor.on_bars(symbol, interval, result);
                self.needs_draw = true;
            }
            Event::Oanda(env, read) => {
                self.monitor.on_oanda(env, read);
                self.needs_draw = true;
            }
            Event::Strategies(built) => {
                match built {
                    Ok(strategies) => {
                        if let Some(Modal::Form(form)) = &mut self.modal {
                            form.learn(strategies.clone());
                        }
                        self.strategies = strategies;
                    }
                    Err(err) => self.message = Some(err),
                }
                self.needs_draw = true;
            }
            Event::Acted(env, result) => {
                self.message = Some(result.unwrap_or_else(|err| err));
                self.monitor.refresh_oanda(env);
                self.needs_draw = true;
            }
            Event::PtyOutput { id, bytes } => {
                match &mut self.modal {
                    Some(Modal::Shell { term, cwd }) if term.id() == id => {
                        term.feed(&bytes);
                        // A `cd` ends with the prompt coming back.
                        if let Some(dir) = term.cwd() {
                            *cwd = dir;
                        }
                    }
                    _ => self.terms.on_output(id, &bytes),
                }
                self.needs_draw = true;
            }
            Event::PtyExit { id } => {
                match &self.modal {
                    // `exit` in the Project popover's shell closes it.
                    Some(Modal::Shell { term, .. }) if term.id() == id => self.modal = None,
                    _ => self.terms.on_exit(id),
                }
                self.needs_draw = true;
            }
            Event::Stats(rows) => {
                self.stats = rows;
                self.refresh_stats();
            }
            Event::Usage(usage) => {
                self.usage = usage;
                self.needs_draw |=
                    self.stats_tab != usage::DATA && self.popover() == Some(Popover::Stats);
            }
            Event::Git(status) => {
                self.git_running = false;
                self.needs_draw |= status != self.git;
                self.git = status;
            }
            Event::SkillsUsed(session, used) => {
                let active = self.terms.programs().into_iter().find(|tab| tab.active);
                if active.and_then(|tab| tab.session).as_deref() == Some(session.as_str()) {
                    self.skills.used = used;
                    self.refresh_skills();
                }
            }
            Event::Attached(run, conn) => {
                self.monitor.on_attached(run, conn);
                self.needs_draw = true;
            }
            Event::Live(update) => {
                if let Some(ended) = self.monitor.on_live(update) {
                    self.message = Some(ended);
                    self.reload();
                }
                self.needs_draw = true;
            }
        }
        if input {
            self.tend_monitor();
        }
        if self.modal.is_none() {
            self.anchor = None;
        }
        let agents = self.terms.statuses();
        if self.in_window && self.agents_sent != agents {
            self.agents_sent = agents;
            let [blocked, working, done, failed] = agents;
            let value = format!("{blocked} {working} {done} {failed}");
            self.to_terminal += &theme::user_var("QUANTIKA_AGENTS", &value);
        }
    }

    /// Fetches the Monitor's chart when it needs it, unless the pane is hidden.
    fn tend_monitor(&mut self) {
        if !self.hide_monitor && (!self.zoom || self.focus == Focus::Monitor) {
            self.needs_draw |= self.monitor.tend(&self.catalog, &self.tx);
        }
    }

    /// Handles a key. A popup it opens goes by the button that runs the same key.
    fn press(&mut self, key: KeyEvent) {
        let had_popup = self.modal.is_some();
        self.on_key(key);
        if !had_popup && self.modal.is_some() && self.anchor.is_none() {
            self.anchor = self.button_for(key);
        }
    }

    /// Where the button that runs `key` is: one of the footer's, or of the Explorer's when it has
    /// the focus.
    fn button_for(&self, key: KeyEvent) -> Option<Rect> {
        let pressed = (key.code, key.modifiers);
        let footer = (self.footer.iter()).find(|(command, _)| {
            matches!(command.action, Action::Keys(keys) if keys.first() == Some(&pressed))
        });
        if let Some(&(_, rect)) = footer {
            return Some(rect);
        }
        let hits = match self.focus {
            Focus::Explorer => &self.explorer.actions,
            Focus::Monitor => &self.monitor.actions,
            Focus::Terminal => return None,
        };
        let (actions, ..) = self.pane_actions();
        let index = (actions.iter()).position(|&(_, code)| code == key.code)?;
        hits.rect(index)
    }

    /// The focused pane's actions, how many its row shows, and the name of where they are, for
    /// the popover of those that didn't fit. The Explorer's when the Terminal has the focus.
    fn pane_actions(&self) -> (&'static [(&'static str, KeyCode)], usize, &'static str) {
        match self.focus {
            Focus::Monitor => (
                self.monitor.actions(),
                self.monitor.actions_shown(),
                "Monitor",
            ),
            Focus::Explorer | Focus::Terminal => (
                self.explorer.actions(),
                self.explorer.actions_shown(),
                explorer::TABS[self.explorer.tab],
            ),
        }
    }

    fn set_focus(&mut self, pane: Focus) {
        self.focus = pane;
        // Going to a hidden pane brings it back.
        self.hide_explorer &= pane != Focus::Explorer;
        self.hide_monitor &= pane != Focus::Monitor;
    }

    /// The Explorer and Monitor panes' shares of the width, 0 when hidden.
    fn shown_widths(&self) -> (f32, f32) {
        let shown = |hidden, width| if hidden { 0.0 } else { width };
        (
            shown(self.hide_explorer, self.explorer_width),
            shown(self.hide_monitor, self.monitor_width),
        )
    }

    /// Shows or hides the Explorer and Monitor panes, moving the focus off one that hides.
    fn show_panes(&mut self, explorer: bool, monitor: bool) {
        (self.hide_explorer, self.hide_monitor) = (!explorer, !monitor);
        if (self.focus == Focus::Explorer && !explorer)
            || (self.focus == Focus::Monitor && !monitor)
        {
            self.focus = Focus::Terminal;
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        self.needs_draw = true;
        self.message = None;
        // Any key puts the highlight away. Ctrl+C copies it, as in VS Code's terminal, rather
        // than interrupt the program.
        if let Some(selection) = self.selection.take()
            && (key.code, key.modifiers) == (KeyCode::Char('c'), KeyModifiers::CONTROL)
            && !selection.text.trim().is_empty()
        {
            self.message = Some(format!(
                "Copied {} characters.",
                selection.text.chars().count()
            ));
            return self.copy(selection.text);
        }
        if self.modal.is_some() {
            self.on_modal_key(key);
        } else if !self.on_global_key(key) {
            match self.focus {
                Focus::Explorer => {
                    let cmd = self.explorer.on_key(key);
                    self.explorer_cmd(cmd);
                }
                Focus::Terminal => {
                    if let Err(err) = self.terms.on_key(key) {
                        self.message = Some(err);
                    }
                }
                Focus::Monitor => {
                    let cmd = self.monitor.on_key(key);
                    self.monitor_cmd(cmd);
                }
            }
        }
    }

    /// Does what a key or click in the Explorer asked for.
    fn explorer_cmd(&mut self, cmd: explorer::Cmd) {
        use explorer::Cmd;
        match cmd {
            Cmd::None => {}
            Cmd::Chart(symbol, timeframe, go) => {
                self.monitor.open_chart(&symbol, timeframe);
                if go {
                    self.set_focus(Focus::Monitor);
                }
                self.hide_monitor = false;
            }
            Cmd::AskWatch => {
                let title = "Watch a Yahoo symbol: SPY, BTC-USD, EURUSD=X, ^GSPC";
                self.modal = Some(Modal::input(title, "", Then::Watch));
            }
            Cmd::Unwatch(symbol) => {
                match self.catalog.remove_watch(&symbol) {
                    Ok(()) => self.message = Some(format!("{symbol} is off the watchlist")),
                    Err(err) => self.message = Some(err.to_string()),
                }
                self.watchlist_changed();
            }
            Cmd::Fetch(symbol, interval) => self.fetch(symbol, interval, None),
            Cmd::AskFetch => {
                let title = "Fetch SYMBOL [interval] [from YYYY-MM-DD]: SPY 1d, binance:BTCUSDT 1m, hyperliquid:BTC 1h, alpaca:SPY 5m, oanda:EUR_USD 1h, ibkr:SPY 1d";
                self.modal = Some(Modal::input(title, "", Then::Fetch));
            }
            Cmd::Refresh => {
                self.refresh_quotes();
                self.message = Some("Refreshing the quotes".into());
            }
            Cmd::Timeframe(by) => self.step_timeframe(by),
            Cmd::AskBacktest(spec) => self.backtest_form(&spec),
            Cmd::More => self.open_popover(Popover::Actions),
            Cmd::Account(env) => {
                self.monitor.open_oanda(env);
                self.set_focus(Focus::Monitor);
                self.hide_monitor = false;
            }
        }
    }

    /// Does what a key in the Monitor asked for.
    fn monitor_cmd(&mut self, cmd: monitor::Cmd) {
        use monitor::Cmd;
        match cmd {
            Cmd::None => {}
            Cmd::NewChart => {
                let title = "Chart a symbol: SPY, BTC-USD, binance:BTCUSDT, binance-usdm:ETHUSDT, hyperliquid:BTC, alpaca:SPY, oanda:EUR_USD, ibkr:SPY";
                self.modal = Some(Modal::input(title, "", Then::Chart));
            }
            Cmd::AskLowPass(period) => {
                let title = "Low-pass filter over the closes: its period in bars, empty for none";
                let period = period.unwrap_or(20).to_string();
                self.modal = Some(Modal::input(title, &period, Then::LowPass));
            }
            Cmd::EditRun(id) => {
                let spec = (self.runs.iter()).find(|run| run.id == id);
                let spec = spec.map_or_else(|| self.spec.clone(), |run| run.spec.clone());
                self.backtest_form(&spec);
            }
            Cmd::DeleteRun(id) => {
                self.modal = Some(Modal::Confirm {
                    title: format!("Delete run #{id}, its fills and its equity curve?"),
                    then: Then::DeleteRun(id),
                });
            }
            Cmd::EditLive => {
                let spec = self.monitor.live_spec.clone();
                self.open_form(form::Kind::Live, &spec);
            }
            Cmd::StartLive => self.go_live(false),
            Cmd::StopLive => self.message = Some(self.monitor.stop_live()),
            Cmd::More => self.open_popover(Popover::Actions),
            Cmd::OandaAct(env, act) => {
                self.modal = Some(match env {
                    Env::Practice => Modal::Confirm {
                        title: format!("{} on the OANDA practice account?", act.describe()),
                        then: Then::Oanda(env, act),
                    },
                    Env::Live => {
                        let title = format!(
                            "{} on the LIVE OANDA account, with real money. Type yes",
                            act.describe()
                        );
                        Modal::input(&title, "", Then::OandaLive(env, act))
                    }
                });
            }
        }
    }

    /// Starts the live run `monitor.live_spec` describes as a process of its own, which goes on
    /// when Quantika quits, and follows it in the Live tab; or follows the run going, if one
    /// is. A mainnet run starts once `confirmed`.
    fn go_live(&mut self, confirmed: bool) {
        self.monitor.open_live();
        self.set_focus(Focus::Monitor);
        if self.monitor.live_running() {
            self.message = Some("A live run is going: s stops it".into());
            return;
        }
        let home = self.catalog.home().to_owned();
        let path = live::socket(&home);
        if let Ok(stream) = UnixStream::connect(&path) {
            return attach(self.tx.clone(), stream);
        }
        let spec = self.monitor.live_spec.clone();
        let words: Vec<String> = spec.split_whitespace().map(str::to_owned).collect();
        // Said now, rather than in its log once it has started: before any question.
        if let Err(why) = commands::live_spec(&words) {
            self.message = Some(why);
            return;
        }
        if !confirmed && words.iter().any(|word| word == "--mainnet") {
            let title = "--mainnet trades real money. Type yes to start";
            self.modal = Some(Modal::input(title, "", Then::Mainnet));
            return;
        }
        let log = live::log(&home);
        let started = File::create(&log).and_then(|out| {
            std::process::Command::new(std::env::current_exe()?)
                .arg("live")
                .args(&words)
                .env("QUANTIKA_HOME", &home)
                .stdin(Stdio::null())
                .stdout(out.try_clone()?)
                .stderr(out)
                // Out of the terminal's process group, so closing the terminal leaves it be.
                .process_group(0)
                .spawn()
        });
        let mut child = match started {
            Ok(child) => child,
            Err(err) => {
                self.message = Some(format!("Couldn't start the live run: {err}"));
                return;
            }
        };
        // Running from now, so a second Enter doesn't start another before this one serves.
        self.monitor.live = Some(Run::new(spec));
        self.message = Some("Starting the live run".into());
        let tx = self.tx.clone();
        thread::spawn(move || {
            loop {
                if let Ok(stream) = UnixStream::connect(&path) {
                    attach(tx, stream);
                    break;
                }
                if let Ok(Some(_)) = child.try_wait() {
                    let said = fs::read_to_string(&log).unwrap_or_default();
                    let why = said.lines().last().unwrap_or("it ended at once");
                    let why = why.strip_prefix("quantika-cli: ").unwrap_or(why);
                    let _ = tx.send(Event::Live(Update::Done(Err(why.to_owned()))));
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            let _ = child.wait(); // Not to leave a zombie while the app runs.
        });
    }

    /// Keys handled before the focused pane sees them, including the Terminal pane.
    fn on_global_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::F(1) && key.modifiers.is_empty() {
            self.command_menu();
            return true;
        }
        // Not in the Terminal pane, where Ctrl+B runs a command in the background.
        if key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('b')
            && self.focus != Focus::Terminal
        {
            self.show_panes(self.hide_explorer, !self.hide_monitor);
            return true;
        }
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('q') {
            self.quit();
            return true;
        }
        // The Quantika window's Ctrl+Shift+W closes this project's tab, by quitting.
        if self.in_window
            && key.modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT
            && matches!(key.code, KeyCode::Char('w' | 'W'))
        {
            self.leave(Then::Quit);
            return true;
        }
        if key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT {
            let step = match key.code {
                KeyCode::Left => -2,
                KeyCode::Right => 2,
                KeyCode::Char('t' | 'T') => return self.reopen_tab(),
                KeyCode::Char('d' | 'D') => return self.duplicate_tab(),
                KeyCode::Char('r' | 'R') => return self.rename_tab(),
                _ => return false,
            };
            // Alt+Shift+←/→ moves the focused pane's border, or the Terminal's on that side.
            let border = match (self.focus, step < 0) {
                (Focus::Terminal, true) => Focus::Explorer,
                (Focus::Terminal, false) => Focus::Monitor,
                (pane, _) => pane,
            };
            if let Some(edge) = self.areas.edge(border) {
                self.resize(border, edge.saturating_add_signed(step));
            }
            return true;
        }
        if key.modifiers != KeyModifiers::ALT {
            return false;
        }
        match key.code {
            KeyCode::Left => self.walk_tabs(-1),
            KeyCode::Right => self.walk_tabs(1),
            // The panes sit in one row: nothing above or below.
            KeyCode::Up | KeyCode::Down => {}
            KeyCode::Char(digit @ '1'..='9') => self.show_tab(digit as usize - '1' as usize),
            KeyCode::Char('z') => self.zoom = !self.zoom,
            KeyCode::Char('t') => self.new_tab(),
            KeyCode::Char('w') => self.close_tab(),
            KeyCode::Char('o') => self.leave(Then::Switch(None)),
            KeyCode::Char('r') if self.in_window => {
                self.window_command("rename", self.window_pane);
            }
            KeyCode::Home => self.walk_end(true),
            KeyCode::End => self.walk_end(false),
            KeyCode::PageUp => self.cycle_tab(-1),
            KeyCode::PageDown => self.cycle_tab(1),
            _ => return false,
        }
        true
    }

    /// Quits, for good or to the welcome, asking first when that would close the Terminal's
    /// tabs. Quantika can't tell whether a tab is mid-task, so an open one always asks.
    fn leave(&mut self, then: Then) {
        if self.terms.tabs.is_empty() {
            return self.finish(then, String::new());
        }
        let what = match &then {
            Then::Switch(None) => "Open another folder?".to_owned(),
            Then::Switch(Some(dir)) => format!("Open {}?", welcome::tilde(dir, &home())),
            _ => "Quit?".to_owned(),
        };
        let title = format!("Terminal will be closed. {what}");
        self.modal = Some(Modal::Confirm { title, then });
    }

    /// Ctrl+Q: quits, or in the Quantika window with other tabs, asks whether to quit them too.
    fn quit(&mut self) {
        let others = match self.window_pane {
            Some(pane) if self.in_window => session::other_tabs(&self.config_path, pane),
            _ => 0,
        };
        if others == 0 {
            return self.leave(Then::Quit);
        }
        let items = vec![
            format!("Quit {}: this tab", self.project_name()),
            format!("{QUIT_ALL}{} tabs, to reopen them next time", others + 1),
        ];
        self.modal = Some(Modal::pick("Quit", items, Then::QuitTabs));
    }

    fn new_tab(&mut self) {
        match self.focus {
            Focus::Terminal => self.terms.new_menu(),
            Focus::Monitor => self.monitor_cmd(monitor::Cmd::NewChart),
            Focus::Explorer => {}
        }
    }

    /// Alt+Shift+T: opens again the focused pane's tab that closed last. Returns that it took
    /// the key, as the next two do.
    fn reopen_tab(&mut self) -> bool {
        let reopened = match self.focus {
            Focus::Terminal => self.terms.reopen(),
            Focus::Monitor => Ok(self.monitor.reopen()),
            Focus::Explorer => return true,
        };
        match reopened {
            Ok(true) => {}
            Ok(false) => self.message = Some("No closed tab to reopen".to_owned()),
            Err(err) => self.message = Some(err),
        }
        true
    }

    /// Alt+Shift+D: a new tab like the focused one: the same program, or the same chart.
    fn duplicate_tab(&mut self) -> bool {
        match self.focus {
            Focus::Terminal => {
                if let Err(err) = self.terms.duplicate() {
                    self.message = Some(err);
                }
            }
            Focus::Monitor if !self.monitor.duplicate() => {
                self.message = Some("Only a chart's tab can be duplicated".to_owned());
            }
            Focus::Monitor | Focus::Explorer => {}
        }
        true
    }

    /// Alt+Shift+R: names the focused Terminal tab, in place of its program's title.
    fn rename_tab(&mut self) -> bool {
        match self.focus {
            Focus::Terminal => {
                let active = self.terms.programs().into_iter().find(|tab| tab.active);
                match active {
                    Some(tab) => self.ask_tab_name(tab.number),
                    None => self.message = Some("Pick what the tab runs first".to_owned()),
                }
            }
            Focus::Monitor => {
                self.message = Some("Monitor tabs are named by what they show".to_owned());
            }
            Focus::Explorer => {}
        }
        true
    }

    /// Asks the new name of the Terminal tab with this number, which is the active one.
    fn ask_tab_name(&mut self, number: u64) {
        let name = self.terms.name(number).unwrap_or_default();
        // By its place, as its title shows it.
        let place = self.terms.active + 1;
        let title = format!("Rename tab {place} to (empty for its program's title)");
        self.modal = Some(Modal::input(title, &name, Then::RenameTab(number)));
    }

    fn close_tab(&mut self) {
        match self.focus {
            Focus::Terminal => self.terms.close_tab(),
            Focus::Monitor => self.monitor.close_tab(),
            Focus::Explorer => {}
        }
    }

    /// Alt+←/→: the previous or next tab, on into the next pane past the last. See [`walk`].
    fn walk_tabs(&mut self, delta: isize) {
        let (tabs, at) = self.stop();
        let (pane, tab) = walk(tabs, self.focus, at, delta);
        self.set_focus(pane);
        self.show_tab(tab);
    }

    /// Each pane's count of tabs, and which the focused pane shows: where Alt+←/→ walks from.
    fn stop(&self) -> ([usize; 3], usize) {
        let tabs = [
            explorer::TABS.len(),
            self.terms.tabs.len(),
            self.monitor.tabs.len(),
        ];
        let at = match self.focus {
            Focus::Explorer => self.explorer.tab,
            Focus::Terminal => self.terms.active,
            Focus::Monitor => self.monitor.active,
        };
        (tabs, at)
    }

    /// Alt+Home and Alt+End: Alt+←/→'s first stop or its last.
    fn walk_end(&mut self, first: bool) {
        let (pane, tab) = match first {
            true => (Focus::Explorer, 0),
            false => (Focus::Monitor, self.monitor.tabs.len().saturating_sub(1)),
        };
        self.set_focus(pane);
        self.show_tab(tab);
    }

    /// A click on the Quantika window's tab `index`, drawn at `at`, or on the + after them: the
    /// left button goes to it, or drags it to another place, the middle one closes it and the
    /// right one opens its menu.
    fn on_window_tab(&mut self, index: usize, button: MouseButton, at: Rect) {
        let Some(pane) = self.window_tabs.get(index).map(|tab| tab.pane) else {
            return self.ask_window("tab"); // The +.
        };
        match button {
            // It goes there when the button comes up, unless that's on another tab.
            MouseButton::Left => self.window_drag = Some(index),
            MouseButton::Middle => self.ask_window(&format!("close {pane}")),
            MouseButton::Right => {
                self.menu_pane = Some(pane);
                self.anchor = Some(at);
                self.open_popover(Popover::ProjectTab);
            }
        }
    }

    /// The left button, down on project tab `from`, came up on tab `to`, if on one: the same tab
    /// is a click, which goes to it, and another moves the tab there.
    fn drop_window_tab(&mut self, from: usize, to: Option<usize>) {
        let count = self.window_tabs.len();
        let Some(to) = to.filter(|&to| to < count && from < count) else {
            return;
        };
        let pane = self.window_tabs[from].pane;
        if to != from {
            // Moved here at once, for the row not to wait on the window's record.
            let tab = self.window_tabs.remove(from);
            self.window_tabs.insert(to, tab);
            self.ask_window(&format!("move {pane} {to}"));
        } else if Some(pane) != self.window_pane {
            self.ask_window(&format!("activate {pane}"));
        }
    }

    /// Reads the Quantika window's record of its tabs again, if it changed.
    fn read_window(&mut self) {
        let Some(pane) = self.window_pane.filter(|_| self.in_window) else {
            return;
        };
        let file = session::window_file(&self.config_path);
        let changed = fs::metadata(&file).and_then(|meta| meta.modified()).ok();
        if changed.is_none() || changed != self.window_read {
            self.window_read = changed;
            let tabs = session::window_tabs(&self.config_path, pane);
            self.needs_draw |= tabs != self.window_tabs;
            self.window_tabs = tabs;
        }
    }

    /// Whether this draws the Quantika window's tabs: when it has more than this one.
    fn draws_window_tabs(&self) -> bool {
        self.in_window && self.window_tabs.len() > 1
    }

    /// The Quantika window's tabs on the top row, then a +: each
    /// with its number, its title and what its agents are doing, this one's as they are now.
    fn draw_window_tabs(&mut self, frame: &mut Frame, area: Rect) {
        const PLUS: &str = " + ";
        let tabs = &self.window_tabs;
        let titles: Vec<String> = (tabs.iter().enumerate())
            .map(|(index, tab)| format!("{}: {}", index + 1, tab.title))
            .collect();
        let marks: Vec<Span<'static>> = (tabs.iter())
            .map(|tab| match Some(tab.pane) == self.window_pane {
                true => agents_mark(self.terms.statuses()),
                false => agents_mark(tab.agents),
            })
            .collect();
        let active = (tabs.iter())
            .position(|tab| Some(tab.pane) == self.window_pane)
            .unwrap_or(0);
        let room = Rect {
            width: area.width.saturating_sub(PLUS.width() as u16),
            ..area
        };
        let (mut line, mut hits) = tab_line(&titles, &marks, active, room);
        let plus = Rect::new(area.x + line.width() as u16, area.y, PLUS.width() as u16, 1);
        line.spans
            .push(Span::styled(PLUS, Style::new().fg(Color::Gray)));
        hits.0.push((titles.len(), plus.intersection(area)));
        frame.render_widget(Paragraph::new(line), area);
        self.window_hits = hits;
    }

    /// Has the Quantika window do `what` to the project tab with this `pane`. Its new name is
    /// asked for here first.
    fn window_command(&mut self, what: &str, pane: Option<u64>) {
        let Some(pane) = pane.filter(|_| self.in_window) else {
            return self.ask_window(what);
        };
        if what != "rename" {
            return self.ask_window(&format!("{what} {pane}"));
        }
        let tab = self.window_tabs.iter().find(|tab| tab.pane == pane);
        let name = tab.map_or_else(|| self.project_name(), |tab| tab.title.clone());
        let title = "Rename the project tab to (empty for its project's name)";
        self.modal = Some(Modal::input(title, &name, Then::RenameProject(pane)));
    }

    /// Asks the Quantika window to do `what`: see `App::ask` in `desktop/src/main.rs`.
    fn ask_window(&mut self, what: &str) {
        if !self.in_window {
            self.message = Some("Only in the Quantika window".into());
            return;
        }
        // Counted, so asking the same again is still a change the window hears.
        self.window_asks += 1;
        let value = format!("{what} {}", self.window_asks);
        self.to_terminal += &theme::user_var("QUANTIKA_DO", &value);
    }

    /// Whether to offer `command`: those the Quantika window runs only in it.
    fn offers(&self, command: &Command) -> bool {
        self.in_window || !matches!(command.action, Action::Window(_))
    }

    /// Shows the focused pane's tab `index`, if it has one.
    fn show_tab(&mut self, index: usize) {
        match self.focus {
            Focus::Explorer if index < explorer::TABS.len() => self.explorer.tab = index,
            Focus::Terminal if index < self.terms.tabs.len() => self
                .terms
                .cycle(index as isize - self.terms.active as isize),
            Focus::Monitor => self.monitor.show(index),
            _ => {}
        }
    }

    fn cycle_tab(&mut self, delta: isize) {
        match self.focus {
            Focus::Explorer => self.explorer.cycle(delta),
            Focus::Terminal => self.terms.cycle(delta),
            Focus::Monitor => self.monitor.cycle(delta),
        }
    }

    /// Copies through the terminal to the system clipboard.
    fn copy(&mut self, text: String) {
        #[cfg(not(test))] // Running the tests shouldn't overwrite the clipboard.
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::clipboard::CopyToClipboard::to_clipboard_from(&text)
        );
        #[cfg(test)]
        drop(text);
    }

    fn on_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.as_mut() else {
            return;
        };
        match modal {
            Modal::Shell { term, cwd } => match (key.code, key.modifiers) {
                (KeyCode::Esc, _) => self.modal = None,
                (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                    let dir = term.cwd().unwrap_or_else(|| cwd.clone());
                    self.open_project(dir);
                }
                _ => term.on_key(key, &mut false),
            },
            Modal::Confirm { .. } => match key.code {
                KeyCode::Char('y' | 'Y') => {
                    if let Some(Modal::Confirm { then, .. }) = self.modal.take() {
                        self.finish(then, String::new());
                    }
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => self.modal = None,
                _ => {}
            },
            Modal::Form(form) => match form.on_key(key) {
                form::Outcome::None => {}
                form::Outcome::Cancel => {
                    // What was typed into a backtest's form is there next time.
                    if form.kind == form::Kind::Backtest {
                        self.spec = form.words().join(" ");
                    }
                    self.modal = None;
                }
                form::Outcome::Submit => self.submit_form(),
            },
            Modal::Input { input, .. } => match key.code {
                KeyCode::Esc => self.modal = None,
                KeyCode::Enter => {
                    if let Some(Modal::Input { input, then, .. }) = self.modal.take() {
                        self.finish(then, input.text().to_owned());
                    }
                }
                _ => drop(input.edit_key(key)),
            },
            Modal::Pick {
                items,
                filter,
                shown,
                selected,
                ..
            } => {
                let last = shown.len().saturating_sub(1);
                match key.code {
                    KeyCode::Esc => return self.close_modal(),
                    KeyCode::Enter => return self.choose(),
                    KeyCode::Tab => return self.toggle_skill(),
                    KeyCode::Left | KeyCode::Right => {
                        return self.step_tab(key.code == KeyCode::Right);
                    }
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(last),
                    KeyCode::PageUp => *selected = selected.saturating_sub(10),
                    KeyCode::PageDown => *selected = (*selected + 10).min(last),
                    KeyCode::Backspace => {
                        filter.pop();
                        *shown = rank(items, filter);
                        *selected = 0;
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        filter.push(c);
                        *shown = rank(items, filter);
                        *selected = 0;
                    }
                    _ => {}
                }
                self.preview();
            }
        }
    }

    /// Enter, or a click, on a list's row: runs it, or changes a popover's setting and stays.
    fn choose(&mut self) {
        let Some(Modal::Pick {
            items,
            shown,
            selected,
            then,
            ..
        }) = &self.modal
        else {
            return;
        };
        // The actions that didn't fit the focused pane's row, after those that did.
        if matches!(then, Then::Popover(Popover::Actions)) {
            let (actions, shown_actions, _) = self.pane_actions();
            let picked = shown.get(*selected).map(|&row| shown_actions + row);
            if let Some(Modal::Pick { anchor, .. }) = self.modal.take() {
                self.anchor = self.anchor.or(anchor);
            }
            if let Some(&(_, code)) = picked.and_then(|index| actions.get(index)) {
                let key = KeyEvent::new(code, KeyModifiers::NONE);
                match self.focus {
                    Focus::Monitor => {
                        let cmd = self.monitor.on_key(key);
                        self.monitor_cmd(cmd);
                    }
                    _ => {
                        let cmd = self.explorer.on_key(key);
                        self.explorer_cmd(cmd);
                    }
                }
            }
            return;
        }
        // Its rows are told apart by where they are, not by their text.
        if matches!(then, Then::Popover(Popover::Skills)) {
            if let Some(index) = shown.get(*selected).copied() {
                self.choose_skill(index);
            }
            return;
        }
        let Some(mut choice) = shown.get(*selected).map(|&index| items[index].clone()) else {
            return;
        };
        // A right-click menu's rows are shorter than the commands they run.
        if let Then::Popover(kind) = then
            && let Some((_, command)) =
                (self.menu(*kind).into_iter()).find(|(row, _)| *row == choice)
        {
            choice = command.item();
        }
        if matches!(then, Then::Popover(_))
            && !(keymap::COMMANDS.iter()).any(|command| command.item() == choice)
        {
            return self.apply_setting(&choice);
        }
        if let Some(Modal::Pick { then, anchor, .. }) = self.modal.take() {
            // What a popover's command opens stays by the same button.
            self.anchor = self.anchor.or(anchor);
            self.finish(then, choice);
        }
    }

    /// The mouse over a popup. A list follows it and takes clicks. A click outside a popover
    /// closes it, and if that was on the footer, runs what was clicked, unless it was the same
    /// popover's button.
    fn on_modal_mouse(&mut self, mouse: MouseEvent) {
        let anchored = self.anchor;
        if let Some(Modal::Shell { term, cwd }) = &mut self.modal {
            let inside = (self.modal_area).contains(Position::new(mouse.column, mouse.row));
            self.needs_draw = true;
            match mouse.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown if inside => {
                    let up = mouse.kind == MouseEventKind::ScrollUp;
                    term.wheel(up, mouse.column, mouse.row);
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    if self.modal_hits.at(mouse.column, mouse.row).is_some() {
                        let dir = term.cwd().unwrap_or_else(|| cwd.clone());
                        return self.open_project(dir);
                    }
                    if inside {
                        return;
                    }
                    // Outside closes it, and runs the footer item clicked, unless it's its button.
                    self.modal = None;
                    if let Some((command, rect)) = self.footer_at(mouse.column, mouse.row)
                        && Some(rect) != anchored
                    {
                        self.anchor = Some(rect);
                        self.run_command(command);
                    }
                }
                _ => {}
            }
            return;
        }
        let row = self.modal_hits.at(mouse.column, mouse.row);
        // A form keeps what was typed into it: only Esc closes it.
        if let Some(Modal::Form(form)) = &mut self.modal {
            if let (MouseEventKind::Down(MouseButton::Left), Some(row)) = (mouse.kind, row) {
                self.needs_draw = true;
                form.click(row);
            }
            return;
        }
        let tab = self.modal_tabs.at(mouse.column, mouse.row);
        let inside = (self.modal_area).contains(Position::new(mouse.column, mouse.row));
        // The ✓ column, inside the border.
        let on_check = mouse.column <= self.modal_area.x + 2;
        let Some(Modal::Pick {
            shown,
            selected,
            then,
            ..
        }) = &mut self.modal
        else {
            return;
        };
        let open = match then {
            Then::Popover(kind) => Some(*kind),
            _ => None,
        };
        let (before, last) = (*selected, shown.len().saturating_sub(1));
        match mouse.kind {
            MouseEventKind::Moved => {
                if let Some(row) = row {
                    *selected = row;
                }
            }
            MouseEventKind::ScrollUp if inside => *selected = selected.saturating_sub(1),
            MouseEventKind::ScrollDown if inside => *selected = (*selected + 1).min(last),
            MouseEventKind::Down(MouseButton::Left) => {
                self.needs_draw = true;
                if let Some(tab) = tab {
                    return self.pick_tab(tab);
                }
                if let Some(row) = row {
                    *selected = row;
                    if open == Some(Popover::Skills) && on_check {
                        return self.toggle_skill();
                    }
                    return self.choose();
                }
                // A list in the middle of the screen keeps what was typed into it.
                if inside || (open.is_none() && anchored.is_none()) {
                    return;
                }
                self.close_modal();
                // The button of what just closed only closes it.
                if let Some((command, rect)) = self.footer_at(mouse.column, mouse.row)
                    && !matches!(command.action, Action::Popover(kind) if Some(kind) == open)
                    && Some(rect) != anchored
                {
                    self.anchor = Some(rect);
                    self.run_command(command);
                }
                return;
            }
            _ => return,
        }
        if *selected != before {
            self.needs_draw = true;
            self.preview();
        }
    }

    /// Lights up the footer item under the mouse, and redraws when that's another one.
    fn hover_footer(&mut self, column: u16, row: u16) {
        let item = |at: Option<(u16, u16)>| {
            at.and_then(|(x, y)| self.footer_at(x, y))
                .map(|(_, rect)| rect)
        };
        let hover = self
            .footer_at(column, row)
            .is_some()
            .then_some((column, row));
        self.needs_draw |= item(hover) != item(self.hover);
        self.hover = hover;
    }

    /// What the footer runs where it was clicked, and where that is.
    fn footer_at(&self, column: u16, row: u16) -> Option<(&'static Command, Rect)> {
        let pos = Position::new(column, row);
        self.footer
            .iter()
            .copied()
            .find(|(_, rect)| rect.contains(pos))
    }

    /// Runs an answered popup. Failures report in the footer.
    fn finish(&mut self, then: Then, value: String) {
        if let Err(err) = self.try_finish(then, &value) {
            self.message = Some(err);
        }
    }

    fn try_finish(&mut self, then: Then, value: &str) -> Result<(), String> {
        let text = |err: Box<dyn std::error::Error + Send + Sync>| err.to_string();
        match then {
            Then::Quit => self.should_quit = true,
            // The window keeps the tabs, with their sessions saved as they change, and closes
            // them all, this one too, once it has heard.
            Then::QuitTabs if value.starts_with(QUIT_ALL) => self.ask_window("quit"),
            Then::QuitTabs => self.leave(Then::Quit),
            Then::Switch(folder) => {
                self.switch = Some(folder);
                self.should_quit = true;
            }
            Then::RenameTab(number) => self.terms.rename(number, value),
            Then::RenameProject(pane) => {
                self.ask_window(&format!("rename {pane} {}", value.trim()));
            }
            Then::Watch => {
                let symbol = symbol_text(value);
                if symbol.is_empty() {
                    return Ok(());
                }
                if symbol.contains(':') {
                    return Err(format!(
                        "The watchlist takes Yahoo's symbols: chart {symbol} with Alt+T in the Monitor"
                    ));
                }
                let watch = Watch {
                    label: symbol.clone(),
                    name: symbol.clone(),
                    symbol,
                };
                self.catalog.add_watch(&watch).map_err(text)?;
                self.message = Some(format!("Watching {}", watch.symbol));
                self.watchlist_changed();
            }
            Then::Fetch => {
                let words: Vec<&str> = value.split_whitespace().collect();
                let Some(symbol) = words.first() else {
                    return Ok(());
                };
                let interval = match words.get(1) {
                    Some(name) => Interval::parse(name).ok_or(format!("No interval {name}"))?,
                    None => Interval::D1,
                };
                let from = match words.get(2) {
                    Some(date) => {
                        Some(parse_date(date).ok_or(format!("{date} isn't a YYYY-MM-DD date"))?)
                    }
                    None => None,
                };
                self.fetch(symbol_text(symbol), interval, from);
            }
            Then::Chart => {
                let symbol = symbol_text(value);
                if !symbol.is_empty() {
                    commands::split_symbol(&symbol)?;
                    self.monitor.open_chart(&symbol, None);
                    self.set_focus(Focus::Monitor);
                }
            }
            Then::LowPass => {
                let period = match value.trim() {
                    "" => None,
                    text => Some(
                        (text.parse().ok().filter(|&n: &usize| n > 0))
                            .ok_or(format!("{text} isn't a number of bars"))?,
                    ),
                };
                self.monitor.set_lowpass(period);
            }
            Then::Mainnet if value.trim() == "yes" => self.go_live(true),
            Then::Mainnet => self.message = Some("Not started".into()),
            Then::Oanda(env, act) => self.oanda_act(env, act),
            Then::OandaLive(env, act) if value.trim() == "yes" => self.oanda_act(env, act),
            Then::OandaLive(..) => self.message = Some("Not done".into()),
            Then::DeleteRun(id) => {
                self.catalog.delete_run(id).map_err(text)?;
                self.monitor.forget_run(id);
                self.reload();
                self.message = Some(format!("Run #{id} deleted"));
            }
            Then::Command | Then::Popover(_) => {
                let command = (keymap::COMMANDS.iter())
                    .find(|command| command.item() == value)
                    .ok_or("No such command")?;
                // On the project tab clicked, which may not be this one.
                if let (Action::Window(what), Some(pane)) = (command.action, self.menu_pane)
                    && matches!(then, Then::Popover(Popover::ProjectTab))
                {
                    self.window_command(what, Some(pane));
                    return Ok(());
                }
                self.run_command(command);
            }
        }
        Ok(())
    }

    /// Closes or cancels something on `env`'s OANDA account, on a thread of its own.
    fn oanda_act(&mut self, env: Env, act: oanda::Act) {
        self.message = Some(format!("{}…", act.describe()));
        let tx = self.tx.clone();
        thread::spawn(move || drop(tx.send(Event::Acted(env, oanda::act(env, &act)))));
    }

    /// Runs `work` on a worker thread with its own catalog, unless a job is running already.
    fn start(
        &mut self,
        label: String,
        work: impl FnOnce(&Catalog) -> Result<(String, Option<i64>), String> + Send + 'static,
    ) {
        if let Some(busy) = &self.busy {
            self.message = Some(format!("Still {busy}"));
            return;
        }
        self.busy = Some(label);
        let (home, tx) = (self.catalog.home().to_owned(), self.tx.clone());
        thread::spawn(move || {
            let result = Catalog::open(&home)
                .map_err(|err| err.to_string())
                .and_then(|catalog| work(&catalog));
            // The app may have quit meanwhile: then nobody needs the answer.
            let _ = tx.send(Event::Done(result));
        });
    }

    fn fetch(&mut self, symbol: String, interval: Interval, from: Option<Ts>) {
        let label = format!("fetching {symbol} {}", interval.name());
        self.start(label, move |catalog| {
            commands::fetch(catalog, &symbol, interval, from).map(|said| (said, None))
        });
    }

    fn backtest(&mut self) {
        let words: Vec<String> = self.spec.split_whitespace().map(str::to_owned).collect();
        let name = words.first().map_or("", String::as_str);
        let label = format!("running {name}");
        if project::names(&self.root).iter().any(|own| own == name) {
            // Built into a program of their own, which keeps the run in the catalog.
            let root = self.root.clone();
            self.start(label, move |catalog| {
                let quantika = std::env::current_exe().map_err(|err| err.to_string())?;
                let id = project::backtest(&quantika, &root, &words)?;
                let runs = catalog.runs().map_err(|err| err.to_string())?;
                let run = runs.iter().find(|run| run.id == id);
                let metric = |name: &str| {
                    let metrics = run.map_or(&[][..], |run| &run.metrics);
                    (metrics.iter())
                        .find(|(n, _)| n == name)
                        .map_or(f64::NAN, |m| m.1)
                };
                Ok((said(id, metric), Some(id)))
            });
            return;
        }
        self.start(label, move |catalog| {
            let ran = commands::backtest(catalog, &words)?;
            let metric = |name: &str| {
                (ran.report.metrics.iter())
                    .find(|(n, _)| *n == name)
                    .map_or(f64::NAN, |m| m.1)
            };
            let said = format!(
                "{}, {} events in {:.1} ms",
                said(ran.id, metric),
                ran.report.events,
                ran.elapsed.as_secs_f64() * 1000.0
            );
            Ok((said, Some(ran.id)))
        });
    }

    fn on_paste(&mut self, text: &str) {
        self.needs_draw = true;
        match &mut self.modal {
            Some(Modal::Input { input, .. }) => input.insert(text),
            Some(Modal::Form(form)) => form.paste(text),
            Some(Modal::Pick {
                items,
                filter,
                shown,
                selected,
                ..
            }) => {
                filter.push_str(&text.replace(['\r', '\n'], " "));
                *shown = rank(items, filter);
                *selected = 0;
            }
            Some(Modal::Shell { term, .. }) => term.paste(text),
            Some(Modal::Confirm { .. }) => {}
            None if self.focus == Focus::Terminal => self.terms.paste(text),
            None => {}
        }
    }

    fn on_mouse(&mut self, mouse: MouseEvent) {
        if mouse.kind == MouseEventKind::Moved {
            self.hover_footer(mouse.column, mouse.row);
        }
        if self.modal.is_some() {
            return self.on_modal_mouse(mouse);
        }
        if mouse.kind == MouseEventKind::Moved {
            return;
        }
        self.needs_draw = true;
        if let MouseEventKind::Down(button) = mouse.kind
            && let Some(index) = self.window_hits.at(mouse.column, mouse.row)
        {
            return self.on_window_tab(index, button, Rect::new(mouse.column, mouse.row, 1, 1));
        }
        if let Some(from) = self.window_drag {
            match mouse.kind {
                MouseEventKind::Drag(_) => return,
                MouseEventKind::Up(_) => {
                    self.window_drag = None;
                    let to = self.window_hits.at(mouse.column, mouse.row);
                    return self.drop_window_tab(from, to);
                }
                _ => self.window_drag = None,
            }
        }
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && let Some((command, rect)) = self.footer_at(mouse.column, mouse.row)
        {
            self.anchor = Some(rect);
            return self.run_command(command);
        }
        if self.drag_border(mouse) {
            return;
        }
        let under = self.areas.pane_at(mouse.column, mouse.row);
        // A right-click on a Terminal or Monitor tab shows it, and opens its menu.
        if mouse.kind == MouseEventKind::Down(MouseButton::Right)
            && let Some(pane) = under
            && let Some(index) = match pane {
                Focus::Terminal => self.terms.tab_at(mouse.column, mouse.row),
                Focus::Monitor => self.monitor.tab_at(mouse.column, mouse.row),
                Focus::Explorer => None,
            }
        {
            self.set_focus(pane);
            self.show_tab(index);
            self.anchor = Some(Rect::new(mouse.column, mouse.row, 1, 1));
            return self.open_popover(Popover::Tab);
        }
        self.track_selection(mouse, under);
        let target = match mouse.kind {
            MouseEventKind::Down(_) => {
                if let Some(pane) = under {
                    self.set_focus(pane);
                }
                under
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => under,
            _ => Some(self.focus),
        };
        match target {
            Some(Focus::Explorer) => {
                let cmd = self.explorer.on_mouse(mouse);
                self.explorer_cmd(cmd);
            }
            Some(Focus::Terminal) => {
                match self.terms.on_mouse(mouse) {
                    // The double click made it active.
                    Ok(Some(number)) => self.ask_tab_name(number),
                    Ok(None) => {}
                    Err(err) => self.message = Some(err),
                }
                // Dragging a tab doesn't select the text it passes over.
                if self.terms.dragging.is_some() {
                    self.selection = None;
                }
            }
            Some(Focus::Monitor) => {
                let cmd = self.monitor.on_mouse(mouse);
                self.monitor_cmd(cmd);
            }
            None => {}
        }
    }

    /// Dragging the border between two panes resizes them. Returns whether it used the mouse.
    fn drag_border(&mut self, mouse: MouseEvent) -> bool {
        match (mouse.kind, self.resizing) {
            (MouseEventKind::Down(MouseButton::Left), _) => {
                self.resizing = self.areas.border_at(mouse.column, mouse.row);
                if self.resizing.is_none() {
                    return false;
                }
                self.selection = None;
            }
            (MouseEventKind::Drag(MouseButton::Left), Some((pane, offset))) => {
                self.resize(pane, mouse.column + offset)
            }
            (MouseEventKind::Up(MouseButton::Left), Some(_)) => self.resizing = None,
            _ => return false,
        }
        true
    }

    /// Moves the left edge of the pane right of `border` to `edge`, leaving every pane at least
    /// [`MIN_PANE_WIDTH`] wide when there's room.
    fn resize(&mut self, border: Focus, edge: u16) {
        let Areas {
            explorer,
            terminal,
            monitor,
            ..
        } = self.areas;
        let total = explorer.width + terminal.width + monitor.width;
        let room = |other: u16| total.saturating_sub(other + MIN_PANE_WIDTH);
        let share = |width: u16, other: u16| {
            width.min(room(other)).max(MIN_PANE_WIDTH) as f32 / total as f32
        };
        match border {
            Focus::Explorer => {
                self.explorer_width = share(edge.saturating_sub(explorer.x), monitor.width)
            }
            Focus::Monitor => {
                self.monitor_width = share(monitor.right().saturating_sub(edge), explorer.width)
            }
            Focus::Terminal => return,
        }
        self.resized = true;
    }

    fn save_widths(&mut self) {
        let panes = json!({
            "explorer": self.explorer_width,
            "monitor": self.monitor_width,
        });
        self.save_setting("panes", panes);
    }

    /// Dragging in the Terminal pane selects text.
    fn track_selection(&mut self, mouse: MouseEvent, under: Option<Focus>) {
        let position = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let pane = under.filter(|&pane| pane == Focus::Terminal);
                self.selection = pane.map(|pane| TextSelection {
                    pane,
                    start: position,
                    end: position,
                    copy: false,
                    text: String::new(),
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(selection) = &mut self.selection {
                    selection.end = position;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match &mut self.selection {
                Some(selection) if selection.start != selection.end => selection.copy = true,
                Some(_) => {
                    self.selection = None;
                    self.open_url_at(position);
                }
                None => {}
            },
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => self.selection = None,
            _ => {}
        }
    }

    /// A click on a URL in the Terminal pane opens it, as the window can't see the click.
    fn open_url_at(&mut self, (column, row): (u16, u16)) {
        if let Some(url) = self.terms.url_at(column, row) {
            self.message = Some(match term::open_url(&url) {
                Ok(()) => format!("Opening {url}"),
                Err(err) => format!("Can't open {url}: {err}"),
            });
        }
    }

    /// Clears a message that has shown long enough, so it stops covering the footer for those
    /// who use the mouse.
    fn expire_message(&mut self) {
        if self.message.is_none() || self.message != self.message_seen.0 {
            self.message_seen = (self.message.clone(), 0);
            return;
        }
        self.message_seen.1 += 1;
        if self.message_seen.1 >= MESSAGE_SECONDS {
            self.message = None;
            self.needs_draw = true;
        }
    }

    fn draw_selection(&mut self, frame: &mut Frame) {
        let Some(selection) = &mut self.selection else {
            return;
        };
        let rect = self.areas.get(selection.pane).inner(Margin::new(1, 1));
        if rect.is_empty() {
            return;
        }
        let text = read_selection(frame.buffer_mut(), rect, selection.start, selection.end);
        let copy = std::mem::take(&mut selection.copy);
        selection.text = text.clone();
        if copy && !text.trim().is_empty() {
            self.message = Some(format!("Copied {} characters.", text.chars().count()));
            self.copy(text);
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        // The machine is measured only while the Stats popover is open.
        usage::show(match self.popover() {
            Some(Popover::Stats) => self.stats_tab,
            _ => usage::CLOSED,
        });
        let (explorer, monitor) = self.shown_widths();
        let mut area = frame.area();
        self.window_hits = TabHits::default();
        if self.draws_window_tabs() && area.height > 2 {
            self.draw_window_tabs(frame, Rect { height: 1, ..area });
            area.y += 1;
            area.height -= 1;
        }
        self.areas = Areas::compute(area, self.zoom.then_some(self.focus), explorer, monitor);
        let timeframe = self.timeframe.load(Ordering::Relaxed);
        for pane in Focus::ALL {
            let area = self.areas.get(pane);
            if area.is_empty() {
                continue;
            }
            let focused = self.focus == pane && self.modal.is_none();
            let mut block = pane_block(pane, self.focus == pane);
            // The project's name, on the middle pane or the one zoomed in.
            if pane
                == (if self.zoom {
                    self.focus
                } else {
                    Focus::Terminal
                })
            {
                block = with_name(block, pane, area.width, &self.project_name());
            }
            let inner = block.inner(area);
            frame.render_widget(block, area);
            match pane {
                Focus::Explorer => self.explorer.draw(frame, inner, focused, timeframe),
                Focus::Terminal => {
                    if let Some(err) = self.terms.draw(frame, inner, focused) {
                        self.message = Some(err);
                    }
                }
                Focus::Monitor => self.monitor.draw(frame, inner, &self.catalog, &self.runs),
            }
        }
        self.draw_selection(frame);
        self.draw_footer(frame, self.areas.status);
        if let Some(Modal::Shell { term, cwd }) = &mut self.modal {
            let shown = welcome::tilde(cwd, &home());
            (self.modal_area, self.modal_hits) = draw_shell(frame, term, &shown, self.anchor);
        } else if let Some(modal) = &self.modal {
            let is_set = |index, item: &str| match modal {
                Modal::Pick {
                    then: Then::Popover(Popover::Skills),
                    ..
                } => self.skills.mark(index),
                _ => self.is_set(item),
            };
            let stats_tabs = usage::TABS.map(str::to_owned);
            let (tabs, tiles) = match self.popover() {
                Some(Popover::Stats) => {
                    let tiles = match self.stats_tab {
                        usage::MACHINE => Some(&self.usage.machine[..]),
                        usage::QUANTIKA => Some(&self.usage.quantika[..]),
                        _ => None,
                    };
                    (Some((&stats_tabs[..], self.stats_tab)), tiles)
                }
                _ => (None, None),
            };
            (self.modal_area, self.modal_hits, self.modal_tabs) =
                draw_modal(frame, modal, self.anchor, &is_set, tabs, tiles);
        }
    }

    /// The bottom row: the buttons, then the watchlist's quotes (or instead a message, or a
    /// mode's keys), then the job running and the version. A ▴ marks the buttons that open a
    /// popover; the job and the version open one too.
    fn draw_footer(&mut self, frame: &mut Frame, area: Rect) {
        self.footer.clear();
        if area.is_empty() {
            return;
        }
        let open = match &self.modal {
            Some(Modal::Pick {
                then: Then::Popover(kind),
                ..
            }) => Some(*kind),
            _ => None,
        };
        let hovered =
            |rect: Rect| (self.hover).is_some_and(|(x, y)| rect.contains(Position::new(x, y)));
        let info = self.project_info();
        let info_width = info.iter().map(|(span, _)| span.width()).sum::<usize>() as u16;
        let [left, info_area] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(info_width.min(area.width)),
        ])
        .areas(area);
        let chip = Style::new().fg(Color::Black).bg(theme::accent());
        // Not bold: terminals brighten bold black, which then fades into the accent.
        let mut x = left.x;
        let mut spans = Vec::new();
        // A message or a mode's keys hide the buttons it needs the room of, until it goes.
        let notice = self.notice();
        let room = notice
            .as_ref()
            .map_or(0, |notice| notice.width() as u16 + 1);
        for (label, name) in keymap::FOOTER {
            let command = keymap::named(name).expect("a footer button's command");
            let kind = match command.action {
                Action::Popover(kind) => Some(kind),
                Action::Keys(_) | Action::Window(_) => None,
            };
            let mark = if kind.is_some() { " ▴ " } else { " " };
            let width = (label.width() + 1 + mark.width()) as u16;
            if x + width + room > left.right() {
                break; // Only the buttons that fit.
            }
            let rect = Rect::new(x, area.y, width, 1);
            let accent = Style::new().fg(theme::accent());
            let (style, mark_style) = if kind.is_some() && kind == open {
                (chip, chip)
            } else if hovered(rect) {
                (accent.add_modifier(Modifier::BOLD), accent)
            } else {
                (Style::new(), Style::new().fg(theme::MUTED))
            };
            spans.push(Span::styled(format!(" {label}"), style));
            spans.push(Span::styled(mark, mark_style));
            self.footer.push((command, rect));
            x += width;
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), left);
        let middle = Rect::new(x, area.y, left.right().saturating_sub(x), 1);
        let line = match notice {
            Some(mut notice) => {
                notice.spans.insert(0, Span::raw(" ")); // Keeps the line's color.
                notice
            }
            None => {
                let line = self.quotes_line(middle.width as usize);
                let rect = Rect::new(x, area.y, line.width() as u16, 1);
                if !rect.is_empty()
                    && let Some(watchlist) = keymap::named("Show the watchlist")
                {
                    self.footer.push((watchlist, rect));
                }
                if hovered(rect) {
                    line.patch_style(Modifier::UNDERLINED)
                } else {
                    line
                }
            }
        };
        frame.render_widget(Paragraph::new(line), middle);
        let mut x = info_area.x;
        let mut line = Vec::new();
        for (mut span, kind) in info {
            let width = (span.width() as u16).min(info_area.right().saturating_sub(x));
            let rect = Rect::new(x, area.y, width, 1);
            if width > 0
                && let Some(command) = keymap::popover_command(kind)
            {
                self.footer.push((command, rect));
            }
            if hovered(rect) {
                span = span.patch_style(Modifier::UNDERLINED);
            }
            x += width;
            line.push(span);
        }
        frame.render_widget(Paragraph::new(Line::from(line)), info_area);
    }

    /// A right-click menu's rows, each with the command it runs. Empty for other popovers.
    /// Monitor tabs are named by what they show, so their menu has no Rename.
    fn menu(&self, kind: Popover) -> Vec<(String, &'static Command)> {
        let rows = match kind {
            Popover::Tab => &TAB_MENU,
            Popover::ProjectTab => &PROJECT_TAB_MENU,
            _ => return Vec::new(),
        };
        (rows.iter())
            .filter(|(label, _)| {
                !(kind == Popover::Tab && self.focus == Focus::Monitor && *label == "Rename")
            })
            .filter_map(|&(label, name)| Some((label, keymap::named(name)?)))
            .map(|(label, command)| (keymap::row(label, command.keys), command))
            .collect()
    }

    /// Sizes what the data home holds in the background, for the Stats popover.
    fn count_stats(&self) {
        let (tx, home) = (self.tx.clone(), self.catalog.home().to_owned());
        thread::spawn(move || {
            let _ = tx.send(Event::Stats(usage::collect(&home)));
        });
    }

    /// The Stats popover's rows: the Data tab's, as the others draw charts instead.
    fn stats_items(&self) -> Vec<String> {
        if self.stats_tab != usage::DATA {
            return Vec::new();
        }
        let bars: i64 = self.explorer.series.iter().map(|series| series.count).sum();
        let bars = yahoo::format_price(bars as f64, 0);
        let mut rows = vec![
            usage::row(
                "Series",
                format!("{}, {bars} bars", self.explorer.series.len()),
            ),
            usage::row("Runs", self.runs.len()),
        ];
        if self.stats.is_empty() {
            rows.push("Counting...".to_owned());
        }
        rows.extend(self.stats.iter().cloned());
        rows
    }

    /// Puts the Stats popover's rows for its tab in it, if it's open.
    fn refresh_stats(&mut self) {
        let rows = self.stats_items();
        if let Some(Modal::Pick {
            then: Then::Popover(Popover::Stats),
            items,
            filter,
            shown,
            selected,
            ..
        }) = &mut self.modal
        {
            *shown = rank(&rows, filter);
            *items = rows;
            *selected = (*selected).min(shown.len().saturating_sub(1));
            self.needs_draw = true;
        }
    }

    /// ← or → in a popover with tabs: the tab before or after, if there is one.
    fn step_tab(&mut self, later: bool) {
        let now = match self.popover() {
            Some(Popover::Stats) => self.stats_tab,
            _ => return,
        };
        let tab = match later {
            true => Some(now + 1),
            false => now.checked_sub(1),
        };
        if let Some(tab) = tab {
            self.pick_tab(tab);
        }
    }

    /// A popover's tab `tab`: the Stats popover's Data, Machine or Quantika.
    fn pick_tab(&mut self, tab: usize) {
        if self.popover() == Some(Popover::Stats) && tab < usage::TABS.len() {
            self.stats_tab = tab;
            self.refresh_stats();
        }
    }

    /// The footer popover that's open, if one is.
    fn popover(&self) -> Option<Popover> {
        match self.modal {
            Some(Modal::Pick {
                then: Then::Popover(kind),
                ..
            }) => Some(kind),
            _ => None,
        }
    }

    /// Checks the project's git status on a worker thread, one check at a time.
    fn check_git(&mut self) {
        if std::mem::replace(&mut self.git_running, true) {
            return;
        }
        let (tx, root) = (self.tx.clone(), self.root.clone());
        thread::spawn(move || {
            let _ = tx.send(Event::Git(git::status(&root)));
        });
    }

    fn project_name(&self) -> String {
        (self.root.file_name()).map_or_else(
            || self.root.display().to_string(),
            |name| name.to_string_lossy().into(),
        )
    }

    /// The job running and the live run, which open the Runs popover, then the version, which
    /// opens the Project's.
    fn project_info(&self) -> Vec<(Span<'static>, Popover)> {
        let mut spans = Vec::new();
        if let Some(git) = &self.git {
            let branch = Style::new().fg(theme::BRANCH);
            if let Some(name) = &git.branch {
                let name = match name.chars().nth(BRANCH_CHARS) {
                    Some(_) => name.chars().take(BRANCH_CHARS - 1).collect::<String>() + "…",
                    None => name.clone(),
                };
                spans.push((Span::styled(format!(" ⎇ {name}"), branch), Popover::Project));
            }
            if let Some((ahead, behind)) = git.upstream
                && (ahead, behind) != (0, 0)
            {
                let text = format!(" ↑{ahead} ↓{behind}");
                spans.push((Span::styled(text, branch), Popover::Project));
            }
            spans.push(match git.changed {
                0 => (
                    Span::styled("  ✓ clean", Style::new().fg(theme::RISE)),
                    Popover::Project,
                ),
                count => (
                    Span::styled(format!("  ● {count} changed"), Style::new().fg(theme::NOTE)),
                    Popover::Project,
                ),
            });
        }
        if let Some(run) = self.monitor.live.as_ref().filter(|run| run.running) {
            let name = run.spec.split_whitespace().next().unwrap_or_default();
            let style = Style::new().fg(theme::RISE);
            spans.push((
                Span::styled(format!(" ● live {name}"), style),
                Popover::Runs,
            ));
        }
        if let Some(busy) = &self.busy {
            let style = Style::new().fg(theme::NOTE);
            spans.push((Span::styled(format!(" ⟳ {busy}…"), style), Popover::Runs));
        }
        let version = Span::styled(
            format!("  v{} ▴ ", env!("CARGO_PKG_VERSION")),
            Style::new().fg(theme::MUTED),
        );
        spans.push((version, Popover::Project));
        spans
    }

    /// A message, or the keys of a mode the Terminal is in, for the footer to show instead of
    /// the quotes. A pane's usual keys are in the Keys popover.
    fn notice(&self) -> Option<Line<'static>> {
        if let Some(message) = &self.message {
            return Some(Line::styled(message.clone(), Style::new().fg(theme::NOTE)));
        }
        let hints = match self.focus {
            Focus::Terminal => self.terms.hints(),
            Focus::Explorer | Focus::Monitor => None,
        }?;
        Some(Line::styled(hints, Style::new().fg(theme::MUTED)))
    }

    /// The watchlist's quotes that fit in `width`: a gray label, the price, and the change in
    /// green or red. Closed markets' prices are gray, and so is everything when the quotes are
    /// old. Quotes that don't all fit take turns, moving on by one every [`QUOTE_TURN`]
    /// seconds.
    fn quotes_line(&self, width: usize) -> Line<'static> {
        let muted = Style::new().fg(theme::MUTED);
        let quotes = &self.explorer.quotes;
        if !self.show_quotes {
            return Line::default();
        }
        if quotes.is_empty() {
            return match self.explorer.offline {
                true if width >= 16 => Line::styled(" markets offline", muted),
                _ => Line::default(),
            };
        }
        let stale = (self.quotes_at).is_some_and(|at| at.elapsed() > QUOTES_STALE);
        let label = yahoo::TIMEFRAMES[self.timeframe.load(Ordering::Relaxed)].0;
        let timeframe = Span::styled(format!(" {label}"), muted);
        let width = width.saturating_sub(timeframe.width());
        let quotes: Vec<[Span<'static>; 3]> = (quotes.iter())
            .map(|quote| {
                let price = if stale || !quote.open {
                    muted
                } else {
                    Style::new()
                };
                let change = match quote.direction() {
                    _ if stale => muted,
                    1 => Style::new().fg(theme::RISE),
                    -1 => Style::new().fg(theme::FALL),
                    _ => muted,
                };
                [
                    Span::styled(format!(" {} ", quote.label), muted),
                    Span::styled(quote.price_text(), price),
                    Span::styled(format!(" {} ", quote.change_text()), change),
                ]
            })
            .collect();
        let total: usize = quotes.iter().flatten().map(Span::width).sum();
        let first = if total <= width {
            0
        } else {
            (self.ticks / QUOTE_TURN) as usize % quotes.len()
        };
        let mut used = 0;
        let mut line = Vec::new();
        let count = quotes.len();
        for quote in quotes.into_iter().cycle().skip(first).take(count) {
            used += quote.iter().map(Span::width).sum::<usize>();
            if used > width {
                break;
            }
            line.extend(quote);
        }
        if !line.is_empty() {
            line.insert(0, timeframe);
        }
        Line::from(line)
    }
}

/// The percent a Layout popover's opacity row is for.
fn opacity_in(item: &str) -> Option<u8> {
    let percent = item.strip_prefix(OPACITY)?.split('%').next()?;
    percent.parse().ok()
}

/// The Explorer and Monitor panes' shares of the width from the settings, or the defaults.
fn saved_widths(config: &Value) -> (f32, f32) {
    let share = |key: &str, default: f32| {
        (config["panes"][key].as_f64())
            .map(|share| share as f32)
            .filter(|share| (0.0..0.9).contains(share))
            .unwrap_or(default)
    };
    let (_, explorer, monitor) = LAYOUTS[0];
    (share("explorer", explorer), share("monitor", monitor))
}

/// The bordered frame around a pane, highlighted when focused.
pub fn pane_block(pane: Focus, focused: bool) -> Block<'static> {
    let (border, title) = if focused {
        (
            Style::new().fg(theme::accent()),
            Style::new()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (
            Style::new().fg(Color::DarkGray),
            Style::new().fg(Color::Gray),
        )
    };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Span::styled(pane.title(), title))
}

/// `block` with the project's name in the middle of its top border, if it fits beside the pane's
/// own title, `width` columns wide.
fn with_name(block: Block<'static>, pane: Focus, width: u16, name: &str) -> Block<'static> {
    let name = format!(" {name} ");
    let room = width.saturating_sub(name.width() as u16 + 2) / 2;
    if room < pane.title().width() as u16 + 2 {
        return block;
    }
    block.title(Line::styled(name, Style::new().fg(Color::DarkGray)).centered())
}

/// What a project's agents are doing, for its tab, from how many wait on an answer, work, are
/// done and failed: `?2` for two waiting, else the mark of the first of failed, working and done.
fn agents_mark([blocked, working, done, failed]: [usize; 4]) -> Span<'static> {
    let status = match () {
        _ if blocked > 0 => {
            let chip = term::mark(term::Status::Blocked);
            return Span::styled(format!("?{blocked}"), chip.style);
        }
        _ if failed > 0 => term::Status::Error,
        _ if working > 0 => term::Status::Working,
        _ if done > 0 => term::Status::Done,
        _ => term::Status::Idle,
    };
    term::mark(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_arrows_walk_every_pane() {
        // Explorer's 3 tabs, no Terminal tab yet, 2 Monitor tabs.
        let tabs = [3, 0, 2];
        assert_eq!(walk(tabs, Focus::Explorer, 2, 1), (Focus::Terminal, 0));
        assert_eq!(walk(tabs, Focus::Terminal, 0, 1), (Focus::Monitor, 0));
        assert_eq!(
            walk(tabs, Focus::Monitor, 1, 1),
            (Focus::Explorer, 0),
            "round"
        );
        assert_eq!(walk(tabs, Focus::Explorer, 0, -1), (Focus::Monitor, 1));
    }

    #[test]
    fn a_right_click_on_a_monitor_tab_opens_its_menu_which_runs_its_commands() {
        let home = std::env::temp_dir().join(format!("quantika-app-menu-{}", std::process::id()));
        let catalog = Catalog::open(&home).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(64);
        let mut app = App::new(home.clone(), catalog, tx);
        app.monitor.open_chart("SPY", None);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        // The first tab, inside the Monitor's border.
        let pane = app.areas.get(Focus::Monitor);
        let tab = Rect::new(pane.x + 1, pane.y + 1, 1, 1);
        assert_eq!(app.monitor.tab_at(tab.x + 1, tab.y), Some(0));
        let click = |kind| {
            Event::Input(TermEvent::Mouse(MouseEvent {
                kind,
                column: tab.x + 1,
                row: tab.y,
                modifiers: KeyModifiers::NONE,
            }))
        };
        app.handle(click(MouseEventKind::Down(MouseButton::Right)));
        assert_eq!(app.focus, Focus::Monitor);
        let Some(Modal::Pick { items, .. }) = &app.modal else {
            panic!("the tab's menu opens");
        };
        let rows: Vec<&str> = items
            .iter()
            .map(|item| item.split("  ").next().unwrap())
            .collect();
        assert_eq!(
            rows,
            [
                "New tab",
                "Reopen the tab closed last",
                "Duplicate",
                "Close"
            ],
            "no Rename for a Monitor tab"
        );
        // Duplicate, then close the copy and bring it back.
        let key = |code| Event::Input(TermEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        assert_eq!((app.monitor.tabs.len(), app.monitor.active), (2, 1));
        // The copy at a shorter timeframe, as a copy is for. One just like an open tab
        // reopens as that tab.
        app.handle(key(KeyCode::Char('[')));
        app.handle(Event::Input(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('w'),
            KeyModifiers::ALT,
        ))));
        assert_eq!(app.monitor.tabs.len(), 1);
        app.handle(Event::Input(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('T'),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        ))));
        assert_eq!(app.monitor.tabs.len(), 2, "Alt+Shift+T reopens it");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn the_quantika_window_s_tabs_are_on_the_top_row_with_a_menu_and_move_by_dragging() {
        use MouseButton::{Left, Middle, Right};
        let home = std::env::temp_dir().join(format!("quantika-app-window-{}", std::process::id()));
        let catalog = Catalog::open(&home).unwrap();
        let (tx, _rx) = std::sync::mpsc::sync_channel(64);
        let mut app = App::new(home.clone(), catalog, tx);
        app.in_window = true;
        app.window_pane = Some(7);
        // Next to the test's own settings file, in a temp folder of its own.
        let record = session::window_file(&app.config_path);
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let write = |tabs: Value| {
            let windows = json!([{"active": 0, "tabs": tabs}]);
            fs::write(&record, windows.to_string()).unwrap();
        };
        write(json!([
            {"pane": 3, "root": "/x/tides", "title": "tides", "agents": "1 0 0 0"},
            {"pane": 7, "root": "/x/harbor", "title": "harbor"},
            {"pane": 9, "root": "/x/zsh", "title": "zsh"},
        ]));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
        let mut top = |app: &mut App| {
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            (0..buffer.area.width)
                .map(|x| buffer[(x, 0)].symbol())
                .collect::<String>()
        };
        app.handle(Event::Tick);
        let row = top(&mut app);
        assert!(
            row.starts_with(" 1: tides ?1  2: harbor  3: zsh  + "),
            "{row}"
        );
        let at = |app: &App, index: usize| {
            let rect = app.window_hits.rect(index).unwrap();
            (rect.x + 1, rect.y)
        };
        let mouse = |app: &mut App, kind, (column, row)| {
            app.handle(Event::Input(TermEvent::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })));
        };
        let (tides, zsh, plus) = (at(&app, 0), at(&app, 2), at(&app, 3));
        let asked = |app: &App, what: &str| {
            app.to_terminal
                .ends_with(&theme::user_var("QUANTIKA_DO", what))
        };
        app.to_terminal.clear();
        mouse(&mut app, MouseEventKind::Down(Left), zsh);
        mouse(&mut app, MouseEventKind::Up(Left), zsh);
        assert!(asked(&app, "activate 9 1"), "{}", app.to_terminal);
        mouse(&mut app, MouseEventKind::Down(Middle), zsh);
        assert!(asked(&app, "close 9 2"));
        mouse(&mut app, MouseEventKind::Down(Left), plus);
        assert!(asked(&app, "tab 3"));

        // Its menu acts on the tab clicked, not on this one.
        mouse(&mut app, MouseEventKind::Down(Right), tides);
        let Some(Modal::Pick { items, title, .. }) = &app.modal else {
            panic!("the tab's menu opens");
        };
        assert_eq!(title, "1: tides");
        let rows: Vec<&str> = (items.iter())
            .map(|item| item.split("  ").next().unwrap())
            .collect();
        assert_eq!(
            rows,
            [
                "New project tab",
                "Reopen the tab closed last",
                "Duplicate",
                "Rename",
                "Close"
            ]
        );
        let key = |code| Event::Input(TermEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(asked(&app, "duplicate 3 4"));

        // Renaming asks for the name here, and an empty one gives it back its project's.
        mouse(&mut app, MouseEventKind::Down(Right), tides);
        (0..3).for_each(|_| app.handle(key(KeyCode::Down)));
        app.handle(key(KeyCode::Enter));
        app.handle(Event::Input(TermEvent::Paste("low tides".into())));
        app.handle(key(KeyCode::Enter));
        assert!(asked(&app, "rename 3 low tides 5"), "{}", app.to_terminal);
        app.handle(Event::Input(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::ALT,
        ))));
        app.handle(key(KeyCode::Backspace));
        app.handle(key(KeyCode::Enter));
        assert!(asked(&app, "rename 7  6"), "Alt+R is for this tab");

        // Dragged onto another tab, it takes its place, at once.
        mouse(&mut app, MouseEventKind::Down(Left), tides);
        mouse(&mut app, MouseEventKind::Drag(Left), zsh);
        mouse(&mut app, MouseEventKind::Up(Left), zsh);
        assert!(asked(&app, "move 3 2 7"));
        let row = top(&mut app);
        assert!(row.starts_with(" 1: harbor  2: zsh  3: tides ?1 "), "{row}");

        // Ctrl+Q asks whether to quit this tab or all of them.
        app.handle(Event::Input(TermEvent::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        ))));
        let Some(Modal::Pick { items, .. }) = &app.modal else {
            panic!("Ctrl+Q asks");
        };
        assert_eq!(
            items[1],
            format!("{QUIT_ALL}3 tabs, to reopen them next time")
        );
        app.handle(key(KeyCode::Down));
        app.handle(key(KeyCode::Enter));
        assert!(asked(&app, "quit 8"));

        // Alone in the window, it draws no tabs.
        write(json!([{"pane": 7, "root": "/x/harbor", "title": "harbor"}]));
        app.window_read = None;
        app.handle(Event::Tick);
        assert!(!top(&mut app).contains("1: harbor"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn panes_share_the_width_and_borders_can_be_grabbed() {
        let areas = Areas::compute(Rect::new(0, 0, 100, 30), None, 0.2, 0.4);
        assert_eq!((areas.explorer.width, areas.monitor.width), (20, 40));
        assert_eq!(areas.terminal.x, 20);
        assert_eq!(areas.status, Rect::new(0, 29, 100, 1));
        assert_eq!(areas.border_at(19, 5), Some((Focus::Explorer, 1)));
        assert_eq!(areas.border_at(60, 5), Some((Focus::Monitor, 0)));
        assert_eq!(areas.pane_at(70, 5), Some(Focus::Monitor));
        let zoomed = Areas::compute(Rect::new(0, 0, 100, 30), Some(Focus::Monitor), 0.2, 0.4);
        assert!(zoomed.explorer.is_empty() && zoomed.terminal.is_empty());
        assert_eq!(zoomed.border_at(19, 5), None);
    }

    #[test]
    fn research_rows_type_the_last_backtest_s_command() {
        let spec = "sma_cross --symbols SPY fast=20 slow=100";
        let line = |item, exe| research(item, exe, spec).0;
        assert_eq!(
            line(SWEEP, "/usr/bin/quantika-cli"),
            "/usr/bin/quantika-cli sweep sma_cross --symbols SPY fast=20 slow=100"
        );
        assert_eq!(
            line(WALK, "quantika-cli"),
            "quantika-cli walk sma_cross --symbols SPY fast=20 slow=100 --train 3y --test 1y"
        );
        assert_eq!(
            research(MONTE_CARLO, "/my bin/it's", "x --ticks").0,
            r"'/my bin/it'\''s' mc x --ticks --paths 10000"
        );
        let ticked = "x --ticks --latency-ms 5 fast=5";
        assert_eq!(research(SWEEP, "q", ticked).0, "q sweep x fast=5");
    }

    #[test]
    fn typed_symbols_and_popover_rows_read_right() {
        assert_eq!(symbol_text(" spy "), "SPY");
        assert_eq!(symbol_text("Binance:btcusdt"), "binance:BTCUSDT");
        assert_eq!(run_in("#12   sma_cross  +1.00%"), Some(12));
        assert_eq!(run_in(NEW_BACKTEST), None);
        assert_eq!(run_in(SWEEP), None);
        assert_eq!(opacity_in("Window opacity: 70% (default)"), Some(70));
    }

    #[test]
    fn a_selection_reads_like_text() {
        let rect = Rect::new(0, 0, 6, 3);
        let mut buffer = ScreenBuffer::empty(rect);
        buffer.set_string(0, 0, "ab cd", Style::new());
        buffer.set_string(0, 1, "efgh", Style::new());
        buffer.set_string(0, 2, "ij", Style::new());
        assert_eq!(
            read_selection(&mut buffer, rect, (3, 0), (1, 2)),
            "cd\nefgh\nij"
        );
        assert!(buffer[(3, 0)].modifier.contains(Modifier::REVERSED));
    }
}
