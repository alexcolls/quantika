//! Quantika's outbound connectors: live order entry, a module for each venue. Each implements
//! the engine's `Venue`, and reports what becomes of orders as events, like a feed.

pub mod alpaca;
pub mod binance;
pub mod hyperliquid;
pub mod ibkr;
pub mod oanda;
mod reconcile;
