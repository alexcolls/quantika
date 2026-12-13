//! Market data: what storage keeps and the engine is fed.

use bytemuck::{Pod, Zeroable};

use crate::instrument::InstrumentId;
use crate::num::{Price, Qty};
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

/// What the engine reacts to. Trades, quotes and book updates join when live feeds produce them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// A bar of instrument `id` that closed at `ts`.
    Bar { id: InstrumentId, ts: Ts, bar: Bar },
}

impl Event {
    pub fn ts(&self) -> Ts {
        match self {
            Event::Bar { ts, .. } => *ts,
        }
    }
}

const _: () = assert!(size_of::<Bar>() == 48);
