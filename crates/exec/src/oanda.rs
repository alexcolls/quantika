//! OANDA order entry, practice and live, over its v20 REST API. Orders go out one at a time from
//! a thread of their own; what becomes of them comes back on the account's transaction stream as
//! [`Event::Fill`] and [`Event::Closed`]. Practice unless live is asked for.
//!
//! A run takes the account as it is: as it starts, and each time the transaction stream
//! reconnects, it reads the account's balance, its positions in what the run trades, and its
//! pending orders. The engine takes all that at once as [`Event::Account`], then the
//! transactions after the account's last one, which it holds back meanwhile. Deposits and
//! withdrawals come as [`Event::Transfer`], those made while away just before the account, so
//! the run's limits count only its trading.
//!
//! The account may be kept in another currency than its instruments are priced in, like a
//! euro account trading EUR_USD: its balance and fees are then converted at OANDA's rates, and
//! the run counts in the instruments' currency.
//!
//! ponytail: daily financing isn't an engine event, so a run's equity drifts from the account's
//! NAV by it until a reconnect reads the account again.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use quantika_core::time::now;
use quantika_core::{Event, Fill, Instrument, Money, Order, OrderId, OrderKind, Price, Qty, Side};
use quantika_data::note;
use quantika_data::oanda::{Client, Env, number, parse_time};
use quantika_engine::{Account, Venue};
use serde_json::{Value, json};

/// Units left this close to none fill the order: they're decimals.
const NONE_LEFT: f64 = 1e-9;

/// What the order thread does.
enum Job {
    Place(OrderId, String),
    Cancel(OrderId),
}

/// The engine's side of an OANDA account: orders go out through it.
pub struct Oanda {
    jobs: Sender<Job>,
    /// This run's prefix of client order ids, which tells its orders from the account's others.
    tag: String,
    shared: Arc<Mutex<Shared>>,
    stream: Arc<Mutex<Option<Child>>>,
    stopped: Arc<AtomicBool>,
}

/// What the engine's side and the threads share.
#[derive(Default)]
struct Shared {
    /// This run's orders that may still be open, and how many units each has left to fill.
    open: HashMap<OrderId, f64>,
    /// The id of the transaction that created each of them at OANDA, once it answered. Only
    /// those an account read came after can be missing from its pending orders for good.
    created: HashMap<OrderId, u64>,
    /// The account as each reconciliation read it, for the engine to take one per
    /// [`Event::Account`].
    accounts: VecDeque<Account>,
    /// What the account's currency is worth in the instruments', as the last reading found.
    rate: f64,
    /// Told when the first reconciliation is done, or the connection failed before.
    ready: Option<SyncSender<Result<(), String>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The client order id this run (`tag`) gives order `order`.
fn client_id(tag: &str, order: OrderId) -> String {
    format!("{tag}-{}", order.0)
}

/// The order a client order id names, if this run (`tag`) placed it.
fn order_of(tag: &str, client_id: &str) -> Option<OrderId> {
    let number = client_id.strip_prefix(tag)?.strip_prefix('-')?;
    number.parse().ok().map(OrderId)
}

/// The body that places `order`: units signed by its side, reducing a position before opening
/// another, as hedging accounts don't by default; markets fill whole or not at all.
fn order_body(order: &Order, instrument: &Instrument, tag: &str) -> String {
    let units = match order.side {
        Side::Buy => order.qty.to_string(),
        Side::Sell => format!("-{}", order.qty),
    };
    let mut body = json!({
        "instrument": instrument.symbol,
        "units": units,
        "positionFill": "REDUCE_FIRST",
        "clientExtensions": {"id": client_id(tag, order.id)},
    });
    let (kind, price) = match order.kind {
        OrderKind::Market => ("MARKET", None),
        OrderKind::Limit(price) => ("LIMIT", Some(price)),
        OrderKind::Stop(price) => ("STOP", Some(price)),
    };
    body["type"] = kind.into();
    body["timeInForce"] = if price.is_some() { "GTC" } else { "FOK" }.into();
    if let Some(price) = price {
        body["price"] = price.to_string().into();
    }
    json!({ "order": body }).to_string()
}

impl Oanda {
    /// Opens `env`'s account's transaction stream, reads the account, and sends what becomes of
    /// the orders of `instruments`, as the engine numbers them, into `events`. Returns once the
    /// account is read, so [`Event::Account`] comes first in `events`; after that it reconnects
    /// by itself.
    pub fn connect(
        env: Env,
        instruments: Vec<Instrument>,
        events: Sender<Event>,
    ) -> Result<Oanda, String> {
        let client = Client::of(env)?;
        let (ready, started) = mpsc::sync_channel(1);
        let tag = format!("qk{}", now() / 1_000_000);
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            rate: 1.0,
            ..Shared::default()
        }));
        let (jobs, todo) = mpsc::channel();
        let oanda = Oanda {
            jobs,
            tag: tag.clone(),
            shared: Arc::clone(&shared),
            stream: Arc::default(),
            stopped: Arc::default(),
        };
        let session = Arc::new(Session {
            client,
            tag,
            instruments,
            events,
            shared,
            placing: Mutex::new(()),
            stream: Arc::clone(&oanda.stream),
            stopped: Arc::clone(&oanda.stopped),
        });
        let worker = Arc::clone(&session);
        thread::spawn(move || worker.work(todo));
        thread::spawn(move || session.run());
        started
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "OANDA didn't give the account in 30 seconds".to_owned())??;
        Ok(oanda)
    }
}

