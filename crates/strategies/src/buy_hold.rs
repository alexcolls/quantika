//! Buy and hold: an equal share of equity in each traded instrument, bought on its first bar.

use quantika_core::{Bar, InstrumentId};
use quantika_engine::{Ctx, Strategy, backtest, live, replay};

use crate::Entry;

pub const ENTRY: Entry = Entry {
    name: "buy_hold",
    about: "an equal share of equity in each symbol, bought once",
    params: &[],
    backtest: |setup, _| backtest(BuyHold { bought: Vec::new() }, setup),
    live: |setup, _, feed| live(BuyHold { bought: Vec::new() }, setup, feed),
    replay: |setup, _, from, ticks| replay(BuyHold { bought: Vec::new() }, setup, from, ticks),
};

pub struct BuyHold {
    bought: Vec<InstrumentId>,
}

impl Strategy for BuyHold {
    fn on_bar(&mut self, ctx: &mut Ctx, id: InstrumentId, _: &Bar) {
        if !ctx.traded().contains(&id) || self.bought.contains(&id) {
            return;
        }
        let weight = 1.0 / ctx.traded().len() as f64;
        if ctx.target_weight(id, weight).is_ok() {
            self.bought.push(id);
        }
    }
}
