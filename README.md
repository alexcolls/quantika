<p align="center">
  <a href="https://quantika.trade">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="./assets/brand/logo-dark.svg">
      <img alt="Quantika" src="./assets/brand/logo-light.svg" width="560">
    </picture>
  </a>
</p>

<p align="center"><b>The low-latency engine for algorithmic and agentic trading.</b></p>

<p align="center">
  <a href="https://quantika.trade">Website</a> ·
  <a href="https://quantika.trade/install/">Install</a> ·
  <a href="https://quantika.trade/docs/">Docs</a> ·
  <a href="https://quantika.trade/#lab">Research lab</a> ·
  <a href="./CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <a href="https://github.com/nexow-ai/quantika/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/nexow-ai/quantika/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/nexow-ai/quantika/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/nexow-ai/quantika?sort=semver&display_name=tag&color=22863a"></a>
  <a href="./Cargo.toml"><img alt="Rust 1.90+" src="https://img.shields.io/badge/Rust-1.90%2B-CE422B?logo=rust&logoColor=white"></a>
  <a href="https://www.conventionalcommits.org/"><img alt="Conventional Commits" src="https://img.shields.io/badge/Conventional%20Commits-1.0.0-fe5196"></a>
  <a href="./LICENSE"><img alt="License: Apache 2.0" src="https://img.shields.io/badge/License-Apache%202.0-blue"></a>
  <a href="./SECURITY.md"><img alt="Security policy" src="https://img.shields.io/badge/Security-policy-B91C1C"></a>
</p>

Quantika researches, backtests, replays ticks and trades live through **one event loop**, in
Rust, on your own machine. A strategy is a Rust type that sees bars, quotes, trades and fills; the
engine that runs it over ten years of history is the one that runs it against Binance tonight, so
a backtest and a live run cannot disagree about what the strategy would have done. Market making,
multi-asset portfolios, perpetual futures and risk limits share that one set of types, and Claude
Code and eleven other coding agents work in a pane beside the charts.

```sh
curl -fsSL https://quantika.trade/install.sh | sh
```

## Contents

