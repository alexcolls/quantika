# Quantika — Changelog

All notable changes to Quantika are documented here. This file is generated from the commit history by semantic-release — do not edit it by hand.

Every Conventional Commit type is listed. While Quantika is 0.x, a `feat` or a breaking change cuts a minor and every other type a patch; `1.0.0` is a tag the repo owner pushes by hand. `0.1.0` is the baseline tag the automation started from; its section is the history before it.

## [0.20.0](https://github.com/nexow-ai/quantika/compare/v0.19.0...v0.20.0) (2026-12-18)

### Features

* **cli:** keep the strategies agents write in the project ([35e71f0](https://github.com/nexow-ai/quantika/commit/35e71f0efab48b6edde1c9035b620ed541ed28e9))
* **run:** run a project's own strategies from its strategies folder ([043438d](https://github.com/nexow-ai/quantika/commit/043438d6b8480ee1f876fef6bbdbc9f6d063a501))

### Code Refactoring

* **run:** move the commands and the live daemon out of the app ([2f2f4e4](https://github.com/nexow-ai/quantika/commit/2f2f4e40fe4fc8943c4a7f1b43b331d90674694b))

### Documentation

* point to the project's strategies folder instead of crates/strategies ([f69edab](https://github.com/nexow-ai/quantika/commit/f69edabc67ef8d9d3fb2fed36fbee81d77d121d8))

## [0.20.0-dev.1](https://github.com/nexow-ai/quantika/compare/v0.19.0...v0.20.0-dev.1) (2026-12-18)

### Features

* **cli:** keep the strategies agents write in the project ([35e71f0](https://github.com/nexow-ai/quantika/commit/35e71f0efab48b6edde1c9035b620ed541ed28e9))
* **run:** run a project's own strategies from its strategies folder ([043438d](https://github.com/nexow-ai/quantika/commit/043438d6b8480ee1f876fef6bbdbc9f6d063a501))

### Code Refactoring

* **run:** move the commands and the live daemon out of the app ([2f2f4e4](https://github.com/nexow-ai/quantika/commit/2f2f4e40fe4fc8943c4a7f1b43b331d90674694b))

### Documentation

* point to the project's strategies folder instead of crates/strategies ([f69edab](https://github.com/nexow-ai/quantika/commit/f69edabc67ef8d9d3fb2fed36fbee81d77d121d8))

## [0.19.0](https://github.com/nexow-ai/quantika/compare/v0.18.0...v0.19.0) (2026-12-18)

### ⚠ BREAKING CHANGES

* **desktop:** the window no longer reads a WezTerm configuration, and
has no split panes or plain-shell tabs. quantika-cli --shell, which those
used, is gone.

### Features

* **cli:** ask where projects go, and start new ones there ([7c526fd](https://github.com/nexow-ai/quantika/commit/7c526fd8db4e5d21a32674102699d30f57b285cd))
* **desktop:** open the app in a window of its own, without WezTerm ([b8da18e](https://github.com/nexow-ai/quantika/commit/b8da18ebd6ab1e35c57ceb7f2ad32b84bd8431f8))

### Bug Fixes

* **cli:** draw blocks, not pictures, inside a Terminal tab ([9181ced](https://github.com/nexow-ai/quantika/commit/9181ced4c58fb72bb3847ff8c20b9b88bbbab606))
* **cli:** keep the Quantika window's variables out of the Terminal pane ([0376e50](https://github.com/nexow-ai/quantika/commit/0376e50276226030c9ec09f42ffe6cb42ecc163e))
* **cli:** keep the settings other tabs saved ([edd0c0c](https://github.com/nexow-ai/quantika/commit/edd0c0ccc7614ede6fe9aa70f5643418f6da1a56))
* **install:** install the latest stable version, not a prerelease ([28859b4](https://github.com/nexow-ai/quantika/commit/28859b47d11fff03fe301c0fb7c9737ac65e5aaf))

### Documentation

* describe the app's own window and the projects folder ([f1ab871](https://github.com/nexow-ai/quantika/commit/f1ab87166ec06c994faa538a553f53889754bb99))

### Build System

* **deps:** drop ratatui's unused terminal backends ([3f689fe](https://github.com/nexow-ai/quantika/commit/3f689fef10b24ca7f824b3f036c683999e872c39))

### Chores

* ignore site build artifacts ([b1c2954](https://github.com/nexow-ai/quantika/commit/b1c2954593417fd86e7467a10863d82f4fc38639))
* merge main into dev ([0779a42](https://github.com/nexow-ai/quantika/commit/0779a4283f19220449340b2b78a73c50e5d3a161))

## [0.19.0-dev.3](https://github.com/nexow-ai/quantika/compare/v0.19.0-dev.2...v0.19.0-dev.3) (2026-12-18)

### Bug Fixes

* **install:** install the latest stable version, not a prerelease ([28859b4](https://github.com/nexow-ai/quantika/commit/28859b47d11fff03fe301c0fb7c9737ac65e5aaf))

## [0.19.0-dev.2](https://github.com/nexow-ai/quantika/compare/v0.19.0-dev.1...v0.19.0-dev.2) (2026-12-18)

### Bug Fixes

* **cli:** draw blocks, not pictures, inside a Terminal tab ([9181ced](https://github.com/nexow-ai/quantika/commit/9181ced4c58fb72bb3847ff8c20b9b88bbbab606))

### Build System

* **deps:** drop ratatui's unused terminal backends ([3f689fe](https://github.com/nexow-ai/quantika/commit/3f689fef10b24ca7f824b3f036c683999e872c39))

## [0.19.0-dev.1](https://github.com/nexow-ai/quantika/compare/v0.18.0...v0.19.0-dev.1) (2026-12-18)

### ⚠ BREAKING CHANGES

* **desktop:** the window no longer reads a WezTerm configuration, and
has no split panes or plain-shell tabs. quantika-cli --shell, which those
used, is gone.

### Features

* **cli:** ask where projects go, and start new ones there ([7c526fd](https://github.com/nexow-ai/quantika/commit/7c526fd8db4e5d21a32674102699d30f57b285cd))
* **desktop:** open the app in a window of its own, without WezTerm ([b8da18e](https://github.com/nexow-ai/quantika/commit/b8da18ebd6ab1e35c57ceb7f2ad32b84bd8431f8))

### Bug Fixes

* **cli:** keep the Quantika window's variables out of the Terminal pane ([0376e50](https://github.com/nexow-ai/quantika/commit/0376e50276226030c9ec09f42ffe6cb42ecc163e))
* **cli:** keep the settings other tabs saved ([edd0c0c](https://github.com/nexow-ai/quantika/commit/edd0c0ccc7614ede6fe9aa70f5643418f6da1a56))

### Documentation

* describe the app's own window and the projects folder ([f1ab871](https://github.com/nexow-ai/quantika/commit/f1ab87166ec06c994faa538a553f53889754bb99))

### Chores

* ignore site build artifacts ([b1c2954](https://github.com/nexow-ai/quantika/commit/b1c2954593417fd86e7467a10863d82f4fc38639))
* merge main into dev ([0779a42](https://github.com/nexow-ai/quantika/commit/0779a4283f19220449340b2b78a73c50e5d3a161))

## [0.18.0](https://github.com/nexow-ai/quantika/compare/v0.17.0...v0.18.0) (2026-12-17)

### Features

* **engine:** add a low-pass filter indicator ([3cb0a2d](https://github.com/nexow-ai/quantika/commit/3cb0a2d84fb02017a7be57db1276005829576920))
* **tui:** draw a low-pass filter over Monitor charts ([3015fea](https://github.com/nexow-ai/quantika/commit/3015feacad7bd3abbb80c533a199b591a94e2757))

### Documentation

* mention the Monitor's low-pass filter ([dfcf3d2](https://github.com/nexow-ai/quantika/commit/dfcf3d25e3647457f6b830cd88995ee151ec31ba))

## [0.17.1-dev.1](https://github.com/nexow-ai/quantika/compare/v0.17.0...v0.17.1-dev.1) (2026-12-17)

### Chores

* ignore site build artifacts ([b1c2954](https://github.com/nexow-ai/quantika/commit/b1c2954593417fd86e7467a10863d82f4fc38639))
* merge main into dev ([0779a42](https://github.com/nexow-ai/quantika/commit/0779a4283f19220449340b2b78a73c50e5d3a161))

## [0.17.0](https://github.com/nexow-ai/quantika/compare/v0.16.0...v0.17.0) (2026-12-16)

### Features

* **agents:** let Claude decide a run's trades ([ade368f](https://github.com/nexow-ai/quantika/commit/ade368f4e0744f105e769457c71a9da6ce6faafe))
* **cli:** fetch Binance's archived trades to replay ([c44e2ed](https://github.com/nexow-ai/quantika/commit/c44e2edd012c26f4bdaabdc6c6d0b87268104f90))
* **data:** fetch Binance's intraday history from its archive ([370db71](https://github.com/nexow-ai/quantika/commit/370db714561a867acf3e50bb2122ca9c431236d4))
* **engine:** charge each closed trade its fees ([40c2b14](https://github.com/nexow-ai/quantika/commit/40c2b14f91982a5e7cc39050138197a5bf6a62a0))
* **engine:** fill on trades where a replay has no quotes ([fa600bc](https://github.com/nexow-ai/quantika/commit/fa600bc25761b7e57fff516f839a8180d435e140))
* **engine:** tell strategies when they are warming up ([1d0802e](https://github.com/nexow-ai/quantika/commit/1d0802e6f43acebec440c0198b5ca46b3cd424ea))
* **strategies:** run the agent strategy by name ([fabc117](https://github.com/nexow-ai/quantika/commit/fabc117390e87a44a1a5569ec66d8525e2813b09))
* **tui:** sweep, walk or Monte Carlo the last backtest from Runs ([6ee63ef](https://github.com/nexow-ai/quantika/commit/6ee63ef72f20a0b090d17780ff961d70277ed73b))

### Bug Fixes

* clone and link the repo at nexow-ai/quantika ([6a281d7](https://github.com/nexow-ai/quantika/commit/6a281d7a7f23b7292e044eb7b8cbb6c352d41143))
* **engine:** count no drawdown days between two highs in a row ([86fc4ea](https://github.com/nexow-ai/quantika/commit/86fc4ea332950e1c40fe0af2697d3327ac206815))

### Documentation

* describe the agent strategy ([cb6fe52](https://github.com/nexow-ai/quantika/commit/cb6fe52880e16ed553911d1030e6bb25b23348a9))
* run sweeps from the terminal app, and mc on ticks ([f4f6689](https://github.com/nexow-ai/quantika/commit/f4f66890370f633982cf1d6af3e9a52280721894))
* say Monte Carlo trades pay their fees ([bf00a21](https://github.com/nexow-ai/quantika/commit/bf00a218ffa1bfe4ff32fa61b72860302380fc9e))
* tune strategies with sweep, walk and mc ([4b00a0e](https://github.com/nexow-ai/quantika/commit/4b00a0e2acb40fc4ab9e74180faca05a7f784081))

### Tests

* **engine:** cover metrics and indicators edge cases ([ba86dbb](https://github.com/nexow-ai/quantika/commit/ba86dbb2f64ea44a36cde72ba8172014731c3805))

## [0.16.0](https://github.com/nexow-ai/quantika/compare/v0.15.0...v0.16.0) (2026-12-15)

### Features

* **cli:** Monte Carlo a backtest's trades ([aa45ed1](https://github.com/nexow-ai/quantika/commit/aa45ed1e9e5aa7ce6aa82f294eb0a50bf36b0a4d))
* **engine:** report each closed trade's return ([d0725d3](https://github.com/nexow-ai/quantika/commit/d0725d31e49ad7469b6c1a96267589cf6dc5f7c2))

## [0.15.0](https://github.com/nexow-ai/quantika/compare/v0.14.0...v0.15.0) (2026-12-15)

### Features

* **cli:** walk a strategy's parameters forward ([a746071](https://github.com/nexow-ai/quantika/commit/a74607152e3fbe5a9c15cc51309375f6907d27e6))

### Code Refactoring

* **cli:** share a sweep's run-and-rank step ([e82b745](https://github.com/nexow-ai/quantika/commit/e82b74576d7c628e68c692d108751df0179f9f15))

## [0.14.0](https://github.com/nexow-ai/quantika/compare/v0.13.0...v0.14.0) (2026-12-15)

### Features

* **cli:** sweep a strategy's parameters on every core ([2b82dbd](https://github.com/nexow-ai/quantika/commit/2b82dbd7d571f5765e33644183a21401c15a4ffd))

### Code Refactoring

* **cli:** share a backtest's symbol and rate lookup ([57c847b](https://github.com/nexow-ai/quantika/commit/57c847ba1fe84c35d7d812769c2169144269e7e1))

## [0.13.0](https://github.com/nexow-ai/quantika/compare/v0.12.0...v0.13.0) (2026-12-15)

### Features

* **app:** ask for backtests and live runs with the form, not a command line ([1bf5eae](https://github.com/nexow-ai/quantika/commit/1bf5eaebf6b6a3e26642a2d43f1fd2a061c75be7))
* **chart:** draw lines over time, filled toward zero, with fills marked ([5660bed](https://github.com/nexow-ai/quantika/commit/5660bed61a53bf1dd08c6fa5e91a648254afcba7))
* **cli:** add a form for a backtest's or a live run's command line ([e00de0c](https://github.com/nexow-ai/quantika/commit/e00de0cc333836e986991c651bda1d929d65f0f6))
* **cli:** copy the Terminal pane's highlight with Ctrl+C ([3ca04db](https://github.com/nexow-ai/quantika/commit/3ca04db6807c43f60952a43c69089a32d61924d9))
* **cli:** draw the Quantika window's project tabs on the top row, with a menu and dragging ([a0e027b](https://github.com/nexow-ai/quantika/commit/a0e027b989cc3430aaac9c2d9034d2793bab3025))
* **desktop:** draw themes the window lacks, and their gradients, in the Quantika window ([083a683](https://github.com/nexow-ai/quantika/commit/083a683fab14bde30c976d7bc36293241602d884))
* **desktop:** keep and reopen the window's tabs, and let quantika-cli draw them ([b156f78](https://github.com/nexow-ai/quantika/commit/b156f7854e1a41dd03275908b08efb399a4aafc3))
* **footer:** show the project's git branch and changes ([3c45afd](https://github.com/nexow-ai/quantika/commit/3c45afda1ca2a601c1039f45455556d590230c78))
* **monitor:** draw charts in pixels, with volume, a cursor, zoom and scrolling ([3a808b1](https://github.com/nexow-ai/quantika/commit/3a808b16f6845f8dae8468b6befd7a52187f66d6))
* **monitor:** give the Monitor a row of actions like the Explorer's ([0fb81a6](https://github.com/nexow-ai/quantika/commit/0fb81a65f4388dca635f2ff33458d207b9e09fc6))
* **monitor:** show a run's results in pixels, and every run in a table to compare ([5301532](https://github.com/nexow-ai/quantika/commit/53015328cb88459496c79d783593d7d36d30047b))
* **popovers:** show each row's keys as a keycap ([a6d0277](https://github.com/nexow-ai/quantika/commit/a6d0277b2b027548475a57405dffd064d5385d49))
* **stats:** add a Stats popover of the data on disk, the machine and Quantika's use ([a9b1bf8](https://github.com/nexow-ai/quantika/commit/a9b1bf8dd3fbcad8df7ca44754ee6dd78c42e8af))
* **tabs:** give Terminal and Monitor tabs a right-click menu, and drag Monitor tabs ([1441061](https://github.com/nexow-ai/quantika/commit/144106107c18bb9424c342504094aa6ad92ce235))
* **terminal:** show the git branch after the directory in shell prompts ([454a78f](https://github.com/nexow-ai/quantika/commit/454a78f59db51c818e01f2f410c0d5db2aba2e79))
* **terminal:** show what each tab's agent is doing on its tab ([2c827f1](https://github.com/nexow-ai/quantika/commit/2c827f1d65b19620336a05f7ea90bdef3b961fd6))
* **theme:** add kalipso's ten new themes and gradients, and wear Quantika Steel by default ([21293cd](https://github.com/nexow-ai/quantika/commit/21293cda13f7f003a6006f1ad7fdfed5994a140a)), closes [#151A21](https://github.com/nexow-ai/quantika/issues/151A21) [#07090C](https://github.com/nexow-ai/quantika/issues/07090C)
* **welcome:** draw the Quantika logo in pixels on the welcome ([2761c92](https://github.com/nexow-ai/quantika/commit/2761c922212b04303a5ca5afa2e2132c796511bd))

### Bug Fixes

* **form:** call a live run's default mode Test account, not Testnet ([9bf75f7](https://github.com/nexow-ai/quantika/commit/9bf75f75e40aab87c92264e3f00ffa34b5f0ed95))
* **form:** call the --paper mode Simulator, not Paper ([be3739b](https://github.com/nexow-ai/quantika/commit/be3739b2c6a60fd2e4a15ed155dcf49aa0e5a2fc))
* **keymap:** send ] and [ for F1's next and previous timeframe ([2340dec](https://github.com/nexow-ai/quantika/commit/2340dec9c96f3fa3f2ef0ca8520f3cacb6471fe5))
* **term:** delete words with Ctrl+Backspace and Ctrl+Delete ([5b21afe](https://github.com/nexow-ai/quantika/commit/5b21afe68104285056a40d47971e3b1cd2961b3a))
* **term:** draw the empty Terminal pane's hint in a readable gray ([23083aa](https://github.com/nexow-ai/quantika/commit/23083aa30c11c02a80838a23a1c07dbeea44b418))
* **theme:** wear Quantika Steel on the welcome too until another theme is picked ([0242624](https://github.com/nexow-ai/quantika/commit/0242624912ea885aae2f6c6b954783419e7393b7))

### Code Refactoring

* **theme:** give the palette's colors as RGB for pixels ([6cc0d6f](https://github.com/nexow-ai/quantika/commit/6cc0d6fd64367f7ecbf26ac612e1a321aa9d38ce))

### Build System

* require Rust 1.90, which ratatui-image's sixel encoder needs ([1909b3c](https://github.com/nexow-ai/quantika/commit/1909b3c30b6c0fae7681a8f1bb24ec0718fb0caf))

### Chores

* **merge:** bring in main, with the OANDA and IBKR venues ([64f8cf3](https://github.com/nexow-ai/quantika/commit/64f8cf35645a2b945d3bc297edf9d329c485bf53))
* **merge:** bring in main, with the OANDA and IBKR venues ([1108470](https://github.com/nexow-ai/quantika/commit/1108470155ff60a1d31360f834d26cdfa84c7c2c))
* **merge:** bring in main, with the OANDA and IBKR venues ([b57d52a](https://github.com/nexow-ai/quantika/commit/b57d52a0e6f37f4ac56fca72411dc167a7ae529d))
* **merge:** bring in main, with the OANDA and IBKR venues ([b30caed](https://github.com/nexow-ai/quantika/commit/b30caed075c91de60799bb6179bf25ab5b522f4e))
* **merge:** bring in main, with the OANDA and IBKR venues ([75f6d8b](https://github.com/nexow-ai/quantika/commit/75f6d8baeb0800a81594c150e97ad8e643e4789a))
* **merge:** bring in main, with the OANDA and IBKR venues ([68bd4e1](https://github.com/nexow-ai/quantika/commit/68bd4e16178a1798cbc6a41ee7ad876e7a1ab427))
* **merge:** bring in main, with the OANDA and IBKR venues ([cf716ca](https://github.com/nexow-ai/quantika/commit/cf716ca67fe563620e33497e1fd4b11570ba152f))
* **merge:** bring in main, with the OANDA and IBKR venues ([2b38a14](https://github.com/nexow-ai/quantika/commit/2b38a1430d9c48f50de80f412cd87db1eb035292))
* **merge:** bring in main, with the OANDA and IBKR venues ([bbadfce](https://github.com/nexow-ai/quantika/commit/bbadfce1ea37ed108e722d5a9fa0dbc1b759fb79))
* **merge:** bring in main, with the OANDA and IBKR venues ([b987246](https://github.com/nexow-ai/quantika/commit/b9872466d496f44fc309daac92939ed13ea39f3f))
* **merge:** bring in the form's Test account and Simulator modes ([1d211df](https://github.com/nexow-ai/quantika/commit/1d211dfd8ae8200f9c73fbed200fa33e28e466d1))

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
