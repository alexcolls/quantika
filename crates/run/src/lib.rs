//! Quantika's commands, apart from the terminal app: what runs a strategy, whether it's one of
//! Quantika's or a project's own. `quantika-cli` runs them, and so does the program a project's
//! strategies are built into: see [`project`].

pub mod commands;
pub mod live;
pub mod project;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use quantika_data::{Catalog, default_home};
use quantika_strategies::Entry;
use tokio::signal::unix::{SignalKind, signal};

pub fn catalog() -> Result<Catalog, String> {
    let home = default_home();
    Catalog::open(&home).map_err(|err| format!("{}: {err}", home.display()))
}

/// Runs `command`, one of those that take or list strategies: here, or if it needs one of the
/// project's own, in the program they're built into, which takes this process's place.
pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|err| format!("this folder: {err}"))?;
    if let Some(project) = project::needed(&root, command, args)? {
        return Err(project.exec(command, args));
    }
    run_here(command, args)
}

/// The main function of the program a project's `strategies`, by file name, are built into.
pub fn main(strategies: &'static [(&'static str, Entry)]) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (command, args) = args.split_first().map_or(("", &[][..]), |(c, a)| (c, a));
    match commands::register(strategies).and_then(|()| run_here(command, args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quantika-cli: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_here(command: &str, args: &[String]) -> Result<(), String> {
    let said = match command {
        "strategies" if args == ["--json"] => commands::strategies_json(),
        "strategies" => commands::strategies(),
        "backtest" => commands::report_text(&commands::backtest(&catalog()?, args)?),
        "sweep" => commands::sweep(&catalog()?, args)?,
        "walk" => commands::walk(&catalog()?, args)?,
        "mc" => commands::mc(&catalog()?, args)?,
        "live" => {
            println!("Ctrl+C stops the run.");
            live::serve(&catalog()?, args, stop_on_signal())?
        }
        other => return Err(format!("no command {other}")),
    };
    print!("{said}");
    Ok(())
}

/// Set by Ctrl+C or SIGTERM, which stop the run and keep it, as the TUI's s does.
fn stop_on_signal() -> &'static AtomicBool {
    static STOP: AtomicBool = AtomicBool::new(false);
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
    &STOP
}
