//! Every command with its keys, for the F1 list, the Keys popover and the footer's buttons.
//! Running one presses its keys where they belong, so the list can't drift from what the keys
//! do. From kalipso's commands.rs, adapted to quantika's panes.

use crossterm::event::{KeyCode, KeyModifiers};

use crate::app::Focus;
use crate::explorer::{DATA, WATCHLIST};

/// Where a command's keys go.
#[derive(Clone, Copy)]
pub enum Place {
    /// Wherever the focus is.
    Here,
    Pane(Focus),
    /// A tab of the Explorer pane.
    Left(usize),
}

#[derive(Clone, Copy)]
pub enum Action {
    Keys(&'static [(KeyCode, KeyModifiers)]),
    /// A footer button's popover, which has no key.
    Popover(Popover),
    /// Asks the Quantika window to do it, through its `quantika.lua`: the keys are the window's.
    Window(&'static str),
}

/// The footer's popovers: a button's commands and settings, in a list above it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Popover {
    /// Switching and opening projects.
    Project,
    Keys,
    /// Backtest runs: a new one, or one to open in the Monitor.
    Runs,
    Claude,
    /// Every coding agent's skills.
    Skills,
    Layout,
    Theme,
    /// The actions of the Explorer's tab that don't fit its row, behind its ….
    Actions,
    /// The right-click menu of a Terminal or Monitor tab.
    Tab,
    /// The right-click menu of a project's tab, on the Quantika window's tab row.
    ProjectTab,
    /// What the data home holds, and what the machine and Quantika use.
    Stats,
}

impl Popover {
    /// Whether its rows end in the keys that do the same, drawn as keycaps.
    pub fn shows_keys(self) -> bool {
        use Popover::*;
        matches!(
            self,
            Project | Keys | Claude | Layout | Actions | Tab | ProjectTab
        )
    }
}

pub struct Command {
    pub name: &'static str,
    pub keys: &'static str,
    pub place: Place,
    pub action: Action,
}

impl Command {
    /// The command as the F1 list and the popovers show it.
    pub fn item(&self) -> String {
        row(self.name, self.keys)
    }
}

/// A list's row for what some keys do: its label, then the keys after two spaces, which the
/// lists draw as keycaps on the right. With no keys, the label.
pub fn row(label: &str, keys: &str) -> String {
    match keys {
        "" => label.to_owned(),
        keys => format!("{label}  {keys}"),
    }
}

/// A list row's label and its keys, as [`row`] made it, or `None` for a row with no keys.
pub fn split_row(item: &str) -> Option<(&str, &str)> {
    let (label, keys) = item.rsplit_once("  ")?;
    (!keys.is_empty() && !keys.starts_with(' ')).then(|| (label.trim_end(), keys))
}

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

const fn keys(
    name: &'static str,
    keys: &'static str,
    place: Place,
    press: &'static [(KeyCode, KeyModifiers)],
) -> Command {
    Command {
        name,
        keys,
        place,
        action: Action::Keys(press),
    }
}

const fn popover(name: &'static str, kind: Popover) -> Command {
    Command {
        name,
        keys: "",
        place: Place::Here,
        action: Action::Popover(kind),
    }
}

const fn window(name: &'static str, keys: &'static str, what: &'static str) -> Command {
    Command {
        name,
        keys,
        place: Place::Here,
        action: Action::Window(what),
    }
}

use KeyCode::{Char, Enter, F, Left as ArrowLeft, Right as ArrowRight};
use Place::{Here, Left, Pane};

pub const COMMANDS: &[Command] = &[
    keys("Show every command", "F1", Here, &[(F(1), NONE)]),
    popover("Project: switch, open, new tab or window", Popover::Project),
    popover("Show the keys for the focused pane", Popover::Keys),
    popover("Runs: backtest, open a run, or go live", Popover::Runs),
    popover("Claude: new tabs, model and effort", Popover::Claude),
    popover(
        "Skills: every agent's, on or off, into a tab",
        Popover::Skills,
    ),
    popover("Layout: panes, zoom and quotes", Popover::Layout),
    popover("Change the theme or the accent color", Popover::Theme),
    popover(
        "Stats: the data on disk, the machine and Quantika's use",
        Popover::Stats,
    ),
    keys(
        "Next tab, on into the next pane",
        "Alt+→",
        Here,
        &[(ArrowRight, ALT)],
    ),
    keys(
        "Previous tab, back into the previous pane",
        "Alt+←",
        Here,
        &[(ArrowLeft, ALT)],
    ),
    keys(
        "Go to a tab of the focused pane, by number",
        "Alt+1…9",
        Here,
        &[(Char('1'), ALT)],
    ),
    keys("Zoom the focused pane", "Alt+Z", Here, &[(Char('z'), ALT)]),
    keys(
        "Hide or show the Explorer pane",
        "Ctrl+B",
        Pane(Focus::Monitor),
        &[(Char('b'), CTRL)],
    ),
    keys(
        "New tab in the focused pane",
        "Alt+T",
        Here,
        &[(Char('t'), ALT)],
    ),
    keys(
        "Reopen the tab closed last",
        "Alt+Shift+T",
        Here,
        &[(Char('T'), ALT.union(SHIFT))],
    ),
    keys(
        "Duplicate the focused tab",
        "Alt+Shift+D",
        Here,
        &[(Char('D'), ALT.union(SHIFT))],
    ),
    keys(
        "Rename the focused tab",
        "Alt+Shift+R",
        Here,
        &[(Char('R'), ALT.union(SHIFT))],
    ),
    keys("Close the focused tab", "Alt+W", Here, &[(Char('w'), ALT)]),
    keys(
        "Previous tab in the focused pane",
        "Alt+PgUp",
        Here,
        &[(KeyCode::PageUp, ALT)],
    ),
    keys(
        "Next tab in the focused pane",
        "Alt+PgDn",
        Here,
        &[(KeyCode::PageDown, ALT)],
    ),
    keys(
        "Open another folder: the welcome",
        "Alt+O",
        Here,
        &[(Char('o'), ALT)],
    ),
    window("New project tab: the welcome", "Ctrl+Shift+T", "tab"),
    window("New window: the welcome", "", "window"),
    window("Next project tab", "Ctrl+Tab", "next"),
    window("Previous project tab", "Ctrl+Shift+Tab", "previous"),
    window(
        "Reopen the project tab closed last",
        "Ctrl+Shift+R",
        "reopen",
    ),
    window("Duplicate the project tab", "Ctrl+Shift+D", "duplicate"),
    window("Rename the project tab", "Alt+R", "rename"),
    window("Close the project tab", "Ctrl+Shift+W", "close"),
    window(
        "Full screen, and back to the small window",
        "Alt+Enter",
        "fullscreen",
    ),
    window("Split: a terminal above", "Alt+Shift+↑", "split Up"),
    window("Split: a terminal below", "Alt+Shift+↓", "split Down"),
    window("Split: a terminal on the left", "Alt+Shift+←", "split Left"),
    window(
        "Split: a terminal on the right",
        "Alt+Shift+→",
        "split Right",
    ),
    keys(
        "First tab, in the Explorer pane",
        "Alt+Home",
        Here,
        &[(KeyCode::Home, ALT)],
    ),
    keys(
        "Last tab, in the Monitor pane",
        "Alt+End",
        Here,
        &[(KeyCode::End, ALT)],
    ),
    keys("Quit", "Ctrl+Q", Here, &[(Char('q'), CTRL)]),
    keys(
        "New terminal tab",
        "Alt+T 1",
        Pane(Focus::Terminal),
        &[(Char('t'), ALT), (Char('1'), NONE)],
    ),
    keys(
        "New Claude Code tab",
        "Alt+T 2",
        Pane(Focus::Terminal),
        &[(Char('t'), ALT), (Char('2'), NONE)],
    ),
    keys(
        "New Codex tab",
        "Alt+T 3",
        Pane(Focus::Terminal),
        &[(Char('t'), ALT), (Char('3'), NONE)],
    ),
    keys(
        "New tab: pick a coding agent",
        "Alt+T",
        Pane(Focus::Terminal),
        &[(Char('t'), ALT)],
    ),
    keys(
        "Terminal pane: scroll back (Esc leaves)",
        "Alt+S",
        Pane(Focus::Terminal),
        &[(Char('s'), ALT)],
    ),
    keys(
        "Terminal pane: next tab",
        "Shift+→",
        Pane(Focus::Terminal),
        &[(ArrowRight, SHIFT)],
    ),
    keys(
        "Explorer pane: next tab",
        "Shift+→",
        Pane(Focus::Explorer),
        &[(ArrowRight, SHIFT)],
    ),
    keys(
        "Watchlist: chart the selected symbol",
        "Enter",
        Left(WATCHLIST),
        &[(Enter, NONE)],
    ),
    keys(
        "Watchlist: add a symbol",
        "a",
        Left(WATCHLIST),
        &[(Char('a'), NONE)],
    ),
    keys(
        "Watchlist: remove the selected symbol",
        "d",
        Left(WATCHLIST),
        &[(Char('d'), NONE)],
    ),
    keys(
        "Watchlist: fetch the selected's daily bars into Data",
        "f",
        Left(WATCHLIST),
        &[(Char('f'), NONE)],
    ),
    keys(
        "Watchlist: refresh the quotes",
        "r",
        Left(WATCHLIST),
        &[(Char('r'), NONE)],
    ),
    keys(
        "Watchlist: change over a longer timeframe",
        "→",
        Left(WATCHLIST),
        &[(ArrowRight, NONE)],
    ),
    keys(
        "Watchlist: change over a shorter timeframe",
        "←",
        Left(WATCHLIST),
        &[(ArrowLeft, NONE)],
    ),
    keys(
        "Data: chart the selected series",
        "Enter",
        Left(DATA),
        &[(Enter, NONE)],
    ),
    keys("Show the watchlist", "", Left(WATCHLIST), &[]),
    keys(
        "Data: fetch a series",
        "n",
        Left(DATA),
        &[(Char('n'), NONE)],
    ),
    keys(
        "Data: update the selected series",
        "f",
        Left(DATA),
        &[(Char('f'), NONE)],
    ),
    keys(
        "Data: backtest the selected series",
        "b",
        Left(DATA),
        &[(Char('b'), NONE)],
    ),
    keys(
        "Monitor: chart a symbol",
        "Alt+T",
        Pane(Focus::Monitor),
        &[(Char('t'), ALT)],
    ),
    keys(
        "Monitor: the chart's next timeframe",
        "]",
        Pane(Focus::Monitor),
        &[(Char(']'), NONE)],
    ),
    keys(
        "Monitor: the chart's previous timeframe",
        "[",
        Pane(Focus::Monitor),
        &[(Char('['), NONE)],
    ),
    keys(
        "Monitor: zoom the chart in",
        "+",
        Pane(Focus::Monitor),
        &[(Char('+'), NONE)],
    ),
    keys(
        "Monitor: zoom the chart out",
        "-",
        Pane(Focus::Monitor),
        &[(Char('-'), NONE)],
    ),
    keys(
        "Monitor: line or candles",
        "c",
        Pane(Focus::Monitor),
        &[(Char('c'), NONE)],
    ),
    keys(
        "Monitor: a low-pass filter over the chart",
        "l",
        Pane(Focus::Monitor),
        &[(Char('l'), NONE)],
    ),
    keys(
        "Monitor: refresh the chart",
        "r",
        Pane(Focus::Monitor),
        &[(Char('r'), NONE)],
    ),
    keys(
        "Monitor: edit the run's backtest and run it again",
        "e",
        Pane(Focus::Monitor),
        &[(Char('e'), NONE)],
    ),
    keys(
        "Monitor: delete the run",
        "x",
        Pane(Focus::Monitor),
        &[(Char('x'), NONE)],
    ),
    keys(
        "Monitor: open the run selected in the runs",
        "Enter",
        Pane(Focus::Monitor),
        &[(Enter, NONE)],
    ),
    keys(
        "Monitor: mark the run selected to compare its equity",
        "Space",
        Pane(Focus::Monitor),
        &[(Char(' '), NONE)],
    ),
    keys(
        "Monitor: sort the runs by the next column",
        "s",
        Pane(Focus::Monitor),
        &[(Char('s'), NONE)],
    ),
    keys(
        "Monitor: edit the live run and start it",
        "e",
        Pane(Focus::Monitor),
        &[(Char('e'), NONE)],
    ),
    keys(
        "Monitor: start the live run, or follow the one going",
        "Enter",
        Pane(Focus::Monitor),
        &[(Enter, NONE)],
    ),
    keys(
        "Monitor: stop the live run, which keeps it",
        "s",
        Pane(Focus::Monitor),
        &[(Char('s'), NONE)],
    ),
    keys(
        "Monitor pane: next tab",
        "Shift+→",
        Pane(Focus::Monitor),
        &[(ArrowRight, SHIFT)],
    ),
];

/// The footer's buttons, each with the command it runs. Those that open a popover get a ▴.
pub const FOOTER: [(&str, &str); 8] = [
    ("Project", "Project: switch, open, new tab or window"),
    ("Keys", "Show the keys for the focused pane"),
    ("Runs", "Runs: backtest, open a run, or go live"),
    ("Claude", "Claude: new tabs, model and effort"),
    ("Skills", "Skills: every agent's, on or off, into a tab"),
    ("Layout", "Layout: panes, zoom and quotes"),
    ("Theme", "Change the theme or the accent color"),
    (
        "Stats",
        "Stats: the data on disk, the machine and Quantika's use",
    ),
];

/// The command that opens `kind`'s popover.
pub fn popover_command(kind: Popover) -> Option<&'static Command> {
    (COMMANDS.iter()).find(|command| matches!(command.action, Action::Popover(k) if k == kind))
}

pub fn named(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

#[cfg(test)]
#[path = "../tests/unit/keymap.rs"]
mod tests;
