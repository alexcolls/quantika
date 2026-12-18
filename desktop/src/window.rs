//! A window: its tabs, the one in front, and where everything in it is.

use std::error::Error;
use std::num::NonZeroU16;
use std::time::Instant;

use unicode_width::UnicodeWidthStr;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{MouseButton, MouseScrollDelta};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::ModifiersState;
use winit::platform::{wayland::WindowAttributesExtWayland, x11::WindowAttributesExtX11};
use winit::window::{CursorIcon, ResizeDirection, Window, WindowAttributes};

use crate::gl::{self, Gl};
use crate::keys::{self, Mouse};
use crate::paint::{Canvas, Cursor, Painter};
use crate::tab::{Look, Size, Tab};

/// The text's size in points, and the sizes Ctrl++ and Ctrl+- stop at.
const POINTS: f32 = 11.0;
const SMALLEST: f32 = 6.0;
const LARGEST: f32 = 40.0;
/// The window's opacity until quantika-cli says another: its `DEFAULT_OPACITY`.
const OPACITY: f32 = 0.7;
/// The least room around the cells, in pixels: the window is resized by it.
const MARGIN: u32 = 4;

/// What was last drawn, to draw again only what changed.
#[derive(Default, PartialEq)]
struct Scene {
    pane: u64,
    size: (u32, u32),
    cell: (u32, u32),
    bar: String,
    look: Look,
    opacity: f32,
}

pub struct Win {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// When the desktop last asked to close it.
    pub closing: Option<Instant>,
    points: f32,
    painter: Painter,
    canvas: Canvas,
    scene: Scene,
    rows: Vec<Vec<vt100::Cell>>,
    cursor: Option<(u16, Cursor)>,
    focused: bool,
    /// The mouse: the cell it's on, the button held, and the wheel's part of a step.
    at: (u16, u16),
    edge: Option<ResizeDirection>,
    held: Option<MouseButton>,
    wheel: f64,
    gl: Gl,
    /// Last, as the surface in `gl` is on it.
    pub window: Window,
}

/// How many rows and columns fit in `size` pixels, and where the first is: what's left over is
/// split evenly between the top and the bottom, and between the sides, which get as many columns as
/// leave them closest to that.
fn fit(size: (u32, u32), cell: (u32, u32)) -> ((u16, u16), (u32, u32)) {
    let rows = (size.1.saturating_sub(2 * MARGIN) / cell.1).max(1);
    let top = size.1.saturating_sub(rows * cell.1) / 2;
    let room = size.0.saturating_sub(2 * top);
    let mut columns = ((room + cell.0 / 2) / cell.0).max(1);
    if size.0.saturating_sub(columns * cell.0) < 2 * MARGIN && columns > 1 {
        columns -= 1;
    }
    let left = size.0.saturating_sub(columns * cell.0) / 2;
    ((rows as u16, columns as u16), (left, top))
}

/// The edge or corner of a window of `size` that `at` is on, to resize it by: it has no frame.
fn edge(at: PhysicalPosition<f64>, size: (u32, u32)) -> Option<ResizeDirection> {
    use ResizeDirection::*;
    let near = f64::from(MARGIN);
    let (west, north) = (at.x < near, at.y < near);
    let (east, south) = (
        at.x >= f64::from(size.0) - near,
        at.y >= f64::from(size.1) - near,
    );
    Some(match (west, east, north, south) {
        (true, _, true, _) => NorthWest,
        (_, true, true, _) => NorthEast,
        (true, _, _, true) => SouthWest,
        (_, true, _, true) => SouthEast,
        (true, ..) => West,
        (_, true, ..) => East,
        (_, _, true, _) => North,
        (_, _, _, true) => South,
        _ => return None,
    })
}

/// How many agents of a tab wait on an answer, from its `QUANTIKA_AGENTS`.
fn waiting(agents: &str) -> &str {
    let count = agents.split(' ').next().unwrap_or_default();
    if count == "0" { "" } else { count }
}

