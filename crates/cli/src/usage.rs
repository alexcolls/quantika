//! The footer's Stats popover: what the data home holds, then what the machine and this Quantika
//! use, as small charts. From kalipso's stats.rs, with a Data tab in place of its Repo tab.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use quantika_core::time::{fmt_date, now};
use sysinfo::{Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::app::Event;

/// A row of the popover: a label, then its value.
pub fn row(label: &str, value: impl std::fmt::Display) -> String {
    format!("{label:<13}{value}")
}

/// What the data home holds on disk: the catalog, the bars, and the ticks recorded per venue,
/// which nothing prunes. Reads every tick file's size, so it runs in the background.
pub fn collect(home: &Path) -> Vec<String> {
    let mut rows = vec![row("Home", home.display())];
    let catalog: u64 = ["catalog.db", "catalog.db-wal", "catalog.db-shm"]
        .iter()
        .map(|name| file_size(&home.join(name)))
        .sum();
    rows.push(row("Catalog", size(catalog)));
    let (bars, files) = folder(&home.join("bars"));
    rows.push(row("Bars", format!("{} in {files} files", size(bars))));

    let today = format!("{}.bin", fmt_date(now()));
    let venues = sorted_dirs(&home.join("ticks"));
    let mut total = 0;
    let mut lines = Vec::new();
    for venue in venues {
        let (mut bytes, mut fresh, mut days) = (0, 0, HashSet::new());
        let symbols = sorted_dirs(&venue);
        for symbol in &symbols {
            for day in fs::read_dir(symbol).into_iter().flatten().flatten() {
                let length = day.metadata().map_or(0, |meta| meta.len());
                bytes += length;
                if day.file_name().to_string_lossy() == today {
                    fresh += length;
                }
                days.insert(day.file_name());
            }
        }
        total += bytes;
        let name = venue
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        lines.push(row(
            &format!("  {}", cut(&name.unwrap_or_default(), 10)),
            format!(
                "{} · {} · {} · today {}",
                size(bytes),
                counted(symbols.len(), "symbol"),
                counted(days.len(), "day"),
                size(fresh)
            ),
        ));
    }
    rows.push(row(
        "Ticks",
        match lines.len() {
            0 => "none recorded".to_owned(),
            _ => format!("{}, never pruned", size(total)),
        },
    ));
    rows.extend(lines);

    let disks = Disks::new_with_refreshed_list();
    let disk = (disks.iter())
        .filter(|disk| home.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len());
    if let Some(disk) = disk {
        let free = disk.available_space();
        rows.push(row(
            "Free disk",
            format!("{} of {}", size(free), size(disk.total_space())),
        ));
    }
    rows
}

/// `count` of `what`, plural unless it's one: `1 day`, `14 days`.
fn counted(count: usize, what: &str) -> String {
    match count {
        1 => format!("1 {what}"),
        count => format!("{count} {what}s"),
    }
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |meta| meta.len())
}

/// The bytes of the files in `dir`, and how many there are.
fn folder(dir: &Path) -> (u64, usize) {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    files.fold((0, 0), |(bytes, count), file| {
        (
            bytes + file.metadata().map_or(0, |meta| meta.len()),
            count + 1,
        )
    })
}

/// The folders in `dir`, by name.
fn sorted_dirs(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<_> = (fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// The Stats popover's tabs.
pub const TABS: [&str; 3] = ["Data", "Machine", "Quantika"];
pub const DATA: usize = 0;
pub const MACHINE: usize = 1;
pub const QUANTIKA: usize = 2;
/// [`SHOWN`] while the Stats popover is closed.
pub const CLOSED: usize = usize::MAX;

/// The Stats popover's tab on screen, or [`CLOSED`]: [`watch`] samples only while it's open.
pub static SHOWN: AtomicUsize = AtomicUsize::new(CLOSED);
static WATCHER: OnceLock<Thread> = OnceLock::new();

/// How many samples a chart keeps, one a second: as many as it shows.
const HISTORY: usize = 18;

/// One of the small square charts of the Machine and Quantika tabs: a name, the value now with
/// a detail beside it, and the values before as bars up to `max` (or up to the highest of them
/// when it's 0), or else `lines` of text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tile {
    pub title: &'static str,
    pub value: String,
    pub detail: String,
    pub history: Vec<u64>,
    pub max: u64,
    pub lines: Vec<String>,
}

/// The tiles of the Machine tab and of the Quantika tab.
#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub machine: Vec<Tile>,
    pub quantika: Vec<Tile>,
}

