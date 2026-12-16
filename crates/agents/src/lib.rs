//! A discretionary strategy: Claude decides. At each bar it is shown the account and each traded
//! instrument's recent bars, as they were then, and answers with the share of equity each should
//! be, which goes out as market orders through the run's risk limits.
//!
//! Answers are kept on disk under a hash of their request, so a backtest run again asks nothing
//! it asked before, costs nothing for it, and comes out the same.
//!
//! ponytail: one call a decision, with all it is shown in the prompt, so no tools yet: add
//! get_bars, and search_memory over Qdrant, when it needs more than its lookback. Calls block
//! the engine, which is fine for bars of a minute or more; a thread of its own for faster ones.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use quantika_core::time::{DAY, fmt_ts};
use quantika_core::{Bar, Instrument, InstrumentId, Ts};
use quantika_data::{default_home, note};
use quantika_engine::{Ctx, Report, Strategy};
use serde_json::{Value, json};
use sha3::{Digest, Sha3_256};

/// The model asked, unless `QUANTIKA_AGENT_MODEL` names another.
pub const MODEL: &str = "claude-opus-5-5";
/// 2026-07-01: Claude Opus 5.5 knows of nothing after June 2026.
const CUTOFF: Ts = 20_635 * DAY;
const URL: &str = "https://api.anthropic.com/v1/messages";

const SYSTEM: &str = "You decide the trades of an account that quantika, a trading engine, \
runs: in a backtest over history, or live. At each bar it shows you the account and the recent \
bars of each instrument it trades, as they were at that moment, and you answer with the share of \
the account's equity each instrument should be: 0.25 for a quarter of it long, 0 for none, -0.25 \
for a quarter short, which only some accounts allow. An instrument you leave out keeps what it \
holds. If your weights' absolute values add up to more than 1, they are scaled down to 1. Orders \
go out at market, and the account's risk limits may turn some down. Decide from what you are \
shown, as of that moment: if you recognise the market and its dates, don't use anything you know \
of what came after. Your note is shown to you at the next bar: keep in it, briefly, what you hold \
and why, and what would change your mind.";

/// How the agent did, for its run's report.
#[derive(Default)]
struct Outcome {
    /// Why it stopped deciding.
    failed: Option<String>,
    decisions: u64,
    /// Of them, those on data from before the model's training cutoff: it may know what came
    /// after.
    known: u64,
}

pub struct Agent {
    /// How many bars of each instrument it is shown.
    lookback: usize,
    /// New calls to Claude it may still make: answers it has kept are free.
    calls: u64,
    /// Whether the run is live, where a failed call is noted and tried again at the next bar.
    live: bool,
    model: String,
    effort: String,
    /// Where answers are kept.
    kept: PathBuf,
    ask: fn(&str) -> Result<String, String>,
    /// What it wrote for its next decision.
    note: String,
    /// The orders of its last decision that the risk limits turned down, and why.
    turned_down: Vec<String>,
    /// The close time of its last decision.
    last: Ts,
    outcome: Rc<RefCell<Outcome>>,
}

/// Runs `go` with an agent that is shown `lookback` bars of each instrument and makes no more
/// than `calls` new calls to Claude. In a backtest or a replay, whatever stops it deciding fails
/// the run, as a result it didn't decide would mislead.
pub fn run(
    lookback: f64,
    calls: f64,
    live: bool,
    go: impl FnOnce(Agent) -> Result<Report, String>,
) -> Result<Report, String> {
    finish(
        Agent::new(lookback, calls, live, default_home().join("agent"), ask),
        go,
    )
}

fn finish(
    agent: Agent,
    go: impl FnOnce(Agent) -> Result<Report, String>,
) -> Result<Report, String> {
    let (outcome, live) = (agent.outcome.clone(), agent.live);
    let mut report = go(agent)?;
    let outcome = outcome.take();
    if let Some(why) = outcome.failed.filter(|_| !live) {
        return Err(why);
    }
    let known = outcome.known as f64 / outcome.decisions.max(1) as f64;
    report.metrics.push(("known_to_model", known));
    Ok(report)
}

impl Agent {
    fn new(
        lookback: f64,
        calls: f64,
        live: bool,
        kept: PathBuf,
        ask: fn(&str) -> Result<String, String>,
    ) -> Agent {
        let var =
            |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
        Agent {
            lookback: lookback.max(1.0) as usize,
            calls: calls.max(0.0) as u64,
            live,
            model: var("QUANTIKA_AGENT_MODEL", MODEL),
            effort: var("QUANTIKA_AGENT_EFFORT", "medium"),
            kept,
            ask,
            note: String::new(),
            turned_down: Vec::new(),
            last: Ts::MIN,
            outcome: Rc::default(),
        }
    }

