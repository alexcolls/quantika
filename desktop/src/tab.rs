//! A tab: a quantika-cli in a pty, the screen it draws, and what it asks of the window.
//!
//! quantika-cli asks through user variables, `OSC 1337;SetUserVar=NAME=base64`:
//!
//! | Variable | |
//! |---|---|
//! | `QUANTIKA_ROOT` | its project's folder, or nothing on the welcome |
//! | `QUANTIKA_AGENTS` | how many of its agents wait on an answer, work, are done and failed |
//! | `QUANTIKA_OPACITY` | the window's opacity, in percent |
//! | `QUANTIKA_GRADIENT` | its theme's gradient, as colors from the top, or nothing |
//! | `QUANTIKA_DO` | something to do, see `App::ask`, then a count, so the same again is a change |
//!
//! Its theme's other colors come as any terminal's do, with OSC 4, 10, 11, 12 and 104, and its
//! pictures as iTerm2's do, with `OSC 1337;File=`.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;

use base64ct::{Base64, Encoding};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use winit::event_loop::EventLoopProxy;

use crate::Event;

pub type Rgb = [u8; 3];

/// A theme's colors.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub palette: [Rgb; 16],
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    /// Drawn down the window in place of the background: its top, middle and bottom.
    pub gradient: Option<[Rgb; 3]>,
}

