//! OANDA from the command line and the TUI: `quantika-cli oanda`, which reaches every v20
//! endpoint, and the Monitor's account tab, which lists the account's positions, trades and
//! pending orders, and closes or cancels them.

use std::io::{BufRead, BufReader, Read};
use std::time::{Duration, Instant};

use crossterm::event::KeyCode;
use quantika_data::oanda::{self, Client, ENDPOINTS, Env, number};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};
use serde_json::{Value, json};

use crate::theme::{self, FALL, MUTED, RISE};
use crate::ui;

pub const USAGE: &str = "oanda [--live] NAME [ARG…] [key=value…] [--body JSON|-] [--unix]
         Calls OANDA's v20 endpoint NAME on the practice account, or the live one, and prints
         its JSON; streams print a line a message until Ctrl+C. ARGs fill the path's {…}, like
         an order's id; key=value goes in the query; --body - reads it from stdin. Times are
         RFC 3339 unless --unix. With no NAME it lists the endpoints.";

/// Runs `quantika-cli oanda` with `args`.
pub fn command(args: &[String]) -> Result<(), String> {
    let (mut env, mut unix, mut body) = (Env::Practice, false, None);
    let (mut name, mut parts, mut query) = (None, Vec::new(), Vec::new());
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--live" => env = Env::Live,
            "--unix" => unix = true,
            "--body" => body = Some(words.next().ok_or("--body what?")?.clone()),
            flag if flag.starts_with("--") => return Err(format!("oanda has no option {flag}")),
            word if name.is_none() => name = Some(word),
            word => match word.split_once('=') {
                Some((key, value)) => query.push((key, value.to_owned())),
                None => parts.push(word),
            },
        }
    }
    let Some(name) = name else {
        print!("{}", endpoints());
        return Ok(());
    };
    let &(_, method, path, _) = oanda::endpoint(name)
        .ok_or_else(|| format!("no endpoint {name}: quantika-cli oanda lists them"))?;
    let body = match body.as_deref() {
        Some("-") => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|err| format!("stdin: {err}"))?;
            Some(text)
        }
        _ => body,
    };
    // `accounts` and the books need no account, so a token that reaches several still works.
    let client = match path.contains("{account}") {
        true => Client::of(env)?,
        false => Client::bare(env)?,
    };
    let path = client.path(path, &parts)?;
    if path.ends_with("/stream") {
        return stream(&client, &path, &query, unix);
    }
    let answer = client.request(method, &path, &query, body.as_deref(), unix)?;
    let pretty = serde_json::to_string_pretty(&answer).map_err(|err| err.to_string())?;
    println!("{pretty}");
    Ok(())
}

/// The endpoints, a line each.
fn endpoints() -> String {
    let mut out = String::from("OANDA's v20 endpoints, as quantika-cli oanda NAME calls them:\n");
    for (name, method, path, about) in ENDPOINTS {
        let path = match path.strip_prefix("/v3/accounts/{account}") {
            Some("") => "/",
            Some(path) => path,
            None => path,
        };
        out += &format!("  {name:<20}{method:<6}{path:<44}{about}\n");
    }
    out += &format!(
        "Paths start /v3/accounts/{{account}} unless they say otherwise. The practice account's \
         token is in {}, the live one's in {} (--live).\n",
        Env::Practice.token_var(),
        Env::Live.token_var()
    );
    out
}

/// Prints a stream's lines as they come, until it ends or Ctrl+C.
fn stream(client: &Client, path: &str, query: &[(&str, String)], unix: bool) -> Result<(), String> {
    let mut child = client.stream(path, query, unix)?;
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            println!("{line}");
        }
    }
    let mut said = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut said);
    }
    let _ = child.wait();
    match said.trim() {
        "" => Ok(()),
        said => Err(format!("OANDA: {said}")),
    }
}

// --- The account tab ---

/// What `x` does to a row of the account tab.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// Closes an instrument's position: its long side, its short side, or both.
    ClosePosition(String, bool, bool),
    CloseTrade(String),
    CancelOrder(String),
}

impl Act {
    /// What it does, to ask before it does it.
    pub fn describe(&self) -> String {
        match self {
            Act::ClosePosition(instrument, ..) => format!("Close the {instrument} position"),
            Act::CloseTrade(id) => format!("Close trade #{id}"),
            Act::CancelOrder(id) => format!("Cancel order #{id}"),
        }
    }
}

/// `env`'s account in full: its balance, positions, trades and pending orders.
pub fn fetch(env: Env) -> Result<Value, String> {
    let client = Client::of(env)?;
    client.call(
        "GET",
        &client.path("/v3/accounts/{account}", &[])?,
        &[],
        None,
    )
}

