//! OANDA's v20 API, practice and live: the client every OANDA request goes through, the table
//! of its endpoints, instruments and candles for storage, and the live feed of prices and of
//! bars as they close.
//!
//! Order entry is in quantika-exec. A token works on the environment it was made for only, so
//! each has its own: QUANTIKA_OANDA_PRACTICE_TOKEN and QUANTIKA_OANDA_LIVE_TOKEN, and, when the
//! token reaches more than one account, QUANTIKA_OANDA_PRACTICE_ACCOUNT or
//! QUANTIKA_OANDA_LIVE_ACCOUNT says which. Data comes through practice's when it is set.
//!
//! Requests go through curl, as the other connectors' do, with the token in a config on curl's
//! stdin rather than in its arguments, where `ps` would show it.
//!
//! ponytail: a curl process, and so a TLS handshake (~100–200 ms), per request, spaced 500 ms
//! apart as OANDA takes 2 new connections a second, from this process only. A kept-alive client
//! when order latency matters, or several processes call at once.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use quantika_core::time::{SECOND, now};
use quantika_core::{
    AssetClass, Bar, Event, Instrument, InstrumentId, Interval, Price, Qty, Quote, Ts,
};
use serde_json::Value;

use crate::ticks::Recorder;
use crate::{History, caught_up, note};

/// The catalog's venue for OANDA's instruments: `oanda:EUR_USD`.
pub const VENUE: &str = "oanda";

/// How long after a bar closes the feed asks for it, and how long between asks while OANDA
/// hasn't closed it yet.
const GRACE: Ts = 2 * SECOND;
/// How many times more the feed asks for a late bar before waiting for the next.
const RETRIES: u32 = 5;

/// OANDA's environments: practice, its demo accounts, and live, with real money.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Env {
    Practice,
    Live,
}

impl Env {
    pub const ALL: [Env; 2] = [Env::Practice, Env::Live];

