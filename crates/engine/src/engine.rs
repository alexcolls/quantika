//! The engine: one loop that takes events in time order, fills orders, keeps the account and
//! runs the strategy. A backtest feeds it a [`Replay`], and a live run a channel's events,
//! through the same [`Engine::on_event`].

use std::borrow::Cow;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use quantika_core::num::SCALE;
use quantika_core::time::now;
use quantika_core::{
    Bar, Event, Fill, Instrument, InstrumentId, Interval, Money, Order, OrderId, OrderKind, Price,
    Qty, Quote, Side, Trade, Ts,
};

use crate::portfolio::Portfolio;
use crate::replay::{Merge, Replay};
use crate::risk::{Halt, Limits, Reject};
use crate::sim::{Fees, SimVenue};
use crate::stats::{self, Activity};

/// What a strategy reacts to. Everything it does goes through the [`Ctx`].
pub trait Strategy {
    fn on_start(&mut self, _ctx: &mut Ctx) {}
    /// Bar `bar` of `id` has closed: `ctx.now()` is its close.
    fn on_bar(&mut self, ctx: &mut Ctx, id: InstrumentId, bar: &Bar);
    /// A new best bid and offer of `id`: live, or replayed from recorded ticks.
    fn on_quote(&mut self, _ctx: &mut Ctx, _id: InstrumentId, _quote: &Quote) {}
    /// A trade on `id`'s market: live, or replayed from recorded ticks.
    fn on_trade(&mut self, _ctx: &mut Ctx, _id: InstrumentId, _trade: &Trade) {}
    fn on_fill(&mut self, _ctx: &mut Ctx, _fill: &Fill) {}
}

/// Where a live run's orders go: a venue's connection. What becomes of them comes back as
/// [`Event::Fill`] and [`Event::Closed`]. Backtests and paper runs have none: the simulator
/// fills their orders.
pub trait Venue {
    fn submit(&mut self, order: &Order, instrument: &Instrument);
    fn cancel(&mut self, order: &Order, instrument: &Instrument);
    /// What the account holds, read since the last call: one for each [`Event::Account`] the
    /// venue sends.
    fn account(&mut self) -> Option<Account> {
        None
    }
}

/// What a live venue's account holds, which the run takes as its own, all at once: as it
/// starts, and after a reconnect, when order updates may have been missed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account {
    /// Cash in the base currency, as the engine counts it: less what its positions cost, so
    /// that with them at their last prices it makes the account's equity.
    pub cash: Money,
    /// Each traded instrument's position, and its average price, if the venue keeps one:
    /// spot doesn't. Without one, an unchanged position keeps the run's, and another takes the
    /// last price.
    pub held: Vec<(InstrumentId, Qty, Option<Price>)>,
    /// What is left of each of the run's orders the venue was asked after, as fills may have
    /// been missed: nothing once one has closed.
    pub orders: Vec<(OrderId, Qty)>,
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
    /// With `Some`, the simulator fills orders on quotes and trades, from this long after
    /// they're placed, instead of on the bars after them.
    pub tick_latency: Option<Ts>,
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
            tick_latency: None,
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
    /// Each closed trade's PnL, after its share of the fees to open and close it, as a share of
    /// the equity when its position opened.
    pub trade_returns: Vec<f64>,
    pub events: u64,
    /// Why the run stopped trading, if its limits stopped it.
    pub halted: Option<Halt>,
}