- [Features](#features)
- [Performance](#performance)
- [Install](#install)
- [Quick start](#quick-start)
- [The terminal app](#the-terminal-app)
- [Venues and data](#venues-and-data)
- [Commands](#commands)
- [On disk](#on-disk)
- [Documentation](#documentation)
- [Repository layout](#repository-layout)
- [Development](#development)
- [License](#license)

## Features

| | |
|---|---|
| **HFT-grade core** | One event loop for backtests, tick replays and live runs. Memory-mapped bar files read zero-copy, fixed-point prices and sizes (`i64` × 10⁻⁹, money in `i128`), nanosecond UTC timestamps, and binaries compiled for the exact CPU they run on. No floats are ever matched, so every run reproduces to the last digit. |
| **Market making** | Strategies see every quote and trade (`on_quote`, `on_trade`), rest limit orders, cancel and requote. The simulator works your limit order like the exchange would: it arrives after the latency you choose, takes the touch if it crosses, otherwise waits behind the size already showing; trades at its price eat the queue ahead, and it fills when its turn comes or the market trades or quotes through it. |
| **Order book and tick data** | Every live run records best bid, best offer and trades as 56-byte records, one file per symbol per UTC day. `backtest --ticks` replays them on your own receive clock, with `--latency-ms`, so a paper run and its replay match fill for fill. `fetch --ticks` adds years of Binance's archived trades to replay. |
| **Quant research** | Fifteen metrics on every run: `total_return`, `cagr`, `volatility`, `sharpe`, `sortino`, `max_drawdown` and its length in days, `calmar`, `trades`, `win_rate`, `profit_factor`, `exposure`, `turnover`, `fees` and `final_equity`. Every run, its equity curve and its fills are kept in a SQLite catalog. Decisions are made on a bar's close and filled at the next open: there is no look-ahead to opt out of. `sweep` backtests every combination of a strategy's parameters on every core, `walk` tests the best of each training span on the span after it, and `mc` redraws a run's trades at random to show how much of its result was luck. |
| **Portfolio management** | Many instruments in one run: `target_weight` takes each position to a share of equity. One base currency, with instruments priced in others valued through FX rates; shorts and leverage when you allow them. |
| **Risk limits** | Every order is checked before any venue sees it: lot and tick rounding, no price yet, shorting, gross leverage, maximum order value, warm-up. A run trades within its `--budget`, and once equity falls `--max-drawdown` below its best it closes what it holds and stops. A live run refuses an account already holding more than its limits allow. |
| **Live execution** | Binance spot and USDⓈ-M futures, testnet by default, with Ed25519 API keys; OANDA FX, metals and CFDs, on a practice account by default. `--paper` trades on live prices, and `--mainnet` with real money when you mean it. A run starts from the account's balances and positions, fetches the bars it missed, and reconciles after every reconnect. It runs as a daemon of its own that outlives the terminal app. |
| **Derivatives** | Perpetual futures today: USDⓈ-M contracts with leverage and shorts, live and in backtests, through the same engine. Options chains, Greeks and volatility surfaces are next. |
| **Agentic trading** | Claude Code, Codex and ten other coding agents run in the Terminal pane, inside your project, beside the charts and runs: they write strategies in its `strategies/` folder, test them and run backtests, and Quantika compiles them as they run. The repo ships quant skills that teach them the traps: overfitting and the deflated Sharpe ratio, look-ahead and survivorship bias, cost models, position sizing. The `agent` strategy has Claude trade through the engine itself: at each bar it sets each symbol's share of equity, and every answer is cached by its request, so a backtest run again asks nothing twice and comes out the same. |

## Performance

`quantika-cli bench` times the engine on your machine. On an Intel Core i5-11400H laptop, best of
three, 100 instruments × 100,000 bars (10 million events):

| Run | Time | Throughput |
|---|---:|---:|
| Bare replay | 1,698 ms | 5.9 M events/s |
| `sma_cross` backtest, 100 instruments | 3,058 ms | 3.3 M events/s |

## Install

On Linux, one line builds the latest release for your CPU, installing Rust with rustup first if
you need it (it asks before doing so). Run it again to update.

```sh
curl -fsSL https://quantika.trade/install.sh | sh
```

The installer is [`install.sh`](./install.sh), under a hundred lines of POSIX shell; read it first
if you like. It checks for `git`, `make`, `curl` and a C compiler (SQLite is built from source),
clones the latest release tag into `~/quantika` (`QUANTIKA_SRC` picks another folder), and runs
`make install`. It never touches a checkout with changes of your own.

By hand, with Rust 1.90 or newer:

```sh
git clone https://github.com/nexow-ai/quantika && cd quantika
make install    # quantika-cli and quantika into ~/.cargo/bin, with a menu entry and its icon
```

Binaries are built for the CPU they are built on (`target-cpu=native` in
[`.cargo/config.toml`](./.cargo/config.toml)), so build on the machine that runs them.

## Quick start

```sh
quantika-cli fetch SPY QQQ                                   # daily bars from Yahoo, into the catalog
quantika-cli backtest sma_cross --symbols SPY,QQQ fast=20 slow=100
quantika-cli fetch binance:BTCUSDT --interval 1h --from 2024-01-01
quantika-cli backtest sma_cross --symbols binance:BTCUSDT --interval 1h --fee-bps 10
quantika-cli sweep sma_cross --symbols SPY,QQQ fast=5..50:5 slow=50..300:25   # every combination
quantika-cli walk sma_cross --symbols SPY,QQQ fast=5..50:5 slow=50..300:25 --train 3y --test 1y
quantika-cli mc sma_cross --symbols SPY,QQQ fast=20 slow=100                  # how much was luck
quantika-cli live sma_cross --symbols binance:BTCUSDT --interval 1m --paper --budget 5000 --max-drawdown 500
quantika-cli                                                 # the terminal app
quantika                                                     # the same, in a window of its own
```

## The terminal app

`quantika-cli` opens a project folder in three panes:

- **Explorer**: the Watchlist, the Data in your catalog and the Venues.
- **Terminal**: shells and coding agents, each in its own pty, as many tabs as you like, resumed
  when you reopen the project. `Alt+T` opens a new tab: Terminal, Claude Code, Codex, Antigravity
  CLI, OpenCode, Copilot CLI, Aider, Qwen Code, Cursor CLI, Amp, Crush, Goose or Droid. Each tab
  shows what its agent is doing: ● working, ? waiting on you, ✓ done, ✗ failed. Quantika never
  sees your agents' credentials.
- **Monitor**: candlestick charts from 1-minute bars to weekly, in real pixels where the terminal
  draws pictures (half blocks elsewhere), with volume and a cursor: `[`/`]` change the timeframe,
  ←/→ or a click move the cursor, `+`/`-` or the wheel zoom, PgUp/PgDn scroll, `l` draws a
  low-pass filter (Ehlers' Super Smoother) of the period you give over the closes. A backtest run:
  its return, sharpe, drawdown and trades, then the rest of its metrics, its first symbol's prices
  with every fill marked, its equity against holding that symbol, its drawdown and its fills.
  Every run, in a table that `s` sorts by return, sharpe, drawdown or trades, where Space marks
  runs to draw their equity together. And the live run's account, positions, equity and log.

A new backtest, and a live run's `e` Edit, open a form: the strategy and its parameters, the
symbols, the interval and dates, a live run's mode (Test account, Simulator or Mainnet) and
the rest under More options. Enter runs it once the command line's own parser takes it, and a
mistake stays in the form, under the field it's about.

Right-click a Terminal or Monitor tab for its menu: a new tab, reopen the tab closed last
(`Alt+Shift+T`), duplicate (`Alt+Shift+D`), rename (`Alt+Shift+R`) or close. Drag a tab to move it.

The footer is the app's menu: Project, Keys, Runs (new backtest, live run, all runs to compare,
every past run),
Claude (the model and effort new tabs start with), Skills, Layout, Theme (21 themes, Quantika
Steel until another is picked) and Stats (what the data home holds on disk, ticks included, and
what the machine and Quantika use), then the project's git branch and changes. `F1` lists every command and its keys. Terminal tabs show the git branch after the
directory in zsh and bash prompts.

`quantika` is the same app in a window of its own, a project per tab, with nothing else to install.
The first time, it asks where to save your projects (`~/Documents/quantika`, say): a name typed
there later starts a project in a folder of its own inside, and Ctrl+P changes where. With more
than one tab, quantika-cli draws the window's tabs on its top row, each with what its agents are
doing. Right-click one for its menu, drag it to move it, middle-click it to close it, or use
Ctrl+Shift+T/R/D/W (new, reopen the last closed, duplicate, close) and Alt+R to rename. The window
keeps its tabs: opened from its icon, it reopens them, and Ctrl+Q asks whether to quit one tab or
all of them. AltGr tapped then 1–9 or ←/→ switches tabs, and Alt+Enter fills the screen.

## Venues and data

A symbol names its venue: `SPY` is Yahoo's, `binance:BTCUSDT` Binance spot, and
`binance-usdm:BTCUSDT` its perpetual.

| Venue | Symbols | What it does | Status |
|---|---|---|---|
| Yahoo Finance | `SPY`, `^GSPC`, `EURUSD=X`, `GC=F`… | Stocks, ETFs, indices, FX and futures: quotes and bars | Live |
| Binance spot | `binance:SYMBOL` | Bars, live feed, orders | Live |
| Binance USDⓈ-M | `binance-usdm:SYMBOL` | Bars, live feed, orders, leverage and shorts | Live |
| Hyperliquid | `hyperliquid:COIN` | Perpetuals: bars, live feed, orders | Live |
| Alpaca | `alpaca:SYMBOL` | US stocks and ETFs on paper and live accounts: bars, live feed, orders | Live |
| OANDA | `oanda:INSTRUMENT` | FX, metals and CFDs on practice and live accounts: bars, live feed, orders, the account tab, and every v20 endpoint through `quantika-cli oanda` | Live |
| Interactive Brokers | | | Planned |

Intervals are `1m`, `5m`, `15m`, `30m`, `1h`, `1d` and `1wk`.

## Commands

| Command | What it does |
|---|---|
| `quantika-cli [FOLDER]` | The terminal app, in a project folder |
| `fetch SYMBOL… [--interval 1d] [--from YYYY-MM-DD]` | Brings bars into the catalog |
| `fetch SYMBOL… --ticks --from YYYY-MM-DD [--to YYYY-MM-DD]` | Brings a Binance symbol's trades, a day at a time from its archive, to replay with `backtest --ticks` |
| `ls` | The catalog's series: symbol, interval, bar count, first and last date |
| `strategies [--json]` | Quantika's strategies and the project's, and their parameters |
| `backtest NAME --symbols A,B [options] [param=value…]` | Runs a strategy over stored bars, or with `--ticks` over the ticks live runs recorded, prints its metrics and keeps the run |
| `sweep NAME --symbols A,B [options] param=5,10 param=50..200:50 … [--by sharpe] [--top 20]` | Backtests every combination of the parameters' values on every core, and lists the best by any metric: see [Tuning one](./docs/strategies.md#tuning-one) |
| `walk NAME --symbols A,B [options] param=… --train 3y --test 1y [--by sharpe]` | Walk-forward: picks the best parameters over each training span, runs them over the span after it, and joins those into one out-of-sample result |
| `mc NAME --symbols A,B [options] [--paths 10000] [--seed 1]` | Monte Carlo: backtests and keeps the run, then redraws its trades at random into many paths and shows how return and drawdown spread |
| `live NAME --symbols binance:A [options] [--paper \| --mainnet]` | Trades a strategy live until Ctrl+C or SIGTERM: see [Live trading](./docs/live.md) |
| `oanda [--live] NAME [ARG…] [key=value…] [--body JSON]` | Calls any of OANDA's v20 endpoints and prints its JSON; with no NAME, lists them |
| `bench [--instruments 100] [--bars 100000]` | How fast the engine replays and backtests, best and median of three |
| `--version` | The installed version |

`backtest`'s options, which `live` takes too:

```text
--interval 1d     --from YYYY-MM-DD   --to YYYY-MM-DD
--cash 100000     --base CCY          (the symbols' shared currency, else USD)
--fee-bps 0       --fee-unit 0        --fee-min 0
--slippage TICKS  --leverage 1        --short   --fractional
--budget N        trade with at most N of the equity
--max-drawdown N  close out and stop once equity is N below its best
--ticks  --latency-ms 0              (backtest: replay recorded ticks, filling orders on them)
```

Symbols priced in another currency than `--base` are valued with Yahoo's FX rate, which
`backtest` fetches if the catalog lacks it.

## On disk

History, ticks and runs live under one folder, `$QUANTIKA_HOME`, in formats simple enough to read
from anything:

```text
$QUANTIKA_HOME/
  catalog.db                         SQLite: instruments, series, runs, fills, watchlist
  bars/<interval>/<id>.bin           one memory-mapped file per instrument and interval
  ticks/<venue>/<SYMBOL>/<date>.bin  what live runs received, one file per UTC day
  live.sock                          the live run, as JSON lines, while one runs
```

| File | Header | Record |
|---|---|---|
| Bars | 64 bytes, `QKBARS01` | 48 bytes: `ts`, `open`, `high`, `low`, `close`, `volume` |
| Ticks | 64 bytes, `QKTICK01` | 56 bytes: `received`, `ts`, `kind`, `price`, `qty`, `ask`, `ask_qty` |

Timestamps are nanoseconds since the epoch, UTC; prices and sizes are `i64` × 10⁻⁹.
[Data](./docs/data.md) has the formats in full.

## Documentation

The same documents are on [quantika.trade/docs](https://quantika.trade/docs/).

| Document | Contents |
|---|---|
| [Architecture](./docs/architecture.md) | The crates, the one engine loop, events, the simulated venue, risk, metrics |
| [Data](./docs/data.md) | `$QUANTIKA_HOME`, the bar and tick file formats, the catalog, what `fetch` does per source |
| [Strategies](./docs/strategies.md) | Writing one, registering it, testing it, tuning it with sweeps, walk-forward and Monte Carlo |
| [Live trading](./docs/live.md) | Testnet, paper and mainnet; Binance keys; OANDA practice and live accounts and the `oanda` command; replaying a run's ticks; the live daemon and its socket |
| [CONTRIBUTING.md](./CONTRIBUTING.md) | Branches, Conventional Commits, the test lanes, CI, releases |
| [SECURITY.md](./SECURITY.md) | Reporting a vulnerability, and handling exchange keys |
| [CHANGELOG.md](./CHANGELOG.md) | Every version, generated from the commit history |

## Repository layout

```text
crates/
  core/         shared types: fixed-point numbers, time, instruments, bars, orders, fills
  data/         storage (mmap bar files, SQLite catalog) and inbound connectors (Yahoo, Binance)
  engine/       the event loop: replay, simulated venue, portfolio, risk, metrics
  exec/         outbound connectors: live order entry (Binance)
  strategies/   the strategies that ship, and their registry; yours go in your project
  run/          the commands, and building and running a project's own strategies
  cli/          quantika-cli: the terminal app; tests/cli.rs is the end-to-end lane
desktop/        quantika: the app's own window, running quantika-cli, a project per tab
site/           quantika.trade: the website, in Astro, built from this repository
docs/           the documentation, also served at quantika.trade/docs
install.sh      the one-line installer, served at quantika.trade/install.sh
```

## Development

```sh
make check   # format, clippy, rustdoc, unit and end-to-end tests: the CI gate
make hooks   # Conventional Commit messages, and no pushes straight to main
```

Every merge to `main` is released: semantic-release reads the Conventional Commits since the
last tag, bumps the version in `Cargo.toml`, writes [CHANGELOG.md](./CHANGELOG.md) and publishes
a GitHub Release. [CONTRIBUTING.md](./CONTRIBUTING.md) has the test lanes, the CI checks and the
release flow in full.

The website lives in [`site/`](./site/): `npm run dev` serves it, `npm run deploy` publishes it.
It reads its facts (the version, venues, agents, metrics) from the Rust code at build time, so it
fails to build rather than drift from it.

## License

[Apache License 2.0](./LICENSE). Quantika is software, not investment advice; trading carries
risk of loss.