    pub fn name(self) -> &'static str {
        match self {
            Env::Practice => "practice",
            Env::Live => "live",
        }
    }

    pub fn parse(name: &str) -> Option<Env> {
        Env::ALL.into_iter().find(|env| env.name() == name)
    }

    fn rest(self) -> &'static str {
        match self {
            Env::Practice => "https://api-fxpractice.oanda.com",
            Env::Live => "https://api-fxtrade.oanda.com",
        }
    }

    fn stream(self) -> &'static str {
        match self {
            Env::Practice => "https://stream-fxpractice.oanda.com",
            Env::Live => "https://stream-fxtrade.oanda.com",
        }
    }

    pub const fn token_var(self) -> &'static str {
        match self {
            Env::Practice => "QUANTIKA_OANDA_PRACTICE_TOKEN",
            Env::Live => "QUANTIKA_OANDA_LIVE_TOKEN",
        }
    }

    pub fn account_var(self) -> &'static str {
        match self {
            Env::Practice => "QUANTIKA_OANDA_PRACTICE_ACCOUNT",
            Env::Live => "QUANTIKA_OANDA_LIVE_ACCOUNT",
        }
    }

    pub fn has_token(self) -> bool {
        std::env::var_os(self.token_var()).is_some()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An environment's token, and the account it works with. No `Debug`: it holds the token.
#[derive(Clone)]
pub struct Client {
    pub env: Env,
    token: String,
    pub account: String,
}

impl Client {
    /// `env`'s client, from its token's variable, with no account yet: enough for the
    /// endpoints outside one.
    pub fn bare(env: Env) -> Result<Client, String> {
        let token = std::env::var(env.token_var()).map_err(|_| {
            format!(
                "OANDA's {} account needs {}, an API token from OANDA's hub",
                env.name(),
                env.token_var()
            )
        })?;
        Ok(Client {
            env,
            token,
            account: String::new(),
        })
    }

    /// `env`'s client, with the account its variable names, or the token's only one.
    pub fn new(env: Env) -> Result<Client, String> {
        let mut client = Client::bare(env)?;
        client.account = match std::env::var(env.account_var()) {
            Ok(id) => id,
            Err(_) => {
                let json = client.call("GET", "/v3/accounts", &[], None)?;
                let ids: Vec<&str> = (json["accounts"].as_array().into_iter().flatten())
                    .filter_map(|account| account["id"].as_str())
                    .collect();
                match ids[..] {
                    [one] => one.to_owned(),
                    [] => return Err(format!("the {} token reaches no account", env.name())),
                    _ => {
                        return Err(format!(
                            "the {} token reaches accounts {}: {} says which to use",
                            env.name(),
                            ids.join(", "),
                            env.account_var()
                        ));
                    }
                }
            }
        };
        Ok(client)
    }

    /// `env`'s client, made once a process.
    pub fn of(env: Env) -> Result<Client, String> {
        static KEPT: Mutex<Vec<Client>> = Mutex::new(Vec::new());
        let mut kept = lock(&KEPT);
        if let Some(client) = kept.iter().find(|client| client.env == env) {
            return Ok(client.clone());
        }
        let client = Client::new(env)?;
        kept.push(client.clone());
        Ok(client)
    }

    /// The client data comes through: practice's if its token is set, else live's.
    pub fn data() -> Result<Client, String> {
        match (Env::Practice.has_token(), Env::Live.has_token()) {
            (false, false) => Err(format!(
                "OANDA's data needs {} or {}, an API token from OANDA's hub",
                Env::Practice.token_var(),
                Env::Live.token_var()
            )),
            (true, _) => Client::of(Env::Practice),
            (false, true) => Client::of(Env::Live),
        }
    }

    /// `template`, an endpoint's path, with this client's account for `{account}` and `args`
    /// for its other `{…}`, in order.
    pub fn path(&self, template: &str, args: &[&str]) -> Result<String, String> {
        let mut path = String::new();
        let mut args = args.iter();
        let mut rest = template;
        while let Some((before, after)) = rest.split_once('{') {
            let (name, after) = after.split_once('}').ok_or("an endpoint without its }")?;
            path += before;
            match name {
                "account" => path += &encode(&self.account),
                name => path += &encode(args.next().ok_or_else(|| format!("which {name}?"))?),
            }
            rest = after;
        }
        if args.next().is_some() {
            return Err(format!("{template} takes fewer arguments"));
        }
        Ok(path + rest)
    }

    /// curl's config for a request: the URL, the token, and the body, if there is one.
    fn config(&self, method: &str, url: &str, body: Option<&str>, unix: bool) -> String {
        let mut config = format!("url = {}\n", quoted(url));
        config += &format!(
            "header = {}\n",
            quoted(&format!("Authorization: Bearer {}", self.token))
        );
        if unix {
            config += "header = \"Accept-Datetime-Format: UNIX\"\n";
        }
        if method != "GET" {
            config += &format!("request = {}\n", quoted(method));
        }
        if let Some(body) = body {
            config += "header = \"Content-Type: application/json\"\n";
            config += &format!("data-binary = {}\n", quoted(body));
        }
        config
    }

    /// The answer to `method` on `path` with `query` and `body`, its times in UNIX seconds.
    pub fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&str>,
    ) -> Result<Value, String> {
        self.request(method, path, query, body, true)
    }

    /// [`call`](Client::call)'s, with its times in UNIX seconds or RFC 3339.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<&str>,
        unix: bool,
    ) -> Result<Value, String> {
        let url = format!("{}{path}{}", self.env.rest(), query_string(query));
        let mut args = vec!["-sS", "-m", "30", "-K", "-", "-w", "\n%{http_code}"];
        if method == "GET" {
            args.extend(["--retry", "2"]); // Never an order twice.
        }
        let out = curl(&args, &self.config(method, &url, body, unix))?
            .wait_with_output()
            .map_err(|err| format!("curl: {err}"))?;
        if !out.status.success() {
            return Err(format!(
                "OANDA: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let (body, status) = text.rsplit_once('\n').unwrap_or(("", &text));
        let status: u16 = status.trim().parse().unwrap_or(0);
        let json = match body.trim() {
            "" => Value::Null,
            body => serde_json::from_str(body).map_err(|_| {
                let said: String = body.chars().take(120).collect();
                format!("OANDA answered {status}: {}", said.trim())
            })?,
        };
        match status {
            200..300 => Ok(json),
            _ => Err(error_text(status, &json)),
        }
    }

    /// A stream from the streaming host, as curl prints it: a JSON object a line, heartbeats
    /// included. curl ends once 20 seconds pass without a byte, as heartbeats come every 5.
    pub fn stream(
        &self,
        path: &str,
        query: &[(&str, String)],
        unix: bool,
    ) -> Result<Child, String> {
        let url = format!("{}{path}{}", self.env.stream(), query_string(query));
        let args = [
            "-sS",
            "-N",
            "--fail-with-body",
            "--speed-limit",
            "1",
            "--speed-time",
            "20",
            "-K",
            "-",
        ];
        curl(&args, &self.config("GET", &url, None, unix))
    }
}

/// curl, started with `args` and given `config` on stdin, once [`pace`] lets it.
fn curl(args: &[&str], config: &str) -> Result<Child, String> {
    pace();
    let mut child = Command::new("curl")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("couldn't run curl: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes()); // Closed as it drops.
    }
    Ok(child)
}

/// Waits until 500 ms have passed since the last connection this process opened.
fn pace() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if let Some(at) = *last {
        thread::sleep(Duration::from_millis(500).saturating_sub(at.elapsed()));
    }
    *last = Some(Instant::now());
}

/// `text` as a quoted value in a curl config.
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out += "\\\\",
            '"' => out += "\\\"",
            '\n' => out += "\\n",
            '\r' => out += "\\r",
            '\t' => out += "\\t",
            c => out.push(c),
        }
    }
    out + "\""
}

