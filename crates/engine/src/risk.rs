//! Pre-trade checks: what an order may do to the account before it reaches a venue.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Gross exposure over equity: 1 for a cash account, 2 for Reg T margin.
    pub max_leverage: f64,
    pub allow_short: bool,
    /// The most one order may be worth, in the base currency.
    pub max_order_value: f64,
    /// The most of the account's equity the run trades with, in the base currency: it sizes
    /// orders on, and keeps gross exposure within `max_leverage` times, the lesser of the two.
    pub budget: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_leverage: 1.0,
            allow_short: false,
            max_order_value: f64::INFINITY,
            budget: f64::INFINITY,
        }
    }
}

/// Why an order was turned down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reject {
    /// No bar of the instrument has come yet, so it has no price.
    NoPrice,
    /// Nothing left after rounding down to the lot.
    ZeroQty,
    Short,
    /// It would take gross exposure past the limit.
    Leverage {
        gross: f64,
        equity: f64,
    },
    OrderValue(f64),
    /// The strategy is catching up on history before a live run.
    WarmingUp,
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Reject::NoPrice => write!(f, "no price yet"),
            Reject::ZeroQty => write!(f, "quantity rounds down to nothing"),
            Reject::Short => write!(f, "shorting isn't allowed"),
            Reject::Leverage { gross, equity } => {
                write!(
                    f,
                    "gross exposure {gross:.2} over equity {equity:.2} is past the limit"
                )
            }
            Reject::OrderValue(value) => write!(f, "order value {value:.2} is past the limit"),
            Reject::WarmingUp => write!(f, "still warming up on history"),
        }
    }
}

impl std::error::Error for Reject {}