    /// The request for a decision now: the account, and each traded instrument's last bars, of
    /// which none is from after now.
    fn request(&self, ctx: &Ctx) -> String {
        let names: Vec<String> = (ctx.traded().iter())
            .map(|&id| label(ctx.instrument(id)))
            .collect();
        let mut prompt = format!(
            "Now: {} UTC. The bars are {}, stamped with their open time, oldest first.\n\
             Equity: {:.2}\n",
            fmt_ts(ctx.now()),
            ctx.interval().name(),
            ctx.equity()
        );
        if !self.note.is_empty() {
            let _ = writeln!(prompt, "Your note from last time: {}", self.note);
        }
        if !self.turned_down.is_empty() {
            let turned_down = self.turned_down.join("; ");
            let _ = writeln!(prompt, "Orders turned down last time: {turned_down}");
        }
        for (&id, name) in ctx.traded().iter().zip(&names) {
            let instrument = ctx.instrument(id);
            let held = ctx.position(id);
            let _ = write!(
                prompt,
                "\n{name}: {}, priced in {}. Held: {}",
                instrument.asset_class.name(),
                instrument.currency,
                held.to_f64()
            );
            if !held.is_zero() {
                let _ = write!(prompt, ", at an average of {}", ctx.entry(id).to_f64());
            }
            prompt += "\ntime,open,high,low,close,volume\n";
            let bars = ctx.bars(id);
            for bar in &bars[bars.len().saturating_sub(self.lookback)..] {
                let _ = writeln!(
                    prompt,
                    "{},{},{},{},{},{}",
                    fmt_ts(bar.ts),
                    bar.open.to_f64(),
                    bar.high.to_f64(),
                    bar.low.to_f64(),
                    bar.close.to_f64(),
                    bar.volume.to_f64()
                );
            }
        }
        let weight = json!({
            "type": "object",
            "properties": {
                "symbol": {"type": "string", "enum": names},
                "weight": {"type": "number"},
            },
            "required": ["symbol", "weight"],
            "additionalProperties": false,
        });
        let schema = json!({
            "type": "object",
            "properties": {
                "weights": {"type": "array", "items": weight},
                "note": {"type": "string"},
            },
            "required": ["weights", "note"],
            "additionalProperties": false,
        });
        let mut body = json!({
            "model": self.model,
            "max_tokens": 16000,
            "output_config": {
                "effort": self.effort,
                "format": {"type": "json_schema", "schema": schema},
            },
            "system": SYSTEM,
            "messages": [{"role": "user", "content": prompt}],
        });
        // A request it refuses is run again on a model that may not, under ask's beta header.
        if self.model == MODEL {
            body["fallbacks"] = json!("default");
        }
        body.to_string()
    }

    /// Claude's answer to `body`, which it keeps at `kept`.
    fn asked(&self, body: &str, kept: &Path) -> Result<Value, String> {
        let text = (self.ask)(body)?;
        let answer: Value = serde_json::from_str(&text)
            .map_err(|_| format!("Claude's API answered: {}", cut(&text)))?;
        if answer["type"] != "message" {
            let why = answer["error"]["message"].as_str();
            return Err(format!(
                "Claude's API answered: {}",
                why.map_or_else(|| cut(&text), str::to_owned)
            ));
        }
        (fs::create_dir_all(&self.kept).and_then(|()| fs::write(kept, &text)))
            .map_err(|err| format!("{}: {err}", kept.display()))?;
        Ok(answer)
    }

    /// Stops it deciding: for good, in a live run too.
    fn fail(&mut self, why: String) {
        if self.live {
            note(format!("{why}: it holds what it has from now on"));
        }
        self.outcome.borrow_mut().failed = Some(why);
    }
}

impl Strategy for Agent {
    fn on_bar(&mut self, ctx: &mut Ctx, _id: InstrumentId, _bar: &Bar) {
        let now = ctx.now();
        let step = ctx.interval().nanos();
        // Once each traded instrument's bar of the moment has come: with markets that keep
        // different hours, only when all are open.
        let ready = ctx.traded().iter().all(|&id| {
            let bars = ctx.bars(id);
            bars.len() >= self.lookback && bars.last().is_some_and(|bar| bar.ts + step == now)
        });
        let failed = self.outcome.borrow().failed.is_some();
        if !ready || now == self.last || ctx.warming() || ctx.halted().is_some() || failed {
            return;
        }
        self.last = now;
        let body = self.request(ctx);
        let kept = self.kept.join(format!("{}.json", hash(&body)));
        let saved = fs::read_to_string(&kept).ok();
        let answer = match saved.and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
            Some(answer) => answer,
            None if self.calls == 0 => {
                return self.fail(
                    "the agent has made all the new calls to Claude that calls= allows: run it \
                     again, which asks none of them twice, or raise calls="
                        .to_owned(),
                );
            }
            None => {
                self.calls -= 1;
                match self.asked(&body, &kept) {
                    Ok(answer) => answer,
                    Err(why) if self.live => {
                        return note(format!("agent at {}: {why}", fmt_ts(now)));
                    }
                    Err(why) => return self.fail(format!("agent at {}: {why}", fmt_ts(now))),
                }
            }
        };
        let mut outcome = self.outcome.borrow_mut();
        outcome.decisions += 1;
        // ponytail: other models' cutoffs aren't known here, so all their decisions count.
        outcome.known += u64::from(self.model != MODEL || now < CUTOFF);
        drop(outcome);
        match decision(&answer) {
            Ok((weights, note)) => {
                self.note = note;
                self.turned_down = place(ctx, weights);
            }
            Err(why) => note(format!("agent at {}: {why}, so it holds", fmt_ts(now))),
        }
    }
}

