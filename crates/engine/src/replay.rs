//! Replay: stored bars of many instruments as one stream of events in time order.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;

use quantika_core::{Bar, Event, InstrumentId, Interval, Ts};

/// A k-way merge of each instrument's bars by close time, and by instrument at the same time, so
/// a replay is the same every run. `series[i]` is instrument `i`'s bars, sorted.
pub struct Replay<'a> {
    series: Vec<&'a [Bar]>,
    next: Vec<usize>,
    heap: BinaryHeap<Reverse<u128>>,
    length: Ts,
}

impl<'a> Replay<'a> {
    pub fn new(series: &[&'a [Bar]], interval: Interval) -> Replay<'a> {
        let length = interval.nanos();
        let heap = (series.iter().enumerate())
            .filter_map(|(i, bars)| Some(Reverse(key(bars.first()?.ts + length, i as u32))))
            .collect();
        Replay {
            series: series.to_vec(),
            next: vec![0; series.len()],
            heap,
            length,
        }
    }

    /// How many events there are in all.
    pub fn total(&self) -> usize {
        self.series.iter().map(|bars| bars.len()).sum()
    }
}

/// `(ts, id)` as one integer that orders the same: one compare per sift step, not two.
fn key(ts: Ts, id: u32) -> u128 {
    (((ts as u64 ^ 1 << 63) as u128) << 32) | id as u128
}

fn ts_of(key: u128) -> Ts {
    ((key >> 32) as u64 ^ 1 << 63) as Ts
}

impl Iterator for Replay<'_> {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        let mut top = self.heap.peek_mut()?;
        let Reverse(at) = *top;
        let (ts, id) = (ts_of(at), at as u32);
        let i = id as usize;
        let bar = self.series[i][self.next[i]];
        self.next[i] += 1;
        // The instrument's next bar takes its place: one sift, not a pop and a push.
        match self.series[i].get(self.next[i]) {
            Some(next) => *top = Reverse(key(next.ts + self.length, id)),
            None => drop(PeekMut::pop(top)),
        }
        Some(Event::Bar {
            id: InstrumentId(id),
            ts,
            bar,
        })
    }
}

#[cfg(test)]
mod tests {
    use quantika_core::time::DAY;

    use super::*;

    #[test]
    fn events_come_by_close_time_then_instrument() {
        let bars = |days: &[i64]| -> Vec<Bar> {
            (days.iter())
                .map(|&day| Bar {
                    ts: day * DAY,
                    ..Bar::default()
                })
                .collect()
        };
        let (a, b, c) = (bars(&[0, 2, 3]), bars(&[0, 1, 3]), bars(&[]));
        let order: Vec<(u32, Ts)> = Replay::new(&[&a, &b, &c], Interval::D1)
            .map(|event| match event {
                Event::Bar { id, ts, .. } => (id.0, ts / DAY),
                other => panic!("a replay of bars sent {other:?}"),
            })
            .collect();
        assert_eq!(order, [(0, 1), (1, 1), (1, 2), (0, 3), (0, 4), (1, 4)]);
        assert_eq!(Replay::new(&[&a, &b, &c], Interval::D1).total(), 6);
    }

    #[test]
    fn key_orders_like_the_pair_it_packs() {
        let pairs = [
            (Ts::MIN, 7),
            (-DAY, 0),
            (-1, 3),
            (0, 0),
            (0, 1),
            (DAY, 0),
            (Ts::MAX, 0),
        ];
        for pair in pairs.windows(2) {
            assert!(key(pair[0].0, pair[0].1) < key(pair[1].0, pair[1].1));
        }
        for (ts, id) in pairs {
            assert_eq!((ts_of(key(ts, id)), key(ts, id) as u32), (ts, id));
        }
    }
}
