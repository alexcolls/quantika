# Architecture

## The crates

```text
            core            shared types, no I/O, no threads
           /    \
        data    engine      storage and inbound feeds | the event loop
           \    /    \
            exec    strategies
               \    /
                run         the commands, and building a project's own strategies
               /    \
            cli    a project's program

            desktop         quantika: a native window running quantika-cli
```

| Crate | Holds |
|---|---|
| `quantika-core` | Fixed-point `Price`, `Qty` and `Money`; `Ts` and `Interval`; `Instrument`; `Bar`, `Quote`, `Trade` and the `Event` the engine is fed; `Order` and `Fill` |
| `quantika-data` | The bar store and the SQLite catalog ([Data](./data.md)), and the connectors that bring data in: Yahoo history, Binance history and the Binance live feed |
| `quantika-engine` | `Engine`, `Replay`, the simulated venue, the portfolio, risk limits and the metrics |
| `quantika-exec` | The connectors that send orders out: Binance order entry, implementing the engine's `Venue` |
| `quantika-strategies` | The strategies that ship and their registry ([Strategies](./strategies.md)) |
| `quantika-run` | The commands, the live daemon ([Live trading](./live.md)), and building a project's own strategies into a program that runs the same commands with them |
| `quantika-cli` | The terminal app — Explorer, Terminal (shells and coding agents, each in a pty) and Monitor panes, with per-project sessions — and the command line. A command that needs one of the project's strategies becomes the project's program |
| `quantika` (desktop) | The app's own window: `quantika-cli` in a pty per project tab, drawn with OpenGL. It links none of the crates above |

Feeds (data in) live in `data` and order adapters (data out) in `exec`, so a backtest never links
anything that can place an order.

## One loop for backtests and live runs

Everything a strategy sees is an `Event`, handled one at a time by `Engine::on_event`:

| Event | Comes from | What the engine does |
|---|---|---|
| `Bar` | `Replay`, or the live feed when a bar closes | Fills resting simulated orders against it when fills are on bars, marks the position, calls `on_bar` |
| `Quote` | The live feed, or recorded ticks | Keeps the best bid and offer, fills simulated orders it reaches when fills are on ticks, calls `on_quote` |
| `Trade` | The live feed, or recorded ticks | Marks the position at its price, fills simulated limits it reaches when fills are on ticks, calls `on_trade` |
| `Fill` | The live venue | Applies it to the portfolio, calls `on_fill` |
| `Closed` | The live venue | Forgets the order: filled, cancelled or refused |
| `Account` | The live venue, as a run starts and after it reconnects | Takes the account as the run's: its cash, its positions, and its orders that closed meanwhile |

A **backtest** feeds the engine from `Replay`, a k-way merge of every instrument's stored bars by
close time, and by instrument at the same time, so a replay is the same on every run.

A **live run** first warms the strategy up on stored history through the same `Replay`, with its
orders refused (`Reject::WarmingUp`), so its indicators are ready; then it feeds the engine from a
channel that the live feed and the venue write to. A live bar that a newer one has already replaced,
as when the feed catches up after a reconnect, is seen but not traded on. With no venue — a paper
run — the simulator fills orders on the live quotes and trades, as a tick replay does, so a paper
run and the replay of its ticks fill alike.

A **tick replay** (`backtest --ticks`) replays what live runs recorded. It warms the strategy up
on the bars that closed before the first tick, then feeds it the rest of the bars and the recorded
quotes and trades, merged in time order by `replay::Merge`, which breaks ties by source so every
run is the same. Ticks replay at the time each one reached us, so the strategy sees them when the
live engine did.

A bar's `ts` is when it opened. The engine hands it out when it closes, at `ts + interval`, and a
strategy can only read bars that have closed (`Ctx::bars`): there is no look-ahead to opt out of.

## Numbers and time

`Price` and `Qty` are `i64` counts of 10⁻⁹; `Money` is an `i128` of 10⁻⁹, so `price × quantity` is
exact before it is rounded once. Matching never compares floats, which is why a backtest gives the
same result on every machine. `Ts` is nanoseconds since the Unix epoch, UTC.

## Strategies and `Ctx`

