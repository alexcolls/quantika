//! The form for a backtest or a live run: a field for each part of its command line. It builds
//! the words `quantika-cli backtest` and `live` take and checks them with the same parser, so a
//! mistake shows under the field it's in, and the form stays open.

use crossterm::event::{KeyCode, KeyEvent};
use quantika_core::Interval;
use quantika_data::Catalog;
use quantika_run::project::Info;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::commands;
use crate::modal::{LineInput, popup_block};
use crate::theme::{self, FALL, MUTED};
use crate::ui::TabHits;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Backtest,
    Live,
}

/// What a field gives the command line.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    /// The first word.
    Strategy,
    /// The option, then the field's text.
    Option(&'static str),
    /// The option, when the field says yes.
    Switch(&'static str),
    /// `name=value`, unless it's the default.
    Param(&'static str, f64),
    /// A live run's `--paper` or `--mainnet`, or neither, for the venue's test account: a
    /// testnet, or a paper or practice account.
    Mode,
    /// Any other words, as typed.
    Rest,
}

const YES_NO: [&str; 2] = ["no", "yes"];

struct Field {
    label: &'static str,
    part: Part,
    input: LineInput,
    /// What a choice can be, which ←/→ go through. Empty for text.
    choices: Vec<&'static str>,
    /// Shown while it's empty: an example, or what empty means.
    hint: &'static str,
    /// Folded under More options.
    more: bool,
}

impl Field {
    fn text(label: &'static str, part: Part, hint: &'static str) -> Field {
        Field {
            label,
            part,
            input: LineInput::new(""),
            choices: Vec::new(),
            hint,
            more: false,
        }
    }

    fn choice(label: &'static str, part: Part, choices: Vec<&'static str>) -> Field {
        Field {
            input: LineInput::new(choices[0]),
            choices,
            ..Field::text(label, part, "")
        }
    }

    fn more(self) -> Field {
        Field { more: true, ..self }
    }

    fn value(&self) -> &str {
        self.input.text().trim()
    }

    fn set(&mut self, text: &str) {
        self.input = LineInput::new(text);
    }

    /// What names this field in the parser's errors.
    fn named_by(&self) -> Option<String> {
        match self.part {
            Part::Option(flag) | Part::Switch(flag) => Some(flag.to_owned()),
            Part::Param(name, _) => Some(format!("{name}=")),
            Part::Strategy | Part::Mode | Part::Rest => None,
        }
    }
}

/// A row of the form: a field, or the one that folds and unfolds the rest.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Field(usize),
    More,
}

/// What a key did to the form.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    None,
    Cancel,
    Submit,
}

pub struct Form {
    pub kind: Kind,
    /// The strategies to choose from.
    strategies: Vec<Info>,
    fields: Vec<Field>,
    /// The row with the focus, an index into `rows()`.
    focus: usize,
    more: bool,
    /// The parser's error, and the field it names, if it names one.
    error: Option<(Option<usize>, String)>,
}

