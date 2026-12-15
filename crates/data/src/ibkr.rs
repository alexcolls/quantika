//! Interactive Brokers' US stocks and ETFs: history, and live bars as they close, from a TWS or
//! IB Gateway running where `QUANTIKA_IBKR_ADDRESS` says: 127.0.0.1:4002, the gateway's paper
//! port, unless it says otherwise.
//!
//! Order entry is in quantika-exec. Bars are IB's trades in regular trading hours, and need the
//! account's market data subscriptions. Live ones come from the history too, asked for a moment
//! after each one ends, and again later for any that came late.
//!
//! ponytail: SMART-routed stocks in USD only. A history is one request, which IB refuses for
//! long spans of short bars: page it back if those are wanted. No quotes or trades, so nothing
//! is recorded as ticks and --paper fills at bar prices; streaming IB's ticks would add both.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use ibapi::client::blocking::Client;
use ibapi::contracts::Contract;
use ibapi::market_data::historical::{self, BarSize, BarTimestamp, WhatToShow};
use quantika_core::time::{DAY, HOUR, SECOND, now};
use quantika_core::{AssetClass, Bar, Event, Instrument, InstrumentId, Interval, Price, Qty, Ts};
use time::OffsetDateTime;

use crate::{History, caught_up, next_poll, note};

pub const VENUE: &str = "ibkr";
const ADDRESS_VAR: &str = "QUANTIKA_IBKR_ADDRESS";
const ADDRESS: &str = "127.0.0.1:4002";
/// How long after a bar's end its history is asked for, and asked again. IB refuses a request
/// the same as one less than 15 s before.
const POLLS: [Ts; 2] = [3 * SECOND, 20 * SECOND];

/// Where the TWS or IB Gateway is.
pub fn address() -> String {
    std::env::var(ADDRESS_VAR).unwrap_or_else(|_| ADDRESS.to_owned())
}

/// This process's client id at the gateway, for data or orders: each id takes one connection.
pub fn client_id(orders: bool) -> i32 {
    (std::process::id() % 1_000_000) as i32 * 2 + 1 + i32::from(orders)
}

/// Connects to the gateway as `client_id`.
pub fn connect(client_id: i32) -> Result<Client, String> {
    let address = address();
    Client::connect(&address, client_id).map_err(|err| {
        format!(
            "no TWS or IB Gateway at {address}: {err}. Start one with its API on, or say where \
             with {ADDRESS_VAR}"
        )
    })
}

static CLIENT: OnceLock<Mutex<Option<Arc<Client>>>> = OnceLock::new();

/// The connection this process's data requests share, made the first time one is asked for,
/// and again once ibapi has given up reconnecting it.
fn client() -> Result<Arc<Client>, String> {
    let mut shared =
        (CLIENT.get_or_init(Mutex::default).lock()).unwrap_or_else(PoisonError::into_inner);
    if let Some(client) = shared.as_ref() {
        return Ok(Arc::clone(client));
    }
    let client = Arc::new(connect(client_id(false))?);
    *shared = Some(Arc::clone(&client));
    Ok(client)
}

/// A US stock or ETF, routed by IB's SMART router.
pub fn contract(symbol: &str) -> Contract {
    Contract::stock(symbol).build()
}

