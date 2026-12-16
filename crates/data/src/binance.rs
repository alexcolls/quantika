//! Binance, spot and USDⓈ-M futures: instruments, kline history for storage, and the live
//! market feed of best bids and offers, trades, and bars as they close.
//!
//! Order entry is in quantika-exec. History comes from production; the live feed from the
//! testnet when orders go there, so fills and prices come from the same book, and so do the
//! bars it missed, which it fetches when it connects.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use quantika_core::time::{DAY, civil_from_days, days_from_civil, fmt_date, now};
use quantika_core::{
    AssetClass, Bar, Event, Instrument, InstrumentId, Interval, Price, Qty, Quote, Trade, Ts,
};
use serde_json::Value;

use crate::ticks::{Recorder, TRADE, Tick};
use crate::ws::{self, Message};
use crate::{History, caught_up, download, note, unzip};

/// Nanoseconds in a millisecond, Binance's unit of time.
pub const MS: Ts = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Market {
    Spot,
    /// USDⓈ-margined futures.
    UsdM,
}

impl Market {
    pub const ALL: [Market; 2] = [Market::Spot, Market::UsdM];

    /// The catalog's venue for its instruments: `binance:BTCUSDT`, `binance-usdm:BTCUSDT`.
    pub fn venue(self) -> &'static str {
        match self {
            Market::Spot => "binance",
            Market::UsdM => "binance-usdm",
        }
    }

    pub fn from_venue(venue: &str) -> Option<Market> {
        Market::ALL
            .into_iter()
            .find(|market| market.venue() == venue)
    }

    fn rest(self, testnet: bool) -> &'static str {
        match (self, testnet) {
            (Market::Spot, false) => "https://api.binance.com/api/v3",
            (Market::Spot, true) => "https://testnet.binance.vision/api/v3",
            (Market::UsdM, false) => "https://fapi.binance.com/fapi/v1",
            (Market::UsdM, true) => "https://testnet.binancefuture.com/fapi/v1",
        }
    }

    /// Where data.binance.vision keeps its files.
    fn archive(self) -> &'static str {
        match self {
            Market::Spot => "https://data.binance.vision/data/spot",
            Market::UsdM => "https://data.binance.vision/data/futures/um",
        }
    }
}

/// Binance's name for `interval`.
pub fn interval_name(interval: Interval) -> &'static str {
    match interval {
        Interval::W1 => "1w",
        other => other.name(),
    }
}

fn get(url: &str) -> Result<Value, String> {
    let json = crate::get(url, "Binance")?;
    match json["msg"].as_str() {
        Some(msg) if json["code"].is_i64() => Err(format!("Binance: {msg}")),
        _ => Ok(json),
    }
}

/// A decimal string as Binance sends numbers.
fn number(value: &Value) -> Option<f64> {
    value.as_str()?.parse().ok()
}

fn price(value: &Value) -> Option<Price> {
    number(value).map(Price::from_f64)
}

fn qty(value: &Value) -> Option<Qty> {
    number(value).map(Qty::from_f64)
}

// --- Instruments and history ---

/// `symbol` on `market`, as its exchange info describes it.
pub fn instrument(market: Market, symbol: &str) -> Result<Instrument, String> {
    let url = match market {
        Market::Spot => format!("{}/exchangeInfo?symbol={symbol}", market.rest(false)),
        // It lists every contract: it can't be asked for one.
        Market::UsdM => format!("{}/exchangeInfo", market.rest(false)),
    };
    parse_instrument(market, &get(&url)?, symbol)
}

