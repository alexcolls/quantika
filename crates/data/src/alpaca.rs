//! Alpaca's US stocks and ETFs: history, and the live feed of quotes, trades, and bars as they
//! close. Alpaca's data needs an account's API key, a paper account's or a live one's alike.
//!
//! Order entry is in quantika-exec. Prices come from IEX, the one feed Alpaca gives without a
//! subscription. Bars come from REST, asked for a moment after each one ends, when they've
//! closed, and again a little later for any that came late; quotes and trades from the stream.
//!
//! ponytail: IEX only, about 2.5% of US volume, so a quiet stock's minutes may have no bar;
//! SIP needs Alpaca's paid plan, and a `feed` setting. Prices aren't adjusted for splits and
//! dividends, which live bars aren't either. Whole shares at a cent's tick, so sub-dollar
//! stocks' finer ticks aren't used.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use quantika_core::time::{HOUR, SECOND, fmt_rfc3339, now, parse_rfc3339};
use quantika_core::{
    AssetClass, Bar, Event, Instrument, InstrumentId, Interval, Price, Qty, Quote, Trade, Ts,
};
use serde_json::{Value, json};

use crate::ticks::Recorder;
use crate::ws::{self, Message, Socket};
use crate::{History, caught_up, note};

pub const VENUE: &str = "alpaca";
const KEY_VAR: &str = "QUANTIKA_ALPACA_KEY";
const SECRET_VAR: &str = "QUANTIKA_ALPACA_SECRET_FILE";
const DATA: &str = "https://data.alpaca.markets";
const STREAM: &str = "wss://stream.data.alpaca.markets/v2/iex";
const FEED: &str = "iex";
/// How long after a bar's end REST is asked for it, and asked again for one that came late.
const SETTLE: Ts = 2 * SECOND;
const LATE: Ts = 15 * SECOND;
/// Quote sizes come in round lots.
const ROUND_LOT: f64 = 100.0;

/// An Alpaca API key: its id, and its secret, which only goes to Alpaca.
#[derive(Clone)]
pub struct Keys {
    id: String,
    secret: String,
}

impl Keys {
    /// The key `QUANTIKA_ALPACA_KEY` names, with its secret from the file
    /// `QUANTIKA_ALPACA_SECRET_FILE` names.
    pub fn from_env() -> Result<Keys, String> {
        let (Ok(id), Ok(path)) = (std::env::var(KEY_VAR), std::env::var(SECRET_VAR)) else {
            return Err(format!(
                "Alpaca's stock data and orders need an API key: {KEY_VAR}, its id, and \
                 {SECRET_VAR}, the file with its secret. A paper account's key trades on paper, \
                 and --mainnet takes a live account's"
            ));
        };
        let secret = std::fs::read_to_string(&path).map_err(|err| format!("{path}: {err}"))?;
        Ok(Keys::new(&id, &secret))
    }

    pub fn new(id: &str, secret: &str) -> Keys {
        Keys {
            id: id.trim().to_owned(),
            secret: secret.trim().to_owned(),
        }
    }

    /// The message a stream takes to know the key.
    pub fn auth(&self) -> Value {
        json!({"action": "auth", "key": self.id, "secret": self.secret})
    }

    /// curl's config for the key's headers, which go on its stdin, where `ps` doesn't show it.
    fn config(&self) -> String {
        let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "header = \"APCA-API-KEY-ID: {}\"\nheader = \"APCA-API-SECRET-KEY: {}\"\n",
            quoted(&self.id),
            quoted(&self.secret)
        )
    }

    /// Alpaca's JSON answer to `method` on `url`, with `body` if given. Null when it answers
    /// nothing; an error with Alpaca's reason when it says no.
    pub fn request(&self, method: &str, url: &str, body: Option<&str>) -> Result<Value, String> {
        let mut args = vec![
            "-sS",
            "-m",
            "30",
            "-X",
            method,
            "-K",
            "-",
            "-w",
            "\n%{http_code}",
        ];
        if method == "GET" {
            args.extend(["--retry", "2"]); // Not an order: one retried could go twice.
        }
        if let Some(body) = body {
            args.extend([
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                body,
            ]);
        }
        args.push(url);
        let mut curl = Command::new("curl")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("couldn't run curl: {err}"))?;
        if let Some(mut stdin) = curl.stdin.take() {
            let _ = stdin.write_all(self.config().as_bytes()); // Closed as it drops.
        }
        let out = curl.wait_with_output().map_err(|err| err.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        answer(&String::from_utf8_lossy(&out.stdout))
    }
}

