//! Popups: what they ask, what happens with the answer, and drawing them. From kalipso's
//! modal.rs, adapted: quantika's answers, and a one-line `LineInput` in place of the editor's
//! buffer.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, RenderDirection, Sparkline};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use quantika_data::oanda::Env;

use crate::keymap::{Popover, split_row};
use crate::oanda::Act;
use crate::term::{Term, button_style};
use crate::theme;
use crate::ui::{TabHits, tab_line};
use crate::usage::Tile;

/// Rows the tallest popover shows before it scrolls.
const POPOVER_ROWS: usize = 18;
/// The Stats popover's small charts: each one's size, as many a row, and room for so many.
const TILE_WIDTH: u16 = 20;
const TILE_HEIGHT: u16 = 8;
const TILE_COLUMNS: u16 = 3;
const TILES: usize = 6;
/// The Project popover's shell, borders included.
const SHELL_WIDTH: u16 = 92;
const SHELL_HEIGHT: u16 = 18;

/// What to do when a popup is answered.
pub enum Then {
    /// The Terminal pane's tab with this number, by name.
    RenameTab(u64),
    /// The project tab with this pane in the Quantika window, by name.
    RenameProject(u64),
    Quit,
    /// In the Quantika window with other tabs: quit this one, or all of them.
    QuitTabs,
    /// Reopen Quantika in another folder, or on the welcome with `None`.
    Switch(Option<PathBuf>),
    /// A symbol for the watchlist.
    Watch,
    /// `SYMBOL [interval] [from]` to fetch into the catalog.
    Fetch,
    /// A symbol to chart in a new Monitor tab.
    Chart,
    /// The period of the low-pass filter over the Monitor's chart, or nothing for none.
    LowPass,
    /// `yes`, to start a live run that trades real money.
    Mainnet,
    DeleteRun(i64),
    /// Close or cancel something on an OANDA practice account.
    Oanda(Env, Act),
    /// `yes`, to close or cancel something on a live OANDA account.
    OandaLive(Env, Act),
    /// F1's list: run the picked command.
    Command,
    /// A footer popover: run the picked command, or change the picked setting and stay open.
    Popover(Popover),
}

/// One line of text being typed, with the cursor at a byte index. A value given to start with
/// may be all selected, so typing replaces it.
#[derive(Default, Debug)]
pub struct LineInput {
    text: String,
    cursor: usize,
    all: bool,
}

impl LineInput {
    /// `text` with the cursor at its end.
    pub fn new(text: &str) -> LineInput {
        LineInput {
            text: text.to_owned(),
            cursor: text.len(),
            all: false,
        }
    }

