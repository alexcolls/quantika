# Quantika — Changelog

All notable changes to Quantika are documented here. This file is generated from the commit history by semantic-release — do not edit it by hand.

Every Conventional Commit type is listed. While Quantika is 0.x, a `feat` or a breaking change cuts a minor and every other type a patch; `1.0.0` is a tag the repo owner pushes by hand. `0.1.0` is the baseline tag the automation started from; its section is the history before it.

## [0.12.0](https://github.com/nexow-ai/quantika/compare/v0.11.0...v0.12.0) (2026-12-15)

### Features

* **cli:** fetch, chart and trade ibkr: symbols ([a0651e3](https://github.com/nexow-ai/quantika/commit/a0651e34b66a95c8f0d223e6e1680a89807137fd))
* **data:** fetch and poll US stock bars from Interactive Brokers ([4e97637](https://github.com/nexow-ai/quantika/commit/4e9763793fa16c0511786c721e52f43143b4b81c))
* **exec:** trade US stocks through Interactive Brokers ([5f5702e](https://github.com/nexow-ai/quantika/commit/5f5702e5344ffebfd037d55d78e8eb9e3f262029))

### Code Refactoring

* **data:** share the bar poll schedule between feeds ([8655f0c](https://github.com/nexow-ai/quantika/commit/8655f0ceaee3fa3a852addf4ca95cfa6389fda64))

## [0.11.0](https://github.com/nexow-ai/quantika/compare/v0.10.0...v0.11.0) (2026-12-15)

### Features

* **cli:** add the oanda command and an OANDA account tab ([f2a3bfc](https://github.com/nexow-ai/quantika/commit/f2a3bfc0e2f88c5d4214b3b8485d1993182daf73))
* **cli:** fetch, backtest and run live on oanda: symbols ([f96abfa](https://github.com/nexow-ai/quantika/commit/f96abfaaed5c8721f7febe20be7b9c443f5afecd))
* **data:** add OANDA v20 data, practice and live ([8fb2679](https://github.com/nexow-ai/quantika/commit/8fb26794c31afd795d040479ec2c94e4dd210611))
* **exec:** trade OANDA practice and live accounts ([4800712](https://github.com/nexow-ai/quantika/commit/48007127a695e6e88134f31d136e53dc1280be35))

### Documentation

* document the OANDA venue ([aa21681](https://github.com/nexow-ai/quantika/commit/aa21681e6d8701e6c044d78ca85d000913f0f6b6))
* **site:** list OANDA among the venues ([325f330](https://github.com/nexow-ai/quantika/commit/325f330654cd2efd1ba7986c37599badae6e203d))

## [0.10.0](https://github.com/nexow-ai/quantika/compare/v0.9.0...v0.10.0) (2026-12-15)

### Features

* **cli:** fetch, chart and trade alpaca: symbols ([ae9d068](https://github.com/nexow-ai/quantika/commit/ae9d0686e2692e61bd892f01f6de9d27e2c566cb))
* **core:** read and write RFC 3339 times ([d4decd4](https://github.com/nexow-ai/quantika/commit/d4decd4aed8124f070686516f5266f1cc82c4a27))
* **data:** add Alpaca US stocks' bars and live feed ([ac8c2a3](https://github.com/nexow-ai/quantika/commit/ac8c2a3786359a25d5e3077aace5af5f4ddaa130))
* **exec:** trade US stocks at Alpaca ([9b7e093](https://github.com/nexow-ai/quantika/commit/9b7e09378a65fcd5e7b3399ae6ea3c034365f3fe))

## [0.9.0](https://github.com/nexow-ai/quantika/compare/v0.8.1...v0.9.0) (2026-12-15)

### Features

* **cli:** fetch, chart and trade hyperliquid: symbols ([87f3d87](https://github.com/nexow-ai/quantika/commit/87f3d87c6fa312d0d39205b8c78753756279ba36))
* **data:** add Hyperliquid perpetuals' bars and live feed ([adb37a4](https://github.com/nexow-ai/quantika/commit/adb37a42839ba0a696a0acd27c5d6e2172b34886))
* **exec:** trade Hyperliquid perpetuals ([c233406](https://github.com/nexow-ai/quantika/commit/c2334065366d20912f2ed9301d80b3a5cba6564e))

### Code Refactoring

* **data:** share the missed-bar catch-up between live feeds ([2f49432](https://github.com/nexow-ai/quantika/commit/2f4943236883671fadb2a1aa3aeef23846970e89))
* **exec:** share account reconciliation between venues ([58c7f73](https://github.com/nexow-ai/quantika/commit/58c7f73289beb9067e81b6120e23933d4ca24f4b))

## [0.8.1](https://github.com/nexow-ai/quantika/compare/v0.8.0...v0.8.1) (2026-12-14)

### Bug Fixes

* **site:** match the Nexow footer logo size to kalipso.sh ([842ae1f](https://github.com/nexow-ai/quantika/commit/842ae1feb9317f5e0558c30c0c68307d66d46759))

## [0.8.0](https://github.com/nexow-ai/quantika/compare/v0.7.0...v0.8.0) (2026-12-14)

### Features

* **site:** credit Nexow in the footer ([84ce4a3](https://github.com/nexow-ai/quantika/commit/84ce4a336685a3839bee74fa23d90ee231afc928))

### Bug Fixes

* **exec:** take what is left of orders filled while disconnected ([3aa70d3](https://github.com/nexow-ai/quantika/commit/3aa70d3e221def36ab02a3136ccf6f89c00a2e6c))
* **live:** keep deposits and withdrawals out of the drawdown limit ([ae3f754](https://github.com/nexow-ai/quantika/commit/ae3f754e3ea735be6711085cca057b51a490ee35))

## [0.7.0](https://github.com/alexcolls/quantika/compare/v0.6.0...v0.7.0) (2026-12-14)

### Features

* **cli:** require a budget and a drawdown limit on mainnet ([e062cb2](https://github.com/alexcolls/quantika/commit/e062cb29240bc366326368906d7ba9de1150380d))

### Code Refactoring

* **cli:** parse a live run's words in one place ([b8c147d](https://github.com/alexcolls/quantika/commit/b8c147d4128c95d72c597c0c5552e5f5526f674b))

## [0.6.0](https://github.com/alexcolls/quantika/compare/v0.5.1...v0.6.0) (2026-12-14)

### Features

* **install:** add a one-line installer ([2329d02](https://github.com/alexcolls/quantika/commit/2329d021c17c0a089ea40d4196d34706995916d0))
* **site:** add the quantika.trade website ([979e38c](https://github.com/alexcolls/quantika/commit/979e38c3a2dec05d80256ac00325fca37680edc7))

### Documentation

* **readme:** rewrite the README after the website ([c543fa1](https://github.com/alexcolls/quantika/commit/c543fa19342b089f10ed7cd9de60483ff599c12c))

### Continuous Integration

* **site:** check the website builds from the repo ([1a13704](https://github.com/alexcolls/quantika/commit/1a1370436109453c5445666edaeaadac631ab02c))

## [0.5.1](https://github.com/alexcolls/quantika/compare/v0.5.0...v0.5.1) (2026-12-14)

### Code Refactoring

* **cli:** draw the terminal pane with vt100 0.18 itself ([c5ffeb8](https://github.com/alexcolls/quantika/commit/c5ffeb8e3a458ff866ba92e46f21f40da94b8e59))

### Build System

* **deps:** bump vt100 from 0.16.2 to 0.18.1 ([7237629](https://github.com/alexcolls/quantika/commit/7237629d40eabbc295cce19e480484c1563dd245))

## [0.5.0](https://github.com/alexcolls/quantika/compare/v0.4.1...v0.5.0) (2026-12-14)

### Features

* **cli:** print the version with --version ([112df16](https://github.com/alexcolls/quantika/commit/112df16c299ffd571b74bd9bdac0e1fc8798550b))
* **cli:** set a run's budget and drawdown limit ([8bf2d96](https://github.com/alexcolls/quantika/commit/8bf2d962f142151042ef10deb580168dd248af02))
* **engine:** stop a run at its drawdown limit or on an account past its budget ([25392e5](https://github.com/alexcolls/quantika/commit/25392e5d9534d5f59e6ce7f770abaa96038bac49))
* **engine:** trade within a budget ([b84325d](https://github.com/alexcolls/quantika/commit/b84325dd98a94bd585a93f610a7cfcfc917c9899))

## [0.4.1](https://github.com/alexcolls/quantika/compare/v0.4.0...v0.4.1) (2026-12-14)

### Documentation

* cover account reconciliation and fetching missed bars ([0194844](https://github.com/alexcolls/quantika/commit/0194844861a3ed5e048150ba7a4896b8d357fa81)), closes [#10](https://github.com/alexcolls/quantika/issues/10) [#10](https://github.com/alexcolls/quantika/issues/10)

## [0.4.0](https://github.com/alexcolls/quantika/compare/v0.3.0...v0.4.0) (2026-12-14)

### Features

* **desktop:** install a menu entry with the app icon ([300a95a](https://github.com/alexcolls/quantika/commit/300a95a3a4b205b4a0639cd37eb768616271f170))

### Documentation

* **readme:** show the logo, and the brand assets with the app icon ([e798858](https://github.com/alexcolls/quantika/commit/e79885875fd6dbab5fd29fda1c0e73bd23fdf67b))

### Chores

* **brand:** add the logo, app icon and social preview ([ab6a45a](https://github.com/alexcolls/quantika/commit/ab6a45acd3e59a9761ad35b26e15df6d28e70dab))

## [0.3.0](https://github.com/alexcolls/quantika/compare/v0.2.0...v0.3.0) (2026-12-14)

### Features

* **data:** fetch the bars a live feed missed from REST ([1e6821e](https://github.com/alexcolls/quantika/commit/1e6821ead33e24ce80287f60213bd9ba4ba11ad5))
* **engine:** place no orders on a bar a newer one has replaced ([c9c8647](https://github.com/alexcolls/quantika/commit/c9c8647bbc6f2d287428855e335e67b0b376588f))
* **engine:** take a live venue's account as the run's own ([7e7cc3a](https://github.com/alexcolls/quantika/commit/7e7cc3a91282498e9d1b8082e9033818a7f9026f))
* **exec:** start live runs from the Binance account and read it again on reconnect ([45dcaa1](https://github.com/alexcolls/quantika/commit/45dcaa1dc4779fc941452f27ac36705c5551fa47))

### Documentation

* cover replaying recorded ticks and filling orders on them ([525836b](https://github.com/alexcolls/quantika/commit/525836b92a059d418752ac59eb42342855bd9b1d)), closes [#7](https://github.com/alexcolls/quantika/issues/7)

## [0.2.0](https://github.com/alexcolls/quantika/compare/v0.1.0...v0.2.0) (2026-12-14)

### Features

* **cli:** backtest over recorded ticks ([5f3e67c](https://github.com/alexcolls/quantika/commit/5f3e67cd8e178715cbdfd713051d7ace6297e31c))
* **cli:** follow live runs in a Monitor tab ([ab56492](https://github.com/alexcolls/quantika/commit/ab564922762d71f86667a9426afa53c042ce6363))
* **cli:** rebuild the TUI as Explorer, Terminal and Monitor panes ([0d2d827](https://github.com/alexcolls/quantika/commit/0d2d827c49c793ec8ceb84eec420ac154c13700c))
* **data:** add a tick store and recorder ([687e80f](https://github.com/alexcolls/quantika/commit/687e80fe83b8c7fc23b27446551341805a4af0f1))
* **data:** record live feeds' ticks ([f230ae4](https://github.com/alexcolls/quantika/commit/f230ae4086977576a21e03045d079224838d33eb))
* **desktop:** open projects in window tabs ([14e038a](https://github.com/alexcolls/quantika/commit/14e038af28ef9801eb90923a920e744b2879146a))
* **engine:** fill simulated orders on ticks ([a6a7a68](https://github.com/alexcolls/quantika/commit/a6a7a6862304ed23dec38c26305d0da4b70d9928))
* **engine:** replay recorded ticks merged with bars ([a2060f6](https://github.com/alexcolls/quantika/commit/a2060f6a0f89495a689c5c0eb673c06ec240592a))

### Code Refactoring

* **cli:** pick Yahoo or Binance history by the symbol's venue ([5099057](https://github.com/alexcolls/quantika/commit/5099057f3b014b45e314b9d8bd53d44839431cfd))

### Documentation

* add contributing and security policies ([24e9d8e](https://github.com/alexcolls/quantika/commit/24e9d8e5baf44e8dcf0f49ce0942b373bc86fbbf))
* add the architecture, data, strategies and live trading guides ([25c9dca](https://github.com/alexcolls/quantika/commit/25c9dca51fe0eacf1d47fb384fc8ebeca9e0ebc8))
* **data:** don't link the private FLUSH_EVERY from Recorder's docs ([1437397](https://github.com/alexcolls/quantika/commit/1437397f32c0afb3553ad143c05a10990cec9c37))
* **readme:** rewrite as a tour with commands, layout and a docs index ([25047ce](https://github.com/alexcolls/quantika/commit/25047ce3bf5f7d86f56ca12ed5d187e9a824f882))

### Tests

* **cli:** run quantika-cli end to end against a catalog of its own ([3e55bb9](https://github.com/alexcolls/quantika/commit/3e55bb94322d331eda49862e973bb72af79b3bbe))

### Build System

* add a Makefile that runs the CI gate, and an editorconfig ([176e3fb](https://github.com/alexcolls/quantika/commit/176e3fb2ed4781627dfbce52ba76aa7b5239e0f5))
* **deps:** add the crates for the TUI's terminal pane ([4f288e4](https://github.com/alexcolls/quantika/commit/4f288e4082907d649e0e183eb550eb5dc447c4f4))

### Continuous Integration

* check pull requests with lint, unit, e2e, msrv and audit lanes ([cca7a8b](https://github.com/alexcolls/quantika/commit/cca7a8b4445d6b839c455986d4adf9263297d763))
* check that titles and commits are Conventional Commits ([59b708a](https://github.com/alexcolls/quantika/commit/59b708a7c8709c3bc58f335cc7c9d9cdaee7503d))
* release every green push with semantic-release ([68f653e](https://github.com/alexcolls/quantika/commit/68f653e893e56b41b01b665dcbb19b8c67ae92cd))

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
