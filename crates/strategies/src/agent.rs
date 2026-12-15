//! Claude as the strategy: see [`quantika_agents`].

use quantika_agents::{Agent, run};
use quantika_engine::{Report, backtest, live, replay};

use crate::{Entry, Params};

pub const ENTRY: Entry = Entry {
    name: "agent",
    about: "Claude sets each instrument's share of equity at every bar, from the bars it is shown",
    params: &[("lookback", 60.0), ("calls", 100.0)],
    backtest: |setup, params| with(params, false, |agent| backtest(agent, setup)),
    live: |setup, params, feed| with(params, true, |agent| live(agent, setup, feed)),
    replay: |setup, params, from, ticks| {
        with(params, false, |agent| replay(agent, setup, from, ticks))
    },
};

fn with(
    params: &Params,
    live: bool,
    go: impl FnOnce(Agent) -> Result<Report, String>,
) -> Result<Report, String> {
    run(params.get("lookback"), params.get("calls"), live, go)
}
