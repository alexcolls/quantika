//! quantika-cli: the terminal app with no arguments, and commands with them.

mod app;
mod chart;
mod claude;
mod commands;
mod explorer;
mod form;
mod git;
mod keymap;
mod live;
mod media;
mod modal;
mod monitor;
mod oanda;
mod session;
mod shell;
mod skills;
mod term;
mod theme;
mod ui;
mod usage;
mod welcome;

use std::io::{self, IsTerminal, stdout};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::SetTitle;
use quantika_core::Interval;
use quantika_core::time::{now, parse_date};
use quantika_data::{Catalog, default_home};
use tokio::signal::unix::{SignalKind, signal};

use app::{App, Event};

const USAGE: &str = "usage:
  quantika-cli [FOLDER]         the terminal app, in a project folder
  quantika-cli fetch SYMBOL… [--interval 1d] [--from YYYY-MM-DD]
                                Yahoo's SPY, or binance:BTCUSDT, binance-usdm:BTCUSDT,
                                hyperliquid:BTC, alpaca:SPY, oanda:EUR_USD, ibkr:SPY
  quantika-cli fetch SYMBOL… --ticks --from YYYY-MM-DD [--to YYYY-MM-DD]
                                Binance's trades of each day, to replay
  quantika-cli ls
  quantika-cli strategies
  quantika-cli bench [--instruments 100] [--bars 100000]
  quantika-cli --version
  quantika-cli ";

/// Tells the Quantika window that quantika-cli runs, so it passes Alt+1-4 and Alt+arrows
/// through. Base64 for "1".
const USER_VAR_SET: &str = "\x1b]1337;SetUserVar=QUANTIKA=MQ==\x07";
/// Also clears what the Quantika window's tab record reads, see `desktop/quantika.lua`: the
/// project's folder, what its agents were doing, and that this drew the window's tabs.
const USER_VAR_CLEAR: &str = concat!(
    "\x1b]1337;SetUserVar=QUANTIKA=\x07",
    "\x1b]1337;SetUserVar=QUANTIKA_ROOT=\x07",
    "\x1b]1337;SetUserVar=QUANTIKA_AGENTS=\x07",
    "\x1b]1337;SetUserVar=QUANTIKA_TABS=\x07",
);
/// Set by the Quantika window for a second tab on a project, as a duplicate: see `App::fresh`.
const FRESH_VAR: &str = "QUANTIKA_FRESH";
/// Saves the terminal's title, and puts it back.
const TITLE_PUSH: &str = "\x1b[22;0t";
const TITLE_POP: &str = "\x1b[23;0t";
const FRAME: Duration = Duration::from_millis(16);
/// How long one batch may drain events before a frame gets a chance to draw.
const DRAIN_BUDGET: Duration = Duration::from_millis(8);
/// Bounded so a flood like `yes` blocks the reader instead of growing memory.
const CHANNEL_SIZE: usize = 32;
/// The commands. Any other first argument is the folder the app opens.
const COMMANDS: [&str; 10] = [
    "fetch",
    "ls",
    "strategies",
    "backtest",
    "sweep",
    "walk",
    "mc",
    "live",
    "oanda",
    "bench",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some(command) if COMMANDS.contains(&command) => run(command, &args[1..]),
        Some("-h" | "--help" | "help") => {
            println!(
                "{USAGE}{}\n  quantika-cli {}\n  quantika-cli {}\n  quantika-cli {}\n  quantika-cli {}\n  quantika-cli {}",
                commands::BACKTEST_USAGE,
                commands::SWEEP_USAGE,
                commands::WALK_USAGE,
                commands::MC_USAGE,
                commands::LIVE_USAGE,
                oanda::USAGE
            );
            Ok(())
        }
        // The Quantika window's shells start through here, for the git branch in their prompt.
        Some("--shell") => Err(shell::login().to_string()),
        Some("-V" | "--version") => {
            println!("quantika-cli {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        folder => tui(folder.map(str::to_owned)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quantika-cli: {err}");
            ExitCode::FAILURE
        }
    }
}

fn catalog() -> Result<Catalog, String> {
    let home = default_home();
    Catalog::open(&home).map_err(|err| format!("{}: {err}", home.display()))
}

/// The value after `--name` in `args`, if it is there.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|arg| arg == name)?;
    args.get(at + 1).map(String::as_str)
}

