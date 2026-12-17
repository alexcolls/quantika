//! The simulated venue: resting orders, filled against the bars that come after them, or
//! against quotes and trades, tick by tick.
//!
//! On ticks, an order reaches the venue a latency after it's placed. A market order then takes
//! the touch: the ask for a buy, the bid for a sell. A stop triggers when the touch reaches it,
//! and takes it. A limit that crosses the touch when it arrives takes the touch too; otherwise
//! it rests in the queue at its price, behind the size shown there, or first if it betters the
//! best price. Trades at its price use up the queue ahead of it, and it fills at its price once
//! that's gone, or once the market trades or quotes through it.
//!
//! ponytail: every order fills whole, whatever the bar's volume or the trades' size, and only
//! the best bid and offer are known, so a limit below the best joins behind all of the size
//! shown once its price becomes the best. Cap fills at the size traded, and keep the depth,
//! when sizes are big enough for that to matter.

use std::collections::HashMap;

use quantika_core::{
    Bar, Fill, Instrument, InstrumentId, Money, Order, OrderId, OrderKind, Price, Qty, Quote, Side,
    Trade, Ts, notional,
};

/// What a fill costs: basis points of its value, plus an amount per unit, at least `min`. In
/// the instrument's currency.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Fees {
    pub bps: f64,
    pub per_unit: f64,
    pub min: f64,
}

impl Fees {
    pub fn of(&self, price: Price, qty: Qty, multiplier: i64) -> Money {
        if self.bps == 0.0 && self.per_unit == 0.0 && self.min == 0.0 {
            return Money::ZERO;
        }
        let value = notional(price, qty, multiplier).abs() * (self.bps / 10_000.0);
        let fee = value + Money::from_f64(self.per_unit * qty.to_f64().abs());
        fee.max(Money::from_f64(self.min))
    }
}

pub struct SimVenue {
    /// Each instrument's resting orders, in the order they came.
    orders: Vec<Vec<Order>>,
    /// Ticks a market or stop order pays past its price.
    slippage_ticks: i64,
    fees: Fees,
    /// On ticks, the size resting ahead of each limit that has reached the venue, at its price.
    /// `UNKNOWN` while its price is below the best, where the book isn't known.
    queue: HashMap<OrderId, i64>,
}

const UNKNOWN: i64 = i64::MAX;

impl SimVenue {
    pub fn new(instruments: usize, slippage_ticks: i64, fees: Fees) -> SimVenue {
        SimVenue {
            orders: vec![Vec::new(); instruments],
            slippage_ticks,
            fees,
            queue: HashMap::new(),
        }
    }

    /// Rests `order` until a bar of its instrument fills it. Takes it as it is: risk checks
    /// come first.
    pub fn submit(&mut self, order: Order) {
        self.orders[order.inst.index()].push(order);
    }

    /// Whether order `id` was resting.
    pub fn cancel(&mut self, id: OrderId) -> bool {
        self.queue.remove(&id);
        for orders in &mut self.orders {
            if let Some(at) = orders.iter().position(|order| order.id == id) {
                orders.remove(at);
                return true;
            }
        }
        false
    }

    pub fn find(&self, id: OrderId) -> Option<&Order> {
        self.orders.iter().flatten().find(|order| order.id == id)
    }

    /// Takes a venue's fill off what is left of its order, which goes once nothing is.
    pub fn filled(&mut self, fill: &Fill) {
        let orders = &mut self.orders[fill.inst.index()];
        if let Some(at) = orders.iter().position(|order| order.id == fill.order) {
            orders[at].qty -= fill.qty;
            if orders[at].qty.0 <= 0 {
                orders.remove(at);
            }
        }
    }

    /// Sets what is left of order `id`, as its venue says, which goes once nothing is.
    pub fn left(&mut self, id: OrderId, qty: Qty) {
        if qty.0 <= 0 {
            self.cancel(id);
        } else if let Some(order) = self.orders.iter_mut().flatten().find(|o| o.id == id) {
            order.qty = qty;
        }
    }