/// What curl's output says: a body, then the HTTP status on a line of its own.
fn answer(out: &str) -> Result<Value, String> {
    let (body, status) = out.rsplit_once('\n').ok_or("Alpaca answered nothing")?;
    let status: u16 = status
        .trim()
        .parse()
        .map_err(|_| "Alpaca answered nothing")?;
    let json = match body.trim() {
        "" => Value::Null,
        text => serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned())),
    };
    match status {
        200..=299 => Ok(json),
        // Its data API says so in a page of HTML.
        401 => Err("401: Alpaca refused the key".into()),
        _ => {
            let why = (json["message"].as_str().or(json.as_str())).unwrap_or("no reason given");
            Err(format!(
                "{status}: {}",
                why.chars().take(200).collect::<String>()
            ))
        }
    }
}

// --- Instruments and history ---

/// A US stock or ETF: Alpaca's bars don't say which, nor its name.
fn instrument(symbol: &str) -> Instrument {
    Instrument {
        id: InstrumentId(0),
        symbol: symbol.to_owned(),
        venue: VENUE.to_owned(),
        asset_class: AssetClass::Equity,
        currency: "USD".into(),
        tick: Price::from_f64(0.01),
        lot: Qty::from_f64(1.0),
        multiplier: 1,
        name: format!("{symbol}, US"),
    }
}

fn timeframe(interval: Interval) -> &'static str {
    match interval {
        Interval::M1 => "1Min",
        Interval::M5 => "5Min",
        Interval::M15 => "15Min",
        Interval::M30 => "30Min",
        Interval::H1 => "1Hour",
        Interval::D1 => "1Day",
        Interval::W1 => "1Week",
    }
}

/// `symbol`'s finished `interval` bars from `from` to `to`, with the key in the environment.
pub fn history(symbol: &str, interval: Interval, from: Ts, to: Ts) -> Result<History, String> {
    let keys = Keys::from_env()?;
    let bars = bars(&keys, &[symbol], interval, from, to)?;
    Ok(History {
        instrument: instrument(symbol),
        bars: bars.into_iter().map(|(_, bar)| bar).collect(),
    })
}

