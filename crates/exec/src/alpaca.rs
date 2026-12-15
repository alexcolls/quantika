//! Alpaca order entry, US stocks and ETFs. Orders go over its REST API, and what becomes of them
//! comes back over its trade updates stream as [`Event::Fill`] and [`Event::Closed`]. A paper
//! account's key trades on paper; mainnet takes a live account's.
//!
//! A run takes the account as it is, as at Binance: as it starts, and after every reconnect, it
//! reads the cash and positions, and asks after its open orders, holding order updates back
//! meanwhile. Market orders are day orders, which Alpaca keeps for the open when the market is
//! closed; limits and stops are good till canceled.
//!
//! ponytail: whole shares. Money moved in or out while a run trades counts as its gain or loss,
//! and the regulatory fees on sales aren't counted. The cash and positions are read in two
//! requests, a few milliseconds apart: a fill between them counts in one only.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use quantika_core::time::{now, parse_rfc3339};
use quantika_core::{
    Event, Fill, Instrument, Money, Order, OrderId, OrderKind, Price, Qty, Side, Ts,
};
use quantika_data::alpaca::{Keys, VENUE};
use quantika_data::note;
use quantika_data::ws::{self, Message, Socket};
use quantika_engine::{Account, Venue};
use serde_json::{Value, json};

use crate::reconcile::{Reconciling, Shared, lock};

/// Order update events after which an order is done with.
const CLOSING: [&str; 5] = ["fill", "canceled", "expired", "rejected", "replaced"];
/// Order statuses that are done with.
const CLOSED: [&str; 5] = ["filled", "canceled", "expired", "rejected", "replaced"];

fn rest(mainnet: bool) -> &'static str {
    match mainnet {
        true => "https://api.alpaca.markets",
        false => "https://paper-api.alpaca.markets",
    }
}

fn stream_url(mainnet: bool) -> &'static str {
    match mainnet {
        true => "wss://api.alpaca.markets/stream",
        false => "wss://paper-api.alpaca.markets/stream",
    }
}

/// The client order id this run (`tag`) gives order `order`.
fn client_id(tag: &str, order: OrderId) -> String {
    format!("{tag}-{}", order.0)
}

/// The order a client order id names, if this run (`tag`) placed it.
fn order_of(tag: &str, id: &str) -> Option<OrderId> {
    let number = id.strip_prefix(tag)?.strip_prefix('-')?;
    number.parse().ok().map(OrderId)
}

fn number(value: &Value) -> Option<f64> {
    value.as_str()?.parse().ok()
}

/// What the connection's REST side is asked to do, in turn.
enum Request {
    Place(Order),
    Cancel(Order),
    /// Read the account, for the reading so numbered.
    Read(u32),
}

/// The engine's side of an Alpaca connection: orders go out through it.
pub struct Alpaca {
    requests: Sender<Request>,
    shared: Arc<Mutex<Shared>>,
}

impl Alpaca {
    /// Connects to Alpaca's paper account, or the live one, and sends what becomes of the
    /// orders of `instruments`, as the engine numbers them, into `events`. Returns once the
    /// account is read, so [`Event::Account`] comes first in `events`; after that it
    /// reconnects by itself.
    pub fn connect(
        mainnet: bool,
        keys: Keys,
        instruments: Vec<Instrument>,
        events: Sender<Event>,
    ) -> Result<Alpaca, String> {
        let rest = rest(mainnet);
        let account = keys.request("GET", &format!("{rest}/v2/account"), None);
        let account = account.map_err(|why| {
            let kind = if mainnet { "a live" } else { "a paper" };
            format!("alpaca: {why}: is it {kind} account's key?")
        })?;
        if account["trading_blocked"] == true || account["account_blocked"] == true {
            return Err("alpaca: the account can't trade now".into());
        }
        for instrument in &instruments {
            let asset = keys.request(
                "GET",
                &format!("{rest}/v2/assets/{}", instrument.symbol),
                None,
            );
            let asset = asset.map_err(|why| format!("alpaca: {}: {why}", instrument.symbol))?;
            if asset["tradable"] != true {
                return Err(format!("alpaca: {} isn't tradable", instrument.symbol));
            }
        }
        let (requests, inbox) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            ..Shared::default()
        }));
        let tag = format!("quantika-{}", now() / 1_000_000);
        let worker = Worker {
            rest,
            keys: keys.clone(),
            tag: tag.clone(),
            instruments: instruments.clone(),
            events: events.clone(),
            shared: Arc::clone(&shared),
            ids: HashMap::new(),
        };
        thread::spawn(move || worker.run(inbox));
        let updates = Updates {
            mainnet,
            keys,
            tag,
            instruments,
            events,
            shared: Arc::clone(&shared),
            requests: requests.clone(),
        };
        thread::spawn(move || match ws::runtime() {
            Ok(runtime) => runtime.block_on(updates.run()),
            Err(err) => lock(&updates.shared).fail(err),
        });
        started
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "Alpaca didn't give the account in 30 seconds".to_owned())??;
        Ok(Alpaca { requests, shared })
    }
}

