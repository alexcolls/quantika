//! What the commands do, for the command line and the TUI alike.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use quantika_core::time::{DAY, MINUTE, civil_from_days, days_from_civil};
use quantika_core::time::{fmt_date, fmt_ts, now, parse_date};
use quantika_core::{AssetClass, Bar, Event, Instrument, InstrumentId, Interval, Price, Qty, Ts};
use quantika_data::binance::{self, Market};
use quantika_data::oanda::{self, Env};
use quantika_data::ticks::{self, Ticks};
use quantika_data::{Catalog, History, NewRun, Series, yahoo};
use quantika_data::{alpaca, hyperliquid, ibkr};
use quantika_engine::{Config, Ctx, Fees, Limits, Live, Replay, Report, Setup, Venue, stats};
use quantika_exec::alpaca::Alpaca;
use quantika_exec::binance::{Binance, Keys};
use quantika_exec::hyperliquid::Hyperliquid;
use quantika_exec::ibkr::Ibkr;
use quantika_exec::oanda::Oanda;
use quantika_strategies::Entry;
use rayon::prelude::*;
use serde_json::json;

use crate::project::Info;

fn text<E: ToString>(err: E) -> String {
    err.to_string()
}

/// The venue and the symbol `text` names: `binance:BTCUSDT`, `binance-usdm:BTCUSDT` for
/// Binance's futures, `hyperliquid:BTC` for Hyperliquid's, `alpaca:SPY` or `ibkr:SPY` for a US
/// stock at Alpaca or Interactive Brokers, `oanda:EUR_USD` for OANDA's, or plain `SPY` for
/// Yahoo.
pub fn split_symbol(text: &str) -> Result<(&str, &str), String> {
    let mut venues: Vec<_> = Market::ALL.iter().map(|m| m.venue()).collect();
    venues.extend([hyperliquid::VENUE, alpaca::VENUE, oanda::VENUE, ibkr::VENUE]);
    match text.split_once(':') {
        None => Ok((yahoo::VENUE, text)),
        Some((venue, symbol)) if venues.contains(&venue) => Ok((venue, symbol)),
        Some((venue, _)) => Err(format!(
            "no venue {venue}: there are {} and Yahoo's, unprefixed",
            venues.join(", ")
        )),
    }
}

/// How `instrument` is named on the command line: [`split_symbol`]'s other way.
pub fn label(instrument: &Instrument) -> String {
    match instrument.venue.as_str() {
        yahoo::VENUE => instrument.symbol.clone(),
        venue => format!("{venue}:{}", instrument.symbol),
    }
}

/// `given`'s `interval` bars that opened in `from..to`, from Yahoo, Binance, Hyperliquid,
/// Alpaca, OANDA or Interactive Brokers by its venue.
pub fn history(given: &str, interval: Interval, from: Ts, to: Ts) -> Result<History, String> {
    let (venue, symbol) = split_symbol(given)?;
    match Market::from_venue(venue) {
        Some(market) => binance::history(market, symbol, interval, from, to),
        None if venue == hyperliquid::VENUE => hyperliquid::history(symbol, interval, from, to),
        None if venue == alpaca::VENUE => alpaca::history(symbol, interval, from, to),
        None if venue == oanda::VENUE => oanda::history(symbol, interval, from, to),
        None if venue == ibkr::VENUE => ibkr::history(symbol, interval, from, to),
        None => yahoo::history(symbol, interval, from, to),
    }
}

/// Brings `given`'s `interval` bars into the catalog, from Yahoo or a venue. Yahoo's
/// daily and weekly series are fetched whole, from `from` or the start, and replace what was
/// there, as a dividend adjusts all the bars before it. Other series are added to from where they
/// end, or from `from`: the venues' intraday ones from 30 days back the first time. Returns what
/// it did.
pub fn fetch(
    catalog: &Catalog,
    given: &str,
    interval: Interval,
    from: Option<Ts>,
) -> Result<String, String> {
    let (venue, symbol) = split_symbol(given)?;
    let yahoo = venue == yahoo::VENUE;
    let whole = yahoo && matches!(interval, Interval::D1 | Interval::W1);
    let known = catalog.instrument(symbol, venue).map_err(text)?;
    let last = match &known {
        Some((id, _)) if !whole => catalog
            .series_of(*id, interval)
            .map_err(text)?
            .map(|s| s.last),
        _ => None,
    };
    let first = match !yahoo && interval < Interval::D1 {
        true => now() - 30 * DAY,
        false => 0,
    };
    let history = history(given, interval, from.or(last).unwrap_or(first), now())?;
    let id = catalog.put_instrument(&history.instrument).map_err(text)?;
    if history.bars.is_empty() {
        return Ok(format!("{given} {}: no new bars", interval.name()));
    }
    let count = catalog
        .save_bars(id, interval, &history.bars, venue, whole)
        .map_err(text)?;
    let series = catalog
        .series_of(id, interval)
        .map_err(text)?
        .ok_or("series not saved")?;
    Ok(format!(
        "{given} {}: {} bars fetched, {count} kept, {} to {}",
        interval.name(),
        history.bars.len(),
        fmt_date(series.first),
        fmt_date(series.last)
    ))
}

/// Brings `given`'s trades from `from` to `to`, a day at a time, into its recorded ticks, from
/// Binance's archives, for replays: days already there are kept. Returns what it did.
pub fn fetch_ticks(catalog: &Catalog, given: &str, from: Ts, to: Ts) -> Result<String, String> {
    let (venue, symbol) = split_symbol(given)?;
    let Some(market) = Market::from_venue(venue) else {
        return Err(format!("{given}: only Binance's archives have ticks"));
    };
    let (mut saved, mut trades, mut kept, mut missing) = (0, 0, 0, 0);
    let mut day = from - from.rem_euclid(DAY);
    while day < to {
        if ticks::path(catalog.home(), venue, symbol, day).exists() {
            kept += 1;
        } else if let Some(day_trades) = binance::trades(market, symbol, day)? {
            ticks::save_day(catalog.home(), venue, symbol, day, &day_trades).map_err(text)?;
            (saved, trades) = (saved + 1, trades + day_trades.len());
        } else {
            missing += 1;
        }
        day += DAY;
    }
    Ok(format!(
        "{given} ticks: {saved} days fetched, {trades} trades; {kept} days kept, {missing} not archived"
    ))
}

/// A backtest, as `NAME --symbols A,B [options] [param=value…]` gives it.
#[derive(Debug, PartialEq)]
pub struct Spec {
    pub strategy: String,
    pub symbols: Vec<String>,
    pub interval: Interval,
    pub from: Option<Ts>,
    pub to: Option<Ts>,
    pub config: Config,
    pub params: Vec<(String, f64)>,
}

pub const BACKTEST_USAGE: &str =
    "backtest NAME --symbols A,B [--interval 1d] [--from YYYY-MM-DD] [--to YYYY-MM-DD]
         [--cash 100000] [--base CCY] [--fee-bps 0] [--fee-unit 0] [--fee-min 0]
         [--slippage TICKS] [--leverage 1] [--short] [--fractional] [param=value…]
         [--budget N]                trades with at most N of the equity: orders are sized on
                                     it, and held within --leverage times it
         [--max-drawdown N]          closes the positions and stops trading once equity is N
                                     below its best
         [--ticks [--latency-ms 0]]  replays recorded ticks, filling orders on them, over the
                                     days recorded unless --from and --to say otherwise";

pub fn parse_spec(words: &[String]) -> Result<Spec, String> {
    let mut words = words.iter();
    let strategy = words.next().ok_or("which strategy?")?.clone();
    let mut spec = Spec {
        strategy,
        symbols: Vec::new(),
        interval: Interval::D1,
        from: None,
        to: None,
        config: Config {
            base: String::new(), // The symbols' currency, if they share one.
            ..Config::default()
        },
        params: Vec::new(),
    };
    let mut fees = Fees::default();
    let mut limits = Limits::default();
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or_else(|| format!("{word} needs a value"));
        let number = |text: &String| {
            text.parse::<f64>()
                .map_err(|_| format!("{word}: {text} isn't a number"))
        };
        let positive = |text: &String| match number(text)? {
            n if n > 0.0 => Ok(n),
            _ => Err(format!("{word} must be more than 0")),
        };
        let date = |text: &String| {
            parse_date(text).ok_or_else(|| format!("{word}: {text} isn't a YYYY-MM-DD date"))
        };
        match word.as_str() {
            "--symbols" => {
                let list = value()?;
                spec.symbols = list
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "--interval" => {
                let name = value()?;
                spec.interval = Interval::parse(name)
                    .ok_or_else(|| format!("no interval {name}: {}", intervals()))?;
            }
            "--from" => spec.from = Some(date(value()?)?),
            "--to" => spec.to = Some(date(value()?)?),
            "--cash" => spec.config.cash = number(value()?)?,
            "--base" => spec.config.base = value()?.to_uppercase(),
            "--fee-bps" => fees.bps = number(value()?)?,
            "--fee-unit" => fees.per_unit = number(value()?)?,
            "--fee-min" => fees.min = number(value()?)?,
            "--slippage" => spec.config.slippage_ticks = number(value()?)? as i64,
            "--leverage" => limits.max_leverage = number(value()?)?,
            "--short" => limits.allow_short = true,
            "--budget" => limits.budget = positive(value()?)?,
            "--max-drawdown" => limits.max_drawdown = positive(value()?)?,
            "--fractional" => spec.config.fractional = true,
            "--ticks" => drop(spec.config.tick_latency.get_or_insert(0)),
            "--latency-ms" => {
                spec.config.tick_latency = Some((number(value()?)? * 1e6) as Ts);
            }
            param => {
                let (name, value) = param.split_once('=').ok_or_else(|| {
                    format!("{param}? options start with -- and parameters are name=value")
                })?;
                spec.params.push((
                    name.to_owned(),
                    value
                        .parse()
                        .map_err(|_| format!("{param}: {value} isn't a number"))?,
                ));
            }
        }
    }
    if spec.symbols.is_empty() {
        return Err("which symbols? --symbols A,B".into());
    }
    spec.config.fees = fees;
    spec.config.limits = limits;
    Ok(spec)
}

fn intervals() -> String {
    Interval::ALL.map(|i| i.name()).join(", ")
}

