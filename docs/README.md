# Quantika documentation

The [README](../README.md) is the tour: what Quantika is, how to install it, the commands. These
pages go into how it works.

| Document | Read it when you want to know |
|---|---|
| [Architecture](./architecture.md) | How the crates fit together, how one engine loop runs backtests and live runs, how orders fill, what the metrics mean |
| [Data](./data.md) | Where data lives, the bar and tick file formats, the catalog's tables, what `fetch` does for each source |
| [Strategies](./strategies.md) | How to write a strategy, register it, test it, and tune its parameters without fooling yourself |
| [Live trading](./live.md) | How to trade on the testnet, on paper or on mainnet, how to replay a run's ticks, and how the live daemon and the TUI talk |

For working on Quantika itself — branches, commits, the test lanes, CI and releases — see
[CONTRIBUTING.md](../CONTRIBUTING.md). For keys and vulnerability reports, see
[SECURITY.md](../SECURITY.md).

Each crate's API is documented in its source; `cargo doc --workspace --no-deps --open` renders it.