/// A strategy's view of the world and its way to act on it.
pub struct Ctx<'a> {
    now: Ts,
    interval: Interval,
    instruments: Vec<Instrument>,
    /// Each instrument's bars: the setup's, borrowed, and copied once live bars come after them.
    series: Vec<Cow<'a, [Bar]>>,
    /// How many of each instrument's bars have come.
    seen: Vec<usize>,
    quotes: Vec<Quote>,
    traded: Vec<InstrumentId>,
    portfolio: Portfolio,
    /// The open orders, which it also fills when there is no live venue.
    venue: SimVenue,
    live: Option<Box<dyn Venue>>,
    /// While true, orders are turned down: the strategy is catching up on history.
    warming: bool,
    /// Once set, the strategy's orders are turned down for good.
    halted: Option<Halt>,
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
            series: setup
                .series
                .iter()
                .map(|bars| Cow::Borrowed(*bars))
                .collect(),
            seen: vec![0; n],
            quotes: vec![Quote::default(); n],
            traded: setup.traded.clone(),
            portfolio,
            venue: SimVenue::new(n, setup.config.slippage_ticks, setup.config.fees),
            live: None,
            warming: false,
            halted: None,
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
    pub fn bars(&self, id: InstrumentId) -> &[Bar] {
        &self.series[id.index()][..self.seen[id.index()]]
    }

    /// `id`'s last best bid and offer, once a live feed has sent one.
    pub fn quote(&self, id: InstrumentId) -> Option<Quote> {
        Some(self.quotes[id.index()]).filter(|quote| quote.ts != 0)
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

    /// The equity orders are sized on and the leverage limit applies to: within the budget.
    fn trading_equity(&self) -> f64 {
        self.equity().min(self.config.limits.budget)
    }

    /// Why the run stopped trading, once its limits have stopped it.
    pub fn halted(&self) -> Option<Halt> {
        self.halted
    }

    /// Whether it is catching up on history, when orders are turned down.
    pub fn warming(&self) -> bool {
        self.warming
    }

    pub fn open_orders(&self, id: InstrumentId) -> &[Order] {
        self.venue.open(id)
    }

    /// Whether order `id` was still open. A live venue is asked to cancel it, and it stays open
    /// until the venue says it's gone, as it may fill first.
    pub fn cancel(&mut self, id: OrderId) -> bool {
        let Some(live) = &mut self.live else {
            return self.venue.cancel(id);
        };
        match self.venue.find(id) {
            Some(order) => {
                live.cancel(order, &self.instruments[order.inst.index()]);
                true
            }
            None => false,
        }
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
        if self.warming {
            return Err(Reject::WarmingUp);
        }
        if self.halted.is_some() {
            return Err(Reject::Halted);
        }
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
        // Orders that lower exposure always pass, so a position can be cut after prices moved:
        // only the rest need the gross over every instrument.
        let added = self.portfolio.exposure(inst, after) - self.portfolio.exposure(inst, held);
        if added > 0.0 {
            let before: f64 = (0..self.instruments.len())
                .map(|j| {
                    let id = InstrumentId(j as u32);
                    self.portfolio
                        .exposure(id, self.position(id) + self.venue.pending(id))
                })
                .sum();
            let gross = before + added;
            let equity = self.trading_equity();
            if gross > limits.max_leverage * equity * (1.0 + 1e-9) {
                return Err(Reject::Leverage { gross, equity });
            }
        }
        Ok(self.place(inst, side, qty, kind))
    }

    /// Sends an order on, past the checks.
    fn place(&mut self, inst: InstrumentId, side: Side, qty: Qty, kind: OrderKind) -> OrderId {
        self.next_order += 1;
        let order = Order {
            id: OrderId(self.next_order),
            inst,
            side,
            qty,
            kind,
            ts: self.now,
        };
        if let Some(live) = &mut self.live {
            live.submit(&order, &self.instruments[inst.index()]);
        }
        self.venue.submit(order);
        order.id
    }

    /// What of `id`'s position an order can close: all of it, or what fills whole lots.
    fn closable(&self, id: InstrumentId) -> Qty {
        let qty = self.position(id).abs();
        match self.config.fractional {
            true => qty,
            false => qty.floor_to(self.instruments[id.index()].lot),
        }
    }

    /// Cancels `id`'s open orders, and once none is left, closes its position at market.
    fn close(&mut self, id: InstrumentId) {
        let open: Vec<OrderId> = self.venue.open(id).iter().map(|order| order.id).collect();
        for order in open {
            self.cancel(order);
        }
        let qty = self.closable(id);
        if self.venue.open(id).is_empty() && !qty.is_zero() {
            let side = if self.position(id).0 > 0 {
                Side::Sell
            } else {
                Side::Buy
            };
            self.place(id, side, qty, OrderKind::Market);
        }
    }

    /// Whether the run has stopped trading, with nothing left open or to close.
    fn stopped(&self) -> bool {
        match self.halted {
            None => false,
            Some(Halt::Holdings { .. }) => true,
            Some(Halt::Drawdown { .. }) => (self.traded.iter())
                .all(|&id| self.venue.open(id).is_empty() && self.closable(id).is_zero()),
        }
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
        let target = Qty::from_f64(weight * self.trading_equity() / unit);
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
    /// The close time of the last bar: equity is sampled when it moves on.
    moment: Option<Ts>,
    /// Equity points with a position open.
    exposed: u64,
    events: u64,
    /// The best equity since the run started trading, for its drawdown limit.
    peak: Option<f64>,
    /// Whether a live venue has given the account yet.
    accounted: bool,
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
            moment: None,
            exposed: 0,
            events: 0,
            peak: None,
            accounted: false,
        })
    }

    /// Handles one event. Events must come in time order.
    pub fn on_event(&mut self, event: Event) {
        self.events += 1;
        self.ctx.now = event.ts();
        match event {
            Event::Bar { id, ts, bar } => self.on_bar(id, ts, bar),
            Event::Quote { id, quote } => {
                self.ctx.quotes[id.index()] = quote;
                if let Some(latency) = self.tick_fills() {
                    let start = self.fills.len();
                    let instrument = &self.ctx.instruments[id.index()];
                    (self.ctx.venue).on_quote(
                        instrument,
                        &quote,
                        self.ctx.now,
                        latency,
                        &mut self.fills,
                    );
                    self.settle(start);
                }
                self.strategy.on_quote(&mut self.ctx, id, &quote);
            }
            Event::Trade { id, trade } => {
                self.ctx.portfolio.mark(id, trade.price);
                if let Some(latency) = self.tick_fills() {
                    let start = self.fills.len();
                    let quoted = self.ctx.quote(id).is_some();
                    let instrument = &self.ctx.instruments[id.index()];
                    if !quoted {
                        let (now, fills) = (self.ctx.now, &mut self.fills);
                        (self.ctx.venue).on_bare_trade(instrument, &trade, now, latency, fills);
                    }
                    (self.ctx.venue).on_trade(instrument, &trade, self.ctx.now, &mut self.fills);
                    self.settle(start);
                }
                self.strategy.on_trade(&mut self.ctx, id, &trade);
            }
            Event::Fill(fill) => {
                self.ctx.venue.filled(&fill);
                self.fills.push(fill);
                self.ctx.portfolio.apply(&fill);
                self.strategy.on_fill(&mut self.ctx, &fill);
            }
            Event::Closed { order, .. } => {
                self.ctx.venue.cancel(order);
            }
            Event::Account { .. } => {
                if let Some(account) = self.ctx.live.as_mut().and_then(|venue| venue.account()) {
                    self.ctx.portfolio.set_cash(account.cash);
                    for (id, qty, avg) in account.held {
                        self.ctx.portfolio.hold(id, qty, avg);
                    }
                    for (order, left) in account.orders {
                        self.ctx.venue.left(order, left);
                    }
                }
            }
            Event::Transfer { amount, .. } => {
                let cash = self.ctx.cash(&self.ctx.config.base) + amount;
                self.ctx.portfolio.set_cash(cash);
                // Not the run's gain or loss: its best moves with it.
                if let Some(peak) = &mut self.peak {
                    *peak += amount.to_f64();
                }
            }
        }
        self.guard(event);
    }

    /// Holds the run to its limits after `event`: to what it may hold on the first account a
    /// live venue gives, and to its drawdown limit throughout. Stopped by the latter, it closes
    /// its positions, and again on each of their bars while any is left, as the venue may have
    /// turned an order down.
    fn guard(&mut self, event: Event) {
        if self.ctx.warming {
            return;
        }
        match (self.ctx.halted, event) {
            (Some(Halt::Drawdown { .. }), Event::Bar { id, .. })
                if self.ctx.traded.contains(&id) =>
            {
                return self.ctx.close(id);
            }
            (Some(_), _) => return,
            (None, Event::Account { .. }) if !self.accounted => {
                self.accounted = true;
                let ctx = &self.ctx;
                let gross: f64 = (ctx.traded.iter())
                    .map(|&id| ctx.portfolio.exposure(id, ctx.position(id)))
                    .sum();
                let allowed = ctx.config.limits.max_leverage * ctx.trading_equity();
                if gross > allowed * (1.0 + 1e-9) {
                    self.ctx.halted = Some(Halt::Holdings { gross, allowed });
                    return;
                }
                self.peak = None; // The account's equity is where it starts.
            }
            _ => {}
        }
        let max = self.ctx.config.limits.max_drawdown;
        if max.is_finite() {
            let equity = self.ctx.equity();
            let peak = *self
                .peak
                .insert(self.peak.map_or(equity, |peak| peak.max(equity)));
            if peak - equity >= max {
                self.ctx.halted = Some(Halt::Drawdown { peak, equity });
                for k in 0..self.ctx.traded.len() {
                    let id = self.ctx.traded[k];
                    self.ctx.close(id);
                }
            }
        }
    }

    fn on_bar(&mut self, id: InstrumentId, ts: Ts, bar: Bar) {
        let i = id.index();
        if self.ctx.seen[i] == self.ctx.series[i].len() {
            // A live bar, past the history. One the history has already is dropped.
            if (self.ctx.series[i].last()).is_some_and(|last| last.ts >= bar.ts) {
                return;
            }
            self.ctx.series[i].to_mut().push(bar);
        }
        match self.moment {
            None => self.equity.push((ts, self.ctx.equity())), // Where it started.
            Some(moment) if moment != ts => self.sample(),     // Every event of the last one is in.
            Some(_) => {}
        }
        self.moment = Some(ts);
        self.ctx.seen[i] += 1;
        debug_assert_eq!(self.ctx.series[i].get(self.ctx.seen[i] - 1), Some(&bar));

        if self.ctx.live.is_none() && self.ctx.config.tick_latency.is_none() {
            // Orders placed on earlier bars fill on this one, before the strategy sees it.
            let start = self.fills.len();
            self.ctx
                .venue
                .on_bar(&self.ctx.instruments[i], &bar, &mut self.fills);
            self.settle(start);
        }
        self.ctx.portfolio.mark(id, bar.close);
        self.strategy.on_bar(&mut self.ctx, id, &bar);
    }

    /// The latency the simulator fills orders on ticks with, if it does.
    fn tick_fills(&self) -> Option<Ts> {
        self.ctx
            .config
            .tick_latency
            .filter(|_| self.ctx.live.is_none())
    }

    /// Books the simulator's fills from `start` on, and tells the strategy of each.
    fn settle(&mut self, start: usize) {
        for k in start..self.fills.len() {
            let fill = self.fills[k];
            self.ctx.portfolio.apply(&fill);
            self.strategy.on_fill(&mut self.ctx, &fill);
        }
    }

    fn sample(&mut self) {
        if let Some(moment) = self.moment {
            self.equity.push((moment, self.ctx.equity()));
            self.exposed += u64::from(self.ctx.portfolio.exposed());
        }
    }

    /// Runs `events` through so the strategy's indicators are ready, without letting it trade:
    /// its orders are turned down with [`Reject::WarmingUp`], and the report starts after.
    pub fn warm_up(&mut self, events: impl Iterator<Item = Event>) {
        self.ctx.warming = true;
        events.for_each(|event| self.on_event(event));
        self.ctx.warming = false;
        self.equity.clear();
        self.moment = None;
        self.exposed = 0;
        self.events = 0;
    }

    pub fn strategy(&self) -> &S {
        &self.strategy
    }

    pub fn finish(mut self) -> Report {
        self.sample();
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
            trade_returns: self.ctx.portfolio.trade_returns,
            events: self.events,
            halted: self.ctx.halted,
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

/// Runs `strategy` over recorded ticks: warmed up on `setup`'s bars that closed by `from`, then
/// through the rest of its bars and `ticks`, each instrument's events in time order, merged,
/// with orders filled on the ticks unless `setup` says otherwise.
pub fn replay<'t, S: Strategy>(
    strategy: S,
    setup: &Setup,
    from: Ts,
    ticks: Vec<Box<dyn Iterator<Item = Event> + 't>>,
) -> Result<Report, String> {
    let mut engine = Engine::new(strategy, setup)?;
    let length = setup.interval.nanos();
    let (warm, rest): (Vec<&[Bar]>, Vec<&[Bar]>) = (setup.series.iter())
        .map(|bars| bars.split_at(bars.partition_point(|bar| bar.ts + length <= from)))
        .unzip();
    engine.warm_up(Replay::new(&warm, setup.interval));
    let mut sources: Vec<Box<dyn Iterator<Item = Event> + '_>> =
        vec![Box::new(Replay::new(&rest, setup.interval))];
    sources.extend(ticks);
    for event in Merge::new(sources) {
        engine.on_event(event);
    }
    Ok(engine.finish())
}

