//! The Quantika app: a window that runs quantika-cli, a project per tab.
//!
//! quantika-cli is the same program as in a terminal. It draws everything, the window's tabs
//! included, and asks the window for what only a window does: see `tab.rs`.

mod gl;
mod keys;
mod paint;
mod tab;
mod window;

use std::error::Error;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::WindowId;

use tab::{Look, Start, Tab};
use window::{OnBar, Win};

/// How many closed tabs Ctrl+Shift+R can bring back.
const CLOSED: usize = 20;
/// How long after a tap of AltGr a number goes to that tab.
const TAP: Duration = Duration::from_millis(1500);
/// Asked to close again within this, the window closes without quantika-cli's say.
const INSIST: Duration = Duration::from_secs(5);

/// What the threads tell the app.
pub enum Event {
    Output(u64, Vec<u8>),
    Exit(u64),
    /// Another `quantika` was started, in a folder or nowhere.
    Open(Option<PathBuf>),
}

struct App {
    proxy: EventLoopProxy<Event>,
    clipboard: Option<arboard::Clipboard>,
    windows: Vec<Win>,
    /// The folder it was started on, until its first window opens.
    start: Option<Option<PathBuf>>,
    next_pane: u64,
    /// The projects of the tabs closed, the last last.
    closed: Vec<PathBuf>,
    mods: ModifiersState,
    /// When AltGr last went down, until another key, and whether it's down still.
    altgr: Option<(Instant, bool)>,
    /// Where the tabs are kept for the next start, and what was last written there.
    record: PathBuf,
    written: String,
    failed: Option<String>,
}

/// A window to reopen: its tabs, each with the name Alt+R gave it, and which is in front.
type Kept = (Vec<(Start, Option<String>)>, usize);

/// The windows `record` has, with the tabs whose folders are still there.
fn kept(record: &str) -> Vec<Kept> {
    let Ok(Value::Array(windows)) = serde_json::from_str(record) else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    (windows.iter())
        .filter_map(|window| {
            let (mut tabs, mut active) = (Vec::new(), 0);
            for (index, tab) in window["tabs"].as_array()?.iter().enumerate() {
                let root = tab["root"].as_str().map(PathBuf::from);
                let Some(root) = root.filter(|root| root.is_dir()) else {
                    continue;
                };
                if window["active"].as_u64() == Some(index as u64) {
                    active = tabs.len();
                }
                let again = seen.contains(&root);
                seen.push(root.clone());
                let name = tab["name"].as_str().map(str::to_owned);
                tabs.push((Start::Project(root, again), name));
            }
            (!tabs.is_empty()).then_some((tabs, active))
        })
        .collect()
}

impl App {
    /// The window and the tab with this pane.
    fn find(&self, pane: u64) -> Option<(usize, usize)> {
        (self.windows.iter().enumerate()).find_map(|(window, win)| {
            let tab = win.tabs.iter().position(|tab| tab.pane == pane)?;
            Some((window, tab))
        })
    }

    fn open_tab(&mut self, window: usize, start: &Start) -> Result<(), String> {
        let win = &mut self.windows[window];
        let look = win
            .front()
            .map_or_else(Look::default, |tab| tab.said().look.clone());
        let pane = self.next_pane;
        self.next_pane += 1;
        let tab = Tab::open(start, pane, win.tab_size(), look, self.proxy.clone())?;
        win.add(tab);
        self.remember();
        Ok(())
    }

    /// A new window with `start` in it. Without one it's still there, for more tabs.
    fn open_window(&mut self, event_loop: &ActiveEventLoop, start: &Start) -> Result<(), String> {
        let win = Win::new(event_loop).map_err(|err| format!("couldn't open a window: {err}"))?;
        self.windows.push(win);
        self.open_tab(self.windows.len() - 1, start)
    }