A strategy implements `Strategy`: `on_bar` and, optionally, `on_start`, `on_quote`, `on_trade` and
`on_fill`. All it does goes through the `Ctx` it is handed: the clock, instruments, closed bars,
quotes, its position and entry price, cash, equity, open orders, and the ways to act —
`submit` (market, limit or stop), `cancel`, and `target_weight`, a market order that takes a
position to a share of equity. See [Strategies](./strategies.md).

## Orders and fills in the simulator

The simulator fills orders on bars in a backtest, and on quotes and trades in a tick replay or a
paper run (`Config::tick_latency` set).

### On bars

An order can fill from the next bar of its instrument on, never the one it was placed on:

- **market** orders fill at the bar's open;
- **stop** orders fill when the bar reaches the stop, at the stop, or at the open if the bar
  gapped past it (the worse price);
- **limit** orders fill when the bar reaches the limit, at the limit, or at the open if the bar
  gapped past it (the better price).

Markets go first, then stops, then limits: when a stop and a limit are both in one bar, the stop is
taken to have come first, the worse case. Market and stop orders pay `--slippage` ticks past
their price. Fees are basis points of the fill's value plus an amount per unit, with a minimum.

### On ticks

An order reaches the simulated venue `--latency-ms` after it is placed (zero by default, and in
paper runs). Then:

- a **market** order takes the touch — the ask for a buy, the bid for a sell — plus slippage;
- a **stop** triggers when the touch reaches it, and takes the touch, plus slippage;
- a **limit** that crosses the touch when it arrives takes the touch. Otherwise it waits in the
  queue at its price, behind the size already showing there, or first if it betters the best
  price. Trades at its price use up the queue ahead of it, and it fills at its own price when its
  turn comes, or when the market trades or quotes through it.

Only the best bid and offer are recorded, not the book: a limit priced behind the best joins the
back of all the size showing at its price once that price becomes the best.

Where a symbol's ticks are trades alone, as Binance's archives keep them, each trade is the touch
on both sides: market and stop orders take its price, plus slippage, and a limit at its price,
with a queue ahead of it that isn't known, waits until the market trades through it.

### Either way

Every order fills whole, whatever the bar's volume or the trades' size. That is fine while orders
are small next to the market's volume; cap fills at a share of volume before it is not.

## Risk

`Ctx::submit` checks an order before it reaches any venue. Quantities round down to the lot (unless
`--fractional`), and limit and stop prices to the tick. An order is turned down when:

| `Reject` | Because |
|---|---|
| `NoPrice` | No bar of the instrument has come yet |
| `ZeroQty` | Nothing is left after rounding to the lot |
| `Short` | It would take the position below zero and shorting is off (`--short` turns it on) |
| `Leverage` | It would take gross exposure past `--leverage` × equity (1 by default: a cash account) |
| `OrderValue` | It is worth more than the most one order may be |
| `WarmingUp` | The strategy is warming up before a live run, or on a live bar a newer one has replaced |

Orders that lower exposure always pass, so a position can be cut after prices moved.

## Accounts in more than one currency

The account is kept in one base currency (`--base`, by default the symbols' shared currency, else
USD). An instrument priced in another currency is valued through an FX instrument, whose bars ride
along in the replay without being traded; `backtest` fetches Yahoo's rate for it when the catalog
lacks one.

## Metrics

`Engine::finish` returns a `Report`: the equity curve, sampled once all of a moment's events are
in; every fill; and these metrics.

| Metric | Meaning |
|---|---|
| `total_return`, `cagr` | Over the run, and per year |
| `volatility`, `sharpe`, `sortino` | Annualized from the equity curve's returns |
| `max_drawdown`, `max_drawdown_days` | The deepest fall from a peak, and the longest time below one |
| `calmar` | `cagr` over `max_drawdown` |
| `trades`, `win_rate`, `profit_factor` | Fills that reduce or close a position, by their realized PnL; `profit_factor` is `—` with no losing one |
| `exposure` | The share of the run with a position open |
| `turnover` | Value traded per year over average equity |
| `fees`, `final_equity` | In the base currency |

## Speed

The release profile builds with fat LTO and one codegen unit, for the CPU it is built on.
`quantika-cli bench` times a bare replay and an `sma_cross` backtest over random walks, best and
median of three runs.
