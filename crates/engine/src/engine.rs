//! The engine: one loop that takes events in time order, fills orders, keeps the account and
//! runs the strategy. A backtest feeds it a [`Replay`]; live trading will feed it a channel's
//! events, through the same [`Engine::on_event`].

use quantika_core::num::SCALE;
use quantika_core::{
    Bar, Event, Fill, Instrument, InstrumentId, Interval, Money, Order, OrderId, OrderKind, Price,
    Qty, Side, Ts,
};

use crate::portfolio::Portfolio;
use crate::replay::Replay;
use crate::risk::{Limits, Reject};
use crate::sim::{Fees, SimVenue};
use crate::stats::{self, Activity};

/// What a strategy reacts to. Everything it does goes through the [`Ctx`].
pub trait Strategy {
    fn on_start(&mut self, _ctx: &mut Ctx) {}
    /// Bar `bar` of `id` has closed: `ctx.now()` is its close.
    fn on_bar(&mut self, ctx: &mut Ctx, id: InstrumentId, bar: &Bar);
    fn on_fill(&mut self, _ctx: &mut Ctx, _fill: &Fill) {}
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Starting cash, in `base`.
    pub cash: f64,
    /// The currency the account is kept in.
    pub base: String,
    pub fees: Fees,
    /// Ticks market and stop orders pay past their price.
    pub slippage_ticks: i64,
    pub limits: Limits,
    /// Whether quantities may be fractions of a lot, as brokers with fractional shares allow.
    pub fractional: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            cash: 100_000.0,
            base: "USD".to_owned(),
            fees: Fees::default(),
            slippage_ticks: 0,
            limits: Limits::default(),
            fractional: false,
        }
    }
}

/// What a run needs. `instruments[i]` has id `i`, and `series[i]` is its bars.
pub struct Setup<'a> {
    pub instruments: Vec<Instrument>,
    pub series: Vec<&'a [Bar]>,
    pub interval: Interval,
    /// The instruments the strategy trades. The rest, like FX rates, only inform.
    pub traded: Vec<InstrumentId>,
    /// For each currency other than the base, the instrument whose price is its base rate.
    pub fx: Vec<(String, InstrumentId)>,
    pub config: Config,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub metrics: Vec<(&'static str, f64)>,
    /// Equity in the base currency after each moment's events.
    pub equity: Vec<(Ts, f64)>,
    pub fills: Vec<Fill>,
    pub events: u64,
}

/// A strategy's view of the world and its way to act on it.
pub struct Ctx<'a> {
    now: Ts,
    interval: Interval,
    instruments: Vec<Instrument>,
    series: Vec<&'a [Bar]>,
    /// How many of each instrument's bars have come.
    seen: Vec<usize>,
    traded: Vec<InstrumentId>,
    portfolio: Portfolio,
    venue: SimVenue,
    config: Config,
    next_order: u64,
}