impl Drop for Oanda {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(child) = lock(&self.stream).as_mut() {
            let _ = child.kill();
        }
    }
}

// A closed channel means the order thread has ended, which it says itself.
impl Venue for Oanda {
    fn submit(&mut self, order: &Order, instrument: &Instrument) {
        lock(&self.shared).open.insert(order.id, order.qty.to_f64());
        let body = order_body(order, instrument, &self.tag);
        let _ = self.jobs.send(Job::Place(order.id, body));
    }

    fn cancel(&mut self, order: &Order, _: &Instrument) {
        let _ = self.jobs.send(Job::Cancel(order.id));
    }

    fn account(&mut self) -> Option<Account> {
        lock(&self.shared).accounts.pop_front()
    }
}

/// The threads' side.
struct Session {
    client: Client,
    tag: String,
    instruments: Vec<Instrument>,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    /// Held while an order goes out, and while the account is read: an order the reading
    /// doesn't find pending has then closed, unless it went out after.
    placing: Mutex<()>,
    stream: Arc<Mutex<Option<Child>>>,
    stopped: Arc<AtomicBool>,
}

impl Session {
    /// Places and cancels orders, in the order the engine asked, until it lets go of [`Oanda`].
    fn work(&self, todo: Receiver<Job>) {
        let orders = match self.client.path("/v3/accounts/{account}/orders", &[]) {
            Ok(path) => path,
            Err(err) => return note(format!("oanda: {err}")),
        };
        for job in todo {
            match job {
                Job::Place(order, body) => {
                    let _placing = lock(&self.placing);
                    match self.client.call("POST", &orders, &[], Some(&body)) {
                        Ok(answer) => {
                            let created = transaction_id(&answer["orderCreateTransaction"]);
                            lock(&self.shared).created.insert(order, created);
                        }
                        Err(why) => {
                            note(format!("oanda: order {} refused: {why}", order.0));
                            self.close(&mut lock(&self.shared), order);
                        }
                    }
                }
                Job::Cancel(order) => {
                    let id = format!("@{}", client_id(&self.tag, order));
                    let path = self.client.path(
                        "/v3/accounts/{account}/orders/{order}/cancel",
                        &[id.as_str()],
                    );
                    // A filled order can't be canceled: the stream says what became of it.
                    if let Err(why) =
                        path.and_then(|path| self.client.call("PUT", &path, &[], None))
                    {
                        note(format!("oanda: order {} not canceled: {why}", order.0));
                    }
                }
            }
        }
    }

    /// Sends `Closed` for `order`, unless it was already.
    fn close(&self, shared: &mut Shared, order: OrderId) {
        if shared.open.remove(&order).is_some() {
            let _ = self.events.send(Event::Closed { order, ts: now() });
        }
    }