impl Form {
    /// The form for `kind`, filled in from `spec`, the words after `backtest` or `live`, to
    /// choose from `strategies`, of which there is at least one. What it has no field for goes in
    /// Other.
    pub fn new(kind: Kind, spec: &str, strategies: Vec<Info>) -> Form {
        let words: Vec<&str> = spec.split_whitespace().collect();
        let strategy = (strategies.iter().copied())
            .find(|info| words.first() == Some(&info.name))
            .unwrap_or(strategies[0]);
        let mut interval = Field::choice(
            "Interval",
            Part::Option("--interval"),
            Interval::ALL.iter().map(|i| i.name()).collect(),
        );
        interval.set(match kind {
            Kind::Backtest => "1d",
            Kind::Live => "1m",
        });
        let mut fields = vec![
            Field::choice(
                "Strategy",
                Part::Strategy,
                strategies.iter().map(|info| info.name).collect(),
            ),
            Field::text(
                "Symbols",
                Part::Option("--symbols"),
                "SPY,QQQ or binance:BTCUSDT",
            ),
            interval,
        ];
        if kind == Kind::Live {
            let modes = vec!["Test account", "Simulator", "Mainnet"];
            fields.push(Field::choice("Mode", Part::Mode, modes));
        }
        fields.push(Field::text("From", Part::Option("--from"), "YYYY-MM-DD"));
        if kind == Kind::Backtest {
            fields.push(Field::text(
                "To",
                Part::Option("--to"),
                "YYYY-MM-DD, or the last bar",
            ));
        }
        fields.extend([
            Field::text("Cash", Part::Option("--cash"), "100000").more(),
            Field::text("Fees, bps", Part::Option("--fee-bps"), "0").more(),
            Field::text("Slippage, ticks", Part::Option("--slippage"), "0").more(),
            Field::text("Leverage", Part::Option("--leverage"), "1").more(),
            Field::choice("Short", Part::Switch("--short"), YES_NO.to_vec()).more(),
            Field::choice("Fractional", Part::Switch("--fractional"), YES_NO.to_vec()).more(),
            Field::text("Budget", Part::Option("--budget"), "all of the equity").more(),
            Field::text("Max drawdown", Part::Option("--max-drawdown"), "none").more(),
        ]);
        if kind == Kind::Backtest {
            fields.extend([
                Field::choice("Ticks", Part::Switch("--ticks"), YES_NO.to_vec()).more(),
                Field::text("Latency, ms", Part::Option("--latency-ms"), "0").more(),
            ]);
        }
        fields.push(Field::text("Other", Part::Rest, "--base USD --fee-unit 0.01 …").more());
        let mut form = Form {
            kind,
            strategies,
            fields,
            focus: 0,
            more: false,
            error: None,
        };
        form.pick_strategy(strategy);
        form.fill(words.get(1..).unwrap_or_default());
        // Something under More options was given: show them.
        form.more = (form.fields.iter()).any(|f| f.more && !matches!(f.value(), "" | "no"));
        form
    }

    /// Takes `strategies` in place of those it had, once the project's are built and their
    /// parameters known. What was filled in stays.
    pub fn learn(&mut self, strategies: Vec<Info>) {
        if strategies == self.strategies {
            return;
        }
        let part = |form: &Form| match form.rows().get(form.focus) {
            Some(Row::Field(at)) => Some(form.fields[*at].part),
            _ => None,
        };
        let mut form = Form::new(self.kind, &self.words().join(" "), strategies);
        form.more |= self.more;
        let on = part(self);
        let rows = form.rows();
        form.focus = (rows.iter())
            .position(|row| match row {
                Row::Field(at) => Some(form.fields[*at].part) == on,
                Row::More => on.is_none(),
            })
            .unwrap_or(0);
        *self = form;
    }

    fn strategy(&self, name: &str) -> Option<Info> {
        self.strategies.iter().copied().find(|i| i.name == name)
    }

    /// Puts `words` in their fields, and the rest in Other.
    fn fill(&mut self, words: &[&str]) {
        let mut rest = Vec::new();
        let mut words = words.iter().copied().peekable();
        while let Some(word) = words.next() {
            let at = self.fields.iter().position(|field| match field.part {
                Part::Option(flag) | Part::Switch(flag) => flag == word,
                Part::Param(name, _) => word.split_once('=').is_some_and(|(n, _)| n == name),
                _ => false,
            });
            match at.map(|at| (at, self.fields[at].part)) {
                Some((at, Part::Option(_))) => {
                    let value = words.next().unwrap_or_default();
                    let field = &mut self.fields[at];
                    // A choice keeps one it knows.
                    if field.choices.is_empty() || field.choices.contains(&value) {
                        field.set(value);
                    }
                }
                Some((at, Part::Switch(_))) => self.fields[at].set("yes"),
                Some((at, _)) => self.fields[at].set(word.split_once('=').unwrap_or_default().1),
                None if word == "--paper" => self.set(Part::Mode, "Simulator"),
                None if word == "--mainnet" => self.set(Part::Mode, "Mainnet"),
                None => {
                    rest.push(word);
                    // An option the form has no field for, and its value.
                    if word.starts_with("--")
                        && let Some(value) = words.next_if(|next| !next.starts_with("--"))
                    {
                        rest.push(value);
                    }
                }
            }
        }
        self.set(Part::Rest, &rest.join(" "));
    }

    fn set(&mut self, part: Part, text: &str) {
        if let Some(field) = self.fields.iter_mut().find(|field| field.part == part) {
            field.set(text);
        }
    }

