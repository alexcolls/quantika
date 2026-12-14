//! Quantika's engine: the same event loop for backtests and, from phase 4, live trading.

pub mod engine;
pub mod indicators;
pub mod portfolio;
pub mod replay;
pub mod risk;
pub mod sim;
pub mod stats;

pub use engine::{
    Account, Config, Ctx, Engine, Live, Report, Setup, Strategy, Venue, backtest, live, replay,
};
pub use replay::{Merge, Replay};
pub use risk::{Halt, Limits, Reject};
pub use sim::Fees;