impl<'a> Ctx<'a> {
    fn new(setup: &Setup<'a>) -> Result<Ctx<'a>, String> {
        let n = setup.instruments.len();
        if setup.series.len() != n {
            return Err(format!("{n} instruments but {} series", setup.series.len()));
        }
        if let Some((i, _)) =
            (setup.instruments.iter().enumerate()).find(|(i, inst)| inst.id.index() != *i)
        {
            return Err(format!(
                "instrument {i} has id {}",
                setup.instruments[i].id.0
            ));
        }
        if let Some(bad) = setup
            .traded
            .iter()
            .chain(setup.fx.iter().map(|(_, id)| id))
            .find(|id| id.index() >= n)
        {
            return Err(format!("no instrument {}", bad.0));
        }
        // Each instrument's first open, for the account to start from: positions are empty
        // until it has come, but an FX rate is needed from the start.
        let first: Vec<Price> = (setup.series.iter())
            .map(|bars| bars.first().map_or(Price::ZERO, |bar| bar.open))
            .collect();
        if let Some((currency, _)) = setup.fx.iter().find(|(_, id)| first[id.index()].is_zero()) {
            return Err(format!(
                "no {currency}/{} bars in the range",
                setup.config.base
            ));
        }
        let cash = Money::from_f64(setup.config.cash);
        let portfolio = Portfolio::new(
            &setup.instruments,
            &setup.config.base,
            cash,
            &setup.fx,
            &first,
        )?;
        Ok(Ctx {
            now: 0,
            interval: setup.interval,
            instruments: setup.instruments.clone(),
            series: setup.series.clone(),
            seen: vec![0; n],
            traded: setup.traded.clone(),
            portfolio,
            venue: SimVenue::new(n, setup.config.slippage_ticks, setup.config.fees),
            config: setup.config.clone(),
            next_order: 0,
        })
    }

    /// The close time of the bar being handled.
    pub fn now(&self) -> Ts {
        self.now
    }

    pub fn interval(&self) -> Interval {
        self.interval
    }

    pub fn instrument(&self, id: InstrumentId) -> &Instrument {
        &self.instruments[id.index()]
    }

    pub fn instruments(&self) -> &[Instrument] {
        &self.instruments
    }

    /// The instruments to trade.
    pub fn traded(&self) -> &[InstrumentId] {
        &self.traded
    }

    /// `id`'s bars up to the one that closed last: never one from the future.
    pub fn bars(&self, id: InstrumentId) -> &'a [Bar] {
        &self.series[id.index()][..self.seen[id.index()]]
    }

    pub fn position(&self, id: InstrumentId) -> Qty {
        self.portfolio.position(id).qty
    }

    /// The average price of `id`'s open position.
    pub fn entry(&self, id: InstrumentId) -> Price {
        self.portfolio.position(id).avg
    }

    pub fn cash(&self, currency: &str) -> Money {
        self.portfolio.cash(currency)
    }

    /// Cash and positions at their last prices, in the base currency.
    pub fn equity(&self) -> f64 {
        self.portfolio.equity()
    }

    pub fn open_orders(&self, id: InstrumentId) -> &[Order] {
        self.venue.open(id)
    }

    /// Whether order `id` was still open.
    pub fn cancel(&mut self, id: OrderId) -> bool {
        self.venue.cancel(id)
    }

    /// Places an order, if the risk limits allow it. Quantities round down to the lot, and
    /// limit and stop prices to the tick. It can fill from the next bar of `inst` on.
    pub fn submit(
        &mut self,
        inst: InstrumentId,
        side: Side,
        qty: Qty,
        kind: OrderKind,
    ) -> Result<OrderId, Reject> {
        let i = inst.index();
        let instrument = &self.instruments[i];
        let qty = match self.config.fractional {
            true => qty.abs(),
            false => qty.abs().floor_to(instrument.lot),
        };
        if qty.is_zero() {
            return Err(Reject::ZeroQty);
        }
        if self.seen[i] == 0 {
            return Err(Reject::NoPrice);
        }
        let kind = match kind {
            OrderKind::Market => OrderKind::Market,
            OrderKind::Limit(price) => OrderKind::Limit(price.round_to(instrument.tick)),
            OrderKind::Stop(price) => OrderKind::Stop(price.round_to(instrument.tick)),
        };
        let limits = self.config.limits;
        let held = self.position(inst) + self.venue.pending(inst);
        let after = held + Qty(qty.0 * side.sign());
        if !limits.allow_short && after.0 < 0 {
            return Err(Reject::Short);
        }
        let value = self.portfolio.exposure(inst, qty);
        if value > limits.max_order_value {
            return Err(Reject::OrderValue(value));
        }
        let before: f64 = (0..self.instruments.len())
            .map(|j| {
                let id = InstrumentId(j as u32);
                self.portfolio
                    .exposure(id, self.position(id) + self.venue.pending(id))
            })
            .sum();
        let gross =
            before - self.portfolio.exposure(inst, held) + self.portfolio.exposure(inst, after);
        let equity = self.equity();
        // Orders that lower exposure always pass, so a position can be cut after prices moved.
        if gross > before && gross > limits.max_leverage * equity * (1.0 + 1e-9) {
            return Err(Reject::Leverage { gross, equity });
        }
        self.next_order += 1;
        let id = OrderId(self.next_order);
        self.venue.submit(Order {
            id,
            inst,
            side,
            qty,
            kind,
            ts: self.now,
        });
        Ok(id)
    }