    /// Picks `strategy`, with a field for each of its parameters, at its default.
    fn pick_strategy(&mut self, strategy: Info) {
        self.set(Part::Strategy, strategy.name);
        self.fields
            .retain(|field| !matches!(field.part, Part::Param(..)));
        let at = (self.fields.iter().position(|field| field.more)).unwrap_or(self.fields.len());
        let params = strategy.params.iter().map(|&(name, default)| {
            let mut field = Field::text(name, Part::Param(name, default), "");
            field.set(&default.to_string());
            field
        });
        self.fields.splice(at..at, params);
    }

    /// The rows shown: the fields, the More row, and the fields under it when unfolded.
    fn rows(&self) -> Vec<Row> {
        let shown = |more: bool| {
            (self.fields.iter().enumerate())
                .filter(move |(_, field)| field.more == more)
                .map(|(at, _)| Row::Field(at))
        };
        let mut rows: Vec<Row> = shown(false).collect();
        rows.push(Row::More);
        if self.more {
            rows.extend(shown(true));
        }
        rows
    }

    /// The command line's words, from the strategy on.
    pub fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        for field in &self.fields {
            let value = field.value();
            match field.part {
                Part::Strategy => words.push(value.to_owned()),
                Part::Option(flag) if !value.is_empty() => {
                    words.extend([flag.to_owned(), value.replace(' ', "")])
                }
                Part::Switch(flag) if value == "yes" => words.push(flag.to_owned()),
                Part::Param(name, default) if !value.is_empty() && value.parse() != Ok(default) => {
                    words.push(format!("{name}={value}"))
                }
                Part::Mode if value == "Simulator" => words.push("--paper".to_owned()),
                Part::Mode if value == "Mainnet" => words.push("--mainnet".to_owned()),
                Part::Rest => words.extend(value.split_whitespace().map(str::to_owned)),
                _ => {}
            }
        }
        words
    }

    /// The words, if the parser takes them and, for a backtest, the catalog has the symbols'
    /// bars. Otherwise the error goes under the field it names, which gets the focus.
    pub fn check(&mut self, catalog: &Catalog) -> Option<Vec<String>> {
        let words = self.words();
        let checked = match self.kind {
            Kind::Backtest => commands::parse_spec(&words)
                .and_then(|spec| {
                    commands::instruments(catalog, &spec.symbols, spec.interval).map_err(|err| {
                        // The command to fetch them is for the command line: here it's Data's n.
                        let (missing, _) = err.split_once(": quantika-cli").unwrap_or((&err, ""));
                        format!("{missing}: fetch them in Data (n)")
                    })
                })
                .map(drop),
            Kind::Live => commands::live_spec(&words).map(drop),
        };
        let Err(err) = checked else {
            return Some(words);
        };
        let named = match err.contains(" bars of ") {
            true => (self.fields.iter()).position(|f| f.part == Part::Option("--symbols")),
            false => (self.fields.iter())
                .position(|f| f.named_by().is_some_and(|name| err.contains(&name))),
        };
        if let Some(at) = named {
            self.more |= self.fields[at].more;
            if let Some(row) = self.rows().iter().position(|row| *row == Row::Field(at)) {
                self.focus = row;
            }
        }
        self.error = Some((named, err));
        None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Outcome {
        let rows = self.rows();
        let row = rows[self.focus.min(rows.len() - 1)];
        match key.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter if row == Row::More => self.more = !self.more,
            KeyCode::Enter => return Outcome::Submit,
            KeyCode::Tab | KeyCode::Down => self.focus = (self.focus + 1) % rows.len(),
            KeyCode::BackTab | KeyCode::Up => {
                self.focus = (self.focus + rows.len() - 1) % rows.len()
            }
            _ => {
                let Row::Field(at) = row else {
                    return Outcome::None;
                };
                let field = &mut self.fields[at];
                if field.choices.is_empty() {
                    field.input.edit_key(key);
                    return Outcome::None;
                }
                let step = match key.code {
                    KeyCode::Left => field.choices.len() - 1,
                    KeyCode::Right | KeyCode::Char(' ') => 1,
                    _ => return Outcome::None,
                };
                let now = (field.choices.iter()).position(|c| *c == field.value());
                let next = field.choices[(now.unwrap_or(0) + step) % field.choices.len()];
                field.set(next);
                if field.part == Part::Strategy
                    && let Some(strategy) = self.strategy(next)
                {
                    self.pick_strategy(strategy);
                }
            }
        }
        Outcome::None
    }

    /// Pasted text, into the field with the focus if it takes text.
    pub fn paste(&mut self, text: &str) {
        if let Some(Row::Field(at)) = self.rows().get(self.focus).copied()
            && self.fields[at].choices.is_empty()
        {
            self.fields[at].input.insert(text);
        }
    }

    /// A click on row `row`, as `draw` returns them: the focus goes there, and More options
    /// fold or unfold.
    pub fn click(&mut self, row: usize) {
        if self.rows().get(row) == Some(&Row::More) {
            self.more = !self.more;
        }
        self.focus = row;
    }
}