    /// `text`, all selected.
    pub fn selected(text: &str) -> LineInput {
        LineInput {
            all: !text.is_empty(),
            ..LineInput::new(text)
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Types `text` at the cursor, in place of the selection. Line breaks become spaces.
    pub fn insert(&mut self, text: &str) {
        if std::mem::take(&mut self.all) {
            self.text.clear();
            self.cursor = 0;
        }
        let text = text.replace(['\r', '\n'], " ");
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    fn before(&self) -> usize {
        (self.text[..self.cursor].char_indices().next_back()).map_or(0, |(at, _)| at)
    }

    fn after(&self) -> usize {
        (self.text[self.cursor..].chars().next())
            .map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    /// Edits with `key`: a character, Backspace, Delete, ←, →, Home, End, Ctrl+A (all), Ctrl+U
    /// (clear). Returns whether the text changed.
    pub fn edit_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let before = self.text.len();
        match key.code {
            KeyCode::Char('a') if ctrl => {
                self.all = !self.text.is_empty();
                return false;
            }
            KeyCode::Char('u') if ctrl => {
                (self.text, self.cursor, self.all) = (String::new(), 0, false);
                return before > 0;
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                return true;
            }
            KeyCode::Backspace | KeyCode::Delete if self.all => {
                (self.text, self.cursor, self.all) = (String::new(), 0, false);
                return before > 0;
            }
            KeyCode::Backspace => {
                let at = self.before();
                self.text.replace_range(at..self.cursor, "");
                self.cursor = at;
            }
            KeyCode::Delete => {
                let end = self.after();
                self.text.replace_range(self.cursor..end, "");
            }
            KeyCode::Left => self.cursor = if self.all { 0 } else { self.before() },
            KeyCode::Right => {
                self.cursor = if self.all {
                    self.text.len()
                } else {
                    self.after()
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            _ => return false,
        }
        self.all = false;
        self.text.len() != before
    }

    /// Draws the text in `area`, scrolled so the cursor shows, and puts the cursor there.
    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        let cursor = self.text[..self.cursor].width();
        let left = (cursor + 1).saturating_sub(area.width as usize);
        let (mut shown, mut column) = (String::new(), 0);
        for c in self.text.chars() {
            let width = c.width().unwrap_or(0);
            if column >= left && column + width <= left + area.width as usize {
                shown.push(c);
            }
            column += width;
        }
        let style = match self.all {
            true => Style::new().add_modifier(Modifier::REVERSED),
            false => Style::new(),
        };
        frame.render_widget(Paragraph::new(Span::styled(shown, style)), area);
        frame.set_cursor_position((area.x + (cursor - left) as u16, area.y));
    }
}

pub enum Modal {
    Input {
        title: String,
        input: LineInput,
        then: Then,
    },
    Confirm {
        title: String,
        then: Then,
    },
    Pick {
        title: String,
        items: Vec<String>,
        filter: String,
        /// Indexes into `items` that match the filter, best first.
        shown: Vec<usize>,
        selected: usize,
        then: Then,
        /// For a footer popover, the button it opens above. `None` centers it.
        anchor: Option<Rect>,
    },
    /// A backtest's or a live run's form.
    Form(Box<crate::form::Form>),
    /// The Project popover's shell, and the folder it is in, which Ctrl+O opens as the project.
    Shell {
        term: Box<Term>,
        cwd: PathBuf,
    },
}

impl Modal {
    /// A text prompt with `value` selected, so typing replaces it.
    pub fn input(title: impl Into<String>, value: &str, then: Then) -> Modal {
        Modal::Input {
            title: title.into(),
            input: LineInput::selected(value),
            then,
        }
    }

    pub fn pick(title: impl Into<String>, items: Vec<String>, then: Then) -> Modal {
        let shown = (0..items.len()).collect();
        Modal::Pick {
            title: title.into(),
            items,
            filter: String::new(),
            shown,
            selected: 0,
            then,
            anchor: None,
        }
    }

    pub fn popover(
        kind: Popover,
        title: String,
        items: Vec<String>,
        anchor: Option<Rect>,
    ) -> Modal {
        let mut modal = Modal::pick(title, items, Then::Popover(kind));
        if let Modal::Pick { anchor: at, .. } = &mut modal {
            *at = anchor;
        }
        modal
    }
}

/// How well `query` matches `item`, or `None` if its letters don't appear in order. Ignores
/// case, and favours runs of letters, word starts, the file name, and short items.
pub fn fuzzy_score(item: &str, query: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let item = item.to_lowercase();
    let query = query.to_lowercase();
    let mut wanted = query.chars().peekable();
    let mut score = 0;
    let mut previous = None;
    let mut previous_matched = false;
    for c in item.chars() {
        let matched = wanted.peek() == Some(&c);
        if matched {
            wanted.next();
            score += 1;
            if previous_matched {
                score += 4;
            }
            if previous.is_none_or(|p: char| !p.is_alphanumeric()) {
                score += 6;
            }
        }
        previous_matched = matched;
        previous = Some(c);
    }
    if wanted.peek().is_some() {
        return None;
    }
    let name_start = item.rfind('/').map_or(0, |slash| slash + 1);
    if item[name_start..].contains(&query) {
        score += 40;
    } else if item.contains(&query) {
        score += 20;
    }
    Some(score * 16 - item.chars().count() as i64)
}

/// Indexes of the items matching `filter`, best first. Ties keep the original order.
pub fn rank(items: &[String], filter: &str) -> Vec<usize> {
    let mut scored: Vec<(i64, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| fuzzy_score(item, filter).map(|score| (score, index)))
        .collect();
    scored.sort_by_key(|&(score, _)| std::cmp::Reverse(score));
    scored.into_iter().map(|(_, index)| index).collect()
}

/// A footer popover: a list right above its button, or in the middle when F1 opened it, under
/// its `tabs` if it has any, with the active one's index, or else small charts, `tiles`. Its
/// settings have a ✓ when `is_set`, given each row's index in `items` and its text. Returns
/// where it is, where each row is and where each tab is.
fn draw_popover(
    frame: &mut Frame,
    modal: &Modal,
    is_set: &dyn Fn(usize, &str) -> Option<bool>,
    tabs: Option<(&[String], usize)>,
    tiles: Option<&[Tile]>,
) -> (Rect, TabHits, TabHits) {
    let Modal::Pick {
        title,
        items,
        filter,
        shown,
        selected,
        anchor,
        then,
    } = modal
    else {
        return (Rect::default(), TabHits::default(), TabHits::default());
    };
    let keys = matches!(then, Then::Popover(kind) if kind.shows_keys());
    let screen = frame.area();
    let (rows, width) = match tiles {
        Some(tiles) => {
            let columns = (screen.width.saturating_sub(2) / TILE_WIDTH).clamp(1, TILE_COLUMNS);
            let count = tiles.len().max(TILES) as u16;
            (
                count.div_ceil(columns) * TILE_HEIGHT,
                (columns * TILE_WIDTH + 2).max(title.width() as u16 + 6),
            )
        }
        None => {
            let widest = (shown.iter().take(200))
                .map(|&index| row_width(&items[index], keys))
                .max()
                .unwrap_or(0) as u16;
            // Borders, the ✓ and a space on the right.
            let width = (widest + 5).max(title.width() as u16 + 6).clamp(24, 76);
            (shown.len().clamp(1, POPOVER_ROWS) as u16, width)
        }
    };
    let rows = rows + u16::from(tabs.is_some());
    let width = width.min(screen.width);
    let area = match anchor {
        Some(anchor) => beside(*anchor, width, rows + 2, screen),
        None => {
            let height = (rows + 2).min(screen.height);
            let x = screen.x + (screen.width - width) / 2;
            Rect::new(x, screen.y + (screen.height - height) / 3, width, height)
        }
    };
    let mut block = popup_block(title);
    if !filter.is_empty() {
        let typed = Line::styled(
            format!(" filter: {filter} "),
            Style::new().add_modifier(Modifier::DIM),
        );
        block = block.title_bottom(typed);
    }
    let mut inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let mut hits = Vec::new();
    let mut tab_hits = TabHits::default();
    if let Some((titles, active)) = tabs
        && !inner.is_empty()
    {
        let (line, at) = tab_line(titles, &[], active, Rect { height: 1, ..inner });
        frame.render_widget(Paragraph::new(line), inner);
        tab_hits = at;
        inner.y += 1;
        inner.height -= 1;
    }
    if inner.is_empty() {
        return (area, TabHits(hits), tab_hits);
    }
    if let Some(tiles) = tiles {
        draw_tiles(frame, tiles, inner);
        return (area, TabHits(hits), tab_hits);
    }
    if shown.is_empty() {
        let none =
            Paragraph::new("  nothing matches").style(Style::new().add_modifier(Modifier::DIM));
        frame.render_widget(none, inner);
    }
    let visible = inner.height as usize;
    let top = (*selected + 1).saturating_sub(visible);
    for (row, &index) in shown.iter().enumerate().skip(top).take(visible) {
        let item = &items[index];
        let rect = Rect {
            y: inner.y + (row - top) as u16,
            height: 1,
            ..inner
        };
        let (style, mark) = if row == *selected {
            let on = Style::new().fg(Color::Black).bg(theme::accent());
            (on, on)
        } else {
            (Style::new(), Style::new().fg(theme::accent()))
        };
        let check = if is_set(index, item) == Some(true) {
            "✓ "
        } else {
            "  "
        };
        let mut line = vec![Span::styled(check, mark)];
        let (label, keycap) = match split_row(item).filter(|_| keys) {
            Some((label, keys)) => (label, Some(keys)),
            None => (item.as_str(), None),
        };
        if row == *selected {
            line.push(Span::raw(label.to_owned()));
        } else {
            line.extend(item_spans(label));
        }
        if let Some(keys) = keycap {
            let used = check.width() + label.width();
            line.extend(keycap_spans(keys, used, rect.width as usize));
        }
        frame.render_widget(Paragraph::new(Line::from(line)).style(style), rect);
        hits.push((row, rect));
    }
    (area, TabHits(hits), tab_hits)
}

/// Where a popup `width` by `height` opens by the button at `at`: lined up with its left edge,
/// above it when it's in the lower half of the screen, as the footer is, and below it otherwise.
pub(crate) fn beside(at: Rect, width: u16, height: u16, screen: Rect) -> Rect {
    let x = (at.x.min(screen.right().saturating_sub(width))).max(screen.x);
    if at.y > screen.y + screen.height / 2 {
        let bottom = at.y.clamp(screen.y, screen.bottom());
        let height = height.min(bottom - screen.y);
        Rect::new(x, bottom - height, width, height)
    } else {
        let top = at.bottom().clamp(screen.y, screen.bottom());
        Rect::new(x, top, width, height.min(screen.bottom() - top))
    }
}

/// The Stats popover's small square charts, as many a row as fit in `area`.
fn draw_tiles(frame: &mut Frame, tiles: &[Tile], area: Rect) {
    if tiles.is_empty() {
        let wait = Paragraph::new(" Measuring...").style(Style::new().fg(theme::MUTED));
        frame.render_widget(wait, area);
    }
    let columns = (area.width / TILE_WIDTH).max(1);
    for (index, tile) in tiles.iter().enumerate() {
        let (column, row) = (index as u16 % columns, index as u16 / columns);
        let x = area.x + column * TILE_WIDTH;
        let y = area.y + row * TILE_HEIGHT;
        let rect = Rect::new(x, y, TILE_WIDTH, TILE_HEIGHT).intersection(area);
        if !rect.is_empty() {
            draw_tile(frame, tile, rect);
        }
    }
}

/// A small chart: its title on the border, the value now and its detail, then the values
/// before as bars, newest on the right, or its lines of text.
fn draw_tile(frame: &mut Frame, tile: &Tile, area: Rect) {
    let muted = Style::new().fg(theme::MUTED);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(muted)
        .title(Span::styled(
            format!(" {} ", tile.title),
            Style::new().add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let gap = usize::from(inner.width).saturating_sub(tile.value.width() + tile.detail.width());
    let head = Line::from(vec![
        Span::styled(
            tile.value.clone(),
            Style::new()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" ".repeat(gap.max(1))),
        Span::styled(tile.detail.clone(), muted),
    ]);
    frame.render_widget(Paragraph::new(head), Rect { height: 1, ..inner });
    let body = Rect {
        y: inner.y + 1,
        height: inner.height - 1,
        ..inner
    };
    if !tile.lines.is_empty() {
        let lines: Vec<Line> = tile
            .lines
            .iter()
            .map(|line| Line::raw(line.clone()))
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
        return;
    }
    let newest: Vec<u64> = (tile.history.iter().rev())
        .take(usize::from(body.width))
        .copied()
        .collect();
    // Room above the highest, so a steady value doesn't look like a full one.
    let max = match tile.max {
        0 => (newest.iter().copied().max().unwrap_or(0) * 5).div_ceil(4),
        max => max,
    };
    let bars = Sparkline::default()
        .data(&newest)
        .max(max.max(1))
        .direction(RenderDirection::RightToLeft)
        .style(Style::new().fg(theme::accent()));
    frame.render_widget(bars, body);
}

/// How wide a list's row is drawn: with its keys as a keycap when `keys`, and a space after.
fn row_width(item: &str, keys: bool) -> usize {
    match split_row(item).filter(|_| keys) {
        Some((label, keys)) => label.width() + 2 + keys.width() + 3,
        None => item.width(),
    }
}

/// A row's keys, as a keycap at the right end of a row `width` wide, after `used` columns.
fn keycap_spans(keys: &str, used: usize, width: usize) -> [Span<'static>; 3] {
    let cap = format!(" {keys} ");
    let gap = width.saturating_sub(used + cap.width() + 1).max(2);
    let style = Style::new().fg(Color::White).bg(Color::DarkGray);
    [
        Span::raw(" ".repeat(gap)),
        Span::styled(cap, style),
        Span::raw(" "),
    ]
}

/// A popover row's words, with those that start with ▲ or + in green, and ▼ or - in red.
fn item_spans(item: &str) -> Vec<Span<'static>> {
    (item.split_inclusive(' '))
        .map(|word| {
            let number = word.chars().nth(1).is_some_and(|c| c.is_ascii_digit());
            match word.chars().next() {
                Some('▲') => Span::styled(word.to_owned(), Style::new().fg(theme::RISE)),
                Some('+') if number => Span::styled(word.to_owned(), Style::new().fg(theme::RISE)),
                Some('▼') => Span::styled(word.to_owned(), Style::new().fg(theme::FALL)),
                Some('-') if number => Span::styled(word.to_owned(), Style::new().fg(theme::FALL)),
                _ => Span::raw(word.to_owned()),
            }
        })
        .collect()
}

/// The frame of every popup and popover: the accent border, a bold title and a solid
/// background, so it stands out from the panes behind it even in a see-through terminal.
pub(crate) fn popup_block(title: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme::accent()))
        .style(Style::new().bg(Color::Black))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().add_modifier(Modifier::BOLD),
        ))
}

/// The Project popover's shell, by the button at `anchor`, with the folder it is in, `cwd`, on a
/// button on its bottom border, as `shown`. Returns where it is and where that button is.
pub fn draw_shell(
    frame: &mut Frame,
    term: &mut Term,
    shown: &str,
    anchor: Option<Rect>,
) -> (Rect, TabHits) {
    let screen = frame.area();
    let (width, height) = (
        SHELL_WIDTH.min(screen.width),
        SHELL_HEIGHT.min(screen.height),
    );
    let area = match anchor {
        Some(anchor) => beside(anchor, width, height, screen),
        None => Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 3,
            width,
            height,
        ),
    };
    let block = popup_block("Shell: cd anywhere, then Ctrl+O opens it as the project · Esc closes");
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return (area, TabHits::default());
    }
    term.draw(frame, inner, true, false);
    // A folder too long for the border keeps its end, the part `cd` changed.
    let room = usize::from(area.width).saturating_sub(4 + " Open  ^O ".width());
    let mut shown = shown.to_owned();
    if shown.width() > room {
        while !shown.is_empty() && shown.width() + 1 > room {
            shown.remove(0);
        }
        shown.insert(0, '…');
    }
    let label = format!(" Open {shown} ^O ");
    let width = (label.width() as u16).min(area.width.saturating_sub(4));
    let button = Rect::new(area.x + 2, area.bottom() - 1, width, 1);
    frame.render_widget(Paragraph::new(label).style(button_style()), button);
    (area, TabHits(vec![(0, button)]))
}

