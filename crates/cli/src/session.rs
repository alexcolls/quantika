//! What was open in a project, saved as it changes and reopened next time: the Terminal pane's
//! tabs, Claude's with their conversations, and the Monitor's charts and runs. Also where the
//! settings live, and writing both safely. From kalipso's session.rs, adapted: Monitor tabs in
//! place of the editor's files, and `write_atomic` from kalipso's editor.rs.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

use crate::monitor::Monitor;
use crate::term::{Kind, Terminals};

/// `$XDG_CONFIG_HOME/quantika/config.json`, else `~/.config/quantika/config.json`. Tests get one
/// of their own each, never the user's.
pub fn config_path() -> PathBuf {
    if cfg!(test) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = format!("quantika-config-{}-{n}", std::process::id());
        return std::env::temp_dir().join(dir).join("config.json");
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("quantika/config.json")
}

/// The settings saved at `path`, or none.
pub fn load_config(path: &Path) -> Value {
    (fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

pub fn save_config(path: &Path, config: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(config).map_err(|err| err.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    write_atomic(path, text.as_bytes()).map_err(|err| err.to_string())
}

/// Where `root`'s session is saved: in a folder next to the settings file, `config`.
pub fn file(config: &Path, root: &Path) -> PathBuf {
    let name = format!("{}.json", crate::claude::folder_name(root));
    config.with_file_name("sessions").join(name)
}

/// Whether `dir` is the home folder or `/`: where the app's icon starts, and no project.
pub fn nowhere(dir: &Path) -> bool {
    let home = std::env::var_os("HOME").and_then(|home| Path::new(&home).canonicalize().ok());
    dir.parent().is_none() || Some(dir) == home.as_deref()
}

/// The projects with a saved session, last worked in first: the saved roots that are still
/// folders, but not `nowhere`. A session is saved whenever its tabs change.
pub fn recent(config: &Path) -> Vec<PathBuf> {
    let dir = config.with_file_name("sessions");
    let mut found: Vec<(SystemTime, PathBuf)> = (fs::read_dir(dir).into_iter().flatten())
        .flatten()
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            let saved: Value = serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
            let root = PathBuf::from(saved["root"].as_str()?);
            (root.is_dir() && !nowhere(&root)).then_some((modified, root))
        })
        .collect();
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.into_iter().map(|(_, root)| root).collect()
}

/// Where the Quantika window keeps its tabs, next to the settings file, `config`. Its
/// `desktop/quantika.lua` writes it as they change and reopens them from it. A list of windows,
/// each `{"active": index, "tabs": [{"pane": id, "root": folder, "agents": "0 1 0 0"} or
/// {"pane": id, "cwd": folder} or {"pane": id, "welcome": true}]}`: a project tab, a shell's
/// and one on the welcome, each also with the `"title"` its tab shows.
pub fn window_file(config: &Path) -> PathBuf {
    config.with_file_name("window.json")
}

/// The Quantika window's record: its windows, each with its tabs. Empty without one.
fn windows(config: &Path) -> Vec<Value> {
    let saved: Option<Value> =
        (fs::read(window_file(config)).ok()).and_then(|bytes| serde_json::from_slice(&bytes).ok());
    match saved {
        Some(Value::Array(windows)) => windows,
        _ => Vec::new(),
    }
}

fn tabs_of(window: &Value) -> &[Value] {
    window["tabs"].as_array().map_or(&[][..], Vec::as_slice)
}

/// How many of the Quantika window's tabs, in all its windows, aren't the one whose pane is
/// `pane`, as it saved them. None without a record.
pub fn other_tabs(config: &Path, pane: u64) -> usize {
    (windows(config).iter())
        .flat_map(tabs_of)
        .filter(|tab| tab["pane"].as_u64() != Some(pane))
        .count()
}

/// A tab of the Quantika window, as its record has it.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowTab {
    pub pane: u64,
    /// As its tab shows it: the name Alt+R gave it, or else its project's, or its program's.
    pub title: String,
    /// What a project's agents are doing: how many wait on an answer, work, are done and failed.
    pub agents: [usize; 4],
}