/// `text` percent-encoded, but for the characters URLs leave be.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            byte => out += &format!("%{byte:02X}"),
        }
    }
    out
}

fn query_string(query: &[(&str, String)]) -> String {
    let pairs: Vec<String> = (query.iter())
        .map(|(name, value)| format!("{}={}", encode(name), encode(value)))
        .collect();
    match pairs.is_empty() {
        true => String::new(),
        false => format!("?{}", pairs.join("&")),
    }
}

/// What OANDA's answer with `status` says went wrong.
fn error_text(status: u16, json: &Value) -> String {
    let message = json["errorMessage"].as_str().unwrap_or("no reason given");
    let reason = ["orderRejectTransaction", "orderCancelTransaction"]
        .iter()
        .find_map(|t| {
            let t = &json[t];
            t["rejectReason"].as_str().or(t["reason"].as_str())
        });
    match reason {
        Some(reason) => format!("OANDA ({status}): {message} ({reason})"),
        None => format!("OANDA ({status}): {message}"),
    }
}

/// One of OANDA's endpoints: its name here, method, path, and what it does.
pub type Endpoint = (&'static str, &'static str, &'static str, &'static str);

/// Every v20 endpoint. Those under /stream are served by the streaming host.
pub const ENDPOINTS: [Endpoint; 35] = [
    (
        "accounts",
        "GET",
        "/v3/accounts",
        "the accounts the token reaches",
    ),
    (
        "account",
        "GET",
        "/v3/accounts/{account}",
        "the account in full: orders, trades, positions",
    ),
    (
        "summary",
        "GET",
        "/v3/accounts/{account}/summary",
        "balance, NAV, margin",
    ),
    (
        "instruments",
        "GET",
        "/v3/accounts/{account}/instruments",
        "what it trades (instruments=A,B)",
    ),
    (
        "configure",
        "PATCH",
        "/v3/accounts/{account}/configuration",
        "alias, marginRate (--body)",
    ),
    (
        "changes",
        "GET",
        "/v3/accounts/{account}/changes",
        "changes since sinceTransactionID=N",
    ),
    (
        "create-order",
        "POST",
        "/v3/accounts/{account}/orders",
        "place an order (--body {\"order\":…})",
    ),
    (
        "orders",
        "GET",
        "/v3/accounts/{account}/orders",
        "orders (state=, instrument=, count=, ids=)",
    ),
    (
        "pending-orders",
        "GET",
        "/v3/accounts/{account}/pendingOrders",
        "orders waiting to fill",
    ),
    (
        "order",
        "GET",
        "/v3/accounts/{account}/orders/{order}",
        "an order, by id or @client-id",
    ),
    (
        "replace-order",
        "PUT",
        "/v3/accounts/{account}/orders/{order}",
        "cancel and replace (--body)",
    ),
    (
        "cancel-order",
        "PUT",
        "/v3/accounts/{account}/orders/{order}/cancel",
        "cancel an order",
    ),
    (
        "order-extensions",
        "PUT",
        "/v3/accounts/{account}/orders/{order}/clientExtensions",
        "an order's client id, tag, comment (--body)",
    ),
    (
        "positions",
        "GET",
        "/v3/accounts/{account}/positions",
        "every position the account had",
    ),
    (
        "open-positions",
        "GET",
        "/v3/accounts/{account}/openPositions",
        "the positions held",
    ),
    (
        "position",
        "GET",
        "/v3/accounts/{account}/positions/{instrument}",
        "an instrument's",
    ),
    (
        "close-position",
        "PUT",
        "/v3/accounts/{account}/positions/{instrument}/close",
        "close it (--body {\"longUnits\":\"ALL\"})",
    ),
    (
        "latest-candles",
        "GET",
        "/v3/accounts/{account}/candles/latest",
        "last closed candles (candleSpecifications=EUR_USD:M1:M)",
    ),
    (
        "pricing",
        "GET",
        "/v3/accounts/{account}/pricing",
        "prices now (instruments=A,B)",
    ),
    (
        "price-stream",
        "GET",
        "/v3/accounts/{account}/pricing/stream",
        "prices as they change (instruments=A,B)",
    ),
    (
        "candles",
        "GET",
        "/v3/accounts/{account}/instruments/{instrument}/candles",
        "candles (granularity=, count=, from=, to=, price=)",
    ),
    (
        "trades",
        "GET",
        "/v3/accounts/{account}/trades",
        "trades (state=, instrument=, count=, ids=)",
    ),
    (
        "open-trades",
        "GET",
        "/v3/accounts/{account}/openTrades",
        "the trades open",
    ),
    (
        "trade",
        "GET",
        "/v3/accounts/{account}/trades/{trade}",
        "a trade, by id or @client-id",
    ),
    (
        "close-trade",
        "PUT",
        "/v3/accounts/{account}/trades/{trade}/close",
        "close it, or part (--body {\"units\":\"10\"})",
    ),
    (
        "trade-extensions",
        "PUT",
        "/v3/accounts/{account}/trades/{trade}/clientExtensions",
        "a trade's client id, tag, comment (--body)",
    ),
    (
        "trade-orders",
        "PUT",
        "/v3/accounts/{account}/trades/{trade}/orders",
        "its take profit, stop loss, trailing stop (--body)",
    ),
    (
        "transactions",
        "GET",
        "/v3/accounts/{account}/transactions",
        "pages (from=, to=, type=)",
    ),
    (
        "transaction",
        "GET",
        "/v3/accounts/{account}/transactions/{transaction}",
        "one",
    ),
    (
        "transactions-range",
        "GET",
        "/v3/accounts/{account}/transactions/idrange",
        "from=ID to=ID",
    ),
    (
        "transactions-since",
        "GET",
        "/v3/accounts/{account}/transactions/sinceid",
        "after id=ID",
    ),
    (
        "transaction-stream",
        "GET",
        "/v3/accounts/{account}/transactions/stream",
        "transactions as they happen",
    ),
    (
        "instrument-candles",
        "GET",
        "/v3/instruments/{instrument}/candles",
        "candles without an account",
    ),
    (
        "order-book",
        "GET",
        "/v3/instruments/{instrument}/orderBook",
        "OANDA's clients' orders",
    ),
    (
        "position-book",
        "GET",
        "/v3/instruments/{instrument}/positionBook",
        "OANDA's clients' positions",
    ),
];