impl Default for Look {
    /// Quantika Steel, as quantika-cli's `theme.rs` has it, until it says another.
    fn default() -> Look {
        let hex = |n: u32| [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        Look {
            palette: [
                0x1B1D27, 0xFF2E63, 0x08F7BE, 0xF9ED69, 0x05D9E8, 0xF70A8D, 0x01FFC3, 0xE0E5EC,
                0x31354A, 0xFF4A7A, 0x2EFC8F, 0xFCE588, 0x4BEAFA, 0xFA4DB1, 0x4AFADD, 0xFFFFFF,
            ]
            .map(hex),
            foreground: hex(0xC0C3C8),
            background: hex(0x0E1116),
            cursor: hex(0x5BE9F5),
            gradient: Some([0x151A21, 0x0E1116, 0x07090C].map(hex)),
        }
    }
}

/// `#AEE2FF` or `rgb:ae/e2/ff`.
fn color(text: &str) -> Option<Rgb> {
    let hex: String = match text.strip_prefix("rgb:") {
        Some(parts) => parts.split('/').collect(),
        None => text.strip_prefix('#')?.to_owned(),
    };
    let n = u32::from_str_radix(&hex, 16).ok()?;
    (hex.len() == 6).then_some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// A picture on the screen. Its cells hold a character of its own, from a private plane no font
/// has, so whatever is written over one, or clears it, takes that part of the picture away.
pub struct Picture {
    pub image: image::RgbaImage,
    /// The cell its top left is on.
    pub row: u16,
    pub column: u16,
}

const PRIVATE: std::ops::Range<u32> = 0x10_0000..0x10_FFFE;

/// What a tab said, beyond what's on its screen.
#[derive(Default)]
pub struct Said {
    pub title: String,
    pub look: Look,
    pub root: Option<String>,
    /// Whether it shows the welcome, which doesn't draw the window's tabs.
    pub welcome: bool,
    pub agents: String,
    /// From 0 to 1.
    pub opacity: Option<f32>,
    pub pictures: HashMap<char, Picture>,
    drawn: u32,
    /// What to write on the screen for the picture that just came.
    marks: String,
    /// A cell's size in pixels.
    cell: (u32, u32),
    /// What to do next, and to the clipboard.
    pub asks: Vec<String>,
    pub copied: Option<String>,
    reply: Vec<u8>,
}

impl Said {
    fn variable(&mut self, name: &str, value: String) {
        match name {
            "QUANTIKA_ROOT" => {
                self.welcome = value.is_empty();
                self.root = Some(value).filter(|root| !root.is_empty());
                self.agents.clear();
            }
            "QUANTIKA_AGENTS" => self.agents = value,
            "QUANTIKA_OPACITY" => {
                let percent = value.parse::<f32>().ok();
                self.opacity = percent.map(|percent| (percent / 100.0).clamp(0.1, 1.0));
            }
            "QUANTIKA_GRADIENT" => {
                let colors: Vec<Rgb> = value.split(' ').filter_map(color).collect();
                self.look.gradient = colors.try_into().ok();
            }
            "QUANTIKA_DO" => {
                // Without its count.
                let what = value.rsplit_once(' ').map_or("", |(what, _)| what);
                self.asks.push(what.to_owned());
            }
            _ => {}
        }
    }

    /// Puts a picture at the cursor: `feed` then marks the cells it covers.
    fn picture(&mut self, screen: &vt100::Screen, png: &[u8]) -> Option<()> {
        let png = Base64::decode_vec(std::str::from_utf8(png).ok()?).ok()?;
        let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png);
        let image = image.ok()?.into_rgba8();
        let (row, column) = screen.cursor_position();
        let (rows, columns) = screen.size();
        let cells = |pixels: u32, cell: u32| pixels.div_ceil(cell.max(1)) as u16;
        let wide = cells(image.width(), self.cell.0).min(columns.get().saturating_sub(column));
        let tall = cells(image.height(), self.cell.1).min(rows.get().saturating_sub(row));

        // Those no cell shows any more go first.
        let shown: HashSet<char> = (0..rows.get())
            .flat_map(|row| (0..columns.get()).map(move |column| (row, column)))
            .filter_map(|(row, column)| screen.cell(row, column)?.contents().chars().next())
            .collect();
        self.pictures.retain(|mark, _| shown.contains(mark));
        let mark = loop {
            let next = char::from_u32(PRIVATE.start + self.drawn % PRIVATE.len() as u32)?;
            self.drawn = self.drawn.wrapping_add(1);
            if !self.pictures.contains_key(&next) {
                break next;
            }
        };
        let line = mark.to_string().repeat(wide.into());
        let at = |row: u16| format!("\x1b[{};{}H", row + 1, column + 1);
        self.marks = (0..tall).map(|down| at(row + down) + &line).collect();
        self.marks += &at(row);
        self.pictures.insert(mark, Picture { image, row, column });
        Some(())
    }
}

/// Has `parser` read `bytes`, marking each picture's cells before what's after it, which may cover
/// some. A picture ends in a bell.
fn feed(parser: &mut vt100::Parser<Said>, bytes: &[u8]) {
    for part in bytes.split_inclusive(|&byte| byte == 7) {
        parser.process(part);
        let marks = std::mem::take(&mut parser.callbacks_mut().marks);
        parser.process(marks.as_bytes());
    }
}

impl vt100::Callbacks for Said {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title);
        self.title = title.chars().filter(|c| !c.is_control()).collect();
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _: &[u8], data: &[u8]) {
        let text = std::str::from_utf8(data).ok();
        let bytes = text.and_then(|text| Base64::decode_vec(text).ok());
        self.copied = bytes.and_then(|bytes| String::from_utf8(bytes).ok());
    }

    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let defaults = Look::default();
        match params {
            [b"1337", file, .., last] if file.starts_with(b"File=") => {
                if let Some(at) = last.iter().position(|&byte| byte == b':') {
                    self.picture(screen, &last[at + 1..]);
                }
            }
            [b"1337", set] => {
                let set = text(set);
                let Some((name, value)) =
                    (set.strip_prefix("SetUserVar=")).and_then(|set| set.split_once('='))
                else {
                    return;
                };
                let value = Base64::decode_vec(value).unwrap_or_default();
                self.variable(name, text(&value));
            }
            [b"4", index, to] => {
                let index = text(index).parse::<usize>().ok();
                let slot = index.and_then(|index| self.look.palette.get_mut(index));
                if let (Some(slot), Some(color)) = (slot, color(&text(to))) {
                    *slot = color;
                }
            }
            [code @ (b"10" | b"11" | b"12"), to] => {
                if let Some(color) = color(&text(to)) {
                    match *code {
                        b"10" => self.look.foreground = color,
                        b"11" => self.look.background = color,
                        _ => self.look.cursor = color,
                    }
                }
            }
            [b"104"] => self.look.palette = defaults.palette,
            [b"110"] => self.look.foreground = defaults.foreground,
            [b"111"] => self.look.background = defaults.background,
            [b"112"] => self.look.cursor = defaults.cursor,
            _ => {}
        }
    }

    /// quantika-cli asks whether keys can come as `keys.rs` sends them, then for the terminal's
    /// attributes, as every terminal answers that.
    fn unhandled_csi(
        &mut self,
        _: &mut vt100::Screen,
        mark: Option<u8>,
        _: Option<u8>,
        _: &[&[u16]],
        end: char,
    ) {
        match (mark, end) {
            (Some(b'?'), 'u') => self.reply.extend(b"\x1b[?0u"),
            (None, 'c') => self.reply.extend(b"\x1b[?62;22c"),
            _ => {}
        }
    }
}

/// What a new tab opens.
#[derive(Clone, Debug, PartialEq)]
pub enum Start {
    /// The project in this folder, and whether afresh, as a second tab on one starts: its saved
    /// session is the first's.
    Project(PathBuf, bool),
    /// The welcome, to pick one.
    Welcome,
    /// The project worked in last, or else the welcome.
    Last,
}