    fn run(&self) {
        // The last transaction heard of: none before the first connection.
        let mut seen = 0;
        while !self.stopped.load(Ordering::Relaxed) {
            if let Err(err) = self.follow(&mut seen) {
                if let Some(ready) = lock(&self.shared).ready.take() {
                    let _ = ready.send(Err(err));
                    return;
                }
                note(format!("oanda: {err}"));
            }
            if self.stopped.load(Ordering::Relaxed) {
                break;
            }
            note("oanda: reconnecting".into());
            thread::sleep(Duration::from_secs(1));
        }
        if let Some(mut child) = lock(&self.stream).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Opens the transaction stream, reads the account, and passes on the transactions after
    /// it until the stream ends, which returns why.
    fn follow(&self, seen: &mut u64) -> Result<(), String> {
        let path = self
            .client
            .path("/v3/accounts/{account}/transactions/stream", &[])?;
        let mut child = self.client.stream(&path, &[], true)?;
        let out = child.stdout.take().ok_or("curl gave no output")?;
        *lock(&self.stream) = Some(child);
        if self.stopped.load(Ordering::Relaxed) {
            return Ok(()); // Dropped meanwhile, the venue found no child to kill.
        }
        if *seen > 0 {
            note("oanda: reconnected".into());
        }
        let mut lines = BufReader::new(out).lines();
        // A first line, a heartbeat within 5 seconds, says the stream is open: no transaction
        // after it goes unseen, so the account is read then.
        let opened = match lines.next() {
            Some(Ok(line)) => serde_json::from_str::<Value>(&line).unwrap_or_default(),
            _ => return Err(self.ended()),
        };
        if let Some(message) = opened["errorMessage"].as_str() {
            return Err(format!("OANDA: {message}"));
        }
        let last = match self.reconcile(*seen) {
            Ok(last) => last,
            Err(err) if lock(&self.shared).ready.is_some() => return Err(err),
            Err(err) => {
                note(format!(
                    "oanda: couldn't read the account: {err}. Transactions missed while \
                     reconnecting aren't recovered"
                ));
                0
            }
        };
        let rest = lines
            .map_while(Result::ok)
            .map(|line| serde_json::from_str::<Value>(&line).unwrap_or_default());
        *seen = (*seen).max(last);
        for transaction in std::iter::once(opened).chain(rest) {
            let id = transaction_id(&transaction);
            if id > last {
                self.report(&transaction);
            }
            *seen = (*seen).max(id);
        }
        Err(self.ended())
    }

    /// Why the stream ended, as curl says, once it has.
    fn ended(&self) -> String {
        let Some(mut child) = lock(&self.stream).take() else {
            return "the transaction stream ended".into();
        };
        let _ = child.kill();
        let mut said = String::new();
        if let Some(mut err) = child.stderr.take() {
            let _ = err.read_to_string(&mut said);
        }
        let _ = child.wait();
        match said.trim() {
            "" => "the transaction stream ended".into(),
            said => format!("the transaction stream: {said}"),
        }
    }

    fn report(&self, transaction: &Value) {
        let mut shared = lock(&self.shared);
        if let Some(transfer) = transfer(transaction, shared.rate) {
            let _ = self.events.send(transfer);
            return;
        }
        let events = updates(transaction, &self.tag, &self.instruments, &mut shared.open);
        for event in events {
            let _ = self.events.send(event);
        }
    }

    /// Reads the account, and hands it to the engine, after the money moved in or out since
    /// transaction `seen`, if any. Returns the id of its last transaction.
    fn reconcile(&self, seen: u64) -> Result<u64, String> {
        let _placing = lock(&self.placing);
        let path = self.client.path("/v3/accounts/{account}", &[])?;
        let answer = self.client.call("GET", &path, &[], None)?;
        let home = answer["account"]["currency"].as_str().unwrap_or("");
        let quote = self.instruments.first().map_or("", |i| i.currency.as_str());
        let rate = match home == quote {
            true => 1.0,
            false => self.rate(quote)?,
        };
        let last = transaction_id(&answer);
        let transfers = match seen {
            0 => Vec::new(),
            seen => self.transfers(seen, last, rate).unwrap_or_else(|err| {
                note(format!(
                    "oanda: couldn't read the transactions missed: {err}. Money moved in or \
                     out meanwhile counts as the run's gain or loss"
                ));
                Vec::new()
            }),
        };
        let mut shared = lock(&self.shared);
        let shared = &mut *shared;
        shared
            .created
            .retain(|order, _| shared.open.contains_key(order));
        let known = known(&shared.open, &shared.created, last);
        let (account, said) = account(&answer, rate, &self.instruments, &self.tag, &known)?;
        note(said);
        for (order, left) in &account.orders {
            match left.0 > 0 {
                true => shared.open.insert(*order, left.to_f64()),
                false => shared.open.remove(order),
            };
        }
        shared.rate = rate;
        shared.accounts.push_back(account);
        for transfer in transfers {
            let _ = self.events.send(transfer);
        }
        let _ = self.events.send(Event::Account { ts: now() });
        if let Some(ready) = shared.ready.take() {
            let _ = ready.send(Ok(()));
        }
        Ok(last)
    }

    /// The deposits and withdrawals after transaction `seen`, up to `last`, the account's
    /// currency being worth `rate` of the instruments'.
    fn transfers(&self, seen: u64, last: u64, rate: f64) -> Result<Vec<Event>, String> {
        let path = self
            .client
            .path("/v3/accounts/{account}/transactions/sinceid", &[])?;
        let answer = self
            .client
            .call("GET", &path, &[("id", seen.to_string())], None)?;
        Ok((answer["transactions"].as_array().into_iter().flatten())
            .filter(|transaction| transaction_id(transaction) <= last)
            .filter_map(|transaction| transfer(transaction, rate))
            .collect())
    }

    /// What one `quote` is worth in the account's currency, as OANDA values positions.
    fn rate(&self, quote: &str) -> Result<f64, String> {
        let path = self.client.path("/v3/accounts/{account}/pricing", &[])?;
        let names: Vec<&str> = self.instruments.iter().map(|i| i.symbol.as_str()).collect();
        let query = [
            ("instruments", names.join(",")),
            ("includeHomeConversions", "true".into()),
        ];
        let answer = self.client.call("GET", &path, &query, None)?;
        (answer["homeConversions"].as_array().into_iter().flatten())
            .find(|c| c["currency"] == quote)
            .and_then(|c| number(&c["positionValue"]))
            .filter(|rate| *rate > 0.0)
            .ok_or_else(|| format!("OANDA gave no rate from {quote} to the account's currency"))
    }
}

/// The `open` orders OANDA had `created` by transaction `last`: those an account read then can
/// say are no longer pending. An order not yet created then, or created since, isn't pending in
/// it for that reason.
fn known(
    open: &HashMap<OrderId, f64>,
    created: &HashMap<OrderId, u64>,
    last: u64,
) -> HashMap<OrderId, f64> {
    (open.iter())
        .filter(|(order, _)| created.get(order).is_some_and(|id| *id <= last))
        .map(|(order, left)| (*order, *left))
        .collect()
}

/// A transaction's id, or a heartbeat's last one, as a number; 0 without one.
fn transaction_id(value: &Value) -> u64 {
    [&value["id"], &value["lastTransactionID"]]
        .into_iter()
        .find_map(|id| id.as_str()?.parse().ok())
        .unwrap_or(0)
}

/// The account, as the engine counts it, from OANDA's full account `answer`, with the account's
/// currency worth `rate` of the instruments': its balance less what its positions cost, so that
/// with them at their last prices it makes the account's NAV. Its orders are the run's `open`
/// ones, with the units still pending of each: none once it's gone. Also says what it holds.
fn account(
    answer: &Value,
    rate: f64,
    instruments: &[Instrument],
    tag: &str,
    open: &HashMap<OrderId, f64>,
) -> Result<(Account, String), String> {
    let found = &answer["account"];
    let balance = number(&found["balance"]).ok_or("no balance")? / rate;
    let mut held: Vec<(f64, Option<f64>)> = vec![(0.0, None); instruments.len()];
    for position in found["positions"].as_array().into_iter().flatten() {
        let Some(i) =
            (instruments.iter()).position(|i| position["instrument"] == i.symbol.as_str())
        else {
            continue; // Not this run's.
        };
        let leg = |side: &str| {
            let leg = &position[side];
            let units = number(&leg["units"]).unwrap_or(0.0);
            (units, number(&leg["averagePrice"]))
        };
        held[i] = match (leg("long"), leg("short")) {
            ((long, _), (short, _)) if long != 0.0 && short != 0.0 => {
                return Err(format!(
                    "{} is held both long and short, which runs don't trade: close one side",
                    instruments[i].symbol
                ));
            }
            ((0.0, _), (0.0, _)) => (0.0, None),
            ((0.0, _), short) => short,
            (long, _) => long,
        };
        if held[i].0 != 0.0 && held[i].1.is_none() {
            return Err(format!("no average price for {}", instruments[i].symbol));
        }
    }
    let pending: HashMap<OrderId, f64> = (found["orders"].as_array().into_iter().flatten())
        .filter_map(|order| {
            let id = order_of(tag, order["clientExtensions"]["id"].as_str()?)?;
            Some((id, number(&order["units"])?.abs()))
        })
        .collect();
    let cost: f64 = (held.iter().zip(instruments))
        .map(|((qty, entry), i)| qty * entry.unwrap_or(0.0) * i.multiplier as f64)
        .sum();
    let mut orders: Vec<(OrderId, Qty)> = (open.keys())
        .map(|order| {
            (
                *order,
                Qty::from_f64(pending.get(order).copied().unwrap_or(0.0)),
            )
        })
        .collect();
    orders.sort();
    let account = Account {
        cash: Money::from_f64(balance - cost),
        held: (held.iter().zip(instruments))
            .map(|((qty, entry), i)| (i.id, Qty::from_f64(*qty), entry.map(Price::from_f64)))
            .collect(),
        orders,
    };
    let quote = instruments.first().map_or("", |i| i.currency.as_str());
    let mut said = format!("oanda: the account holds {balance:.2} {quote}");
    if rate != 1.0 {
        let home = found["currency"].as_str().unwrap_or("?");
        said += &format!(" ({:.2} {home})", balance * rate);
    }
    for (id, qty, entry) in &account.held {
        if !qty.is_zero() {
            said += &format!(" and {} {qty}", instruments[id.index()].symbol);
            if let Some(entry) = entry {
                said += &format!(" at {entry}");
            }
        }
    }
    let closed = (account.orders.iter())
        .filter(|(_, left)| left.0 <= 0)
        .count();
    if closed > 0 {
        said += &format!("; {closed} order(s) closed while away");
    }
    Ok((account, said))
}

/// The money a deposit or withdrawal moved into the account, in the instruments' currency, the
/// account's being worth `rate` of it.
fn transfer(transaction: &Value, rate: f64) -> Option<Event> {
    if transaction["type"] != "TRANSFER_FUNDS" {
        return None;
    }
    Some(Event::Transfer {
        ts: parse_time(&transaction["time"])?,
        amount: Money::from_f64(number(&transaction["amount"])? / rate),
    })
}

/// The fill and the closing a transaction brings, if it's about one of this run's (`tag`)
/// orders, and `open` keeps its units left. A fill's fee is its commission, converted from the
/// account's currency at the fill's own rate, and its guaranteed stop's fee.
fn updates(
    transaction: &Value,
    tag: &str,
    instruments: &[Instrument],
    open: &mut HashMap<OrderId, f64>,
) -> Vec<Event> {
    let kind = transaction["type"].as_str().unwrap_or("");
    let client = match kind {
        "ORDER_FILL" | "ORDER_CANCEL" => &transaction["clientOrderID"],
        _ => &transaction["clientExtensions"]["id"],
    };
    let (Some(order), Some(ts)) = (
        client.as_str().and_then(|id| order_of(tag, id)),
        parse_time(&transaction["time"]),
    ) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    let mut close = |open: &mut HashMap<OrderId, f64>| {
        if open.remove(&order).is_some() {
            events.push(Event::Closed { order, ts });
        }
    };
    match kind {
        "ORDER_FILL" => {
            let instrument =
                (instruments.iter()).find(|i| transaction["instrument"] == i.symbol.as_str());
            let units = number(&transaction["units"]).unwrap_or(0.0);
            let price = number(&transaction["fullVWAP"]).or(number(&transaction["price"]));
            let (Some(instrument), Some(price)) = (instrument, price) else {
                return Vec::new();
            };
            let rate = number(&transaction["homeConversionFactors"]["lossQuoteHome"]["factor"])
                .filter(|rate| *rate > 0.0)
                .unwrap_or(1.0);
            let fee = number(&transaction["commission"]).unwrap_or(0.0).abs() / rate
                + number(&transaction["quoteGuaranteedExecutionFee"]).unwrap_or(0.0);
            let fill = Fill {
                order,
                inst: instrument.id,
                ts,
                side: if units < 0.0 { Side::Sell } else { Side::Buy },
                price: Price::from_f64(price),
                qty: Qty::from_f64(units.abs()),
                fee: Money::from_f64(fee),
            };
            let left = (open.get_mut(&order)).map(|left| {
                *left -= units.abs();
                *left
            });
            let mut fills = vec![Event::Fill(fill)];
            if left.is_some_and(|left| left <= NONE_LEFT) {
                close(open);
            }
            fills.append(&mut events);
            return fills;
        }
        "ORDER_CANCEL" => {
            if let Some(reason) = transaction["reason"].as_str()
                && reason != "CLIENT_REQUEST"
            {
                note(format!("oanda: order {} canceled: {reason}", order.0));
            }
            close(open);
        }
        kind if kind.ends_with("_ORDER_REJECT") => {
            let why = transaction["rejectReason"]
                .as_str()
                .unwrap_or("no reason given");
            note(format!("oanda: order {} rejected: {why}", order.0));
            close(open);
        }
        _ => {}
    }
    events
}

#[cfg(test)]
mod tests {
    use quantika_core::time::SECOND;
    use quantika_core::{AssetClass, InstrumentId};

