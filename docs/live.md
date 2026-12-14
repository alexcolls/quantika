# Live trading

```sh
quantika-cli live NAME --symbols binance:A,B [--interval 1m] [--from YYYY-MM-DD]
                       [--paper | --mainnet] [backtest's options…] [param=value…]
```

A live run trades a registered strategy on Binance, spot or USDⓈ-M futures, through the same engine
a backtest uses, until Ctrl+C or SIGTERM. Stopping it keeps the run in the catalog like a
backtest, with its equity curve and fills.

## Three modes

| Mode | Orders go to | Prices come from | Keys |
|---|---|---|---|
| testnet (default) | Binance's testnet | The testnet, so fills and prices come from the same book | Testnet keys |
| `--paper` | The simulator, which fills them on the live quotes and trades, as a replay of the run will | Binance's production feed | None |
| `--mainnet` | Binance, with real money | Binance's production feed | Mainnet keys |

The TUI asks you to type `yes` before it starts a `--mainnet` run.

## Keys

Orders need two environment variables, set where `quantika-cli` runs:

```sh
export QUANTIKA_BINANCE_KEY=…                          # the API key Binance gave you
export QUANTIKA_BINANCE_SECRET_FILE=~/.config/quantika/binance.pem
```

The secret file is an Ed25519 private key in PKCS#8 PEM. Make one, and give Binance its public
half:

```sh
openssl genpkey -algorithm ed25519 -out ~/.config/quantika/binance.pem
chmod 600 ~/.config/quantika/binance.pem
openssl pkey -in ~/.config/quantika/binance.pem -pubout   # register this with Binance
```

Testnet and mainnet keys are separate. See [SECURITY.md](../SECURITY.md#exchange-keys) for how to
scope a mainnet key.

## How a run goes

1. **History.** Each symbol is fetched into the catalog, from `--from` or the last 1000 bars of
   `--interval` (one minute by default).
2. **Warm-up.** The strategy runs over that history with its orders refused, so its indicators are
   ready.
3. **Live.** The engine takes events from Binance's feed — best bids and offers, trades, and bars as
   they close — and, outside paper runs, from the account's user data stream: fills, and orders
   cancelled or refused. Every quote and trade is recorded to `$QUANTIKA_HOME/ticks/`
   ([Data](./data.md#tick-files)). One WebSocket connection, logged on once with the Ed25519 key,
   places and cancels orders without signing each one.
4. **Stop.** Ctrl+C or SIGTERM stops the run. Orders still open at Binance are reported, not
   cancelled.

A run trades on one market: its symbols are all spot or all USDⓈ-M, and priced in one currency.

## Replaying a run

```sh
quantika-cli backtest NAME --symbols binance:BTCUSDT --interval 1m --ticks [--latency-ms N]
```

A backtest with `--ticks` replays the quotes and trades live runs recorded
([Data](./data.md#tick-files)), with the simulator filling orders on them
([Architecture](./architecture.md#on-ticks)):

- It spans the days recorded, unless `--from` and `--to` say otherwise.
- The strategy warms up on the bars before the first tick, as in a live run, then gets the rest of
  the bars and the ticks, merged in time order. Live runs don't keep their bars, so the bars that
  closed while the ticks were recorded are fetched first if the catalog lacks them.
- Ticks replay at the time each one reached us, so the strategy sees them when the live engine
  did. `--latency-ms` delays each order's arrival at the simulated venue.
- It replays the market's ticks, which paper and mainnet runs record; testnet ticks are kept apart
  and not replayed.
- The run is kept as `NAME ticks`.

Paper runs fill on the live ticks with no latency, so a paper run and its replay fill alike.

## The daemon and the TUI

`quantika-cli live` is a process of its own, so closing the TUI never stops trading. It serves
its run on a Unix socket, `$QUANTIKA_HOME/live.sock`, and there is one run at a time: a second
`live` refuses to start while the socket answers.

The terminal app starts runs from the footer's Runs popover (`Live run…`) as such processes
(detached, in a process group of their own, printing to `$QUANTIKA_HOME/live.log`), follows one
in a Monitor tab — its account, open orders, equity and log — attaches to a run already going when
it starts, and stops one by asking it to.

The socket speaks JSON lines. On connecting, a client gets the whole run so far, then one update
per change:

| Line | When |
|---|---|
| The `Run`: its command, start time, whether it is running, the last snapshot, the starting equity, the equity curve and the log | Once, on connecting |
| `Said`: a log line, and whether it is an error | A fill, a closed bar, a connector note |
| `Snap`: the account — equity, holdings with entry, mark and PnL, open orders, and how late the last market trade arrived | After every fill, closed order and closed bar, every quarter second when the market is quiet, and at most every 100 ms in between |
| `Done`: the final report, or why the run failed | Once, at the end |

A client may send one line: `stop`. The types are `Run`, `Update` and `Snapshot` in
[`crates/cli/src/live.rs`](../crates/cli/src/live.rs).

## What it does not do yet

- A run starts flat, with `--cash`, whatever the account holds, and follows only its own orders.
  Reading the account's balances, positions and open orders on start and on reconnect comes with
  account reconciliation.
- Live bars are not stored (a tick replay fetches them), and nothing deletes old tick files.
- In a replay, bars arrive exactly at their close; in a live run they arrive 100–200 ms later.
- Bars that close while the feed reconnects are missed, and an order update lost while the user
  data stream reconnects is not recovered.
- Binance is the only venue. Hyperliquid, Alpaca, Oanda and IBKR are planned, in that order.
