//! The end-to-end lane: the real `quantika-cli` binary against a catalog of its own. Bars are
//! written through `quantika-data`, as `fetch` writes them, so nothing here needs the network.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use quantika_core::time::DAY;
use quantika_core::{AssetClass, Bar, Instrument, InstrumentId, Interval, Price, Qty};
use quantika_data::Catalog;

/// An empty `QUANTIKA_HOME` for test `name`.
fn home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("quantika-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Puts 300 daily bars of a sine wave under `SPY`, which crosses its averages again and again.
fn seed(home: &Path) {
    let catalog = Catalog::open(home).unwrap();
    let id = catalog
        .put_instrument(&Instrument {
            id: InstrumentId::default(),
            symbol: "SPY".into(),
            venue: "yahoo".into(),
            asset_class: AssetClass::Etf,
            currency: "USD".into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: "SPDR S&P 500".into(),
        })
        .unwrap();
    let start = 19_000 * DAY; // 2022-01-08
    let bars: Vec<Bar> = (0..300)
        .map(|day| {
            let price = Price::from_f64(100.0 + (day as f64 / 20.0).sin() * 20.0);
            Bar {
                ts: start + day * DAY,
                open: price,
                high: price,
                low: price,
                close: price,
                volume: Qty::from_f64(1000.0),
            }
        })
        .collect();
    catalog
        .save_bars(id, Interval::D1, &bars, "test", true)
        .unwrap();
}

fn cli(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_quantika-cli"))
        .args(args)
        .env("QUANTIKA_HOME", home)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    assert!(
        out.status.success(),
        "failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    assert!(!out.status.success(), "should have failed");
    String::from_utf8(out.stderr.clone()).unwrap()
}

#[test]
fn help_names_every_command() {
    let text = stdout(&cli(&home("help"), &["--help"]));
    for command in [
        "fetch",
        "ls",
        "strategies",
        "bench",
        "backtest NAME",
        "live NAME",
    ] {
        assert!(text.contains(command), "--help lacks {command}:\n{text}");
    }
}

#[test]
fn version_prints_the_package_version() {
    let expected = format!("quantika-cli {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        assert_eq!(stdout(&cli(&home("version"), &[flag])), expected, "{flag}");
    }
}

#[test]
fn the_app_wants_a_terminal() {
    let err = stderr(&cli(&home("tui"), &[]));
    assert!(err.contains("the app needs a terminal"), "{err}");
}

#[test]
fn an_empty_catalog_says_how_to_fill_it() {
    let text = stdout(&cli(&home("empty"), &["ls"]));
    assert!(text.contains("quantika-cli fetch SPY"), "{text}");
}

#[test]
fn strategies_lists_the_registry() {
    let text = stdout(&cli(&home("strategies"), &["strategies"]));
    assert!(text.contains("buy_hold"), "{text}");
    assert!(
        text.contains("sma_cross") && text.contains("fast=20 slow=100"),
        "{text}"
    );
}

#[test]
fn backtests_run_from_the_catalog_and_are_kept() {
    let home = home("backtest");
    seed(&home);

    let listed = stdout(&cli(&home, &["ls"]));
    assert!(listed.contains("SPY") && listed.contains("300"), "{listed}");

    let args = [
        "backtest",
        "sma_cross",
        "--symbols",
        "SPY",
        "fast=5",
        "slow=30",
    ];
    let first = stdout(&cli(&home, &args));
    assert!(first.contains("run #1"), "{first}");
    for metric in ["cagr", "sharpe", "max_drawdown", "trades", "final_equity"] {
        assert!(first.contains(metric), "no {metric}:\n{first}");
    }

    // Same bars, same strategy, same numbers: only the engine's timing line may differ.
    let second = stdout(&cli(&home, &args));
    assert!(second.contains("run #2"), "{second}");
    let metrics = |text: &str| -> Vec<String> {
        (text.lines())
            .filter(|line| !line.trim_start().starts_with("engine"))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(metrics(&first), metrics(&second));
}

#[test]
fn backtests_say_what_is_missing() {
    let home = home("missing");
    seed(&home);
    let err = stderr(&cli(&home, &["backtest", "nope", "--symbols", "SPY"]));
    assert!(
        err.contains("no strategy nope: there are buy_hold, sma_cross"),
        "{err}"
    );
    let err = stderr(&cli(&home, &["backtest", "sma_cross", "--symbols", "QQQ"]));
    assert!(
        err.contains("quantika-cli fetch QQQ --interval 1d"),
        "{err}"
    );
    let err = stderr(&cli(
        &home,
        &["backtest", "sma_cross", "--symbols", "SPY", "fsat=5"],
    ));
    assert!(err.contains("sma_cross has no parameter fsat"), "{err}");
}

#[test]
fn bench_runs_small() {
    let text = stdout(&cli(
        &home("bench"),
        &["bench", "--instruments", "2", "--bars", "500"],
    ));
    assert!(!text.trim().is_empty());
}