    use super::*;

    fn eur_usd() -> Instrument {
        Instrument {
            id: InstrumentId(0),
            symbol: "EUR_USD".into(),
            venue: "oanda".into(),
            asset_class: AssetClass::Fx,
            currency: "USD".into(),
            tick: Price::from_f64(0.00001),
            lot: Qty::from_f64(1.0),
            multiplier: 1,
            name: "EUR/USD".into(),
        }
    }

    #[test]
    fn orders_go_out_signed_with_this_runs_ids() {
        let order = Order {
            id: OrderId(12),
            inst: InstrumentId(0),
            side: Side::Sell,
            qty: Qty::from_f64(1500.0),
            kind: OrderKind::Limit(Price::from_f64(1.0855)),
            ts: 0,
        };
        let body: Value = serde_json::from_str(&order_body(&order, &eur_usd(), "qk7")).unwrap();
        assert_eq!(
            body,
            json!({"order": {"instrument": "EUR_USD", "units": "-1500", "type": "LIMIT",
                "timeInForce": "GTC", "price": "1.0855", "positionFill": "REDUCE_FIRST",
                "clientExtensions": {"id": "qk7-12"}}})
        );
        let market = Order {
            side: Side::Buy,
            kind: OrderKind::Market,
            ..order
        };
        let body: Value = serde_json::from_str(&order_body(&market, &eur_usd(), "qk7")).unwrap();
        let body = &body["order"];
        assert_eq!(
            (&body["type"], &body["timeInForce"], &body["units"]),
            (&json!("MARKET"), &json!("FOK"), &json!("1500"))
        );
        assert!(body.get("price").is_none());
        let stop = Order {
            kind: OrderKind::Stop(Price::from_f64(1.08)),
            ..order
        };
        let body: Value = serde_json::from_str(&order_body(&stop, &eur_usd(), "qk7")).unwrap();
        assert_eq!(body["order"]["type"], "STOP");
        assert_eq!(order_of("qk7", "qk7-12"), Some(OrderId(12)));
        assert_eq!(order_of("qk7", "qk8-12"), None, "another run's");
    }

