//! The welcome: what quantika-cli shows when the app's icon starts it with no project to reopen,
//! and after Alt+O. It opens a project: a recent one, one in the projects folder, a git repository
//! found in the home folder, or any folder typed in. A new name starts a project in the projects
//! folder, which it asks for the first time. From kalipso's welcome.rs, adapted: no links to
//! kalipso.sh, and a `LineInput` for the field.

use std::env;
use std::fs;
use std::io;
use std::ops::ControlFlow::{self, Break, Continue};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;

use crossterm::event::{
    self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::execute;
use crossterm::style::Print;
use quantika_run::project;
use ratatui::layout::{Constraint, Layout, Position, Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::media::{self, Shown};
use crate::modal::{self, LineInput};
use crate::{session, theme};

/// Set to show the welcome whatever the folder: how Alt+O reopens quantika-cli.
pub const VAR: &str = "QUANTIKA_WELCOME";

/// How many folders deep under the home folder git repositories are looked for.
const DEPTH: usize = 3;
/// The setting with the folder new projects go in.
const PROJECTS: &str = "projects";
/// The most folders listed at once. Typing finds the others.
const FOLDER_ROWS: usize = 14;

/// One line of the list. `More` is never selected.
#[derive(Debug, PartialEq)]
enum Row {
    /// A folder to open, and what it is: "recent", "project", "git" or "".
    Folder(PathBuf, &'static str),
    /// A project to start, in a folder that isn't there yet.
    New(PathBuf),
    /// No folder to open: none matches what's typed, or there are none yet.
    Nothing,
    /// How many more folders there are than `FOLDER_ROWS`.
    More(usize),
}

struct Welcome {
    home: PathBuf,
    /// The settings file.
    config: PathBuf,
    /// Where new projects go, once chosen.
    folder: Option<PathBuf>,
    /// Whether the field is asking for `folder`.
    asking: bool,
    /// What went wrong, until the next key.
    message: Option<String>,
    /// Recent projects, then those in `folder`, then the repositories found in `home`.
    projects: Vec<(PathBuf, &'static str)>,
    input: LineInput,
    rows: Vec<Row>,
    list: ListState,
    /// Where the list was drawn, for clicks.
    list_area: Rect,
    /// The logo in pixels, drawn for the room it had, or `None` where it can't be.
    logo: Option<(Size, Shown)>,
}

/// The cube and the wordmark, as on quantika.trade.
const LOGO: &str = include_str!("../../../assets/brand/logo-dark.svg");
/// The logo's height in rows, when the screen is tall enough for it.
const LOGO_ROWS: u16 = 4;

/// Shows the welcome until a folder is picked, or `None` to quit. Reads the terminal's events
/// itself, so it runs before anything else does.
pub fn run(terminal: &mut DefaultTerminal, config: &Path) -> io::Result<Option<PathBuf>> {
    let settings = session::load_config(config);
    if let Some(accent) = settings["accent"].as_str() {
        theme::set_accent(accent);
    }
    // The saved theme and window opacity, as the app has them. `main` puts the terminal's own
    // colors back on the way out.
    let mut look = String::new();
    let name = settings["theme"].as_str().unwrap_or(theme::DEFAULT);
    if name != theme::OWN
        && let Some(colors) = theme::sequence(name)
    {
        look += &colors;
        theme::THEMED.store(true, Ordering::Relaxed);
    }
    if let Some(percent) = theme::saved_opacity(&settings) {
        look += &theme::opacity(percent);
    }
    // No project, so the Quantika window draws its tabs itself.
    look += &theme::user_var("QUANTIKA_ROOT", "");
    execute!(io::stdout(), Print(look))?;
    let folder = settings[PROJECTS].as_str().map(PathBuf::from);
    let mut welcome = Welcome::new(home(), config.to_owned(), folder);
    loop {
        terminal.draw(|frame| welcome.draw(frame))?;
        if let Break(choice) = welcome.handle(event::read()?) {
            return Ok(choice);
        }
    }
}

/// Starts quantika-cli again in this terminal, in `folder`, or else on the welcome. Returns only
/// if that fails.
pub fn reexec(folder: Option<&Path>) -> io::Error {
    // By the name it was started with, so PATH finds a newer quantika-cli if one was installed.
    let program = env::args_os()
        .next()
        .unwrap_or_else(|| "quantika-cli".into());
    let mut command = Command::new(program);
    match folder {
        Some(folder) => command.arg(folder).current_dir(folder),
        None => command.env(VAR, "1"),
    };
    command.exec()
}

/// The home folder, as `canonicalize` gives it, so the projects' paths start with it.
pub fn home() -> PathBuf {
    let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.canonicalize().unwrap_or(home)
}

/// Git repositories in `dir`, down to `depth` folders deep, skipping hidden folders and those
/// inside another repository. Symlinks aren't followed, so it can't loop.
// ponytail: runs before the first frame; move it to a thread if a big home folder makes that slow.
fn find_repos(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if path.join(".git").exists() {
            found.push(path);
        } else if depth > 1 {
            find_repos(&path, depth - 1, found);
        }
    }
}

/// What a new project tells the coding agents that work in it: where its code goes.
const AGENTS: &str = include_str!("agents.md");

/// Creates the project `path`, with a folder for its strategies, and the rules its agents read:
/// `AGENTS.md`, which Claude Code gets to through `CLAUDE.md`.
fn start_project(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path.join(project::FOLDER))?;
    let source = project::source().display().to_string();
    fs::write(path.join("AGENTS.md"), AGENTS.replace("{SOURCE}", &source))?;
    fs::write(path.join("CLAUDE.md"), "@AGENTS.md\n")
}

/// The projects to list: the recent ones, then those in `folder`, then the repositories in `home`.
fn find_projects(
    home: &Path,
    config: &Path,
    folder: Option<&Path>,
) -> Vec<(PathBuf, &'static str)> {
    let mut inside: Vec<PathBuf> = (folder.and_then(|folder| fs::read_dir(folder).ok()))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    inside.sort();
    let mut repos = Vec::new();
    find_repos(home, DEPTH, &mut repos);
    repos.sort();
    let recent = session::recent(config);
    let mut projects: Vec<(PathBuf, &'static str)> = Vec::new();
    for (tag, found) in [("recent", recent), ("project", inside), ("git", repos)] {
        for path in found {
            if !projects.iter().any(|(root, _)| *root == path) {
                projects.push((path, tag));
            }
        }
    }
    projects
}

/// The folder suggested for projects: `quantika` in the user's documents, which desktops name in
/// the user's language.
fn suggested(home: &Path) -> PathBuf {
    let dirs = fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let documents = (dirs.lines())
        .find_map(|line| line.strip_prefix("XDG_DOCUMENTS_DIR=\"$HOME/"))
        .map(|rest| rest.trim_end().trim_end_matches('"'))
        .filter(|name| !name.is_empty());
    home.join(documents.unwrap_or("Documents")).join("quantika")
}

/// The path `text` is, with `~` as the home folder, which one that starts from nowhere is in.
fn expand(text: &str, home: &Path) -> PathBuf {
    match text.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => home.join(text),
    }
}

/// `path` with the home folder as `~`.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// The folders `text` points at. A path (from `/` or `~/`) gives the subfolders that start with
/// its last part, after the folder itself when it ends in `/`. Other text filters `projects`.
fn candidates(
    text: &str,
    projects: &[(PathBuf, &'static str)],
    home: &Path,
) -> Vec<(PathBuf, &'static str)> {
    if text.is_empty() {
        return projects.to_vec();
    }
    if !(text.starts_with('/') || text == "~" || text.starts_with("~/")) {
        let names: Vec<String> = projects.iter().map(|(path, _)| tilde(path, home)).collect();
        // Words in order, as "aurea web" for aurea-web: the letters only have to come in order.
        return (modal::rank(&names, &text.replace(' ', "")).into_iter())
            .map(|index| projects[index].clone())
            .collect();
    }
    let expanded = match text.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", home.display()),
        None => text.to_owned(),
    };
    let (dir, prefix) = expanded.rsplit_once('/').unwrap_or(("", &expanded));
    let dir = Path::new(if dir.is_empty() { "/" } else { dir });
    let tag = |path: &Path| {
        (projects.iter())
            .find(|(root, _)| root == path)
            .map_or("", |p| p.1)
    };
    let mut found = Vec::new();
    if prefix.is_empty() && dir.is_dir() {
        found.push((dir.to_path_buf(), tag(dir)));
    }
    let mut subfolders: Vec<PathBuf> = (fs::read_dir(dir).into_iter().flatten().flatten())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(prefix) && (prefix.starts_with('.') || !name.starts_with('.'))
        })
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    subfolders.sort();
    found.extend(subfolders.into_iter().map(|path| {
        let tag = tag(&path);
        (path, tag)
    }));
    found
}

impl Welcome {
    fn new(home: PathBuf, config: PathBuf, folder: Option<PathBuf>) -> Welcome {
        let mut welcome = Welcome {
            projects: find_projects(&home, &config, folder.as_deref()),
            home,
            config,
            asking: false,
            message: None,
            folder,
            input: LineInput::default(),
            rows: Vec::new(),
            list: ListState::default(),
            list_area: Rect::default(),
            logo: None,
        };
        welcome.refilter();
        if welcome.folder.is_none() {
            welcome.ask();
        }
        welcome
    }

    /// Asks where projects go, with where they do now, or a suggestion, to take with Enter.
    fn ask(&mut self) {
        let folder = self.folder.clone();
        let folder = folder.unwrap_or_else(|| suggested(&self.home));
        self.input = LineInput::new(&tilde(&folder, &self.home));
        self.asking = true;
        self.rows.clear();
    }

    /// Takes the answer: creates the folder, saves it, and goes on to the projects.
    fn answer(&mut self) -> Result<(), String> {
        let text = self.input.text().trim();
        if text.is_empty() {
            return Err("Type the folder your projects go in".into());
        }
        let folder = expand(text, &self.home);
        let wrong = |err: io::Error| format!("{}: {err}", tilde(&folder, &self.home));
        fs::create_dir_all(&folder).map_err(wrong)?;
        let folder = folder.canonicalize().map_err(wrong)?;
        let mut settings = session::load_config(&self.config);
        settings[PROJECTS] = json!(folder);
        session::save_config(&self.config, &settings)?;
        self.projects = find_projects(&self.home, &self.config, Some(&folder));
        self.folder = Some(folder);
        self.start_over();
        Ok(())
    }

    /// Back to an empty field, and every project.
    fn start_over(&mut self) {
        self.asking = false;
        self.input = LineInput::default();
        self.refilter();
    }

    /// The project what's typed would start, if it's a name that isn't one already.
    fn new_project(&self) -> Option<PathBuf> {
        let name = self.input.text().trim();
        if name.is_empty() || name.contains('/') || name.starts_with(['.', '~']) {
            return None;
        }
        let path = self.folder.as_ref()?.join(name);
        (!path.exists()).then_some(path)
    }

    /// The rows for what's typed now, with the first selected.
    fn refilter(&mut self) {
        let folders = candidates(self.input.text(), &self.projects, &self.home);
        let more = folders.len().saturating_sub(FOLDER_ROWS);
        self.rows = (folders.into_iter().take(FOLDER_ROWS))
            .map(|(path, tag)| Row::Folder(path, tag))
            .collect();
        self.rows.extend(self.new_project().map(Row::New));
        if self.rows.is_empty() {
            self.rows.push(Row::Nothing);
        }
        if more > 0 {
            self.rows.push(Row::More(more));
        }
        self.list.select(Some(0));
    }

    fn handle(&mut self, event: Event) -> ControlFlow<Option<PathBuf>> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.message = None;
                let page = self.list_area.height.max(2) as isize - 1;
                match key.code {
                    KeyCode::Esc if self.asking && self.folder.is_some() => self.start_over(),
                    KeyCode::Esc if !self.asking && !self.input.text().is_empty() => {
                        self.start_over();
                    }
                    KeyCode::Esc => return Break(None),
                    KeyCode::Char('q' | 'c') if key.modifiers == KeyModifiers::CONTROL => {
                        return Break(None);
                    }
                    KeyCode::Enter if self.asking => self.message = self.answer().err(),
                    KeyCode::Enter => return self.open(),
                    KeyCode::Char('p') if key.modifiers == KeyModifiers::CONTROL => self.ask(),
                    // The rest of the keys but the field's are the list's, which isn't there.
                    _ if self.asking => drop(self.input.edit_key(key)),
                    KeyCode::Tab => self.complete(),
                    KeyCode::Up => self.step(-1),
                    KeyCode::Down => self.step(1),
                    KeyCode::PageUp => self.step(-page),
                    KeyCode::PageDown => self.step(page),
                    _ => {
                        if self.input.edit_key(key) {
                            self.refilter();
                        }
                    }
                }
            }
            Event::Paste(text) => {
                self.input.insert(&text);
                if !self.asking {
                    self.refilter();
                }
            }
            Event::Mouse(mouse) if !self.asking => match mouse.kind {
                MouseEventKind::ScrollUp => self.step(-1),
                MouseEventKind::ScrollDown => self.step(1),
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(row) = self.row_at(mouse.column, mouse.row) {
                        self.list.select(Some(row));
                        return self.open();
                    }
                }
                _ => {}
            },
            _ => {}
        }
        Continue(())
    }

    /// Moves the selection `by` rows, short of the `More` row, which is always last.
    fn step(&mut self, by: isize) {
        let last = (self.rows.iter())
            .rposition(|row| !matches!(row, Row::More(_)))
            .unwrap_or(0) as isize;
        let at = (self.list.selected().unwrap_or(0) as isize + by).clamp(0, last);
        self.list.select(Some(at as usize));
    }

    /// The row at a screen position, unless it's the `More` row.
    fn row_at(&self, column: u16, row: u16) -> Option<usize> {
        if !self.list_area.contains(Position::new(column, row)) {
            return None;
        }
        let index = self.list.offset() + (row - self.list_area.y) as usize;
        (self.rows.get(index)).filter(|row| !matches!(row, Row::More(_)))?;
        Some(index)
    }

    /// Opens the selected row: a folder, or a new project's once it's created, ends the welcome.
    fn open(&mut self) -> ControlFlow<Option<PathBuf>> {
        match &self.rows[self.list.selected().unwrap_or(0)] {
            Row::Folder(path, _) => Break(Some(path.clone())),
            Row::New(path) => match start_project(path) {
                Ok(()) => Break(Some(path.clone())),
                Err(err) => {
                    self.message = Some(format!("{}: {err}", tilde(path, &self.home)));
                    Continue(())
                }
            },
            Row::Nothing | Row::More(_) => Continue(()),
        }
    }

    /// Tab: the selected folder's path in the field, to go on into its subfolders.
    fn complete(&mut self) {
        let Some(Row::Folder(path, _)) = self.list.selected().map(|index| &self.rows[index]) else {
            return;
        };
        let mut text = tilde(path, &self.home);
        if !text.ends_with('/') {
            text.push('/');
        }
        self.input = LineInput::new(&text);
        self.refilter();
    }

    fn draw(&mut self, frame: &mut Frame) {
        let screen = frame.area();
        let width = screen.width.min(100);
        let area = Rect {
            x: screen.x + (screen.width - width) / 2,
            width,
            ..screen
        };
        // The logo in pixels where the terminal draws them and there's room, else a line of text.
        let logo = media::pixels() && screen.height >= 20;
        let [title, field, list, footer] = Layout::vertical([
            Constraint::Length(if logo { LOGO_ROWS + 3 } else { 3 }),
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let accent = Style::new().fg(theme::accent());
        let muted = Style::new().fg(theme::MUTED);
        let bold = Style::new().add_modifier(Modifier::BOLD);

        let version = concat!("v", env!("CARGO_PKG_VERSION"));
        let tagline = "  Algorithmic and agentic trading in the terminal";
        if logo {
            let room = Rect::new(title.x, title.y + 1, title.width, LOGO_ROWS);
            let size = room.as_size();
            if self.logo.as_ref().is_none_or(|(drawn, _)| *drawn != size) {
                self.logo = media::svg(LOGO, size).ok().map(|shown| (size, shown));
            }
            if let Some((_, shown)) = &mut self.logo {
                media::draw(frame, room, shown);
            }
            let line = Line::from(vec![Span::styled(version, muted), Span::raw(tagline)]);
            let below = Rect::new(title.x, room.bottom(), title.width, 1);
            frame.render_widget(Paragraph::new(line), below);
        } else {
            let heading = Line::from(vec![
                Span::styled("◆ Quantika ", accent.add_modifier(Modifier::BOLD)),
                Span::styled(version, muted),
                Span::raw(tagline),
            ]);
            frame.render_widget(Paragraph::new(vec![Line::default(), heading]), title);
        }

        let label = match self.asking {
            true => "Where do you want to save your projects? › ",
            false => "Open a project › ",
        };
        let [label_area, input_area] =
            Layout::horizontal([Constraint::Length(label.width() as u16), Constraint::Min(1)])
                .areas(Rect { height: 1, ..field });
        frame.render_widget(Paragraph::new(Span::styled(label, bold)), label_area);
        self.input.draw(frame, input_area);
        if self.input.text().is_empty() && !self.asking {
            let hint = "a word to find one, a name for a new one, or a path like ~/code";
            frame.render_widget(Paragraph::new(Span::styled(hint, muted)), input_area);
        }

        if self.asking {
            let what =
                "Each new project gets a folder of its own in it. It's created if it isn't there.";
            let what = Paragraph::new(Span::styled(what, muted)).wrap(Wrap { trim: true });
            frame.render_widget(what, list);
        }
        let width = list.width as usize;
        let items: Vec<ListItem> = (self.rows.iter())
            .map(|row| ListItem::new(self.row_line(row, width)))
            .collect();
        let highlight = Style::new().fg(Color::Black).bg(theme::accent());
        frame.render_stateful_widget(
            List::new(items).highlight_style(highlight),
            list,
            &mut self.list,
        );
        self.list_area = list;

        if let Some(message) = &self.message {
            let message = Span::styled(message.as_str(), Style::new().fg(theme::NOTE));
            return frame.render_widget(Paragraph::new(message), footer);
        }
        let mut spans = Vec::new();
        let keys: &[(&str, &str)] = match (self.asking, &self.folder) {
            (true, None) => &[("Enter", "save"), ("Esc", "quit")],
            (true, Some(_)) => &[("Enter", "save"), ("Esc", "back")],
            (false, _) => &[
                ("↑↓", "move"),
                ("Enter", "open"),
                ("Tab", "complete"),
                ("Ctrl+P", "projects folder"),
                ("Esc", "quit"),
            ],
        };
        for &(key, what) in keys {
            spans.push(Span::styled(key, accent.add_modifier(Modifier::BOLD)));
            spans.push(Span::raw(format!(" {what}  ")));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), footer);
    }

    /// A row as shown: what it opens on the left, what it is on the right.
    fn row_line(&self, row: &Row, width: usize) -> Line<'static> {
        let muted = Style::new().fg(theme::MUTED);
        let (left, right) = match row {
            Row::Folder(path, tag) => (Span::raw(tilde(path, &self.home)), *tag),
            Row::New(path) => (
                Span::raw(format!("New project: {}", tilde(path, &self.home))),
                "new",
            ),
            Row::Nothing => {
                let text = if self.input.text().is_empty() {
                    "No projects yet: type a name to start one, or a folder's path to open it"
                } else {
                    "No folder matches"
                };
                (Span::styled(text, muted), "")
            }
            Row::More(more) => {
                let text = format!("… and {more} more: type to find them");
                (Span::styled(text, muted), "")
            }
        };
        let used = 2 + left.width();
        let gap = width.saturating_sub(used + right.width() + 2).max(2);
        Line::from(vec![
            Span::raw("  "),
            left,
            Span::raw(" ".repeat(gap)),
            Span::styled(right, muted),
        ])
    }
}

#[cfg(test)]
#[path = "../tests/unit/welcome.rs"]
mod tests;
