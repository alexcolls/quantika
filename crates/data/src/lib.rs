//! Quantika's data: bar storage, the catalog, and the connectors that bring data in.

pub mod catalog;
pub mod store;
pub mod yahoo;

pub use catalog::{Catalog, FillRow, NewRun, Result, RunInfo, SeriesInfo, Watch, default_home};
pub use store::Series;