    #[test]
    fn fills_convert_their_fee_and_close_once_filled() {
        let mut open = HashMap::from([(OrderId(3), 1000.0)]);
        let fill = |units: &str, id: &str| {
            json!({"id": id, "type": "ORDER_FILL", "time": "1700000000.5",
                "clientOrderID": "qk7-3", "instrument": "EUR_USD", "units": units,
                "fullVWAP": "1.08500", "commission": "0.4",
                "homeConversionFactors": {"lossQuoteHome": {"factor": "0.8"}}})
        };
        let events = updates(&fill("600", "10"), "qk7", &[eur_usd()], &mut open);
        let [Event::Fill(first)] = events[..] else {
            panic!("{events:?}")
        };
        assert_eq!(
            (first.side, first.qty, first.ts),
            (
                Side::Buy,
                Qty::from_f64(600.0),
                1_700_000_000 * SECOND + 500_000_000
            )
        );
        assert_eq!(
            first.fee,
            Money::from_f64(0.5),
            "0.4 EUR at 0.8 EUR a dollar"
        );
        let events = updates(&fill("400", "11"), "qk7", &[eur_usd()], &mut open);
        assert!(
            matches!(
                events[..],
                [
                    Event::Fill(_),
                    Event::Closed {
                        order: OrderId(3),
                        ..
                    }
                ]
            ),
            "{events:?}"
        );
        assert!(open.is_empty());

        // A sell, someone else's order, and a cancel after a reject.
        let mut open = HashMap::from([(OrderId(4), 5.0)]);
        let theirs = json!({"type": "ORDER_FILL", "time": "1", "clientOrderID": "web",
            "instrument": "EUR_USD", "units": "-5", "fullVWAP": "1"});
        assert!(updates(&theirs, "qk7", &[eur_usd()], &mut open).is_empty());
        let reject = json!({"type": "MARKET_ORDER_REJECT", "time": "2",
            "clientExtensions": {"id": "qk7-4"}, "rejectReason": "INSUFFICIENT_MARGIN"});
        assert!(matches!(
            updates(&reject, "qk7", &[eur_usd()], &mut open)[..],
            [Event::Closed {
                order: OrderId(4),
                ..
            }]
        ));
        let cancel = json!({"type": "ORDER_CANCEL", "time": "3", "clientOrderID": "qk7-4",
            "reason": "CLIENT_REQUEST"});
        assert!(
            updates(&cancel, "qk7", &[eur_usd()], &mut open).is_empty(),
            "closed once"
        );
    }

