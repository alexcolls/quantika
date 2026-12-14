//! Binance order entry, spot and USDⓈ-M futures, over its WebSocket API. One connection, logged
//! on once with an Ed25519 key, places and cancels orders without signing each one. What becomes
//! of them comes back from the account's user data stream as [`Event::Fill`] and
//! [`Event::Closed`]. The testnet unless mainnet is asked for.
//!
//! A run takes the account as it is: as it starts, and after every reconnect, it reads the
//! account's cash and positions in what it trades, and asks after its orders, holding order
//! updates back meanwhile. The engine takes all that at once as [`Event::Account`], then the
//! updates the account didn't have yet. Money moved in or out of the account meanwhile comes as
//! [`Event::Transfer`], so the run's limits count only its trading.
//!
//! ponytail: money moved while the connection is down, or coins moved in or out, show in the
//! next reading of the account as the run's gain or loss. Read the account's transfer history
//! on reconnect if accounts are funded while runs trade.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use base64ct::{Base64, Encoding};
use ed25519_dalek::pkcs8::DecodePrivateKey;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use quantika_core::time::now;
use quantika_core::{
    Event, Fill, Instrument, Money, Order, OrderId, OrderKind, Price, Qty, Side, Ts, notional,
};
use quantika_data::binance::{MS, Market};
use quantika_data::note;
use quantika_data::ws::{self, Message, Socket};
use quantika_engine::{Account, Venue};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::task::JoinHandle;

const KEY_VAR: &str = "QUANTIKA_BINANCE_KEY";
const SECRET_VAR: &str = "QUANTIKA_BINANCE_SECRET_FILE";
/// The statuses of an order that has left the book.
const DONE: [&str; 5] = [
    "FILLED",
    "CANCELED",
    "EXPIRED",
    "EXPIRED_IN_MATCH",
    "REJECTED",
];
/// Binance's error code for an order it doesn't know.
const NO_SUCH_ORDER: i64 = -2013;
/// The reasons for a futures balance change that are money moved in or out, not trading.
const TRANSFERS: [&str; 6] = [
    "DEPOSIT",
    "WITHDRAW",
    "WITHDRAW_REJECT",
    "ADMIN_DEPOSIT",
    "ADMIN_WITHDRAW",
    "ASSET_TRANSFER",
];

fn api_url(market: Market, mainnet: bool) -> &'static str {
    match (market, mainnet) {
        (Market::Spot, true) => "wss://ws-api.binance.com:443/ws-api/v3",
        (Market::Spot, false) => "wss://ws-api.testnet.binance.vision/ws-api/v3",
        (Market::UsdM, true) => "wss://ws-fapi.binance.com/ws-fapi/v1",
        (Market::UsdM, false) => "wss://testnet.binancefuture.com/ws-fapi/v1",
    }
}

/// Futures' user data stream. Spot's comes on the API connection.
fn private_url(mainnet: bool, listen_key: &str) -> String {
    match mainnet {
        true => format!("wss://fstream.binance.com/private/ws/{listen_key}"),
        false => format!("wss://fstream.binancefuture.com/private/ws/{listen_key}"),
    }
}

/// An API key and its Ed25519 private key.
pub struct Keys {
    api_key: String,
    signing: SigningKey,
}

impl Keys {
    /// The API key in `QUANTIKA_BINANCE_KEY`, and its private key from the PKCS#8 PEM file
    /// `QUANTIKA_BINANCE_SECRET_FILE` names.
    pub fn from_env() -> Result<Keys, String> {
        let (Ok(api_key), Ok(path)) = (std::env::var(KEY_VAR), std::env::var(SECRET_VAR)) else {
            return Err(format!(
                "orders at Binance need {KEY_VAR}, an API key, and {SECRET_VAR}, the file with \
                 its Ed25519 private key; --paper trades on the simulator instead"
            ));
        };
        let pem = std::fs::read_to_string(&path).map_err(|err| format!("{path}: {err}"))?;
        Keys::new(api_key, &pem)
    }

    pub fn new(api_key: String, pem: &str) -> Result<Keys, String> {
        let signing = SigningKey::from_pkcs8_pem(pem)
            .map_err(|_| "the secret isn't an Ed25519 private key in PKCS#8 PEM".to_owned())?;
        Ok(Keys { api_key, signing })
    }

    /// `payload`'s Ed25519 signature, in base64, as Binance takes it.
    fn sign(&self, payload: &str) -> String {
        Base64::encode_string(&self.signing.sign(payload.as_bytes()).to_bytes())
    }

    /// The logon request. What is signed is its parameters, sorted by name, as `a=1&b=2`.
    fn logon(&self, timestamp: i64) -> String {
        let payload = format!("apiKey={}&timestamp={timestamp}", self.api_key);
        let params = json!({
            "apiKey": self.api_key,
            "signature": self.sign(&payload),
            "timestamp": timestamp,
        });
        json!({"id": "logon", "method": "session.logon", "params": params}).to_string()
    }
}

/// The engine's side of a Binance connection: orders go out through it.
pub struct Binance {
    market: Market,
    requests: UnboundedSender<String>,
    /// This run's prefix of client order ids, which tells its orders from the account's others.
    tag: String,
    /// Binance's clock less ours, in milliseconds, as the logon found it.
    offset: Arc<AtomicI64>,
    shared: Arc<Mutex<Shared>>,
}

