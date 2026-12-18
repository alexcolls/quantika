# Contributing

Quantika is open source under the [Apache License 2.0](./LICENSE). Report security issues
privately — see [SECURITY.md](./SECURITY.md). Do not open a public issue or pull request for a
vulnerability.

## The rules, in one paragraph

Every change arrives as a pull request from a branch. Its title and every commit in it are
Conventional Commits, every CI check passes, and it is merged into `main`. Each merge is released:
the version, the tag, the GitHub Release and `CHANGELOG.md` are derived from those commits, so
nobody types a version number.

## Branches

Branch off `main`, named `<type>/<short-description>`:

```text
feat/tick-recording
fix/yahoo-intraday-gaps
ci/cache-msrv
```

The type prefix is one of the Conventional Commit types below.

`dev` and `stg` are release channels too, for when a change should soak before `main`: a merge
into `dev` cuts a `-dev.N` prerelease and one into `stg` an `-rc.N`, and promoting the branch into
`main` cuts the stable version. Neither is required: `feature/* → main` is the usual path.

`main` takes no direct pushes. Nothing on GitHub enforces that yet; `make hooks` installs a
`pre-push` hook that refuses them on your machine.

## Commits

[Conventional Commits](https://www.conventionalcommits.org/). Pull requests are merged with a merge
commit, so every commit on the branch lands on `main` as it is and becomes a changelog line: CI
checks each one, and the pull request title too.

```text
<type>(<optional scope>): <description>

feat(engine): fill stop orders at the worse of the gap
fix(data): keep Yahoo's last bar when the market is open
test(cli): cover backtest's error for a missing series
```

Types: `feat` `fix` `docs` `style` `refactor` `perf` `test` `build` `ci` `chore` `revert`. The
scope is the crate (`core`, `data`, `engine`, `exec`, `strategies`, `run`, `cli`, `desktop`) or the
subject (`deps`, `release`). A `!` after the type or scope, or a `BREAKING CHANGE:` footer, marks a
breaking change.

`make hooks` points git at [`.githooks/`](./.githooks/), whose `commit-msg` checks the subject with
the same pattern CI uses.

## Before you open a pull request

```sh
make check
```

That is the gate: `fmt-check`, `lint` (clippy with warnings as errors, every target), `doc`
(rustdoc with warnings as errors) and both test lanes. CI runs the same targets, so a green
`make check` is a green pull request, except for two checks that need more than the workspace:

```sh
make msrv    # needs the toolchain Cargo.toml's rust-version names: rustup toolchain install 1.90
make audit   # needs cargo-audit and the network: cargo install cargo-audit
```

## The test lanes

| Lane | Where | Command | What it covers |
|---|---|---|---|
| Unit | `#[cfg(test)]` modules beside the code, and `crates/cli/tests/unit/`, which the TUI's modules include with `#[path]` | `make test-unit` | Hermetic: no network, no terminal. Each crate's own behaviour: fixed-point maths, time, the store's file format, the catalog, the replay order, fills, risk, metrics, and the connectors on canned Yahoo and Binance responses |
| End-to-end | [`crates/cli/tests/`](./crates/cli/tests/) | `make test-e2e` | The real `quantika-cli` binary against a `QUANTIKA_HOME` of its own, seeded through `quantika-data` rather than the network: help, `ls`, `strategies`, `bench`, a backtest kept in the catalog and reproduced exactly, and the errors that say what is missing |

A test that needs the network does not belong in either lane: connectors are tested on canned
responses, and tried against a venue by hand (say which, and testnet or paper, in the pull
request). `make coverage` (with `cargo install cargo-llvm-cov`) prints per-file coverage; CI
reports it on every push to a release branch, without a floor.

## CI

[`ci.yml`](./.github/workflows/ci.yml) runs on every pull request into `main`, `stg` or `dev`, and
again on the push that lands there. Drafts skip it until they are marked ready.

| Check | Runs on | What fails it |
|---|---|---|
| `conventional` | pull request | The title or a commit is not a Conventional Commit ([`conventional.yml`](./.github/workflows/conventional.yml)) |
| `lint` | both | `cargo fmt`, clippy with `-D warnings`, or rustdoc with `-D warnings` |
| `unit` | both | A unit test |
| `e2e` | both | An end-to-end test |
| `msrv` | both | The workspace no longer builds with the `rust-version` in `Cargo.toml` |
| `audit` | both | A RustSec advisory against a crate in `Cargo.lock` |
| `build` | push | The release profile (fat LTO, one codegen unit) does not build |
| `coverage` | push | Nothing: it reports |
| `release` | push | semantic-release failed — it also opens an issue saying why |

CI builds without `.cargo/config.toml`'s `target-cpu=native`: runners differ in CPU, and a cache
built on one would crash on another.

[Dependabot](./.github/dependabot.yml) opens a pull request a week for Cargo and for the actions,
minor and patch updates grouped; each goes through the same gate.

## Releases

Versions, tags, the GitHub Release and [`CHANGELOG.md`](./CHANGELOG.md) are generated from the
commit history by [semantic-release](https://semantic-release.gitbook.io), configured in
[`.releaserc.json`](./.releaserc.json).

```text
push to main, stg or dev
        │
        ▼
      ci.yml ── red ──▶ nothing
        │ green
        ▼
      release.yml   semantic-release, from the commits since the last v* tag:
                    version → Cargo.toml + Cargo.lock, CHANGELOG.md,
                    commit "chore(release): vX.Y.Z [skip actions]", tag vX.Y.Z,
                    GitHub Release with the same notes
```

| Commits since the last release | `main` | `stg` | `dev` |
|---|---|---|---|
| a `feat`, or any breaking change | `0.x+1.0` | `0.x+1.0-rc.N` | `0.x+1.0-dev.N` |
| anything else (`fix`, `perf`, `docs`, `ci`, …) | `0.x.y+1` | `-rc.N` | `-dev.N` |
| only merge commits or `chore(release)` | nothing | nothing | nothing |

While Quantika is 0.x a breaking change is a minor, not a major: `1.0.0` is a decision, made by
the repo owner pushing a `v1.0.0` tag by hand. Every commit type gets a heading in the changelog
except `chore(release)`, the release commit itself.

`v0.1.0` is the baseline: the last commit before this automation, `739d2d9`. Without a tag
semantic-release would call the first release 1.0.0; `release.yml` creates the baseline on its
first run if it is missing, and CHANGELOG.md's 0.1.0 section is the history up to it.

Three things follow from how the release is pushed:

- The release commit is pushed with `GITHUB_TOKEN`, which starts no workflow, so a release never
  releases itself in a loop.
- `release.yml` checks out the branch and refuses to release if it has moved past the commit CI
  tested: the push that moved it has a run of its own, which releases it.
- If `main` is ever protected, the `github-actions` app needs to be allowed to push to it.

A release that failed after its checks passed can be re-run by hand: Actions → release → Run
workflow, on the branch to release.