pub fn endpoint(name: &str) -> Option<&'static Endpoint> {
    ENDPOINTS.iter().find(|endpoint| endpoint.0 == name)
}

/// A decimal string as OANDA sends most numbers, or a number.
pub fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn price(value: &Value) -> Option<Price> {
    number(value).map(Price::from_f64)
}

/// A time as OANDA sends it with UNIX times: `"1700000000.123456789"`.
pub fn parse_time(value: &Value) -> Option<Ts> {
    let text = value.as_str()?;
    let (secs, fraction) = text.split_once('.').unwrap_or((text, ""));
    let nanos: i64 = format!("{fraction:0<9}").get(..9)?.parse().ok()?;
    Some(secs.parse::<i64>().ok()? * SECOND + nanos)
}

/// `ts` as OANDA takes UNIX times.
fn unix(ts: Ts) -> String {
    format!("{}.{:09}", ts.div_euclid(SECOND), ts.rem_euclid(SECOND))
}

/// OANDA's name for `interval`.
pub fn granularity(interval: Interval) -> &'static str {
    match interval {
        Interval::M1 => "M1",
        Interval::M5 => "M5",
        Interval::M15 => "M15",
        Interval::M30 => "M30",
        Interval::H1 => "H1",
        Interval::D1 => "D",
        Interval::W1 => "W",
    }
}

// --- Instruments and history ---

/// `symbol`, like `EUR_USD`, as the account's instruments describe it.
pub fn instrument(client: &Client, symbol: &str) -> Result<Instrument, String> {
    let path = client.path("/v3/accounts/{account}/instruments", &[])?;
    let json = client.call("GET", &path, &[("instruments", symbol.into())], None)?;
    parse_instrument(&json, symbol)
}