/// A tab's size: rows, columns, and a cell's width and height in pixels.
pub type Size = (u16, u16, u32, u32);

fn pty_size((rows, cols, width, height): Size) -> PtySize {
    let pixels = |cells: u16, cell: u32| (u32::from(cells) * cell).min(u16::MAX.into()) as u16;
    PtySize {
        rows,
        cols,
        pixel_width: pixels(cols, width),
        pixel_height: pixels(rows, height),
    }
}

fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

pub struct Tab {
    /// Its number, which quantika-cli gets as `QUANTIKA_PANE`.
    pub pane: u64,
    /// The name Alt+R gave it.
    pub name: Option<String>,
    parser: vt100::Parser<Said>,
    input: Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    size: Size,
}

/// The quantika-cli built beside this program, else the one on PATH.
fn cli() -> PathBuf {
    (std::env::current_exe().ok())
        .and_then(|exe| Some(exe.canonicalize().ok()?.with_file_name("quantika-cli")))
        .filter(|cli| cli.is_file())
        .unwrap_or_else(|| "quantika-cli".into())
}

fn command(start: &Start, pane: u64) -> CommandBuilder {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let home = home.unwrap_or_else(|| "/".into());
    let mut command = CommandBuilder::new(cli());
    match start {
        Start::Project(folder, fresh) => {
            command.arg(folder);
            command.cwd(folder);
            if *fresh {
                command.env("QUANTIKA_FRESH", "1");
            }
        }
        Start::Welcome => {
            command.cwd(&home);
            command.env("QUANTIKA_WELCOME", "1");
        }
        Start::Last => command.cwd(&home),
    }
    command.env("QUANTIKA_APP", "1");
    command.env("QUANTIKA_PANE", pane.to_string());
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "quantika");
    // Started from a menu, this may not have the folder agents and tools install to on its PATH.
    let path = std::env::var("PATH").unwrap_or_default();
    command.env("PATH", format!("{}/.local/bin:{path}", home.display()));
    // This is its terminal, whichever this program was started from.
    for other in ["TMUX", "TMUX_PANE", "WEZTERM_PANE", "WEZTERM_EXECUTABLE"] {
        command.env_remove(other);
    }
    command
}

impl Tab {
    /// A new quantika-cli. It wears `look` until it says its own.
    pub fn open(
        start: &Start,
        pane: u64,
        size: Size,
        look: Look,
        proxy: EventLoopProxy<Event>,
    ) -> Result<Tab, String> {
        let text = |err: &dyn std::fmt::Display| format!("couldn't start quantika-cli: {err}");
        let pair = native_pty_system().openpty(pty_size(size));
        let pair = pair.map_err(|err| text(&err))?;
        let child = pair.slave.spawn_command(command(start, pane));
        let mut child = child.map_err(|err| text(&err))?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(|err| text(&err))?;
        let mut writer = pair.master.take_writer().map_err(|err| text(&err))?;
        // A thread each, so a quantika-cli that's busy never holds the window up.
        let (input, queued) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            while let Ok(bytes) = queued.recv() {
                if writer
                    .write_all(&bytes)
                    .and_then(|()| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        thread::spawn(move || {
            let mut chunk = vec![0; 64 * 1024];
            while let Ok(count @ 1..) = reader.read(&mut chunk) {
                let output = Event::Output(pane, chunk[..count].to_vec());
                if proxy.send_event(output).is_err() {
                    break;
                }
            }
            let _ = child.wait();
            let _ = proxy.send_event(Event::Exit(pane));
        });
        let said = Said {
            look,
            cell: (size.2, size.3),
            root: match start {
                Start::Project(folder, _) => Some(folder.to_string_lossy().into_owned()),
                _ => None,
            },
            title: "Quantika".into(),
            ..Said::default()
        };
        let (rows, columns) = (nonzero(size.0), nonzero(size.1));
        Ok(Tab {
            pane,
            name: None,
            parser: vt100::Parser::new_with_callbacks(rows, columns, 0, said),
            input,
            master: pair.master,
            size,
        })
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn said(&self) -> &Said {
        self.parser.callbacks()
    }

    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(bytes.into());
    }

    /// Takes what quantika-cli wrote. Returns what it asks for and what it copied.
    pub fn output(&mut self, bytes: &[u8]) -> (Vec<String>, Option<String>) {
        feed(&mut self.parser, bytes);
        let said = self.parser.callbacks_mut();
        let reply = std::mem::take(&mut said.reply);
        let heard = (std::mem::take(&mut said.asks), said.copied.take());
        if !reply.is_empty() {
            self.send(reply);
        }
        heard
    }

    pub fn resize(&mut self, size: Size) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.parser.set_size(nonzero(size.0), nonzero(size.1));
        self.parser.callbacks_mut().cell = (size.2, size.3);
        let _ = self.master.resize(pty_size(size));
    }

    /// The project it's on.
    pub fn root(&self) -> Option<&Path> {
        self.said().root.as_deref().map(Path::new)
    }

    pub fn title(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.said().title)
    }
}