/// Does `act` on `env`'s account. Returns what to tell.
pub fn act(env: Env, act: &Act) -> Result<String, String> {
    let client = Client::of(env)?;
    let (path, body) = match act {
        Act::ClosePosition(instrument, long, short) => {
            let mut body = json!({});
            if *long {
                body["longUnits"] = "ALL".into();
            }
            if *short {
                body["shortUnits"] = "ALL".into();
            }
            let path = "/v3/accounts/{account}/positions/{instrument}/close";
            (client.path(path, &[instrument])?, Some(body.to_string()))
        }
        Act::CloseTrade(id) => {
            let path = "/v3/accounts/{account}/trades/{trade}/close";
            (client.path(path, &[id])?, None)
        }
        Act::CancelOrder(id) => {
            let path = "/v3/accounts/{account}/orders/{order}/cancel";
            (client.path(path, &[id])?, None)
        }
    };
    client.call("PUT", &path, &[], body.as_deref())?;
    Ok(format!("{}: done on OANDA {}", act.describe(), env.name()))
}

/// How often the shown account is read again.
const REFRESH: Duration = Duration::from_secs(3);

/// One row of the account tab: what it is, its cells, and what `x` does to it.
#[derive(Debug, PartialEq)]
struct Item {
    cells: [String; 5],
    /// Unrealized profit, to color it.
    pl: f64,
    act: Act,
}

/// The account tab of one environment.
#[derive(Default)]
pub struct View {
    /// The account's id and figures, a line.
    head: String,
    items: Vec<Item>,
    error: Option<String>,
    table: TableState,
    /// When the account was read last, and whether a read is on its way.
    at: Option<Instant>,
    pending: bool,
}

/// A decimal string as text, `-` when missing.
fn text(value: &Value) -> String {
    value.as_str().map_or_else(|| "-".into(), str::to_owned)
}

impl View {
    /// Whether it is time to read the account again; marks the read as on its way if so.
    pub fn due(&mut self) -> bool {
        let due = !self.pending && self.at.is_none_or(|at| at.elapsed() >= REFRESH);
        self.pending |= due;
        due
    }

    /// Takes the account as `fetch` read it.
    pub fn set(&mut self, read: Result<Value, String>) {
        (self.pending, self.at) = (false, Some(Instant::now()));
        match read {
            Ok(answer) => {
                self.error = None;
                (self.head, self.items) = rows(&answer["account"]);
                let at = self.table.selected().unwrap_or(0);
                self.table
                    .select(Some(at.min(self.items.len().saturating_sub(1))));
            }
            Err(err) => self.error = Some(err),
        }
    }

    /// The selected row's action for `x`, and `r` reads the account again.
    pub fn on_key(&mut self, code: KeyCode) -> Option<Act> {
        let last = self.items.len().saturating_sub(1);
        let at = self.table.selected().unwrap_or(0);
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.table.select(Some(at.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') => self.table.select(Some((at + 1).min(last))),
            KeyCode::Char('r') => self.at = None,
            KeyCode::Char('x') | KeyCode::Delete => {
                return self.items.get(at).map(|item| item.act.clone());
            }
            _ => {}
        }
        None
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, env: Env) {
        let keys = Line::styled(
            " ↑↓ select · x close/cancel · r refresh ",
            Style::new().fg(MUTED),
        );
        let title = match env {
            Env::Practice => Span::raw(" OANDA practice "),
            Env::Live => Span::styled(" OANDA LIVE ", Style::new().fg(FALL)),
        };
        let block = ui::block("").title(title).title_bottom(keys);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [head, body] =
            Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).areas(inner);
        let head_text = match (&self.error, self.at) {
            (Some(err), _) => Line::styled(err.as_str(), Style::new().fg(FALL)),
            (None, None) => Line::styled("Reading the account…", Style::new().fg(MUTED)),
            (None, Some(_)) => Line::raw(self.head.as_str()),
        };
        frame.render_widget(Paragraph::new(head_text).wrap(Wrap { trim: true }), head);
        if self.items.is_empty() {
            if self.at.is_some() && self.error.is_none() {
                let hint = "No positions, trades or pending orders. quantika-cli oanda \
                            create-order --body '{\"order\":{…}}' in the Terminal places one.";
                let hint = Paragraph::new(hint).wrap(Wrap { trim: true });
                frame.render_widget(hint.style(Style::new().fg(MUTED)), body);
            }
            return;
        }
        let rows = self.items.iter().map(|item| {
            let pl = match item.pl {
                pl if pl > 0.0 => Style::new().fg(RISE),
                pl if pl < 0.0 => Style::new().fg(FALL),
                _ => Style::new().fg(MUTED),
            };
            let [kind, what, units, price, profit] = item.cells.clone();
            Row::new([
                Cell::from(Span::styled(kind, Style::new().fg(MUTED))),
                Cell::from(what),
                Cell::from(Line::from(units).right_aligned()),
                Cell::from(Line::from(price).right_aligned()),
                Cell::from(Line::styled(profit, pl).right_aligned()),
            ])
        });
        let header = ["", "what", "units", "price", "P&L"]
            .map(|h| Cell::from(Line::from(h).right_aligned()));
        let widths = [
            Constraint::Length(5),
            Constraint::Min(12),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(10),
        ];
        let highlight = Style::new()
            .fg(ratatui::style::Color::Black)
            .bg(theme::accent())
            .add_modifier(Modifier::BOLD);
        let table = Table::new(rows, widths)
            .header(Row::new(header).style(Style::new().fg(MUTED)))
            .row_highlight_style(highlight);
        frame.render_stateful_widget(table, body, &mut self.table);
    }
}