// A closed channel means the connection's thread has ended, which it says itself.
impl Venue for Alpaca {
    fn submit(&mut self, order: &Order, instrument: &Instrument) {
        lock(&self.shared)
            .open
            .insert(order.id, instrument.symbol.clone());
        let _ = self.requests.send(Request::Place(*order));
    }

    fn cancel(&mut self, order: &Order, _: &Instrument) {
        let _ = self.requests.send(Request::Cancel(*order));
    }

    fn account(&mut self) -> Option<Account> {
        lock(&self.shared).accounts.pop_front()
    }
}

/// The REST side, on a thread of its own: requests go out one at a time, in order, so an
/// order's cancel follows its placing.
struct Worker {
    rest: &'static str,
    keys: Keys,
    /// This run's mark in its orders' client ids, which tells them from the account's others.
    tag: String,
    instruments: Vec<Instrument>,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    /// Alpaca's ids for this run's orders, which cancels name them by.
    ids: HashMap<OrderId, String>,
}

impl Worker {
    fn run(mut self, inbox: Receiver<Request>) {
        for request in inbox {
            match request {
                Request::Place(order) => self.place(&order),
                Request::Cancel(order) => self.cancel(&order),
                Request::Read(number) => self.read(number),
            }
        }
    }

    fn place(&mut self, order: &Order) {
        let body = order_body(&self.tag, order, &self.instruments[order.inst.index()]);
        let url = format!("{}/v2/orders", self.rest);
        let why = match self.keys.request("POST", &url, Some(&body.to_string())) {
            Ok(placed) => return self.learn(order.id, &placed),
            Err(why) => why,
        };
        // It may have gone through even so, as when the answer was lost on the way.
        if let Ok(placed) = self.status(order.id) {
            return self.learn(order.id, &placed);
        }
        note(format!("alpaca: order {} refused: {why}", order.id.0));
        let closed = Event::Closed {
            order: order.id,
            ts: now(),
        };
        lock(&self.shared).emit(&self.events, [closed]);
    }

    fn learn(&mut self, order: OrderId, placed: &Value) {
        if let Some(id) = placed["id"].as_str() {
            self.ids.insert(order, id.to_owned());
        }
    }

    fn cancel(&mut self, order: &Order) {
        // One it doesn't know was refused, so it's closed already.
        let Some(id) = self.ids.get(&order.id) else {
            return;
        };
        let url = format!("{}/v2/orders/{id}", self.rest);
        if let Err(why) = self.keys.request("DELETE", &url, None) {
            note(format!(
                "alpaca: couldn't cancel order {}: {why}",
                order.id.0
            ));
        }
    }

    /// The order's status at Alpaca, by its client id.
    fn status(&self, order: OrderId) -> Result<Value, String> {
        let url = format!(
            "{}/v2/orders:by_client_order_id?client_order_id={}",
            self.rest,
            client_id(&self.tag, order)
        );
        self.keys.request("GET", &url, None)
    }

    /// Reads the account for reading `number`, and ends it, unless a later one has begun.
    fn read(&mut self, number: u32) {
        let open: Vec<OrderId> = lock(&self.shared).open.keys().copied().collect();
        let as_of = now();
        let taken = self.take(&open);
        let mut shared = lock(&self.shared);
        if shared.started != number {
            return;
        }
        let Some(reading) = shared.reconciling.as_mut() else {
            return;
        };
        let taken = taken.map(|(wallet, held, left)| {
            reading.wallet = wallet;
            reading.held = held;
            reading.left = left;
            reading.as_of = as_of;
            reading.answered("account");
        });
        shared.settle(VENUE, taken, &self.events, &self.instruments);
    }