    pub fn open(&self, inst: InstrumentId) -> &[Order] {
        &self.orders[inst.index()]
    }

    /// The quantity resting orders on `inst` would add to its position, buys up and sells down.
    pub fn pending(&self, inst: InstrumentId) -> Qty {
        Qty((self.orders[inst.index()].iter())
            .map(|order| order.qty.0 * order.side.sign())
            .sum())
    }

    /// Fills what `bar` reaches of `instrument`'s resting orders into `fills`: market orders at
    /// its open, then stops, then limits, so when a stop and a limit are both in the bar the
    /// stop is taken to have come first, the worse case.
    pub fn on_bar(&mut self, instrument: &Instrument, bar: &Bar, fills: &mut Vec<Fill>) {
        let orders = &mut self.orders[instrument.id.index()];
        if orders.is_empty() {
            return;
        }
        let slip = Price(instrument.tick.0 * self.slippage_ticks);
        for pass in 0..3 {
            orders.retain(|order| {
                let rank = match order.kind {
                    OrderKind::Market => 0,
                    OrderKind::Stop(_) => 1,
                    OrderKind::Limit(_) => 2,
                };
                if rank != pass {
                    return true;
                }
                let Some(price) = fill_price(order, bar, slip) else {
                    return true;
                };
                fills.push(fill(order, bar.ts, price, self.fees, instrument.multiplier));
                false
            });
        }
    }
}

impl SimVenue {
    /// Fills what `quote` reaches of `instrument`'s orders that have reached the venue by `now`,
    /// `latency` after they were placed.
    pub fn on_quote(
        &mut self,
        instrument: &Instrument,
        quote: &Quote,
        now: Ts,
        latency: Ts,
        fills: &mut Vec<Fill>,
    ) {
        self.touched(instrument, quote, true, now, latency, fills);
    }

    /// Fills, where `instrument`'s only ticks are trades, as in Binance's archives, what `trade`
    /// reaches of its orders: it's the touch on both sides, of a size not known, so a limit
    /// at its price waits to be traded through.
    pub fn on_bare_trade(
        &mut self,
        instrument: &Instrument,
        trade: &Trade,
        now: Ts,
        latency: Ts,
        fills: &mut Vec<Fill>,
    ) {
        let unknown = Qty(UNKNOWN);
        let quote = Quote {
            ts: trade.ts,
            bid: trade.price,
            bid_qty: unknown,
            ask: trade.price,
            ask_qty: unknown,
        };
        self.touched(instrument, &quote, false, now, latency, fills);
    }

    /// Fills what the touch reaches; a limit at the touch is reached if `at_limit`.
    fn touched(
        &mut self,
        instrument: &Instrument,
        quote: &Quote,
        at_limit: bool,
        now: Ts,
        latency: Ts,
        fills: &mut Vec<Fill>,
    ) {
        let orders = &mut self.orders[instrument.id.index()];
        if orders.is_empty() {
            return;
        }
        let slip = Price(instrument.tick.0 * self.slippage_ticks);
        let (queue, fees) = (&mut self.queue, self.fees);
        orders.retain(|order| {
            if order.ts.saturating_add(latency) > now {
                return true; // Still on its way.
            }
            let buy = order.side == Side::Buy;
            // The touch is what the order would take, and the near side where it would rest.
            let (touch, near, shown) = match buy {
                true => (quote.ask, quote.bid, quote.bid_qty),
                false => (quote.bid, quote.ask, quote.ask_qty),
            };
            let worse = |price: Price| if buy { price + slip } else { price - slip };
            let reached = |price: Price| match buy {
                true => touch < price || at_limit && touch == price,
                false => touch > price || at_limit && touch == price,
            };
            let price = match order.kind {
                OrderKind::Market => Some(worse(touch)),
                OrderKind::Stop(stop) => {
                    let triggered = if buy { touch >= stop } else { touch <= stop };
                    triggered.then(|| worse(touch))
                }
                OrderKind::Limit(limit) => {
                    let resting = queue.get(&order.id).copied();
                    match resting {
                        None if reached(limit) => Some(touch),
                        Some(_) if reached(limit) => Some(limit),
                        _ => {
                            let better = if buy { limit > near } else { limit < near };
                            let ahead = match () {
                                _ if better => 0,
                                _ if near == limit => resting.unwrap_or(UNKNOWN).min(shown.0),
                                _ => resting.unwrap_or(UNKNOWN),
                            };
                            queue.insert(order.id, ahead);
                            None
                        }
                    }
                }
            };
            let Some(price) = price else { return true };
            queue.remove(&order.id);
            fills.push(fill(order, now, price, fees, instrument.multiplier));
            false
        });
    }