/// What a click on the tabs' row does.
#[derive(Debug, PartialEq)]
pub enum OnBar {
    Tab(usize),
    New,
}

impl Win {
    pub fn new(event_loop: &ActiveEventLoop) -> Result<Win, Box<dyn Error>> {
        // No frame, as the app fills it: the desktop's own keys move it.
        let attributes = WindowAttributes::default()
            .with_title("Quantika")
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size(LogicalSize::new(1280, 800));
        // By this name the desktop finds its menu entry, and so its icon.
        let attributes = WindowAttributesExtX11::with_name(attributes, "quantika", "quantika");
        let attributes = WindowAttributesExtWayland::with_name(attributes, "quantika", "quantika");
        let (window, gl) = gl::window(event_loop, attributes)?;
        window.set_ime_allowed(true); // Accents and other alphabets.
        let painter = Painter::new(pixels(POINTS, &window));
        Ok(Win {
            tabs: Vec::new(),
            active: 0,
            closing: None,
            points: POINTS,
            painter,
            canvas: Canvas::new(0, 0),
            scene: Scene::default(),
            rows: Vec::new(),
            cursor: None,
            focused: true,
            at: (0, 0),
            edge: None,
            held: None,
            wheel: 0.0,
            gl,
            window,
        })
    }

    pub fn front(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Whether this draws the tabs, on a row of its own: a project's quantika-cli draws them
    /// itself, with a menu, but the welcome doesn't.
    fn bar(&self) -> bool {
        self.tabs.len() > 1 && self.front().is_some_and(|tab| tab.said().welcome)
    }

    fn size(&self) -> (u32, u32) {
        let PhysicalSize { width, height } = self.window.inner_size();
        (width, height)
    }

    /// The size a tab has here.
    pub fn tab_size(&self) -> Size {
        let (width, height) = self.painter.cell;
        let ((rows, columns), _) = fit(self.size(), self.painter.cell);
        let rows = rows.saturating_sub(self.bar() as u16).max(1);
        (rows, columns, width, height)
    }

    /// Gives the tab in front the size it has now. The others get theirs as they come there.
    pub fn arrange(&mut self) {
        let size = self.tab_size();
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.resize(size);
            let title = match tab.title() {
                "Quantika" => "Quantika".to_owned(),
                title => format!("{title} - Quantika"),
            };
            self.window.set_title(&title);
        }
        self.window.request_redraw();
    }

    pub fn activate(&mut self, tab: usize) {
        self.active = tab.min(self.tabs.len().saturating_sub(1));
        self.arrange();
    }

    /// Goes `by` tabs on, and round.
    pub fn cycle(&mut self, by: isize) {
        let count = self.tabs.len().max(1) as isize;
        self.activate((self.active as isize + by).rem_euclid(count) as usize);
    }

