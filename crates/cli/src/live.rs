//! A live run as a process of its own: `quantika-cli live` trades and serves its run on a Unix
//! socket, `$QUANTIKA_HOME/live.sock`, and the TUI's Live tab attaches to it. The TUI starts
//! runs as such processes, so closing it never stops trading. One run at a time.
//!
//! The socket speaks JSON lines: the run sends a client the whole [`Run`] when it connects,
//! then an [`Update`] for each change. A client may send `stop`, and nothing else.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use quantika_core::time::now;
use quantika_core::{Event, OrderKind, Ts};
use quantika_data::Catalog;
use quantika_engine::Ctx;
use serde::{Deserialize, Serialize};

use crate::commands;

/// How often, at most, a busy run sends its account between fills and bars.
const SNAP_EVERY: Duration = Duration::from_millis(100);
/// How many lines a run's log keeps.
const LOG_LINES: usize = 1000;

pub fn socket(home: &Path) -> PathBuf {
    home.join("live.sock")
}

/// Where the TUI's runs write what they print.
pub fn log(home: &Path) -> PathBuf {
    home.join("live.log")
}

/// A live run's account at a moment, taken on the engine's thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: Ts,
    pub equity: f64,
    /// Whether a traded bar just closed, making this a point of the equity curve.
    pub closed: bool,
    /// How long the last market trade took to reach us, by the two clocks.
    pub lag: Option<Ts>,
    pub holdings: Vec<Holding>,
    pub orders: Vec<OrderRow>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Holding {
    pub symbol: String,
    pub qty: f64,
    pub entry: f64,
    /// The quote's middle, or the last close before a quote came.
    pub mark: f64,
    pub pnl: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrderRow {
    pub id: u64,
    pub symbol: String,
    pub buy: bool,
    pub qty: f64,
    /// `market`, `limit 101.5` or `stop 99`.
    pub kind: String,
}

impl Snapshot {
    fn of(ctx: &Ctx, closed: bool, lag: Option<Ts>) -> Snapshot {
        let holdings = (ctx.traded().iter())
            .map(|&id| {
                let instrument = ctx.instrument(id);
                let (qty, entry) = (ctx.position(id).to_f64(), ctx.entry(id).to_f64());
                let mark = match ctx.quote(id) {
                    Some(quote) => (quote.bid.to_f64() + quote.ask.to_f64()) / 2.0,
                    None => ctx.bars(id).last().map_or(0.0, |bar| bar.close.to_f64()),
                };
                Holding {
                    symbol: instrument.symbol.clone(),
                    qty,
                    entry,
                    mark,
                    pnl: match qty == 0.0 {
                        true => 0.0,
                        false => (mark - entry) * qty * instrument.multiplier as f64,
                    },
                }
            })
            .collect();
        let orders = (ctx.traded().iter())
            .flat_map(|&id| ctx.open_orders(id))
            .map(|order| OrderRow {
                id: order.id.0,
                symbol: ctx.instrument(order.inst).symbol.clone(),
                buy: order.side.sign() > 0,
                qty: order.qty.to_f64(),
                kind: match order.kind {
                    OrderKind::Market => "market".into(),
                    OrderKind::Limit(price) => format!("limit {price}"),
                    OrderKind::Stop(price) => format!("stop {price}"),
                },
            })
            .collect();
        Snapshot {
            at: now(),
            equity: ctx.equity(),
            closed,
            lag,
            holdings,
            orders,
        }
    }
}

/// A watch for [`commands::live`] that hands `send` the account after every fill, closed bar
/// and quiet quarter second, and at most every [`SNAP_EVERY`] between.
fn snapshots(mut send: impl FnMut(Snapshot)) -> impl FnMut(&Ctx, Option<&Event>) {
    let (mut lag, mut sent) = (None, None::<Instant>);
    move |ctx, event| {
        if let Some(Event::Trade { trade, .. }) = event {
            lag = Some(now() - trade.ts);
        }
        let closed = matches!(event, Some(Event::Bar { id, .. }) if ctx.traded().contains(id));
        let news = closed
            || matches!(
                event,
                None | Some(
                    Event::Fill(_)
                        | Event::Closed { .. }
                        | Event::Account { .. }
                        | Event::Transfer { .. }
                )
            );
        if news || sent.is_none_or(|at| at.elapsed() >= SNAP_EVERY) {
            sent = Some(Instant::now());
            send(Snapshot::of(ctx, closed, lag));
        }
    }
}

/// What a run says as it goes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Update {
    /// A line for the log, and whether it's an error.
    Said(String, bool),
    Snap(Snapshot),
    /// The run ended: its report, or why it failed.
    Done(Result<String, String>),
}

