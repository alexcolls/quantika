//! quantika-cli: the terminal app with no arguments, and commands with them.

mod app;
mod commands;
mod live;
mod ui;

use std::io::{self, IsTerminal, stdout};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crossterm::execute;
use crossterm::style::Print;
use crossterm::terminal::SetTitle;
use quantika_core::Interval;
use quantika_core::time::parse_date;
use quantika_data::{Catalog, default_home};
use tokio::signal::unix::{SignalKind, signal};

use app::{App, Msg};

const USAGE: &str = "usage:
  quantika-cli                  the terminal app
  quantika-cli fetch SYMBOL… [--interval 1d] [--from YYYY-MM-DD]
                                Yahoo's SPY, or binance:BTCUSDT, binance-usdm:BTCUSDT
  quantika-cli ls
  quantika-cli strategies
  quantika-cli bench [--instruments 100] [--bars 100000]
  quantika-cli ";

/// Tells the Quantika window that quantika-cli runs, so it passes Alt+1-4 and Alt+arrows
/// through. Base64 for "1".
const USER_VAR_SET: &str = "\x1b]1337;SetUserVar=QUANTIKA=MQ==\x07";
const USER_VAR_CLEAR: &str = "\x1b]1337;SetUserVar=QUANTIKA=\x07";
/// Saves the terminal's title, and puts it back.
const TITLE_PUSH: &str = "\x1b[22;0t";
const TITLE_POP: &str = "\x1b[23;0t";
const FRAME: Duration = Duration::from_millis(16);
/// How long one batch may drain events before a frame gets a chance to draw.
const DRAIN_BUDGET: Duration = Duration::from_millis(8);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None => tui(),
        Some("-h" | "--help" | "help") => {
            println!(
                "{USAGE}{}\n  quantika-cli {}",
                commands::BACKTEST_USAGE,
                commands::LIVE_USAGE
            );
            Ok(())
        }
        Some(command) => run(command, &args[1..]),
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
            let from = match option(args, "--from") {
                Some(date) => Some(
                    parse_date(date).ok_or_else(|| format!("{date} isn't a YYYY-MM-DD date"))?,
                ),
                None => None,
            };
            let mut symbols = Vec::new();
            let mut words = args.iter();
            while let Some(word) = words.next() {
                match word.as_str() {
                    "--interval" | "--from" => drop(words.next()),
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
                match commands::fetch(&catalog, symbol, interval, from) {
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

fn tui() -> Result<(), String> {
    if !stdout().is_terminal() {
        return Err("the app needs a terminal; see quantika-cli --help for commands".into());
    }
    let catalog = catalog()?;
    ratatui::run(|terminal| {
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
            Print(USER_VAR_SET),
            Print(TITLE_PUSH),
            SetTitle("Quantika")
        )?;
        let result = event_loop(terminal, catalog);
        release_terminal()?;
        result
    })
    .map_err(|err| err.to_string())
}

fn release_terminal() -> io::Result<()> {
    execute!(stdout(), Print(USER_VAR_CLEAR), Print(TITLE_POP))
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, catalog: Catalog) -> io::Result<()> {
    // Unbounded, as a live run's engine thread sends here and must never wait on the screen.
    let (tx, rx) = mpsc::channel();
    let input = tx.clone();
    thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if input.send(Msg::Input(event)).is_err() {
                break;
            }
        }
    });
    let mut app = App::new(catalog, tx);
    let mut next_frame = Instant::now();
    loop {
        let first = match app.dirty {
            true => rx.recv_timeout(next_frame.saturating_duration_since(Instant::now())),
            false => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match first {
            Ok(msg) => {
                app.handle(msg);
                let budget = Instant::now() + DRAIN_BUDGET;
                while Instant::now() < budget {
                    let Ok(msg) = rx.try_recv() else { break };
                    app.handle(msg);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if app.quit {
            break;
        }
        if app.dirty && Instant::now() >= next_frame {
            terminal.draw(|frame| app.draw(frame))?;
            app.dirty = false;
            next_frame = Instant::now() + FRAME;
        }
    }
    Ok(())
}