    /// Fills `instrument`'s resting limits that `trade` uses up the queue ahead of, or trades
    /// through.
    pub fn on_trade(
        &mut self,
        instrument: &Instrument,
        trade: &Trade,
        now: Ts,
        fills: &mut Vec<Fill>,
    ) {
        let orders = &mut self.orders[instrument.id.index()];
        let (queue, fees) = (&mut self.queue, self.fees);
        orders.retain(|order| {
            let (OrderKind::Limit(limit), Some(ahead)) = (order.kind, queue.get_mut(&order.id))
            else {
                return true;
            };
            let through = match order.side {
                Side::Buy => trade.price < limit,
                Side::Sell => trade.price > limit,
            };
            if trade.price == limit && *ahead != UNKNOWN {
                *ahead -= trade.qty.0;
            }
            if !through && *ahead >= 0 {
                return true;
            }
            queue.remove(&order.id);
            fills.push(fill(order, now, limit, fees, instrument.multiplier));
            false
        });
    }
}

fn fill(order: &Order, ts: Ts, price: Price, fees: Fees, multiplier: i64) -> Fill {
    Fill {
        order: order.id,
        inst: order.inst,
        ts,
        side: order.side,
        price,
        qty: order.qty,
        fee: fees.of(price, order.qty, multiplier),
    }
}