fn parse_instrument(json: &Value, symbol: &str) -> Result<Instrument, String> {
    let found = (json["instruments"].as_array())
        .and_then(|all| all.iter().find(|i| i["name"] == symbol))
        .ok_or_else(|| format!("OANDA has no {symbol}: its names look like EUR_USD"))?;
    let (Some(display), Some(units)) = (
        found["displayPrecision"].as_i64(),
        found["tradeUnitsPrecision"].as_i64(),
    ) else {
        return Err(format!("{symbol}: no precisions in its description"));
    };
    let asset_class = match found["type"].as_str() {
        Some("CURRENCY") => AssetClass::Fx,
        _ => AssetClass::Other,
    };
    Ok(Instrument {
        id: InstrumentId(0),
        symbol: symbol.to_owned(),
        venue: VENUE.to_owned(),
        asset_class,
        currency: symbol.rsplit('_').next().unwrap_or(symbol).to_owned(),
        tick: Price::from_f64(10f64.powi(-display as i32)),
        lot: Qty::from_f64(10f64.powi(-units as i32)),
        multiplier: 1,
        name: found["displayName"].as_str().unwrap_or(symbol).to_owned(),
    })
}

/// `symbol`'s closed `interval` bars that opened in `from..to`.
pub fn history(symbol: &str, interval: Interval, from: Ts, to: Ts) -> Result<History, String> {
    let client = Client::data()?;
    let instrument = instrument(&client, symbol)?;
    let bars = candles(&client, symbol, interval, from, to)?;
    Ok(History { instrument, bars })
}

/// How many candles one request brings.
const PAGE: usize = 5000;

/// `symbol`'s closed `interval` bars that opened in `from..to`, of mid prices, a page of 5000
/// at a time. Days and weeks start at midnight UTC, and weeks on Mondays, as Binance's do.
pub fn candles(
    client: &Client,
    symbol: &str,
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<Vec<Bar>, String> {
    let path = client.path(
        "/v3/accounts/{account}/instruments/{instrument}/candles",
        &[symbol],
    )?;
    let (from, to) = (from.max(0), to.min(now()));
    let mut bars: Vec<Bar> = Vec::new();
    let (mut start, mut first) = (from, true);
    while start < to {
        let query = [
            ("price", "M".to_owned()),
            ("granularity", granularity(interval).to_owned()),
            ("count", PAGE.to_string()),
            ("from", unix(start)),
            ("includeFirst", first.to_string()),
            ("dailyAlignment", "0".to_owned()),
            ("alignmentTimezone", "UTC".to_owned()),
            ("weeklyAlignment", "Monday".to_owned()),
        ];
        let page = parse_candles(&client.call("GET", &path, &query, None)?)?;
        let Some(&(last, _)) = page.last() else { break };
        let full = page.len() == PAGE;
        (start, first) = (last.ts, false);
        let after = bars.last().map_or(Ts::MIN, |bar| bar.ts);
        bars.extend(
            (page.into_iter())
                .filter(|&(bar, complete)| {
                    complete && bar.ts >= from && bar.ts < to && bar.ts > after
                })
                .map(|(bar, _)| bar),
        );
        if !full {
            break;
        }
    }
    Ok(bars)
}

/// Candles as OANDA sends them, of mid prices with UNIX times: each bar, and whether it has
/// closed. Volume is how many prices it had.
fn parse_candles(json: &Value) -> Result<Vec<(Bar, bool)>, String> {
    let rows = json["candles"].as_array().ok_or("OANDA sent no candles")?;
    (rows.iter())
        .map(|candle| {
            let mid = &candle["mid"];
            let bar = Bar {
                ts: parse_time(&candle["time"])?,
                open: price(&mid["o"])?,
                high: price(&mid["h"])?,
                low: price(&mid["l"])?,
                close: price(&mid["c"])?,
                volume: Qty::from_f64(number(&candle["volume"])?),
            };
            Some((bar, candle["complete"] == true))
        })
        .collect::<Option<_>>()
        .ok_or_else(|| "OANDA sent a candle that isn't one".into())
}

// --- Live feed ---

/// What a line of the price stream says.
#[derive(Debug, PartialEq)]
enum Said {
    /// A quote of symbol `k`, and whether it can be traded now.
    Quote(usize, Event, bool),
    Error(String),
}

/// The quote a price stream line has, if it is one of `symbols`', or its error. Heartbeats
/// say nothing.
fn parse_price(line: &str, symbols: &[(String, InstrumentId)]) -> Option<Said> {
    let json: Value = serde_json::from_str(line).ok()?;
    if let Some(message) = json["errorMessage"].as_str() {
        return Some(Said::Error(message.to_owned()));
    }
    if json["type"] == "HEARTBEAT" {
        return None;
    }
    let k = (symbols.iter()).position(|(symbol, _)| json["instrument"] == symbol.as_str())?;
    let (bid, ask) = (&json["bids"][0], &json["asks"][0]);
    let quote = Quote {
        ts: parse_time(&json["time"])?,
        bid: price(&bid["price"])?,
        bid_qty: Qty::from_f64(number(&bid["liquidity"]).unwrap_or(0.0)),
        ask: price(&ask["price"])?,
        ask_qty: Qty::from_f64(number(&ask["liquidity"]).unwrap_or(0.0)),
    };
    let tradeable = json["tradeable"]
        .as_bool()
        .unwrap_or(json["status"] == "tradeable");
    let id = symbols[k].1;
    Some(Said::Quote(k, Event::Quote { id, quote }, tradeable))
}

/// The live feed's connections. Dropping it ends them.
pub struct Feed {
    stream: Arc<Mutex<Option<Child>>>,
    stopped: Arc<AtomicBool>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(child) = lock(&self.stream).as_mut() {
            let _ = child.kill();
        }
    }
}