/// The tabs of the Quantika window that holds the tab whose pane is `pane`, in order, from its
/// record. Empty without one.
pub fn window_tabs(config: &Path, pane: u64) -> Vec<WindowTab> {
    let windows = windows(config);
    let Some(tabs) = (windows.iter())
        .map(tabs_of)
        .find(|tabs| tabs.iter().any(|tab| tab["pane"].as_u64() == Some(pane)))
    else {
        return Vec::new();
    };
    (tabs.iter())
        .filter_map(|tab| {
            let pane = tab["pane"].as_u64()?;
            let folder = (tab["root"].as_str().or(tab["cwd"].as_str()))
                .and_then(|dir| Path::new(dir).file_name())
                .map(|name| name.to_string_lossy().into_owned());
            let title = (tab["title"].as_str().map(str::to_owned))
                .filter(|title| !title.is_empty())
                .or(folder)
                .unwrap_or_else(|| "Quantika".to_owned());
            let mut agents = [0; 4];
            let counts = tab["agents"].as_str().unwrap_or_default().split(' ');
            for (count, text) in agents.iter_mut().zip(counts) {
                *count = text.parse().unwrap_or(0);
            }
            Some(WindowTab {
                pane,
                title,
                agents,
            })
        })
        .collect()
}

/// What's open now in `root`.
pub fn save(root: &Path, terms: &Terminals, monitor: &Monitor) -> Value {
    let (tabs, tab) = terms.saved();
    let tabs: Vec<Value> = (tabs.iter())
        .map(|(kind, session, name)| {
            let mut tab = json!({"kind": kind.name(), "session": session});
            if let Some(name) = name {
                tab["name"] = json!(name);
            }
            tab
        })
        .collect();
    json!({
        "root": root.to_string_lossy(),
        "tabs": tabs,
        "tab": tab,
        "monitor": monitor.saved(),
        "monitor_tab": monitor.active,
    })
}

/// Reopens what `saved` says was open in `root`. Returns why a tab couldn't start.
pub fn restore(
    saved: &Value,
    root: &Path,
    terms: &mut Terminals,
    monitor: &mut Monitor,
) -> Option<String> {
    if saved["root"].as_str() != Some(&root.to_string_lossy()) {
        return None; // Another folder's, whose name came out the same.
    }
    let list = |key: &str| saved[key].as_array().map_or(&[][..], Vec::as_slice);
    let index = |key: &str| saved[key].as_u64().unwrap_or(0) as usize;
    monitor.restore(list("monitor"), index("monitor_tab"));
    let tabs = (list("tabs").iter())
        .filter_map(|tab| {
            let kind = Kind::all().find(|kind| tab["kind"] == kind.name())?;
            let text = |key: &str| tab[key].as_str().map(str::to_owned);
            Some((kind, text("session"), text("name")))
        })
        .collect();
    terms.restore(tabs, index("tab"))
}

/// Creates the temp file for a save. It holds what the real file holds, so it must never be
/// readable by anyone the real file isn't, not even for the moment before it's renamed.
fn open_temp(tmp: &Path, existing: Option<&fs::Metadata>) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(meta) = existing {
        options.mode(meta.permissions().mode() & 0o7777);
    }
    options.open(tmp)
}

/// Writes through a temp file and rename, so a crash can't leave a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = target
        .file_name()
        .ok_or_else(|| io::Error::other("not a file path"))?;
    let dir = target
        .parent()
        .ok_or_else(|| io::Error::other("no parent directory"))?;
    let tmp = dir.join(format!(
        ".{}.quantika-{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let existing = fs::metadata(&target).ok();
    let result = (|| {
        let mut file = open_temp(&tmp, existing.as_ref())?;
        file.write_all(bytes)?;
        // The umask may have narrowed what open_temp asked for.
        if let Some(meta) = &existing {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()?;
        fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
#[path = "../tests/unit/session.rs"]
mod tests;