    /// A market order that takes `id`'s position, with what's already ordered, to `weight` of
    /// equity: 0.25 for a quarter long, -0.25 short, 0 flat. `None` if it's there already.
    pub fn target_weight(
        &mut self,
        id: InstrumentId,
        weight: f64,
    ) -> Result<Option<OrderId>, Reject> {
        let unit = self.portfolio.exposure(id, Qty(SCALE));
        if self.seen[id.index()] == 0 || unit == 0.0 {
            return Err(Reject::NoPrice);
        }
        let target = Qty::from_f64(weight * self.equity() / unit);
        let target = match self.config.fractional {
            true => target,
            false => target.floor_to(self.instruments[id.index()].lot),
        };
        let diff = target - self.position(id) - self.venue.pending(id);
        if diff.is_zero() {
            return Ok(None);
        }
        let side = if diff.0 > 0 { Side::Buy } else { Side::Sell };
        match self.submit(id, side, diff, OrderKind::Market) {
            Err(Reject::ZeroQty) => Ok(None),
            placed => placed.map(Some),
        }
    }
}

pub struct Engine<'a, S> {
    strategy: S,
    ctx: Ctx<'a>,
    fills: Vec<Fill>,
    equity: Vec<(Ts, f64)>,
    /// Equity points with a position open.
    exposed: u64,
    events: u64,
}

impl<'a, S: Strategy> Engine<'a, S> {
    pub fn new(mut strategy: S, setup: &Setup<'a>) -> Result<Engine<'a, S>, String> {
        let mut ctx = Ctx::new(setup)?;
        strategy.on_start(&mut ctx);
        Ok(Engine {
            strategy,
            ctx,
            fills: Vec::new(),
            equity: Vec::new(),
            exposed: 0,
            events: 0,
        })
    }

    /// Handles one event. Events must come in time order.
    pub fn on_event(&mut self, event: Event) {
        let Event::Bar { id, ts, bar } = event;
        if self.events == 0 {
            self.equity.push((ts, self.ctx.equity())); // Where it started.
        } else if ts != self.ctx.now {
            self.sample(); // Every event of the last moment is in.
        }
        self.events += 1;
        self.ctx.now = ts;
        let i = id.index();
        self.ctx.seen[i] += 1;
        debug_assert_eq!(self.ctx.series[i].get(self.ctx.seen[i] - 1), Some(&bar));

        // Orders placed on earlier bars fill on this one, before the strategy sees it.
        let start = self.fills.len();
        self.ctx
            .venue
            .on_bar(&self.ctx.instruments[i], &bar, &mut self.fills);
        for k in start..self.fills.len() {
            let fill = self.fills[k];
            self.ctx.portfolio.apply(&fill);
            self.strategy.on_fill(&mut self.ctx, &fill);
        }
        self.ctx.portfolio.mark(id, bar.close);
        self.strategy.on_bar(&mut self.ctx, id, &bar);
    }

    fn sample(&mut self) {
        self.equity.push((self.ctx.now, self.ctx.equity()));
        self.exposed += u64::from(self.ctx.portfolio.exposed());
    }

    pub fn strategy(&self) -> &S {
        &self.strategy
    }

    pub fn finish(mut self) -> Report {
        if self.events > 0 {
            self.sample();
        }
        let portfolio = &self.ctx.portfolio;
        let points = self.equity.len().saturating_sub(1).max(1);
        let metrics = stats::metrics(
            &self.equity,
            &Activity {
                trades: &portfolio.trades,
                fees: portfolio.fees,
                traded: portfolio.traded,
                exposure: self.exposed as f64 / points as f64,
            },
        );
        Report {
            metrics,
            equity: self.equity,
            fills: self.fills,
            events: self.events,
        }
    }
}

/// Runs `strategy` over `setup`'s bars.
pub fn backtest<S: Strategy>(strategy: S, setup: &Setup) -> Result<Report, String> {
    let mut engine = Engine::new(strategy, setup)?;
    for event in Replay::new(&setup.series, setup.interval) {
        engine.on_event(event);
    }
    Ok(engine.finish())
}

#[cfg(test)]
mod tests {
    use quantika_core::AssetClass;
    use quantika_core::time::DAY;

