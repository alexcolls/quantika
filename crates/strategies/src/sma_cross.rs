//! Moving-average crossover, long or flat: each traded instrument is held, at an equal share of
//! equity, while its fast average of closes is above its slow one.

use quantika_core::{Bar, InstrumentId};
use quantika_engine::indicators::Sma;
use quantika_engine::{Ctx, Strategy, backtest, live, replay};

use crate::{Entry, Params};

pub const ENTRY: Entry = Entry {
    name: "sma_cross",
    about: "long while the fast moving average of closes is above the slow one",
    params: &[("fast", 20.0), ("slow", 100.0)],
    backtest: |setup, params| backtest(SmaCross::new(params, setup.instruments.len()), setup),
    live: |setup, params, feed| live(SmaCross::new(params, setup.instruments.len()), setup, feed),
    replay: |setup, params, from, ticks| {
        replay(
            SmaCross::new(params, setup.instruments.len()),
            setup,
            from,
            ticks,
        )
    },
};

pub struct SmaCross {
    /// By instrument index: its averages and whether it is held, if it's traded.
    legs: Vec<Option<Leg>>,
    fast: usize,
    slow: usize,
}

struct Leg {
    fast: Sma,
    slow: Sma,
    long: bool,
}

impl SmaCross {
    pub fn new(params: &Params, instruments: usize) -> SmaCross {
        SmaCross {
            legs: (0..instruments).map(|_| None).collect(),
            fast: params.get("fast").max(1.0) as usize,
            slow: params.get("slow").max(1.0) as usize,
        }
    }
}

impl Strategy for SmaCross {
    fn on_start(&mut self, ctx: &mut Ctx) {
        for id in ctx.traded() {
            self.legs[id.index()] = Some(Leg {
                fast: Sma::new(self.fast),
                slow: Sma::new(self.slow),
                long: false,
            });
        }
    }

    fn on_bar(&mut self, ctx: &mut Ctx, id: InstrumentId, bar: &Bar) {
        let Some(leg) = &mut self.legs[id.index()] else {
            return;
        };
        let close = bar.close.to_f64();
        leg.fast.update(close);
        leg.slow.update(close);
        let (Some(fast), Some(slow)) = (leg.fast.value(), leg.slow.value()) else {
            return;
        };
        let long = fast > slow;
        if long != leg.long {
            let weight = if long {
                1.0 / ctx.traded().len() as f64
            } else {
                0.0
            };
            // Turned down, it tries again on the next bar.
            if ctx.target_weight(id, weight).is_ok() {
                leg.long = long;
            }
        }
    }
}