    #[test]
    fn the_account_counts_in_the_instruments_currency() {
        let answer = json!({"lastTransactionID": "77", "account": {"currency": "EUR",
            "balance": "8000.0", "orders": [{"id": "70", "units": "-4",
                "clientExtensions": {"id": "qk7-2"}}],
            "positions": [
                {"instrument": "EUR_USD", "long": {"units": "0"},
                    "short": {"units": "-1000", "averagePrice": "1.10000"}},
                {"instrument": "GBP_USD", "long": {"units": "5"}, "short": {"units": "0"}}]}});
        let open = HashMap::from([(OrderId(1), 10.0), (OrderId(2), 10.0)]);
        let (got, said) = account(&answer, 0.8, &[eur_usd()], "qk7", &open).unwrap();
        // 10,000 dollars, short 1000 from 1.1: at 1.0 that makes 100.
        assert_eq!(got.cash, Money::from_f64(10_000.0 + 1_100.0));
        assert_eq!(
            got.held,
            [(
                InstrumentId(0),
                Qty::from_f64(-1000.0),
                Some(Price::from_f64(1.1))
            )]
        );
        assert_eq!(
            got.orders,
            [(OrderId(1), Qty::ZERO), (OrderId(2), Qty::from_f64(4.0))],
            "1 is gone, 4 of 2 are still pending"
        );
        assert!(said.contains("10000.00 USD (8000.00 EUR)"), "{said}");
        assert_eq!(transaction_id(&answer), 77);

        let hedged = json!({"account": {"balance": "1", "positions": [{"instrument": "EUR_USD",
            "long": {"units": "1", "averagePrice": "1"},
            "short": {"units": "-1", "averagePrice": "1"}}]}});
        assert!(account(&hedged, 1.0, &[eur_usd()], "qk7", &open).is_err());
        // Order 1 created at 70, order 2 at 78, after the read, and order 3 still on its way.
        let open = HashMap::from([(OrderId(1), 1.0), (OrderId(2), 1.0), (OrderId(3), 1.0)]);
        let created = HashMap::from([(OrderId(1), 70), (OrderId(2), 78)]);
        assert_eq!(
            known(&open, &created, 77).into_keys().collect::<Vec<_>>(),
            [OrderId(1)]
        );
        let heartbeat = json!({"type": "HEARTBEAT", "lastTransactionID": "80", "time": "1"});
        assert_eq!(transaction_id(&heartbeat), 80);
        assert_eq!(transfer(&heartbeat, 0.8), None);
        let withdrawal = json!({"id": "81", "type": "TRANSFER_FUNDS", "time": "2",
            "amount": "-800.0", "fundingReason": "CLIENT_FUNDING"});
        assert_eq!(
            transfer(&withdrawal, 0.8),
            Some(Event::Transfer {
                ts: 2 * SECOND,
                amount: Money::from_f64(-1000.0)
            })
        );
    }
}