    /// The account's cash, the run's positions, and what is left of its `open` orders.
    #[allow(clippy::type_complexity)]
    fn take(
        &mut self,
        open: &[OrderId],
    ) -> Result<
        (
            f64,
            Vec<(f64, Option<f64>)>,
            Vec<(OrderId, Qty, Option<Ts>)>,
        ),
        String,
    > {
        let account = self
            .keys
            .request("GET", &format!("{}/v2/account", self.rest), None)?;
        let cash = number(&account["cash"]).ok_or("an account without cash")?;
        let positions = self
            .keys
            .request("GET", &format!("{}/v2/positions", self.rest), None)?;
        let held = take_positions(&positions, &self.instruments);
        let mut left = Vec::new();
        for &order in open {
            match self.status(order) {
                Ok(status) => {
                    self.learn(order, &status);
                    left.extend(order_left(order, &status));
                }
                // It never reached Alpaca.
                Err(why) if why.starts_with("404") => left.push((order, Qty::ZERO, None)),
                Err(why) => note(format!(
                    "alpaca: order {}'s status couldn't be read: {why}",
                    order.0
                )),
            }
        }
        Ok((cash, held, left))
    }
}

/// The order's request body. Prices go to the cent, or a hundredth of one under a dollar, as
/// Alpaca takes them.
fn order_body(tag: &str, order: &Order, instrument: &Instrument) -> Value {
    let price = |price: Price| {
        let price = price.to_f64();
        let places = if price >= 1.0 { 2 } else { 4 };
        format!("{price:.places$}")
    };
    let mut body = json!({
        "symbol": instrument.symbol,
        "qty": order.qty.to_string(),
        "side": match order.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        },
        "client_order_id": client_id(tag, order.id),
    });
    let (kind, time_in_force) = match order.kind {
        OrderKind::Market => ("market", "day"),
        OrderKind::Limit(limit) => {
            body["limit_price"] = price(limit).into();
            ("limit", "gtc")
        }
        OrderKind::Stop(stop) => {
            body["stop_price"] = price(stop).into();
            ("stop", "gtc")
        }
    };
    body["type"] = kind.into();
    body["time_in_force"] = time_in_force.into();
    body
}

/// Each instrument's position in `positions`, shorts below zero. Spot's way: their cost is
/// apart from the cash.
fn take_positions(positions: &Value, instruments: &[Instrument]) -> Vec<(f64, Option<f64>)> {
    let mut held = vec![(0.0, None); instruments.len()];
    for position in positions.as_array().into_iter().flatten() {
        let symbol = &position["symbol"];
        let Some(i) = (instruments.iter()).position(|i| symbol == i.symbol.as_str()) else {
            continue; // Not this run's.
        };
        let qty = number(&position["qty"]).unwrap_or(0.0).abs();
        held[i].0 = if position["side"] == "short" {
            -qty
        } else {
            qty
        };
    }
    held
}

/// What is left of `order`, by its status at Alpaca: nothing once it's done with.
fn order_left(order: OrderId, status: &Value) -> Option<(OrderId, Qty, Option<Ts>)> {
    let changed = status["updated_at"].as_str().and_then(parse_rfc3339);
    if CLOSED.iter().any(|closed| status["status"] == *closed) {
        return Some((order, Qty::ZERO, changed));
    }
    let left = number(&status["qty"])? - number(&status["filled_qty"]).unwrap_or(0.0);
    Some((order, Qty::from_f64(left.max(0.0)), changed))
}

/// The trade updates stream, on a thread of its own.
struct Updates {
    mainnet: bool,
    keys: Keys,
    tag: String,
    instruments: Vec<Instrument>,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    requests: Sender<Request>,
}