/// A finished backtest.
pub struct Ran {
    pub id: i64,
    pub report: Report,
    pub elapsed: Duration,
    /// What it did on the way, like fetching an FX rate.
    pub notes: Vec<String>,
}

/// The project's own strategies, in the program they're built into.
static PROJECT: OnceLock<&'static [(&'static str, Entry)]> = OnceLock::new();

/// Takes the project's `strategies`, by file name, in with Quantika's.
pub fn register(strategies: &'static [(&'static str, Entry)]) -> Result<(), String> {
    for (file, entry) in strategies {
        if entry.name != *file {
            return Err(format!(
                "strategies/{file}.rs: its ENTRY is called {}, not {file} like the file",
                entry.name
            ));
        }
    }
    let _ = PROJECT.set(strategies);
    Ok(())
}

/// Quantika's strategies, then the project's.
fn all() -> impl Iterator<Item = &'static Entry> {
    let project = PROJECT.get().copied().unwrap_or_default();
    (quantika_strategies::ALL.iter()).chain(project.iter().map(|(_, entry)| entry))
}

fn strategy(name: &str) -> Result<&'static Entry, String> {
    all().find(|entry| entry.name == name).ok_or_else(|| {
        let names: Vec<_> = all().map(|e| e.name).collect();
        format!(
            "no strategy {name}: there are {}, and a project's own, in strategies/ of the folder \
             this runs in",
            names.join(", ")
        )
    })
}

/// The catalog's instruments `symbols` name, with their `interval` series.
pub fn instruments(
    catalog: &Catalog,
    symbols: &[String],
    interval: Interval,
) -> Result<Vec<(i64, Instrument)>, String> {
    let mut found = Vec::new();
    for given in symbols {
        let (venue, symbol) = split_symbol(given)?;
        let known = catalog.instrument(symbol, venue).map_err(text)?;
        let have = match &known {
            Some((id, _)) => catalog.series_of(*id, interval).map_err(text)?.is_some(),
            None => false,
        };
        match known {
            Some(pair) if have => found.push(pair),
            _ => {
                return Err(format!(
                    "no {} bars of {given}: quantika-cli fetch {given} --interval {}",
                    interval.name(),
                    interval.name()
                ));
            }
        }
    }
    Ok(found)
}

/// The currency `found` share, or US dollars.
fn common_currency(found: &[(i64, Instrument)]) -> String {
    match found.split_first() {
        Some(((_, first), rest)) if rest.iter().all(|(_, i)| i.currency == first.currency) => {
            first.currency.clone()
        }
        _ => "USD".into(),
    }
}

/// The catalog's instruments `spec`'s symbols name, then the rates of their other currencies
/// to its base, which they set if it has none, with the rates' numbers. Rates the catalog
/// lacks are fetched, which `notes` says.
#[allow(clippy::type_complexity)]
fn priced(
    catalog: &Catalog,
    spec: &mut Spec,
    notes: &mut Vec<String>,
) -> Result<(Vec<(i64, Instrument)>, Vec<(String, InstrumentId)>), String> {
    let interval = spec.interval;
    let mut found = instruments(catalog, &spec.symbols, interval)?;
    if spec.config.base.is_empty() {
        spec.config.base = common_currency(&found);
    }
    // Each other currency's rate to the base, fetched if need be.
    let mut fx = Vec::new();
    let mut currencies: Vec<String> = found.iter().map(|(_, i)| i.currency.clone()).collect();
    currencies.dedup();
    for currency in currencies {
        if currency == spec.config.base || fx.iter().any(|(c, _)| *c == currency) {
            continue;
        }
        let symbol = yahoo::fx_symbol(&currency, &spec.config.base);
        let mut pair = catalog.instrument(&symbol, yahoo::VENUE).map_err(text)?;
        let have = match &pair {
            Some((id, _)) => catalog.series_of(*id, interval).map_err(text)?.is_some(),
            None => false,
        };
        if !have {
            notes.push(fetch(catalog, &symbol, interval, None)?);
            pair = catalog.instrument(&symbol, yahoo::VENUE).map_err(text)?;
        }
        let pair =
            pair.ok_or_else(|| format!("no {symbol} to value {currency} in {}", spec.config.base))?;
        fx.push((currency, InstrumentId(found.len() as u32)));
        found.push(pair);
    }
    Ok((found, fx))
}

/// `found`'s instruments, numbered as they come.
fn numbered(found: Vec<(i64, Instrument)>) -> Vec<Instrument> {
    (found.into_iter().enumerate())
        .map(|(i, (_, instrument))| Instrument {
            id: InstrumentId(i as u32),
            ..instrument
        })
        .collect()
}

/// Runs the backtest `words` describe over the catalog's bars, and keeps it.
pub fn backtest(catalog: &Catalog, words: &[String]) -> Result<Ran, String> {
    let mut spec = parse_spec(words)?;
    let entry = strategy(&spec.strategy)?;
    let interval = spec.interval;
    let mut notes = Vec::new();
    let traded = spec.symbols.len();
    let (found, fx) = priced(catalog, &mut spec, &mut notes)?;

    // A replay of ticks spans the days recorded, unless told otherwise, and the bars before it
    // warm the strategy up.
    let ticked = spec.config.tick_latency.is_some();
    let mut recorded = Vec::new();
    if ticked {
        for (i, (_, instrument)) in found.iter().enumerate().take(traded) {
            let home = catalog.home();
            for day in ticks::days(home, &instrument.venue, &instrument.symbol).map_err(text)? {
                recorded.push((InstrumentId(i as u32), Ticks::open(&day).map_err(text)?));
            }
        }
    }
    let span = (recorded.iter())
        .filter_map(|(_, day)| Some((day.ticks().first()?.received, day.ticks().last()?.received)))
        .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)));
    let (from, to) = match (ticked, span) {
        (false, _) => (spec.from.unwrap_or(Ts::MIN), spec.to.unwrap_or(Ts::MAX)),
        (true, Some((first, last))) => (spec.from.unwrap_or(first), spec.to.unwrap_or(last + 1)),
        (true, None) => {
            let symbols = spec.symbols.join(", ");
            return Err(format!(
                "no recorded ticks of {symbols}: live runs record them"
            ));
        }
    };
    if ticked {
        // The bars that closed while the ticks were recorded, as live runs don't keep theirs.
        for (id, instrument) in found.iter().take(traded) {
            let last = catalog
                .series_of(*id, interval)
                .map_err(text)?
                .map(|s| s.last);
            if last.is_none_or(|last| last + 2 * interval.nanos() <= to) {
                notes.push(fetch(catalog, &label(instrument), interval, None)?);
            }
        }
    }
    let maps: Vec<Series> = (found.iter())
        .map(|(id, _)| catalog.open_series(*id, interval).map_err(text))
        .collect::<Result<_, _>>()?;
    let series: Vec<&[Bar]> = (maps.iter())
        .map(|map| {
            let bars = map.bars();
            let start = match ticked {
                true => 0,
                false => bars.partition_point(|bar| bar.ts < from),
            };
            let end = bars.partition_point(|bar| bar.ts < to);
            &bars[start..end.max(start)]
        })
        .collect();
    let setup = Setup {
        traded: (0..traded as u32).map(InstrumentId).collect(),
        instruments: numbered(found),
        series,
        interval,
        fx,
        config: spec.config,
    };
    let started = Instant::now();
    let report = match ticked {
        false => entry.backtest(&setup, &spec.params)?,
        true => {
            let streams = (recorded.iter())
                .map(|(id, day)| {
                    let ticks = day.ticks();
                    let start = ticks.partition_point(|tick| tick.received < from);
                    let end = ticks.partition_point(|tick| tick.received < to);
                    let events = ticks::events(&ticks[start..end.max(start)], *id);
                    Box::new(events) as Box<dyn Iterator<Item = Event>>
                })
                .collect();
            entry.replay(&setup, &spec.params, from, streams)?
        }
    };
    let elapsed = started.elapsed();
    let name = match ticked {
        true => format!("{} ticks", entry.name),
        false => entry.name.to_owned(),
    };
    let id =
        keep(catalog, &name, &words.join(" "), &report, &setup)?.ok_or("no bars in that range")?;
    Ok(Ran {
        id,
        report,
        elapsed,
        notes,
    })
}

pub const SWEEP_USAGE: &str =
    "sweep NAME --symbols A,B [backtest's options…] param=5,10,20 param=50..200:50 …
         [--by sharpe] [--top 20]
         Backtests every combination of the parameters' values over the same bars, on every
         core, and lists the best by --by, any metric backtest gives. Bars only, not --ticks,
         and the runs aren't kept: the best's backtest line keeps one.";

/// The most combinations one sweep runs.
const MOST_COMBINATIONS: usize = 100_000;

/// Backtests the strategy `words` describe with every combination of their parameters' values,
/// in parallel over the same bars, and lists the best.
pub fn sweep(catalog: &Catalog, words: &[String]) -> Result<String, String> {
    let (words, axes, by, top) = sweep_words(words)?;
    let mut spec = parse_spec(&words)?;
    if spec.config.tick_latency.is_some() {
        return Err("sweep replays bars, not --ticks".into());
    }
    let entry = strategy(&spec.strategy)?;
    let combinations = combinations(&axes);
    if combinations.len() > MOST_COMBINATIONS {
        return Err(format!(
            "{} combinations: at most {MOST_COMBINATIONS}",
            combinations.len()
        ));
    }
    let mut notes = Vec::new();
    let traded = spec.symbols.len();
    let (found, fx) = priced(catalog, &mut spec, &mut notes)?;
    let maps = series_of(catalog, &found, spec.interval)?;
    let (from, to) = (spec.from.unwrap_or(Ts::MIN), spec.to.unwrap_or(Ts::MAX));
    let setup = Setup {
        traded: (0..traded as u32).map(InstrumentId).collect(),
        instruments: numbered(found),
        series: maps
            .iter()
            .map(|map| between(map.bars(), from, to))
            .collect(),
        interval: spec.interval,
        fx,
        config: spec.config,
    };
    let started = Instant::now();
    let (rows, refused) = ranked(&combinations, &by, |params| entry.backtest(&setup, params))?;
    let elapsed = started.elapsed();

    let mut out = String::new();
    for note in &notes {
        out += &format!("{note}\n");
    }
    let shown = ["total_return", "sharpe", "max_drawdown", "trades"];
    let columns: Vec<&str> = std::iter::once(by.as_str())
        .chain(shown.into_iter().filter(|name| *name != by))
        .collect();
    let names: Vec<&str> = axes.iter().map(|(name, _)| name.as_str()).collect();
    for name in names.iter().chain(&columns) {
        out += &format!("{name:>14}");
    }
    out += "\n";
    for (params, metrics) in rows.iter().take(top) {
        for (_, value) in params {
            out += &format!("{value:>14}");
        }
        for name in &columns {
            out += &format!("{:>14}", stats::format(name, metric(metrics, name)));
        }
        out += "\n";
    }
    out += &format!(
        "{} runs in {:.2} s on {} thread(s)",
        rows.len(),
        elapsed.as_secs_f64(),
        rayon::current_num_threads()
    );
    if let Some((count, why)) = refused {
        out += &format!(", {count} refused, as: {why}");
    }
    let (params, _) = &rows[0];
    let given: Vec<String> = params
        .iter()
        .map(|(name, v)| format!("{name}={v}"))
        .collect();
    out += &format!(
        "\nto keep the best: quantika-cli backtest {} {}\n",
        words.join(" "),
        given.join(" ")
    );
    Ok(out)
}