fn parse_instrument(market: Market, info: &Value, symbol: &str) -> Result<Instrument, String> {
    let found = (info["symbols"].as_array())
        .and_then(|all| all.iter().find(|s| s["symbol"] == symbol))
        .ok_or_else(|| format!("{} has no symbol {symbol}", market.venue()))?;
    let filter = |kind: &str, field: &str| {
        let filters = found["filters"].as_array()?;
        number(&filters.iter().find(|f| f["filterType"] == kind)?[field])
    };
    let (Some(tick), Some(lot)) = (
        filter("PRICE_FILTER", "tickSize"),
        filter("LOT_SIZE", "stepSize"),
    ) else {
        return Err(format!(
            "{symbol}: no tick or lot size in its exchange info"
        ));
    };
    let asset = |field: &str| found[field].as_str().unwrap_or("?").to_owned();
    let (base, quote) = (asset("baseAsset"), asset("quoteAsset"));
    let (asset_class, name) = match market {
        Market::Spot => (AssetClass::Crypto, format!("{base}/{quote}")),
        Market::UsdM => (
            AssetClass::Future,
            format!("{base}/{quote} {}", asset("contractType").to_lowercase()),
        ),
    };
    Ok(Instrument {
        id: InstrumentId(0),
        symbol: symbol.to_owned(),
        venue: market.venue().to_owned(),
        asset_class,
        currency: quote,
        tick: Price::from_f64(tick),
        lot: Qty::from_f64(lot),
        multiplier: 1,
        name,
    })
}

/// How many klines one request brings.
const PAGE: usize = 1000;