/// Sends `Event::Usage` every second while the Stats popover is open, the first a second after
/// it opens. Quantika is the window and every project tab in it when `in_window`, or else this
/// quantika-cli, each with the programs they started.
pub fn watch(tx: SyncSender<Event>, in_window: bool) {
    let watcher = thread::spawn(move || {
        let mut sampler: Option<Sampler> = None;
        loop {
            let shown = SHOWN.load(Ordering::Relaxed);
            if shown == CLOSED {
                sampler = None; // Lets go of nvidia-smi and the charts.
                thread::park();
                continue;
            }
            match &mut sampler {
                Some(sampler) => {
                    if tx.send(Event::Usage(sampler.sample(shown))).is_err() {
                        break;
                    }
                }
                // Use is measured between two samples.
                None => sampler = Some(Sampler::new(in_window)),
            }
            thread::park_timeout(Duration::from_secs(1));
        }
    });
    let _ = WATCHER.set(watcher.thread().clone());
}

/// Tells [`watch`] the Stats popover shows `tab`, or is [`CLOSED`].
pub fn show(tab: usize) {
    if SHOWN.swap(tab, Ordering::Relaxed) == CLOSED
        && tab != CLOSED
        && let Some(watcher) = WATCHER.get()
    {
        watcher.unpark();
    }
}

struct Sampler {
    system: System,
    disks: Disks,
    networks: Networks,
    /// What Quantika's processes hang from: the window, or this quantika-cli.
    root: Pid,
    nvidia: Option<Nvidia>,
    charts: HashMap<&'static str, VecDeque<u64>>,
    at: Instant,
}