pub const WALK_USAGE: &str =
    "walk NAME --symbols A,B [backtest's options…] param=5,10,20 … --train 2y --test 6m
         [--by sharpe]
         Walk-forward: picks the parameters best by --by over each --train span, as sweep
         does, then runs them over the --test span after it, a --test span later each time,
         from --from or the first bar until --to or the last. Spans are in d, w, m or y. Each
         run warms up on the bars before its span without trading. Lists each pick and how it
         did, then the test spans joined: how the picks did on bars they weren't picked on.";

/// One walk-forward step: the parameters best over a training span, and how they did there
/// and over the test span after it.
struct Fold {
    train_from: Ts,
    test_from: Ts,
    test_to: Ts,
    params: Vec<(String, f64)>,
    trained: Vec<(&'static str, f64)>,
    tested: Report,
}

/// Walks the strategy `words` describe forward: the best of its parameters' values over each
/// training span, run over the test span after it.
pub fn walk(catalog: &Catalog, words: &[String]) -> Result<String, String> {
    let (words, train, test) = walk_words(words)?;
    let (words, axes, by, _) = sweep_words(&words)?;
    let mut spec = parse_spec(&words)?;
    if spec.config.tick_latency.is_some() {
        return Err("walk replays bars, not --ticks".into());
    }
    let entry = strategy(&spec.strategy)?;
    let combinations = combinations(&axes);
    let mut notes = Vec::new();
    let traded = spec.symbols.len();
    let (found, fx) = priced(catalog, &mut spec, &mut notes)?;
    let maps = series_of(catalog, &found, spec.interval)?;
    let step = spec.interval.nanos();
    let traded_bars = || maps.iter().take(traded).map(|map| map.bars());
    let first = traded_bars()
        .filter_map(|bars| Some(bars.first()?.ts))
        .min();
    let last = traded_bars()
        .filter_map(|bars| Some(bars.last()?.ts + step))
        .max();
    let (Some(first), Some(last)) = (first, last) else {
        return Err("no bars to walk".into());
    };
    let start = spec.from.unwrap_or(first).max(first);
    let end = spec.to.unwrap_or(last).min(last);
    let spans = spans(start, end, train, test);
    if spans.is_empty() {
        return Err(format!(
            "--train is longer than the bars, {} to {}",
            fmt_date(start),
            fmt_date(end)
        ));
    }
    let runs = spans.len() * (combinations.len() + 1);
    if runs > MOST_COMBINATIONS {
        return Err(format!("{runs} runs: at most {MOST_COMBINATIONS}"));
    }
    let instruments = numbered(found);
    // The run's bars up to `to`, all of them before its span to warm it up.
    let until = |to: Ts| Setup {
        traded: (0..traded as u32).map(InstrumentId).collect(),
        instruments: instruments.clone(),
        series: maps
            .iter()
            .map(|map| between(map.bars(), Ts::MIN, to))
            .collect(),
        interval: spec.interval,
        fx: fx.clone(),
        config: spec.config.clone(),
    };
    let started = Instant::now();
    let folds: Vec<Fold> = (spans.par_iter())
        .map(|&(train_from, test_from, test_to)| {
            let training = until(test_from);
            let run =
                |params: &[(String, f64)]| entry.replay(&training, params, train_from, Vec::new());
            let (mut rows, _) = ranked(&combinations, &by, run)?;
            let (params, trained) = rows.swap_remove(0);
            let tested = entry.replay(&until(test_to), &params, test_from, Vec::new())?;
            Ok(Fold {
                train_from,
                test_from,
                test_to,
                params,
                trained,
                tested,
            })
        })
        .collect::<Result<_, String>>()?;
    let elapsed = started.elapsed();

    let when = |ts: Ts| match step >= DAY {
        true => fmt_date(ts),
        false => fmt_ts(ts),
    };
    let mut out = String::new();
    for note in &notes {
        out += &format!("{note}\n");
    }
    let names: Vec<&str> = axes.iter().map(|(name, _)| name.as_str()).collect();
    let (trained, tested) = (format!("train {by}"), format!("test {by}"));
    let headings = ["train from", "test from", "test to"].into_iter();
    for name in headings.chain(names.iter().copied()) {
        out += &format!("{name:>17}");
    }
    for name in [
        trained.as_str(),
        tested.as_str(),
        "test return",
        "test trades",
    ] {
        out += &format!("{name:>14}");
    }
    out += "\n";
    for fold in &folds {
        let tested = &fold.tested.metrics;
        for ts in [fold.train_from, fold.test_from, fold.test_to] {
            out += &format!("{:>17}", when(ts));
        }
        for (_, value) in &fold.params {
            out += &format!("{value:>17}");
        }
        for (metrics, name) in [
            (&fold.trained, by.as_str()),
            (tested, by.as_str()),
            (tested, "total_return"),
            (tested, "trades"),
        ] {
            out += &format!("{:>14}", stats::format(name, metric(metrics, name)));
        }
        out += "\n";
    }
    let curve = joined(folds.iter().map(|fold| fold.tested.equity.as_slice()));
    let joined = stats::metrics(
        &curve,
        &stats::Activity {
            trades: &[],
            fees: 0.0,
            traded: 0.0,
            exposure: 0.0,
        },
    );
    let trades: f64 = (folds.iter())
        .map(|fold| metric(&fold.tested.metrics, "trades"))
        .sum();
    let said: Vec<String> = ["total_return", "cagr", "sharpe", "max_drawdown"]
        .into_iter()
        .map(|name| format!("{name} {}", stats::format(name, metric(&joined, name))))
        .chain([format!("trades {trades}")])
        .collect();
    out += &format!(
        "out of sample, {} to {}: {}\n",
        when(spans[0].1),
        when(end),
        said.join(", ")
    );
    let mean = |pick: &dyn Fn(&Fold) -> f64| {
        let values: Vec<f64> = folds.iter().map(pick).filter(|v| v.is_finite()).collect();
        values.iter().sum::<f64>() / values.len() as f64
    };
    let in_training = mean(&|fold| metric(&fold.trained, &by));
    let in_tests = mean(&|fold| metric(&fold.tested.metrics, &by));
    out += &format!(
        "{by} {} on average in the training spans, {} in the test spans\n",
        stats::format(&by, in_training),
        stats::format(&by, in_tests)
    );
    out += &format!(
        "{runs} runs in {:.2} s on {} thread(s)\n",
        elapsed.as_secs_f64(),
        rayon::current_num_threads()
    );
    Ok(out)
}

pub const MC_USAGE: &str = "mc NAME --symbols A,B [backtest's options…] [--paths 10000] [--seed 1]
         Monte Carlo: backtests the strategy and keeps the run, as backtest does, then draws
         its closed trades at random, with replacement, as many as it made, --paths times,
         each trade's PnL, after its fees, a share of the equity when it opened. Lists how
         total return and max drawdown spread over the paths, beside the trades as they came,
         and how many of the paths lost. Trades only: a position still open at the end, and
         moves within a trade, don't count, and trades that overlap count one after the other.";

/// The most paths one Monte Carlo draws.
const MOST_PATHS: u64 = 1_000_000;

/// Backtests the strategy `words` describe, keeping the run, then draws its trades at random
/// into many paths, and lists how they spread.
pub fn mc(catalog: &Catalog, words: &[String]) -> Result<String, String> {
    let (words, paths, seed) = mc_words(words)?;
    let ran = backtest(catalog, &words)?;
    let mut out = report_text(&ran);
    let trades = &ran.report.trade_returns;
    if trades.is_empty() {
        return Ok(out + "no closed trades to draw from\n");
    }
    let started = Instant::now();
    let drawn = draw(trades, paths, seed);
    let elapsed = started.elapsed();
    let (mut totals, mut drawdowns): (Vec<f64>, Vec<f64>) = drawn.into_iter().unzip();
    totals.sort_by(f64::total_cmp);
    drawdowns.sort_by(f64::total_cmp);
    let (total, drawdown) = compounded(trades.iter().copied());
    let shares = [0.05, 0.25, 0.5, 0.75, 0.95];
    out += &format!("\n{:>14}{:>11}", "", "as traded");
    for share in shares {
        out += &format!("{:>10}%", share * 100.0);
    }
    for (name, done, sorted) in [
        ("total_return", total, &totals),
        ("max_drawdown", drawdown, &drawdowns),
    ] {
        out += &format!("\n{name:>14}{:>11}", stats::format(name, done));
        for share in shares {
            out += &format!("{:>11}", stats::format(name, percentile(sorted, share)));
        }
    }
    let lost = totals.iter().filter(|total| **total < 0.0).count();
    out += &format!(
        "\n{} trades drawn {paths} times (seed {seed}): {} of the paths lost, in {:.2} s\n",
        trades.len(),
        stats::format("total_return", lost as f64 / paths as f64),
        elapsed.as_secs_f64()
    );
    Ok(out)
}

/// `words` without mc's own: `--paths` and `--seed`.
fn mc_words(words: &[String]) -> Result<(Vec<String>, u64, u64), String> {
    let (mut rest, mut paths, mut seed) = (Vec::new(), 10_000, 1);
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or_else(|| format!("{word} needs a value"));
        match word.as_str() {
            "--paths" => match value()?.parse() {
                Ok(n) if (1..=MOST_PATHS).contains(&n) => paths = n,
                _ => return Err(format!("--paths is a number from 1 to {MOST_PATHS}")),
            },
            "--seed" => seed = value()?.parse().map_err(|_| "--seed is a whole number")?,
            _ => rest.push(word.clone()),
        }
    }
    Ok((rest, paths, seed))
}

