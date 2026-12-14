# Quantika — Changelog

All notable changes to Quantika are documented here. This file is generated from the commit history by semantic-release — do not edit it by hand.

Every Conventional Commit type is listed. While Quantika is 0.x, a `feat` or a breaking change cuts a minor and every other type a patch; `1.0.0` is a tag the repo owner pushes by hand. `0.1.0` is the baseline tag the automation started from; its section is the history before it.

## 0.1.0 (2026-12-13)

### Features

* **cli:** add fetch, ls, backtest and bench commands and the TUI ([f8b55e4](https://github.com/alexcolls/quantika/commit/f8b55e4af4e52c24dd3938895c10bb1075b4b8f9))
* **cli:** add the live command and Binance symbols ([a3454c2](https://github.com/alexcolls/quantika/commit/a3454c23c5836414ededad8a70b37494f61f0a42))
* **cli:** add the Live tab ([cd04576](https://github.com/alexcolls/quantika/commit/cd0457624c23761b8116348c9934f77edfcbeffb))
* **cli:** serve live runs on a Unix socket ([ab1ba4e](https://github.com/alexcolls/quantika/commit/ab1ba4ea19482948ad9f07f8fe5cca0723b07fa5))
* **cli:** start live runs as processes the Live tab attaches to ([680ea6c](https://github.com/alexcolls/quantika/commit/680ea6c927efe8349b5857812678bd066a907a0e))
* **cli:** time each bench stage three times and show best and median ([09a18b4](https://github.com/alexcolls/quantika/commit/09a18b4b0d204a7c266f65ed906e3d93a142f5cd))
* **core:** add fixed-point numbers, time, instruments, bars and orders ([1f80ef7](https://github.com/alexcolls/quantika/commit/1f80ef7292c7e1e4c88196805be60659c395fd02))
* **data:** add Binance spot and USD-M history and live market feed ([86a23e5](https://github.com/alexcolls/quantika/commit/86a23e5edb59e87da93e6b1fcf36e0df3f3e4718))
* **data:** add mmap bar store, SQLite catalog and Yahoo connector ([309af95](https://github.com/alexcolls/quantika/commit/309af954ae462ab6dc2204647761ed24191e6dc8))
* **data:** let an app take connector notes instead of stderr ([83f0dcd](https://github.com/alexcolls/quantika/commit/83f0dcdf06c00f4143e88d2df461c9d30ba2b117))
* **desktop:** add WezTerm launcher that runs quantika-cli in the user's config ([8345296](https://github.com/alexcolls/quantika/commit/8345296842cb177a1e4f894da4aaeffde73ad44e))
* **engine:** add event-driven backtest engine ([24e4886](https://github.com/alexcolls/quantika/commit/24e4886c026c0eed6de6c82c0da757a96201c3fc))
* **engine:** trade live on a channel of events through a venue ([4a2c64b](https://github.com/alexcolls/quantika/commit/4a2c64bccd7682dd72f300834b4f113066d8e06c))
* **exec:** place and cancel Binance orders over the WebSocket API ([dd2a168](https://github.com/alexcolls/quantika/commit/dd2a16847513cd0c1efea0c505cc85994997ec54))
* **strategies:** add buy-and-hold, SMA crossover and a registry ([562b422](https://github.com/alexcolls/quantika/commit/562b42278212e40851477919a2220450c2f9c753))
* **strategies:** start registered strategies live ([56f310e](https://github.com/alexcolls/quantika/commit/56f310ec93f7bab0dc97d6ec796f31f071d10cbb))

### Bug Fixes

* **core:** print prices, quantities and money exactly ([e0daaaf](https://github.com/alexcolls/quantika/commit/e0daaaf38171f13fb49f75eedd14d89dd18fd5ee))

### Performance Improvements

* **engine:** pack the replay heap key into one u128 ([7299d13](https://github.com/alexcolls/quantika/commit/7299d13a19905bfe05f5ec42c686fec41f4d611a))
* **engine:** sum gross exposure in submit only for orders that add exposure ([429ff9e](https://github.com/alexcolls/quantika/commit/429ff9e5cc59d9b9e5d9b4adbd9aae8bffdcada0))

### Code Refactoring

* **cli:** run the live command on a stop flag and callbacks ([f784737](https://github.com/alexcolls/quantika/commit/f7847375cb68b1bac21a90bf971be877da9e52c2))
* **data:** share History and the curl fetch between connectors ([5f7c14a](https://github.com/alexcolls/quantika/commit/5f7c14a8537a79f7530fdc686ad57db5344b34e5))

### Build System

* add cargo workspace with a release profile tuned for speed ([8e6d184](https://github.com/alexcolls/quantika/commit/8e6d184bc299d37f53f22269af7ceeb42c79cc4e))

### Chores

* **skills:** add ml4t backtesting and research skills ([9c43188](https://github.com/alexcolls/quantika/commit/9c4318835b98ddabb850fd229f0a5516ca9194b9))
* **skills:** add rust-low-latency skill ([e00b026](https://github.com/alexcolls/quantika/commit/e00b026242918dd69c6efb50f9670dce28256825))