/// The weights Claude gave, by instrument, and its note, or why it gave none.
fn decision(answer: &Value) -> Result<(Vec<(String, f64)>, String), String> {
    match answer["stop_reason"].as_str() {
        Some("refusal") => {
            let category = answer["stop_details"]["category"].as_str();
            return Err(format!(
                "Claude declined ({})",
                category.unwrap_or("no reason given")
            ));
        }
        Some("max_tokens") => return Err("Claude ran out of tokens".to_owned()),
        _ => {}
    }
    let text: String = (answer["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    let json: Value =
        serde_json::from_str(&text).map_err(|_| format!("Claude answered: {}", cut(&text)))?;
    let given = (json["weights"].as_array().into_iter().flatten())
        .filter_map(|w| Some((w["symbol"].as_str()?.to_owned(), w["weight"].as_f64()?)))
        .filter(|(_, weight)| weight.is_finite());
    // An instrument named twice, as it sometimes does, takes the last.
    let mut weights: Vec<(String, f64)> = Vec::new();
    for (name, weight) in given {
        weights.retain(|(other, _)| *other != name);
        weights.push((name, weight));
    }
    Ok((
        weights,
        json["note"].as_str().unwrap_or_default().to_owned(),
    ))
}

/// Orders each named instrument to its weight, all scaled down to 1 in all if they add up to
/// more, and says which the risk limits turned down.
fn place(ctx: &mut Ctx, weights: Vec<(String, f64)>) -> Vec<String> {
    let scale = weights.iter().map(|(_, w)| w.abs()).sum::<f64>().max(1.0);
    let mut turned_down = Vec::new();
    for (name, weight) in weights {
        let mut traded = ctx.traded().iter().copied();
        let Some(id) = traded.find(|&id| label(ctx.instrument(id)) == name) else {
            continue;
        };
        if let Err(why) = ctx.target_weight(id, weight / scale) {
            turned_down.push(format!("{name}: {why}"));
        }
    }
    turned_down
}

/// `binance:BTCUSDT`.
fn label(instrument: &Instrument) -> String {
    format!("{}:{}", instrument.venue, instrument.symbol)
}

fn hash(text: &str) -> String {
    (Sha3_256::digest(text).iter())
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn cut(text: &str) -> String {
    text.chars().take(200).collect()
}

/// Claude's answer to `body`, through curl, with the credentials on its stdin, where `ps`
/// doesn't show them: an API key from `ANTHROPIC_API_KEY`, else the sign-in of `ant auth login`.
fn ask(body: &str) -> Result<String, String> {
    let auth = match std::env::var("ANTHROPIC_API_KEY") {
        Ok(key) if !key.is_empty() => format!("x-api-key: {key}"),
        _ => format!("Authorization: Bearer {}", token()?),
    };
    let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let config = format!(
        "header = \"{}\"\nheader = \"anthropic-version: 2026-10-21\"\n\
         header = \"anthropic-beta: server-side-fallback-2026-07-01\"\n\
         header = \"content-type: application/json\"\ndata-binary = \"{}\"\n",
        quoted(&auth),
        quoted(body)
    );
    // A decision can take minutes of thinking; curl tries twice more on a 429 or a 5xx.
    let mut curl = Command::new("curl")
        .args(["-sS", "-m", "900", "--retry", "2", "-K", "-", URL])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("couldn't run curl: {err}"))?;
    if let Some(mut stdin) = curl.stdin.take() {
        let _ = stdin.write_all(config.as_bytes()); // Closed as it drops.
    }
    let out = (curl.wait_with_output()).map_err(|err| format!("curl: {err}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A short-lived token for the account `ant auth login` signed in to.
fn token() -> Result<String, String> {
    let out = Command::new("ant")
        .args(["auth", "print-credentials", "--access-token"])
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).trim().into()),
        _ => Err(
            "no Anthropic credentials: sign in with `ant auth login`, or set \
                  ANTHROPIC_API_KEY"
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    use quantika_core::time::parse_date;
    use quantika_core::{AssetClass, Interval, Price, Qty};
    use quantika_engine::{Config, Setup, backtest};

    use super::*;

    static ASKED: AtomicUsize = AtomicUsize::new(0);

    /// Claude, as an agent that wants both instruments, 1.4 in all, and checks it is never
    /// shown the bar that opens now.
    fn fake(body: &str) -> Result<String, String> {
        ASKED.fetch_add(1, SeqCst);
        let body: Value = serde_json::from_str(body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        let now = &prompt["Now: ".len()..prompt.find(" UTC").unwrap()];
        assert!(
            !prompt.contains(&format!("\n{now},")),
            "shown the future: {prompt}"
        );
        let last = fmt_ts(parse_date(&now[..10]).unwrap() - DAY);
        assert_eq!(
            prompt.matches(&format!("\n{last},")).count(),
            2,
            "A's and B's last"
        );
        let shown = prompt.lines().filter(|line| line.starts_with("1970-"));
        assert_eq!(shown.count(), 10, "the last 5 bars of each");
        let first = now == "1970-01-06 00:00"; // The close of the 5th bar.
        assert_eq!(prompt.contains("note from last time: both"), !first);
        let decision = json!({
            "weights": [{"symbol": "test:A", "weight": 0.5}, {"symbol": "test:B", "weight": 0.9}],
            "note": "both",
        });
        let content = [json!({"type": "text", "text": decision.to_string()})];
        Ok(json!({"type": "message", "stop_reason": "end_turn", "content": content}).to_string())
    }

    #[test]
    fn it_decides_once_a_bar_on_the_past_and_asks_nothing_twice() {
        let bars: Vec<Bar> = (0..40)
            .map(|day| {
                let price = Price::from_f64(100.0 + day as f64);
                let volume = Qty::ZERO;
                let (open, high, low, close) = (price, price, price, price);
                Bar {
                    ts: day * DAY,
                    open,
                    high,
                    low,
                    close,
                    volume,
                }
            })
            .collect();
        let instrument = |id: u32, symbol: &str| Instrument {
            id: InstrumentId(id),
            symbol: symbol.into(),
            venue: "test".into(),
            asset_class: AssetClass::Equity,
            currency: "USD".into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: symbol.into(),
        };
        let setup = Setup {
            // C, which it doesn't trade, closes after the others, as an FX rate would.
            instruments: vec![instrument(0, "A"), instrument(1, "B"), instrument(2, "C")],
            series: vec![&bars, &bars, &bars],
            interval: Interval::D1,
            traded: vec![InstrumentId(0), InstrumentId(1)],
            fx: Vec::new(),
            config: Config::default(),
        };
        let kept = std::env::temp_dir().join(format!("quantika-agent-{}", std::process::id()));
        let agent = |calls, kept: &Path| Agent::new(5.0, calls, false, kept.to_owned(), fake);

        let first = finish(agent(100.0, &kept), |agent| backtest(agent, &setup)).unwrap();
        assert_eq!(
            ASKED.load(SeqCst),
            36,
            "at each close from the 5th bar, once for both"
        );
        let bought: f64 = (first.fills.iter().take(2))
            .map(|fill| fill.qty.to_f64() * fill.price.to_f64())
            .sum();
        assert!(
            (bought / 100_000.0 - 1.0).abs() < 0.02,
            "scaled to 1: {bought}"
        );
        assert!(first.metrics.contains(&("known_to_model", 1.0)));

        let again = finish(agent(0.0, &kept), |agent| backtest(agent, &setup)).unwrap();
        assert_eq!(ASKED.load(SeqCst), 36, "every answer was kept");
        assert_eq!((again.equity, again.fills), (first.equity, first.fills));

        let capped = finish(agent(3.0, &kept.join("new")), |agent| {
            backtest(agent, &setup)
        });
        assert!(capped.unwrap_err().contains("calls="));
        assert_eq!(ASKED.load(SeqCst), 39);
        fs::remove_dir_all(&kept).unwrap();
    }

    #[test]
    fn answers_become_weights_or_none() {
        let refused = json!({"stop_reason": "refusal", "stop_details": {"category": "cyber"}});
        assert_eq!(decision(&refused).unwrap_err(), "Claude declined (cyber)");
        let weights = [("x:A", 0.5), ("x:B", 0.2), ("x:A", 0.3)]
            .map(|(symbol, weight)| json!({"symbol": symbol, "weight": weight}));
        let text = json!({"weights": weights, "note": "n"}).to_string();
        let answer =
            json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": text}]});
        let named = |name: &str| name.to_owned();
        let decided = (vec![(named("x:B"), 0.2), (named("x:A"), 0.3)], named("n"));
        assert_eq!(decision(&answer).unwrap(), decided);
    }
}
