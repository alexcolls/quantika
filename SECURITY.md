# Security policy

Quantika places real orders with real money when it is asked to, so a flaw in it can cost more
than data. Contribution rules live in [CONTRIBUTING.md](./CONTRIBUTING.md).

## Reporting a vulnerability

**Do not open a public issue or pull request for a security problem.**

Report it privately through
[GitHub Security Advisories](https://github.com/alexcolls/quantika/security/advisories/new), or
contact the repository owner ([@alexcolls](https://github.com/alexcolls)) directly. Please include:

- what the issue is and which part it affects (order entry, a connector, the live socket, the
  catalog, CI);
- reproduction steps or a proof of concept;
- the impact you believe it has, and any suggested fix.

Expect an acknowledgement within a few days. Please give a reasonable window to ship a fix before
discussing the issue anywhere else.

## Supported versions

Only the latest release on `main` gets fixes. See [Releases](./CONTRIBUTING.md#releases).

## Exchange keys

Live runs read two environment variables, and nothing else holds a credential:

| Variable | What it is |
|---|---|
| `QUANTIKA_BINANCE_KEY` | The API key Binance gave you for your Ed25519 public key |
| `QUANTIKA_BINANCE_SECRET_FILE` | The path of the matching Ed25519 private key, PKCS#8 PEM |

- The private key never needs to leave your machine: Binance is given only the public half.
  Make one with `openssl genpkey -algorithm ed25519 -out binance.pem`, register the output of
  `openssl pkey -in binance.pem -pubout`, and keep the file outside the repository, readable
  only by you (`chmod 600`).
- Start on the testnet, which is the default and trades no real money. Its keys are separate from
  mainnet's: spot's come from [testnet.binance.vision](https://testnet.binance.vision), USDⓈ-M
  futures' from [testnet.binancefuture.com](https://testnet.binancefuture.com). `--paper` needs
  no key at all.
- `--mainnet` trades real money. The TUI asks you to type `yes` before it starts one.
- On Binance, give a mainnet key the least it needs: trading on, withdrawals off, and restricted
  to your IP address.
- Never commit a key, and never paste one into an issue, a pull request or a log you share.
  `live.log` records what a run said, not its keys.

If you believe a key has been exposed, delete it on Binance first, then report it.

## Coding agents

The terminal app's Terminal pane runs Claude Code, Codex and other coding agents unmodified, each
in its own terminal, as if typed in a shell. They sign in with their own logins; Quantika never
sees or stores those credentials. An agent there can run anything your shell can — including
`quantika-cli live` with the keys in its environment — so give it the permissions you would give
a shell.

## Local data

Everything Quantika keeps is in `$QUANTIKA_HOME` (by default `~/.local/share/quantika`): the
catalog, the bar files, `live.log`, and `live.sock`, the socket a live run is served on. Anyone
who can open that socket can watch the run and stop it, so the folder should be yours alone, as
a home directory's is. The terminal app's settings and project sessions are in
`~/.config/quantika/`.

## Dependencies

`Cargo.lock` is committed and every build uses it (`--locked`). CI checks it against the RustSec
advisory database on every pull request (`make audit`), and Dependabot proposes updates weekly.