/// A live run as far as it has gone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub spec: String,
    pub started: Ts,
    pub running: bool,
    pub snap: Option<Snapshot>,
    /// The first snapshot's equity: the cash the run started with.
    pub start: Option<f64>,
    /// Equity at each traded bar's close.
    pub equity: Vec<(Ts, f64)>,
    pub log: Vec<(String, bool)>,
}

impl Run {
    pub fn new(spec: String) -> Run {
        Run {
            spec,
            started: now(),
            running: true,
            snap: None,
            start: None,
            equity: Vec::new(),
            log: Vec::new(),
        }
    }

    pub fn apply(&mut self, update: Update) {
        match update {
            Update::Said(line, error) => self.say(line, error),
            Update::Snap(snap) => {
                self.start.get_or_insert(snap.equity);
                if snap.closed {
                    self.equity.push((snap.at, snap.equity));
                }
                self.snap = Some(snap);
            }
            Update::Done(result) => {
                self.running = false;
                match result {
                    Ok(report) => (report.lines()).for_each(|l| self.say(l.to_owned(), false)),
                    Err(err) => self.say(err, true),
                }
            }
        }
    }

    fn say(&mut self, line: String, error: bool) {
        self.log.push((line, error));
        if self.log.len() > LOG_LINES * 2 {
            self.log.drain(..LOG_LINES);
        }
    }
}

enum Hub {
    Client(UnixStream),
    Update(Update),
}

/// Serves a run of `spec` at `path`: sends each client the run so far, then each update it's
/// given, until [`Update::Done`]. Sets `stop` when a client says `stop`. Returns where updates
/// go, and the thread to join once the run is done, so the last update reaches the clients.
fn open(
    path: &Path,
    spec: String,
    stop: &'static AtomicBool,
) -> Result<(Sender<Hub>, JoinHandle<()>), String> {
    if UnixStream::connect(path).is_ok() {
        return Err("a live run is going already: the TUI's Live tab shows it and stops it".into());
    }
    let _ = fs::remove_file(path); // Left by a run that crashed.
    let listener = UnixListener::bind(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let (hub, received) = mpsc::channel();
    let clients = hub.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Ok(commands) = stream.try_clone() {
                thread::spawn(move || {
                    for line in BufReader::new(commands).lines().map_while(Result::ok) {
                        if line.trim() == "stop" {
                            stop.store(true, Ordering::Relaxed);
                        }
                    }
                });
            }
            if clients.send(Hub::Client(stream)).is_err() {
                break; // The run is done.
            }
        }
    });
    // Clients are written to here, never on the engine's thread, and one that can't keep up
    // for a second is dropped.
    let served = thread::spawn(move || {
        let mut run = Run::new(spec);
        let mut streams: Vec<UnixStream> = Vec::new();
        for message in received {
            match message {
                Hub::Client(mut stream) => {
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let hello = serde_json::to_string(&run).unwrap_or_default();
                    if writeln!(stream, "{hello}").is_ok() {
                        streams.push(stream);
                    }
                }
                Hub::Update(update) => {
                    let line = serde_json::to_string(&update).unwrap_or_default();
                    streams.retain_mut(|stream| writeln!(stream, "{line}").is_ok());
                    let done = matches!(update, Update::Done(_));
                    run.apply(update);
                    if done {
                        break;
                    }
                }
            }
        }
    });
    Ok((hub, served))
}

