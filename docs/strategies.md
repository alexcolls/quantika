# Strategies

A strategy is a Rust type that implements `quantika_engine::Strategy`, plus an `ENTRY` that names
it and its parameters. Yours are files in your project's `strategies/` folder, which the CLI and the
TUI run by file name, beside the three that ship with Quantika. The same code backtests, replays
recorded ticks and trades live.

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
//! strategies/my_strategy.rs, in your project
use quantika_core::{Bar, InstrumentId};
use quantika_engine::{Ctx, Strategy, backtest, live, replay};

use quantika_strategies::Entry;

pub const ENTRY: Entry = Entry {
    name: "my_strategy",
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

1. Save the strategy and its `ENTRY` in your project as `strategies/my_strategy.rs`: lowercase
   letters, digits and `_`, the same name as the `ENTRY`'s, and not one of Quantika's.
2. In the project's folder, `quantika-cli strategies` lists it and `quantika-cli backtest
   my_strategy …` runs it. So do `sweep`, `walk`, `mc`, `live` and the app's forms.

There is nothing to register or install. Running one of a project's strategies compiles them all,
with the engine from the Quantika checkout `quantika-cli` was built from, into a program of the
project's own under `$QUANTIKA_HOME/build`. The first build after installing or updating Quantika
takes a few minutes; after that, an edited strategy takes a second or two, and an unchanged one
less. A file that doesn't compile stops the project's other strategies too, and says where it's
wrong.

Building in seconds leaves out the slowest optimizations Quantika's own strategies get, so a
project's run about a quarter slower: 4.9 against 6.4 million events a second on one machine.

A strategy can use `std`, `quantika_core`, `quantika_data`, `quantika_engine` and
`quantika_strategies`. Code that several share goes in a folder, as only the files right in
`strategies/` are strategies: `mod shared;` in one finds `strategies/shared/mod.rs`.

Your strategies are yours: they never need to be in Quantika's source or on its GitHub. A new
project's `AGENTS.md` tells the coding agents in it so, and so does every Claude Code tab.
[`crates/strategies`](../crates/strategies/src/lib.rs) is for the ones that ship.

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
[`crates/strategies/src/lib.rs`](../crates/strategies/src/lib.rs) does this over a sine wave,
and [`crates/cli/tests/cli.rs`](../crates/cli/tests/cli.rs) runs one through
the real binary and checks that the same bars give the same numbers twice.

Before trusting a result, the skills under `.claude/skills/` (`ml4t-lookahead-bias`,
`ml4t-backtest-overfitting`, `ml4t-deflated-sharpe` and the rest) are checklists worth running it
past.

## Tuning one

Three commands take `backtest`'s words and look past a single run, on every core. `sweep` and
`walk` read bars only, not `--ticks`. In the terminal app, the Runs popover's sweep, walk and
Monte Carlo rows type the command for the last backtest at a new Terminal tab's prompt, to edit,
then run with Enter.

### Sweeps

```sh
quantika-cli sweep sma_cross --symbols SPY,QQQ --from 2010-01-01 fast=5..50:5 slow=50..300:10 --top 8
```

`sweep` backtests every combination of the values given, over the same bars, and lists the best
by `--by` (`sharpe` unless you say), which can be any of the metrics `backtest` prints. For
drawdown, volatility, fees and turnover, less is better. A parameter's values are a list
(`5,10,20`), a range with its step (`50..300:10`), or both. Up to 100,000 combinations run at once:
the 260 above, over sixteen years of daily bars, take 0.06 s on 12 cores. Sweep runs aren't kept; the
last line is the `backtest` command that keeps the best.

The best of many is flattered by the search itself: with enough combinations, one does well by
chance. Walk-forward and Monte Carlo are how to find out how much.

### Walk-forward

```sh
quantika-cli walk sma_cross --symbols SPY,QQQ --from 2010-01-01 fast=5..50:5 slow=50..300:25 --train 3y --test 1y
```

`walk` sweeps the parameters over a training span, then runs the best of them over the test
span after it, and steps on a test span at a time until the bars end. Spans are in `d`, `w`, `m`
or `y`, and step by calendar months. Each run first goes through the bars before its span without
trading, so the strategy's indicators are ready, and a training run never sees its test span.

It lists each step's dates, pick, and score in training and in testing, then joins the test
spans into one out-of-sample curve. On the command above, Sharpe averages 1.18 in training and 0.72
in testing: the gap is what fitting the parameters to the past is worth, and the out-of-sample
line is the number to expect.

### Monte Carlo

```sh
quantika-cli mc sma_cross --symbols SPY --from 2010-01-01 fast=5 slow=120 --paths 10000
```

`mc` backtests the strategy and keeps the run, as `backtest` does, then draws its closed trades
at random, with replacement, as many as it made, `--paths` times. Each trade counts as its PnL
over the equity when its position opened, so trades of different sizes compound alike. It prints
the 5th to the 95th percentile of total return and max drawdown over the paths, beside the same
numbers for the trades in the order they came, and the share of paths that lost. `--seed` fixes
the draws, whatever the number of cores.

Each trade pays its share of the fees that opened it and of the fee that closed it. It sees
trades only: a position still open at the end isn't drawn, drawdown is measured from one trade's
close to the next, and trades that overlap count one after the other. With one symbol and every
position closed by the end, its "as traded" total return is the backtest's, fees and all.
