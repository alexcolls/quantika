//! The catalog: a SQLite file that says which instruments and bar series there are, and keeps
//! backtest runs and the watchlist. The bars themselves are in [`crate::store`] files.

use std::error::Error;
use std::path::{Path, PathBuf};

use quantika_core::{AssetClass, Bar, Fill, Instrument, InstrumentId, Interval, Price, Qty, Ts};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::store::{self, Series};

pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

/// `$QUANTIKA_HOME`, else `~/.local/share/quantika`.
pub fn default_home() -> PathBuf {
    if let Some(home) = std::env::var_os("QUANTIKA_HOME") {
        return PathBuf::from(home);
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("quantika")
}

const SCHEMA: &str = "
CREATE TABLE instruments (
    id INTEGER PRIMARY KEY,
    symbol TEXT NOT NULL,
    venue TEXT NOT NULL,
    asset_class TEXT NOT NULL,
    currency TEXT NOT NULL,
    tick INTEGER NOT NULL,
    lot INTEGER NOT NULL,
    multiplier INTEGER NOT NULL,
    name TEXT NOT NULL,
    UNIQUE (symbol, venue)
);
CREATE TABLE series (
    instrument_id INTEGER NOT NULL REFERENCES instruments (id),
    interval TEXT NOT NULL,
    first_ts INTEGER NOT NULL,
    last_ts INTEGER NOT NULL,
    count INTEGER NOT NULL,
    source TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (instrument_id, interval)
);
CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    created_at INTEGER NOT NULL,
    strategy TEXT NOT NULL,
    spec TEXT NOT NULL,
    from_ts INTEGER NOT NULL,
    to_ts INTEGER NOT NULL,
    metrics TEXT NOT NULL,
    equity BLOB NOT NULL
);
CREATE TABLE fills (
    run_id INTEGER NOT NULL REFERENCES runs (id) ON DELETE CASCADE,
    ts INTEGER NOT NULL,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    price INTEGER NOT NULL,
    qty INTEGER NOT NULL,
    fee REAL NOT NULL
);
CREATE INDEX fills_run ON fills (run_id);
CREATE TABLE watchlist (
    symbol TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    name TEXT NOT NULL,
    position INTEGER NOT NULL
);
";

/// A bar series the catalog knows of.
#[derive(Clone, Debug, PartialEq)]
pub struct SeriesInfo {
    /// The instrument's catalog id.
    pub id: i64,
    pub instrument: Instrument,
    pub interval: Interval,
    pub first: Ts,
    pub last: Ts,
    pub count: i64,
    pub updated_at: Ts,
}

/// A symbol on the watchlist.
#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub symbol: String,
    /// What the Markets tab calls it: `SP500`.
    pub label: String,
    pub name: String,
}

/// A backtest run to keep.
pub struct NewRun<'a> {
    pub strategy: &'a str,
    /// The command that ran it, to run it again.
    pub spec: &'a str,
    pub from: Ts,
    pub to: Ts,
    /// The report's numbers, in its order.
    pub metrics: &'a [(&'a str, f64)],
    pub equity: &'a [(Ts, f64)],
    /// Fills, with the symbol of each one's instrument.
    pub fills: &'a [(Fill, &'a str)],
}

/// A kept backtest run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunInfo {
    pub id: i64,
    pub created_at: Ts,
    pub strategy: String,
    pub spec: String,
    pub from: Ts,
    pub to: Ts,
    pub metrics: Vec<(String, f64)>,
}

/// A kept fill.
#[derive(Clone, Debug, PartialEq)]
pub struct FillRow {
    pub ts: Ts,
    pub symbol: String,
    pub side: String,
    pub price: Price,
    pub qty: Qty,
    pub fee: f64,
}

pub struct Catalog {
    conn: Connection,
    home: PathBuf,
}

