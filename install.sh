#!/bin/sh
# Quantika's installer:
#
#   curl -fsSL https://quantika.trade/install.sh | sh
#
# Quantika is compiled for the CPU it runs on, so this builds it. It clones the latest release into
# ~/quantika (QUANTIKA_SRC picks another folder) and runs `make install`, which puts quantika-cli
# and quantika in ~/.cargo/bin, with a menu entry. Run it again to update. Keep the checkout: your
# projects' strategies are built with it. An update never touches one with changes of your own: it
# says how to update it.
set -eu

REPO=https://github.com/nexow-ai/quantika
SRC=${QUANTIKA_SRC:-$HOME/quantika}
MSRV=1.90

say() { printf '\033[36m›\033[0m %s\n' "$*"; }
die() { printf '\033[31m✗\033[0m %s\n' "$*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

[ "$(uname -s)" = Linux ] || die "Quantika runs on Linux for now."
for tool in git make curl; do
  has "$tool" || die "$tool is missing: install it with your package manager, then run this again."
done
has cc || has gcc || has clang || die "A C compiler is missing (SQLite is built from source): install gcc or clang, for example with: sudo apt install build-essential"

# Rust: the one on PATH or rustup's, else rustup, if you say so.
if ! has cargo && [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
if ! has cargo; then
  printf 'Quantika needs Rust %s or newer. Install it with rustup (https://rustup.rs) now? [y/N] ' "$MSRV"
  answer=n
  read -r answer </dev/tty || true
  case $answer in [yY]*) ;; *) die "Install Rust from https://rustup.rs, then run this again." ;; esac
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  . "$HOME/.cargo/env"
fi
rust=$(rustc --version | cut -d' ' -f2)
if [ "$(printf '%s\n%s\n' "$MSRV" "$rust" | sort -V | head -n1)" != "$MSRV" ]; then
  has rustup || die "Rust $rust is older than $MSRV: update it, then run this again."
  say "Updating Rust $rust to the latest stable"
  rustup update stable
fi

# The newest stable version: prereleases, such as v0.19.0-dev.2, have more after the number.
tag=$(git ls-remote --tags --refs --sort=-v:refname "$REPO" 'v*' | sed -n 's|.*refs/tags/\(v[0-9.]*\)$|\1|p' | head -n1)
[ -n "$tag" ] || die "Couldn't find a Quantika release on GitHub."

if [ -d "$SRC/.git" ]; then
  cd "$SRC"
  # Only a clean checkout of a release is updated for you: anything else holds your own work.
  current=$(git describe --exact-match --tags HEAD 2>/dev/null || true)
  if [ -n "$(git status --porcelain)" ] || [ -z "$current" ] || git symbolic-ref -q HEAD >/dev/null; then
    die "$SRC holds changes of your own. Update it yourself, then rebuild:
  cd $SRC && git fetch origin tag $tag && git merge $tag && make install"
  fi
  if [ "$current" = "$tag" ]; then
    say "$SRC is already at $tag: rebuilding"
  else
    say "Updating $SRC from $current to $tag"
    git fetch --quiet --depth 1 origin tag "$tag"
    git -c advice.detachedHead=false checkout --quiet "$tag"
  fi
elif [ -e "$SRC" ]; then
  die "$SRC exists and isn't a Quantika checkout: choose another folder with QUANTIKA_SRC=/path/to/folder."
else
  say "Cloning Quantika $tag into $SRC"
  git -c advice.detachedHead=false clone --quiet --depth 1 --branch "$tag" "$REPO" "$SRC"
  cd "$SRC"
fi

say "Building for this CPU: a few minutes the first time"
make install

bin=${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin
built=$("$bin/quantika-cli" --version) || die "The build finished, but $bin/quantika-cli doesn't run."
say "$built is installed in $bin"
case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add it to your PATH: echo 'export PATH=\"$bin:\$PATH\"' >> ~/.profile, then open a new terminal" ;;
esac
echo
printf '  %-52s %s\n' \
  'quantika-cli fetch SPY QQQ' 'daily bars from Yahoo' \
  'quantika-cli backtest sma_cross --symbols SPY,QQQ' 'a backtest, with its metrics' \
  'quantika-cli' 'the app, in this terminal: name a project to start one' \
  'quantika' 'the app, in a window of its own'
cat <<EOF

  Your strategies are Rust files in your project's strategies/ folder, compiled as they run.
  They are built with $SRC, so keep it.
  Docs: https://quantika.trade/docs/
EOF
