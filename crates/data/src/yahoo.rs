//! Yahoo Finance: bar history for storage, and the last prices for the Markets tab.
//!
//! Requests go through curl, as kalipso's do, so there is no TLS stack to build. They move to
//! reqwest when the live connectors bring tokio.

use std::process::{Command, Stdio};

use quantika_core::time::{DAY, SECOND};
use quantika_core::{AssetClass, Bar, Instrument, InstrumentId, Interval, Price, Qty, Ts};
use serde_json::Value;

use crate::catalog::Watch;

/// The watchlist a new catalog starts with: label, Yahoo's symbol and what it is.
pub const DEFAULTS: [(&str, &str, &str); 19] = [
    ("VIX", "^VIX", "CBOE volatility index"),
    ("SP500", "^GSPC", "S&P 500"),
    ("NASDAQ", "^IXIC", "Nasdaq Composite"),
    ("DAX", "^GDAXI", "DAX"),
    ("STOXX50", "^STOXX50E", "Euro Stoxx 50"),
    ("NIKKEI", "^N225", "Nikkei 225"),
    ("US10Y", "^TNX", "US 10-year Treasury yield"),
    ("DXY", "DX-Y.NYB", "US dollar index"),
    ("GOLD", "GC=F", "Gold futures"),
    ("SILVER", "SI=F", "Silver futures"),
    ("OIL", "CL=F", "WTI crude oil futures"),
    ("BRENT", "BZ=F", "Brent crude oil futures"),
    ("BTC", "BTC-USD", "Bitcoin in US dollars"),
    ("ETH", "ETH-USD", "Ether in US dollars"),
    ("SOL", "SOL-USD", "Solana in US dollars"),
    ("GBP", "GBPUSD=X", "GBP/USD"),
    ("EUR", "EURUSD=X", "EUR/USD"),
    ("AUD", "AUDUSD=X", "AUD/USD"),
    ("JPY", "JPY=X", "USD/JPY"),
];

/// Where instruments from here say they come from.
pub const VENUE: &str = "yahoo";

/// The symbol of the rate that turns `from` into `to`: `EURUSD=X`, dollars per euro.
pub fn fx_symbol(from: &str, to: &str) -> String {
    format!("{from}{to}=X")
}

fn get(url: &str) -> Result<Value, String> {
    // Yahoo answers 429 to curl's own user agent, and now and then 500 to a request that works
    // a second later: curl tries twice more. No -f, so its JSON errors come through.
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
            "Yahoo answered: {}",
            body.chars().take(120).collect::<String>().trim()
        )
    })
}

fn escape(symbol: &str) -> String {
    symbol.replace('^', "%5E").replace('=', "%3D")
}

// --- History ---

/// An instrument as Yahoo describes it, and its finished bars.
#[derive(Debug)]
pub struct History {
    pub instrument: Instrument,
    pub bars: Vec<Bar>,
}

/// How far back Yahoo keeps bars of `interval`, and how much one request may ask for.
fn limits(interval: Interval) -> (Option<Ts>, Ts) {
    match interval {
        Interval::M1 => (Some(29 * DAY), 7 * DAY),
        Interval::M5 | Interval::M15 | Interval::M30 => (Some(59 * DAY), 59 * DAY),
        Interval::H1 => (Some(729 * DAY), 729 * DAY),
        Interval::D1 | Interval::W1 => (None, Ts::MAX),
    }
}

/// `symbol`'s bars of `interval` that opened in `from..to` and have closed by now, split- and
/// dividend-adjusted. `from` is moved up to as far back as Yahoo keeps that interval.
pub fn history(symbol: &str, interval: Interval, from: Ts, to: Ts) -> Result<History, String> {
    let now = quantika_core::time::now();
    let (back, chunk) = limits(interval);
    let from = match back {
        Some(back) => from.max(now - back),
        None => from,
    };
    let to = to.min(now);
    let mut all: Option<History> = None;
    let mut start = from;
    loop {
        let end = start.saturating_add(chunk).min(to);
        let url = format!(
            "https://query1.finance.yahoo.com/v8/finance/chart/{}?period1={}&period2={}&interval={}&includeAdjustedClose=true&events=div%2Csplit",
            escape(symbol),
            start.max(0) / SECOND,
            end.max(0) / SECOND,
            interval.name()
        );
        let part = parse_chart(&get(&url)?, symbol, interval, now)?;
        match &mut all {
            None => all = Some(part),
            Some(all) => all.bars.extend(part.bars),
        }
        if end >= to {
            break;
        }
        start = end;
    }
    let mut history = all.expect("one request at least");
    history.bars.retain(|bar| bar.ts >= from && bar.ts < to);
    dedup(&mut history.bars);
    Ok(history)
}

