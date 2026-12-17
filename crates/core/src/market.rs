//! Market data: what storage keeps and the engine is fed.

use bytemuck::{Pod, Zeroable};

use crate::instrument::InstrumentId;
use crate::num::{Money, Price, Qty};
use crate::order::{Fill, OrderId};
use crate::time::Ts;

/// One bar, as stored on disk: 48 bytes, read zero-copy from a memory map. `ts` is when the bar
/// opened; the engine hands it out when it closes, at `ts + interval`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Bar {
    pub ts: Ts,
    pub open: Price,
    pub high: Price,
    pub low: Price,
    pub close: Price,
    pub volume: Qty,
}

/// The best bid and offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quote {
    pub ts: Ts,
    pub bid: Price,
    pub bid_qty: Qty,
    pub ask: Price,
    pub ask_qty: Qty,
}

/// A trade on the market, anyone's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trade {
    pub ts: Ts,
    pub price: Price,
    pub qty: Qty,
}

/// What the engine reacts to: market data, and what venues say of our orders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A bar of instrument `id` that closed at `ts`.
    Bar {
        id: InstrumentId,
        ts: Ts,
        bar: Bar,
    },
    Quote {
        id: InstrumentId,
        quote: Quote,
    },
    Trade {
        id: InstrumentId,
        trade: Trade,
    },
    /// One of our orders filled, in part or whole.
    Fill(Fill),
    /// One of our orders left the book: filled, canceled, expired, or turned down by its venue.
    Closed {
        order: OrderId,
        ts: Ts,
    },
    /// The live venue has read the account, as a run starts and after it reconnects: the
    /// engine takes what it holds from its venue's `account()` (quantika-engine's `Venue`).
    Account {
        ts: Ts,
    },
    /// Money moved into the live venue's account from outside the run, or out of it below
    /// zero: a deposit, a withdrawal or a transfer between wallets. In the base currency.
    Transfer {
        ts: Ts,
        amount: Money,
    },
}

impl Event {
    pub fn ts(&self) -> Ts {
        match self {
            Event::Bar { ts, .. }
            | Event::Closed { ts, .. }
            | Event::Account { ts }
            | Event::Transfer { ts, .. } => *ts,
            Event::Quote { quote, .. } => quote.ts,
            Event::Trade { trade, .. } => trade.ts,
            Event::Fill(fill) => fill.ts,
        }
    }
}

const _: () = assert!(size_of::<Bar>() == 48);