/// How wide the labels are.
const LABEL: u16 = 19;

/// Draws `form` in the middle of the screen. Returns where it is and where each row is.
pub fn draw(frame: &mut Frame, form: &Form) -> (Rect, TabHits) {
    let screen = frame.area();
    let rows = form.rows();
    // The strategy's line about it, and the error's line, or its blank line and line.
    let extra = 1 + 2 * u16::from(form.error.is_some());
    let height = (rows.len() as u16 + 2 + extra).min(screen.height);
    let width = 90.min(screen.width);
    let area = Rect {
        x: screen.x + (screen.width - width) / 2,
        y: screen.y + (screen.height - height) / 3,
        width,
        height,
    };
    frame
        .buffer_mut()
        .set_style(screen, Style::new().add_modifier(Modifier::DIM));
    let (title, action) = match form.kind {
        Kind::Backtest => ("New backtest", "run"),
        Kind::Live => ("Live run", "start"),
    };
    let accent = Style::new()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);
    let mut hints = vec![Span::raw(" ")];
    for (key, what) in [
        ("Tab", "next"),
        ("←→", "choose"),
        ("Enter", action),
        ("Esc", "cancel"),
    ] {
        hints.push(Span::styled(key, accent));
        hints.push(Span::raw(format!(" {what}  ")));
    }
    let block = popup_block(title).title_bottom(Line::from(hints).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let muted = Style::new().fg(MUTED);
    let failed = Style::new().fg(FALL);
    let mut hits = Vec::new();
    let mut y = inner.y;
    for (index, row) in rows.iter().enumerate() {
        if y >= inner.bottom() {
            break;
        }
        let line = Rect::new(inner.x, y, inner.width, 1);
        hits.push((index, line));
        let focused = index == form.focus;
        let marker = if focused { "› " } else { "  " };
        let style = if focused { accent } else { muted };
        let Row::Field(at) = *row else {
            let fold = if form.more {
                "▾ Fewer options"
            } else {
                "▸ More options"
            };
            frame.render_widget(Paragraph::new(format!("{marker}{fold}")).style(style), line);
            y += 1;
            continue;
        };
        let field = &form.fields[at];
        let label = Paragraph::new(format!("{marker}{}", field.label)).style(style);
        frame.render_widget(
            label,
            Rect {
                width: LABEL,
                ..line
            },
        );
        let value = Rect {
            x: line.x + LABEL,
            width: line.width.saturating_sub(LABEL),
            ..line
        };
        if !field.choices.is_empty() {
            let text = match focused {
                true => format!("‹ {} ›", field.value()),
                false => field.value().to_owned(),
            };
            frame.render_widget(Paragraph::new(text), value);
        } else if focused {
            field.input.draw(frame, value);
        } else if field.value().is_empty() {
            frame.render_widget(Paragraph::new(field.hint).style(muted), value);
        } else {
            frame.render_widget(Paragraph::new(field.input.text()), value);
        }
        let mut under = |text: String, style: Style| {
            if y + 1 < inner.bottom() {
                y += 1;
                frame.render_widget(Paragraph::new(text).style(style), Rect { y, ..value });
            }
        };
        if field.part == Part::Strategy {
            let about = form.strategy(field.value()).map_or("", |info| info.about);
            under(about.to_owned(), muted);
        }
        if let Some((Some(named), err)) = &form.error
            && *named == at
        {
            under(format!("✗ {err}"), failed);
        }
        y += 1;
    }
    if let Some((None, err)) = &form.error
        && y + 1 < inner.bottom()
    {
        let text = Paragraph::new(format!("✗ {err}")).style(failed);
        frame.render_widget(text, Rect::new(inner.x + 2, y + 1, inner.width - 2, 1));
    }
    (area, TabHits(hits))
}

#[cfg(test)]
#[path = "../tests/unit/form.rs"]
mod tests;