/// Streams `symbols`' quotes and closed `interval` bars into `events`, from threads of their
/// own, reconnecting when the price stream drops, until the [`Feed`] is dropped. `symbols` pairs
/// each OANDA instrument with the engine's id for it, and `next` gives each the open time of
/// the first bar it wants. OANDA streams no bars: they are asked for 2 seconds after each
/// closes, again while one is late and the market open. With a `record` home, the quotes are
/// also kept there as ticks, under `oanda`: practice's prices are live's.
pub fn feed(
    client: Client,
    symbols: Vec<(String, InstrumentId)>,
    next: Vec<Ts>,
    interval: Interval,
    events: Sender<Event>,
    record: Option<PathBuf>,
) -> Feed {
    let feed = Feed {
        stream: Arc::default(),
        stopped: Arc::default(),
    };
    let tradeable: Arc<Vec<AtomicBool>> =
        Arc::new(symbols.iter().map(|_| AtomicBool::new(true)).collect());
    let (stream, stopped) = (Arc::clone(&feed.stream), Arc::clone(&feed.stopped));
    let prices = Prices {
        client: client.clone(),
        symbols: symbols.clone(),
        events: events.clone(),
        tradeable: Arc::clone(&tradeable),
        stream,
        stopped: Arc::clone(&stopped),
    };
    thread::spawn(move || {
        let recorder =
            record.map(|home| RefCell::new(Recorder::new(&home, VENUE, &prices.symbols)));
        prices.run(recorder.as_ref());
    });
    thread::spawn(move || {
        let mut bars = Bars {
            client,
            symbols,
            next,
            interval,
            events,
            tradeable,
        };
        bars.run(&stopped);
    });
    feed
}

/// The price stream's side of the feed.
struct Prices {
    client: Client,
    symbols: Vec<(String, InstrumentId)>,
    events: Sender<Event>,
    tradeable: Arc<Vec<AtomicBool>>,
    stream: Arc<Mutex<Option<Child>>>,
    stopped: Arc<AtomicBool>,
}

impl Prices {
    fn run(&self, recorder: Option<&RefCell<Recorder>>) {
        let path = match self
            .client
            .path("/v3/accounts/{account}/pricing/stream", &[])
        {
            Ok(path) => path,
            Err(err) => return note(format!("oanda feed: {err}")),
        };
        let names: Vec<&str> = self.symbols.iter().map(|(s, _)| s.as_str()).collect();
        let query = [("instruments", names.join(","))];
        while !self.stopped.load(Ordering::Relaxed) {
            match self.client.stream(&path, &query, true) {
                Ok(mut child) => {
                    let out = child.stdout.take();
                    *lock(&self.stream) = Some(child);
                    // Dropped meanwhile, the feed found no child to kill.
                    if self.stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    if !self.read(out, recorder) {
                        break; // Nobody is listening any more.
                    }
                    let why = self.ended();
                    note(format!("oanda feed: {why}"));
                }
                Err(err) => note(format!("oanda feed: {err}")),
            }
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            note("oanda feed: reconnecting".into());
            thread::sleep(Duration::from_secs(1));
        }
        if let Some(mut child) = lock(&self.stream).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Passes the stream's quotes on until it ends. False once nobody listens.
    fn read(&self, out: Option<impl Read>, recorder: Option<&RefCell<Recorder>>) -> bool {
        let Some(out) = out else { return true };
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            let received = now();
            match parse_price(&line, &self.symbols) {
                Some(Said::Quote(k, event, tradeable)) => {
                    self.tradeable[k].store(tradeable, Ordering::Relaxed);
                    if self.events.send(event).is_err() {
                        return false;
                    }
                    if let Some(recorder) = recorder {
                        recorder.borrow_mut().record(&event, received);
                    }
                }
                Some(Said::Error(message)) => note(format!("oanda feed: {message}")),
                None => {}
            }
        }
        true
    }