/// Sorted by time, and of bars at the same time only the last one Yahoo gave.
fn dedup(bars: &mut Vec<Bar>) {
    bars.sort_by_key(|bar| bar.ts); // Stable: the later of two equal stays later.
    let mut kept: Vec<Bar> = Vec::with_capacity(bars.len());
    for bar in bars.drain(..) {
        match kept.last_mut() {
            Some(last) if last.ts == bar.ts => *last = bar,
            _ => kept.push(bar),
        }
    }
    *bars = kept;
}

fn asset_class(kind: &str) -> AssetClass {
    match kind {
        "EQUITY" => AssetClass::Equity,
        "ETF" | "MUTUALFUND" => AssetClass::Etf,
        "INDEX" => AssetClass::Index,
        "FUTURE" => AssetClass::Future,
        "CURRENCY" => AssetClass::Fx,
        "CRYPTOCURRENCY" => AssetClass::Crypto,
        _ => AssetClass::Other,
    }
}

/// The instrument and finished bars in Yahoo's chart answer, at unix time `now` in nanoseconds.
fn parse_chart(json: &Value, symbol: &str, interval: Interval, now: Ts) -> Result<History, String> {
    let result = &json["chart"]["result"][0];
    if !result.is_object() {
        let why = json["chart"]["error"]["description"].as_str();
        return Err(format!(
            "{symbol}: {}",
            why.unwrap_or("Yahoo has no data for it")
        ));
    }
    let meta = &result["meta"];
    let currency = meta["currency"]
        .as_str()
        .ok_or_else(|| format!("{symbol}: Yahoo gives no currency for it"))?;
    // London quotes in pence, Johannesburg in cents and Tel Aviv in agorot.
    let (currency, scale) = match currency {
        "GBp" => ("GBP", 0.01),
        "ZAc" => ("ZAR", 0.01),
        "ILA" => ("ILS", 0.01),
        other => (other, 1.0),
    };
    let hint = meta["priceHint"].as_u64().unwrap_or(2).min(9) as i32;
    let class = asset_class(meta["instrumentType"].as_str().unwrap_or(""));
    let name = (meta["longName"].as_str())
        .or(meta["shortName"].as_str())
        .unwrap_or(symbol);
    let instrument = Instrument {
        id: InstrumentId::default(),
        symbol: symbol.to_owned(),
        venue: VENUE.to_owned(),
        asset_class: class,
        currency: currency.to_owned(),
        tick: Price::from_f64(10f64.powi(-hint) * scale).max(Price(1)),
        lot: match class {
            AssetClass::Crypto => Qty::from_f64(1e-8),
            _ => Qty::from_f64(1.0),
        },
        // ponytail: Yahoo doesn't say a future's contract size, so one unit is one point.
        multiplier: 1,
        name: name.to_owned(),
    };

    fn column(value: &Value) -> &[Value] {
        value.as_array().map_or(&[][..], |values| values)
    }
    let times = column(&result["timestamp"]);
    let quote = &result["indicators"]["quote"][0];
    let (opens, highs, lows, closes, volumes) = (
        column(&quote["open"]),
        column(&quote["high"]),
        column(&quote["low"]),
        column(&quote["close"]),
        column(&quote["volume"]),
    );
    let adjusted = column(&result["indicators"]["adjclose"][0]["adjclose"]);
    let length = interval.nanos();
    let mut bars = Vec::with_capacity(times.len());
    for (i, time) in times.iter().enumerate() {
        let number = |column: &[Value]| column.get(i)?.as_f64().filter(|x| x.is_finite());
        let (Some(time), Some(open), Some(high), Some(low), Some(close)) = (
            time.as_i64(),
            number(opens),
            number(highs),
            number(lows),
            number(closes),
        ) else {
            continue; // A holiday, or a gap in Yahoo's data.
        };
        let ts = time * SECOND;
        if ts + length > now {
            continue; // Still forming.
        }
        // The adjusted close's ratio to the close carries splits and dividends to the bar.
        let factor = match number(adjusted) {
            Some(adjusted) if close != 0.0 => adjusted / close,
            _ => 1.0,
        } * scale;
        let price = |x: f64| Price::from_f64(x * factor);
        let (open, high, low, close) = (price(open), price(high), price(low), price(close));
        bars.push(Bar {
            ts,
            open,
            // Yahoo now and then has a close above the high: the bar is what it says it spans.
            high: high.max(open).max(close).max(low),
            low: low.min(open).min(close).min(high),
            close,
            volume: Qty::from_f64(number(volumes).unwrap_or(0.0)),
        });
    }
    dedup(&mut bars);
    Ok(History { instrument, bars })
}