/// What the engine's side and the connection's share.
#[derive(Default)]
struct Shared {
    /// This run's orders that may still be open at Binance, and their symbols.
    open: HashMap<OrderId, String>,
    /// The account as each reconciliation read it, for the engine to take one per
    /// [`Event::Account`].
    accounts: VecDeque<Account>,
    /// The reconciliation under way, if one is.
    reconciling: Option<Reconciling>,
    /// How many reconciliations have started, which tells one's answers from another's.
    started: u32,
    /// Told when the first reconciliation is done, or the connection failed before.
    ready: Option<SyncSender<Result<(), String>>>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The client order id this run (`tag`) gives order `order`.
fn client_id(tag: &str, order: OrderId) -> String {
    format!("{tag}-{}", order.0)
}

impl Binance {
    /// Connects to `market`'s WebSocket API, logs on with `keys`, and sends what becomes of
    /// the orders of `instruments`, as the engine numbers them, into `events`. Returns once
    /// logged on and the account is read, so [`Event::Account`] comes first in `events`; after
    /// that it reconnects by itself.
    pub fn connect(
        market: Market,
        mainnet: bool,
        keys: Keys,
        instruments: Vec<Instrument>,
        events: Sender<Event>,
    ) -> Result<Binance, String> {
        let (requests, outbox) = tokio::sync::mpsc::unbounded_channel();
        let (ready, started) = mpsc::sync_channel(1);
        let tag = format!("qk{}", now() / MS);
        let offset = Arc::new(AtomicI64::new(0));
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            ..Shared::default()
        }));
        let session = Session {
            market,
            mainnet,
            keys,
            tag: tag.clone(),
            instruments,
            events,
            offset: Arc::clone(&offset),
            requests: requests.downgrade(),
            shared: Arc::clone(&shared),
        };
        thread::spawn(move || match ws::runtime() {
            Ok(runtime) => runtime.block_on(session.run(outbox)),
            Err(err) => session.fail(err),
        });
        started
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "Binance didn't log on and give the account in 30 seconds".to_owned())??;
        Ok(Binance {
            market,
            requests,
            tag,
            offset,
            shared,
        })
    }

    fn timestamp(&self) -> i64 {
        now() / MS + self.offset.load(Ordering::Relaxed)
    }

    fn client_id(&self, order: OrderId) -> String {
        client_id(&self.tag, order)
    }

    fn place(&self, order: &Order, instrument: &Instrument) -> String {
        let id = self.client_id(order.id);
        let mut params = json!({
            "symbol": instrument.symbol,
            "side": match order.side {
                Side::Buy => "BUY",
                Side::Sell => "SELL",
            },
            "quantity": order.qty.to_string(),
            "newClientOrderId": id,
            "newOrderRespType": "ACK",
            "timestamp": self.timestamp(),
        });
        match order.kind {
            OrderKind::Market => params["type"] = "MARKET".into(),
            OrderKind::Limit(price) => {
                params["type"] = "LIMIT".into();
                params["timeInForce"] = "GTC".into();
                params["price"] = price.to_string().into();
            }
            OrderKind::Stop(price) => {
                params["type"] = match self.market {
                    Market::Spot => "STOP_LOSS",
                    Market::UsdM => "STOP_MARKET",
                }
                .into();
                params["stopPrice"] = price.to_string().into();
            }
        }
        json!({"id": id, "method": "order.place", "params": params}).to_string()
    }

    fn cancel_request(&self, order: &Order, instrument: &Instrument) -> String {
        let id = self.client_id(order.id);
        let params = json!({
            "symbol": instrument.symbol,
            "origClientOrderId": id,
            "timestamp": self.timestamp(),
        });
        json!({"id": format!("cancel-{id}"), "method": "order.cancel", "params": params})
            .to_string()
    }
}

// A closed channel means the connection's thread has ended, which it says itself.
impl Venue for Binance {
    fn submit(&mut self, order: &Order, instrument: &Instrument) {
        lock(&self.shared)
            .open
            .insert(order.id, instrument.symbol.clone());
        let _ = self.requests.send(self.place(order, instrument));
    }

    fn cancel(&mut self, order: &Order, instrument: &Instrument) {
        let _ = self.requests.send(self.cancel_request(order, instrument));
    }

    fn account(&mut self) -> Option<Account> {
        lock(&self.shared).accounts.pop_front()
    }
}

/// The connection's side, on its own thread.
struct Session {
    market: Market,
    mainnet: bool,
    keys: Keys,
    tag: String,
    instruments: Vec<Instrument>,
    events: Sender<Event>,
    offset: Arc<AtomicI64>,
    /// For the futures user data stream to ask for a new key and read the account. Weak, so
    /// the session ends when the engine lets go of [`Binance`].
    requests: WeakUnboundedSender<String>,
    shared: Arc<Mutex<Shared>>,
}