    /// Why the stream ended, as curl says, once it has.
    fn ended(&self) -> String {
        let Some(mut child) = lock(&self.stream).take() else {
            return "the price stream ended".into();
        };
        let _ = child.kill();
        let mut said = String::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut said);
        }
        let _ = child.wait();
        match said.trim() {
            "" => "the price stream ended".into(),
            said => said.to_owned(),
        }
    }
}

/// The bars' side of the feed.
struct Bars {
    client: Client,
    symbols: Vec<(String, InstrumentId)>,
    next: Vec<Ts>,
    interval: Interval,
    events: Sender<Event>,
    tradeable: Arc<Vec<AtomicBool>>,
}

impl Bars {
    fn run(&mut self, stopped: &AtomicBool) {
        let step = self.interval.nanos();
        let mut retries = 0;
        loop {
            let Some(late) = self.poll() else {
                return; // Nobody is listening any more.
            };
            let wait = match late && retries < RETRIES {
                true => {
                    retries += 1;
                    GRACE
                }
                false => {
                    retries = 0;
                    let now = now();
                    (now.div_euclid(step) + 1) * step + GRACE - now
                }
            };
            let until = Instant::now() + Duration::from_nanos(wait.max(0) as u64);
            while Instant::now() < until {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(until.saturating_duration_since(Instant::now()).min(SLICE));
            }
            if stopped.load(Ordering::Relaxed) {
                return;
            }
        }
    }

    /// Sends the bars closed since each tradeable symbol's next one. Says whether one is still
    /// missing the last bar to close, or `None` once nobody listens.
    fn poll(&mut self) -> Option<bool> {
        let (step, to) = (self.interval.nanos(), now());
        let mut found = Vec::new();
        for (k, (symbol, id)) in self.symbols.iter().enumerate() {
            if self.next[k] + step > to || !self.tradeable[k].load(Ordering::Relaxed) {
                continue;
            }
            match candles(&self.client, symbol, self.interval, self.next[k], to) {
                Ok(bars) => found.extend(bars.into_iter().map(|bar| (k, *id, bar))),
                Err(err) => note(format!("oanda feed: {symbol}'s bars: {err}")),
            }
        }
        for event in caught_up(found, &mut self.next, step) {
            self.events.send(event).ok()?;
        }
        let closed = to.div_euclid(step) * step;
        let late = (self.next.iter().enumerate())
            .any(|(k, next)| next + step <= closed && self.tradeable[k].load(Ordering::Relaxed));
        Some(late)
    }
}

