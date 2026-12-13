//! Quantika's data: bar storage, the catalog, and the connectors that bring data in.

pub mod binance;
pub mod catalog;
pub mod store;
pub mod ticks;
pub mod ws;
pub mod yahoo;

use std::process::{Command, Stdio};
use std::sync::OnceLock;

use quantika_core::{Bar, Instrument};
use serde_json::Value;

pub use catalog::{Catalog, FillRow, NewRun, Result, RunInfo, SeriesInfo, Watch, default_home};
pub use store::Series;

type Notes = Box<dyn Fn(String) + Send + Sync>;
static NOTES: OnceLock<Notes> = OnceLock::new();

/// Says what a connector's thread ran into, like a dropped connection: on stderr, unless
/// [`send_notes`] has pointed notes elsewhere.
pub fn note(text: String) {
    match NOTES.get() {
        Some(send) => send(text),
        None => eprintln!("{text}"),
    }
}

/// Sends notes to `to` from now on, as a full-screen app must. The first call wins.
pub fn send_notes(to: impl Fn(String) + Send + Sync + 'static) {
    let _ = NOTES.set(Box::new(to));
}

/// An instrument as its source describes it, and its finished bars.
#[derive(Debug)]
pub struct History {
    pub instrument: Instrument,
    pub bars: Vec<Bar>,
}

/// `url`'s JSON, fetched with curl, as kalipso does, so plain requests need no TLS stack here.
fn get(url: &str, from: &str) -> std::result::Result<Value, String> {
    // Yahoo answers 429 to curl's own user agent, and now and then 500 to a request that works
    // a second later: curl tries twice more. No -f, so JSON errors come through.
    let out = Command::new("curl")
        .args(["-sS", "-m", "30", "--retry", "2", "-A", "Mozilla/5.0", url])
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("couldn't run curl: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|_| {
        let body = String::from_utf8_lossy(&out.stdout);
        format!(
            "{from} answered: {}",
            body.chars().take(120).collect::<String>().trim()
        )
    })
}