/// Draws the popup, by the button at `anchor` that opened it, or else in the middle of the
/// screen, with a popover's `tabs` or `tiles`. Returns where it is and, for a list, where each
/// row is, and where each tab is.
pub fn draw_modal(
    frame: &mut Frame,
    modal: &Modal,
    anchor: Option<Rect>,
    is_set: &dyn Fn(usize, &str) -> Option<bool>,
    tabs: Option<(&[String], usize)>,
    tiles: Option<&[Tile]>,
) -> (Rect, TabHits, TabHits) {
    match modal {
        Modal::Pick {
            then: Then::Popover(_),
            ..
        } => return draw_popover(frame, modal, is_set, tabs, tiles),
        // Drawn by `draw_shell`, which changes its size.
        Modal::Shell { .. } => return (Rect::default(), TabHits::default(), TabHits::default()),
        Modal::Form(form) => {
            let (area, rows) = crate::form::draw(frame, form);
            return (area, rows, TabHits::default());
        }
        _ => {}
    }
    let screen = frame.area();
    // Fade what's behind, so the eye goes to the popup. Popovers stay by their button and don't.
    if anchor.is_none() {
        frame
            .buffer_mut()
            .set_style(screen, Style::new().add_modifier(Modifier::DIM));
    }
    let (title, list_rows) = match modal {
        Modal::Input { title, .. } | Modal::Confirm { title, .. } => (title, 0),
        Modal::Pick { title, shown, .. } => (title, shown.len().clamp(1, 14) as u16 + 1),
        Modal::Shell { .. } | Modal::Form(_) => unreachable!("returned above"),
    };
    // F1's list draws its commands' keys as keycaps.
    let keycaps = matches!(
        modal,
        Modal::Pick {
            then: Then::Command,
            ..
        }
    );
    // Only rows that can be visible, because a list may hold thousands of items.
    let wanted = match modal {
        Modal::Pick { items, shown, .. } => shown
            .iter()
            .take(100)
            .map(|&index| row_width(&items[index], keycaps).min(200) as u16 + 4)
            .max()
            .unwrap_or(0),
        _ => 0,
    };
    let width = (title.width() as u16 + 6)
        .max(wanted)
        .clamp(44, 96)
        .min(screen.width);
    let height = (3 + list_rows).min(screen.height);
    let area = match anchor {
        Some(anchor) => beside(anchor, width, height, screen),
        None => Rect {
            x: screen.x + (screen.width - width) / 2,
            y: screen.y + (screen.height - height) / 3,
            width,
            height,
        },
    };
    // The keys it takes, on the bottom border. A question and a wait say theirs inside.
    let keys: &[(&str, &str)] = match modal {
        Modal::Input { .. } => &[("Enter", "ok"), ("Esc", "cancel")],
        Modal::Pick { .. } => &[("↑↓", "move"), ("Enter", "choose"), ("Esc", "close")],
        _ => &[],
    };
    let mut hints = vec![Span::raw(" ")];
    for (key, what) in keys {
        let style = Style::new()
            .fg(theme::accent())
            .add_modifier(Modifier::BOLD);
        hints.push(Span::styled(*key, style));
        hints.push(Span::raw(format!(" {what}  ")));
    }
    let block = popup_block(title).title_bottom(Line::from(hints).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let mut hits = Vec::new();
    if inner.is_empty() {
        return (area, TabHits(hits), TabHits::default()); // Too small to show anything inside the border.
    }
    match modal {
        Modal::Shell { .. } | Modal::Form(_) => {}
        Modal::Confirm { .. } => {
            frame.render_widget(Paragraph::new("y yes    n no"), inner);
        }
        Modal::Input { input, .. } => input.draw(frame, inner),
        Modal::Pick {
            items,
            filter,
            shown,
            selected,
            ..
        } => {
            let rows = inner.height.saturating_sub(1) as usize;
            let top = (*selected + 1).saturating_sub(rows);
            let mut lines = vec![Line::from(vec![
                Span::styled("filter: ", Style::new().add_modifier(Modifier::DIM)),
                Span::raw(filter.clone()),
            ])];
            if shown.is_empty() {
                lines.push(Line::from(Span::styled(
                    "(no matches)",
                    Style::new().add_modifier(Modifier::DIM),
                )));
            }
            for (row, &index) in shown.iter().enumerate().skip(top).take(rows) {
                let style = if row == *selected {
                    Style::new().fg(Color::Black).bg(theme::accent())
                } else {
                    Style::new()
                };
                let y = inner.y + (row - top) as u16 + 1;
                hits.push((
                    row,
                    Rect {
                        y,
                        height: 1,
                        ..inner
                    },
                ));
                let item = &items[index];
                let line = match split_row(item).filter(|_| keycaps) {
                    Some((label, keys)) => {
                        let mut spans = vec![Span::raw(label.to_owned())];
                        spans.extend(keycap_spans(keys, label.width(), inner.width as usize));
                        Line::from(spans)
                    }
                    None => Line::raw(item.clone()),
                };
                lines.push(line.style(style));
            }
            frame.render_widget(Paragraph::new(lines), inner);
            frame.set_cursor_position((inner.x + 8 + filter.width() as u16, inner.y));
        }
    }
    (area, TabHits(hits), TabHits::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut LineInput, code: KeyCode) -> bool {
        input.edit_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn typing_replaces_a_selected_value_and_edits_by_character() {
        let mut input = LineInput::selected("sma_cross");
        assert!(press(&mut input, KeyCode::Char('b')));
        assert_eq!(input.text(), "b");
        input.insert("uy_hold é");
        assert!(press(&mut input, KeyCode::Backspace));
        assert_eq!(input.text(), "buy_hold ");
        press(&mut input, KeyCode::Home);
        press(&mut input, KeyCode::Right);
        assert!(press(&mut input, KeyCode::Delete));
        assert_eq!(input.text(), "by_hold ");
        assert!(!press(&mut input, KeyCode::Left), "moving changes nothing");
        input.insert("x\ny");
        assert_eq!(input.text(), "x yby_hold ", "a line break becomes a space");

        let mut input = LineInput::selected("SPY");
        press(&mut input, KeyCode::End);
        press(&mut input, KeyCode::Char('!'));
        assert_eq!(input.text(), "SPY!", "an arrow keeps the value");
    }

    #[test]
    fn ranks_by_letters_in_order() {
        let items = ["Theme: Netrunner", "Theme: Ghost Ops", "Accent: Cyan"].map(String::from);
        assert_eq!(rank(&items, "ghost"), [1]);
        assert_eq!(rank(&items, ""), [0, 1, 2]);
        assert!(rank(&items, "zzz").is_empty());
    }
}
