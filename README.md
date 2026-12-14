<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/brand/logo-dark.svg">
    <img alt="Quantika" src="./assets/brand/logo-light.svg" width="560">
  </picture>
</p>

[![CI](https://github.com/alexcolls/quantika/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/alexcolls/quantika/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/alexcolls/quantika?sort=semver&display_name=tag&color=22863a)](https://github.com/alexcolls/quantika/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.89%2B-CE422B?logo=rust&logoColor=white)](./Cargo.toml)
[![Conventional Commits](https://img.shields.io/badge/Conventional%20Commits-1.0.0-fe5196)](https://www.conventionalcommits.org/)
[![License](https://img.shields.io/badge/License-Apache%202.0-blue)](./LICENSE)
[![Security](https://img.shields.io/badge/Security-policy-B91C1C)](./SECURITY.md)

A local-first platform for building and testing trading algorithms and agents, in Rust.

Quantika keeps market history on your own disk, runs strategies over it in an event-driven
backtest engine, and runs the **same** strategy, through the **same** engine, live against an
exchange. It is a terminal app (`quantika-cli`), with Claude Code and other coding agents in a
pane beside the charts, a set of commands, and a WezTerm window of its own (`quantika`).

| | |
|---|---|
| Version | [Latest release](https://github.com/alexcolls/quantika/releases/latest) — semantic-release on every merge to `main` · [CHANGELOG](./CHANGELOG.md) |
| Language | Rust 2024 edition, 1.89 or newer |
| Data | Yahoo Finance (stocks, ETFs, indices, FX, futures); Binance spot and USDⓈ-M futures |
| Live trading | Binance spot and USDⓈ-M: testnet by default, paper, or mainnet |
| Storage | Memory-mapped bar and tick files and a SQLite catalog, under `$QUANTIKA_HOME` |
| Engine | One event loop for backtests and live runs; fixed-point prices, so every run reproduces |
| Platform | Linux |
| License | Apache 2.0 — [LICENSE](./LICENSE) |
| Security | [SECURITY.md](./SECURITY.md) |
| Contributing | [CONTRIBUTING.md](./CONTRIBUTING.md) |

## Documentation

This file is the tour. Depth lives in [docs/](./docs/README.md).

| Document | Contents |
|---|---|
| [Architecture](./docs/architecture.md) | The crates, the one engine loop, events, the simulated venue, risk, metrics |
| [Data](./docs/data.md) | `$QUANTIKA_HOME`, the bar and tick file formats, the catalog, what `fetch` does per source |
| [Strategies](./docs/strategies.md) | Writing one, registering it, testing it |
| [Live trading](./docs/live.md) | Testnet, paper and mainnet; Binance keys; replaying a run's ticks; the live daemon and its socket |
| [CONTRIBUTING.md](./CONTRIBUTING.md) | Branches, Conventional Commits, the test lanes, CI, releases |
| [SECURITY.md](./SECURITY.md) | Reporting a vulnerability, and handling exchange keys |
| [CHANGELOG.md](./CHANGELOG.md) | Every version, generated from the commit history |

## Quick start

You need Rust 1.89 or newer, `curl` (history is fetched with it) and a C compiler (SQLite is built
from source).

```sh
git clone https://github.com/alexcolls/quantika && cd quantika
make install                 # quantika-cli and quantika into ~/.cargo/bin, plus its menu entry

quantika-cli fetch SPY QQQ   # daily bars from Yahoo, into the catalog
quantika-cli backtest sma_cross --symbols SPY,QQQ fast=20 slow=100
quantika-cli                 # the terminal app
quantika                     # the same, in a window of its own
```

Binaries are built for the CPU they are built on (`target-cpu=native` in
[`.cargo/config.toml`](./.cargo/config.toml)), so build on the machine that runs them.

## Commands

| Command | What it does |
|---|---|
| `quantika-cli [FOLDER]` | The terminal app, in a project folder: Explorer (Watchlist, Data, Venues), Terminal (shells, Claude Code and other coding agents) and Monitor (charts, backtest runs, the live run). `F1` lists every command and its keys |
| `fetch SYMBOL… [--interval 1d] [--from YYYY-MM-DD]` | Brings bars into the catalog. `SPY` is Yahoo's, `binance:BTCUSDT` Binance spot, `binance-usdm:BTCUSDT` its futures |
| `ls` | The catalog's series: symbol, interval, bar count, first and last date |
| `strategies` | The registered strategies and their parameters |
| `backtest NAME --symbols A,B [options] [param=value…]` | Runs a strategy over stored bars, or with `--ticks` over the ticks live runs recorded, prints its metrics and keeps the run |
| `live NAME --symbols binance:A [options] [--paper \| --mainnet]` | Trades a strategy live until Ctrl+C or SIGTERM — see [Live trading](./docs/live.md) |
| `bench [--instruments 100] [--bars 100000]` | How fast the engine replays and backtests, best and median of three |

Intervals are `1m`, `5m`, `15m`, `30m`, `1h`, `1d` and `1wk`. `backtest`'s options:

```text
--interval 1d  --from YYYY-MM-DD  --to YYYY-MM-DD
--cash 100000  --base CCY        (the symbols' shared currency, else USD)
--fee-bps 0    --fee-unit 0      --fee-min 0
--slippage TICKS  --leverage 1   --short  --fractional
--ticks  --latency-ms 0         (replay recorded ticks, filling orders on them)
```

Symbols priced in another currency than `--base` are valued with Yahoo's FX rate, which
`backtest` fetches if the catalog lacks it. A backtest prints `total_return`, `cagr`,
`volatility`, `sharpe`, `sortino`, `max_drawdown`, `calmar`, `trades`, `win_rate`,
`profit_factor`, `exposure`, `turnover`, `fees` and `final_equity`, and keeps the run, its equity
curve and its fills in the catalog for the TUI to show.

## Layout

```text
crates/
  core/         shared types: fixed-point numbers, time, instruments, bars, orders, fills
  data/         storage (mmap bar files, SQLite catalog) and inbound connectors (Yahoo, Binance)
  engine/       the event loop: replay, simulated venue, portfolio, risk, metrics
  exec/         outbound connectors: live order entry (Binance)
  strategies/   strategies, and the registry the CLI and TUI run them by name from
  cli/          quantika-cli: the terminal app and the commands; tests/cli.rs is the end-to-end lane
desktop/        quantika: WezTerm windows running quantika-cli, a project per tab, in your config
assets/brand/   the logo, the app icon and the social preview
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

## Brand

<img src="./assets/brand/icon.svg" alt="The Quantika app icon" width="112" align="right">

A steel cube cut on a diagonal, its halves slid apart along the cut, light leaking from the edge.
Every asset is in [`assets/brand/`](./assets/brand/); its `index.html`, opened in a browser, shows
them side by side at every size.

| File | What it is for |
|---|---|
| [`icon.svg`](./assets/brand/icon.svg) | The app icon. `make install` puts it in your desktop's menu and dock, with `quantika`'s entry |
| [`icon.png`](./assets/brand/icon.png) | The app icon as a 512 px bitmap, where an SVG won't do: avatars, chat apps |
| [`logo-dark.svg`](./assets/brand/logo-dark.svg) | The cube and the wordmark, on a transparent ground, for dark backgrounds |
| [`logo-light.svg`](./assets/brand/logo-light.svg) | The same for light backgrounds, its steel darker so the cube's top still reads |
| [`social.png`](./assets/brand/social.png) | GitHub's social preview, 1280×640: upload it in the repository's Settings |

Colours: ground `#0B0E14`; steel `#DFE3E7` to `#51555C`; the edge `#5BE9F5` to `#0596A8`; ink
`#E6E9EF` on dark and `#151920` on light.

## License

[Apache License 2.0](./LICENSE).
