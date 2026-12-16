# Strategies

A strategy is a Rust type that implements `quantika_engine::Strategy`, plus an entry in the
registry in [`crates/strategies`](../crates/strategies/src/lib.rs), which is how the CLI and the
TUI find it by name. The same code backtests, replays recorded ticks and trades live.

## The three that ship

| Name | Parameters | What it does |
|---|---|---|
| `buy_hold` | — | Buys an equal share of equity in each symbol on its first bar, and holds |
| `sma_cross` | `fast=20 slow=100` | Holds each symbol, at an equal share of equity, while the fast moving average of its closes is above the slow one; flat otherwise |
| `agent` | `lookback=60 calls=100` | Claude decides: at each bar it is shown the account and each symbol's last `lookback` bars, none from after that moment, and answers with each symbol's share of equity, which goes out as market orders through the run's risk limits |

### The agent

`agent` asks `claude-opus-5-5`, or the model `QUANTIKA_AGENT_MODEL` names, at the effort
`QUANTIKA_AGENT_EFFORT` sets (`medium` unless you say). It signs in with `ANTHROPIC_API_KEY`, or
else the account `ant auth login` signed in to. Its answer also carries a note to itself, which it
is shown at the next bar.

Each answer is kept under `$QUANTIKA_HOME/agent` by a hash of its request, so a backtest run again
asks nothing it asked before, costs nothing for it, and comes out the same. A run makes at most
`calls` new calls: a backtest or a replay that runs out of them, or whose call fails, fails, as a
result the agent didn't decide would mislead. A live run notes a failed call and asks again at the
next bar. While a run warms up on history, the agent isn't asked.

Its report adds `known_to_model`: the share of its decisions made on bars from before the model's
training cutoff, whose outcome it may have read about. A backtest is only a test on bars after it.

Every new call is paid for, and `sweep` and `walk` run a backtest per combination, and `walk` one
per step too, each with `calls` of its own: count them before sweeping the agent.

## Writing one

`buy_hold` is the whole pattern in thirty lines:

```rust
//! crates/strategies/src/buy_hold.rs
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
```

1. Add a module to `crates/strategies/src/` with the strategy and its `ENTRY`.
2. Declare it in `lib.rs` (`pub mod my_strategy;`) and add `my_strategy::ENTRY` to `ALL`.
3. `quantika-cli strategies` lists it, and `backtest my_strategy …` runs it.

### Parameters

`params` declares each parameter and its default. They are given on the command line as
`name=value`, and read with `params.get("name")` in the `backtest`, `live` and `replay` functions; a
name the entry does not declare is an error that lists the ones it does. `sma_cross` shows the
pattern:

```rust
params: &[("fast", 20.0), ("slow", 100.0)],
backtest: |setup, params| backtest(SmaCross::new(params, setup.instruments.len()), setup),
```

### What a strategy may do

Everything goes through `Ctx`:

| To | Call |
|---|---|
| Read the clock and the bar interval | `now()`, `interval()` |
| Know what it trades | `traded()`, `instrument(id)`, `instruments()` |
| Read history, never the future | `bars(id)`: the bars that have closed |
| Read the market, live or in a tick replay | `quote(id)`: the best bid and offer, once one has come |
| Read the account | `position(id)`, `entry(id)`, `cash(ccy)`, `equity()`, `open_orders(id)` |
| Trade | `target_weight(id, w)`, `submit(id, side, qty, kind)`, `cancel(order)` |

`submit` and `target_weight` return a `Reject` when the risk checks turn an order down
([Architecture](./architecture.md#risk)); a strategy that must get its order in tries again on the
next bar, as `sma_cross` does. While a live run warms up on history, every order is refused with
`Reject::WarmingUp`, so state built in `on_bar` is ready when trading starts. So is every order on
a live bar that a newer one has replaced, as when the feed catches up after a reconnect.

Each entry runs its own `Engine<ThatStrategy>`: the strategy is a concrete type, and nothing is
dynamically dispatched per event.

## Testing one

Build a `Setup` over bars made in the test, run the entry's `backtest`, and assert on the
`Report`: its `fills`, `equity` and `metrics`. The registry's test in
[`crates/strategies/src/lib.rs`](../crates/strategies/src/lib.rs) does this for both strategies
over a sine wave, and [`crates/cli/tests/cli.rs`](../crates/cli/tests/cli.rs) runs one through
the real binary and checks that the same bars give the same numbers twice.

Before trusting a result, the skills under `.claude/skills/` (`ml4t-lookahead-bias`,
`ml4t-backtest-overfitting`, `ml4t-deflated-sharpe` and the rest) are checklists worth running it
past.