/// `symbol` as a US stock or ETF, numbered 0.
pub fn instrument(symbol: &str) -> Instrument {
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

fn bar_size(interval: Interval) -> BarSize {
    match interval {
        Interval::M1 => BarSize::Min,
        Interval::M5 => BarSize::Min5,
        Interval::M15 => BarSize::Min15,
        Interval::M30 => BarSize::Min30,
        Interval::H1 => BarSize::Hour,
        Interval::D1 => BarSize::Day,
        Interval::W1 => BarSize::Week,
    }
}

/// `symbol`'s finished `interval` bars from `from` to `to`.
pub fn history(symbol: &str, interval: Interval, from: Ts, to: Ts) -> Result<History, String> {
    Ok(History {
        instrument: instrument(symbol),
        bars: bars(&*client()?, symbol, interval, from, to)?,
    })
}

fn bars(
    client: &Client,
    symbol: &str,
    interval: Interval,
    from: Ts,
    to: Ts,
) -> Result<Vec<Bar>, String> {
    let (now, step) = (now(), interval.nanos());
    let to = to.min(now);
    // None can have finished, as when asked again soon after the last.
    if to <= from || from + step > now {
        return Ok(Vec::new());
    }
    let at = |ts: Ts| OffsetDateTime::from_unix_timestamp_nanos(ts.into()).ok();
    let (Some(start), Some(end)) = (at(from), at(to)) else {
        return Err("a date out of range".into());
    };
    let fetched = (client.historical_data(&contract(symbol), bar_size(interval)))
        .what_to_show(WhatToShow::Trades)
        .between(start, end)
        .fetch();
    let fetched = match fetched {
        Ok(fetched) => fetched.bars,
        // None in the range, as on a weekend.
        Err(ibapi::Error::Notice(notice))
            if notice.code == 162 && notice.message.contains("no data") =>
        {
            Vec::new()
        }
        Err(err) => {
            if matches!(err, ibapi::Error::Shutdown | ibapi::Error::ConnectionFailed) {
                let shared = CLIENT.get_or_init(Mutex::default);
                *shared.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
            return Err(err.to_string());
        }
    };
    Ok((fetched.iter().filter_map(|bar| parse_bar(bar, interval)))
        .filter(|bar| bar.ts >= from && bar.ts + step <= now)
        .collect())
}

/// A bar as IB gives it, opening at its start: intraday ones are stamped with theirs, but the
/// first hour's opens at 9:30, so it's put at 9:00; daily ones with their date, and weekly ones
/// with their week's last trading day, so they open on its Monday.
fn parse_bar(bar: &historical::Bar, interval: Interval) -> Option<Bar> {
    let ts = match bar.date {
        BarTimestamp::DateTime(at) => {
            let ts = Ts::try_from(at.unix_timestamp_nanos()).ok()?;
            ts - ts.rem_euclid(interval.nanos())
        }
        BarTimestamp::Date(date) => {
            let days = date.midnight().assume_utc().unix_timestamp() / 86_400;
            match interval {
                // 1970-01-01 was a Thursday.
                Interval::W1 => (days - (days + 3).rem_euclid(7)) * DAY,
                _ => days * DAY,
            }
        }
    };
    Some(Bar {
        ts,
        open: Price::from_f64(bar.open),
        high: Price::from_f64(bar.high),
        low: Price::from_f64(bar.low),
        close: Price::from_f64(bar.close),
        volume: Qty::from_f64(bar.volume.unwrap_or(0.0)),
    })
}

/// Sends `symbols`' `interval` bars into `events` as they close, from a thread of its own,
/// until `events`' receiver is gone. `symbols` pairs each with the engine's id for it, and
/// `next` gives each the open time of the first bar it wants.
pub fn feed(
    symbols: Vec<(String, InstrumentId)>,
    next: Vec<Ts>,
    interval: Interval,
    events: Sender<Event>,
) {
    thread::spawn(move || poll_bars(&symbols, next, interval, &events));
}

/// Asks for the bars closed since each symbol's next one, at once, then after each interval
/// ends, or hour for longer ones, until nobody listens.
fn poll_bars(
    symbols: &[(String, InstrumentId)],
    mut next: Vec<Ts>,
    interval: Interval,
    events: &Sender<Event>,
) {
    let (step, period) = (interval.nanos(), interval.nanos().min(HOUR));
    loop {
        let mut found = Vec::new();
        for (k, (symbol, id)) in symbols.iter().enumerate() {
            let fetched =
                client().and_then(|client| bars(&client, symbol, interval, next[k], now()));
            match fetched {
                Ok(bars) => found.extend(bars.into_iter().map(|bar| (k, *id, bar))),
                Err(err) => note(format!("ibkr feed: {symbol}'s bars: {err}")),
            }
        }
        let caught = caught_up(found, &mut next, step);
        if !caught.into_iter().all(|event| events.send(event).is_ok()) {
            return; // Nobody is listening any more.
        }
        let wait = next_poll(now(), period, POLLS) - now();
        thread::sleep(Duration::from_nanos(wait.max(0) as u64));
    }
}

#[cfg(test)]
mod tests {
    use quantika_core::time::parse_date;
    use time::macros::{date, datetime};

    use super::*;

    fn ib_bar(date: BarTimestamp) -> historical::Bar {
        historical::Bar {
            date,
            open: 10.0,
            high: 12.0,
            low: 9.5,
            close: 11.0,
            volume: Some(300.0),
            wap: Some(10.8),
            count: Some(7),
        }
    }

    #[test]
    fn bars_open_at_their_start() {
        let intraday = ib_bar(BarTimestamp::DateTime(datetime!(2026-12-15 14:30 UTC)));
        let bar = parse_bar(&intraday, Interval::M5).unwrap();
        assert_eq!(
            bar.ts,
            parse_date("2026-12-15").unwrap() + 14 * HOUR + 30 * 60 * SECOND
        );
        // The first hour of trading, which opens at 9:30 in New York.
        let hourly = parse_bar(&intraday, Interval::H1).unwrap();
        assert_eq!(hourly.ts, parse_date("2026-12-15").unwrap() + 14 * HOUR);
        assert_eq!(
            (bar.open.to_f64(), bar.close.to_f64(), bar.volume.to_f64()),
            (10.0, 11.0, 300.0)
        );
        let daily = parse_bar(
            &ib_bar(BarTimestamp::Date(date!(2026 - 12 - 15))),
            Interval::D1,
        );
        assert_eq!(daily.unwrap().ts, parse_date("2026-12-15").unwrap());
        // The week of Monday 14 December, dated its Friday.
        let weekly = parse_bar(
            &ib_bar(BarTimestamp::Date(date!(2026 - 12 - 18))),
            Interval::W1,
        );
        assert_eq!(weekly.unwrap().ts, parse_date("2026-12-14").unwrap());
        let monday = parse_bar(
            &ib_bar(BarTimestamp::Date(date!(2026 - 12 - 14))),
            Interval::W1,
        );
        assert_eq!(monday.unwrap().ts, parse_date("2026-12-14").unwrap());
    }

    #[test]
    fn client_ids_differ_for_data_and_orders() {
        assert_eq!(client_id(true), client_id(false) + 1);
        assert!(client_id(false) > 0);
    }
}
