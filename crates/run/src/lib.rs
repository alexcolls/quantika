//! Quantika's commands, apart from the terminal app.

pub mod commands;
pub mod live;

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use quantika_data::{Catalog, default_home};
use tokio::signal::unix::{SignalKind, signal};

pub fn catalog() -> Result<Catalog, String> {
    let home = default_home();
    Catalog::open(&home).map_err(|err| format!("{}: {err}", home.display()))
}

/// Runs `command`, one of those that take or list strategies.
pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    let said = match command {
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