/// `symbol`'s finished `interval` bars from `from` to `to`, from production.
pub fn history(
    market: Market,
    symbol: &str,
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<History, String> {
    let instrument = instrument(market, symbol)?;
    // Under an hour, a month is more bars than a page: whole months come from their files.
    let mut bars = match interval < Interval::H1 {
        true => archived(market, symbol, interval, from, to)?,
        false => Vec::new(),
    };
    let after = bars.last().map_or(from, |bar| bar.ts + interval.nanos());
    bars.extend(klines(market.rest(false), symbol, interval, after, to)?);
    Ok(History { instrument, bars })
}

/// `symbol`'s `interval` bars from `from` to `to` in the months before this one, from
/// data.binance.vision's monthly files: from the month of its first bar, which REST is asked
/// for, up to the first month without a file, for REST to go on from.
fn archived(
    market: Market,
    symbol: &str,
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<Vec<Bar>, String> {
    let name = interval_name(interval);
    let rest = market.rest(false);
    let url = format!(
        "{rest}/klines?symbol={symbol}&interval={name}&startTime={}&limit=1",
        from.max(0) / MS
    );
    let Some(first) = parse_klines(&get(&url)?)?.first().map(|bar| bar.ts) else {
        return Ok(Vec::new());
    };
    let mut bars = Vec::new();
    let mut start = month(first).0;
    while start < month(now()).0.min(to) {
        let (year, month_of_year, _) = civil_from_days(start / DAY);
        let file = format!("{symbol}-{name}-{year}-{month_of_year:02}.zip");
        let url = format!("{}/monthly/klines/{symbol}/{name}/{file}", market.archive());
        let Some(zip) = download(&url)? else { break };
        let month_bars = parse_archive(&unzip(&zip)?, |row| {
            let number = |i: usize| row.get(i)?.parse().ok();
            Some(Bar {
                ts: archive_ts(row.first()?)?,
                open: Price::from_f64(number(1)?),
                high: Price::from_f64(number(2)?),
                low: Price::from_f64(number(3)?),
                close: Price::from_f64(number(4)?),
                volume: Qty::from_f64(number(5)?),
            })
        })?;
        bars.extend((month_bars.into_iter()).filter(|bar| (from..to).contains(&bar.ts)));
        start = month(start).1;
    }
    Ok(bars)
}

/// `symbol`'s trades on the day from `day`, from data.binance.vision's daily file of them,
/// aggregated as its feed sends them; None if it has no file of that day yet.
///
/// ponytail: each is taken as received when it happened, as the archive doesn't say; a replay's
/// latency adds the wait for an order.
pub fn trades(market: Market, symbol: &str, day: Ts) -> Result<Option<Vec<Tick>>, String> {
    let date = fmt_date(day);
    let file = format!("{symbol}-aggTrades-{date}.zip");
    let url = format!("{}/daily/aggTrades/{symbol}/{file}", market.archive());
    let Some(zip) = download(&url)? else {
        return Ok(None);
    };
    let ticks = parse_archive(&unzip(&zip)?, |row| {
        let ts = archive_ts(row.get(5)?)?;
        Some(Tick {
            received: ts,
            ts,
            kind: TRADE,
            price: Price::from_f64(row.get(1)?.parse().ok()?),
            qty: Qty::from_f64(row.get(2)?.parse().ok()?),
            ..Tick::default()
        })
    })?;
    Ok(Some(ticks))
}

/// The rows of a data.binance.vision file, each read by `row` from its fields: all of them,
/// less the header futures' files start with.
fn parse_archive<T>(csv: &[u8], row: impl Fn(&[&str]) -> Option<T>) -> Result<Vec<T>, String> {
    let csv = std::str::from_utf8(csv).map_err(|_| "a Binance file that isn't text")?;
    let mut lines = csv.lines().peekable();
    lines.next_if(|line| !line.starts_with(|c: char| c.is_ascii_digit()));
    (lines.map(|line| row(&line.split(',').collect::<Vec<_>>()).ok_or(line)))
        .collect::<Result<_, _>>()
        .map_err(|line| format!("a Binance file's row that isn't one: {line}"))
}

/// A time in an archive: in milliseconds, or in microseconds, as spot's are since 2025.
fn archive_ts(text: &str) -> Option<Ts> {
    let time: i64 = text.parse().ok()?;
    Some(match time < 100_000_000_000_000 {
        true => time * MS,
        false => time * 1_000,
    })
}

/// When the month `ts` falls in starts, and when the next does.
fn month(ts: Ts) -> (Ts, Ts) {
    let (year, month, _) = civil_from_days(ts.div_euclid(DAY));
    let next = days_from_civil(year + i64::from(month == 12), month % 12 + 1, 1);
    (days_from_civil(year, month, 1) * DAY, next * DAY)
}

/// `symbol`'s finished `interval` bars from `from` to `to` at `rest`, a page of 1000 at a time.
///
/// ponytail: paced to stay inside the futures request weight, so a month of minutes takes
/// under a minute. Whole months before this one come from data.binance.vision instead.
fn klines(
    rest: &str,
    symbol: &str,
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<Vec<Bar>, String> {
    let (step, now) = (interval.nanos(), now());
    let mut bars: Vec<Bar> = Vec::new();
    let mut start = from.max(0);
    while start < to {
        let url = format!(
            "{rest}/klines?symbol={symbol}&interval={}&startTime={}&endTime={}&limit={PAGE}",
            interval_name(interval),
            start / MS,
            to.min(now) / MS,
        );
        let page = parse_klines(&get(&url)?)?;
        let Some(last) = page.last() else { break };
        start = last.ts + step;
        let full = page.len() == PAGE;
        let after = bars.last().map_or(Ts::MIN, |bar| bar.ts);
        bars.extend((page.into_iter()).filter(|bar| bar.ts > after && bar.ts + step <= now));
        if !full {
            break;
        }
        thread::sleep(Duration::from_millis(150));
    }
    Ok(bars)
}

/// Klines as Binance sends them: `[open time, "open", "high", "low", "close", "volume", …]`.
fn parse_klines(json: &Value) -> Result<Vec<Bar>, String> {
    let rows = json.as_array().ok_or("Binance sent no klines")?;
    (rows.iter())
        .map(|row| {
            Some(Bar {
                ts: row[0].as_i64()? * MS,
                open: price(&row[1])?,
                high: price(&row[2])?,
                low: price(&row[3])?,
                close: price(&row[4])?,
                volume: qty(&row[5])?,
            })
        })
        .collect::<Option<_>>()
        .ok_or_else(|| "Binance sent a kline that isn't one".into())
}

// --- Live feed ---

/// The combined-stream URLs with `symbols`' best bid and offer, trades and `interval` bars.
/// Futures split them by kind: quotes on /public, the rest on /market.
fn feed_urls(market: Market, testnet: bool, symbols: &[&str], interval: Interval) -> Vec<String> {
    let names = |kinds: &[&str]| {
        let mut names = Vec::new();
        for symbol in symbols {
            for kind in kinds {
                names.push(format!("{}@{kind}", symbol.to_lowercase()));
            }
        }
        names.join("/")
    };
    let kline = format!("kline_{}", interval_name(interval));
    match (market, testnet) {
        (Market::Spot, false) => vec![format!(
            "wss://stream.binance.com:9443/stream?streams={}",
            names(&["bookTicker", "aggTrade", &kline])
        )],
        (Market::Spot, true) => vec![format!(
            "wss://stream.testnet.binance.vision/stream?streams={}",
            names(&["bookTicker", "aggTrade", &kline])
        )],
        (Market::UsdM, testnet) => {
            let host = match testnet {
                false => "wss://fstream.binance.com",
                true => "wss://fstream.binancefuture.com",
            };
            vec![
                format!("{host}/public/stream?streams={}", names(&["bookTicker"])),
                format!(
                    "{host}/market/stream?streams={}",
                    names(&["aggTrade", &kline])
                ),
            ]
        }
    }
}

/// The event a combined-stream message carries, if it is one of `symbols`'. Spot quotes carry
/// no time, so they get `received`.
fn parse_message(
    text: &str,
    symbols: &[(String, InstrumentId)],
    interval: Interval,
    received: Ts,
) -> Option<Event> {
    let message: Value = serde_json::from_str(text).ok()?;
    let data = &message["data"];
    let symbol = data["s"].as_str()?;
    let id = symbols.iter().find(|(s, _)| s == symbol)?.1;
    if message["stream"].as_str()?.ends_with("@bookTicker") {
        let ts = data["T"].as_i64().map_or(received, |ms| ms * MS);
        let quote = Quote {
            ts,
            bid: price(&data["b"])?,
            bid_qty: qty(&data["B"])?,
            ask: price(&data["a"])?,
            ask_qty: qty(&data["A"])?,
        };
        return Some(Event::Quote { id, quote });
    }
    match data["e"].as_str()? {
        "aggTrade" => Some(Event::Trade {
            id,
            trade: Trade {
                ts: data["T"].as_i64()? * MS,
                price: price(&data["p"])?,
                qty: qty(&data["q"])?,
            },
        }),
        "kline" if data["k"]["x"] == true => {
            let k = &data["k"];
            let bar = Bar {
                ts: k["t"].as_i64()? * MS,
                open: price(&k["o"])?,
                high: price(&k["h"])?,
                low: price(&k["l"])?,
                close: price(&k["c"])?,
                volume: qty(&k["v"])?,
            };
            Some(Event::Bar {
                id,
                ts: bar.ts + interval.nanos(),
                bar,
            })
        }
        _ => None,
    }
}

/// Streams `symbols`' quotes, trades and closed `interval` bars into `events`, from a thread of
/// its own, reconnecting when a connection drops, until `events`' receiver is gone. `symbols`
/// pairs each Binance symbol with the engine's id for it, and `next` gives each the open time
/// of the first bar it wants: those that close before the feed connects, or while it
/// reconnects, come from REST as it connects. With a `record` home, the quotes and trades are
/// also kept there as ticks, under the venue's name, or `binance-testnet`'s.
pub fn feed(
    market: Market,
    testnet: bool,
    symbols: Vec<(String, InstrumentId)>,
    next: Vec<Ts>,
    interval: Interval,
    events: Sender<Event>,
    record: Option<PathBuf>,
) {
    let names: Vec<&str> = symbols.iter().map(|(s, _)| s.as_str()).collect();
    let urls = feed_urls(market, testnet, &names, interval);
    thread::spawn(move || {
        let runtime = match ws::runtime() {
            Ok(runtime) => runtime,
            Err(err) => return note(format!("binance feed: {err}")),
        };
        let venue = tick_venue(market, testnet);
        let recorder = record.map(|home| RefCell::new(Recorder::new(&home, &venue, &symbols)));
        let streams = (urls.iter()).map(|url| {
            let missed = (url.contains("@kline_")).then(|| Missed {
                rest: market.rest(testnet),
                next: next.clone(),
            });
            stream(url, &symbols, interval, &events, recorder.as_ref(), missed)
        });
        runtime.block_on(futures_util::future::join_all(streams));
    });
}

/// The venue a feed's ticks are kept under: testnet prices aren't the market's.
pub fn tick_venue(market: Market, testnet: bool) -> String {
    match testnet {
        true => format!("{}-testnet", market.venue()),
        false => market.venue().to_owned(),
    }
}

/// Where a bar stream fetches the bars it missed, and the open time of each symbol's next one.
struct Missed {
    rest: &'static str,
    next: Vec<Ts>,
}

async fn stream(
    url: &str,
    symbols: &[(String, InstrumentId)],
    interval: Interval,
    events: &Sender<Event>,
    recorder: Option<&RefCell<Recorder>>,
    mut missed: Option<Missed>,
) {
    loop {
        match ws::connect(url).await {
            Ok(mut socket) => {
                // Connected first, so no bar closes unseen between the two.
                if let Some(missed) = &mut missed
                    && !catch_up(missed, symbols, interval, events).await
                {
                    return;
                }
                while let Some(message) = socket.next().await {
                    match message {
                        Ok(Message::Text(text)) => {
                            let received = now();
                            let Some(event) = parse_message(&text, symbols, interval, received)
                            else {
                                continue;
                            };
                            if let (Some(missed), Event::Bar { id, bar, .. }) = (&mut missed, event)
                                && let Some(k) = symbols.iter().position(|(_, s)| *s == id)
                            {
                                missed.next[k] = missed.next[k].max(bar.ts + interval.nanos());
                            }
                            if events.send(event).is_err() {
                                return; // Nobody is listening any more.
                            }
                            if let Some(recorder) = recorder {
                                recorder.borrow_mut().record(&event, received);
                            }
                        }
                        Ok(_) => {} // Pings, which tungstenite answers.
                        Err(err) => {
                            note(format!("binance feed: {err}"));
                            break;
                        }
                    }
                }
            }
            Err(err) => note(format!("binance feed: {err}")),
        }
        note("binance feed: reconnecting".into());
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Sends the bars that closed since each symbol's next one in `missed`, from REST, as the stream
/// only sends bars as they close. Says how many it found, and what it couldn't fetch, which a
/// later bar then skips over. False once nobody listens.
async fn catch_up(
    missed: &mut Missed,
    symbols: &[(String, InstrumentId)],
    interval: Interval,
    events: &Sender<Event>,
) -> bool {
    let (step, to) = (interval.nanos(), now());
    let mut found = Vec::new();
    for (k, (symbol, id)) in symbols.iter().enumerate() {
        let from = missed.next[k];
        if from + step > to {
            continue; // None has closed since.
        }
        let (rest, name) = (missed.rest, symbol.clone());
        // curl blocks, and the other streams run on this thread.
        let fetched = tokio::task::spawn_blocking(move || klines(rest, &name, interval, from, to));
        match fetched
            .await
            .map_err(|err| err.to_string())
            .and_then(|got| got)
        {
            Ok(bars) => found.extend(bars.into_iter().map(|bar| (k, *id, bar))),
            Err(err) => note(format!("binance feed: {symbol}'s missed bars: {err}")),
        }
    }
    let caught = caught_up(found, &mut missed.next, step);
    if !caught.is_empty() {
        note(format!(
            "binance feed: caught up on {} bar(s) from REST",
            caught.len()
        ));
    }
    caught.into_iter().all(|event| events.send(event).is_ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: InstrumentId = InstrumentId(3);

    #[test]
    fn archives_are_read_with_or_without_a_header_in_either_unit_of_time() {
        // Spot's, since 2025, in microseconds; futures', in milliseconds after a header.
        let spot =
            b"1735689600000000,93576.0,94509.42,93489.03,94401.14,755.9901,1735693199999999\n";
        let futures = b"open_time,open,high,low,close,volume\n1704067200000,42314.0,42603.2,42289.6,42503.5,8459.477\n";
        let bar = |row: &[&str]| Some((archive_ts(row.first()?)?, row.get(4)?.to_string()));
        let spot = parse_archive(spot, bar).unwrap();
        assert_eq!(spot, [(1_735_689_600 * 1_000_000_000, "94401.14".into())]);
        let futures = parse_archive(futures, bar).unwrap();
        assert_eq!(futures, [(1_704_067_200 * 1_000_000_000, "42503.5".into())]);
        assert!(
            parse_archive(b"1,2\nnot,a,row\n", bar).is_err(),
            "only a first row is a header"
        );
    }

    #[test]
    fn a_zip_holds_its_file_deflated() {
        let csv = b"1704067200000,42314.0\n".repeat(50);
        let packed = miniz_oxide::deflate::compress_to_vec(&csv, 6);
        let mut zip = b"PK\x03\x04".to_vec();
        zip.extend([20, 0, 0, 0, 8, 0]); // version, flags, deflated
        zip.extend([0; 16]); // time, date, CRC and sizes, which aren't read
        zip.extend([5, 0, 0, 0]); // the name's length, and no extra
        zip.extend(b"a.csv");
        zip.extend(&packed);
        zip.extend(b"PK\x01\x02 and the rest of the zip");
        assert_eq!(unzip(&zip).unwrap(), csv);
        zip[8] = 0; // stored, not deflated
        assert!(unzip(&zip).is_err());
    }

    #[test]
    fn months_run_from_their_first_day_to_the_next_month_s() {
        let day = |y, m, d| days_from_civil(y, m, d) * DAY;
        assert_eq!(
            month(day(2024, 2, 29) + 5),
            (day(2024, 2, 1), day(2024, 3, 1))
        );
        assert_eq!(
            month(day(2023, 12, 31)),
            (day(2023, 12, 1), day(2024, 1, 1))
        );
    }

    fn parse(text: &str) -> Option<Event> {
        parse_message(text, &[("BTCUSDT".into(), ID)], Interval::M1, 42)
    }

    #[test]
    fn quotes_trades_and_closed_bars_become_events() {
        // As Binance sent them, spot quotes without a time and futures ones with it.
        let spot = r#"{"stream":"btcusdt@bookTicker","data":{"u":1,"s":"BTCUSDT","b":"47937.10000000","B":"0.26995000","a":"47937.11000000","A":"4.21146000"}}"#;
        let Some(Event::Quote { id, quote }) = parse(spot) else {
            panic!("not a quote")
        };
        assert_eq!((id, quote.ts), (ID, 42));
        assert_eq!(
            (quote.bid.to_string(), quote.ask_qty.to_string()),
            ("47937.1".into(), "4.21146".into())
        );
        let usdm = r#"{"stream":"btcusdt@bookTicker","data":{"e":"bookTicker","u":1,"s":"BTCUSDT","ps":"BTCUSDT","b":"47915.70","B":"6.994","a":"47915.80","A":"2.975","T":1797189660190,"E":1797189660190,"st":1}}"#;
        assert_eq!(parse(usdm).unwrap().ts(), 1_797_189_660_190 * MS);

        let trade = r#"{"stream":"btcusdt@aggTrade","data":{"e":"aggTrade","E":1797189660472,"a":1,"s":"BTCUSDT","p":"47915.70","q":"1.016","nq":"1.016","f":1,"l":2,"T":1797189660322,"m":true,"st":1}}"#;
        let Some(Event::Trade { trade, .. }) = parse(trade) else {
            panic!("not a trade")
        };
        assert_eq!(
            (trade.ts, trade.qty),
            (1_797_189_660_322 * MS, Qty::from_f64(1.016))
        );

        let kline = |closed: bool| {
            json!({"stream":"btcusdt@kline_1m","data":{"e":"kline","E":1,"s":"BTCUSDT","k":{
                "t":1797189660000_i64,"T":1797189719999_i64,"s":"BTCUSDT","i":"1m","o":"1","c":"2",
                "h":"3","l":"0.5","v":"10","x":closed}}})
            .to_string()
        };
        assert_eq!(parse(&kline(false)), None, "a bar still forming");
        let Some(Event::Bar { ts, bar, .. }) = parse(&kline(true)) else {
            panic!("not a bar")
        };
        assert_eq!(
            (bar.ts, ts),
            (1_797_189_660_000 * MS, 1_797_189_720_000 * MS)
        );
        assert_eq!(bar.low, Price::from_f64(0.5));

        let other = spot.replace("BTCUSDT", "ETHUSDT");
        assert_eq!(parse(&other), None, "a symbol it wasn't asked for");
    }

    #[test]
    fn futures_split_quotes_from_the_rest() {
        let urls = feed_urls(Market::UsdM, true, &["BTCUSDT", "ETHUSDT"], Interval::H1);
        assert_eq!(
            urls,
            [
                "wss://fstream.binancefuture.com/public/stream?streams=btcusdt@bookTicker/ethusdt@bookTicker",
                "wss://fstream.binancefuture.com/market/stream?streams=btcusdt@aggTrade/btcusdt@kline_1h/ethusdt@aggTrade/ethusdt@kline_1h",
            ]
        );
        assert_eq!(
            feed_urls(Market::Spot, false, &["BTCUSDT"], Interval::W1).len(),
            1
        );
    }

    #[test]
    fn exchange_info_gives_tick_lot_and_currency() {
        let info = json!({"symbols":[{"symbol":"BTCUSDT","baseAsset":"BTC","quoteAsset":"USDT",
            "contractType":"PERPETUAL","filters":[
                {"filterType":"PRICE_FILTER","minPrice":"0.10","tickSize":"0.10"},
                {"filterType":"LOT_SIZE","minQty":"0.001","stepSize":"0.001"}]}]});
        let found = parse_instrument(Market::UsdM, &info, "BTCUSDT").unwrap();
        assert_eq!(
            (found.tick, found.lot),
            (Price::from_f64(0.1), Qty::from_f64(0.001))
        );
        assert_eq!(
            (found.currency.as_str(), found.name.as_str()),
            ("USDT", "BTC/USDT perpetual")
        );
        assert_eq!(found.venue, "binance-usdm");
        assert!(parse_instrument(Market::UsdM, &info, "NOPE").is_err());
    }

    #[test]
    fn klines_parse_in_order() {
        let json = json!([[
            1797189540000_i64,
            "47912.60",
            "47914.00",
            "47904.40",
            "47904.40",
            "40.352",
            1797189599999_i64,
            "1",
            "715",
            "1",
            "1",
            "0"
        ]]);
        let bars = parse_klines(&json).unwrap();
        assert_eq!(bars[0].ts, 1_797_189_540_000 * MS);
        assert_eq!(bars[0].volume, Qty::from_f64(40.352));
        assert!(parse_klines(&json!([["x"]])).is_err());
    }
}