fn run(command: &str, args: &[String]) -> Result<(), String> {
    match command {
        "fetch" => {
            let interval = match option(args, "--interval") {
                Some(name) => Interval::parse(name).ok_or_else(|| format!("no interval {name}"))?,
                None => Interval::D1,
            };
            let date = |name| match option(args, name) {
                Some(date) => (parse_date(date).map(Some))
                    .ok_or_else(|| format!("{date} isn't a YYYY-MM-DD date")),
                None => Ok(None),
            };
            let (from, to) = (date("--from")?, date("--to")?);
            let ticks = args.iter().any(|arg| arg == "--ticks");
            match (ticks, from, to) {
                (true, None, _) => return Err("fetch --ticks from when? --from YYYY-MM-DD".into()),
                (false, _, Some(_)) => return Err("--to goes with --ticks".into()),
                _ => {}
            }
            let mut symbols = Vec::new();
            let mut words = args.iter();
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--interval" | "--from" | "--to" => drop(words.next()),
                    "--ticks" => {}
                    flag if flag.starts_with("--") => {
                        return Err(format!("fetch has no option {flag}"));
                    }
                    symbol => symbols.push(symbol),
                }
            }
            if symbols.is_empty() {
                return Err("fetch which symbols?".into());
            }
            let catalog = catalog()?;
            let mut failed = 0;
            for symbol in symbols {
                let fetched = match (ticks, from) {
                    (true, Some(from)) => {
                        commands::fetch_ticks(&catalog, symbol, from, to.unwrap_or_else(now))
                    }
                    _ => commands::fetch(&catalog, symbol, interval, from),
                };
                match fetched {
                    Ok(said) => println!("{said}"),
                    Err(err) => {
                        eprintln!("{err}");
                        failed += 1;
                    }
                }
            }
            match failed {
                0 => Ok(()),
                n => Err(format!("{n} fetch(es) failed")),
            }
        }
        "ls" => {
            print!("{}", commands::ls(&catalog()?)?);
            Ok(())
        }
        "strategies" => {
            print!("{}", commands::strategies());
            Ok(())
        }
        "backtest" => {
            let ran = commands::backtest(&catalog()?, args)?;
            print!("{}", commands::report_text(&ran));
            Ok(())
        }
        "sweep" => {
            print!("{}", commands::sweep(&catalog()?, args)?);
            Ok(())
        }
        "walk" => {
            print!("{}", commands::walk(&catalog()?, args)?);
            Ok(())
        }
        "mc" => {
            print!("{}", commands::mc(&catalog()?, args)?);
            Ok(())
        }
        "live" => {
            static STOP: AtomicBool = AtomicBool::new(false);
            // Ctrl+C or SIGTERM stops the run and keeps it, as the TUI's s does.
            thread::spawn(|| {
                let Ok(runtime) = quantika_data::ws::runtime() else {
                    return;
                };
                let stopped = runtime.block_on(async {
                    let mut term = signal(SignalKind::terminate()).ok()?;
                    tokio::select! {
                        said = tokio::signal::ctrl_c() => said.ok(),
                        _ = term.recv() => Some(()),
                    }
                });
                if stopped.is_some() {
                    STOP.store(true, Ordering::Relaxed);
                }
            });
            println!("Ctrl+C stops the run.");
            print!("{}", live::serve(&catalog()?, args, &STOP)?);
            Ok(())
        }
        "oanda" => oanda::command(args),
        "bench" => {
            let number = |name: &str, default: usize| -> Result<usize, String> {
                option(args, name).map_or(Ok(default), |n| {
                    n.parse().map_err(|_| format!("{name}: {n} isn't a number"))
                })
            };
            let (instruments, bars) = (number("--instruments", 100)?, number("--bars", 100_000)?);
            print!("{}", commands::bench(instruments.max(1), bars.max(2)));
            Ok(())
        }
        other => Err(format!(
            "no command {other}\n{USAGE}{}",
            commands::BACKTEST_USAGE
        )),
    }
}

