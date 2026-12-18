//! A project's own strategies: the Rust files in its `strategies/` folder, a strategy each, run
//! by file name. They are built, with the engine and commands of the Quantika checkout this
//! program was built from, into a program of their own, so they never have to be added to its
//! source. The builds are kept in `$QUANTIKA_HOME/build`.

use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use quantika_data::default_home;

use crate::commands;

/// The folder in a project with its strategies.
pub const FOLDER: &str = "strategies";

/// The Quantika checkout this program was built from, which projects are built with.
pub fn source() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.ancestors().nth(2).unwrap_or(here).to_owned()
}

/// The strategies in `root`, by file name, in order. Other files and folders there, such as a
/// module a strategy uses, aren't strategies.
pub fn names(root: &Path) -> Vec<String> {
    let files = fs::read_dir(root.join(FOLDER)).into_iter().flatten();
    let mut names: Vec<String> = (files.flatten())
        .map(|file| file.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs") && path.is_file())
        .filter_map(|path| Some(path.file_stem()?.to_string_lossy().into_owned()))
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// A project whose strategies can be built.
pub struct Project {
    root: PathBuf,
    names: Vec<String>,
}

/// The project in `root`, if `command` with `args` needs its strategies: to list them, or to run
/// one of them.
pub fn needed(root: &Path, command: &str, args: &[String]) -> Result<Option<Project>, String> {
    let names = names(root);
    let wanted = match command {
        "strategies" => !names.is_empty(),
        _ => args.first().is_some_and(|name| names.contains(name)),
    };
    if !wanted {
        return Ok(None);
    }
    for name in &names {
        if quantika_strategies::find(name).is_some() {
            return Err(format!(
                "{FOLDER}/{name}.rs: Quantika has a {name} of its own, so call it something else"
            ));
        }
        let word = name
            .chars()
            .all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'));
        if !word || !name.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Err(format!(
                "{FOLDER}/{name}.rs: name it in lowercase letters, digits and _, like my_strategy.rs"
            ));
        }
    }
    let root = (root.canonicalize()).map_err(|err| format!("{}: {err}", root.display()))?;
    Ok(Some(Project { root, names }))
}

impl Project {
    /// Builds the strategies and runs `command` with them, in this process's place. Returns only
    /// if that fails.
    pub fn exec(&self, command: &str, args: &[String]) -> String {
        match self.build() {
            Ok(program) => {
                let failed = Command::new(&program)
                    .arg0("quantika-cli")
                    .arg(command)
                    .args(args)
                    .exec();
                format!("{}: {failed}", program.display())
            }
            Err(err) => err,
        }
    }

    /// Builds the strategies, if they or Quantika changed, and returns the program.
    fn build(&self) -> Result<PathBuf, String> {
        let source = source();
        if !source.join("crates/run/Cargo.toml").is_file() {
            return Err(format!(
                "a project's strategies are built with Quantika's source, which isn't in {} any \
                 more: install Quantika again",
                source.display()
            ));
        }
        let mut hasher = DefaultHasher::new();
        self.root.hash(&mut hasher);
        // Of its own name, as every project's program goes in the one target folder: they share
        // the build of everything but their strategies.
        let id = format!("project-{:016x}", hasher.finish());
        let build = default_home().join("build");
        let dir = build.join(&id);
        let wrong = |err: std::io::Error| format!("{}: {err}", dir.display());
        fs::create_dir_all(dir.join("src")).map_err(wrong)?;
        let dir = dir.canonicalize().map_err(wrong)?;
        // Quantika's versions of its dependencies, again whenever it changes them.
        let locked = fs::read_to_string(source.join("Cargo.lock")).map_err(wrong)?;
        if write(&dir.join("quantika.lock"), &locked).map_err(wrong)? {
            fs::write(dir.join("Cargo.lock"), &locked).map_err(wrong)?;
            eprintln!(
                "Building {}'s strategies: a few minutes the first time, then seconds",
                self.root.display()
            );
        }
        write(&dir.join("Cargo.toml"), &manifest(&id, &source)?).map_err(wrong)?;
        write(&dir.join("src/main.rs"), &self.program()?).map_err(wrong)?;

        let mut cargo = cargo();
        cargo
            .args([
                "build",
                "--quiet",
                "--message-format=json-render-diagnostics",
            ])
            .arg("--manifest-path")
            .arg(dir.join("Cargo.toml"))
            // Where .cargo/config.toml builds for this machine's CPU.
            .current_dir(&source)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit());
        // As this program was built: tests don't wait for an optimized build.
        if !cfg!(debug_assertions) {
            cargo.arg("--release");
        }
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            cargo.arg("--target-dir").arg(dir.with_file_name("target"));
        }
        let built = (cargo.output())
            .map_err(|err| format!("cargo, which builds a project's strategies: {err}"))?;
        if !built.status.success() {
            return Err(format!(
                "{FOLDER}/ doesn't compile: quantika-cli strategies, in the project, shows why"
            ));
        }
        (String::from_utf8_lossy(&built.stdout).lines())
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|message| message["executable"].as_str().map(PathBuf::from))
            .next_back()
            .ok_or_else(|| "cargo built no program".into())
    }

    /// The source of the program: a module for each strategy, and the commands.
    fn program(&self) -> Result<String, String> {
        let mut program = format!(
            "// Written by quantika-cli for the strategies in {:?}.\n\n\
             #[allow(unused_imports)]\nuse quantika_strategies::{{Entry, Params}};\n\n",
            self.root
        );
        let mut listed = String::new();
        for name in &self.names {
            let file = self.root.join(FOLDER).join(format!("{name}.rs"));
            let file = utf8(&file)?;
            // r#, as a strategy may be called what Rust calls something else.
            program += &format!("#[path = {file:?}]\nmod r#{name};\n");
            listed += &format!("    ({name:?}, r#{name}::ENTRY),\n");
        }
        program += &format!(
            "\nconst STRATEGIES: &[(&str, Entry)] = &[\n{listed}];\n\n\
             fn main() -> std::process::ExitCode {{\n    quantika_run::main(STRATEGIES)\n}}\n"
        );
        Ok(program)
    }
}

fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("{}: its name isn't UTF-8", path.display()))
}

/// The manifest of project `id`'s program, with the crates of the Quantika in `source`.
fn manifest(id: &str, source: &Path) -> Result<String, String> {
    let mut manifest = format!(
        "# Written by quantika-cli.\n[package]\nname = \"{id}\"\nversion = \"0.0.0\"\n\
         edition = \"2024\"\npublish = false\n\n[workspace]\n\n\
         # Not Quantika's fat LTO: the engine runs some 25% slower for it, but an edited strategy\n\
         # builds in seconds.\n\
         [profile.release]\nincremental = true\n\n[dependencies]\n"
    );
    for name in ["core", "data", "engine", "run", "strategies"] {
        let path = source.join("crates").join(name);
        // A JSON string is a TOML one too.
        let path = serde_json::Value::from(utf8(&path)?);
        manifest += &format!("quantika-{name} = {{ path = {path} }}\n");
    }
    Ok(manifest)
}

/// Writes `text` to `path` unless that's what is there, for cargo to see only real changes.
/// Returns whether it did.
fn write(path: &Path, text: &str) -> std::io::Result<bool> {
    if fs::read_to_string(path).is_ok_and(|now| now == text) {
        return Ok(false);
    }
    fs::write(path, text).map(|()| true)
}

/// `cargo`, also from where rustup puts it, which a program started from the desktop's menu may
/// not have on its PATH.
fn cargo() -> Command {
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| std::env::home_dir().map(|home| home.join(".cargo")));
    let mut path = std::env::var_os("PATH").unwrap_or_default();
    if let Some(home) = home {
        path.push(OsString::from(":"));
        path.push(home.join("bin"));
    }
    // By `env`, as a Command looks its program up on the PATH it was started with.
    let mut cargo = Command::new("/usr/bin/env");
    cargo.arg("cargo").env("PATH", path);
    cargo
}

/// A strategy as a list or a form shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    pub name: &'static str,
    pub about: &'static str,
    /// Each parameter and its default.
    pub params: &'static [(&'static str, f64)],
}

/// Quantika's own strategies, then those of the project in `root`, without building it: only the
/// names of its own are known.
pub fn unbuilt(root: &Path) -> Vec<Info> {
    let mut all = commands::infos();
    for name in names(root) {
        if !all.iter().any(|info| info.name == name) {
            all.push(Info {
                name: leak(name),
                about: "this project's: reading its parameters…",
                params: &[],
            });
        }
    }
    all
}

