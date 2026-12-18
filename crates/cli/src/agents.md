# A Quantika project

Trading research, run with `quantika-cli` from this folder.

## Where code goes

- A strategy is one Rust file in `strategies/`, run by its file name: `strategies/zscore.rs`, whose
  `ENTRY` is named `zscore`, runs as `quantika-cli backtest zscore --symbols SPY`. It is compiled
  when it runs: there is nothing to register or install.
- Keep everything made for this project in this folder: strategies, notes, scripts and results.
- Never put it in Quantika's own source, and never commit, push or open a pull request to the
  Quantika repository from here. If Quantika itself lacks something, such as an indicator, say so
  and let the user decide.

## To read, not to change

- {SOURCE}/docs/strategies.md: how to write, test and tune a strategy.
- {SOURCE}/crates/strategies/src/sma_cross.rs: one to start from.
- {SOURCE}/.claude/skills: checklists to run a result past before believing it, on overfitting,
  look-ahead, costs and more.