/// The app, in `folder`, or with none from home or `/`, as the app's icon starts it, in the
/// project worked in last, or else on the welcome. Ends by starting again in another folder, or
/// on the welcome, when asked to (Alt+O).
fn tui(folder: Option<String>) -> Result<(), String> {
    let welcome = std::env::var_os(welcome::VAR).is_some();
    // SAFETY: no other thread has started yet. Removed so programs started from here don't pass
    // it on to a later quantika-cli.
    unsafe { std::env::remove_var(welcome::VAR) };
    let root = PathBuf::from(folder.as_deref().unwrap_or("."));
    let root = match root.canonicalize() {
        Ok(root) if root.is_dir() => root,
        _ => return Err(format!("{} isn't a folder\n{USAGE}", root.display())),
    };
    if !stdout().is_terminal() {
        return Err("the app needs a terminal; see quantika-cli --help for commands".into());
    }
    let config = session::config_path();
    let start = if welcome {
        None
    } else if folder.is_none() && session::nowhere(&root) {
        session::recent(&config).into_iter().next()
    } else {
        Some(root)
    };
    let catalog = catalog()?;
    let switch = ratatui::run(|terminal| {
        // Wraps ratatui's hook, which leaves raw mode and the alternate screen. Only the main
        // thread's panic ends the app.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if thread::current().name() == Some("main") {
                let _ = release_terminal();
                hook(info);
            }
        }));
        execute!(
            stdout(),
            EnableMouseCapture,
            EnableBracketedPaste,
            Print(USER_VAR_SET),
            Print(TITLE_PUSH),
            SetTitle("Quantika")
        )?;
        // Where the terminal offers it, this tells Shift+Enter from Enter, so Shift+Enter can
        // start a new line in Claude. Asked before the input thread starts, which would
        // otherwise take the answer.
        if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
        }
        // Also asks the terminal, so before anything reads input: the welcome and the input thread.
        media::init();
        let root = match start {
            Some(root) => Ok(Some(root)),
            None => welcome::run(terminal, &config),
        };
        let result = match root {
            Ok(Some(root)) => event_loop(terminal, root, catalog),
            other => other.map(|_| None),
        };
        release_terminal()?;
        result
    })
    .map_err(|err| err.to_string())?;
    match switch {
        Some(folder) => Err(welcome::reexec(folder.as_deref()).to_string()),
        None => Ok(()),
    }
}

fn release_terminal() -> io::Result<()> {
    if theme::THEMED.load(Ordering::Relaxed) {
        execute!(stdout(), Print(theme::RESET))?;
    }
    // Popping with nothing pushed is ignored, so this is safe either way.
    execute!(
        stdout(),
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste,
        DisableMouseCapture,
        Print(USER_VAR_CLEAR),
        Print(TITLE_POP)
    )
}

/// Runs until the user quits. Returns `App::switch`, to open another folder or the welcome once
/// the terminal is released.
fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    root: PathBuf,
    catalog: Catalog,
) -> io::Result<Option<Option<PathBuf>>> {
    let (tx, rx) = mpsc::sync_channel(CHANNEL_SIZE);
    let input = tx.clone();
    thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if input.send(Event::Input(event)).is_err() {
                break;
            }
        }
    });
    let tick = tx.clone();
    thread::spawn(move || {
        while tick.send(Event::Tick).is_ok() {
            thread::sleep(Duration::from_secs(1));
        }
    });
    // The project's name for the window's tab, and its folder for WezTerm's splits, which open
    // where the program running is.
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    // And the folder itself, for the Quantika window to reopen this tab here next time.
    let folder = theme::user_var("QUANTIKA_ROOT", &root.to_string_lossy());
    execute!(
        stdout(),
        SetTitle(name.unwrap_or_else(|| "Quantika".into())),
        Print(folder)
    )?;
    let _ = std::env::set_current_dir(&root);
    let mut app = App::new(root, catalog, tx.clone());
    app.fresh = std::env::var_os(FRESH_VAR).is_some();
    usage::watch(tx, app.in_window);
    app.watch_quotes();
    app.restore_session();
    let mut next_frame = Instant::now();
    loop {
        let first = match app.needs_draw {
            true => rx.recv_timeout(next_frame.saturating_duration_since(Instant::now())),
            false => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match first {
            Ok(event) => {
                app.handle(event);
                let budget = Instant::now() + DRAIN_BUDGET;
                while Instant::now() < budget {
                    let Ok(event) = rx.try_recv() else { break };
                    app.handle(event);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if app.should_quit {
            break;
        }
        if !app.to_terminal.is_empty() {
            execute!(stdout(), Print(std::mem::take(&mut app.to_terminal)))?;
            theme::THEMED.store(app.themed, Ordering::Relaxed);
        }
        if app.needs_draw && Instant::now() >= next_frame {
            terminal.draw(|frame| app.draw(frame))?;
            app.needs_draw = false;
            next_frame = Instant::now() + FRAME;
        }
    }
    Ok(app.switch)
}
