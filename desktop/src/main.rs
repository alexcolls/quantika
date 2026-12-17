//! The Quantika window: WezTerm with your config, running quantika-cli. Adapted from kalipso's
//! desktop launcher.

use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};

/// Runs `$QUANTIKA_CLI`, the one built beside this program, else one on PATH. Installs put it in
/// ~/.local/bin, which a menu launch may not have on PATH.
const HOST: &str = r#"PATH="$HOME/.local/bin:$PATH"
cli=${QUANTIKA_CLI:-quantika-cli}
if command -v "$cli" >/dev/null; then exec "$cli"; fi
echo "quantika-cli isn't installed: cargo install --path crates/cli"
exec "${SHELL:-/bin/sh}" -l"#;

/// The WezTerm to run: one bundled next to this program, else Kalipso's, else one on PATH.
fn wezterm(dir: &Path) -> PathBuf {
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    [
        dir.join("wezterm/usr/bin/wezterm-gui"),
        home.join(".local/lib/kalipso/wezterm/usr/bin/wezterm-gui"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .unwrap_or_else(|| PathBuf::from("wezterm-gui"))
}

/// quantika.lua: next to this program when bundled, else in the source tree it was built from.
fn config(dir: &Path) -> PathBuf {
    let bundled = dir.join("config/quantika.lua");
    match bundled.is_file() {
        true => bundled,
        false => Path::new(env!("CARGO_MANIFEST_DIR")).join("quantika.lua"),
    }
}

fn main() -> io::Result<()> {
    let exe = env::current_exe()?.canonicalize()?;
    let dir = exe.parent().expect("an executable is in a folder");
    let mut command = Command::new(wezterm(dir));
    command
        .arg("--config-file")
        .arg(config(dir))
        .args(["start", "--class", "quantika"]);
    // WezTerm would open in the home folder instead, without saying so.
    let directory = match env::args_os().nth(1) {
        Some(directory) => Some(PathBuf::from(directory)),
        None => env::current_dir().ok(),
    };
    if let Some(directory) = directory {
        if !directory.is_dir() {
            eprintln!(
                "quantika: {} isn't a directory\nusage: quantika [directory]",
                directory.display()
            );
            exit(2);
        }
        command.arg("--cwd").arg(directory);
    }
    let cli = dir.join("quantika-cli");
    if cli.is_file() {
        command.env("QUANTIKA_CLI", cli); // quantika.lua's new tabs run it too.
    }
    // QUANTIKA_APP tells quantika-cli it runs in this window, which does what it asks.
    command
        .env("QUANTIKA_APP", &exe)
        .args(["--", "sh", "-c", HOST]);
    // Detached from the shell it was typed in, which gets its prompt back at once; closing that
    // shell leaves the window open. WezTerm logs to its own file.
    use std::os::unix::process::CommandExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command.spawn().map(drop).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("couldn't start WezTerm ({err}): install Kalipso or WezTerm"),
        )
    })
}