impl Catalog {
    /// The catalog in `home`, made with the default watchlist the first time.
    pub fn open(home: &Path) -> Result<Catalog> {
        std::fs::create_dir_all(home)?;
        let conn = Connection::open(home.join("catalog.db"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == 0 {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(SCHEMA)?;
            for (position, (label, symbol, name)) in crate::yahoo::DEFAULTS.iter().enumerate() {
                tx.execute(
                    "INSERT INTO watchlist VALUES (?1, ?2, ?3, ?4)",
                    params![symbol, label, name, position as i64],
                )?;
            }
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        Ok(Catalog {
            conn,
            home: home.to_owned(),
        })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Adds `instrument`, or updates the one with its symbol and venue. Returns its id.
    pub fn put_instrument(&self, instrument: &Instrument) -> Result<i64> {
        let id = self.conn.query_row(
            "INSERT INTO instruments (symbol, venue, asset_class, currency, tick, lot, multiplier, name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (symbol, venue) DO UPDATE SET asset_class = ?3, currency = ?4, tick = ?5,
                 lot = ?6, multiplier = ?7, name = ?8
             RETURNING id",
            params![
                instrument.symbol,
                instrument.venue,
                instrument.asset_class.name(),
                instrument.currency,
                instrument.tick.0,
                instrument.lot.0,
                instrument.multiplier,
                instrument.name,
            ],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    /// The instrument `symbol` at `venue`, and its id.
    pub fn instrument(&self, symbol: &str, venue: &str) -> Result<Option<(i64, Instrument)>> {
        let found = self
            .conn
            .query_row(
                "SELECT id, symbol, venue, asset_class, currency, tick, lot, multiplier, name
                 FROM instruments WHERE symbol = ?1 AND venue = ?2",
                params![symbol, venue],
                |row| Ok((row.get(0)?, instrument_from(row, 1)?)),
            )
            .optional()?;
        Ok(found)
    }

    /// Every series, by symbol and then interval.
    pub fn series(&self) -> Result<Vec<SeriesInfo>> {
        self.series_where("1", params![])
    }

    /// Instrument `id`'s series of `interval`, if there is one.
    pub fn series_of(&self, id: i64, interval: Interval) -> Result<Option<SeriesInfo>> {
        let found = self.series_where(
            "s.instrument_id = ?1 AND s.interval = ?2",
            params![id, interval.name()],
        )?;
        Ok(found.into_iter().next())
    }

    fn series_where(&self, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<SeriesInfo>> {
        let sql = format!(
            "SELECT i.id, i.symbol, i.venue, i.asset_class, i.currency, i.tick, i.lot, i.multiplier,
                    i.name, s.interval, s.first_ts, s.last_ts, s.count, s.updated_at
             FROM series s JOIN instruments i ON i.id = s.instrument_id
             WHERE {filter} ORDER BY i.symbol, s.interval"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map(args, |row| {
            let interval: String = row.get(9)?;
            Ok((
                row.get(0)?,
                instrument_from(row, 1)?,
                interval,
                row.get(10)?,
                row.get(11)?,
                row.get(12)?,
                row.get(13)?,
            ))
        })?;
        let mut all = Vec::new();
        for row in rows {
            let (id, instrument, interval, first, last, count, updated_at) = row?;
            // An interval this build doesn't know is left out rather than failing the list.
            if let Some(interval) = Interval::parse(&interval) {
                all.push(SeriesInfo {
                    id,
                    instrument,
                    interval,
                    first,
                    last,
                    count,
                    updated_at,
                });
            }
        }
        Ok(all)
    }

    /// Adds `bars` to instrument `id`'s series of `interval`, as [`store::append`] does, or
    /// with `replace` makes them all it holds, as [`store::replace`] does. Notes what the series
    /// holds now, and returns how many bars that is.
    pub fn save_bars(
        &self,
        id: i64,
        interval: Interval,
        bars: &[Bar],
        source: &str,
        replace: bool,
    ) -> Result<u64> {
        let path = store::path(&self.home, interval, id);
        let count = match replace {
            true => store::replace(&path, interval, bars)?,
            false => store::append(&path, interval, bars)?,
        };
        let series = Series::open(&path, interval)?;
        let (Some(first), Some(last)) = (series.bars().first(), series.bars().last()) else {
            return Ok(0);
        };
        self.conn.execute(
            "INSERT INTO series VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (instrument_id, interval) DO UPDATE SET first_ts = ?3, last_ts = ?4,
                 count = ?5, source = ?6, updated_at = ?7",
            params![
                id,
                interval.name(),
                first.ts,
                last.ts,
                count as i64,
                source,
                quantika_core::time::now()
            ],
        )?;
        Ok(count)
    }

    /// Instrument `id`'s bars of `interval`, mapped into memory.
    pub fn open_series(&self, id: i64, interval: Interval) -> Result<Series> {
        Ok(Series::open(
            &store::path(&self.home, interval, id),
            interval,
        )?)
    }

    /// Keeps a backtest run. Returns its id.
    pub fn save_run(&self, run: &NewRun) -> Result<i64> {
        let metrics = Value::Array(
            (run.metrics.iter())
                .map(|(name, value)| serde_json::json!([name, value]))
                .collect(),
        );
        let mut equity = Vec::with_capacity(run.equity.len() * 16);
        for (ts, value) in run.equity {
            equity.extend_from_slice(&ts.to_le_bytes());
            equity.extend_from_slice(&value.to_le_bytes());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO runs (created_at, strategy, spec, from_ts, to_ts, metrics, equity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                quantika_core::time::now(),
                run.strategy,
                run.spec,
                run.from,
                run.to,
                metrics.to_string(),
                equity
            ],
        )?;
        let id = tx.last_insert_rowid();
        {
            let mut insert = tx.prepare("INSERT INTO fills VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for (fill, symbol) in run.fills {
                insert.execute(params![
                    id,
                    fill.ts,
                    symbol,
                    fill.side.name(),
                    fill.price.0,
                    fill.qty.0,
                    fill.fee.to_f64()
                ])?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    /// Kept runs, newest first.
    pub fn runs(&self) -> Result<Vec<RunInfo>> {
        let mut statement = self.conn.prepare(
            "SELECT id, created_at, strategy, spec, from_ts, to_ts, metrics FROM runs ORDER BY id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            let metrics: String = row.get(6)?;
            Ok(RunInfo {
                id: row.get(0)?,
                created_at: row.get(1)?,
                strategy: row.get(2)?,
                spec: row.get(3)?,
                from: row.get(4)?,
                to: row.get(5)?,
                metrics: parse_metrics(&metrics),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Run `id`'s equity curve.
    pub fn run_equity(&self, id: i64) -> Result<Vec<(Ts, f64)>> {
        let blob: Vec<u8> =
            self.conn
                .query_row("SELECT equity FROM runs WHERE id = ?1", [id], |row| {
                    row.get(0)
                })?;
        Ok(blob
            .as_chunks::<16>()
            .0
            .iter()
            .map(|point| {
                let (ts, value) = point.split_at(8);
                let ts = i64::from_le_bytes(ts.try_into().expect("8 of 16 bytes"));
                let value = f64::from_le_bytes(value.try_into().expect("8 of 16 bytes"));
                (ts, value)
            })
            .collect())
    }

    /// Run `id`'s fills, in time order.
    pub fn run_fills(&self, id: i64) -> Result<Vec<FillRow>> {
        let mut statement = self.conn.prepare(
            "SELECT ts, symbol, side, price, qty, fee FROM fills WHERE run_id = ?1 ORDER BY rowid",
        )?;
        let rows = statement.query_map([id], |row| {
            Ok(FillRow {
                ts: row.get(0)?,
                symbol: row.get(1)?,
                side: row.get(2)?,
                price: Price(row.get(3)?),
                qty: Qty(row.get(4)?),
                fee: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn delete_run(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM runs WHERE id = ?1", [id])?;
        Ok(())
    }

    /// The watchlist, in its order.
    pub fn watchlist(&self) -> Result<Vec<Watch>> {
        let mut statement = self
            .conn
            .prepare("SELECT symbol, label, name FROM watchlist ORDER BY position")?;
        let rows = statement.query_map([], |row| {
            Ok(Watch {
                symbol: row.get(0)?,
                label: row.get(1)?,
                name: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Puts `watch` at the end of the watchlist, or renames it if it is on it already.
    pub fn add_watch(&self, watch: &Watch) -> Result<()> {
        self.conn.execute(
            "INSERT INTO watchlist VALUES (?1, ?2, ?3, (SELECT COALESCE(MAX(position), -1) + 1 FROM watchlist))
             ON CONFLICT (symbol) DO UPDATE SET label = ?2, name = ?3",
            params![watch.symbol, watch.label, watch.name],
        )?;
        Ok(())
    }

    pub fn remove_watch(&self, symbol: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM watchlist WHERE symbol = ?1", [symbol])?;
        Ok(())
    }
}

fn instrument_from(row: &rusqlite::Row, at: usize) -> rusqlite::Result<Instrument> {
    let class: String = row.get(at + 2)?;
    Ok(Instrument {
        id: InstrumentId::default(),
        symbol: row.get(at)?,
        venue: row.get(at + 1)?,
        asset_class: AssetClass::parse(&class),
        currency: row.get(at + 3)?,
        tick: Price(row.get(at + 4)?),
        lot: Qty(row.get(at + 5)?),
        multiplier: row.get(at + 6)?,
        name: row.get(at + 7)?,
    })
}

/// `[["sharpe", 1.2], …]`, as [`Catalog::save_run`] writes them.
fn parse_metrics(json: &str) -> Vec<(String, f64)> {
    let parsed: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    (parsed.as_array().map_or(&[][..], |all| all))
        .iter()
        .filter_map(|pair| Some((pair[0].as_str()?.to_owned(), pair[1].as_f64()?)))
        .collect()
}

#[cfg(test)]
mod tests {
    use quantika_core::{Money, OrderId, Side};

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("quantika-catalog-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn spy() -> Instrument {
        Instrument {
            id: InstrumentId::default(),
            symbol: "SPY".into(),
            venue: "yahoo".into(),
            asset_class: AssetClass::Etf,
            currency: "USD".into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: "SPDR S&P 500".into(),
        }
    }

    #[test]
    fn instruments_and_series_round_trip() {
        let home = temp("series");
        let catalog = Catalog::open(&home).unwrap();
        let id = catalog.put_instrument(&spy()).unwrap();
        let mut renamed = spy();
        renamed.name = "SPDR S&P 500 ETF Trust".into();
        assert_eq!(
            catalog.put_instrument(&renamed).unwrap(),
            id,
            "same symbol, same id"
        );
        assert_eq!(
            catalog.instrument("SPY", "yahoo").unwrap(),
            Some((id, renamed.clone()))
        );
        assert_eq!(catalog.instrument("SPY", "binance").unwrap(), None);

        let bars: Vec<Bar> = (1..=3)
            .map(|ts| Bar {
                ts,
                ..Bar::default()
            })
            .collect();
        assert_eq!(
            catalog
                .save_bars(id, Interval::D1, &bars, "yahoo", false)
                .unwrap(),
            3
        );
        let all = catalog.series().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].first, all[0].last, all[0].count), (1, 3, 3));
        assert_eq!(all[0].instrument, renamed);
        assert_eq!(catalog.series_of(id, Interval::H1).unwrap(), None);
        assert_eq!(
            catalog.open_series(id, Interval::D1).unwrap().bars(),
            &bars[..]
        );
    }

    #[test]
    fn runs_keep_their_metrics_equity_and_fills() {
        let catalog = Catalog::open(&temp("runs")).unwrap();
        let fill = Fill {
            order: OrderId(1),
            inst: InstrumentId(0),
            ts: 5,
            side: Side::Buy,
            price: Price::from_f64(10.5),
            qty: Qty::from_f64(3.0),
            fee: Money::from_f64(0.25),
        };
        let id = catalog
            .save_run(&NewRun {
                strategy: "buy_hold",
                spec: "buy_hold --symbols SPY",
                from: 1,
                to: 9,
                metrics: &[("total_return", 0.5), ("sharpe", 1.25)],
                equity: &[(1, 100.0), (9, 150.0)],
                fills: &[(fill, "SPY")],
            })
            .unwrap();
        let runs = catalog.runs().unwrap();
        assert_eq!(runs[0].id, id);
        assert_eq!(
            runs[0].metrics,
            [("total_return".into(), 0.5), ("sharpe".into(), 1.25)]
        );
        assert_eq!(catalog.run_equity(id).unwrap(), [(1, 100.0), (9, 150.0)]);
        let fills = catalog.run_fills(id).unwrap();
        assert_eq!(
            (fills[0].symbol.as_str(), fills[0].price, fills[0].fee),
            ("SPY", fill.price, 0.25)
        );
        catalog.delete_run(id).unwrap();
        assert!(catalog.runs().unwrap().is_empty());
        assert!(
            catalog.run_fills(id).unwrap().is_empty(),
            "fills go with their run"
        );
    }

    #[test]
    fn the_watchlist_starts_with_the_defaults() {
        let home = temp("watch");
        let catalog = Catalog::open(&home).unwrap();
        let first = catalog.watchlist().unwrap();
        assert_eq!(first.len(), crate::yahoo::DEFAULTS.len());
        catalog.remove_watch(&first[0].symbol).unwrap();
        let aapl = Watch {
            symbol: "AAPL".into(),
            label: "AAPL".into(),
            name: "Apple".into(),
        };
        catalog.add_watch(&aapl).unwrap();
        drop(catalog);
        let again = Catalog::open(&home).unwrap().watchlist().unwrap();
        assert_eq!(again.len(), first.len(), "not seeded twice");
        assert_eq!(again.last(), Some(&aapl));
    }
}
