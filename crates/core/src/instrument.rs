//! What can be traded, and how its prices and sizes step.

use crate::num::{Price, Qty};

/// An instrument's index: dense, so the engine keeps per-instrument state in `Vec`s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstrumentId(pub u32);

impl InstrumentId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetClass {
    Equity,
    Etf,
    Index,
    Future,
    Fx,
    Crypto,
    Other,
}

impl AssetClass {
    pub const ALL: [AssetClass; 7] = [
        AssetClass::Equity,
        AssetClass::Etf,
        AssetClass::Index,
        AssetClass::Future,
        AssetClass::Fx,
        AssetClass::Crypto,
        AssetClass::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            AssetClass::Equity => "equity",
            AssetClass::Etf => "etf",
            AssetClass::Index => "index",
            AssetClass::Future => "future",
            AssetClass::Fx => "fx",
            AssetClass::Crypto => "crypto",
            AssetClass::Other => "other",
        }
    }

    pub fn parse(name: &str) -> AssetClass {
        (AssetClass::ALL.into_iter())
            .find(|class| class.name() == name)
            .unwrap_or(AssetClass::Other)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instrument {
    pub id: InstrumentId,
    /// The source's symbol: `SPY`, `EURUSD=X`, `BTC-USD`.
    pub symbol: String,
    /// Where the symbol comes from: `yahoo` now, a venue's name once live connectors land.
    pub venue: String,
    pub asset_class: AssetClass,
    /// The currency its prices are in: `USD`.
    pub currency: String,
    /// The smallest price step.
    pub tick: Price,
    /// The smallest quantity step.
    pub lot: Qty,
    /// Value of one unit per point of price: 1 for spot, 50 for an E-mini.
    pub multiplier: i64,
    pub name: String,
}