// --- Quotes, from kalipso's footer ---

const HOUR: u64 = 3600;
const DAY_SECS: u64 = 24 * HOUR;

/// The Markets tab's timeframes: how many seconds back each one's change goes, and Yahoo's range
/// and interval of the prices that reach that far. D1's, with none, is Yahoo's change since the
/// last close.
pub const TIMEFRAMES: [(&str, u64, &str); 11] = [
    ("H1", HOUR, "range=2d&interval=5m"),
    ("H4", 4 * HOUR, "range=2d&interval=5m"),
    ("D1", 0, "range=1d&interval=5m"),
    ("WK", 7 * DAY_SECS, "range=1mo&interval=1d"),
    ("MN", 30 * DAY_SECS, "range=3mo&interval=1d"),
    ("QT", 90 * DAY_SECS, "range=6mo&interval=1d"),
    ("ST", 180 * DAY_SECS, "range=1y&interval=1d"),
    ("YR", 365 * DAY_SECS, "range=2y&interval=1d"),
    ("Y3", 3 * 365 * DAY_SECS, "range=4y&interval=1wk"),
    ("Y5", 5 * 365 * DAY_SECS, "range=6y&interval=1wk"),
    ("Y10", 10 * 365 * DAY_SECS, "range=11y&interval=1wk"),
];
pub const D1: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub label: String,
    pub symbol: String,
    pub name: String,
    /// The last price, as Yahoo shows it with `decimals`.
    pub price: f64,
    pub decimals: usize,
    /// The change over the timeframe, in percent.
    pub change: f64,
    /// Whether its market is in its regular session.
    pub open: bool,
    /// Its prices over the timeframe, as (unix time, price), from the one the change is from to
    /// now's.
    pub chart: Vec<(f64, f64)>,
}

impl Quote {
    /// The price with thousands separators: `48,111.61`.
    pub fn price_text(&self) -> String {
        self.format(self.price)
    }

    /// A price of this one's as Yahoo shows them: with its decimals, and thousands separators.
    pub fn format(&self, price: f64) -> String {
        format_price(price, self.decimals)
    }

    /// The change with an arrow, as a minus is easy to miss in thin fonts: `▲0.15%`.
    /// Under half a hundredth of a percent is flat, with no arrow.
    pub fn change_text(&self) -> String {
        match self.direction() {
            0 => "0.00%".to_owned(),
            1 => format!("▲{:.2}%", self.change),
            _ => format!("▼{:.2}%", -self.change),
        }
    }

    /// 1 for up, -1 for down, 0 for flat.
    pub fn direction(&self) -> i8 {
        if self.change >= 0.005 {
            1
        } else if self.change <= -0.005 {
            -1
        } else {
            0
        }
    }
}

/// `price` with `decimals` and thousands separators: `48,111.61`.
pub fn format_price(price: f64, decimals: usize) -> String {
    let text = format!("{:.*}", decimals, price.abs());
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if price < 0.0 { "-" } else { "" };
    match fraction {
        "" => format!("{sign}{grouped}"),
        _ => format!("{sign}{grouped}.{fraction}"),
    }
}

/// The last prices of `watch` and their change over `timeframe`, an index into [`TIMEFRAMES`].
/// `None` when no request worked.
pub fn quotes(watch: &[Watch], timeframe: usize) -> Option<Vec<Quote>> {
    let now = (quantika_core::time::now() / SECOND) as u64;
    let mut all = Vec::with_capacity(watch.len());
    let mut any = false;
    // Yahoo's spark takes 20 symbols a request.
    for chunk in watch.chunks(20) {
        let symbols: Vec<_> = chunk.iter().map(|w| escape(&w.symbol)).collect();
        let url = format!(
            "https://query1.finance.yahoo.com/v7/finance/spark?{}&symbols={}",
            TIMEFRAMES[timeframe].2,
            symbols.join(",")
        );
        if let Ok(json) = get(&url) {
            any = true;
            all.extend(parse_spark(&json, chunk, now, timeframe));
        }
    }
    any.then_some(all)
}