/// `quantika-cli live`: trades the run `words` describe until `stop` is set, by a signal or a
/// client, and serves it on the socket meanwhile. Prints what it says, as the log.
pub fn serve(
    catalog: &Catalog,
    words: &[String],
    stop: &'static AtomicBool,
) -> Result<String, String> {
    let path = socket(catalog.home());
    let (hub, served) = open(&path, words.join(" "), stop)?;
    let notes = hub.clone();
    quantika_data::send_notes(move |text| {
        eprintln!("{text}");
        let _ = notes.send(Hub::Update(Update::Said(text, true)));
    });
    let (said, snaps) = (hub.clone(), hub.clone());
    let result = commands::live(
        catalog,
        words,
        stop,
        &mut |line| {
            println!("{line}");
            let _ = said.send(Hub::Update(Update::Said(line, false)));
        },
        &mut snapshots(move |snap| drop(snaps.send(Hub::Update(Update::Snap(snap))))),
    );
    let _ = hub.send(Hub::Update(Update::Done(result.clone())));
    let _ = served.join();
    let _ = fs::remove_file(&path);
    result
}

/// Reads the run behind `stream` on a thread: hands `attached` the run so far and the stream
/// to send `stop` on, then `update` each change. A dropped connection ends the run's view
/// with an error.
pub fn attach(
    stream: UnixStream,
    attached: impl FnOnce(Run, UnixStream) -> bool + Send + 'static,
    update: impl Fn(Update) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        let Ok(commands) = stream.try_clone() else {
            return;
        };
        let mut lines = BufReader::new(stream).lines().map_while(Result::ok);
        let Some(run) = lines
            .next()
            .and_then(|line| serde_json::from_str(&line).ok())
        else {
            return;
        };
        if !attached(run, commands) {
            return;
        }
        for line in lines {
            if let Ok(said) = serde_json::from_str::<Update>(&line) {
                let done = matches!(said, Update::Done(_));
                if !update(said) || done {
                    return;
                }
            }
        }
        update(Update::Done(Err(
            "lost the live run: enter attaches again if it still runs".into(),
        )));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_see_the_run_so_far_then_each_update_and_can_stop_it() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let home = std::env::temp_dir().join(format!("quantika-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let path = socket(&home);
        let (hub, served) =
            open(&path, "sma_cross --symbols binance:BTCUSDT".into(), &STOP).unwrap();
        assert!(
            open(&path, String::new(), &STOP).is_err(),
            "one run at a time"
        );

        let snap = Snapshot {
            at: 7,
            equity: 100.5,
            closed: true,
            lag: Some(3),
            holdings: vec![Holding {
                symbol: "BTCUSDT".into(),
                qty: 0.5,
                entry: 50_000.0,
                mark: 50_001.0,
                pnl: 0.5,
            }],
            orders: vec![OrderRow {
                id: 1,
                symbol: "BTCUSDT".into(),
                buy: false,
                qty: 0.5,
                kind: "limit 51000".into(),
            }],
        };
        hub.send(Hub::Update(Update::Said("warmed up".into(), false)))
            .unwrap();
        hub.send(Hub::Update(Update::Snap(snap.clone()))).unwrap();

        // A client that comes late gets the run so far, then what follows.
        let mut client = UnixStream::connect(&path).unwrap();
        let mut lines = BufReader::new(client.try_clone().unwrap()).lines();
        let run: Run = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(run.log, [("warmed up".to_owned(), false)]);
        assert_eq!(
            (run.snap.as_ref(), run.equity.as_slice()),
            (Some(&snap), &[(7, 100.5)][..])
        );

        writeln!(client, "stop").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !STOP.load(Ordering::Relaxed) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(STOP.load(Ordering::Relaxed));

        let done = Update::Done(Ok("run #3".into()));
        hub.send(Hub::Update(done.clone())).unwrap();
        let said: Update = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(said, done);
        served.join().unwrap();
    }
}