    /// Moves tab `from` to place `to`, in front.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let tab = self.tabs.remove(from);
        let to = to.min(self.tabs.len());
        self.tabs.insert(to, tab);
        self.activate(to);
    }

    /// Adds `tab` after the one in front, or at `at`, and goes to it.
    pub fn add(&mut self, tab: Tab) {
        let at = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(at, tab);
        self.activate(at);
    }

    pub fn remove(&mut self, at: usize) -> Tab {
        let tab = self.tabs.remove(at);
        let front = if at < self.active {
            self.active - 1
        } else {
            self.active
        };
        self.activate(front);
        tab
    }

    /// Makes the text `by` points larger, or with none its own size again.
    pub fn zoom(&mut self, by: Option<f32>) {
        self.points = by.map_or(POINTS, |by| (self.points + by).clamp(SMALLEST, LARGEST));
        self.rescale();
    }

    /// After the text's size or the screen's scale changed.
    pub fn rescale(&mut self) {
        self.painter.resize(pixels(self.points, &self.window));
        self.arrange();
    }

    pub fn focus(&mut self, focused: bool) {
        self.focused = focused;
        self.window.request_redraw();
    }

    /// The tabs' row as text, and each tab's columns on it, then the +'s.
    fn bar_text(&self) -> (String, Vec<std::ops::Range<u16>>) {
        let (mut text, mut places, mut at) = (String::new(), Vec::new(), 0);
        let titles = (self.tabs.iter().enumerate()).map(|(index, tab)| {
            let waiting = waiting(&tab.said().agents);
            let mark = if waiting.is_empty() {
                String::new()
            } else {
                format!(" ?{waiting}")
            };
            let style = if index == self.active {
                "1;7"
            } else {
                "38;2;138;144;162"
            };
            (style, format!(" {}: {}{mark} ", index + 1, tab.title()))
        });
        for (style, title) in titles.chain([("37", " + ".to_owned())]) {
            let width = title.width() as u16;
            places.push(at..at + width);
            at += width;
            text += &format!("\x1b[{style}m{title}\x1b[m");
        }
        (text, places)
    }

    /// Draws what changed since the last time.
    pub fn draw(&mut self) -> Result<(), Box<dyn Error>> {
        let size = self.size();
        let Some(tab) = self
            .tabs
            .get(self.active)
            .filter(|_| size.0 > 0 && size.1 > 0)
        else {
            return Ok(());
        };
        let cell = self.painter.cell;
        let ((_, columns), (left, top)) = fit(size, cell);
        let (screen, said) = (tab.screen(), tab.said());
        let bar = if self.bar() {
            self.bar_text().0
        } else {
            String::new()
        };
        let scene = Scene {
            pane: tab.pane,
            size,
            cell,
            look: said.look.clone(),
            opacity: said.opacity.unwrap_or(OPACITY),
            bar,
        };
        let all = scene != self.scene;
        if all {
            if (self.canvas.width, self.canvas.height) != (size.0 as usize, size.1 as usize) {
                self.canvas = Canvas::new(size.0 as usize, size.1 as usize);
            }
            (self.canvas).background(0..size.1 as usize, &scene.look, scene.opacity);
            self.rows.clear();
        }

        let shift = u16::from(!scene.bar.is_empty());
        let cells = |screen: &vt100::Screen, row: u16| -> Vec<vt100::Cell> {
            (0..columns)
                .filter_map(|column| screen.cell(row, column).cloned())
                .collect()
        };
        let cursor = (!screen.hide_cursor()).then(|| {
            let (row, column) = screen.cursor_position();
            (row, (column, screen.cursor_style(), self.focused))
        });
        let mut changed: Option<(usize, usize)> = all.then_some((0, size.1 as usize));
        if all && shift == 1 {
            let one = NonZeroU16::MIN;
            let width = NonZeroU16::new(columns).unwrap_or(one);
            let mut bar = vt100::Parser::new(one, width, 0);
            bar.process(format!("\x1b[?7l{}", scene.bar).as_bytes());
            let row = cells(bar.screen(), 0);
            let at = (left, top);
            self.painter.row(
                &mut self.canvas,
                at,
                0,
                &row,
                &scene.look,
                &said.pictures,
                None,
            );
        }
        for row in 0..screen.size().0.get() {
            let line = cells(screen, row);
            let on = |cursor: Option<(u16, Cursor)>| cursor.filter(|&(at, _)| at == row);
            let (now, before) = (on(cursor), on(self.cursor));
            if self.rows.get(row as usize) == Some(&line) && now == before {
                continue;
            }
            let y = top + u32::from(row + shift) * cell.1;
            let (from, to) = (y as usize, (y + cell.1).min(size.1) as usize);
            if from >= to {
                break; // Not resized yet.
            }
            if !all {
                (self.canvas).background(from..to, &scene.look, scene.opacity);
            }
            let cursor = now.map(|(_, cursor)| cursor);
            self.painter.row(
                &mut self.canvas,
                (left, y),
                row,
                &line,
                &scene.look,
                &said.pictures,
                cursor,
            );
            changed = Some(changed.map_or((from, to), |(a, b)| (a.min(from), b.max(to))));
            match self.rows.get_mut(row as usize) {
                Some(old) => *old = line,
                None => self.rows.push(line),
            }
        }
        (self.scene, self.cursor) = (scene, cursor);
        let (from, to) = changed.unwrap_or((0, 0));
        self.gl.show(&self.window, &self.canvas, from..to)
    }

    /// Sends the tab in front what the mouse did, when it listens.
    fn report(&self, what: Mouse, mods: ModifiersState) {
        let row = self.at.1.checked_sub(self.bar() as u16);
        if let (Some(tab), Some(row)) = (self.front(), row)
            && tab.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None
        {
            tab.send(keys::mouse(what, (self.at.0, row), mods));
        }
    }

    pub fn mouse_moved(&mut self, to: PhysicalPosition<f64>, mods: ModifiersState) {
        let edge = edge(to, self.size()).filter(|_| !self.window.is_maximized());
        if edge != self.edge {
            self.edge = edge;
            let icon = edge.map_or(CursorIcon::Default, CursorIcon::from);
            self.window.set_cursor(icon);
        }
        let ((rows, columns), (left, top)) = fit(self.size(), self.painter.cell);
        let cell = |at: f64, from: u32, size: u32, count: u16| {
            let at = (at - f64::from(from)) / f64::from(size);
            at.clamp(0.0, f64::from(count - 1)) as u16
        };
        let at = (
            cell(to.x, left, self.painter.cell.0, columns),
            cell(to.y, top, self.painter.cell.1, rows),
        );
        if at != self.at {
            self.at = at;
            self.report(Mouse::Move(self.held), mods);
        }
    }

    /// A button went down or up. Returns what it was on, if that's the tabs' row.
    pub fn mouse_button(
        &mut self,
        button: MouseButton,
        down: bool,
        mods: ModifiersState,
    ) -> Option<OnBar> {
        if let (Some(edge), true, MouseButton::Left) = (self.edge, down, button) {
            let _ = self.window.drag_resize_window(edge);
            return None;
        }
        self.held = down.then_some(button);
        if self.bar() && self.at.1 == 0 {
            let (_, places) = self.bar_text();
            let place = places.iter().position(|place| place.contains(&self.at.0));
            return place
                .filter(|_| down)
                .map(|place| match place == self.tabs.len() {
                    true => OnBar::New,
                    false => OnBar::Tab(place),
                });
        }
        let what = if down {
            Mouse::Down(button)
        } else {
            Mouse::Up(button)
        };
        self.report(what, mods);
        None
    }

    pub fn mouse_wheel(&mut self, by: MouseScrollDelta, mods: ModifiersState) {
        self.wheel += match by {
            MouseScrollDelta::LineDelta(_, lines) => f64::from(lines),
            MouseScrollDelta::PixelDelta(by) => by.y / f64::from(self.painter.cell.1),
        };
        while self.wheel.abs() >= 1.0 {
            let way = if self.wheel > 0.0 {
                Mouse::Up1
            } else {
                Mouse::Down1
            };
            self.report(way, mods);
            self.wheel -= self.wheel.signum();
        }
    }
}

/// `points` as pixels on `window`'s screen.
fn pixels(points: f32, window: &Window) -> f32 {
    points * 96.0 / 72.0 * window.scale_factor() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_fill_the_window_with_even_margins() {
        // 34 rows of 23 leave 18 for both margins, and the sides get about as much.
        assert_eq!(fit((1280, 800), (9, 23)), ((34, 140), (10, 9)));
        assert_eq!(
            fit((10, 10), (9, 23)),
            ((1, 1), (0, 0)),
            "a window too small"
        );
    }

    #[test]
    fn its_edges_resize_it() {
        let at = |x: f64, y: f64| edge(PhysicalPosition::new(x, y), (100, 50));
        assert_eq!(at(0.0, 0.0), Some(ResizeDirection::NorthWest));
        assert_eq!(at(99.0, 25.0), Some(ResizeDirection::East));
        assert_eq!(at(50.0, 49.0), Some(ResizeDirection::South));
        assert_eq!(at(50.0, 25.0), None);
    }
}
