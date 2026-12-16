# Data

## Where it lives

Everything is under one folder, `$QUANTIKA_HOME`, or if that is unset `$XDG_DATA_HOME/quantika`,
or `~/.local/share/quantika`:

```text
$QUANTIKA_HOME/
  catalog.db              SQLite: instruments, series, runs, fills, the watchlist
  bars/<interval>/<id>.bin  one file per instrument and interval
  ticks/<venue>/<SYMBOL>/<YYYY-MM-DD>.bin
                          the quotes and trades live runs received, or Binance's
                          archives held, one file per day (UTC)
  live.sock               the live run's socket, while one runs
  live.log                what the last live run started from the TUI printed
```

Point `QUANTIKA_HOME` somewhere else to keep separate sets of data, as the end-to-end tests do.

The terminal app's settings and each project's session — its Terminal tabs and Monitor tabs — are
not data, and live apart from it: `~/.config/quantika/config.json` and
`~/.config/quantika/sessions/` (under `$XDG_CONFIG_HOME` if that is set).

## Bar files

A bar file is a 64-byte header, then 48-byte bars sorted by time, with no duplicates. It is read
zero-copy through a memory map, so a backtest over a series in the page cache costs no parsing.

```text
header   bytes 0..8    magic "QKBARS01"
         bytes 8..12   format version, u32 little-endian (1)
         bytes 12..16  record size, u32 (48)
         bytes 16..24  interval in nanoseconds, i64
         bytes 24..64  zero
bar      ts      i64   when the bar opened, nanoseconds since the epoch, UTC
         open    i64   price in 10⁻⁹
         high    i64
         low     i64
         close   i64
         volume  i64   quantity in 10⁻⁹
```

All little-endian. The header is checked on every open: a file of another interval, or not a bar
file at all, is refused rather than misread.

Writes keep readers safe. A **replace** writes a new file and renames it over the old one, so a
reader mapped on the old file keeps seeing it whole. An **append** only adds bars; a bar with the
same time as the last one replaces it, as a refetch of a bar that was still forming does. A torn
last record, from a crash mid-append, is left out on read and cut off on the next append.

## Tick files

Every live run records the quotes and trades its feed receives, so `backtest --ticks` can replay
what the engine actually saw ([Live trading](./live.md#replaying-a-run)). `fetch --ticks` adds
Binance's archived trades, each taken as received when it happened: the archive keeps no quotes
of these years, so a replay of them fills on trades alone
([Architecture](./architecture.md#on-ticks)). Testnet ticks go under the
venue's name with `-testnet` after it (`binance-testnet`, `binance-usdm-testnet`), apart from the
market's. OANDA's go under `oanda` whether the run is on practice or live, as practice is priced
like live. OANDA has no public trades, so its ticks are quotes only.

```text
header   bytes 0..8    magic "QKTICK01"
         bytes 8..12   format version, u32 little-endian (1)
         bytes 12..16  record size, u32 (56)
         bytes 16..64  zero
tick     received  i64  when it reached us, by our clock
         ts        i64  when the venue says it happened
         kind      i64  1 a quote, 2 a trade
         price     i64  a quote's bid, or a trade's price, in 10⁻⁹
         qty       i64  its size
         ask       i64  a quote's ask; zero for a trade
         ask_qty   i64  its size
```

Ticks are kept in the order they arrived, quotes and trades together. The recorder runs on the
feed's thread after the engine has the event, so trading never waits on the disk; writes reach the
file within a second, and a crash can lose that second. The first disk error stops the recording,
with a note in the log, never the feed. A later run on the same day cuts off a half-written last
record and appends after it.

Nothing deletes old days, and they add up: BTCUSDT's best bid and offer alone is about 0.85 GB a
day.

## The catalog

`catalog.db` is SQLite in WAL mode. Its tables:

| Table | Holds |
|---|---|
| `instruments` | Symbol, venue, asset class, currency, tick, lot, multiplier and name; one row per symbol and venue |
| `series` | For each instrument and interval stored: first and last bar, bar count, source and when it was updated |
| `runs` | Each backtest and live run: strategy, the command that ran it, its range, metrics and equity curve |
| `fills` | Each run's fills |
| `watchlist` | The Explorer's Watchlist tab; a new catalog starts with indices, rates, commodities, crypto and FX |

## Symbols

| Written | Source | Example |
|---|---|---|
| `SYMBOL` | Yahoo Finance | `SPY`, `^GSPC`, `EURUSD=X`, `GC=F`, `BTC-USD` |
| `binance:SYMBOL` | Binance spot | `binance:BTCUSDT` |
| `binance-usdm:SYMBOL` | Binance USDⓈ-M futures | `binance-usdm:BTCUSDT` |
| `oanda:INSTRUMENT` | OANDA: FX, metals and CFDs | `oanda:EUR_USD`, `oanda:XAU_USD` |

## What `fetch` does

`quantika-cli fetch SYMBOL… [--interval 1d] [--from YYYY-MM-DD]` brings bars into the catalog,
from where the series ends, so running it again only adds what is new.

**Yahoo** history is fetched with `curl`. Daily and weekly series are fetched whole, from `--from`
or the start, and **replace** what was stored: a dividend adjusts every bar before it, so stored
history goes stale. Bars are split- and dividend-adjusted, gaps and duplicates are left out, and
so is the bar still forming. Prices quoted in pence, cents or agorot (London, Johannesburg, Tel
Aviv) are converted to pounds, rand and shekels. Intraday history only goes back as far as Yahoo
keeps it:

| Interval | How far back |
|---|---|
| `1m` | 29 days |
| `5m`, `15m`, `30m` | 59 days |
| `1h` | 729 days |
| `1d`, `1wk` | all of it |

**Binance** history under an hour comes a month a file from
[data.binance.vision](https://data.binance.vision), Binance's archive, for the months before this
one; the rest comes from production's REST klines, 1000 bars a request, paced to stay inside the
request weight. A year of minutes takes under a minute, most of it this month's. Intraday series
start 30 days back the first time unless `--from` says otherwise. Each instrument's tick, lot and
currency come from the exchange's own description of it.

`quantika-cli fetch SYMBOL… --ticks --from YYYY-MM-DD [--to YYYY-MM-DD]` brings a Binance symbol's
trades, a day a file from the archive, into its [tick files](#tick-files), to replay. A day that
has a file already keeps it, as one a live run recorded does, and the archive has a day's file
the day after. Busy days are large: a day of BTCUSDT futures is a few million trades, over
100 MB.

**OANDA** history comes from its v20 candles, mid prices, 5000 a request, through the practice
account's token if `QUANTIKA_OANDA_PRACTICE_TOKEN` is set, else the live one's
([Live trading](./live.md#oanda)). Days start at midnight UTC and weeks on Mondays, as Binance's
do, and a bar's volume is how many prices it had. Intraday series start 30 days back the first
time. Tick, lot and currency come from the account's description of the instrument: the currency
is the quote's, `USD` for `EUR_USD`.
