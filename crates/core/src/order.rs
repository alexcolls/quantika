//! Orders and what comes back from them.

use crate::instrument::InstrumentId;
use crate::num::{Money, Price, Qty};
use crate::time::Ts;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    /// 1 for a buy, -1 for a sell.
    pub fn sign(self) -> i64 {
        match self {
            Side::Buy => 1,
            Side::Sell => -1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    /// At the next price there is.
    Market,
    /// At this price or better.
    Limit(Price),
    /// A market order once the price trades through this one.
    Stop(Price),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrderId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    pub id: OrderId,
    pub inst: InstrumentId,
    pub side: Side,
    /// Always positive: the side says which way.
    pub qty: Qty,
    pub kind: OrderKind,
    /// When it was placed.
    pub ts: Ts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    pub order: OrderId,
    pub inst: InstrumentId,
    pub ts: Ts,
    pub side: Side,
    pub price: Price,
    /// Always positive.
    pub qty: Qty,
    /// In the instrument's currency.
    pub fee: Money,
}