/// `symbols`' finished `interval` bars from `from` to `to`, each with its symbol, page by page.
pub fn bars(
    keys: &Keys,
    symbols: &[&str],
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<Vec<(String, Bar)>, String> {
    let now = now();
    let query = format!(
        "{DATA}/v2/stocks/bars?symbols={}&timeframe={}&start={}&end={}&limit=10000\
         &adjustment=raw&feed={FEED}&sort=asc",
        symbols.join(","),
        timeframe(interval),
        fmt_rfc3339(from.max(0)),
        fmt_rfc3339(to.min(now)),
    );
    let (mut found, mut page) = (Vec::new(), None::<String>);
    loop {
        let url = match &page {
            // Base64, whose + / = mean other things in a query.
            Some(token) => format!(
                "{query}&page_token={}",
                token
                    .replace('+', "%2B")
                    .replace('/', "%2F")
                    .replace('=', "%3D")
            ),
            None => query.clone(),
        };
        let json = keys.request("GET", &url, None)?;
        found.extend(page_bars(&json, from, now, interval.nanos())?);
        match json["next_page_token"].as_str() {
            Some(token) => page = Some(token.to_owned()),
            None => return Ok(found),
        }
    }
}

/// The bars a page of them has from `from` on, each with its symbol, that had ended by `now`:
/// Alpaca sends the one still forming too.
fn page_bars(json: &Value, from: Ts, now: Ts, step: Ts) -> Result<Vec<(String, Bar)>, String> {
    let mut found = Vec::new();
    for (symbol, rows) in json["bars"].as_object().into_iter().flatten() {
        for row in rows.as_array().into_iter().flatten() {
            let bar = parse_bar(row).ok_or("Alpaca sent a bar that isn't one")?;
            if bar.ts >= from && bar.ts + step <= now {
                found.push((symbol.clone(), bar));
            }
        }
    }
    Ok(found)
}

/// A bar as Alpaca sends it: `{"t": "2021-02-22T19:15:00Z", "o": 388.98, …, "v": 49378}`.
fn parse_bar(json: &Value) -> Option<Bar> {
    let price = |key: &str| json[key].as_f64().map(Price::from_f64);
    Some(Bar {
        ts: parse_rfc3339(json["t"].as_str()?)?,
        open: price("o")?,
        high: price("h")?,
        low: price("l")?,
        close: price("c")?,
        volume: Qty::from_f64(json["v"].as_f64()?),
    })
}

// --- Live feed ---

/// Streams `symbols`' quotes, trades and closed `interval` bars into `events`, from threads of
/// their own, until `events`' receiver is gone. `symbols` pairs each with the engine's id for
/// it, and `next` gives each the open time of the first bar it wants. With a `record` home, the
/// quotes and trades are also kept there as ticks, under `alpaca`.
pub fn feed(
    keys: Keys,
    symbols: Vec<(String, InstrumentId)>,
    next: Vec<Ts>,
    interval: Interval,
    events: Sender<Event>,
    record: Option<PathBuf>,
) {
    let (bar_keys, bar_symbols, bar_events) = (keys.clone(), symbols.clone(), events.clone());
    thread::spawn(move || poll_bars(&bar_keys, &bar_symbols, next, interval, &bar_events));
    thread::spawn(move || {
        let runtime = match ws::runtime() {
            Ok(runtime) => runtime,
            Err(err) => return note(format!("alpaca feed: {err}")),
        };
        let mut recorder = record.map(|home| Recorder::new(&home, VENUE, &symbols));
        runtime.block_on(stream(&keys, &symbols, &events, recorder.as_mut()));
    });
}

/// Asks REST for the bars closed since each symbol's next one, at once, then after each
/// interval ends, or hour for longer ones, until nobody listens.
fn poll_bars(
    keys: &Keys,
    symbols: &[(String, InstrumentId)],
    mut next: Vec<Ts>,
    interval: Interval,
    events: &Sender<Event>,
) {
    let (step, period) = (interval.nanos(), interval.nanos().min(HOUR));
    let names: Vec<&str> = symbols.iter().map(|(symbol, _)| symbol.as_str()).collect();
    loop {
        let from = next.iter().copied().min().unwrap_or_else(now);
        match bars(keys, &names, interval, from, now()) {
            Ok(found) => {
                let found = (found.into_iter())
                    .filter_map(|(symbol, bar)| {
                        let k = names.iter().position(|name| *name == symbol)?;
                        Some((k, symbols[k].1, bar))
                    })
                    .collect();
                let caught = caught_up(found, &mut next, step);
                if !caught.into_iter().all(|event| events.send(event).is_ok()) {
                    return; // Nobody is listening any more.
                }
            }
            Err(err) => note(format!("alpaca feed: bars: {err}")),
        }
        let wait = next_poll(now(), period) - now();
        thread::sleep(Duration::from_nanos(wait.max(0) as u64));
    }
}

/// When to ask for bars next, after `now`: [`SETTLE`] after the end of the `period` it's in, or
/// [`LATE`] after, for any that came late.
fn next_poll(now: Ts, period: Ts) -> Ts {
    let start = now.div_euclid(period) * period;
    [start + SETTLE, start + LATE, start + period + SETTLE]
        .into_iter()
        .find(|&at| at > now)
        .unwrap_or(start + period + SETTLE)
}

async fn stream(
    keys: &Keys,
    symbols: &[(String, InstrumentId)],
    events: &Sender<Event>,
    mut recorder: Option<&mut Recorder>,
) {
    loop {
        match connect(keys, symbols).await {
            Ok(mut socket) => loop {
                let found = match socket.next().await {
                    Some(Ok(Message::Text(text))) => match parse_message(&text, symbols) {
                        Ok(found) => found,
                        Err(why) => {
                            note(format!("alpaca feed: {why}"));
                            break;
                        }
                    },
                    Some(Ok(_)) => continue,
                    Some(Err(err)) => {
                        note(format!("alpaca feed: {err}"));
                        break;
                    }
                    None => break,
                };
                let received = now();
                if let Some(recorder) = recorder.as_deref_mut() {
                    for event in &found {
                        recorder.record(event, received);
                    }
                }
                if !found.into_iter().all(|event| events.send(event).is_ok()) {
                    return;
                }
            },
            Err(err) => note(format!("alpaca feed: {err}")),
        }
        // Bars still come meanwhile: only quotes and trades wait.
        note("alpaca feed: reconnecting".into());
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Connects, gives the key, and subscribes to `symbols`' quotes and trades.
async fn connect(keys: &Keys, symbols: &[(String, InstrumentId)]) -> Result<Socket, String> {
    let mut socket = ws::connect(STREAM).await?;
    let sent = socket.send(Message::text(keys.auth().to_string())).await;
    sent.map_err(|err| err.to_string())?;
    let authenticated = async {
        while let Some(message) = socket.next().await {
            let text = match message.map_err(|err| err.to_string())? {
                Message::Text(text) => text,
                _ => continue,
            };
            let said: Value = serde_json::from_str(&text).unwrap_or_default();
            for item in said.as_array().into_iter().flatten() {
                match item["T"].as_str() {
                    Some("success") if item["msg"] == "authenticated" => return Ok(()),
                    Some("error") => return Err(stream_error(item)),
                    _ => {}
                }
            }
        }
        Err("the stream closed".to_owned())
    };
    tokio::time::timeout(Duration::from_secs(10), authenticated)
        .await
        .map_err(|_| "the stream didn't take the key in 10 seconds".to_owned())??;
    let names: Vec<&str> = symbols.iter().map(|(symbol, _)| symbol.as_str()).collect();
    let subscribe = json!({"action": "subscribe", "quotes": names, "trades": names});
    let sent = socket.send(Message::text(subscribe.to_string())).await;
    sent.map_err(|err| err.to_string())?;
    Ok(socket)
}

fn stream_error(item: &Value) -> String {
    format!(
        "{} {}",
        item["code"],
        item["msg"].as_str().unwrap_or("error")
    )
}

/// The quotes and trades a message carries for `symbols`, or why the stream gave up.
fn parse_message(text: &str, symbols: &[(String, InstrumentId)]) -> Result<Vec<Event>, String> {
    let said: Value = serde_json::from_str(text).unwrap_or_default();
    let mut found = Vec::new();
    for item in said.as_array().into_iter().flatten() {
        let kind = item["T"].as_str();
        if kind == Some("error") {
            return Err(stream_error(item));
        }
        let Some(k) = symbols.iter().position(|(s, _)| item["S"] == s.as_str()) else {
            continue;
        };
        let id = symbols[k].1;
        let number = |key: &str| item[key].as_f64().filter(|n| *n > 0.0);
        let ts = item["t"].as_str().and_then(parse_rfc3339);
        let event = match kind {
            Some("q") => (|| {
                let quote = Quote {
                    ts: ts?,
                    bid: Price::from_f64(number("bp")?),
                    bid_qty: Qty::from_f64(number("bs")? * ROUND_LOT),
                    ask: Price::from_f64(number("ap")?),
                    ask_qty: Qty::from_f64(number("as")? * ROUND_LOT),
                };
                Some(Event::Quote { id, quote })
            })(),
            Some("t") => (|| {
                let trade = Trade {
                    ts: ts?,
                    price: Price::from_f64(number("p")?),
                    qty: Qty::from_f64(number("s")?),
                };
                Some(Event::Trade { id, trade })
            })(),
            _ => None,
        };
        found.extend(event);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use quantika_core::time::{MINUTE, parse_date};

    use super::*;

    #[test]
    fn answers_give_json_or_alpacas_reason() {
        assert_eq!(answer("{\"id\":\"a\"}\n200"), Ok(json!({"id": "a"})));
        assert_eq!(answer("\n204"), Ok(Value::Null));
        let refused = "{\"code\":40310000,\"message\":\"insufficient buying power\"}\n403";
        assert_eq!(
            answer(refused),
            Err("403: insufficient buying power".into())
        );
        assert_eq!(answer("Not Found\n404"), Err("404: Not Found".into()));
        let html = "<html><head><title>401 Authorization Required</title></head></html>\n401";
        assert_eq!(answer(html), Err("401: Alpaca refused the key".into()));
        assert!(answer("").is_err());
    }

    #[test]
    fn the_secret_goes_in_curls_config() {
        let config = Keys::new("PK1\n", " s\"e\\c \n").config();
        assert_eq!(
            config,
            "header = \"APCA-API-KEY-ID: PK1\"\nheader = \"APCA-API-SECRET-KEY: s\\\"e\\\\c\"\n"
        );
    }

    #[test]
    fn bars_parse_with_their_open_times() {
        let row = json!({"t": "2021-02-22T19:15:00Z", "o": 388.985, "h": 389.13, "l": 388.975,
                         "c": 389.12, "v": 49378, "n": 461, "vw": 389.06});
        let bar = parse_bar(&row).unwrap();
        let day = parse_date("2021-02-22").unwrap();
        assert_eq!(bar.ts, day + 19 * HOUR + 15 * MINUTE);
        assert_eq!((bar.open.to_f64(), bar.close.to_f64()), (388.985, 389.12));
        assert_eq!(bar.volume.to_f64(), 49378.0);
        assert!(parse_bar(&json!({"t": "2021-02-22T19:15:00Z", "o": 1.0})).is_none());
    }

    #[test]
    fn a_page_gives_the_bars_that_had_ended() {
        let minute = parse_date("2026-12-15").unwrap() + 14 * HOUR;
        let row = |at: &str| json!({"t": at, "o": 1.0, "h": 1.0, "l": 1.0, "c": 1.0, "v": 5});
        let page = json!({"bars": {
            "SPY": [row("2026-12-15T13:59:00Z"), row("2026-12-15T14:00:00Z"),
                    row("2026-12-15T14:01:00Z")],
            "QQQ": [row("2026-12-15T14:00:00Z")],
        }, "next_page_token": null});
        // At 14:01:30, 14:01's is still forming; 13:59's is before what was asked for.
        let found = page_bars(&page, minute, minute + 90 * SECOND, MINUTE).unwrap();
        let mut found: Vec<_> = found.iter().map(|(s, bar)| (s.as_str(), bar.ts)).collect();
        found.sort();
        assert_eq!(found, [("QQQ", minute), ("SPY", minute)]);
        assert_eq!(
            page_bars(&json!({"bars": null}), minute, minute, MINUTE),
            Ok(Vec::new())
        );
        assert!(page_bars(&json!({"bars": {"SPY": [{"t": "x"}]}}), 0, minute, MINUTE).is_err());
    }

    #[test]
    fn polls_follow_each_period_twice() {
        let hour = parse_date("2026-12-15").unwrap() + 14 * HOUR;
        assert_eq!(next_poll(hour, MINUTE), hour + SETTLE);
        assert_eq!(next_poll(hour + SETTLE, MINUTE), hour + LATE);
        assert_eq!(next_poll(hour + LATE, MINUTE), hour + MINUTE + SETTLE);
        assert_eq!(
            next_poll(hour + 30 * SECOND, MINUTE),
            hour + MINUTE + SETTLE
        );
        assert_eq!(next_poll(hour + 5 * SECOND, HOUR), hour + LATE);
        assert_eq!(next_poll(hour + 10 * MINUTE, HOUR), hour + HOUR + SETTLE);
    }

    #[test]
    fn quotes_and_trades_become_events() {
        let symbols = vec![("SPY".to_owned(), InstrumentId(3))];
        let text = r#"[{"T":"q","S":"SPY","bx":"V","bp":500.1,"bs":2,"ax":"V","ap":500.2,"as":1,
                        "t":"2026-12-15T14:30:00.5Z"},
                       {"T":"t","S":"SPY","i":1,"x":"V","p":500.15,"s":10,
                        "t":"2026-12-15T14:30:01Z"},
                       {"T":"q","S":"SPY","bp":500.1,"bs":2,"ap":0,"as":0,
                        "t":"2026-12-15T14:30:02Z"},
                       {"T":"t","S":"QQQ","p":400,"s":1,"t":"2026-12-15T14:30:01Z"},
                       {"T":"subscription","quotes":["SPY"],"trades":["SPY"]}]"#;
        let found = parse_message(text, &symbols).unwrap();
        let at = parse_date("2026-12-15").unwrap() + 14 * HOUR + 30 * MINUTE;
        let id = InstrumentId(3);
        assert_eq!(
            found,
            [
                Event::Quote {
                    id,
                    quote: Quote {
                        ts: at + SECOND / 2,
                        bid: Price::from_f64(500.1),
                        bid_qty: Qty::from_f64(200.0),
                        ask: Price::from_f64(500.2),
                        ask_qty: Qty::from_f64(100.0),
                    },
                },
                Event::Trade {
                    id,
                    trade: Trade {
                        ts: at + SECOND,
                        price: Price::from_f64(500.15),
                        qty: Qty::from_f64(10.0),
                    },
                },
            ]
        );
        let error = r#"[{"T":"error","code":406,"msg":"connection limit exceeded"}]"#;
        assert_eq!(
            parse_message(error, &symbols),
            Err("406 connection limit exceeded".into())
        );
    }
}
