//! Strategies, and the registry the CLI and TUI find them in by name.
//!
//! One of Quantika's is a module with a `Strategy` and an [`Entry`], listed in [`ALL`]. A project's
//! own has the same two in a file in the project's `strategies/`, never here. Each entry runs its
//! own `Engine<ThatStrategy>`, so nothing is dynamically dispatched per event.

pub mod agent;
pub mod buy_hold;
pub mod sma_cross;

use quantika_core::{Event, Ts};
use quantika_engine::{Live, Report, Setup};

/// Recorded ticks, as one stream of events per instrument.
pub type Ticks<'t> = Vec<Box<dyn Iterator<Item = Event> + 't>>;

/// A strategy's parameters, with their defaults filled in.
pub struct Params(Vec<(&'static str, f64)>);

impl Params {
    /// A declared parameter's value.
    pub fn get(&self, name: &str) -> f64 {
        (self.0.iter())
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no parameter {name} declared"))
            .1
    }
}

pub struct Entry {
    pub name: &'static str,
    pub about: &'static str,
    /// Each parameter and its default.
    pub params: &'static [(&'static str, f64)],
    pub backtest: fn(&Setup, &Params) -> Result<Report, String>,
    pub live: fn(&Setup, &Params, Live) -> Result<Report, String>,
    pub replay: fn(&Setup, &Params, Ts, Ticks<'_>) -> Result<Report, String>,
}

impl Entry {
    /// Backtests it over `setup` with `given` parameters, the rest at their defaults.
    pub fn backtest(&self, setup: &Setup, given: &[(String, f64)]) -> Result<Report, String> {
        (self.backtest)(setup, &self.params(given)?)
    }

    /// Runs it live, warmed up on `setup`'s bars.
    pub fn live(
        &self,
        setup: &Setup,
        given: &[(String, f64)],
        live: Live,
    ) -> Result<Report, String> {
        (self.live)(setup, &self.params(given)?, live)
    }

    /// Replays it over recorded `ticks` from `from`, warmed up on `setup`'s bars before.
    pub fn replay(
        &self,
        setup: &Setup,
        given: &[(String, f64)],
        from: Ts,
        ticks: Ticks<'_>,
    ) -> Result<Report, String> {
        (self.replay)(setup, &self.params(given)?, from, ticks)
    }

    fn params(&self, given: &[(String, f64)]) -> Result<Params, String> {
        if let Some((name, _)) = given
            .iter()
            .find(|(name, _)| !self.params.iter().any(|(p, _)| p == name))
        {
            let known: Vec<_> = self.params.iter().map(|(p, _)| *p).collect();
            return Err(format!(
                "{} has no parameter {name}: it has {}",
                self.name,
                known.join(", ")
            ));
        }
        let params = (self.params.iter())
            .map(|&(name, default)| {
                let given = given.iter().rev().find(|(n, _)| n == name);
                (name, given.map_or(default, |(_, value)| *value))
            })
            .collect();
        Ok(Params(params))
    }

    /// `fast=20 slow=100`.
    pub fn usage(&self) -> String {
        let params: Vec<_> = self
            .params
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        params.join(" ")
    }
}

pub const ALL: &[Entry] = &[buy_hold::ENTRY, sma_cross::ENTRY, agent::ENTRY];

pub fn find(name: &str) -> Option<&'static Entry> {
    ALL.iter().find(|entry| entry.name == name)
}

#[cfg(test)]
mod tests {
    use quantika_core::time::DAY;
    use quantika_core::{AssetClass, Bar, Instrument, InstrumentId, Interval, Price, Qty};
    use quantika_engine::{Config, Setup};

    use super::*;

    #[test]
    fn strategies_run_by_name_and_check_their_parameters() {
        let bars: Vec<Bar> = (0..300)
            .map(|day| {
                let price = Price::from_f64(100.0 + (day as f64 / 20.0).sin() * 20.0);
                Bar {
                    ts: day * DAY,
                    open: price,
                    high: price,
                    low: price,
                    close: price,
                    volume: Qty::ZERO,
                }
            })
            .collect();
        let setup = Setup {
            instruments: vec![Instrument {
                id: InstrumentId(0),
                symbol: "X".into(),
                venue: "test".into(),
                asset_class: AssetClass::Equity,
                currency: "USD".into(),
                tick: Price::from_f64(0.01),
                lot: Qty::from_f64(1.0),
                multiplier: 1,
                name: "X".into(),
            }],
            series: vec![&bars],
            interval: Interval::D1,
            traded: vec![InstrumentId(0)],
            fx: Vec::new(),
            config: Config::default(),
        };
        let sma = find("sma_cross").unwrap();
        assert_eq!(sma.usage(), "fast=20 slow=100");
        let err = sma.backtest(&setup, &[("fsat".into(), 5.0)]).unwrap_err();
        assert_eq!(err, "sma_cross has no parameter fsat: it has fast, slow");
        let report = sma
            .backtest(&setup, &[("fast".into(), 5.0), ("slow".into(), 30.0)])
            .unwrap();
        assert!(
            report.fills.len() > 4,
            "a sine crosses its averages again and again"
        );
        let held = find("buy_hold").unwrap().backtest(&setup, &[]).unwrap();
        assert_eq!(held.fills.len(), 1);
    }
}