/// The total return and max drawdown of `paths` draws of `trades`, as many as there are, with
/// replacement. Each path has its own stream of random numbers, from `seed`, so they're the
/// same on any number of threads.
fn draw(trades: &[f64], paths: u64, seed: u64) -> Vec<(f64, f64)> {
    (0..paths)
        .into_par_iter()
        .map(|path| {
            let mut state = splitmix(&mut (seed ^ path.rotate_left(32)));
            let mut pick = || {
                let random = splitmix(&mut state) as u128;
                trades[((random * trades.len() as u128) >> 64) as usize]
            };
            compounded((0..trades.len()).map(|_| pick()))
        })
        .collect()
}

/// The total return and max drawdown of trading `returns` in turn, each a share of the equity
/// before it. Equity stops at nothing.
fn compounded(returns: impl Iterator<Item = f64>) -> (f64, f64) {
    let (mut equity, mut peak, mut drawdown) = (1.0_f64, 1.0_f64, 0.0_f64);
    for share in returns {
        equity = (equity * (1.0 + share)).max(0.0);
        peak = peak.max(equity);
        drawdown = drawdown.max(1.0 - equity / peak);
    }
    (equity - 1.0, drawdown)
}

/// splitmix64: the next of the stream of random numbers `state` is at.
fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The value `share` of the way through `sorted`, to the nearest.
fn percentile(sorted: &[f64], share: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * share).round() as usize]
}

/// `words` without walk's own: `--train` and `--test`, which it needs.
fn walk_words(words: &[String]) -> Result<(Vec<String>, Span, Span), String> {
    let (mut rest, mut train, mut test) = (Vec::new(), None, None);
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or_else(|| format!("{word} needs a value"));
        match word.as_str() {
            "--train" => train = Some(span(value()?)?),
            "--test" => test = Some(span(value()?)?),
            "--top" => return Err("walk lists every span: no --top".into()),
            _ => rest.push(word.clone()),
        }
    }
    let train = train.ok_or("how long to train on? --train 2y")?;
    let test = test.ok_or("how long to test on? --test 6m")?;
    Ok((rest, train, test))
}

/// A span of time, in calendar months and days.
type Span = (i64, i64);

/// A span: `30d`, `4w`, `6m` or `2y`.
fn span(text: &str) -> Result<Span, String> {
    let (months, days) = match text.chars().last() {
        Some('d') => (0, 1),
        Some('w') => (0, 7),
        Some('m') => (1, 0),
        Some('y') => (12, 0),
        _ => return Err(format!("{text}? a span is in d, w, m or y: 6m")),
    };
    match text[..text.len() - 1].parse::<u32>() {
        Ok(n) if n > 0 => Ok((months * n as i64, days * n as i64)),
        _ => Err(format!(
            "{text}? a span is a whole number of d, w, m or y: 6m"
        )),
    }
}

/// `ts` the span `(months, days)` later, the day of the month cut to the month's last.
fn later(ts: Ts, (months, days): Span) -> Ts {
    let (date, time) = (ts.div_euclid(DAY), ts.rem_euclid(DAY));
    let (year, month, day) = civil_from_days(date);
    let months = year * 12 + month as i64 - 1 + months;
    let (year, month) = (months.div_euclid(12), months.rem_euclid(12) as u32 + 1);
    let next = days_from_civil(year + i64::from(month == 12), month % 12 + 1, 1);
    let day = day.min((next - days_from_civil(year, month, 1)) as u32);
    (days_from_civil(year, month, day) + days) * DAY + time
}

/// Each step's training span's start, its test span's, and the test span's end, from `start`
/// until `end`, a `test` later each time; the last test span is cut short at `end`. Each is
/// counted from `start`, so the test spans meet even when a month's end cuts a day short.
fn spans(start: Ts, end: Ts, train: Span, test: Span) -> Vec<(Ts, Ts, Ts)> {
    let at = |trains: i64, tests: i64| {
        let months = train.0 * trains + test.0 * tests;
        later(start, (months, train.1 * trains + test.1 * tests))
    };
    (0..)
        .map(|k| (at(0, k), at(1, k), at(1, k + 1).min(end)))
        .take_while(|&(_, test_from, _)| test_from < end)
        .collect()
}

/// Equity curves joined into one: each starts where the last ended.
fn joined<'c>(curves: impl IntoIterator<Item = &'c [(Ts, f64)]>) -> Vec<(Ts, f64)> {
    let mut curve: Vec<(Ts, f64)> = Vec::new();
    for equity in curves {
        let Some(&(_, first)) = equity.first().filter(|(_, first)| *first > 0.0) else {
            continue;
        };
        // Its first point is where it starts from: the last one's end, once scaled.
        let (scale, skip) = curve
            .last()
            .map_or((1.0, 0), |&(_, last)| (last / first, 1));
        curve.extend(
            equity[skip..]
                .iter()
                .map(|&(ts, value)| (ts, value * scale)),
        );
    }
    curve
}