/// Sees the account after each event of a live run, and every quarter second with none. The
/// run ends when it returns false.
pub type Watch<'w> = Box<dyn FnMut(&Ctx, Option<&Event>) -> bool + 'w>;

/// What a live run takes.
pub struct Live<'w> {
    /// Market events and the venue's reports, as they come.
    pub events: Receiver<Event>,
    /// Where orders go. With none, the simulator fills them, as in a backtest: paper trading.
    pub venue: Option<Box<dyn Venue>>,
    /// The run also ends when the events stop.
    pub watch: Watch<'w>,
}

/// Runs `strategy` on live events, once it has warmed up on `setup`'s bars. A bar that a newer
/// one has replaced by the time it comes, as when a feed catches up after reconnecting, updates
/// the strategy's view, but its orders are turned down as while warming up: they would go out
/// at today's prices on yesterday's news. The run also ends once its limits have stopped it
/// trading, with nothing left open or to close.
pub fn live<S: Strategy>(strategy: S, setup: &Setup, mut live: Live) -> Result<Report, String> {
    let mut engine = Engine::new(strategy, setup)?;
    engine.warm_up(Replay::new(&setup.series, setup.interval));
    engine.ctx.live = live.venue;
    if engine.ctx.live.is_none() {
        // Paper runs fill on the live quotes and trades, as a replay of their ticks does.
        engine.ctx.config.tick_latency.get_or_insert(0);
    }
    loop {
        let event = match live.events.recv_timeout(Duration::from_millis(250)) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(event) = event {
            let step = setup.interval.nanos();
            engine.ctx.warming = matches!(event, Event::Bar { ts, .. } if ts + step <= now());
            engine.on_event(event);
            engine.ctx.warming = false;
        }
        if !(live.watch)(&engine.ctx, event.as_ref()) || engine.ctx.stopped() {
            break;
        }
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
    fn a_replay_warms_up_on_earlier_bars_then_fills_on_quotes_after_the_latency() {
        let series = bars(&[(100.0, 100.0, 100.0, 100.0); 3]); // Closing on days 1, 2 and 3.
        let config = Config {
            tick_latency: Some(10),
            ..Config::default()
        };
        let mut placed = Vec::new();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            let order = ctx.submit(id, Side::Buy, Qty::from_f64(1.0), OrderKind::Market);
            placed.push((ctx.now() / DAY, order.is_ok()));
        });
        let quote = |ts: Ts, ask: f64| Event::Quote {
            id: InstrumentId(0),
            quote: Quote {
                ts,
                bid: Price::from_f64(ask - 1.0),
                bid_qty: Qty::from_f64(1.0),
                ask: Price::from_f64(ask),
                ask_qty: Qty::from_f64(1.0),
            },
        };
        let ticks = vec![quote(3 * DAY + 5, 101.0), quote(3 * DAY + 10, 102.0)];
        let setup = setup(vec![&series], config);
        let report = replay(script, &setup, 2 * DAY, vec![Box::new(ticks.into_iter())]).unwrap();
        assert_eq!(
            placed,
            [(1, false), (2, false), (3, true)],
            "days 1 and 2 warm it up"
        );
        let fill = report.fills[0];
        assert_eq!(
            (report.fills.len(), fill.ts, fill.price.to_f64()),
            (1, 3 * DAY + 10, 102.0)
        );
        assert_eq!(report.events, 3, "one bar and two quotes after the warm-up");
    }

    #[test]
    fn a_replay_of_trades_alone_fills_on_them() {
        let series = bars(&[(100.0, 100.0, 100.0, 100.0); 3]);
        let config = Config {
            tick_latency: Some(10),
            ..Config::default()
        };
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            let at = |price| OrderKind::Limit(Price::from_f64(price));
            let _ = ctx.submit(id, Side::Buy, Qty::from_f64(1.0), OrderKind::Market);
            let _ = ctx.submit(id, Side::Buy, Qty::from_f64(2.0), at(101.0));
            let _ = ctx.submit(id, Side::Buy, Qty::from_f64(3.0), at(100.5));
        });
        let trade = |ts: Ts, price: f64| Event::Trade {
            id: InstrumentId(0),
            trade: Trade {
                ts,
                price: Price::from_f64(price),
                qty: Qty::from_f64(1.0),
            },
        };
        let ticks = vec![
            trade(3 * DAY + 5, 99.0),   // Before the orders are there.
            trade(3 * DAY + 10, 101.0), // At the 101 limit, with a queue ahead not known.
            trade(3 * DAY + 20, 100.5), // Through it, and at the other.
            trade(3 * DAY + 30, 100.0),
        ];
        let setup = setup(vec![&series], config);
        let report = replay(script, &setup, 2 * DAY, vec![Box::new(ticks.into_iter())]).unwrap();
        let fills: Vec<_> = (report.fills.iter())
            .map(|fill| (fill.ts - 3 * DAY, fill.qty.to_f64(), fill.price.to_f64()))
            .collect();
        assert_eq!(
            fills,
            [(10, 1.0, 101.0), (20, 2.0, 101.0), (30, 3.0, 100.5)]
        );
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
    fn a_budget_sizes_orders_and_caps_what_is_held() {
        let series = bars(&[(100.0, 100.0, 100.0, 100.0); 2]);
        let mut tried = Vec::new();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            if ctx.bars(id).len() == 1 {
                tried.push(ctx.target_weight(id, 1.0));
                let one = ctx.submit(id, Side::Buy, Qty::from_f64(1.0), OrderKind::Market);
                tried.push(one.map(Some));
            }
        });
        let config = Config {
            limits: Limits {
                budget: 10_000.0,
                ..Limits::default()
            },
            ..Config::default()
        };
        let report = backtest(script, &setup(vec![&series], config)).unwrap();
        let leverage = Reject::Leverage {
            gross: 10_100.0,
            equity: 10_000.0,
        };
        assert_eq!(tried, [Ok(Some(OrderId(1))), Err(leverage)]);
        assert_eq!(
            report.fills[0].qty.to_f64(),
            100.0,
            "10,000 of the 100,000, at 100"
        );
    }

    #[test]
    fn a_drawdown_stops_the_run_and_closes_its_positions() {
        let series = bars(&[
            (100.0, 100.0, 100.0, 100.0),
            (100.0, 100.0, 100.0, 100.0),
            (95.0, 95.0, 94.0, 94.0),
            (90.0, 90.0, 89.0, 89.0), // 1,100 below the best: stopped, and closed at the next open.
            (92.0, 93.0, 92.0, 93.0),
        ]);
        let mut limits = Limits {
            budget: 10_000.0,
            max_drawdown: 1_000.0,
            ..Limits::default()
        };
        let mut tried = Vec::new();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| match ctx.bars(id).len() {
            1 => {
                tried.push(ctx.target_weight(id, 1.0).map(|_| ()));
                tried.push(
                    ctx.submit(id, Side::Buy, Qty::from_f64(1.0), OrderKind::Market)
                        .map(|_| ()),
                );
            }
            5 => tried.push(ctx.target_weight(id, 1.0).map(|_| ())),
            _ => {}
        });
        let config = Config {
            limits,
            ..Config::default()
        };
        let report = backtest(script, &setup(vec![&series], config)).unwrap();
        let leverage = Reject::Leverage {
            gross: 10_100.0,
            equity: 10_000.0,
        };
        assert_eq!(tried, [Ok(()), Err(leverage), Err(Reject::Halted)]);
        let fills: Vec<_> = (report.fills.iter())
            .map(|fill| (fill.side, fill.qty.to_f64(), fill.price.to_f64()))
            .collect();
        assert_eq!(
            fills,
            [(Side::Buy, 100.0, 100.0), (Side::Sell, 100.0, 92.0)]
        );
        assert_eq!(
            report.halted,
            Some(Halt::Drawdown {
                peak: 100_000.0,
                equity: 98_900.0
            })
        );
        assert_eq!(report.equity.last().unwrap().1, 99_200.0, "flat since");

        // Without the limits, the same run is never stopped.
        limits = Limits::default();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            let _ = ctx.target_weight(id, 0.1);
        });
        let config = Config {
            limits,
            ..Config::default()
        };
        assert_eq!(
            backtest(script, &setup(vec![&series], config))
                .unwrap()
                .halted,
            None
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

    /// A venue that keeps what it was sent, and has accounts to give, in turn.
    struct Recorder(std::rc::Rc<std::cell::RefCell<Vec<Order>>>, Vec<Account>);

    impl Venue for Recorder {
        fn submit(&mut self, order: &Order, _: &Instrument) {
            self.0.borrow_mut().push(*order);
        }
        fn cancel(&mut self, _: &Order, _: &Instrument) {}
        fn account(&mut self) -> Option<Account> {
            (!self.1.is_empty()).then(|| self.1.remove(0))
        }
    }

    #[test]
    fn live_runs_warm_up_on_history_then_trade_through_their_venue() {
        let history = bars(&[(100.0, 100.0, 100.0, 100.0); 3]);
        // Bars dated with the history are long replaced by newer ones; these close in the
        // future, so none has been.
        const LATER: Ts = 100_000 * DAY;
        let bar = |day: i64, later: Ts| Event::Bar {
            id: InstrumentId(0),
            ts: later + (day + 1) * DAY,
            bar: Bar {
                ts: later + day * DAY,
                ..history[0]
            },
        };
        let fill = |qty: f64| {
            Event::Fill(Fill {
                order: OrderId(1),
                inst: InstrumentId(0),
                ts: LATER + 6 * DAY + 1,
                side: Side::Buy,
                price: Price::from_f64(100.0),
                qty: Qty::from_f64(qty),
                fee: Money::ZERO,
            })
        };
        let (tx, events) = std::sync::mpsc::channel();
        for event in [
            Event::Account { ts: LATER },
            bar(2, 0), // The history's last bar again: dropped.
            bar(3, 0), // Replaced long ago: seen, not traded on.
            bar(4, LATER),
            bar(5, LATER),
            Event::Account {
                ts: LATER + 6 * DAY,
            }, // A reconnect: 50 filled meanwhile.
            fill(100.0),
            bar(6, LATER),
            Event::Trade {
                id: InstrumentId(0),
                trade: Trade {
                    ts: LATER + 7 * DAY + 1,
                    price: Price::from_f64(110.0),
                    qty: Qty::from_f64(1.0),
                },
            },
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);
        let sent = std::rc::Rc::default();
        // The account holds 100 bought at 95, and 40,000 in cash: 50,000 at the last price.
        let account = Account {
            cash: Money::from_f64(40_000.0),
            held: vec![(
                InstrumentId(0),
                Qty::from_f64(100.0),
                Some(Price::from_f64(95.0)),
            )],
            orders: Vec::new(),
        };
        let reconnected = Account {
            cash: Money::from_f64(35_000.0),
            held: vec![(InstrumentId(0), Qty::from_f64(150.0), None)],
            orders: vec![(OrderId(1), Qty::from_f64(100.0))],
        };
        let accounts = vec![account, reconnected];
        let mut tried = Vec::new();
        let script = Script(|ctx: &mut Ctx, id, _: &Bar| {
            tried.push((ctx.bars(id).len(), ctx.target_weight(id, 0.5)));
        });
        let mut watched = 0;
        let report = live(
            script,
            &setup(vec![&history], Config::default()),
            Live {
                events,
                venue: Some(Box::new(Recorder(std::rc::Rc::clone(&sent), accounts))),
                watch: Box::new(|_, _| {
                    watched += 1;
                    true
                }),
            },
        )
        .unwrap();
        let warming = Err(Reject::WarmingUp);
        assert_eq!(
            tried,
            [
                (1, warming),
                (2, warming),
                (3, warming),
                (4, warming),              // Stale.
                (5, Ok(Some(OrderId(1)))), // To 250, half of 50,000, from the 100 held.
                (6, Ok(None)),             // Already ordered.
                (7, Ok(None)),             // Filled, partly while away.
            ]
        );
        let sent = sent.borrow();
        assert_eq!((sent.len(), sent[0].qty), (1, Qty::from_f64(150.0)));
        assert_eq!(report.fills.len(), 1, "the other was missed");
        assert_eq!((report.events, watched), (9, 9));
        assert_eq!(report.equity[0].1, 50_000.0, "from the account's start");
        // 25,000 in cash and 250 marked at the last trade, 110.
        assert_eq!(report.equity.last().unwrap().1, 52_500.0);
    }

    #[test]
    fn a_live_run_refuses_an_account_holding_past_its_budget() {
        let history = bars(&[(100.0, 100.0, 100.0, 100.0)]);
        let (tx, events) = std::sync::mpsc::channel();
        let later = Event::Trade {
            id: InstrumentId(0),
            trade: Trade {
                ts: 100_000 * DAY,
                price: Price::from_f64(100.0),
                qty: Qty::from_f64(1.0),
            },
        };
        for event in [Event::Account { ts: 1 }, later] {
            tx.send(event).unwrap();
        }
        // 100 at 100 is 10,000 of the 11,000 the account has: past a budget of 5,000.
        let account = Account {
            cash: Money::from_f64(1_000.0),
            held: vec![(InstrumentId(0), Qty::from_f64(100.0), None)],
            orders: Vec::new(),
        };
        let accounts = vec![account];
        let sent = std::rc::Rc::default();
        let config = Config {
            limits: Limits {
                budget: 5_000.0,
                ..Limits::default()
            },
            ..Config::default()
        };
        let report = live(
            Script(|ctx: &mut Ctx, id, _: &Bar| {
                let _ = ctx.target_weight(id, 0.0);
            }),
            &setup(vec![&history], config),
            Live {
                events,
                venue: Some(Box::new(Recorder(std::rc::Rc::clone(&sent), accounts))),
                watch: Box::new(|_, _| true),
            },
        )
        .unwrap();
        assert_eq!(
            report.halted,
            Some(Halt::Holdings {
                gross: 10_000.0,
                allowed: 5_000.0
            })
        );
        assert_eq!(report.events, 1, "ended on the account, before the trade");
        assert!(sent.borrow().is_empty(), "nothing sold");
    }

    #[test]
    fn a_live_run_stopped_by_its_drawdown_ends_once_closed() {
        let history = bars(&[(100.0, 100.0, 100.0, 100.0)]);
        const LATER: Ts = 100_000 * DAY;
        let fill = |order: u64, side: Side| {
            Event::Fill(Fill {
                order: OrderId(order),
                inst: InstrumentId(0),
                ts: LATER + 2 * DAY,
                side,
                price: Price::from_f64(if side == Side::Buy { 100.0 } else { 97.0 }),
                qty: Qty::from_f64(500.0),
                fee: Money::ZERO,
            })
        };
        let trade = Event::Trade {
            id: InstrumentId(0),
            trade: Trade {
                ts: LATER + 2 * DAY,
                price: Price::from_f64(97.0),
                qty: Qty::from_f64(1.0),
            },
        };
        let bar = |day: i64| Event::Bar {
            id: InstrumentId(0),
            ts: LATER + (day + 1) * DAY,
            bar: Bar {
                ts: LATER + day * DAY,
                ..history[0]
            },
        };
        let (tx, events) = std::sync::mpsc::channel();
        let after = [
            Event::Account { ts: LATER },
            bar(0),
            fill(1, Side::Buy),
            Event::Transfer {
                ts: LATER + 2 * DAY,
                amount: Money::from_f64(-5_000.0), // Withdrawn: not a loss.
            },
            trade, // 500 at 97 less 500 at 100: 1,500 down, so it sells them.
            fill(2, Side::Sell),
            bar(1), // After it ended.
        ];
        for event in after {
            tx.send(event).unwrap();
        }
        let accounts = vec![Account {
            cash: Money::from_f64(100_000.0),
            ..Account::default()
        }];
        let sent = std::rc::Rc::default();
        let config = Config {
            limits: Limits {
                max_drawdown: 1_000.0,
                ..Limits::default()
            },
            ..Config::default()
        };
        let report = live(
            Script(|ctx: &mut Ctx, id, _: &Bar| {
                let _ = ctx.target_weight(id, 0.5);
            }),
            &setup(vec![&history], config),
            Live {
                events,
                venue: Some(Box::new(Recorder(std::rc::Rc::clone(&sent), accounts))),
                watch: Box::new(|_, _| true),
            },
        )
        .unwrap();
        let sent: Vec<_> = (sent.borrow().iter())
            .map(|order| (order.side, order.qty.to_f64()))
            .collect();
        assert_eq!(sent, [(Side::Buy, 500.0), (Side::Sell, 500.0)]);
        assert_eq!(
            report.halted,
            Some(Halt::Drawdown {
                peak: 95_000.0,
                equity: 93_500.0
            })
        );
        assert_eq!(report.events, 6, "the last bar came after it ended");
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