impl Session {
    async fn run(self, mut outbox: UnboundedReceiver<String>) {
        let session = Arc::new(self);
        let (mut first, mut private) = (true, None);
        loop {
            match session.open().await {
                Ok(socket) => {
                    if !std::mem::take(&mut first) {
                        note("binance: reconnected".into());
                    }
                    if !session.serve(socket, &mut outbox, &mut private).await {
                        return; // The engine is done with it.
                    }
                }
                Err(err) if lock(&session.shared).ready.is_some() => return session.fail(err),
                Err(err) => note(format!("binance: {err}")),
            }
            note("binance: reconnecting".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Tells [`Binance::connect`] why it failed, while it waits.
    fn fail(&self, why: String) {
        if let Some(ready) = lock(&self.shared).ready.take() {
            let _ = ready.send(Err(why));
        }
    }

    /// Connects, logs on, and asks for the account's order updates; on spot, whose updates come
    /// on this connection, then reads the account.
    async fn open(&self) -> Result<Socket, String> {
        let fail = |err: &dyn std::fmt::Display| format!("Binance: {err}");
        let url = api_url(self.market, self.mainnet);
        let mut socket = ws::connect(url).await.map_err(|err| fail(&err))?;
        let logon = Message::text(self.keys.logon(now() / MS));
        socket.send(logon).await.map_err(|err| fail(&err))?;
        let answer = loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => break text,
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(fail(&err)),
                None => return Err(fail(&"closed the connection at logon")),
            }
        };
        let answer: Value = serde_json::from_str(&answer).unwrap_or_default();
        if answer["status"] != 200 {
            let why = answer["error"]["msg"].as_str().unwrap_or("no reason given");
            return Err(format!("Binance turned the logon down: {why}"));
        }
        if let Some(server) = answer["result"]["serverTime"].as_i64() {
            self.offset.store(server - now() / MS, Ordering::Relaxed);
        }
        let mut requests = vec![
            match self.market {
                Market::Spot => json!({"id": "subscribe", "method": "userDataStream.subscribe"}),
                Market::UsdM => self.listen(),
            }
            .to_string(),
        ];
        // Futures' updates come on a stream of their own, which reads the account once open.
        if self.market == Market::Spot {
            requests.extend(self.reconcile());
        }
        for request in requests {
            let sent = socket.send(Message::text(request)).await;
            sent.map_err(|err| fail(&err))?;
        }
        Ok(socket)
    }

    /// Asks for a futures listen key, whose answer starts its user data stream.
    fn listen(&self) -> Value {
        let params = json!({"apiKey": self.keys.api_key});
        json!({"id": "listen", "method": "userDataStream.start", "params": params})
    }

    /// Passes the engine's requests on and Binance's answers back. False once the engine is
    /// gone, true when the connection drops.
    async fn serve(
        self: &Arc<Self>,
        mut socket: Socket,
        outbox: &mut UnboundedReceiver<String>,
        private: &mut Option<JoinHandle<()>>,
    ) -> bool {
        // A futures listen key lasts an hour unless it's kept alive.
        let mut keepalive = tokio::time::interval(Duration::from_secs(30 * 60));
        keepalive.tick().await; // The first tick is now.
        loop {
            tokio::select! {
                request = outbox.recv() => {
                    let Some(request) = request else { return false };
                    if let Err(err) = socket.send(Message::text(request.clone())).await {
                        let id: Value = serde_json::from_str(&request).unwrap_or_default();
                        self.refused(id["id"].as_str().unwrap_or(""), &err.to_string());
                        return true;
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => self.answer(&text, private),
                    Some(Ok(_)) => {} // Pings, which tungstenite answers.
                    Some(Err(err)) => {
                        note(format!("binance: {err}"));
                        return true;
                    }
                    None => return true,
                },
                _ = keepalive.tick(), if self.market == Market::UsdM => {
                    let params = json!({"apiKey": self.keys.api_key});
                    let ping = json!({"id": "ping", "method": "userDataStream.ping", "params": params});
                    if socket.send(Message::text(ping.to_string())).await.is_err() {
                        return true;
                    }
                }
            }
        }
    }

    fn answer(self: &Arc<Self>, text: &str, private: &mut Option<JoinHandle<()>>) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if message["event"].is_object() {
            return self.report(&message["event"]); // Spot's user data.
        }
        let id = message["id"].as_str().unwrap_or("");
        if self.reconciled(id, &message) {
            return;
        }
        if message["status"] != 200 {
            let why = message["error"]["msg"]
                .as_str()
                .unwrap_or("no reason given");
            return self.refused(id, why);
        }
        if let Some(key) = message["result"]["listenKey"].as_str() {
            if let Some(old) = private.take() {
                old.abort();
            }
            *private = Some(tokio::spawn(Arc::clone(self).private(key.to_owned())));
        }
    }

    /// Says why Binance turned request `id` down, and closes its order if it placed one.
    fn refused(&self, id: &str, why: &str) {
        match order_of(&self.tag, id) {
            Some(order) => {
                note(format!("binance: order {} refused: {why}", order.0));
                self.emit([Event::Closed { order, ts: now() }]);
            }
            None => note(format!("binance: {id}: {why}")),
        }
    }

    fn report(&self, update: &Value) {
        let quote = self.instruments.first().map_or("", |i| i.currency.as_str());
        let transfer = transfer(update, quote);
        self.emit(
            updates(update, &self.tag, &self.instruments)
                .into_iter()
                .chain(transfer),
        );
    }

    /// Sends `events` to the engine, or holds them back while the account is being read.
    fn emit(&self, events: impl IntoIterator<Item = Event>) {
        let mut shared = lock(&self.shared);
        for event in events {
            if let Some(reconciling) = &mut shared.reconciling {
                reconciling.held_back.push(event);
                continue;
            }
            self.send(&mut shared, event);
        }
    }

    fn send(&self, shared: &mut Shared, event: Event) {
        if let Event::Closed { order, .. } = event {
            shared.open.remove(&order);
        }
        let _ = self.events.send(event);
    }

    /// Starts reading the account: its cash and positions, and what became of this run's open
    /// orders. Order updates are held back until it's done. Returns the requests, to go out
    /// after any already queued, so they're about the orders those place.
    fn reconcile(&self) -> Vec<String> {
        let mut shared = lock(&self.shared);
        shared.started += 1;
        let (n, timestamp) = (
            shared.started,
            now() / MS + self.offset.load(Ordering::Relaxed),
        );
        let mut requests = Vec::new();
        let mut ask = |what: String, method: &str, mut params: Value| {
            params["timestamp"] = timestamp.into();
            let id = format!("sync{n}-{what}");
            requests.push(json!({"id": id, "method": method, "params": params}).to_string());
            what
        };
        let mut waiting = match self.market {
            Market::Spot => vec![ask(
                "account".into(),
                "account.status",
                json!({"omitZeroBalances": true}),
            )],
            Market::UsdM => vec![
                ask("balance".into(), "v2/account.balance", json!({})),
                ask("positions".into(), "v2/account.position", json!({})),
            ],
        };
        for (order, symbol) in &shared.open {
            let client = client_id(&self.tag, *order);
            let params = json!({"symbol": symbol, "origClientOrderId": client});
            waiting.push(ask(format!("status-{client}"), "order.status", params));
        }
        // An unfinished one's updates are still owed to the engine.
        let held_back = (shared.reconciling.take()).map_or_else(Vec::new, |r| r.held_back);
        shared.reconciling = Some(Reconciling {
            waiting,
            held: vec![(0.0, None); self.instruments.len()],
            held_back,
            ..Reconciling::default()
        });
        requests
    }

    /// Takes `message`, the answer to request `id`, if the reconciliation under way waits for
    /// it, and finishes the reconciliation with the last.
    fn reconciled(&self, id: &str, message: &Value) -> bool {
        let mut shared = lock(&self.shared);
        let prefix = format!("sync{}-", shared.started);
        let (Some(what), Some(reconciling)) = (id.strip_prefix(&prefix), &mut shared.reconciling)
        else {
            return false;
        };
        let Some(at) = reconciling.waiting.iter().position(|w| w == what) else {
            return false;
        };
        reconciling.waiting.swap_remove(at);
        let ok = message["status"] == 200;
        let taken = match what.strip_prefix("status-") {
            Some(client) => {
                let order = order_of(&self.tag, client);
                reconciling.order_status(order, ok, message);
                Ok(())
            }
            None if ok => reconciling.take(what, &message["result"], &self.instruments),
            None => Err(message["error"]["msg"]
                .as_str()
                .unwrap_or("no reason given")
                .to_owned()),
        };
        let done = reconciling.waiting.is_empty();
        let Some(reconciling) = shared.reconciling.take_if(|_| taken.is_err() || done) else {
            return true;
        };
        if let Err(why) = taken {
            // Without the account, the held updates are all there is.
            for event in reconciling.held_back {
                self.send(&mut shared, event);
            }
            match shared.ready.take() {
                Some(ready) => drop(ready.send(Err(format!("Binance: {why}")))),
                None => note(format!(
                    "binance: couldn't read the account: {why}. Order updates missed while \
                     reconnecting aren't recovered"
                )),
            }
            return true;
        }
        let account = reconciling.account(&self.instruments);
        note(reconciling.said(&account, &self.instruments));
        for (order, left) in &account.orders {
            if left.0 <= 0 {
                shared.open.remove(order);
            }
        }
        shared.accounts.push_back(account);
        // Fills and transfers up to the account's last update are in it already. Those
        // transfers go first even so, for the run to know that money came from outside.
        let as_of = reconciling.as_of;
        let (transferred, rest): (Vec<Event>, Vec<Event>) = (reconciling.held_back.into_iter())
            .partition(|event| matches!(event, Event::Transfer { ts, .. } if *ts <= as_of));
        for event in transferred {
            self.send(&mut shared, event);
        }
        let _ = self.events.send(Event::Account { ts: now() });
        for event in rest {
            if !matches!(event, Event::Fill(fill) if fill.ts <= as_of) {
                self.send(&mut shared, event);
            }
        }
        if let Some(ready) = shared.ready.take() {
            let _ = ready.send(Ok(()));
        }
        true
    }

    /// Futures' user data stream, on a connection of its own, until its key expires.
    async fn private(self: Arc<Self>, key: String) {
        let url = private_url(self.mainnet, &key);
        loop {
            match ws::connect(&url).await {
                Ok(mut socket) => {
                    // Updates come from here on: what was missed before is in the account.
                    if let Some(requests) = self.requests.upgrade() {
                        for request in self.reconcile() {
                            let _ = requests.send(request);
                        }
                    }
                    while let Some(message) = socket.next().await {
                        let text = match message {
                            Ok(Message::Text(text)) => text,
                            Ok(_) => continue,
                            Err(err) => {
                                note(format!("binance user data: {err}"));
                                break;
                            }
                        };
                        let update: Value = serde_json::from_str(&text).unwrap_or_default();
                        match update["e"].as_str() {
                            Some("ORDER_TRADE_UPDATE") => self.report(&update["o"]),
                            Some("ACCOUNT_UPDATE") => self.report(&update),
                            Some("listenKeyExpired") => {
                                if let Some(requests) = self.requests.upgrade() {
                                    let _ = requests.send(self.listen().to_string());
                                }
                                return; // The new key's answer starts a new stream.
                            }
                            _ => {}
                        }
                    }
                }
                Err(err) => note(format!("binance user data: {err}")),
            }
            note("binance user data: reconnecting".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// A reading of the account under way: what its answers have said so far.
#[derive(Default)]
struct Reconciling {
    /// The requests still unanswered: `account`, `balance`, `positions` or `status-` and an
    /// order's client id.
    waiting: Vec<String>,
    /// The account's cash in the quote currency: spot's balance, or futures' wallet.
    wallet: f64,
    /// Each instrument's position, and its entry price if Binance keeps one, by engine id.
    held: Vec<(f64, Option<f64>)>,
    /// The time of the latest change the answers show: fills up to it are in them.
    as_of: Ts,
    /// What is left of each order asked after, and when Binance last changed it.
    left: Vec<(OrderId, Qty, Ts)>,
    /// Order updates that came meanwhile, held back until the account is in.
    held_back: Vec<Event>,
}

impl Reconciling {
    /// Takes the `result` of request `what`: spot's account, or futures' balances or positions.
    /// The run's instruments are all priced in one currency.
    fn take(
        &mut self,
        what: &str,
        result: &Value,
        instruments: &[Instrument],
    ) -> Result<(), String> {
        let number = |value: &Value| value.as_str().and_then(|s| s.parse::<f64>().ok());
        let quote = instruments.first().map_or("", |i| i.currency.as_str());
        let seen = |ms: &Value| ms.as_i64().map_or(0, |ms| ms * MS);
        match what {
            "account" => {
                let balances = result["balances"].as_array().ok_or("no balances")?;
                let total = |asset: &str| {
                    let found = balances.iter().find(|b| b["asset"] == asset);
                    found.map_or(0.0, |b| {
                        number(&b["free"]).unwrap_or(0.0) + number(&b["locked"]).unwrap_or(0.0)
                    })
                };
                self.wallet = total(quote);
                for (held, instrument) in self.held.iter_mut().zip(instruments) {
                    let base = instrument.symbol.strip_suffix(quote).unwrap_or_default();
                    *held = (total(base), None);
                }
                self.as_of = self.as_of.max(seen(&result["updateTime"]));
            }
            "balance" => {
                let all = result.as_array().ok_or("no balances")?;
                if let Some(balance) = all.iter().find(|b| b["asset"] == quote) {
                    self.wallet = number(&balance["balance"]).ok_or("a balance without one")?;
                    self.as_of = self.as_of.max(seen(&balance["updateTime"]));
                }
            }
            "positions" => {
                for position in result.as_array().ok_or("no positions")? {
                    let Some(i) = instruments
                        .iter()
                        .position(|i| position["symbol"] == i.symbol.as_str())
                    else {
                        continue; // Not this run's.
                    };
                    let qty = number(&position["positionAmt"]).unwrap_or(0.0);
                    if position["positionSide"] != "BOTH" {
                        if qty != 0.0 {
                            return Err(format!(
                                "{} is held in hedge mode, which runs don't trade: switch the \
                                 account to one-way mode",
                                instruments[i].symbol
                            ));
                        }
                        continue;
                    }
                    let entry = number(&position["entryPrice"]);
                    if qty != 0.0 && entry.is_none() {
                        return Err(format!("no entry price for {}", instruments[i].symbol));
                    }
                    self.held[i] = (qty, entry);
                    self.as_of = self.as_of.max(seen(&position["updateTime"]));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Takes what an order status request says of `order`: what is left of it, which is
    /// nothing if it left the book, or if Binance doesn't know it, as when the connection
    /// dropped before the order reached it.
    fn order_status(&mut self, order: Option<OrderId>, ok: bool, message: &Value) {
        let Some(order) = order else {
            return;
        };
        let result = &message["result"];
        let qty = |field: &str| Some(Qty::from_f64(result[field].as_str()?.parse().ok()?));
        let left = match ok {
            true if DONE.iter().any(|status| result["status"] == *status) => Qty::ZERO,
            true => match (qty("origQty"), qty("executedQty")) {
                (Some(ordered), Some(filled)) => ordered - filled,
                _ => return, // The engine's own count stands.
            },
            false if message["error"]["code"] == NO_SUCH_ORDER => Qty::ZERO,
            false => {
                let why = message["error"]["msg"]
                    .as_str()
                    .unwrap_or("no reason given");
                return note(format!("binance: order {}'s status: {why}", order.0));
            }
        };
        let changed = result["updateTime"].as_i64().map_or(0, |ms| ms * MS);
        self.left.push((order, left, changed));
    }

    /// The account, as the engine counts it: its cash less what its positions cost, so that
    /// with them at their last prices it makes the account's equity. Spot's holdings cost
    /// nothing so: their cash is apart.
    fn account(&self, instruments: &[Instrument]) -> Account {
        let cost: f64 = (self.held.iter().zip(instruments))
            .map(|((qty, entry), i)| qty * entry.unwrap_or(0.0) * i.multiplier as f64)
            .sum();
        Account {
            cash: Money::from_f64(self.wallet - cost),
            held: (self.held.iter().zip(instruments))
                .map(|((qty, entry), i)| (i.id, Qty::from_f64(*qty), entry.map(Price::from_f64)))
                .collect(),
            orders: self.orders(),
        }
    }

    /// What is left of each order asked after, as the engine is to count it. A fill that came
    /// meanwhile is in the order's status if no later than its last change there, and reaches
    /// the engine only if later than `as_of`: what is left counts it once either way.
    fn orders(&self) -> Vec<(OrderId, Qty)> {
        let fills = || {
            self.held_back.iter().filter_map(|event| match event {
                Event::Fill(fill) => Some(fill),
                _ => None,
            })
        };
        (self.left.iter())
            .map(|&(order, mut left, changed)| {
                // A closed one has nothing left, whatever came meanwhile.
                if left.0 > 0 {
                    for fill in fills().filter(|fill| fill.order == order) {
                        match (fill.ts <= changed, fill.ts <= self.as_of) {
                            (true, false) => left += fill.qty, // Taken off twice otherwise.
                            (false, true) => left -= fill.qty, // Never taken off otherwise.
                            _ => {}
                        }
                    }
                }
                (order, left.max(Qty::ZERO))
            })
            .collect()
    }

    /// What the account holds, to say: `binance: the account holds 1,000.00 USDT and BTCUSDT
    /// 0.5 at 50000`.
    fn said(&self, account: &Account, instruments: &[Instrument]) -> String {
        let quote = instruments.first().map_or("", |i| i.currency.as_str());
        let mut said = format!("binance: the account holds {:.2} {quote}", self.wallet);
        for (id, qty, entry) in &account.held {
            if !qty.is_zero() {
                said += &format!(" and {} {qty}", instruments[id.index()].symbol);
                if let Some(entry) = entry {
                    said += &format!(" at {entry}");
                }
            }
        }
        let closed = account
            .orders
            .iter()
            .filter(|(_, left)| left.0 <= 0)
            .count();
        if closed > 0 {
            said += &format!("; {closed} order(s) closed while away");
        }
        said
    }
}

/// The order a client order id names, if this run (`tag`) placed it.
fn order_of(tag: &str, client_id: &str) -> Option<OrderId> {
    let number = client_id.strip_prefix(tag)?.strip_prefix('-')?;
    number.parse().ok().map(OrderId)
}

/// The fill and the closing an order update brings, if the order is this run's. Spot's
/// executionReport and futures' ORDER_TRADE_UPDATE name these fields alike.
fn updates(update: &Value, tag: &str, instruments: &[Instrument]) -> Vec<Event> {
    // A spot cancel is an order of its own, c, and the one it cancels is C.
    let client_id = [&update["C"], &update["c"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|id| !id.is_empty());
    let order = client_id.and_then(|id| order_of(tag, id));
    let instrument = instruments
        .iter()
        .find(|i| update["s"] == i.symbol.as_str());
    let (Some(order), Some(instrument), Some(ms)) = (order, instrument, update["T"].as_i64())
    else {
        return Vec::new();
    };
    let ts = ms * MS;
    let mut events = Vec::new();
    if update["x"] == "TRADE"
        && let Some(fill) = fill(update, order, instrument, ts)
    {
        events.push(Event::Fill(fill));
    }
    if DONE.iter().any(|status| update["X"] == *status) {
        events.push(Event::Closed { order, ts });
    }
    events
}

/// The money a balance update moved into the account, in `quote`, if it came from outside the
/// run: spot's balanceUpdate, for deposits, withdrawals and transfers between wallets, or
/// futures' ACCOUNT_UPDATE for one of [`TRANSFERS`], whose `bc` leaves trading out.
fn transfer(update: &Value, quote: &str) -> Option<Event> {
    let number = |value: &Value| value.as_str()?.parse::<f64>().ok();
    let amount = match update["e"].as_str()? {
        "balanceUpdate" if update["a"] == quote => number(&update["d"])?,
        "ACCOUNT_UPDATE" if TRANSFERS.iter().any(|m| update["a"]["m"] == *m) => {
            let balances = update["a"]["B"].as_array()?;
            number(&balances.iter().find(|b| b["a"] == quote)?["bc"])?
        }
        _ => return None,
    };
    Some(Event::Transfer {
        ts: update["T"].as_i64()? * MS,
        amount: Money::from_f64(amount),
    })
}

/// A trade's fill, with its fee in the instrument's currency. When Binance took the fee in the
/// asset bought, the fill is for what was left of it, as that is what the account holds.
fn fill(update: &Value, order: OrderId, instrument: &Instrument, ts: Ts) -> Option<Fill> {
    let number = |field: &str| update[field].as_str()?.parse::<f64>().ok();
    let side = match update["S"].as_str()? {
        "BUY" => Side::Buy,
        "SELL" => Side::Sell,
        _ => return None,
    };
    let price = Price::from_f64(number("L")?);
    let mut qty = Qty::from_f64(number("l")?);
    let commission = Qty::from_f64(number("n").unwrap_or(0.0));
    let asset = update["N"].as_str().unwrap_or("");
    let base = instrument.symbol.strip_suffix(instrument.currency.as_str());
    let fee = if commission.is_zero() || asset == instrument.currency {
        Money(commission.0.into()) // Both count 1e-9ths.
    } else if side == Side::Buy && base == Some(asset) {
        qty -= commission;
        notional(price, commission, 1)
    } else {
        note(format!(
            "binance: a fee of {commission} {asset} isn't counted"
        ));
        Money::ZERO
    };
    Some(Fill {
        order,
        inst: instrument.id,
        ts,
        side,
        price,
        qty,
        fee,
    })
}

#[cfg(test)]
mod tests {
    use quantika_core::{AssetClass, InstrumentId};

    use super::*;

    /// RFC 8032's first test key.
    const PEM: &str = "-----BEGIN PRIVATE KEY-----
MC4CAQAwBQYDK2VwBCIEIJ1hsZ3v/VpguoRK9JLsLMREScVpezJpGXA7rAMcrn9g
-----END PRIVATE KEY-----";

    fn btc() -> Instrument {
        Instrument {
            id: InstrumentId(2),
            symbol: "BTCUSDT".into(),
            venue: "binance".into(),
            asset_class: AssetClass::Crypto,
            currency: "USDT".into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(0.00001),
            multiplier: 1,
            name: "BTC/USDT".into(),
        }
    }

    #[test]
    fn signs_as_rfc_8032_says() {
        let keys = Keys::new("key".into(), PEM).unwrap();
        // RFC 8032 7.1, test 1: the empty message.
        assert_eq!(
            keys.sign(""),
            "5VZDAMNgrHKQhuLMgG6CioSHfx645dl02HPgZSJJAVVfuIIVkKM7rMYeOXAc+bRr0lv18FlbviRlUUFDjnoQCw=="
        );
        let logon: Value = serde_json::from_str(&keys.logon(1_700_000_000_000)).unwrap();
        assert_eq!(logon["method"], "session.logon");
        assert_eq!(
            logon["params"]["signature"],
            keys.sign("apiKey=key&timestamp=1700000000000")
        );
        assert!(Keys::new("key".into(), "not a key").is_err());
    }

    #[test]
    fn orders_go_out_with_this_runs_ids() {
        let (requests, _outbox) = tokio::sync::mpsc::unbounded_channel();
        let venue = |market| Binance {
            market,
            requests: requests.clone(),
            tag: "qk7".into(),
            offset: Arc::new(AtomicI64::new(0)),
            shared: Arc::default(),
        };
        let order = Order {
            id: OrderId(12),
            inst: InstrumentId(2),
            side: Side::Sell,
            qty: Qty::from_f64(0.0015),
            kind: OrderKind::Limit(Price::from_f64(50_000.5)),
            ts: 0,
        };
        let placed: Value =
            serde_json::from_str(&venue(Market::Spot).place(&order, &btc())).unwrap();
        let params = &placed["params"];
        assert_eq!(placed["id"], "qk7-12");
        assert_eq!(
            (
                &params["type"],
                &params["side"],
                &params["quantity"],
                &params["price"]
            ),
            (
                &json!("LIMIT"),
                &json!("SELL"),
                &json!("0.0015"),
                &json!("50000.5")
            )
        );
        let stop = Order {
            kind: OrderKind::Stop(Price::from_f64(49_000.0)),
            ..order
        };
        let placed: Value =
            serde_json::from_str(&venue(Market::UsdM).place(&stop, &btc())).unwrap();
        assert_eq!(
            (&placed["params"]["type"], &placed["params"]["stopPrice"]),
            (&json!("STOP_MARKET"), &json!("49000"))
        );
        let cancel: Value =
            serde_json::from_str(&venue(Market::Spot).cancel_request(&order, &btc())).unwrap();
        assert_eq!(cancel["params"]["origClientOrderId"], "qk7-12");
        assert_eq!(order_of("qk7", "qk7-12"), Some(OrderId(12)));
        assert_eq!(order_of("qk7", "qk8-12"), None, "another run's");
        assert_eq!(order_of("qk7", "web_abc"), None, "placed by hand");
    }

    /// A session on `market`, the events it sends, and what it tells `connect`.
    fn session(
        market: Market,
    ) -> (
        Arc<Session>,
        mpsc::Receiver<Event>,
        mpsc::Receiver<Result<(), String>>,
    ) {
        let (events, received) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let (requests, _) = tokio::sync::mpsc::unbounded_channel::<String>();
        let session = Session {
            market,
            mainnet: false,
            keys: Keys::new("key".into(), PEM).unwrap(),
            tag: "qk7".into(),
            instruments: vec![Instrument {
                id: InstrumentId(0),
                ..btc()
            }],
            events,
            offset: Arc::new(AtomicI64::new(0)),
            requests: requests.downgrade(),
            shared: Arc::new(Mutex::new(Shared {
                ready: Some(ready),
                ..Shared::default()
            })),
        };
        (Arc::new(session), received, started)
    }

    #[test]
    fn a_run_takes_the_spot_account_and_the_updates_it_lacks() {
        let (session, events, started) = session(Market::Spot);
        lock(&session.shared)
            .open
            .insert(OrderId(3), "BTCUSDT".into());
        let requests: Vec<Value> = (session.reconcile().iter())
            .map(|request| serde_json::from_str(request).unwrap())
            .collect();
        assert_eq!(
            (&requests[0]["id"], &requests[0]["method"]),
            (&json!("sync1-account"), &json!("account.status"))
        );
        assert_eq!(requests[0]["params"]["omitZeroBalances"], true);
        assert_eq!(
            (
                &requests[1]["id"],
                &requests[1]["params"]["origClientOrderId"]
            ),
            (&json!("sync1-status-qk7-3"), &json!("qk7-3"))
        );

        // Two fills come while it reads: the account has the first, not the second.
        let fill = |ms: i64| {
            json!({"e":"executionReport","s":"BTCUSDT","c":"qk7-3","C":"","S":"BUY","x":"TRADE",
                "X":"PARTIALLY_FILLED","l":"0.1","L":"50000","n":"0","N":"USDT","T":ms})
        };
        session.report(&fill(1_000));
        session.report(&fill(3_000));
        assert!(events.try_recv().is_err(), "held back");

        let answer = |message: Value| session.answer(&message.to_string(), &mut None);
        answer(json!({"id":"sync0-account","status":200,"result":{}})); // An earlier one's.
        answer(
            json!({"id":"sync1-account","status":200,"result":{"updateTime":2_000,
            "balances":[{"asset":"BTC","free":"0.25","locked":"0"},
                {"asset":"USDT","free":"1000.5","locked":"500"}]}}),
        );
        assert!(events.try_recv().is_err(), "still asking after order 3");
        answer(json!({"id":"sync1-status-qk7-3","status":400,
            "error":{"code":-2013,"msg":"Order does not exist."}}));

        let sent: Vec<Event> = events.try_iter().collect();
        let [Event::Account { .. }, Event::Fill(late)] = sent[..] else {
            panic!("{sent:?}")
        };
        assert_eq!(late.ts, 3_000 * MS);
        let shared = lock(&session.shared);
        assert_eq!(
            shared.accounts.front(),
            Some(&Account {
                cash: Money::from_f64(1_500.5),
                held: vec![(InstrumentId(0), Qty::from_f64(0.25), None)],
                orders: vec![(OrderId(3), Qty::ZERO)],
            })
        );
        assert!(shared.open.is_empty() && shared.reconciling.is_none());
        assert_eq!(started.try_recv(), Ok(Ok(())));
    }

    #[test]
    fn orders_filled_while_away_and_money_moved_meanwhile_count_once() {
        let (session, events, _) = session(Market::Spot);
        for order in [3, 5] {
            lock(&session.shared)
                .open
                .insert(OrderId(order), "BTCUSDT".into());
        }
        session.reconcile();
        // While it reads: a fill of 3 after the account's last change, but in 3's status; one
        // of 5 in the account, but after 5's status was read; and money moved, before the
        // account's last change and after.
        let fill = |order: u64, qty: &str, ms: i64| {
            json!({"e":"executionReport","s":"BTCUSDT","c":format!("qk7-{order}"),"C":"",
                "S":"BUY","x":"TRADE","X":"PARTIALLY_FILLED","l":qty,"L":"50000","n":"0",
                "N":"USDT","T":ms})
        };
        session.report(&fill(3, "0.1", 2_500));
        session.report(&fill(5, "0.2", 1_500));
        let moved = |d: &str, ms: i64| json!({"e":"balanceUpdate","a":"USDT","d":d,"T":ms});
        session.report(&moved("-100", 1_800));
        session.report(&moved("50", 2_600));
        session.report(&json!({"e":"balanceUpdate","a":"BTC","d":"1","T":1_900}));

        let answer = |message: Value| session.answer(&message.to_string(), &mut None);
        answer(
            json!({"id":"sync1-account","status":200,"result":{"updateTime":2_000,
            "balances":[{"asset":"USDT","free":"900","locked":"0"}]}}),
        );
        let status = |order: u64, filled: &str, ms: i64| {
            json!({"id":format!("sync1-status-qk7-{order}"),"status":200,"result":{
                "status":"PARTIALLY_FILLED","origQty":"1.00000000","executedQty":filled,
                "updateTime":ms}})
        };
        answer(status(3, "0.40000000", 3_000));
        answer(status(5, "0.00000000", 1_000));

        let sent: Vec<Event> = events.try_iter().collect();
        let moved_in = |amount: f64, ms: i64| Event::Transfer {
            ts: ms * MS,
            amount: Money::from_f64(amount),
        };
        let [first, Event::Account { .. }, Event::Fill(late), last] = sent[..] else {
            panic!("{sent:?}")
        };
        assert_eq!(
            (first, late.order, last),
            (moved_in(-100.0, 1_800), OrderId(3), moved_in(50.0, 2_600))
        );
        // 3: 0.6 left by its status, and the fill still to come takes it there.
        // 5: 1 left by its status, less the fill the engine won't get.
        let shared = lock(&session.shared);
        assert_eq!(
            shared.accounts.front().unwrap().orders,
            [
                (OrderId(3), Qty::from_f64(0.7)),
                (OrderId(5), Qty::from_f64(0.8))
            ]
        );
        assert_eq!(shared.open.len(), 2, "both still open");

        // Futures: deposits and withdrawals, not trading or funding.
        let update = |m: &str| {
            json!({"e":"ACCOUNT_UPDATE","T":1_679_974_782_150_i64,"E":1_679_974_782_155_i64,
                "a":{"m":m,"P":[],"B":[{"a":"USDT","wb":"685.31478079","cw":"677.17212454",
                "bc":"0.00258637"}]}})
        };
        assert_eq!(
            transfer(&update("ADMIN_DEPOSIT"), "USDT"),
            Some(Event::Transfer {
                ts: 1_679_974_782_150 * MS,
                amount: Money::from_f64(0.00258637)
            })
        );
        assert_eq!(transfer(&update("FUNDING_FEE"), "USDT"), None);
        assert_eq!(transfer(&update("DEPOSIT"), "BUSD"), None);
    }

    #[test]
    fn futures_cash_is_the_wallet_less_what_positions_cost() {
        let (session, events, started) = session(Market::UsdM);
        let ids: Vec<String> = (session.reconcile().iter())
            .map(|request| serde_json::from_str::<Value>(request).unwrap()["method"].to_string())
            .collect();
        assert_eq!(ids, ["\"v2/account.balance\"", "\"v2/account.position\""]);
        let answer = |message: Value| session.answer(&message.to_string(), &mut None);
        answer(json!({"id":"sync1-balance","status":200,"result":[
            {"asset":"BNB","balance":"1","updateTime":9},
            {"asset":"USDT","balance":"10000","crossWalletBalance":"10000","updateTime":5}]}));
        answer(json!({"id":"sync1-positions","status":200,"result":[
            {"symbol":"ETHUSDT","positionSide":"BOTH","positionAmt":"3","entryPrice":"2000"},
            {"symbol":"BTCUSDT","positionSide":"BOTH","positionAmt":"-0.5","entryPrice":"50000",
                "updateTime":7}]}));
        assert!(matches!(events.try_recv(), Ok(Event::Account { .. })));
        let account = lock(&session.shared).accounts.pop_front().unwrap();
        // Short 0.5 from 50,000: at 49,000 it makes 500 on the wallet's 10,000.
        assert_eq!(account.cash, Money::from_f64(35_000.0));
        assert_eq!(
            account.held,
            [(
                InstrumentId(0),
                Qty::from_f64(-0.5),
                Some(Price::from_f64(50_000.0))
            )]
        );
        assert_eq!(started.try_recv(), Ok(Ok(())));

        // Later, a reading that fails lets the updates it held through as they are.
        session.reconcile();
        session.report(&json!({"s":"BTCUSDT","c":"qk7-5","S":"BUY","x":"TRADE",
            "X":"FILLED","l":"0.5","L":"49000","n":"0","N":"USDT","T":1}));
        answer(json!({"id":"sync2-balance","status":400,"error":{"msg":"Too many requests"}}));
        let sent: Vec<Event> = events.try_iter().collect();
        assert!(
            matches!(sent[..], [Event::Fill(_), Event::Closed { .. }]),
            "{sent:?}"
        );
        assert!(lock(&session.shared).reconciling.is_none());

        let hedged = json!([{"symbol":"BTCUSDT","positionSide":"LONG","positionAmt":"1"}]);
        let mut reading = Reconciling {
            held: vec![(0.0, None)],
            ..Reconciling::default()
        };
        let instruments = [btc()];
        assert!(reading.take("positions", &hedged, &instruments).is_err());
    }

    #[test]
    fn a_spot_buy_charged_in_btc_fills_for_what_is_left() {
        let report = json!({"e":"executionReport","s":"BTCUSDT","c":"qk7-3","C":"","S":"BUY",
            "o":"MARKET","x":"TRADE","X":"FILLED","l":"0.00200000","L":"50000.00000000",
            "n":"0.00000200","N":"BTC","T":1_700_000_000_123_i64});
        let events = updates(&report, "qk7", &[btc()]);
        let [Event::Fill(fill), Event::Closed { order, ts }] = events[..] else {
            panic!("{events:?}")
        };
        assert_eq!(
            (fill.order, fill.inst, order),
            (OrderId(3), InstrumentId(2), OrderId(3))
        );
        assert_eq!(fill.qty, Qty::from_f64(0.001998));
        assert_eq!(fill.fee, Money::from_f64(0.1), "0.000002 BTC at 50,000");
        assert_eq!(ts, 1_700_000_000_123 * MS);
    }

    #[test]
    fn cancels_and_futures_updates_close_their_orders() {
        // A spot cancel: c is the cancel's own id, C the order it canceled.
        let cancel = json!({"e":"executionReport","s":"BTCUSDT","c":"web_x","C":"qk7-4","S":"SELL",
            "x":"CANCELED","X":"CANCELED","l":"0","L":"0","n":"0","T":5});
        assert_eq!(
            updates(&cancel, "qk7", &[btc()]),
            [Event::Closed {
                order: OrderId(4),
                ts: 5 * MS
            }]
        );
        // Futures' ORDER_TRADE_UPDATE "o", partly filled, with its fee in USDT.
        let partial = json!({"s":"BTCUSDT","c":"qk7-5","S":"SELL","o":"LIMIT","x":"TRADE",
            "X":"PARTIALLY_FILLED","l":"0.010","L":"47915.70","n":"0.19166280","N":"USDT","T":6});
        let events = updates(&partial, "qk7", &[btc()]);
        let [Event::Fill(fill)] = events[..] else {
            panic!("{events:?}")
        };
        assert_eq!((fill.side, fill.qty), (Side::Sell, Qty::from_f64(0.01)));
        assert_eq!(fill.fee, Money::from_f64(0.1916628));
        let theirs = json!({"s":"BTCUSDT","c":"web_y","X":"FILLED","x":"TRADE","T":7});
        assert!(updates(&theirs, "qk7", &[btc()]).is_empty());
    }
}