/// How often a waiting bar thread looks whether the feed was dropped.
const SLICE: Duration = Duration::from_millis(250);

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn client() -> Client {
        Client {
            env: Env::Practice,
            token: "t\"ok\\en".into(),
            account: "101-004-1".into(),
        }
    }

    #[test]
    fn the_token_goes_in_a_quoted_config() {
        let config = client().config("PUT", "https://x/y?a=1", Some("{\"a\":\"b\\n\"}"), true);
        assert_eq!(
            config,
            "url = \"https://x/y?a=1\"\n\
             header = \"Authorization: Bearer t\\\"ok\\\\en\"\n\
             header = \"Accept-Datetime-Format: UNIX\"\n\
             request = \"PUT\"\n\
             header = \"Content-Type: application/json\"\n\
             data-binary = \"{\\\"a\\\":\\\"b\\\\n\\\"}\"\n"
        );
        assert!(!client().config("GET", "u", None, false).contains("request"));
    }

    #[test]
    fn endpoints_take_the_account_and_their_arguments() {
        let client = client();
        let (_, method, path, _) = endpoint("close-trade").unwrap();
        assert_eq!(method, &"PUT");
        assert_eq!(
            client.path(path, &["@qk1-2"]),
            Ok("/v3/accounts/101-004-1/trades/%40qk1-2/close".into())
        );
        assert_eq!(
            client.path(path, &[]),
            Err("which trade?".into()),
            "a missing argument"
        );
        assert!(client.path("/v3/accounts", &["x"]).is_err(), "one too many");
        assert_eq!(
            query_string(&[("instruments", "EUR_USD,GBP_USD".into())]),
            "?instruments=EUR_USD%2CGBP_USD"
        );
        let mut names: Vec<_> = ENDPOINTS.iter().map(|e| e.0).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), ENDPOINTS.len(), "names are unique");
    }

    #[test]
    fn instruments_give_tick_lot_and_currency() {
        let json = json!({"instruments":[{"name":"USD_JPY","type":"CURRENCY",
            "displayName":"USD/JPY","pipLocation":-2,"displayPrecision":3,
            "tradeUnitsPrecision":0,"minimumTradeSize":"1","marginRate":"0.04"}]});
        let found = parse_instrument(&json, "USD_JPY").unwrap();
        assert_eq!(
            (found.tick, found.lot),
            (Price::from_f64(0.001), Qty::from_f64(1.0))
        );
        assert_eq!(
            (
                found.currency.as_str(),
                found.asset_class,
                found.venue.as_str()
            ),
            ("JPY", AssetClass::Fx, "oanda")
        );
        assert!(parse_instrument(&json, "EURUSD").is_err());
    }

    #[test]
    fn candles_parse_with_unix_times() {
        let json = json!({"instrument":"EUR_USD","granularity":"M1","candles":[
            {"complete":true,"volume":42,"time":"1700000040.000000000",
                "mid":{"o":"1.08500","h":"1.08520","l":"1.08490","c":"1.08510"}},
            {"complete":false,"volume":3,"time":"1700000100.5",
                "mid":{"o":"1.08510","h":"1.08510","l":"1.08510","c":"1.08510"}}]});
        let candles = parse_candles(&json).unwrap();
        assert_eq!(candles[0].0.ts, 1_700_000_040 * SECOND);
        assert_eq!(candles[0].0.high, Price::from_f64(1.0852));
        assert_eq!(candles[0].0.volume, Qty::from_f64(42.0));
        assert_eq!((candles[0].1, candles[1].1), (true, false));
        assert_eq!(candles[1].0.ts, 1_700_000_100 * SECOND + 500_000_000);
        assert!(parse_candles(&json!({"candles":[{"time":"x"}]})).is_err());
        assert_eq!(unix(1_700_000_000 * SECOND + 5), "1700000000.000000005");
        assert_eq!(granularity(Interval::D1), "D");
    }

    #[test]
    fn prices_become_quotes_and_heartbeats_nothing() {
        let symbols = [("EUR_USD".to_owned(), InstrumentId(4))];
        let line = r#"{"type":"PRICE","time":"1700000000.250000000","bids":[{"price":"1.08500","liquidity":1000000}],"asks":[{"price":"1.08510","liquidity":500000}],"closeoutBid":"1.08498","closeoutAsk":"1.08512","status":"tradeable","tradeable":false,"instrument":"EUR_USD"}"#;
        let Some(Said::Quote(0, Event::Quote { id, quote }, false)) = parse_price(line, &symbols)
        else {
            panic!("not a quote")
        };
        assert_eq!(
            (id, quote.ts, quote.ask_qty),
            (
                InstrumentId(4),
                1_700_000_000 * SECOND + 250_000_000,
                Qty::from_f64(500_000.0)
            )
        );
        let heartbeat = r#"{"type":"HEARTBEAT","time":"1700000005.000000000"}"#;
        assert_eq!(parse_price(heartbeat, &symbols), None);
        assert_eq!(
            parse_price(&line.replace("EUR_USD", "GBP_USD"), &symbols),
            None
        );
        assert_eq!(
            parse_price(r#"{"errorMessage":"Insufficient authorization"}"#, &symbols),
            Some(Said::Error("Insufficient authorization".into()))
        );
    }

    #[test]
    fn errors_say_why() {
        let json = json!({"errorMessage":"Order rejected","orderRejectTransaction":
            {"rejectReason":"INSUFFICIENT_MARGIN"}});
        assert_eq!(
            error_text(400, &json),
            "OANDA (400): Order rejected (INSUFFICIENT_MARGIN)"
        );
    }
}