    use super::*;

    fn instrument(id: u32, symbol: &str, currency: &str) -> Instrument {
        Instrument {
            id: InstrumentId(id),
            symbol: symbol.into(),
            venue: "test".into(),
            asset_class: AssetClass::Equity,
            currency: currency.into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: symbol.into(),
        }
    }

    fn bars(ohlc: &[(f64, f64, f64, f64)]) -> Vec<Bar> {
        (ohlc.iter().enumerate())
            .map(|(day, &(o, h, l, c))| Bar {
                ts: day as Ts * DAY,
                open: Price::from_f64(o),
                high: Price::from_f64(h),
                low: Price::from_f64(l),
                close: Price::from_f64(c),
                volume: Qty::ZERO,
            })
            .collect()
    }

    fn setup<'a>(series: Vec<&'a [Bar]>, config: Config) -> Setup<'a> {
        let instruments: Vec<_> = (0..series.len())
            .map(|i| instrument(i as u32, &format!("S{i}"), "USD"))
            .collect();
        Setup {
            traded: instruments.iter().map(|i| i.id).collect(),
            instruments,
            series,
            interval: Interval::D1,
            fx: Vec::new(),
            config,
        }
    }

    /// Runs `on_bar` as a strategy.
    struct Script<F>(F);

    impl<F: FnMut(&mut Ctx, InstrumentId, &Bar)> Strategy for Script<F> {
        fn on_bar(&mut self, ctx: &mut Ctx, id: InstrumentId, bar: &Bar) {
            (self.0)(ctx, id, bar);
        }
    }

    #[test]
    fn a_market_buy_fills_at_the_next_open_with_exact_cash_and_fees() {
        let series = bars(&[
            (100.0, 101.0, 99.0, 100.0),
            (101.0, 103.0, 100.0, 102.0),
            (102.0, 106.0, 101.0, 105.0),
        ]);
        let config = Config {
            cash: 10_000.0,
            fees: Fees {
                bps: 10.0,
                per_unit: 0.0,
                min: 0.0,
            },
            ..Config::default()
        };
        let mut placed = None;
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            if ctx.bars(id).len() == 1 {
                placed = Some(ctx.submit(id, Side::Buy, Qty::from_f64(10.5), OrderKind::Market));
            }
        });
        let report = backtest(script, &setup(vec![&series], config)).unwrap();
        assert_eq!(placed, Some(Ok(OrderId(1))));
        let fill = report.fills[0];
        assert_eq!(
            (fill.ts, fill.price.to_f64(), fill.qty.to_f64()),
            (DAY, 101.0, 10.0),
            "rounded down to the lot"
        );
        assert_eq!(fill.fee.to_f64(), 1.01, "10 bps of 1,010");
        // Cash 10,000 − 1,010 − 1.01, plus 10 at the last close of 105.
        assert_eq!(report.equity.last().unwrap().1, 10_038.99);
        let points: Vec<_> = report.equity.iter().map(|(ts, _)| ts / DAY).collect();
        assert_eq!(points, [1, 1, 2, 3], "the start, then after each close");
        assert_eq!(report.events, 3);
    }

    #[test]
    fn strategies_never_see_a_bar_before_it_closes_and_runs_repeat_exactly() {
        let a: Vec<Bar> = bars(
            &(0..200)
                .map(|i| {
                    let x = 100.0 + (i as f64 * 0.7).sin() * 10.0;
                    (x, x + 1.0, x - 1.0, x + 0.5)
                })
                .collect::<Vec<_>>(),
        );
        let b: Vec<Bar> = a[50..]
            .iter()
            .map(|bar| Bar {
                ts: bar.ts + DAY / 2,
                ..*bar
            })
            .collect();
        let run = || {
            let script = Script(|ctx: &mut Ctx, id, bar: &Bar| {
                let seen = ctx.bars(id);
                assert_eq!(seen.last(), Some(bar));
                assert_eq!(bar.ts + ctx.interval().nanos(), ctx.now());
                let weight = if seen.len() % 7 < 3 { 0.4 } else { 0.0 };
                ctx.target_weight(id, weight).unwrap();
            });
            backtest(script, &setup(vec![&a, &b], Config::default())).unwrap()
        };
        let (first, second) = (run(), run());
        assert!(!first.fills.is_empty());
        assert_eq!(first, second);
    }

    #[test]
    fn risk_limits_turn_orders_down() {
        let series = bars(&[(100.0, 100.0, 100.0, 100.0), (100.0, 100.0, 100.0, 100.0)]);
        let mut results = Vec::new();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            if ctx.bars(id).len() == 1 {
                results.push(ctx.submit(id, Side::Sell, Qty::from_f64(1.0), OrderKind::Market));
                results.push(ctx.submit(id, Side::Buy, Qty::from_f64(1001.0), OrderKind::Market));
                results.push(ctx.submit(id, Side::Buy, Qty::from_f64(0.5), OrderKind::Market));
                results.push(ctx.submit(id, Side::Buy, Qty::from_f64(600.0), OrderKind::Market));
                results.push(ctx.submit(id, Side::Buy, Qty::from_f64(600.0), OrderKind::Market));
                results.push(ctx.submit(id, Side::Sell, Qty::from_f64(600.0), OrderKind::Market));
            }
        });
        backtest(script, &setup(vec![&series], Config::default())).unwrap();
        let leverage = Reject::Leverage {
            gross: 120_000.0,
            equity: 100_000.0,
        };
        assert_eq!(
            results,
            [
                Err(Reject::Short),
                Err(Reject::Leverage {
                    gross: 100_100.0,
                    equity: 100_000.0
                }),
                Err(Reject::ZeroQty),
                Ok(OrderId(1)),
                Err(leverage),
                Ok(OrderId(2))
            ]
        );
    }

    #[test]
    fn fractional_buy_and_hold_is_exact() {
        let series = bars(&[
            (50.0, 51.0, 49.0, 50.5),
            (50.25, 52.0, 50.0, 51.75),
            (51.0, 60.0, 50.0, 57.125),
        ]);
        let config = Config {
            fractional: true,
            ..Config::default()
        };
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            if ctx.bars(id).len() == 1 {
                ctx.target_weight(id, 1.0).unwrap();
            }
        });
        let report = backtest(script, &setup(vec![&series], config)).unwrap();
        // Sized at the first close, 50.5, filled at the next open, 50.25: the rest stays cash.
        let qty = Qty::from_f64(100_000.0 / 50.5);
        let cash =
            Money::from_f64(100_000.0) - quantika_core::notional(Price::from_f64(50.25), qty, 1);
        let held = quantika_core::notional(Price::from_f64(57.125), qty, 1);
        assert_eq!(report.fills[0].qty, qty);
        assert_eq!(report.equity.last().unwrap().1, (cash + held).to_f64());
    }

    #[test]
    fn foreign_instruments_need_their_rate() {
        let series = bars(&[(1.0, 1.0, 1.0, 1.0)]);
        let mut s = setup(vec![&series, &series], Config::default());
        s.instruments[0].currency = "EUR".into();
        assert!(Engine::new(Script(|_: &mut Ctx, _, _: &Bar| {}), &s).is_err());
        s.fx = vec![("EUR".into(), InstrumentId(1))];
        assert!(Engine::new(Script(|_: &mut Ctx, _, _: &Bar| {}), &s).is_ok());
    }
}
