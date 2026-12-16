# Live trading

```sh
quantika-cli live NAME --symbols binance:A,B [--interval 1m] [--from YYYY-MM-DD]
                       [--paper | --mainnet] [backtest's options…] [param=value…]
```

A live run trades a registered strategy on Binance, spot or USDⓈ-M futures, or on
[OANDA](#oanda), through the same engine a backtest uses, until Ctrl+C or SIGTERM. Stopping it keeps the run in the catalog like a
backtest, with its equity curve and fills.

## Three modes

| Mode | Orders go to | Prices come from | Keys |
|---|---|---|---|
| testnet (default) | Binance's testnet | The testnet, so fills and prices come from the same book | Testnet keys |
| `--paper` | The simulator, which fills them on the live quotes and trades, as a replay of the run will | Binance's production feed | None |
| `--mainnet` | Binance, with real money | Binance's production feed | Mainnet keys |

A testnet or mainnet run starts from what the Binance account holds; `--cash` sets only a
`--paper` run's starting cash. The TUI asks you to type `yes` before it starts a `--mainnet` run.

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

## OANDA

`oanda:` symbols, like `oanda:EUR_USD,GBP_USD`, trade at OANDA. A run uses a **practice** (demo)
account by default and a **live** one with `--mainnet`, which needs `--budget` and
`--max-drawdown` as on Binance. `--paper` fills on the simulator with OANDA's prices.

```sh
export QUANTIKA_OANDA_PRACTICE_TOKEN=…     # from OANDA's hub, for practice accounts
export QUANTIKA_OANDA_LIVE_TOKEN=…         # for live accounts; a token works on its own only
export QUANTIKA_OANDA_PRACTICE_ACCOUNT=101-…   # only if the token reaches several accounts
export QUANTIKA_OANDA_LIVE_ACCOUNT=001-…
```

- Orders go out over v20 REST, a request each: markets fill-or-kill, limits and stops good till
  canceled. They reduce a position before opening the other way, so hedging accounts stay
  netted. Fills, cancels and rejects come back on the account's transaction stream.
- The run starts from the account's balance and its positions in the run's symbols, and reads
  them again whenever the transaction stream reconnects, along with the units each of the run's
  orders still has pending. It then passes on only the transactions after the account's last one.
  A symbol held both long and short is refused.
- Deposits and withdrawals, including those made while the stream was down, reach the run as
  transfers. They change its cash but not its drawdown limit.
- An account kept in another currency than the symbols are priced in, like a euro account trading
  `EUR_USD`, is converted at OANDA's rates. The run counts in the symbols' currency, dollars here.
- Quotes come from the pricing stream, at most 4 a second a symbol. OANDA streams no bars, so the
  run asks for each about 2 seconds after it closes, and again while one is late and the market is
  open.
- OANDA takes 2 new connections a second, and every request is one, so this process spaces them
  500 ms apart.

`quantika-cli oanda` reaches every v20 endpoint, on practice or with `--live`, and prints its JSON:

```sh
quantika-cli oanda                                   # lists the endpoints
quantika-cli oanda summary
quantika-cli oanda pricing instruments=EUR_USD,USD_JPY
quantika-cli oanda candles EUR_USD granularity=H1 count=10
quantika-cli oanda create-order --body '{"order":{"type":"MARKET","instrument":"EUR_USD","units":"100"}}'
quantika-cli oanda close-trade 6397
quantika-cli oanda --live transactions-since id=1200
quantika-cli oanda price-stream instruments=EUR_USD   # until Ctrl+C
```

In the TUI, Enter on *Oanda practice* or *Oanda live* in the Explorer's Venues tab opens the
account in the Monitor: its balance, NAV and margin, its positions, trades and pending orders,
read every 3 seconds. `x` closes the selected position or trade, or cancels the order, once you
confirm, by typing `yes` on a live account.

## How a run goes

1. **History.** Each symbol is fetched into the catalog, from `--from` or the last 1000 bars of
   `--interval` (one minute by default).
2. **Warm-up.** The strategy runs over that history with its orders refused, so its indicators are
   ready.
3. **Account.** Outside paper runs, the run reads the account before its first live bar and takes
   it as its own. On spot, the quote currency's balance is the cash and the symbols' assets are the
   positions (BTC for BTCUSDT). On USDⓈ-M, it takes the wallet balance and each position at
   Binance's entry price, so equity is the wallet plus unrealized PnL. If the read fails, or a
   symbol is held in hedge mode, the run doesn't start and says why.
4. **Live.** The engine takes events from Binance's feed — best bids and offers, trades, and bars as
   they close — and, outside paper runs, from the account's user data stream: fills, and orders
   cancelled or refused. Every quote and trade is recorded to `$QUANTIKA_HOME/ticks/`
   ([Data](./data.md#tick-files)). One WebSocket connection, logged on once with the Ed25519 key,
   places and cancels orders without signing each one.
5. **Missed bars.** Whenever the bar stream connects, it first fetches from REST the bars that
   closed since each symbol's last one, from the testnet's REST for a testnet run. That covers both
   the gap between the history and the feed's start and the bars missed while reconnecting. A bar
   that a newer one has already replaced updates the strategy's view, but its orders are refused,
   as in warm-up, so a long gap doesn't place orders at today's prices on old signals.
6. **Reconnects.** After the connection to Binance comes back, the run reads the account again and
   asks after each of its orders that may still be open; those that closed meanwhile close in the
   engine too. Order updates are held back while the account is read, then let through minus the
   fills the account already includes, so none is lost or counted twice. If that read fails, the
   log says so and the held updates go through as they are.
7. **Stop.** Ctrl+C or SIGTERM stops the run. Orders still open at Binance are reported, not
   cancelled.

A run trades on one market: its symbols are all spot or all USDⓈ-M, and priced in one currency.

## Replaying a run

```sh
quantika-cli backtest NAME --symbols binance:BTCUSDT --interval 1m --ticks [--latency-ms N]
```

A backtest with `--ticks` replays the quotes and trades live runs recorded, and Binance trades
`fetch --ticks` brought ([Data](./data.md#tick-files)), with the simulator filling orders on them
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

- A run treats everything the account holds in its symbols as its own: a strategy going flat sells
  coins that were there before it started. Give each strategy its own sub-account.
- Live bars are not stored (a tick replay fetches them), and nothing deletes old tick files.
- In a replay, bars arrive exactly at their close; in a live run they arrive 100–200 ms later.
- An order partly filled while the connection was down keeps its old remaining quantity in the
  engine until it closes. That only matters to strategies that leave orders resting on the book.
- OANDA's daily financing isn't counted as it's charged: a run's equity drifts from the account's
  NAV by it until a reconnect reads the account again. OANDA's bars come about 2 seconds after
  they close, not 100–200 ms.
- Binance, Hyperliquid, Alpaca and OANDA are the venues. IBKR is planned.