/// Where `bar` fills `order`, if it does. A gap past a limit fills at the better open, and past
/// a stop at the worse one.
fn fill_price(order: &Order, bar: &Bar, slip: Price) -> Option<Price> {
    let buy = order.side == Side::Buy;
    let worse = |price: Price| if buy { price + slip } else { price - slip };
    match order.kind {
        OrderKind::Market => Some(worse(bar.open)),
        OrderKind::Limit(limit) if buy => match () {
            _ if bar.open <= limit => Some(bar.open),
            _ if bar.low <= limit => Some(limit),
            _ => None,
        },
        OrderKind::Limit(limit) => match () {
            _ if bar.open >= limit => Some(bar.open),
            _ if bar.high >= limit => Some(limit),
            _ => None,
        },
        OrderKind::Stop(stop) if buy => match () {
            _ if bar.open >= stop => Some(worse(bar.open)),
            _ if bar.high >= stop => Some(worse(stop)),
            _ => None,
        },
        OrderKind::Stop(stop) => match () {
            _ if bar.open <= stop => Some(worse(bar.open)),
            _ if bar.low <= stop => Some(worse(stop)),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use quantika_core::AssetClass;

    use super::*;

    fn p(x: f64) -> Price {
        Price::from_f64(x)
    }

    fn instrument() -> Instrument {
        Instrument {
            id: InstrumentId(0),
            symbol: "X".into(),
            venue: "test".into(),
            asset_class: AssetClass::Equity,
            currency: "USD".into(),
            tick: p(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: "X".into(),
        }
    }

    fn order(id: u64, side: Side, kind: OrderKind) -> Order {
        Order {
            id: OrderId(id),
            inst: InstrumentId(0),
            side,
            qty: Qty::from_f64(10.0),
            kind,
            ts: 0,
        }
    }

    fn bar(open: f64, high: f64, low: f64, close: f64) -> Bar {
        Bar {
            ts: 7,
            open: p(open),
            high: p(high),
            low: p(low),
            close: p(close),
            volume: Qty::ZERO,
        }
    }

    /// The prices `bar` fills `orders` at, by order id.
    fn fills(orders: &[Order], bar: &Bar, slippage: i64) -> Vec<(u64, f64)> {
        let mut venue = SimVenue::new(1, slippage, Fees::default());
        orders.iter().for_each(|&order| venue.submit(order));
        let mut fills = Vec::new();
        venue.on_bar(&instrument(), bar, &mut fills);
        assert_eq!(
            venue.open(InstrumentId(0)).len(),
            orders.len() - fills.len()
        );
        fills
            .iter()
            .map(|f| (f.order.0, f.price.to_f64()))
            .collect()
    }

    #[test]
    fn market_orders_fill_at_the_open_with_slippage() {
        let orders = [
            order(1, Side::Buy, OrderKind::Market),
            order(2, Side::Sell, OrderKind::Market),
        ];
        assert_eq!(
            fills(&orders, &bar(100.0, 101.0, 99.0, 100.5), 2),
            [(1, 100.02), (2, 99.98)]
        );
    }

    #[test]
    fn limits_fill_when_touched_and_at_the_open_past_a_gap() {
        let orders = [
            order(1, Side::Buy, OrderKind::Limit(p(99.5))),
            order(2, Side::Buy, OrderKind::Limit(p(98.0))),
            order(3, Side::Sell, OrderKind::Limit(p(95.0))),
            order(4, Side::Buy, OrderKind::Limit(p(102.0))),
        ];
        let got = fills(&orders, &bar(100.0, 101.0, 99.0, 100.5), 3);
        assert_eq!(
            got,
            [(1, 99.5), (3, 100.0), (4, 100.0)],
            "no slippage on limits"
        );
    }

    #[test]
    fn stops_fill_at_their_price_or_past_a_gap_at_the_open() {
        let orders = [
            order(1, Side::Sell, OrderKind::Stop(p(99.5))),
            order(2, Side::Sell, OrderKind::Stop(p(102.0))),
            order(3, Side::Buy, OrderKind::Stop(p(105.0))),
        ];
        assert_eq!(
            fills(&orders, &bar(100.0, 101.0, 99.0, 100.5), 1),
            [(1, 99.49), (2, 99.99)]
        );
    }

    #[test]
    fn stops_go_before_limits_in_the_same_bar() {
        let orders = [
            order(1, Side::Sell, OrderKind::Limit(p(101.0))),
            order(2, Side::Sell, OrderKind::Stop(p(99.0))),
        ];
        let got = fills(&orders, &bar(100.0, 101.5, 98.5, 100.0), 0);
        assert_eq!(got, [(2, 99.0), (1, 101.0)]);
    }

    fn quote(bid: f64, bid_qty: f64, ask: f64) -> Quote {
        Quote {
            ts: 0,
            bid: p(bid),
            bid_qty: Qty::from_f64(bid_qty),
            ask: p(ask),
            ask_qty: Qty::from_f64(1.0),
        }
    }

    fn trade(price: f64, qty: f64) -> Trade {
        Trade {
            ts: 0,
            price: p(price),
            qty: Qty::from_f64(qty),
        }
    }

    fn priced(fills: &[Fill]) -> Vec<(u64, f64)> {
        fills
            .iter()
            .map(|f| (f.order.0, f.price.to_f64()))
            .collect()
    }

    #[test]
    fn on_ticks_orders_wait_out_the_latency_then_take_the_touch() {
        let x = instrument();
        let mut venue = SimVenue::new(1, 1, Fees::default());
        venue.submit(order(1, Side::Buy, OrderKind::Market));
        venue.submit(order(2, Side::Sell, OrderKind::Stop(p(99.0))));
        venue.submit(order(3, Side::Buy, OrderKind::Stop(p(105.0))));
        let mut fills = Vec::new();
        venue.on_quote(&x, &quote(100.0, 5.0, 100.02), 49, 50, &mut fills);
        assert!(fills.is_empty(), "still on their way");
        venue.on_quote(&x, &quote(99.0, 5.0, 99.02), 50, 50, &mut fills);
        assert_eq!(
            priced(&fills),
            [(1, 99.03), (2, 98.99)],
            "with a tick of slippage"
        );
        assert_eq!(venue.open(x.id).len(), 1);
    }

    #[test]
    fn on_ticks_a_resting_limit_waits_its_turn_in_the_queue() {
        let x = instrument();
        let mut venue = SimVenue::new(1, 3, Fees::default());
        for (id, side, price) in [
            (1, Side::Buy, 100.0),  // Joins behind the 3 shown at the bid.
            (2, Side::Buy, 100.01), // Betters the bid: first in line.
            (3, Side::Buy, 99.0),   // Below the bid, where the book isn't known.
            (4, Side::Buy, 100.05), // Crosses the ask: takes it, with no slippage.
            (5, Side::Sell, 100.5), // Above the ask.
            (6, Side::Sell, 100.6),
        ] {
            venue.submit(order(id, side, OrderKind::Limit(p(price))));
        }
        let mut fills = Vec::new();
        venue.on_quote(&x, &quote(100.0, 3.0, 100.02), 0, 0, &mut fills);
        assert_eq!(priced(&fills), [(4, 100.02)]);
        venue.on_trade(&x, &trade(100.01, 0.1), 1, &mut fills);
        venue.on_trade(&x, &trade(100.0, 2.0), 2, &mut fills);
        assert_eq!(
            priced(&fills[1..]),
            [(2, 100.01)],
            "1 still has 1 ahead of it"
        );
        venue.on_trade(&x, &trade(100.0, 1.5), 3, &mut fills);
        venue.on_trade(&x, &trade(98.9, 1.0), 4, &mut fills);
        assert_eq!(
            priced(&fills[2..]),
            [(1, 100.0), (3, 99.0)],
            "its turn, then traded through"
        );
        venue.on_quote(&x, &quote(100.6, 1.0, 100.7), 5, 0, &mut fills);
        assert_eq!(
            priced(&fills[4..]),
            [(5, 100.5), (6, 100.6)],
            "the book came through one, and to the other"
        );
        assert!(venue.open(x.id).is_empty() && venue.queue.is_empty());
    }

    #[test]
    fn fees_add_up_with_a_minimum() {
        let fees = Fees {
            bps: 5.0,
            per_unit: 0.01,
            min: 1.0,
        };
        assert_eq!(fees.of(p(100.0), Qty::from_f64(1000.0), 1).to_f64(), 60.0);
        assert_eq!(fees.of(p(100.0), Qty::from_f64(1.0), 1).to_f64(), 1.0);
        assert_eq!(
            Fees::default().of(p(100.0), Qty::from_f64(1.0), 1),
            Money::ZERO
        );
    }

    #[test]
    fn cancels_and_pending() {
        let mut venue = SimVenue::new(1, 0, Fees::default());
        venue.submit(order(1, Side::Buy, OrderKind::Limit(p(1.0))));
        venue.submit(order(2, Side::Sell, OrderKind::Limit(p(9.0))));
        venue.submit(order(3, Side::Buy, OrderKind::Limit(p(1.0))));
        assert_eq!(venue.pending(InstrumentId(0)), Qty::from_f64(10.0));
        assert!(venue.cancel(OrderId(1)));
        assert!(!venue.cancel(OrderId(1)));
        assert_eq!(venue.pending(InstrumentId(0)), Qty::ZERO);
    }
}