    /// The first windows: `folder`'s, or else those there were, or else the last project's.
    fn begin(
        &mut self,
        event_loop: &ActiveEventLoop,
        folder: Option<PathBuf>,
    ) -> Result<(), String> {
        if let Some(folder) = folder {
            return self.open_window(event_loop, &Start::Project(folder, false));
        }
        let record = std::fs::read_to_string(&self.record).unwrap_or_default();
        for (tabs, active) in kept(&record) {
            for (index, (start, name)) in tabs.iter().enumerate() {
                match index {
                    0 => self.open_window(event_loop, start)?,
                    _ => self.open_tab(self.windows.len() - 1, start)?,
                }
                let win = self.windows.last_mut().expect("it was just opened");
                let at = win.active;
                win.tabs[at].name = name.clone();
            }
            self.windows.last_mut().expect("as above").activate(active);
        }
        self.remember();
        match self.windows.is_empty() {
            true => self.open_window(event_loop, &Start::Last),
            false => Ok(()),
        }
    }

    /// Writes the tabs down, if they changed, for quantika-cli, which draws them, and for the next
    /// start. The last ones stay as they were.
    fn remember(&mut self) {
        let windows: Vec<Value> = (self.windows.iter())
            .filter(|win| !win.tabs.is_empty())
            .map(|win| {
                let tabs: Vec<Value> = (win.tabs.iter())
                    .map(|tab| {
                        let mut kept = json!({"pane": tab.pane, "title": tab.title()});
                        if let Some(root) = tab.root() {
                            kept["root"] = json!(root);
                            kept["agents"] = json!(tab.said().agents);
                        }
                        if let Some(name) = &tab.name {
                            kept["name"] = json!(name);
                        }
                        kept
                    })
                    .collect();
                json!({"active": win.active, "tabs": tabs})
            })
            .collect();
        let text = Value::Array(windows).to_string();
        if text != "[]" && text != self.written {
            if let Err(err) = tab::write(&self.record, &text) {
                eprintln!("quantika: {}: {err}", self.record.display());
            }
            self.written = text;
        }
    }