/// A run's parameters and metrics.
type Row = (Vec<(String, f64)>, Vec<(&'static str, f64)>);

/// Runs `run` with each of `combinations` on every core, keeping their metrics only, as
/// thousands of equity curves would fill the memory. Returns them best first by metric `by`,
/// with how many `run` refused and the first one's reason; fails if it refused them all, or
/// there's no metric `by`.
#[allow(clippy::type_complexity)]
fn ranked(
    combinations: &[Vec<(String, f64)>],
    by: &str,
    run: impl Fn(&[(String, f64)]) -> Result<Report, String> + Sync,
) -> Result<(Vec<Row>, Option<(usize, String)>), String> {
    let ran: Vec<_> = (combinations.par_iter())
        .map(|params| (params.clone(), run(params).map(|report| report.metrics)))
        .collect();
    let mut refused = None;
    let mut rows = Vec::new();
    for (params, metrics) in ran {
        match metrics {
            Ok(metrics) => rows.push((params, metrics)),
            Err(why) => refused.get_or_insert((0, why)).0 += 1,
        }
    }
    let Some((_, first)) = rows.first() else {
        return Err(refused.map_or("nothing to run".into(), |(_, why)| why));
    };
    if !first.iter().any(|(name, _)| *name == by) {
        let names: Vec<_> = first.iter().map(|(name, _)| *name).collect();
        return Err(format!("--by {by}? it's one of {}", names.join(", ")));
    }
    rank(
        &mut rows,
        |metrics| metric(metrics, by),
        lower_is_better(by),
    );
    Ok((rows, refused))
}

/// Metric `name` of `metrics`, or NaN.
fn metric(metrics: &[(&str, f64)], name: &str) -> f64 {
    (metrics.iter())
        .find(|(n, _)| *n == name)
        .map_or(f64::NAN, |(_, value)| *value)
}

/// The catalog's `interval` series of `found`.
fn series_of(
    catalog: &Catalog,
    found: &[(i64, Instrument)],
    interval: Interval,
) -> Result<Vec<Series>, String> {
    (found.iter())
        .map(|(id, _)| catalog.open_series(*id, interval).map_err(text))
        .collect()
}

/// `bars` that opened in `from..to`.
fn between(bars: &[Bar], from: Ts, to: Ts) -> &[Bar] {
    let start = bars.partition_point(|bar| bar.ts < from);
    &bars[start..bars.partition_point(|bar| bar.ts < to).max(start)]
}

/// `words` without the sweep's own: the parameters' values to sweep, `--by` and `--top`.
#[allow(clippy::type_complexity)]
fn sweep_words(
    words: &[String],
) -> Result<(Vec<String>, Vec<(String, Vec<f64>)>, String, usize), String> {
    let (mut rest, mut axes, mut by, mut top) = (Vec::new(), Vec::new(), "sharpe".into(), 20);
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let mut value = || words.next().ok_or_else(|| format!("{word} needs a value"));
        match word.as_str() {
            "--by" => by = value()?.clone(),
            "--top" => {
                let n = value()?;
                top = n
                    .parse()
                    .map_err(|_| format!("--top: {n} isn't a number"))?;
            }
            _ if !word.starts_with("--") && word.contains('=') => {
                let (name, list) = word.split_once('=').expect("has =");
                axes.push((name.to_owned(), values(list)?));
            }
            _ => rest.push(word.clone()),
        }
    }
    Ok((rest, axes, by, top))
}

/// A parameter's values to sweep: `5,10,20`, `50..200:50` from 50 to 200 in steps of 50, or a
/// mix of both.
fn values(list: &str) -> Result<Vec<f64>, String> {
    let number = |text: &str| {
        (text.parse::<f64>().ok().filter(|n| n.is_finite()))
            .ok_or_else(|| format!("{list}: {text} isn't a number"))
    };
    let mut values = Vec::new();
    for part in list.split(',') {
        let Some((low, rest)) = part.split_once("..") else {
            values.push(number(part)?);
            continue;
        };
        let (high, step) = (rest.split_once(':'))
            .ok_or_else(|| format!("{part}: a range takes a step, as in 10..100:10"))?;
        let (low, high, step) = (number(low)?, number(high)?, number(step)?);
        if step <= 0.0 || high < low || (high - low) / step > MOST_COMBINATIONS as f64 {
            return Err(format!("{part}: from low to high, in steps more than 0"));
        }
        // Rounded, for 0.1 steps not to give 0.30000000000000004.
        let steps = ((high - low) / step + 1e-9).floor() as usize;
        values.extend((0..=steps).map(|k| ((low + k as f64 * step) * 1e9).round() / 1e9));
    }
    Ok(values)
}

/// Every combination of `axes`' values, the last axis's changing first.
fn combinations(axes: &[(String, Vec<f64>)]) -> Vec<Vec<(String, f64)>> {
    axes.iter()
        .fold(vec![Vec::new()], |combinations, (name, values)| {
            (combinations.iter())
                .flat_map(|given| {
                    values.iter().map(move |&value| {
                        let mut given = given.clone();
                        given.push((name.clone(), value));
                        given
                    })
                })
                .collect()
        })
}

/// Whether less of metric `name` is better, as with drawdowns.
fn lower_is_better(name: &str) -> bool {
    matches!(
        name,
        "volatility" | "max_drawdown" | "max_drawdown_days" | "fees" | "turnover"
    )
}

/// Sorts `rows` best first by `score`, or least first if `lower`, with no score last.
fn rank<P, M>(rows: &mut [(P, M)], score: impl Fn(&M) -> f64, lower: bool) {
    rows.sort_by(|(_, a), (_, b)| {
        let (a, b) = (score(a), score(b));
        let order = if lower {
            a.total_cmp(&b)
        } else {
            b.total_cmp(&a)
        };
        (a.is_nan().cmp(&b.is_nan())).then(order)
    });
}

pub const LIVE_USAGE: &str =
    "live NAME --symbols binance:A,B [--interval 1m] [--from YYYY-MM-DD] [--paper | --mainnet]
         [backtest's options…] [param=value…]
         Trades on Binance's testnet until Ctrl+C or SIGTERM, with QUANTIKA_BINANCE_KEY and
         QUANTIKA_BINANCE_SECRET_FILE, its Ed25519 private key; --paper fills orders on the
         simulator instead, and --mainnet trades for real. Futures are binance-usdm:BTCUSDT.
         hyperliquid:BTC,ETH trades Hyperliquid's perpetuals on its testnet, signed with the
         hex private key in the file QUANTIKA_HYPERLIQUID_SECRET_FILE names, for the account
         QUANTIKA_HYPERLIQUID_ACCOUNT, if that's an API wallet's key. alpaca:SPY,QQQ trades
         US stocks on the Alpaca account whose API key is QUANTIKA_ALPACA_KEY, its secret in
         the file QUANTIKA_ALPACA_SECRET_FILE: a paper account's, or with --mainnet a live
         one's. Alpaca's data needs the key too, even with --paper.
         oanda:EUR_USD,GBP_USD trades on an OANDA practice account, with
         QUANTIKA_OANDA_PRACTICE_TOKEN, and --mainnet on a live one, with
         QUANTIKA_OANDA_LIVE_TOKEN; QUANTIKA_OANDA_PRACTICE_ACCOUNT or …_LIVE_ACCOUNT says which
         account when the token reaches several. ibkr:SPY,QQQ trades US stocks through the TWS
         or IB Gateway at QUANTIKA_IBKR_ADDRESS, 127.0.0.1:4002 unless set: its paper account,
         or with --mainnet a live one; QUANTIKA_IBKR_ACCOUNT picks one of several. IBKR's data
         comes from there too, even with --paper.
         A run starts from what the account holds, the quote currency's cash and the symbols'
         assets or positions, and reads it again after a reconnect; --cash is for --paper. It
         won't trade an account already holding more in its symbols than --budget and
         --leverage allow, and ends once --max-drawdown has closed it out; --mainnet needs
         both. One run at a time, which the TUI's Live tab attaches to, and starts as a process
         of its own that outlives the TUI, logging to $QUANTIKA_HOME/live.log.";

/// The spec of the live run `words` describe, with 1m bars unless they say otherwise; the words
/// it was parsed from, which leave out --paper and --mainnet; and whether they ask for those.
/// A mainnet run must say how much of the account it trades with and how much it may lose.
pub fn live_spec(words: &[String]) -> Result<(Spec, Vec<String>, bool, bool), String> {
    let flag = |name: &str| words.iter().any(|word| word == name);
    let (paper, mainnet) = (flag("--paper"), flag("--mainnet"));
    if paper && mainnet {
        return Err("--paper or --mainnet, not both".into());
    }
    let mut words: Vec<String> = (words.iter())
        .filter(|word| !matches!(word.as_str(), "--paper" | "--mainnet"))
        .cloned()
        .collect();
    if !words.iter().any(|word| word == "--interval") {
        words.extend(["--interval".into(), "1m".into()]);
    }
    let spec = parse_spec(&words)?;
    let limits = spec.config.limits;
    if mainnet && !(limits.budget.is_finite() && limits.max_drawdown.is_finite()) {
        return Err(
            "--mainnet needs --budget N and --max-drawdown N: how much of the account \
                    the run trades with, and how far below its best equity it stops"
                .into(),
        );
    }
    Ok((spec, words, paper, mainnet))
}

/// Trades the strategy `words` describe on its symbols' venue until `stop` is set, then keeps
/// the run and
/// returns its report. It warms up on the last 1000 bars, or those from `--from`. Lines like
/// fills and closed bars go to `say`; `watch` sees the account after every event, and every
/// quarter second with none, on the engine's thread, so it must not block.
///
/// Its feed's quotes and trades are recorded as ticks under the catalog's home.
///
/// ponytail: live bars aren't stored.
pub fn live(
    catalog: &Catalog,
    words: &[String],
    stop: &AtomicBool,
    say: &mut dyn FnMut(String),
    watch: &mut dyn FnMut(&Ctx, Option<&Event>),
) -> Result<String, String> {
    let (spec, words, paper, mainnet) = live_spec(words)?;
    let entry = strategy(&spec.strategy)?;
    let interval = spec.interval;
    let on = live_venue(&spec.symbols)?;

    let from = spec.from.unwrap_or_else(|| now() - 1000 * interval.nanos());
    for given in &spec.symbols {
        say(fetch(catalog, given, interval, Some(from))?);
    }
    let found = instruments(catalog, &spec.symbols, interval)?;
    let base = common_currency(&found);
    if found.iter().any(|(_, i)| i.currency != base) {
        return Err("a live run's symbols must be priced in one currency".into());
    }
    let maps: Vec<Series> = (found.iter())
        .map(|(id, _)| catalog.open_series(*id, interval).map_err(text))
        .collect::<Result<_, _>>()?;
    let series: Vec<&[Bar]> = (maps.iter())
        .map(|map| {
            let bars = map.bars();
            &bars[bars.partition_point(|bar| bar.ts < from)..]
        })
        .collect();
    let warm: usize = series.iter().map(|bars| bars.len()).sum();
    let instruments = numbered(found);
    let setup = Setup {
        traded: (0..instruments.len() as u32).map(InstrumentId).collect(),
        instruments,
        series,
        interval,
        fx: Vec::new(),
        config: Config {
            base,
            fractional: false, // The venue's lot sizes hold.
            ..spec.config
        },
    };

    let (events, received) = mpsc::channel();
    // The venue first: it reads the account, which the run then starts from, before any bar.
    let instruments = setup.instruments.clone();
    let env = if mainnet { Env::Live } else { Env::Practice };
    let venue: Option<Box<dyn Venue>> = match (on, paper) {
        (_, true) => None,
        (On::Binance(market), false) => {
            let keys = Keys::from_env()?;
            let binance = Binance::connect(market, mainnet, keys, instruments, events.clone())?;
            Some(Box::new(binance))
        }
        (On::Hyperliquid, false) => {
            let keys = quantika_exec::hyperliquid::Keys::from_env()?;
            let venue = Hyperliquid::connect(mainnet, keys, instruments, events.clone())?;
            Some(Box::new(venue))
        }
        (On::Alpaca, false) => {
            let keys = alpaca::Keys::from_env()?;
            let venue = Alpaca::connect(mainnet, keys, instruments, events.clone())?;
            Some(Box::new(venue))
        }
        (On::Oanda, false) => Some(Box::new(Oanda::connect(env, instruments, events.clone())?)),
        (On::Ibkr, false) => Some(Box::new(Ibkr::connect(
            mainnet,
            instruments,
            events.clone(),
        )?)),
    };
    let mode = match (paper, mainnet, on) {
        (true, _, _) => "paper",
        (false, true, On::Oanda) => "LIVE",
        (false, false, On::Oanda) => "practice",
        (false, true, _) => "MAINNET",
        (false, false, _) => "testnet",
    };
    let symbols = (setup.instruments.iter())
        .map(|i| (i.symbol.clone(), i.id))
        .collect();
    // The bars after the history's: those that closed since it was fetched come from REST.
    let next = (setup.series.iter())
        .map(|bars| bars.last().map_or(from, |bar| bar.ts + interval.nanos()))
        .collect();
    let testnet = !paper && !mainnet;
    let home = catalog.home().to_owned();
    let ticks = match on {
        On::Binance(market) => Some(binance::tick_venue(market, testnet)),
        On::Hyperliquid => Some(hyperliquid::tick_venue(testnet)),
        // Its prices are the market's, from IEX, whichever account trades.
        On::Alpaca => Some(alpaca::VENUE.to_owned()),
        On::Oanda => Some(oanda::VENUE.to_owned()),
        On::Ibkr => None, // Its feed has no ticks.
    };
    if let Some(ticks) = ticks {
        say(format!(
            "recording ticks to {}",
            home.join("ticks").join(ticks).display()
        ));
    }
    // Held to the run's end: dropping it ends OANDA's feed.
    let _feed = match on {
        On::Binance(market) => {
            binance::feed(market, testnet, symbols, next, interval, events, Some(home));
            None
        }
        On::Hyperliquid => {
            hyperliquid::feed(testnet, symbols, next, interval, events, Some(home));
            None
        }
        On::Alpaca => {
            let keys = alpaca::Keys::from_env()?;
            alpaca::feed(keys, symbols, next, interval, events, Some(home));
            None
        }
        On::Oanda => {
            let client = match paper {
                true => oanda::Client::data()?,
                false => oanda::Client::of(env)?,
            };
            Some(oanda::feed(
                client,
                symbols,
                next,
                interval,
                events,
                Some(home),
            ))
        }
        On::Ibkr => {
            ibkr::feed(symbols, next, interval, events);
            None
        }
    };
    say(format!(
        "{} {mode} on {}, {} bars: warmed up on {warm} bars",
        entry.name,
        spec.symbols.join(", "),
        interval.name()
    ));
    let (mut open, mut halted) = (0, false);
    let engine_watch = |ctx: &Ctx, event: Option<&Event>| {
        if let Some(halt) = ctx.halted()
            && !std::mem::replace(&mut halted, true)
        {
            say(format!("{}  stopped trading: {halt}", fmt_ts(ctx.now())));
        }
        match event {
            Some(Event::Fill(fill)) => say(format!(
                "{}  fill  {} {} {} at {}, fee {}",
                fmt_ts(fill.ts),
                fill.side.name(),
                fill.qty,
                ctx.instrument(fill.inst).symbol,
                fill.price,
                fill.fee
            )),
            Some(Event::Transfer { ts, amount }) => say(format!(
                "{}  transfer  {amount} into the account, not counted as trading",
                fmt_ts(*ts)
            )),
            Some(Event::Bar { id, ts, bar }) if ctx.traded().contains(id) => say(format!(
                "{}  {}  close {}  position {}  equity {:.2}",
                fmt_ts(*ts),
                ctx.instrument(*id).symbol,
                bar.close,
                ctx.position(*id),
                ctx.equity()
            )),
            _ => {}
        }
        watch(ctx, event);
        open = ctx
            .traded()
            .iter()
            .map(|id| ctx.open_orders(*id).len())
            .sum();
        !stop.load(Ordering::Relaxed)
    };
    let started = Instant::now();
    let live = Live {
        events: received,
        venue,
        watch: Box::new(engine_watch),
    };
    let report = entry.live(&setup, &spec.params, live)?;
    let elapsed = started.elapsed();
    let mut notes = Vec::new();
    if open > 0 && !paper {
        let at = match on {
            On::Binance(_) => "Binance",
            On::Hyperliquid => "Hyperliquid",
            On::Alpaca => "Alpaca",
            On::Oanda => "OANDA",
            On::Ibkr => "IBKR",
        };
        notes.push(format!("{open} order(s) still open at {at}"));
    }
    let name = format!("{} {mode}", entry.name);
    let Some(id) = keep(catalog, &name, &words.join(" "), &report, &setup)? else {
        return Ok("stopped before a bar closed: no run to keep\n".into());
    };
    Ok(report_text(&Ran {
        id,
        report,
        elapsed,
        notes,
    }))
}

/// Where a live run trades.
#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    Binance(Market),
    Hyperliquid,
    Alpaca,
    Oanda,
    Ibkr,
}

/// The one venue `symbols` are all on, which a live run trades on.
fn live_venue(symbols: &[String]) -> Result<On, String> {
    let mut on = None;
    for given in symbols {
        let (venue, _) = split_symbol(given)?;
        let here = match Market::from_venue(venue) {
            Some(market) => On::Binance(market),
            None if venue == hyperliquid::VENUE => On::Hyperliquid,
            None if venue == alpaca::VENUE => On::Alpaca,
            None if venue == oanda::VENUE => On::Oanda,
            None if venue == ibkr::VENUE => On::Ibkr,
            None => {
                return Err(format!(
                    "{given}: live runs trade binance:, binance-usdm:, hyperliquid:, alpaca:, \
                     oanda: or ibkr: symbols"
                ));
            }
        };
        if on.is_some_and(|on| on != here) {
            return Err("a live run trades on one market".into());
        }
        on = Some(here);
    }
    on.ok_or_else(|| "which symbols?".into())
}

/// Keeps `report` in the catalog, unless no bar came. Returns its run id.
fn keep(
    catalog: &Catalog,
    strategy: &str,
    spec: &str,
    report: &Report,
    setup: &Setup,
) -> Result<Option<i64>, String> {
    let (Some(&(first, _)), Some(&(last, _))) = (report.equity.first(), report.equity.last())
    else {
        return Ok(None);
    };
    let labels: Vec<String> = setup.instruments.iter().map(label).collect();
    let fills: Vec<_> = (report.fills.iter())
        .map(|fill| (*fill, labels[fill.inst.index()].as_str()))
        .collect();
    let run = NewRun {
        strategy,
        spec,
        from: first,
        to: last,
        metrics: &report.metrics,
        equity: &thin(&report.equity, 4000),
        fills: &fills,
    };
    catalog.save_run(&run).map(Some).map_err(text)
}

/// At most about `most` of `points`, evenly spaced, always with the last.
fn thin(points: &[(Ts, f64)], most: usize) -> Vec<(Ts, f64)> {
    let step = points.len().div_ceil(most.max(1)).max(1);
    let mut kept: Vec<_> = points.iter().step_by(step).copied().collect();
    if let Some(&last) = points.last()
        && kept.last() != Some(&last)
    {
        kept.push(last);
    }
    kept
}

/// The report as rows of text.
pub fn report_text(ran: &Ran) -> String {
    let mut out = String::new();
    for note in &ran.notes {
        out += &format!("{note}\n");
    }
    if let Some(halt) = ran.report.halted {
        out += &format!("stopped trading: {halt}\n");
    }
    for (name, value) in &ran.report.metrics {
        out += &format!("{name:>18}  {}\n", stats::format(name, *value));
    }
    let seconds = ran.elapsed.as_secs_f64();
    out += &format!(
        "{:>18}  {} events in {:.1} ms, {:.1} M/s, {} fills, run #{}\n",
        "engine",
        ran.report.events,
        seconds * 1000.0,
        ran.report.events as f64 / seconds.max(1e-9) / 1e6,
        ran.report.fills.len(),
        ran.id
    );
    out
}

/// The catalog's series, one a line.
pub fn ls(catalog: &Catalog) -> Result<String, String> {
    let series = catalog.series().map_err(text)?;
    if series.is_empty() {
        return Ok("no series yet: quantika-cli fetch SPY".into());
    }
    let mut out = format!(
        "{:<20} {:<4} {:>8}  {:<10}  {:<10}  {:<4} {:<7} {}\n",
        "symbol", "int", "bars", "first", "last", "ccy", "class", "name"
    );
    for s in series {
        out += &format!(
            "{:<20} {:<4} {:>8}  {}  {}  {:<4} {:<7} {}\n",
            label(&s.instrument),
            s.interval.name(),
            s.count,
            fmt_date(s.first),
            fmt_date(s.last),
            s.instrument.currency,
            s.instrument.asset_class.name(),
            s.instrument.name
        );
    }
    Ok(out)
}

/// The strategies there are, as a list or a form shows them.
pub fn infos() -> Vec<Info> {
    all()
        .map(|entry| Info {
            name: entry.name,
            about: entry.about,
            params: entry.params,
        })
        .collect()
}

/// The strategies, as JSON for programs.
pub fn strategies_json() -> String {
    let all: Vec<_> = (infos().iter())
        .map(|info| json!({"name": info.name, "about": info.about, "params": info.params}))
        .collect();
    format!("{}\n", serde_json::Value::from(all))
}

/// The strategies and their parameters.
pub fn strategies() -> String {
    all()
        .map(|e| format!("{:<10} {}  {}\n", e.name, e.about, e.usage()))
        .collect()
}

/// Runs `run` three times: its last result, and the best and median of the times in seconds. The
/// first run pays for cold caches and the CPU clocking up, so one run alone varies too much to
/// compare.
fn three_runs<T>(mut run: impl FnMut() -> T) -> (T, f64, f64) {
    let mut times = [0.0; 3];
    let mut result = None;
    for time in &mut times {
        let started = Instant::now();
        let value = std::hint::black_box(run());
        *time = started.elapsed().as_secs_f64();
        result = Some(value); // The last run's result drops after its clock stops.
    }
    times.sort_by(f64::total_cmp);
    (result.expect("ran three times"), times[0], times[1])
}

/// How fast the engine runs: `instruments` random walks of `bars` minute bars each, through a
/// bare replay and then through `sma_cross`, three times each. In memory, which a memory-mapped
/// series in the page cache reads as fast as.
pub fn bench(instruments: usize, bars: usize) -> String {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        // xorshift64*
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
    };
    let start = 1_600_000_000 * quantika_core::time::SECOND;
    let series: Vec<Vec<Bar>> = (0..instruments)
        .map(|_| {
            let mut price = 100.0;
            (0..bars)
                .map(|i| {
                    let open = price;
                    price *= 1.0 + (random() - 0.5) * 0.004;
                    let (high, low) = (open.max(price) * 1.0005, open.min(price) * 0.9995);
                    let p = Price::from_f64;
                    Bar {
                        ts: start + i as Ts * MINUTE,
                        open: p(open),
                        high: p(high),
                        low: p(low),
                        close: p(price),
                        volume: Qty::from_f64(100.0),
                    }
                })
                .collect()
        })
        .collect();
    let slices: Vec<&[Bar]> = series.iter().map(Vec::as_slice).collect();
    let events = instruments * bars;

    let (checksum, replay, replay_median) = three_runs(|| {
        Replay::new(&slices, Interval::M1)
            .map(|event| event.ts() & 1)
            .sum::<i64>()
    });

    let setup = Setup {
        instruments: (0..instruments)
            .map(|i| Instrument {
                id: InstrumentId(i as u32),
                symbol: format!("R{i}"),
                venue: "bench".into(),
                asset_class: AssetClass::Other,
                currency: "USD".into(),
                tick: Price::from_f64(0.01),
                lot: Qty::from_f64(1.0),
                multiplier: 1,
                name: format!("random walk {i}"),
            })
            .collect(),
        series: slices.clone(),
        interval: Interval::M1,
        traded: (0..instruments as u32).map(InstrumentId).collect(),
        fx: Vec::new(),
        config: Config {
            fractional: true,
            ..Config::default()
        },
    };
    let entry = quantika_strategies::find("sma_cross").expect("sma_cross is registered");
    let params = [("fast".into(), 10.0), ("slow".into(), 50.0)];
    let (report, full, full_median) = three_runs(|| entry.backtest(&setup, &params));
    let report = match report {
        Ok(report) => report,
        Err(err) => return format!("bench failed: {err}\n"),
    };
    let rate = |seconds: f64| events as f64 / seconds.max(1e-9) / 1e6;
    format!(
        "{instruments} instruments × {bars} bars = {events} events ({:.0} days of minutes)\n\
         times: best of 3 runs, then their median; events/s from the best\n\
         replay only        {:>8.1} ms  {:>8.1} ms  {:>7.1} M events/s  (checksum {checksum})\n\
         sma_cross backtest {:>8.1} ms  {:>8.1} ms  {:>7.1} M events/s  {} fills, final equity {:.2}\n",
        (bars as Ts * MINUTE) as f64 / DAY as f64,
        replay * 1000.0,
        replay_median * 1000.0,
        rate(replay),
        full * 1000.0,
        full_median * 1000.0,
        rate(full),
        report.fills.len(),
        report.equity.last().map_or(0.0, |p| p.1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn symbols_name_their_venue() {
        assert_eq!(split_symbol("SPY"), Ok(("yahoo", "SPY")));
        assert_eq!(split_symbol("binance:BTCUSDT"), Ok(("binance", "BTCUSDT")));
        assert_eq!(
            split_symbol("binance-usdm:ETHUSDT"),
            Ok(("binance-usdm", "ETHUSDT"))
        );
        assert!(
            split_symbol("kraken:XBTUSD")
                .unwrap_err()
                .starts_with("no venue kraken")
        );
        assert_eq!(yahoo::fx_symbol("USDT", "USD"), "USDT-USD");
    }

    #[test]
    fn a_live_run_trades_on_one_venue() {
        let symbols = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(split_symbol("oanda:EUR_USD"), Ok(("oanda", "EUR_USD")));
        assert_eq!(
            live_venue(&symbols(&["oanda:EUR_USD", "oanda:GBP_USD"])),
            Ok(On::Oanda)
        );
        assert_eq!(
            live_venue(&symbols(&["binance-usdm:BTCUSDT"])),
            Ok(On::Binance(Market::UsdM))
        );
        assert!(live_venue(&symbols(&["oanda:EUR_USD", "binance:BTCUSDT"])).is_err());
        assert_eq!(
            live_venue(&symbols(&["ibkr:SPY", "ibkr:QQQ"])),
            Ok(On::Ibkr)
        );
        assert!(live_venue(&symbols(&["ibkr:SPY", "alpaca:SPY"])).is_err());
        assert!(
            live_venue(&symbols(&["SPY"])).is_err(),
            "Yahoo has no orders"
        );
        assert!(live_venue(&[]).is_err());
    }

    #[test]
    fn mainnet_runs_must_say_what_they_may_trade_and_lose() {
        let run = |line: &str| {
            live_spec(&words(line))
                .map(|(_, words, paper, mainnet)| (words.join(" "), paper, mainnet))
        };
        let real = "buy_hold --symbols binance:BTCUSDT --mainnet";
        assert!(
            run(real)
                .unwrap_err()
                .starts_with("--mainnet needs --budget")
        );
        assert!(run(&format!("{real} --budget 1000")).is_err());
        assert_eq!(
            run(&format!("{real} --budget 1000 --max-drawdown 100")),
            Ok((
                "buy_hold --symbols binance:BTCUSDT --budget 1000 --max-drawdown 100 --interval 1m"
                    .into(),
                false,
                true
            ))
        );
        let testnet = "buy_hold --symbols binance:BTCUSDT --interval 5m";
        assert_eq!(run(testnet), Ok((testnet.into(), false, false)));
        assert!(run(&format!("{testnet} --paper --mainnet")).is_err());
    }

    #[test]
    fn specs_parse_options_and_parameters() {
        let spec = parse_spec(&words(
            "sma_cross --symbols SPY,QQQ --interval 1h --from 2020-01-02 --cash 5000 --base eur --fee-bps 1.5 --short --leverage 2 --fractional --budget 1000 --max-drawdown 150 fast=5 slow=50",
        ))
        .unwrap();
        assert_eq!(spec.strategy, "sma_cross");
        assert_eq!(spec.symbols, ["SPY", "QQQ"]);
        assert_eq!(spec.interval, Interval::H1);
        assert_eq!(spec.from, parse_date("2020-01-02"));
        assert_eq!(
            (
                spec.config.cash,
                spec.config.base.as_str(),
                spec.config.fees.bps
            ),
            (5000.0, "EUR", 1.5)
        );
        assert!(spec.config.limits.allow_short && spec.config.fractional);
        assert_eq!(spec.config.limits.max_leverage, 2.0);
        let limits = spec.config.limits;
        assert_eq!((limits.budget, limits.max_drawdown), (1000.0, 150.0));
        assert!(parse_spec(&words("buy_hold --symbols SPY --max-drawdown 0")).is_err());
        assert_eq!(spec.params, [("fast".into(), 5.0), ("slow".into(), 50.0)]);
        for (bad, why) in [
            ("sma_cross", "which symbols? --symbols A,B"),
            ("sma_cross --symbols", "--symbols needs a value"),
            (
                "sma_cross --symbols A --interval 2h",
                "no interval 2h: 1m, 5m, 15m, 30m, 1h, 1d, 1wk",
            ),
            (
                "sma_cross --symbols A --from 2020-02-30",
                "--from: 2020-02-30 isn't a YYYY-MM-DD date",
            ),
            (
                "sma_cross --symbols A fast",
                "fast? options start with -- and parameters are name=value",
            ),
            ("sma_cross --symbols A fast=x", "fast=x: x isn't a number"),
        ] {
            assert_eq!(parse_spec(&words(bad)).unwrap_err(), why, "{bad}");
        }
    }

    #[test]
    fn thinning_keeps_the_ends() {
        let points: Vec<(Ts, f64)> = (0..10).map(|i| (i, i as f64)).collect();
        let kept: Vec<Ts> = thin(&points, 4).iter().map(|p| p.0).collect();
        assert_eq!(kept, [0, 3, 6, 9]);
        let kept: Vec<Ts> = thin(&points, 3).iter().map(|p| p.0).collect();
        assert_eq!(kept, [0, 4, 8, 9]);
        assert_eq!(thin(&points, 100).len(), 10);
    }

    #[test]
    fn backtests_run_from_the_catalog_and_are_kept() {
        let home = std::env::temp_dir().join(format!("quantika-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let catalog = Catalog::open(&home).unwrap();
        let instrument = Instrument {
            id: InstrumentId(0),
            symbol: "TEST".into(),
            venue: yahoo::VENUE.into(),
            asset_class: AssetClass::Equity,
            currency: "USD".into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: "Test".into(),
        };
        let id = catalog.put_instrument(&instrument).unwrap();
        let bars: Vec<Bar> = (0..400)
            .map(|day| {
                let p = Price::from_f64(100.0 + (day as f64 / 15.0).sin() * 10.0);
                Bar {
                    ts: day * DAY,
                    open: p,
                    high: p,
                    low: p,
                    close: p,
                    volume: Qty::ZERO,
                }
            })
            .collect();
        catalog
            .save_bars(id, Interval::D1, &bars, "test", true)
            .unwrap();
        let ran = backtest(
            &catalog,
            &words("sma_cross --symbols TEST --from 1970-03-01 fast=5 slow=20"),
        )
        .unwrap();
        assert!(ran.report.fills.len() > 2);
        assert_eq!(ran.report.events, 400 - 59, "from March 1st");
        let kept = &catalog.runs().unwrap()[0];
        assert_eq!(
            (kept.id, kept.spec.as_str()),
            (
                ran.id,
                "sma_cross --symbols TEST --from 1970-03-01 fast=5 slow=20"
            )
        );
        assert_eq!(
            catalog.run_fills(ran.id).unwrap().len(),
            ran.report.fills.len()
        );
        let err = backtest(&catalog, &words("sma_cross --symbols NOPE"))
            .err()
            .unwrap();
        assert_eq!(
            err,
            "no 1d bars of NOPE: quantika-cli fetch NOPE --interval 1d"
        );
        assert!(report_text(&ran).contains("total_return"));

        // A sweep's best is what its backtest gives.
        let swept = sweep(
            &catalog,
            &words("sma_cross --symbols TEST fast=5,10 slow=20..40:20 --by sharpe --top 4"),
        )
        .unwrap();
        let lines: Vec<&str> = swept.lines().collect();
        assert_eq!(lines.len(), 1 + 4 + 2, "{swept}");
        assert!(lines[5].starts_with("4 runs in "), "{swept}");
        // Best first, by the third column: fast, slow, then sharpe.
        let sharpes: Vec<f64> = (lines[1..5].iter())
            .map(|line| line.split_whitespace().nth(2).unwrap().parse().unwrap())
            .collect();
        assert!(sharpes.is_sorted_by(|a, b| a >= b), "{swept}");
        let best = lines[6]
            .strip_prefix("to keep the best: quantika-cli ")
            .unwrap();
        assert!(best.starts_with("backtest sma_cross --symbols TEST fast="));
        let ran = backtest(&catalog, &words(&best["backtest ".len()..])).unwrap();
        let sharpe = ran
            .report
            .metrics
            .iter()
            .find(|(name, _)| *name == "sharpe");
        let cells: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(cells[2], stats::format("sharpe", sharpe.unwrap().1));
        let err = sweep(
            &catalog,
            &words("sma_cross --symbols TEST fast=1..100001:1"),
        );
        assert_eq!(err.unwrap_err(), "100001 combinations: at most 100000");
        let err = sweep(&catalog, &words("sma_cross --symbols TEST nope=1,2"));
        assert!(err.unwrap_err().contains("no parameter nope"));
        let err = sweep(
            &catalog,
            &words("sma_cross --symbols TEST fast=5 --by luck"),
        );
        assert!(err.unwrap_err().starts_with("--by luck?"));

        // A walk picks on bars before each test span only: changing later bars doesn't
        // change earlier steps.
        let later_id = catalog
            .put_instrument(&Instrument {
                symbol: "LATER".into(),
                ..instrument.clone()
            })
            .unwrap();
        let changed: Vec<Bar> = (bars.iter().enumerate())
            .map(|(day, bar)| {
                // From August 1st, after the second test span.
                let p = Price::from_f64(bar.close.to_f64() * 2.0 - 90.0);
                match day < 212 {
                    true => *bar,
                    false => Bar {
                        open: p,
                        high: p,
                        low: p,
                        close: p,
                        ..*bar
                    },
                }
            })
            .collect();
        catalog
            .save_bars(later_id, Interval::D1, &changed, "test", true)
            .unwrap();
        let walk_of = |symbol: &str| {
            let spec =
                format!("sma_cross --symbols {symbol} fast=3,5,10 slow=20,40 --train 3m --test 2m");
            walk(&catalog, &words(&spec)).unwrap()
        };
        let (walked, changed) = (walk_of("TEST"), walk_of("LATER"));
        let (lines, changed): (Vec<&str>, Vec<&str>) =
            (walked.lines().collect(), changed.lines().collect());
        assert_eq!(lines.len(), 1 + 6 + 3, "{walked}");
        assert!(lines[1].starts_with("       1970-01-01       1970-04-01       1970-06-01"));
        assert!(
            lines[6].contains("1971-02-05"),
            "the last test span ends with the bars"
        );
        assert!(lines[9].starts_with("42 runs in "), "{walked}");
        assert_eq!(lines[..3], changed[..3], "{walked}{}", changed.join("\n"));
        assert_ne!(lines[3..7], changed[3..7]);
        // The first step trains from the first bar, without warming up: as a sweep until its
        // test span would, with the same best.
        let swept = sweep(
            &catalog,
            &words("sma_cross --symbols TEST --to 1970-04-01 fast=3,5,10 slow=20,40"),
        )
        .unwrap();
        let best: Vec<&str> = swept.lines().nth(1).unwrap().split_whitespace().collect();
        let first: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(first[3..6], best[..3], "{walked}{swept}");
        // The third step trains until August 1st: the same pick, and how it did there.
        let picked = |line: &str| {
            line.split_whitespace()
                .take(6)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(picked(lines[3]), picked(changed[3]), "{walked}");

        // Monte Carlo keeps the backtest, and starts from its trades as they came.
        let runs = catalog.runs().unwrap().len();
        let drawn = mc(
            &catalog,
            &words("sma_cross --symbols TEST fast=5 slow=20 --paths 500"),
        )
        .unwrap();
        let kept = catalog.runs().unwrap();
        assert_eq!(
            (kept.len(), kept[0].spec.as_str()),
            (runs + 1, "sma_cross --symbols TEST fast=5 slow=20")
        );
        let trades = backtest(&catalog, &words(&kept[0].spec))
            .unwrap()
            .report
            .trade_returns;
        let (total, drawdown) = compounded(trades.iter().copied());
        let table: Vec<Vec<&str>> = (drawn.lines().rev().skip(1).take(2))
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!(
            table[1][..2],
            ["total_return", &stats::format("total_return", total)]
        );
        assert_eq!(
            table[0][..2],
            ["max_drawdown", &stats::format("max_drawdown", drawdown)]
        );
        let last = drawn.lines().last().unwrap();
        assert!(
            last.starts_with(&format!(
                "{} trades drawn 500 times (seed 1): ",
                trades.len()
            )),
            "{drawn}"
        );
        let up: Vec<f64> = table[1][2..]
            .iter()
            .map(|cell| cell.trim_end_matches('%').parse().unwrap())
            .collect();
        assert!(up.is_sorted(), "{drawn}");

        // Buy and hold needs no warm-up, so each step's spans give what backtest does.
        let walked = walk(
            &catalog,
            &words(
                "buy_hold --symbols TEST --from 1960-01-01 --to 1999-01-01 --train 3m --test 2m \
                 --by total_return",
            ),
        )
        .unwrap();
        let rows: Vec<Vec<&str>> = (walked.lines().skip(1).take(6))
            .map(|line| line.split_whitespace().collect())
            .collect();
        assert_eq!((rows[0][0], rows[5][2]), ("1970-01-01", "1971-02-05"));
        let backtested = |from: &str, to: &str| {
            let spec = format!("buy_hold --symbols TEST --from {from} --to {to}");
            let ran = backtest(&catalog, &words(&spec)).unwrap();
            let (_, made) = ran.report.metrics[0];
            stats::format("total_return", made)
        };
        for row in &rows {
            assert_eq!(row[3], backtested(row[0], row[1]), "{walked}");
            assert_eq!(row[4], backtested(row[1], row[2]), "{walked}");
        }
    }

    #[test]
    fn walks_step_by_calendar_spans() {
        let date = |text| parse_date(text).unwrap();
        assert_eq!(span("6m"), Ok((6, 0)));
        assert_eq!(span("2y"), Ok((24, 0)));
        assert_eq!(span("3w"), Ok((0, 21)));
        assert_eq!(span("10d"), Ok((0, 10)));
        for bad in ["0m", "2x", "m", "", "-1y", "1.5y"] {
            assert!(span(bad).is_err(), "{bad}");
        }
        assert_eq!(later(date("2024-01-31"), (1, 0)), date("2024-02-29"));
        assert_eq!(later(date("2024-01-31"), (13, 0)), date("2025-02-28"));
        assert_eq!(later(date("2024-12-15"), (1, 0)), date("2025-01-15"));
        assert_eq!(later(date("2024-03-01"), (0, -1)), date("2024-02-29"));
        assert_eq!(
            later(date("2024-03-01") + 7, (24, 1)),
            date("2026-03-02") + 7
        );
        let spans = spans(date("2020-01-31"), date("2021-06-15"), (12, 0), (3, 0));
        let dates: Vec<_> = (spans.iter())
            .map(|&(a, b, c)| [a, b, c].map(fmt_date).join(" "))
            .collect();
        assert_eq!(
            dates,
            [
                "2020-01-31 2021-01-31 2021-04-30",
                "2020-04-30 2021-04-30 2021-06-15",
            ]
        );
        assert!(super::spans(0, DAY, (1, 0), (1, 0)).is_empty());
        let exact = super::spans(date("2020-01-31"), date("2021-04-30"), (12, 0), (3, 0));
        assert_eq!(exact.len(), 1, "no step from the end");
        let (rest, train, test) = walk_words(&words("x --train 2y a=1 --test 3w")).unwrap();
        assert_eq!((rest, train, test), (words("x a=1"), (24, 0), (0, 21)));
        assert!(walk_words(&words("x --train 2y")).is_err());
        assert!(walk_words(&words("x --test 2y")).is_err());
        assert!(walk_words(&words("x --train 2y --test 1y --top 3")).is_err());
        let curves: [&[(Ts, f64)]; 3] = [&[(1, 100.0), (2, 110.0)], &[], &[(3, 55.0), (4, 44.0)]];
        assert_eq!(joined(curves), [(1, 100.0), (2, 110.0), (4, 88.0)]);
    }

    #[test]
    fn monte_carlo_draws_trades_with_replacement() {
        let (total, drawdown) = compounded([0.1, -0.5, 0.2].into_iter());
        assert!(
            (total - -0.34).abs() < 1e-12 && drawdown == 0.5,
            "{total} {drawdown}"
        );
        assert_eq!(compounded([-1.5, 0.5].into_iter()), (-1.0, 1.0), "ruined");
        assert_eq!(compounded([].into_iter()), (0.0, 0.0));
        let sorted = [1.0, 2.0, 3.0, 4.0, 5.0];
        let shares = [0.05, 0.5, 0.95].map(|share| percentile(&sorted, share));
        assert_eq!(shares, [1.0, 3.0, 5.0]);
        let once = compounded([0.1].into_iter());
        assert!(draw(&[0.1], 50, 1).iter().all(|&path| path == once));
        // Two trades: both up a quarter of the time, both down a quarter, one each the rest.
        let drawn = draw(&[0.1, -0.1], 4_000, 7);
        let share = |total: f64| {
            let count = drawn
                .iter()
                .filter(|(t, _)| (t - total).abs() < 1e-9)
                .count();
            count as f64 / drawn.len() as f64
        };
        let shares = [share(0.21), share(-0.01), share(-0.19)];
        assert!((shares[0] - 0.25).abs() < 0.03, "{shares:?}");
        assert!((shares[1] - 0.5).abs() < 0.03, "{shares:?}");
        assert!(
            (shares.iter().sum::<f64>() - 1.0).abs() < 1e-12,
            "{shares:?}"
        );
        assert_eq!(
            drawn,
            draw(&[0.1, -0.1], 4_000, 7),
            "the same seed, the same paths"
        );
        assert_ne!(drawn, draw(&[0.1, -0.1], 4_000, 8));
        let one_thread = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        assert_eq!(drawn, one_thread.install(|| draw(&[0.1, -0.1], 4_000, 7)));
        let (rest, paths, seed) = mc_words(&words("x --paths 50 a=1 --seed 9")).unwrap();
        assert_eq!((rest, paths, seed), (words("x a=1"), 50, 9));
        assert_eq!(mc_words(&words("x")).unwrap().1, 10_000);
        for bad in [
            "--paths 0",
            "--paths 1000001",
            "--paths x",
            "--seed -1",
            "--seed",
        ] {
            assert!(mc_words(&words(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn sweeps_take_lists_and_ranges() {
        assert_eq!(values("5,10,20"), Ok(vec![5.0, 10.0, 20.0]));
        assert_eq!(values("50..200:50"), Ok(vec![50.0, 100.0, 150.0, 200.0]));
        assert_eq!(values("1,0.1..0.3:0.1"), Ok(vec![1.0, 0.1, 0.2, 0.3]));
        assert_eq!(values("10..25:10"), Ok(vec![10.0, 20.0]));
        assert!(values("10..100").is_err());
        assert!(values("100..10:5").is_err());
        assert!(values("1..2:0").is_err());
        assert!(values("1..2:-1").is_err());
        assert!(values("five").is_err());

        let (rest, axes, by, top) = sweep_words(&words(
            "sma_cross --symbols SPY fast=5,10 slow=50 --by calmar --top 3",
        ))
        .unwrap();
        assert_eq!(rest, words("sma_cross --symbols SPY"));
        assert_eq!((by.as_str(), top), ("calmar", 3));
        let combinations = combinations(&axes);
        let named = |fast, slow| vec![("fast".to_owned(), fast), ("slow".to_owned(), slow)];
        assert_eq!(combinations, [named(5.0, 50.0), named(10.0, 50.0)]);
        assert_eq!(super::combinations(&[]), [Vec::new()]);
    }

    #[test]
    fn sweeps_rank_best_first_and_unscored_last() {
        let mut rows = vec![(1, 0.5), (2, f64::NAN), (3, 2.0), (4, -1.0)];
        rank(&mut rows, |&score| score, false);
        assert_eq!(
            rows.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [3, 1, 4, 2]
        );
        rank(&mut rows, |&score| score, true);
        assert_eq!(
            rows.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [4, 1, 3, 2]
        );
        assert!(lower_is_better("max_drawdown") && !lower_is_better("sharpe"));
    }
}