impl Updates {
    async fn run(self) {
        loop {
            match self.open().await {
                Ok(mut socket) => {
                    // Updates come from here on, held back until the account is read, so
                    // the reading misses none.
                    let number = {
                        let mut shared = lock(&self.shared);
                        shared.started += 1;
                        let earlier = shared.reconciling.take();
                        let waiting = vec!["account".to_owned()];
                        let reading = Reconciling::new(waiting, self.instruments.len(), earlier);
                        shared.reconciling = Some(reading);
                        shared.started
                    };
                    if self.requests.send(Request::Read(number)).is_err() {
                        return;
                    }
                    loop {
                        match socket.next().await {
                            Some(Ok(Message::Binary(bytes))) => self.update(&bytes),
                            Some(Ok(Message::Text(text))) => self.update(text.as_bytes()),
                            Some(Ok(_)) => {}
                            Some(Err(err)) => {
                                note(format!("alpaca: {err}"));
                                break;
                            }
                            None => break,
                        }
                    }
                }
                Err(err) => {
                    let mut shared = lock(&self.shared);
                    if shared.ready.is_some() {
                        return shared.fail(format!("alpaca: {err}"));
                    }
                    note(format!("alpaca: {err}"));
                }
            }
            note("alpaca: reconnecting".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Connects, gives the key, and listens to the trade updates.
    async fn open(&self) -> Result<Socket, String> {
        let mut socket = ws::connect(stream_url(self.mainnet)).await?;
        let listen = json!({"action": "listen", "data": {"streams": ["trade_updates"]}});
        for (message, stream) in [(self.keys.auth(), "authorization"), (listen, "listening")] {
            let sent = socket.send(Message::text(message.to_string())).await;
            sent.map_err(|err| err.to_string())?;
            let answer = tokio::time::timeout(Duration::from_secs(10), answer(&mut socket, stream));
            let data =
                (answer.await).map_err(|_| format!("no {stream} answer in 10 seconds"))??;
            let listening = (data["streams"].as_array())
                .is_some_and(|streams| streams.iter().any(|s| s == "trade_updates"));
            if data["status"] != "authorized" && !listening {
                let why = data["message"]
                    .as_str()
                    .map_or_else(|| data.to_string(), str::to_owned);
                return Err(format!("the stream said no: {why}"));
            }
        }
        Ok(socket)
    }

    fn update(&self, bytes: &[u8]) {
        let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if message["stream"] != "trade_updates" {
            return;
        }
        let events = parse_update(&message["data"], &self.tag, &self.instruments);
        lock(&self.shared).emit(&self.events, events);
    }
}

/// The data of the next message on `stream`, as both of Alpaca's acknowledgements come.
async fn answer(socket: &mut Socket, stream: &str) -> Result<Value, String> {
    while let Some(message) = socket.next().await {
        let bytes = match message.map_err(|err| err.to_string())? {
            Message::Binary(bytes) => bytes.to_vec(),
            Message::Text(text) => text.as_bytes().to_vec(),
            _ => continue,
        };
        let said: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if said["stream"] == stream {
            return Ok(said["data"].clone());
        }
    }
    Err("the stream closed".into())
}

/// The events a trade update brings for this run's (`tag`) orders: a fill, and the order's
/// end.
fn parse_update(data: &Value, tag: &str, instruments: &[Instrument]) -> Vec<Event> {
    let order = &data["order"];
    let Some(ours) = order["client_order_id"]
        .as_str()
        .and_then(|id| order_of(tag, id))
    else {
        return Vec::new();
    };
    let ts = data["timestamp"].as_str().and_then(parse_rfc3339);
    let event = data["event"].as_str().unwrap_or("");
    let mut events = Vec::new();
    if matches!(event, "fill" | "partial_fill") {
        match parse_fill(data, ours, instruments) {
            Some(fill) => events.push(Event::Fill(fill)),
            None => note(format!("alpaca: a fill of order {} that isn't one", ours.0)),
        }
    }
    if CLOSING.contains(&event) {
        let ts = ts.unwrap_or_else(now);
        events.push(Event::Closed { order: ours, ts });
    }
    events
}

/// A fill as a trade update has it: this execution's price and quantity, and no commission.
fn parse_fill(data: &Value, order: OrderId, instruments: &[Instrument]) -> Option<Fill> {
    let symbol = &data["order"]["symbol"];
    let instrument = instruments.iter().find(|i| symbol == i.symbol.as_str())?;
    let side = match data["order"]["side"].as_str()? {
        "buy" => Side::Buy,
        "sell" => Side::Sell,
        _ => return None,
    };
    Some(Fill {
        order,
        inst: instrument.id,
        ts: parse_rfc3339(data["timestamp"].as_str()?)?,
        side,
        price: Price::from_f64(number(&data["price"])?),
        qty: Qty::from_f64(number(&data["qty"])?),
        fee: Money::ZERO,
    })
}

#[cfg(test)]
mod tests {
    use quantika_core::time::{SECOND, parse_date};
    use quantika_core::{AssetClass, InstrumentId};

    use super::*;

    const TAG: &str = "quantika-1765800000000";

    fn instruments() -> Vec<Instrument> {
        ["SPY", "AAPL"]
            .into_iter()
            .enumerate()
            .map(|(i, symbol)| Instrument {
                id: InstrumentId(i as u32),
                symbol: symbol.into(),
                venue: VENUE.into(),
                asset_class: AssetClass::Equity,
                currency: "USD".into(),
                tick: Price::from_f64(0.01),
                lot: Qty::from_f64(1.0),
                multiplier: 1,
                name: symbol.into(),
            })
            .collect()
    }

    fn order(id: u64, side: Side, qty: f64, kind: OrderKind) -> Order {
        Order {
            id: OrderId(id),
            inst: InstrumentId(1),
            side,
            qty: Qty::from_f64(qty),
            kind,
            ts: 0,
        }
    }

    #[test]
    fn orders_go_out_as_alpaca_takes_them() {
        let aapl = &instruments()[1];
        let market = order(7, Side::Buy, 10.0, OrderKind::Market);
        assert_eq!(
            order_body(TAG, &market, aapl),
            json!({"symbol": "AAPL", "qty": "10", "side": "buy", "type": "market",
                   "time_in_force": "day", "client_order_id": format!("{TAG}-7")})
        );
        let limit = order(8, Side::Sell, 3.0, OrderKind::Limit(Price::from_f64(189.5)));
        let body = order_body(TAG, &limit, aapl);
        assert_eq!(
            (body["type"].as_str(), body["limit_price"].as_str()),
            (Some("limit"), Some("189.50"))
        );
        assert_eq!(
            (body["side"].as_str(), body["time_in_force"].as_str()),
            (Some("sell"), Some("gtc"))
        );
        let stop = order(
            9,
            Side::Sell,
            3.0,
            OrderKind::Stop(Price::from_f64(0.51234)),
        );
        let body = order_body(TAG, &stop, aapl);
        assert_eq!(
            (body["type"].as_str(), body["stop_price"].as_str()),
            (Some("stop"), Some("0.5123"))
        );
        assert_eq!(
            order_of(TAG, &client_id(TAG, OrderId(42))),
            Some(OrderId(42))
        );
        assert_eq!(order_of(TAG, "quantika-1-42"), None);
        assert_eq!(order_of(TAG, &format!("{TAG}0-42")), None);
    }

    #[test]
    fn updates_give_fills_and_ends_of_this_runs_orders() {
        let update = |event: &str, client: &str| {
            json!({"event": event, "timestamp": "2026-12-15T14:30:01.5Z", "price": "500.25",
                   "qty": "4", "position_qty": "4",
                   "order": {"client_order_id": client, "symbol": "SPY", "side": "buy",
                             "status": "partially_filled"}})
        };
        let ours = format!("{TAG}-3");
        let at = parse_date("2026-12-15").unwrap() + (14 * 3600 + 30 * 60 + 1) * SECOND;
        let fill = Event::Fill(Fill {
            order: OrderId(3),
            inst: InstrumentId(0),
            ts: at + SECOND / 2,
            side: Side::Buy,
            price: Price::from_f64(500.25),
            qty: Qty::from_f64(4.0),
            fee: Money::ZERO,
        });
        let closed = Event::Closed {
            order: OrderId(3),
            ts: at + SECOND / 2,
        };
        let i = instruments();
        assert_eq!(
            parse_update(&update("partial_fill", &ours), TAG, &i),
            [fill]
        );
        assert_eq!(
            parse_update(&update("fill", &ours), TAG, &i),
            [fill, closed]
        );
        assert_eq!(parse_update(&update("canceled", &ours), TAG, &i), [closed]);
        assert_eq!(parse_update(&update("new", &ours), TAG, &i), []);
        assert_eq!(parse_update(&update("fill", "someone-else-3"), TAG, &i), []);
    }

    #[test]
    fn a_reading_takes_positions_and_whats_left_of_orders() {
        let positions = json!([
            {"symbol": "AAPL", "qty": "-5", "side": "short", "avg_entry_price": "190"},
            {"symbol": "TSLA", "qty": "2", "side": "long"},
            {"symbol": "SPY", "qty": "10", "side": "long", "avg_entry_price": "500"},
        ]);
        assert_eq!(
            take_positions(&positions, &instruments()),
            [(10.0, None), (-5.0, None)]
        );
        let changed = parse_rfc3339("2026-12-15T14:30:00Z");
        let status = |status: &str| {
            json!({"status": status, "qty": "10", "filled_qty": "4",
                   "updated_at": "2026-12-15T14:30:00Z"})
        };
        let order = OrderId(5);
        assert_eq!(
            order_left(order, &status("partially_filled")),
            Some((order, Qty::from_f64(6.0), changed))
        );
        assert_eq!(
            order_left(order, &status("canceled")),
            Some((order, Qty::ZERO, changed))
        );
    }
}