impl Sampler {
    fn new(in_window: bool) -> Self {
        // Opens each process's files every second rather than holding hundreds open.
        sysinfo::set_open_files_limit(0);
        let mut system = System::new();
        system.refresh_cpu_usage();
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, measured());
        let me = Pid::from_u32(std::process::id());
        let window =
            std::iter::successors(Some(me), |pid| system.process(*pid)?.parent()).find(|pid| {
                let name = system.process(*pid).map(|p| p.name().to_string_lossy());
                name.is_some_and(|name| name.starts_with("wezterm"))
            });
        Sampler {
            system,
            disks: Disks::new_with_refreshed_list(),
            networks: Networks::new_with_refreshed_list(),
            root: window.filter(|_| in_window).unwrap_or(me),
            nvidia: None,
            charts: HashMap::new(),
            at: Instant::now(),
        }
    }

    /// Measures since the last sample. The GPU only while the Machine tab is on screen, as
    /// asking an NVIDIA one keeps it awake.
    fn sample(&mut self, shown: usize) -> Usage {
        let secs = self.at.elapsed().as_secs_f64().max(0.1);
        self.at = Instant::now();
        let rate = |bytes: u64| (bytes as f64 / secs) as u64;
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        (self.system).refresh_processes_specifics(ProcessesToUpdate::All, true, measured());
        self.disks.refresh(true);
        self.networks.refresh(true);
        if shown != MACHINE {
            self.nvidia = None;
        }
        let gpu = match shown {
            MACHINE => self.gpu(),
            _ => Gpu::Unknown,
        };

        let system = &self.system;
        let cores = system.cpus().len().max(1);
        let cpu = system.global_cpu_usage();
        let (used, total) = (system.used_memory(), system.total_memory().max(1));
        // Partitions of one disk, and one mounted twice, are counted once.
        let mut seen = HashSet::new();
        let io: u64 = (self.disks.iter())
            .filter(|disk| seen.insert(disk.name().to_owned()))
            .map(|disk| disk.usage().read_bytes + disk.usage().written_bytes)
            .sum();
        // The disk the project is on: the longest mount point above it.
        let here = std::env::current_dir().unwrap_or_default();
        let disk = (self.disks.iter())
            .filter(|disk| here.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().as_os_str().len());
        let full = disk.map_or(String::new(), |disk| {
            let total = disk.total_space().max(1);
            let used = total.saturating_sub(disk.available_space());
            format!("{}% of {}", used * 100 / total, size(total))
        });
        let outside = (self.networks.iter()).filter(|(name, _)| *name != "lo");
        let (down, up) = outside.fold((0, 0), |(down, up), (_, data)| {
            (down + data.received(), up + data.transmitted())
        });
        let load = System::load_average().one;

        let mine = family(system, self.root);
        let processes = || mine.iter().filter_map(|pid| system.process(*pid));
        let my_cpu: f32 = processes().map(|p| p.cpu_usage()).sum();
        let my_memory: u64 = processes().map(|p| p.memory()).sum();
        let my_io: u64 = (processes())
            .map(|p| p.disk_usage().read_bytes + p.disk_usage().written_bytes)
            .sum();
        // Each project tab is a quantika-cli, in its project's folder.
        let tabs: Vec<String> = (processes())
            .filter(|p| p.name() == "quantika-cli")
            .map(|p| {
                let tab = family(system, p.pid());
                let tab = || tab.iter().filter_map(|pid| system.process(*pid));
                let name = (p.cwd().and_then(Path::file_name))
                    .map_or("?".into(), |name| name.to_string_lossy());
                let cpu = tab().map(|p| p.cpu_usage()).sum::<f32>() / cores as f32;
                let memory = tab().map(|p| p.memory()).sum();
                format!("{:<9}{:>3.0}% {:>4}", cut(&name, 9), cpu, size(memory))
            })
            .collect();
        let mut programs: HashMap<String, u64> = HashMap::new();
        for p in processes() {
            *programs
                .entry(p.name().to_string_lossy().into_owned())
                .or_default() += p.memory();
        }
        let mut programs: Vec<(String, u64)> = programs.into_iter().collect();
        programs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let programs = (programs.iter().take(6))
            .map(|(name, memory)| format!("{:<13}{:>5}", cut(name, 12), size(*memory)))
            .collect();
        let count = mine.len();
        let tab_count = tabs.len();

        let mut chart = |key: &'static str, value: u64| {
            let chart = self.charts.entry(key).or_default();
            if chart.len() == HISTORY {
                chart.pop_front();
            }
            chart.push_back(value);
            chart.iter().copied().collect::<Vec<u64>>()
        };
        let tile = |title, value: String, detail: String, history, max| Tile {
            title,
            value,
            detail,
            history,
            max,
            lines: Vec::new(),
        };
        let gpu = match gpu {
            Gpu::Busy {
                percent,
                used,
                total,
            } => tile(
                "GPU",
                format!("{percent}%"),
                format!("{}/{}", size(used), size(total)),
                chart("gpu", percent),
                100,
            ),
            Gpu::Asleep => tile("GPU", "0%".into(), "asleep".into(), chart("gpu", 0), 100),
            Gpu::Unknown => Tile {
                title: "GPU",
                value: "n/a".into(),
                lines: vec!["Its use can't be".into(), "read here".into()],
                ..Tile::default()
            },
        };
        let machine = vec![
            tile(
                "CPU",
                format!("{cpu:.0}%"),
                format!("load {load:.1}"),
                chart("cpu", cpu.round() as u64),
                100,
            ),
            tile(
                "RAM",
                format!("{}%", used * 100 / total),
                format!("{}/{}", size(used), size(total)),
                chart("ram", used * 100 / total),
                100,
            ),
            gpu,
            tile("Disk", rated(rate(io)), full, chart("disk", rate(io)), 0),
            tile(
                "Download",
                rated(rate(down)),
                String::new(),
                chart("down", rate(down)),
                0,
            ),
            tile(
                "Upload",
                rated(rate(up)),
                String::new(),
                chart("up", rate(up)),
                0,
            ),
        ];
        let quantika = vec![
            tile(
                "CPU",
                format!("{:.1}%", my_cpu / cores as f32),
                format!("{:.1} cores", my_cpu / 100.0),
                chart("my cpu", (my_cpu * 10.0) as u64),
                0,
            ),
            tile(
                "RAM",
                size(my_memory),
                format!("{}% of RAM", my_memory * 100 / total),
                chart("my ram", my_memory),
                0,
            ),
            tile(
                "Disk",
                rated(rate(my_io)),
                String::new(),
                chart("my disk", rate(my_io)),
                0,
            ),
            tile(
                "Processes",
                count.to_string(),
                match tab_count {
                    1 => "1 tab".to_owned(),
                    count => format!("{count} tabs"),
                },
                chart("my processes", count as u64),
                0,
            ),
            Tile {
                title: "Project tabs",
                value: tab_count.to_string(),
                detail: "CPU  RAM".into(),
                lines: tabs,
                ..Tile::default()
            },
            Tile {
                title: "Programs",
                value: "by RAM".into(),
                lines: programs,
                ..Tile::default()
            },
        ];
        Usage { machine, quantika }
    }

    /// The GPU's use: an NVIDIA one's from `nvidia-smi` unless it's asleep, else an AMD one's.
    fn gpu(&mut self) -> Gpu {
        if nvidia_asleep() {
            self.nvidia = None;
            return Gpu::Asleep;
        }
        if self.nvidia.is_none() {
            self.nvidia = Nvidia::start();
        }
        if let Some(gpu) =
            (self.nvidia.as_ref()).and_then(|nvidia| nvidia.last.lock().ok()?.clone())
        {
            return gpu;
        }
        amd().unwrap_or(Gpu::Unknown)
    }
}