    /// Does what the quantika-cli in `pane` asks, or what a key does:
    ///
    /// `tab` and `window` open the welcome, `next`, `previous` and `activate` go to a tab, `move` takes
    /// it to a place in its window, `close`, `duplicate` and `rename` it, `reopen` brings back the one
    /// closed last, `fullscreen` fills the screen and `quit` closes them all, to be reopened. Those
    /// about a tab take its pane, or else are about the one in front.
    fn ask(&mut self, event_loop: &ActiveEventLoop, pane: u64, what: &str) -> Result<(), String> {
        let (what, rest) = what.split_once(' ').unwrap_or((what, ""));
        let (of, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let Some((window, tab)) = self.find(of.parse().unwrap_or(pane)) else {
            return Ok(());
        };
        let win = &mut self.windows[window];
        match what {
            "tab" => self.open_tab(window, &Start::Welcome)?,
            "window" => self.open_window(event_loop, &Start::Welcome)?,
            "next" => win.cycle(1),
            "previous" => win.cycle(-1),
            "activate" => win.activate(tab),
            "move" => win.move_tab(tab, rest.parse().unwrap_or(tab)),
            "rename" => {
                win.tabs[tab].name = Some(rest.to_owned()).filter(|name| !name.is_empty());
                win.arrange();
            }
            // Its quantika-cli asks first about what's open in it.
            "close" => {
                win.activate(tab);
                let tab = &win.tabs[tab];
                tab.send(if tab.root().is_some() {
                    keys::CLOSE
                } else {
                    keys::QUIT
                });
            }
            "duplicate" => {
                let root = win.tabs[tab].root().map(Path::to_owned);
                let start = root.map_or(Start::Welcome, |root| Start::Project(root, true));
                self.open_tab(window, &start)?;
            }
            "reopen" => {
                while let Some(root) = self.closed.pop() {
                    if root.is_dir() {
                        let mut tabs = self.windows.iter().flat_map(|win| &win.tabs);
                        let again = tabs.any(|tab| tab.root() == Some(&root));
                        self.open_tab(window, &Start::Project(root, again))?;
                        break;
                    }
                }
            }
            // Not the whole screen: some desktops draw what's behind as black then.
            "fullscreen" => win.window.set_maximized(!win.window.is_maximized()),
            "quit" => {
                event_loop.exit();
                return Ok(());
            }
            _ => {}
        }
        self.remember();
        Ok(())
    }

    /// The same, saying so if it fails.
    fn act(&mut self, event_loop: &ActiveEventLoop, pane: u64, what: &str) {
        if let Err(err) = self.ask(event_loop, pane, what) {
            eprintln!("quantika: {err}");
        }
    }

    /// A tab's quantika-cli ended: the tab goes, then its window, then the app.
    fn exited(&mut self, event_loop: &ActiveEventLoop, pane: u64) {
        let Some((window, at)) = self.find(pane) else {
            return;
        };
        if let Some(root) = self.windows[window].remove(at).root() {
            self.closed.push(root.to_owned());
            let extra = self.closed.len().saturating_sub(CLOSED);
            self.closed.drain(..extra);
        }
        if self.windows[window].tabs.is_empty() {
            self.windows.remove(window);
        }
        if self.windows.is_empty() {
            return event_loop.exit();
        }
        self.remember();
    }

    fn paste(&mut self, window: usize) {
        let text = self
            .clipboard
            .as_mut()
            .and_then(|clipboard| clipboard.get_text().ok());
        if let (Some(text), Some(tab)) = (text, self.windows[window].front()) {
            tab.send(keys::paste(&text));
        }
    }

    /// The window's own keys. Returns what they ask, or `None` for quantika-cli's.
    fn shortcut(&mut self, window: usize, key: &KeyEvent) -> Option<String> {
        let (ctrl, alt, shift) = (
            self.mods.control_key(),
            self.mods.alt_key(),
            self.mods.shift_key(),
        );
        let number = match key.physical_key {
            PhysicalKey::Code(code) => [
                KeyCode::Digit1,
                KeyCode::Digit2,
                KeyCode::Digit3,
                KeyCode::Digit4,
                KeyCode::Digit5,
                KeyCode::Digit6,
                KeyCode::Digit7,
                KeyCode::Digit8,
                KeyCode::Digit9,
            ]
            .iter()
            .position(|&digit| digit == code),
            _ => None,
        };
        let win = &mut self.windows[window];
        let go_to = |number: usize| {
            let pane = win.tabs.get(number).map(|tab| tab.pane);
            pane.map_or(String::new(), |pane| format!("activate {pane}"))
        };
        // AltGr held with ← or →, or tapped before a number: held, it types the number's sign.
        if let Some((at, held)) = self.altgr.take() {
            match &key.logical_key {
                Key::Named(NamedKey::ArrowLeft) if held => {
                    self.altgr = Some((at, held));
                    return Some("previous".into());
                }
                Key::Named(NamedKey::ArrowRight) if held => {
                    self.altgr = Some((at, held));
                    return Some("next".into());
                }
                _ if !held && at.elapsed() < TAP && !(ctrl || alt || shift) => {
                    if let Some(number) = number {
                        return Some(go_to(number));
                    }
                }
                _ => {}
            }
        }
        if ctrl
            && shift
            && !alt
            && let Some(number) = number
        {
            return Some(go_to(number));
        }
        let base = key.key_without_modifiers();
        let what = match (ctrl, alt, shift, &base) {
            (true, false, true, Key::Character(base)) => match base.to_lowercase().as_str() {
                "t" => "tab",
                "r" => "reopen",
                "d" => "duplicate",
                "w" => "close",
                "v" => {
                    self.paste(window);
                    ""
                }
                "+" | "=" => {
                    win.zoom(Some(1.0));
                    ""
                }
                _ => return None,
            },
            (true, false, false, Key::Character(base)) => {
                win.zoom(match base.as_str() {
                    "+" | "=" => Some(1.0),
                    "-" => Some(-1.0),
                    "0" => None,
                    _ => return None,
                });
                ""
            }
            (false, false, true, Key::Named(NamedKey::Insert)) => {
                self.paste(window);
                ""
            }
            (true, false, false, Key::Named(NamedKey::Tab | NamedKey::PageDown)) => "next",
            (true, false, true, Key::Named(NamedKey::Tab)) => "previous",
            (true, false, false, Key::Named(NamedKey::PageUp)) => "previous",
            (false, true, false, Key::Named(NamedKey::Enter)) => "fullscreen",
            _ => return None,
        };
        Some(what.to_owned())
    }

    fn on_key(&mut self, event_loop: &ActiveEventLoop, window: usize, key: &KeyEvent) {
        let pressed = key.state == ElementState::Pressed;
        if key.logical_key == Key::Named(NamedKey::AltGraph) {
            self.altgr = match (pressed, self.altgr) {
                (true, _) => Some((Instant::now(), true)),
                (false, altgr) => altgr.map(|(at, _)| (at, false)),
            };
            return;
        }
        if !pressed || self.mods.super_key() {
            return;
        }
        let what = self.shortcut(window, key);
        let Some(tab) = self.windows[window].front() else {
            return;
        };
        match what {
            Some(what) => {
                let pane = tab.pane;
                self.act(event_loop, pane, &what);
            }
            None => {
                let base = key.key_without_modifiers();
                tab.send(keys::encode(
                    &key.logical_key,
                    &base,
                    key.text.as_deref(),
                    self.mods,
                ));
            }
        }
    }

    /// The desktop closes a window: its quantika-cli asks first, as Ctrl+Q does. Asked twice, it
    /// closes, and the last one's tabs are kept.
    fn close(&mut self, event_loop: &ActiveEventLoop, window: usize) {
        let win = &mut self.windows[window];
        if win.closing.is_none_or(|at| at.elapsed() > INSIST) {
            win.closing = Some(Instant::now());
            if let Some(tab) = win.front() {
                tab.send(keys::QUIT);
            }
            return;
        }
        if self.windows.len() == 1 {
            return event_loop.exit();
        }
        self.windows.remove(window);
        self.remember();
    }
}

impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(folder) = self.start.take()
            && let Err(err) = self.begin(event_loop, folder)
        {
            self.failed = Some(err);
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event {
            Event::Output(pane, bytes) => {
                let Some((window, at)) = self.find(pane) else {
                    return;
                };
                let win = &mut self.windows[window];
                let (asks, copied) = win.tabs[at].output(&bytes);
                if at == win.active {
                    win.arrange();
                } else {
                    win.window.request_redraw(); // Its title may be on the tabs' row.
                }
                if let (Some(text), Some(clipboard)) = (copied, &mut self.clipboard)
                    && let Err(err) = clipboard.set_text(text)
                {
                    eprintln!("quantika: couldn't copy: {err}");
                }
                for what in asks {
                    self.act(event_loop, pane, &what);
                }
                self.remember();
            }
            Event::Exit(pane) => self.exited(event_loop, pane),
            Event::Open(folder) => {
                let start = folder.map_or(Start::Welcome, |folder| {
                    let mut tabs = self.windows.iter().flat_map(|win| &win.tabs);
                    let again = tabs.any(|tab| tab.root() == Some(&folder));
                    Start::Project(folder, again)
                });
                if let Err(err) = self.open_window(event_loop, &start) {
                    eprintln!("quantika: {err}");
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(window) = self.windows.iter().position(|win| win.window.id() == id) else {
            return;
        };
        let mods = self.mods;
        let win = &mut self.windows[window];
        match event {
            WindowEvent::RedrawRequested => {
                if let Err(err) = win.draw() {
                    eprintln!("quantika: couldn't draw: {err}");
                }
            }
            WindowEvent::Resized(_) => win.arrange(),
            WindowEvent::ScaleFactorChanged { .. } => win.rescale(),
            WindowEvent::Focused(focused) => win.focus(focused),
            WindowEvent::CloseRequested => self.close(event_loop, window),
            WindowEvent::ModifiersChanged(mods) => self.mods = mods.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => self.on_key(event_loop, window, &event),
            WindowEvent::Ime(Ime::Commit(text)) => {
                if let Some(tab) = win.front() {
                    tab.send(text);
                }
            }
            WindowEvent::CursorMoved { position, .. } => win.mouse_moved(position, mods),
            WindowEvent::MouseWheel { delta, .. } => win.mouse_wheel(delta, mods),
            WindowEvent::MouseInput { state, button, .. } => {
                let down = state == ElementState::Pressed;
                let on = win.mouse_button(button, down, mods);
                let front = win.front().map(|tab| tab.pane);
                let pane = match on {
                    Some(OnBar::Tab(tab)) => Some(win.tabs[tab].pane),
                    Some(OnBar::New) => front,
                    None => None,
                };
                let Some(pane) = pane else { return };
                let what = match (on, button) {
                    (Some(OnBar::New), _) => "tab",
                    (_, MouseButton::Middle) => "close",
                    _ => "activate",
                };
                self.act(event_loop, pane, what);
            }
            _ => {}
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Where quantika-cli's settings are, too: its `session::config_path`.
fn config_folder() -> PathBuf {
    (std::env::var_os("XDG_CONFIG_HOME").filter(|folder| !folder.is_empty()))
        .map(PathBuf::from)
        .or_else(|| Some(home()?.join(".config")))
        .unwrap_or_else(|| ".".into())
        .join("quantika")
}

/// The folder to open: the one given, or else the one it's started in, unless that's home or `/`,
/// where its icon starts it.
fn folder(given: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    let folder = given.clone().or_else(|| std::env::current_dir().ok());
    let Some(folder) = folder else {
        return Ok(None);
    };
    let found = folder.canonicalize().ok().filter(|folder| folder.is_dir());
    let Some(found) = found else {
        let usage = "usage: quantika [folder]";
        return Err(format!("{} isn't a folder\n{usage}", folder.display()));
    };
    let home = home().and_then(|home| home.canonicalize().ok());
    let nowhere = found.parent().is_none() || Some(&found) == home.as_ref();
    Ok((given.is_some() || !nowhere).then_some(found))
}

/// Has the Quantika that's running open `folder`, as one keeps all the windows' tabs. Returns
/// whether one is.
fn hand_over(socket: &Path, folder: Option<&Path>) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let folder = folder.map_or(String::new(), |folder| {
        folder.to_string_lossy().into_owned()
    });
    stream.write_all(format!("{folder}\n").as_bytes()).is_ok()
}

fn listen(socket: &Path, proxy: EventLoopProxy<Event>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(socket); // One that crashed left it: none answered.
    let listener = UnixListener::bind(socket)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(stream).read_line(&mut line).is_err() {
                continue;
            }
            let folder = Some(PathBuf::from(line.trim_end_matches('\n')));
            let folder = folder.filter(|folder| folder.is_dir());
            if proxy.send_event(Event::Open(folder)).is_err() {
                break;
            }
        }
    });
    Ok(())
}

fn run() -> Result<(), Box<dyn Error>> {
    let given = std::env::args_os().nth(1);
    if given
        .as_ref()
        .is_some_and(|arg| arg == "-V" || arg == "--version")
    {
        println!("quantika {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let folder = folder(given.map(PathBuf::from))?;
    // Away from the shell it was typed in, which gets its prompt back at once, and whose end
    // leaves the window open. What goes wrong still shows there.
    if std::io::stdin().is_terminal() {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(&folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        command.process_group(0).spawn()?;
        return Ok(());
    }
    let config = config_folder();
    let socket = (std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from))
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(|| config.clone())
        .join("quantika-window.sock");
    if hand_over(&socket, folder.as_deref()) {
        return Ok(());
    }
    let event_loop = EventLoop::<Event>::with_user_event().build()?;
    let proxy = event_loop.create_proxy();
    if let Err(err) = listen(&socket, proxy.clone()) {
        eprintln!("quantika: {}: {err}", socket.display());
    }
    let mut app = App {
        proxy,
        clipboard: arboard::Clipboard::new().ok(),
        windows: Vec::new(),
        start: Some(folder),
        next_pane: 1,
        closed: Vec::new(),
        mods: ModifiersState::empty(),
        altgr: None,
        record: config.join("window.json"),
        written: String::new(),
        failed: None,
    };
    event_loop.run_app(&mut app)?;
    let _ = std::fs::remove_file(&socket);
    app.failed.map_or(Ok(()), |err| Err(err.into()))
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("quantika: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_tabs_are_reopened_where_their_folders_are() {
        let here = std::env::temp_dir().canonicalize().unwrap();
        let record = json!([
            {"active": 2, "tabs": [
                {"pane": 1, "root": "/gone/away"},
                {"pane": 2, "root": here},
                {"pane": 3, "root": here, "name": "again"},
                {"pane": 4, "title": "Quantika"},
            ]},
            {"active": 0, "tabs": [{"pane": 9, "title": "Quantika"}]},
        ]);
        let tab = |again, name: Option<&str>| {
            (Start::Project(here.clone(), again), name.map(str::to_owned))
        };
        let tabs = vec![tab(false, None), tab(true, Some("again"))];
        assert_eq!(kept(&record.to_string()), [(tabs, 1)]);
        assert!(kept("[").is_empty());
    }
}