/// Writes `text` through a temp file, so a reader never sees half of it.
pub fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(temp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser() -> vt100::Parser<Said> {
        let said = Said {
            cell: (10, 20),
            ..Said::default()
        };
        vt100::Parser::new_with_callbacks(nonzero(6), nonzero(10), 0, said)
    }

    fn variable(name: &str, value: &str) -> String {
        let value = Base64::encode_string(value.as_bytes());
        format!("\x1b]1337;SetUserVar={name}={value}\x07")
    }

    #[test]
    fn variables_and_colors_are_heard() {
        let mut parser = parser();
        let mut say = |text: String| parser.process(text.as_bytes());
        say(variable("QUANTIKA_ROOT", "/code/á") + &variable("QUANTIKA_AGENTS", "1 0 0 0"));
        say(variable("QUANTIKA_DO", "rename 7 my tab 3") + &variable("QUANTIKA_DO", "tab 4"));
        say(variable("QUANTIKA_OPACITY", "55"));
        say("\x1b]4;1;rgb:01/02/03\x07\x1b]11;rgb:0a/14/30\x07".into());
        say(variable("QUANTIKA_GRADIENT", "#04211F #0A1430 #1E0B33"));
        say("\x1b[?u\x1b[c\x1b]52;c;aG9sYQ==\x07".into());
        let said = parser.callbacks();
        assert_eq!(
            (said.root.as_deref(), said.welcome),
            (Some("/code/á"), false)
        );
        assert_eq!(said.agents, "1 0 0 0");
        assert_eq!(said.asks, ["rename 7 my tab", "tab"]);
        assert_eq!(said.opacity, Some(0.55));
        assert_eq!(said.look.palette[1], [1, 2, 3]);
        assert_eq!(said.look.background, [0x0A, 0x14, 0x30]);
        assert_eq!(said.look.gradient.unwrap()[2], [0x1E, 0x0B, 0x33]);
        assert_eq!(said.copied.as_deref(), Some("hola"));
        assert_eq!(said.reply, b"\x1b[?0u\x1b[?62;22c");

        // On the welcome next, with a theme that has no gradient.
        let next = variable("QUANTIKA_ROOT", "") + &variable("QUANTIKA_GRADIENT", "");
        parser.process(next.as_bytes());
        let said = parser.callbacks();
        assert_eq!((said.root.as_deref(), said.welcome), (None, true));
        assert_eq!((said.agents.as_str(), said.look.gradient), ("", None));
    }

    #[test]
    fn a_picture_covers_its_cells_until_something_else_does() {
        let mut parser = parser();
        // 25 by 30 pixels, over 3 by 2 cells.
        let image = image::RgbaImage::from_pixel(25, 30, image::Rgba([9, 8, 7, 255]));
        let mut png = io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = Base64::encode_string(png.get_ref());
        let picture =
            format!("\x1b[2;3H\x1b]1337;File=inline=1;size=1;doNotMoveCursor=1:{png}\x07");
        feed(&mut parser, picture.as_bytes());
        assert_eq!(
            parser.screen().cursor_position(),
            (1, 2),
            "the cursor stays"
        );
        let marks = |parser: &vt100::Parser<Said>| {
            let cells = (0..6).flat_map(|row| (0..10).map(move |column| (row, column)));
            let marked = |&(row, column): &(u16, u16)| {
                let mark = parser.screen().cell(row, column).unwrap().contents();
                (mark.chars().next()).is_some_and(|c| parser.callbacks().pictures.contains_key(&c))
            };
            cells.filter(marked).collect::<Vec<_>>()
        };
        assert_eq!(
            marks(&parser),
            [(1, 2), (1, 3), (1, 4), (2, 2), (2, 3), (2, 4)]
        );
        feed(&mut parser, format!("{picture}\x1b[2;4Hx").as_bytes());
        assert_eq!(
            marks(&parser).len(),
            5,
            "a letter takes its cell's part away"
        );
        parser.process(b"\x1b[2J");
        assert!(marks(&parser).is_empty());
        feed(&mut parser, picture.as_bytes());
        assert_eq!(
            parser.callbacks().pictures.len(),
            1,
            "the one before is dropped"
        );
    }
}