/// The quotes in Yahoo's answer, in `watch`'s order, open or not at unix time `now`, with their
/// change over the `timeframe`. Those it lacks, or has no number for, are left out, as are those
/// with no price that far back.
fn parse_spark(json: &Value, watch: &[Watch], now: u64, timeframe: usize) -> Vec<Quote> {
    let results = json["spark"]["result"].as_array().map_or(&[][..], |r| r);
    let back = TIMEFRAMES[timeframe].1;
    (watch.iter())
        .filter_map(|watch| {
            let result = results
                .iter()
                .find(|result| result["symbol"] == *watch.symbol)?;
            let response = &result["response"][0];
            let meta = &response["meta"];
            let price = meta["regularMarketPrice"]
                .as_f64()
                .filter(|p| p.is_finite())?;
            let times = response["timestamp"].as_array().map_or(&[][..], |t| t);
            let closes =
                (response["indicators"]["quote"][0]["close"].as_array()).map_or(&[][..], |c| c);
            let bars: Vec<(u64, f64)> = (times.iter().zip(closes))
                .filter_map(|(time, close)| Some((time.as_u64()?, close.as_f64()?)))
                .collect();
            let (change, start) = match back {
                0 => (meta["regularMarketChangePercent"].as_f64(), 0),
                // From the last close at or before then: then to within one bar.
                _ => {
                    let then = now.saturating_sub(back);
                    let start = bars.iter().rposition(|&(time, _)| time <= then)?;
                    (Some((price / bars[start].1 - 1.0) * 100.0), start)
                }
            };
            let change = change.filter(|c| c.is_finite())?;
            let chart = (bars[start..].iter())
                .map(|&(time, close)| (time as f64, close))
                .chain([(now as f64, price)])
                .collect();
            let session = &meta["currentTradingPeriod"]["regular"];
            let open = match (session["start"].as_u64(), session["end"].as_u64()) {
                (Some(start), Some(end)) => (start..end).contains(&now),
                _ => true, // Nothing says it's closed.
            };
            Some(Quote {
                label: watch.label.clone(),
                symbol: watch.symbol.clone(),
                name: watch.name.clone(),
                price,
                decimals: meta["priceHint"].as_u64().unwrap_or(2).min(6) as usize,
                change,
                open,
                chart,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn defaults() -> Vec<Watch> {
        (DEFAULTS.iter())
            .map(|&(label, symbol, name)| Watch {
                symbol: symbol.into(),
                label: label.into(),
                name: name.into(),
            })
            .collect()
    }

    #[test]
    fn quotes_come_in_the_watchlists_order_with_yahoos_decimals_and_sessions() {
        let meta = |price: f64, change: f64, hint: u64| {
            json!([{ "meta": {
                "regularMarketPrice": price,
                "regularMarketChangePercent": change,
                "priceHint": hint,
                "currentTradingPeriod": { "regular": { "start": 100, "end": 200 } },
            }}])
        };
        let json = json!({ "spark": { "result": [
            { "symbol": "EURUSD=X", "response": meta(1.085, -0.4231, 4) },
            { "symbol": "^GSPC", "response": meta(7258.07, 0.014, 2) },
            { "symbol": "BTC-USD", "response": [{ "meta": {} }] },
            { "symbol": "ETH-USD", "response": [{ "meta": { "regularMarketPrice": "1" } }] },
            { "symbol": "NOPE", "response": meta(1.0, 1.0, 2) },
        ]}});
        let watch = defaults();
        let quotes = parse_spark(&json, &watch, 150, D1);
        let got: Vec<_> = (quotes.iter())
            .map(|q| (q.label.as_str(), q.price_text(), q.change_text(), q.open))
            .collect();
        assert_eq!(
            got,
            [
                ("SP500", "7,258.07".into(), "▲0.01%".into(), true),
                ("EUR", "1.0850".into(), "▼0.42%".into(), true),
            ],
            "BTC and ETH have no price, and NOPE isn't watched"
        );
        assert!(
            parse_spark(&json, &watch, 200, D1).iter().all(|q| !q.open),
            "closed"
        );
        for garbage in [
            json!({ "finance": { "error": {} } }),
            json!(null),
            json!({ "spark": { "result": "no" } }),
        ] {
            assert!(parse_spark(&garbage, &watch, 0, D1).is_empty());
        }
    }

    #[test]
    fn changes_over_a_timeframe_start_at_the_last_close_before_it() {
        let json = json!({ "spark": { "result": [{ "symbol": "^GSPC", "response": [{
            "meta": { "regularMarketPrice": 110.0 },
            "timestamp": [0, 1000, 2000, 3000],
            "indicators": { "quote": [{ "close": [90.0, 100.0, null, 105.0] }] },
        }]}]}});
        let week = TIMEFRAMES.iter().position(|t| t.0 == "H1").unwrap();
        let quotes = parse_spark(&json, &defaults(), 1000 + HOUR, week);
        assert_eq!(quotes[0].change_text(), "▲10.00%");
        assert_eq!(
            quotes[0].chart,
            [
                (1000.0, 100.0),
                (3000.0, 105.0),
                ((1000 + HOUR) as f64, 110.0)
            ]
        );
    }

    #[test]
    fn prices_group_thousands() {
        assert_eq!(format_price(48111.61, 2), "48,111.61");
        assert_eq!(format_price(1234567.8, 2), "1,234,567.80");
        assert_eq!(format_price(999.0, 0), "999");
        assert_eq!(format_price(-1234.5, 1), "-1,234.5");
    }

    fn chart(adjclose: Value) -> Value {
        json!({ "chart": { "result": [{
            "meta": { "currency": "USD", "instrumentType": "ETF", "priceHint": 2, "longName": "SPDR" },
            "timestamp": [86400, 2 * 86400, 3 * 86400, 3 * 86400, 4 * 86400],
            "indicators": {
                "quote": [{
                    "open":   [10.0, 11.0, null, 12.0, 13.0],
                    "high":   [10.5, 11.5, 12.0, 12.5, 13.5],
                    "low":    [ 9.5, 10.5, 11.0, 11.5, 12.5],
                    "close":  [10.0, 12.0, 11.0, 12.0, 13.0],
                    "volume": [100, null, 0, 300, 400],
                }],
                "adjclose": [adjclose],
            },
        }], "error": null }})
    }

    #[test]
    fn history_adjusts_and_leaves_out_gaps_duplicates_and_the_forming_bar() {
        let now = 5 * DAY - 1; // The bar of day 4 closes at day 5.
        let json = chart(json!({ "adjclose": [5.0, 6.0, 5.5, 6.0, 6.5] }));
        let history = parse_chart(&json, "SPY", Interval::D1, now).unwrap();
        let i = &history.instrument;
        assert_eq!(
            (i.asset_class, i.currency.as_str(), i.tick, i.name.as_str()),
            (AssetClass::Etf, "USD", Price::from_f64(0.01), "SPDR")
        );
        let got: Vec<_> = (history.bars.iter())
            .map(|b| {
                (
                    b.ts / DAY,
                    b.open.to_f64(),
                    b.high.to_f64(),
                    b.close.to_f64(),
                    b.volume.to_f64(),
                )
            })
            .collect();
        // Half the price, from the adjusted closes. Day 3's bar with no open is left out; the
        // forming day 4 too.
        assert_eq!(
            got,
            [
                (1, 5.0, 5.25, 5.0, 100.0),
                (2, 5.5, 6.0, 6.0, 0.0),
                (3, 6.0, 6.25, 6.0, 300.0)
            ]
        );
        let all = parse_chart(&json, "SPY", Interval::D1, 6 * DAY).unwrap();
        assert_eq!(all.bars.len(), 4, "day 4 has closed");
    }

    #[test]
    fn history_without_adjusted_closes_or_in_pence() {
        let mut json = chart(json!({}));
        json["chart"]["result"][0]["meta"]["currency"] = json!("GBp");
        let history = parse_chart(&json, "VOD.L", Interval::D1, 10 * DAY).unwrap();
        assert_eq!(history.instrument.currency, "GBP");
        assert_eq!(history.instrument.tick, Price::from_f64(0.0001));
        assert_eq!(history.bars[0].close.to_f64(), 0.1, "10 pence");
    }

    #[test]
    fn history_errors_say_why() {
        let json = json!({ "chart": { "result": null, "error": { "description": "No data found, symbol may be delisted" } } });
        let err = parse_chart(&json, "NOPE", Interval::D1, 0).unwrap_err();
        assert_eq!(err, "NOPE: No data found, symbol may be delisted");
        let mut no_currency = chart(json!({}));
        no_currency["chart"]["result"][0]["meta"]["currency"] = Value::Null;
        assert!(parse_chart(&no_currency, "X", Interval::D1, 0).is_err());
    }
}