/// What's measured of each process.
fn measured() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_disk_usage()
        .with_cwd(UpdateKind::OnlyIfNotSet)
        .without_tasks() // Threads, which share their process's memory.
}

/// `root` and every process under it.
fn family(system: &System, root: Pid) -> Vec<Pid> {
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, process) in system.processes() {
        if let Some(parent) = process.parent() {
            children.entry(parent).or_default().push(*pid);
        }
    }
    let mut family = vec![root];
    let mut next = 0;
    while let Some(pid) = family.get(next) {
        family.extend(children.get(pid).into_iter().flatten());
        next += 1;
    }
    family
}

#[derive(Clone, Debug, PartialEq)]
enum Gpu {
    Busy {
        percent: u64,
        used: u64,
        total: u64,
    },
    /// Powered down, so nothing uses it.
    Asleep,
    Unknown,
}

/// `nvidia-smi` printing the first NVIDIA GPU's use every second, as starting it takes a second
/// each time. Stopped when dropped.
struct Nvidia {
    child: Child,
    last: Arc<Mutex<Option<Gpu>>>,
}

impl Nvidia {
    fn start() -> Option<Nvidia> {
        let query = "--query-gpu=utilization.gpu,memory.used,memory.total";
        let mut child = (Command::new("nvidia-smi"))
            .args(["-i", "0", query, "--format=csv,noheader,nounits", "-l", "1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let out = child.stdout.take()?;
        let last = Arc::new(Mutex::new(None));
        let to = last.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut last) = to.lock() {
                    *last = nvidia_line(&line);
                }
            }
        });
        Some(Nvidia { child, last })
    }
}

impl Drop for Nvidia {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A line of `nvidia-smi`'s: percent busy, then the memory used and in all, in MiB.
fn nvidia_line(line: &str) -> Option<Gpu> {
    let mut numbers = line
        .split(',')
        .map(|field| field.trim().parse::<u64>().ok());
    let (percent, used, total) = (numbers.next()??, numbers.next()??, numbers.next()??);
    let mib = 1024 * 1024;
    Some(Gpu::Busy {
        percent,
        used: used * mib,
        total: total * mib,
    })
}

/// Whether an NVIDIA GPU is powered down, which asking it anything would undo.
fn nvidia_asleep() -> bool {
    let Ok(devices) = fs::read_dir("/sys/bus/pci/devices") else {
        return false;
    };
    devices.flatten().any(|device| {
        let read = |file: &str| fs::read_to_string(device.path().join(file)).unwrap_or_default();
        read("vendor").trim() == "0x10de"
            && read("class").starts_with("0x03")
            && read("power/runtime_status").trim() == "suspended"
    })
}

/// An AMD GPU's use, which its driver gives anyone.
fn amd() -> Option<Gpu> {
    let cards = fs::read_dir("/sys/class/drm").ok()?;
    cards.flatten().find_map(|card| {
        let read = |file: &str| -> Option<u64> {
            fs::read_to_string(card.path().join("device").join(file))
                .ok()?
                .trim()
                .parse()
                .ok()
        };
        Some(Gpu::Busy {
            percent: read("gpu_busy_percent")?,
            used: read("mem_info_vram_used").unwrap_or(0),
            total: read("mem_info_vram_total").unwrap_or(0),
        })
    })
}

/// `bytes` in at most four columns: `999B`, `1.2K`, `340M`, `16G`.
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut units = ["B", "K", "M", "G", "T", "P"].iter();
    let mut unit = units.next().unwrap_or(&"B");
    while value >= 999.5
        && let Some(next) = units.next()
    {
        value /= 1024.0;
        unit = next;
    }
    match *unit {
        "B" => format!("{bytes}B"),
        _ if value < 9.95 => format!("{value:.1}{unit}"),
        _ => format!("{value:.0}{unit}"),
    }
}

/// `bytes` a second.
fn rated(bytes: u64) -> String {
    format!("{}/s", size(bytes))
}

/// `text`, no wider than `width` characters, with … where it was cut.
fn cut(text: &str, width: usize) -> String {
    match text.chars().count() > width {
        true => text.chars().take(width - 1).chain(['…']).collect(),
        false => text.to_owned(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/usage.rs"]
mod tests;