/// The account's figures, a line, and its open positions, trades and pending orders as rows.
fn rows(account: &Value) -> (String, Vec<Item>) {
    let head = format!(
        "{} {}  balance {}  NAV {}  P&L {}  margin {} used, {} free",
        text(&account["id"]),
        text(&account["currency"]),
        text(&account["balance"]),
        text(&account["NAV"]),
        text(&account["unrealizedPL"]),
        text(&account["marginUsed"]),
        text(&account["marginAvailable"]),
    );
    let list = |field: &str| account[field].as_array().cloned().unwrap_or_default();
    let mut items = Vec::new();
    for position in list("positions") {
        let units = |side: &str| number(&position[side]["units"]).unwrap_or(0.0);
        let (long, short) = (units("long"), units("short"));
        if long == 0.0 && short == 0.0 {
            continue;
        }
        let side = if long != 0.0 { "long" } else { "short" };
        let instrument = text(&position["instrument"]);
        let units = match (long, short) {
            (long, 0.0) => format!("{long}"),
            (0.0, short) => format!("{short}"),
            (long, short) => format!("{long}/{short}"),
        };
        items.push(Item {
            cells: [
                "pos".into(),
                instrument.clone(),
                units,
                text(&position[side]["averagePrice"]),
                text(&position["unrealizedPL"]),
            ],
            pl: number(&position["unrealizedPL"]).unwrap_or(0.0),
            act: Act::ClosePosition(instrument, long != 0.0, short != 0.0),
        });
    }
    for trade in list("trades") {
        let id = text(&trade["id"]);
        items.push(Item {
            cells: [
                "trade".into(),
                format!("#{id} {}", text(&trade["instrument"])),
                text(&trade["currentUnits"]),
                text(&trade["price"]),
                text(&trade["unrealizedPL"]),
            ],
            pl: number(&trade["unrealizedPL"]).unwrap_or(0.0),
            act: Act::CloseTrade(id),
        });
    }
    for order in list("orders") {
        let id = text(&order["id"]);
        // A take profit or stop loss belongs to a trade, and has no instrument of its own.
        let on = match order["instrument"].as_str() {
            Some(instrument) => instrument.to_owned(),
            None => format!("trade #{}", text(&order["tradeID"])),
        };
        let kind = text(&order["type"]).to_lowercase().replace('_', " ");
        items.push(Item {
            cells: [
                "order".into(),
                format!("#{id} {kind} {on}"),
                order["units"].as_str().unwrap_or("").to_owned(),
                text(&order["price"]),
                String::new(),
            ],
            pl: 0.0,
            act: Act::CancelOrder(id),
        });
    }
    (head, items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_lists_what_can_be_closed_or_canceled() {
        let account = json!({"id": "101-004-1", "currency": "USD", "balance": "10000.0000",
            "NAV": "10012.3000", "unrealizedPL": "12.3000", "marginUsed": "33.4",
            "marginAvailable": "9978.9",
            "positions": [
                {"instrument": "EUR_USD", "unrealizedPL": "12.3",
                    "long": {"units": "1000", "averagePrice": "1.08500"},
                    "short": {"units": "0"}},
                {"instrument": "GBP_USD", "long": {"units": "0"}, "short": {"units": "0"}}],
            "trades": [{"id": "6397", "instrument": "EUR_USD", "currentUnits": "1000",
                "price": "1.08500", "unrealizedPL": "12.3"}],
            "orders": [
                {"id": "6400", "type": "LIMIT", "instrument": "GBP_USD", "units": "-500",
                    "price": "1.27000"},
                {"id": "6401", "type": "STOP_LOSS", "tradeID": "6397", "price": "1.07"}]});
        let (head, items) = rows(&account);
        assert!(head.starts_with("101-004-1 USD  balance 10000.0000  NAV 10012.3000"));
        let acts: Vec<&Act> = items.iter().map(|item| &item.act).collect();
        assert_eq!(
            acts,
            [
                &Act::ClosePosition("EUR_USD".into(), true, false),
                &Act::CloseTrade("6397".into()),
                &Act::CancelOrder("6400".into()),
                &Act::CancelOrder("6401".into()),
            ],
            "GBP_USD holds nothing"
        );
        assert_eq!(items[2].cells[1], "#6400 limit GBP_USD");
        assert_eq!(items[3].cells[1], "#6401 stop loss trade #6397");

        let mut view = View::default();
        assert!(view.due() && !view.due(), "one read at a time");
        view.set(Ok(json!({ "account": account })));
        view.on_key(KeyCode::Down);
        assert_eq!(
            view.on_key(KeyCode::Char('x')),
            Some(Act::CloseTrade("6397".into()))
        );
        view.set(Err("OANDA (401): Insufficient authorization".into()));
        assert_eq!(view.items.len(), 4, "an error keeps what was read");
    }

    #[test]
    fn every_endpoint_is_listed() {
        let listed = endpoints();
        for (name, ..) in ENDPOINTS {
            assert!(listed.contains(&format!("  {name} ")), "{name}");
        }
        assert!(command(&["nope".into()]).is_err());
    }
}
