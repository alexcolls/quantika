//! The project's git branch, how far it is from its upstream, and how many files changed, for
//! the footer. Cut down from kalipso's git.rs to what the footer shows.

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// None on a detached HEAD.
    pub branch: Option<String>,
    /// Commits ahead of the upstream branch and behind it, if there is one.
    pub upstream: Option<(usize, usize)>,
    /// Files changed, staged or not, and untracked.
    pub changed: usize,
}

/// The project's git status, or `None` outside a repository.
pub fn status(root: &Path) -> Option<Status> {
    let overrides = filter_overrides(root)?;
    let porcelain = output(git(root).args(&overrides).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=all",
    ]))?;
    let branch = output(git(root).args(["symbolic-ref", "--short", "-q", "HEAD"]))
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
        .filter(|name| !name.is_empty());
    let upstream =
        output(git(root).args(["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]))
            .and_then(|bytes| {
                let text = String::from_utf8(bytes).ok()?;
                let (ahead, behind) = text.trim().split_once('\t')?;
                Some((ahead.parse().ok()?, behind.parse().ok()?))
            });
    Some(Status {
        branch,
        upstream,
        changed: count(&porcelain),
    })
}

/// How many files `git status --porcelain=v1 -z` lists. A rename or copy is followed by the
/// path it came from, which isn't another file.
fn count(porcelain: &[u8]) -> usize {
    let mut fields = porcelain.split(|byte| *byte == 0);
    let mut count = 0;
    while let Some(field) = fields.next() {
        if field.len() < 4 {
            continue;
        }
        if matches!(field[0], b'R' | b'C') {
            fields.next();
        }
        count += 1;
    }
    count
}

fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    // core.fsmonitor in a repository's config names a program that `git status` would run.
    command
        .current_dir(dir)
        .args(["-c", "core.fsmonitor=false"])
        .env("GIT_OPTIONAL_LOCKS", "0") // Don't take locks that could block the user's own git.
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "none")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn output(command: &mut Command) -> Option<Vec<u8>> {
    let result = command.output().ok()?;
    result.status.success().then_some(result.stdout)
}

/// `-c` arguments that turn off the filters a repository sets up for itself, which `git status`
/// runs on any file whose contents it has to compare. Filters in the user's own config stay on.
/// `None` means they can't be turned off, so `git status` must not run.
fn filter_overrides(root: &Path) -> Option<Vec<String>> {
    let listing = git(root)
        .args([
            "config",
            "--show-scope",
            "--name-only",
            "-z",
            "--get-regexp",
            r"^filter\.",
        ])
        .output()
        .ok()?;
    // 1 means nothing matched. Anything else could be a git too old for --show-scope.
    if !matches!(listing.status.code(), Some(0 | 1)) {
        return None;
    }
    let mut overrides = Vec::new();
    let mut fields = listing.stdout.split(|byte| *byte == 0);
    while let (Some(scope), Some(name)) = (fields.next(), fields.next()) {
        if matches!(scope, b"global" | b"system") {
            continue;
        }
        let name = std::str::from_utf8(name).ok()?;
        let Some((driver, _)) = name
            .strip_prefix("filter.")
            .and_then(|rest| rest.rsplit_once('.'))
        else {
            continue;
        };
        // `-c` splits at the first =, so it has no way to name this driver.
        if driver.contains('=') {
            return None;
        }
        for setting in ["clean=", "process=", "required=false"] {
            overrides.push("-c".to_owned());
            overrides.push(format!("filter.{driver}.{setting}"));
        }
    }
    Some(overrides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_changed_files_and_reads_the_branch() {
        assert_eq!(
            count(b"R  new.rs\0old.rs\0?? notes.txt\0 M src/lib.rs\0"),
            3
        );
        assert_eq!(count(b""), 0);

        let dir = std::env::temp_dir().join(format!("quantika-git-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(status(&dir), None, "not a repository yet");
        let ran = git(&dir).args(["init", "-q", "-b", "trunk"]).status();
        assert!(ran.is_ok_and(|status| status.success()));
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let found = status(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            found,
            Status {
                branch: Some("trunk".into()),
                upstream: None,
                changed: 1,
            }
        );
    }
}
