//! The simulated venue: resting orders, filled against the bars that come after them.
//!
//! ponytail: every order fills whole, whatever the bar's volume. Cap fills at a share of volume
//! when sizes are big enough for that to matter.

use quantika_core::{
    Bar, Fill, Instrument, InstrumentId, Money, Order, OrderId, OrderKind, Price, Qty, Side,
    notional,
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
}

impl SimVenue {
    pub fn new(instruments: usize, slippage_ticks: i64, fees: Fees) -> SimVenue {
        SimVenue {
            orders: vec![Vec::new(); instruments],
            slippage_ticks,
            fees,
        }
    }

    /// Rests `order` until a bar of its instrument fills it. Takes it as it is: risk checks
    /// come first.
    pub fn submit(&mut self, order: Order) {
        self.orders[order.inst.index()].push(order);
    }

    /// Whether order `id` was resting.
    pub fn cancel(&mut self, id: OrderId) -> bool {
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
                fills.push(Fill {
                    order: order.id,
                    inst: order.inst,
                    ts: bar.ts,
                    side: order.side,
                    price,
                    qty: order.qty,
                    fee: self.fees.of(price, order.qty, instrument.multiplier),
                });
                false
            });
        }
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