/// Quantika's own strategies and those of the project in `root`, built by `quantika`, the
/// quantika-cli to run.
pub fn built(quantika: &Path, root: &Path) -> Result<Vec<Info>, String> {
    let said = ask(quantika, root, &["strategies", "--json"])?;
    let said: serde_json::Value = serde_json::from_str(&said).map_err(|err| err.to_string())?;
    let read = |info: &serde_json::Value| {
        let params = (info["params"].as_array()?.iter())
            .map(|param| Some((leak(param[0].as_str()?.into()), param[1].as_f64()?)))
            .collect::<Option<Vec<_>>>()?;
        Some(Info {
            name: leak(info["name"].as_str()?.into()),
            about: leak(info["about"].as_str()?.into()),
            params: params.leak(),
        })
    };
    (said.as_array().into_iter().flatten().map(read))
        .collect::<Option<_>>()
        .ok_or_else(|| "unreadable strategies".into())
}

/// Backtests `words` as `quantika`, a quantika-cli, does in the project in `root`, and returns
/// the run's id.
pub fn backtest(quantika: &Path, root: &Path, words: &[String]) -> Result<i64, String> {
    let words: Vec<&str> = (["backtest"].into_iter())
        .chain(words.iter().map(String::as_str))
        .collect();
    let said = ask(quantika, root, &words)?;
    (said.rsplit_once("run #"))
        .and_then(|(_, id)| id.trim().parse().ok())
        .ok_or_else(|| "the backtest didn't say which run it is".into())
}

/// What `quantika` prints with `args` in `root`, or the last line of why it failed.
fn ask(quantika: &Path, root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(quantika)
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("{}: {err}", quantika.display()))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let why = said
        .lines()
        .last()
        .unwrap_or("it failed, without saying why");
    Err(why.strip_prefix("quantika-cli: ").unwrap_or(why).to_owned())
}

// ponytail: never freed, a few words per strategy each time a form lists them. Give Info Strings
// if something lists them all the time.
fn leak(text: String) -> &'static str {
    text.leak()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[&str]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("quantika-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(FOLDER).join("shared")).unwrap();
        for file in files {
            fs::write(root.join(FOLDER).join(file), "").unwrap();
        }
        root
    }

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_project_is_built_only_for_its_own_strategies() {
        let root = project("needed", &["zscore.rs", "notes.md", ".draft.rs", "loop.rs"]);
        assert_eq!(names(&root), ["loop", "zscore"]);
        let needs = |command, args| needed(&root, command, &words(args)).unwrap().is_some();
        assert!(needs("backtest", "zscore --symbols SPY"));
        assert!(needs("strategies", ""));
        assert!(!needs("backtest", "sma_cross --symbols SPY"));
        assert!(!needs("live", "nope --symbols SPY"));
        let empty = project("empty", &[]);
        assert!(needed(&empty, "strategies", &[]).unwrap().is_none());
        assert_eq!(unbuilt(&empty), commands::infos());
        let listed = unbuilt(&root);
        assert_eq!(listed.last().map(|info| info.name), Some("zscore"));
    }

    #[test]
    fn a_name_quantika_has_or_rust_cant_take_is_refused() {
        for (file, said) in [
            ("sma_cross.rs", "Quantika has a sma_cross of its own"),
            ("low-pass.rs", "lowercase letters, digits and _"),
            ("2fast.rs", "lowercase letters, digits and _"),
        ] {
            let root = project("refused", &[file]);
            let name = file.trim_end_matches(".rs");
            let err = needed(&root, "backtest", &words(name)).err().unwrap();
            assert!(err.contains(said), "{file}: {err}");
        }
    }

    #[test]
    fn the_program_names_each_strategys_file() {
        let root = PathBuf::from("/tmp/a \"quoted\" project");
        let names = vec!["loop".into(), "zscore".into()];
        let program = Project { root, names }.program().unwrap();
        assert!(program.contains(
            "#[path = \"/tmp/a \\\"quoted\\\" project/strategies/zscore.rs\"]\nmod r#zscore;"
        ));
        assert!(program.contains("(\"loop\", r#loop::ENTRY),"));
        let manifest = manifest("project-1", Path::new("/q \"x\"")).unwrap();
        assert!(manifest.contains("quantika-run = { path = \"/q \\\"x\\\"/crates/run\" }"));
    }
}
