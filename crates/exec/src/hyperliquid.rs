//! Hyperliquid order entry, perpetuals, over its WebSocket API. Orders are actions signed with
//! the account's key, or an API wallet's it approved, and posted on one connection, which also
//! brings back what becomes of them as [`Event::Fill`] and [`Event::Closed`]. The testnet unless
//! mainnet is asked for.
//!
//! A run takes the account as it is, as at Binance: as it starts, and after every reconnect, it
//! reads the account's margin and positions, and asks after its open orders, holding order
//! updates back meanwhile. Money moved in or out comes as [`Event::Transfer`], also while the
//! connection was down: the ledger Hyperliquid sends on reconnecting has it.
//!
//! Hyperliquid has no market orders: a market order goes as an immediate-or-cancel limit 5% past
//! the touch, as its SDK's do, and a stop as a stop-market trigger bounded 5% past its price.
//!
//! ponytail: the account and an order's status are read a few milliseconds apart, and a fill
//! between the two counts twice in what is left of the order. Vault and spot ledger entries
//! aren't transfers here.

use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use k256::ecdsa::SigningKey;
use quantika_core::time::now;
use quantika_core::{
    Event, Fill, Instrument, Money, Order, OrderId, OrderKind, Price, Qty, Side, Ts,
};
use quantika_data::hyperliquid::{self, MS, VENUE};
use quantika_data::note;
use quantika_data::ws::{self, Message, Socket};
use quantika_engine::{Account, Venue};
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::reconcile::{Reconciling, Shared, lock};

const SECRET_VAR: &str = "QUANTIKA_HYPERLIQUID_SECRET_FILE";
const ACCOUNT_VAR: &str = "QUANTIKA_HYPERLIQUID_ACCOUNT";
/// How far past the touch a market order may fill, and past its price a stop.
const SLIPPAGE: f64 = 0.05;
/// The statuses of an order still working.
const WORKING: [&str; 2] = ["open", "triggered"];
/// The server drops a connection that has sent it nothing for a minute.
const PING: Duration = Duration::from_secs(30);
/// How long a fill waits for its order to be known by Hyperliquid's id: one placed by hand
/// never is.
const PARKED: Ts = 60_000 * MS;

/// The key that signs orders, and the account they're for.
pub struct Keys {
    signing: SigningKey,
    /// The account's address, in lower case: the key's own, unless the key is an API wallet's.
    account: String,
}

impl Keys {
    /// The private key in the file `QUANTIKA_HYPERLIQUID_SECRET_FILE` names, for the account
    /// `QUANTIKA_HYPERLIQUID_ACCOUNT`, or the key's own.
    pub fn from_env() -> Result<Keys, String> {
        let Ok(path) = std::env::var(SECRET_VAR) else {
            return Err(format!(
                "orders at Hyperliquid need {SECRET_VAR}, the file with the private key that \
                 signs them, in hex, and {ACCOUNT_VAR}, the account's address, if that's an API \
                 wallet's key; --paper trades on the simulator instead"
            ));
        };
        let secret = std::fs::read_to_string(&path).map_err(|err| format!("{path}: {err}"))?;
        Keys::new(&secret, std::env::var(ACCOUNT_VAR).ok())
    }

    pub fn new(secret: &str, account: Option<String>) -> Result<Keys, String> {
        let bytes = unhex(secret.trim()).filter(|bytes| bytes.len() == 32);
        let signing = (bytes.and_then(|bytes| SigningKey::from_slice(&bytes).ok()))
            .ok_or("the secret isn't a private key: 64 hex digits")?;
        let account = account.unwrap_or_else(|| address(&signing)).to_lowercase();
        Ok(Keys { signing, account })
    }

    /// `action`'s signature, as Hyperliquid's SDK makes it: the EIP-712 signature of an agent
    /// whose connection id is the hash of the action, packed with msgpack, and its nonce.
    fn sign(&self, action: &Pack, nonce: u64, mainnet: bool) -> Value {
        let mut packed = Vec::new();
        action.pack(&mut packed);
        packed.extend(nonce.to_be_bytes());
        packed.push(0); // No vault.
        let digest = typed(keccak(&packed), mainnet);
        let (signature, recovery) = self.signing.sign_prehash_recoverable(&digest);
        let (r, s) = signature.split_bytes();
        json!({
            "r": format!("0x{}", hex(&r)),
            "s": format!("0x{}", hex(&s)),
            "v": 27 + recovery.to_byte(),
        })
    }
}

fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}

/// The hash EIP-712 signs for Hyperliquid's `Agent { source, connectionId }`.
fn typed(connection: [u8; 32], mainnet: bool) -> [u8; 32] {
    let mut chain = [0; 32];
    chain[24..].copy_from_slice(&1337u64.to_be_bytes());
    let domain = [
        keccak(
            b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)",
        ),
        keccak(b"Exchange"),
        keccak(b"1"),
        chain,
        [0; 32],
    ];
    let source: &[u8] = if mainnet { b"a" } else { b"b" };
    let agent = [
        keccak(b"Agent(string source,bytes32 connectionId)"),
        keccak(source),
        connection,
    ];
    keccak(
        &[
            &[0x19, 0x01],
            &keccak(&domain.concat())[..],
            &keccak(&agent.concat()),
        ]
        .concat(),
    )
}

/// The Ethereum address of `key`: the last 20 bytes of its public key's hash.
fn address(key: &SigningKey) -> String {
    let point = key.verifying_key().to_sec1_point(false);
    format!("0x{}", hex(&keccak(&point.as_bytes()[1..])[12..]))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.strip_prefix("0x").unwrap_or(text);
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

/// An action as Hyperliquid hashes it, with msgpack: its fields in the order given.
#[derive(Clone, Debug)]
enum Pack {
    Map(Vec<(&'static str, Pack)>),
    List(Vec<Pack>),
    Str(String),
    Int(u64),
    Bool(bool),
}

impl From<&str> for Pack {
    fn from(text: &str) -> Pack {
        Pack::Str(text.to_owned())
    }
}

impl From<String> for Pack {
    fn from(text: String) -> Pack {
        Pack::Str(text)
    }
}

impl Pack {
    /// Packs it as Python's msgpack does, as the SDK hashes it.
    fn pack(&self, out: &mut Vec<u8>) {
        let head = |out: &mut Vec<u8>, len: usize, fix: u8, wide: u8| match len {
            0..16 => out.push(fix | len as u8),
            _ => {
                out.push(wide);
                out.extend((len as u16).to_be_bytes());
            }
        };
        match self {
            Pack::Map(fields) => {
                head(out, fields.len(), 0x80, 0xde);
                for (name, value) in fields {
                    Pack::text(name, out);
                    value.pack(out);
                }
            }
            Pack::List(items) => {
                head(out, items.len(), 0x90, 0xdc);
                for item in items {
                    item.pack(out);
                }
            }
            Pack::Str(text) => Pack::text(text, out),
            Pack::Int(n) => match *n {
                0..0x80 => out.push(*n as u8),
                0x80..0x100 => out.extend([0xcc, *n as u8]),
                0x100..0x1_0000 => {
                    out.push(0xcd);
                    out.extend((*n as u16).to_be_bytes());
                }
                0x1_0000..0x1_0000_0000 => {
                    out.push(0xce);
                    out.extend((*n as u32).to_be_bytes());
                }
                _ => {
                    out.push(0xcf);
                    out.extend(n.to_be_bytes());
                }
            },
            Pack::Bool(yes) => out.push(if *yes { 0xc3 } else { 0xc2 }),
        }
    }

    fn text(text: &str, out: &mut Vec<u8>) {
        match text.len() {
            n @ 0..32 => out.push(0xa0 | n as u8),
            n @ 32..256 => out.extend([0xd9, n as u8]),
            n => {
                out.push(0xda);
                out.extend((n as u16).to_be_bytes());
            }
        }
        out.extend(text.as_bytes());
    }

    fn json(&self) -> Value {
        match self {
            Pack::Map(fields) => Value::Object(
                (fields.iter())
                    .map(|(name, value)| (name.to_string(), value.json()))
                    .collect(),
            ),
            Pack::List(items) => Value::Array(items.iter().map(Pack::json).collect()),
            Pack::Str(text) => text.as_str().into(),
            Pack::Int(n) => (*n).into(),
            Pack::Bool(yes) => (*yes).into(),
        }
    }
}

/// `price` as Hyperliquid takes it: five significant figures, or a whole number, with at most
/// `decimals` of them, and no trailing zeros.
fn wire_price(price: f64, decimals: u32) -> String {
    let digits = match price > 0.0 {
        true => price.log10().floor() as i32 + 1,
        false => 1,
    };
    let places = (5 - digits).clamp(0, decimals as i32) as usize;
    let text = format!("{price:.places$}");
    match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').to_owned(),
        false => text,
    }
}

/// The client order id this run (`tag`) gives order `order`: 16 bytes, in hex.
fn cloid(tag: u64, order: OrderId) -> String {
    format!("0x{tag:016x}{:016x}", order.0)
}

/// The order a client order id names, if this run (`tag`) placed it.
fn order_of(tag: u64, cloid: &str) -> Option<OrderId> {
    let number = cloid.strip_prefix(&format!("0x{tag:016x}"))?;
    let order = (number.len() == 16).then(|| u64::from_str_radix(number, 16).ok());
    order.flatten().map(OrderId)
}

fn number(value: &Value) -> Option<f64> {
    value.as_str()?.parse().ok()
}

/// What the engine asks of the connection.
enum Request {
    Place(Order),
    Cancel(Order),
}

/// The engine's side of a Hyperliquid connection: orders go out through it.
pub struct Hyperliquid {
    requests: UnboundedSender<Request>,
    shared: Arc<Mutex<Shared>>,
}

impl Hyperliquid {
    /// Connects to Hyperliquid's WebSocket API, and sends what becomes of the orders of
    /// `instruments`, as the engine numbers them, into `events`. Returns once the account is
    /// read, so [`Event::Account`] comes first in `events`; after that it reconnects by itself.
    pub fn connect(
        mainnet: bool,
        keys: Keys,
        instruments: Vec<Instrument>,
        events: Sender<Event>,
    ) -> Result<Hyperliquid, String> {
        let meta = hyperliquid::meta(!mainnet)?;
        let assets = (instruments.iter())
            .map(|i| {
                hyperliquid::asset(&meta, &i.symbol)
                    .ok_or_else(|| format!("{} isn't a perpetual at Hyperliquid", i.symbol))
            })
            .collect::<Result<_, _>>()?;
        let (requests, outbox) = tokio::sync::mpsc::unbounded_channel();
        let (ready, started) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            ..Shared::default()
        }));
        let session = Session::new(
            mainnet,
            keys,
            instruments,
            assets,
            events,
            Arc::clone(&shared),
        );
        thread::spawn(move || match ws::runtime() {
            Ok(runtime) => runtime.block_on(session.run(outbox)),
            Err(err) => lock(&session.shared).fail(err),
        });
        started
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "Hyperliquid didn't give the account in 30 seconds".to_owned())??;
        Ok(Hyperliquid { requests, shared })
    }
}

// A closed channel means the connection's thread has ended, which it says itself.
impl Venue for Hyperliquid {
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

/// The connection's side, on its own thread.
struct Session {
    mainnet: bool,
    keys: Keys,
    /// This run's mark in its orders' client ids, which tells them from the account's others.
    tag: u64,
    instruments: Vec<Instrument>,
    /// Each instrument's asset number and size decimals.
    assets: Vec<(u32, u32)>,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    /// Each instrument's best bid and offer, which market orders are bounded by.
    touch: Vec<Option<(f64, f64)>>,
    /// What each post still unanswered asked: an order's client id, `cancel-` and one, or
    /// `sync`, the reading's number and what it asks.
    posts: HashMap<u64, String>,
    last_post: u64,
    /// This run's orders by Hyperliquid's ids, which fills name them by.
    oids: HashMap<u64, OrderId>,
    /// Fills of orders not known by Hyperliquid's id yet, and when they came.
    parked: Vec<(Ts, Value)>,
    /// The last action's nonce: each must be new.
    nonce: u64,
    /// When the connection last heard from Hyperliquid, and when the one before last did:
    /// the ledger's entries after that are new.
    heard: Ts,
    since: Ts,
}

impl Session {
    fn new(
        mainnet: bool,
        keys: Keys,
        instruments: Vec<Instrument>,
        assets: Vec<(u32, u32)>,
        events: Sender<Event>,
        shared: Arc<Mutex<Shared>>,
    ) -> Session {
        Session {
            mainnet,
            keys,
            tag: (now() / MS) as u64,
            touch: vec![None; instruments.len()],
            instruments,
            assets,
            events,
            shared,
            posts: HashMap::new(),
            last_post: 0,
            oids: HashMap::new(),
            parked: Vec::new(),
            nonce: 0,
            heard: now(),
            since: now(),
        }
    }

    async fn run(mut self, mut outbox: UnboundedReceiver<Request>) {
        let mut first = true;
        loop {
            match self.open(&mut outbox).await {
                Ok(socket) => {
                    if !std::mem::take(&mut first) {
                        note("hyperliquid: reconnected".into());
                    }
                    if !self.serve(socket, &mut outbox).await {
                        return; // The engine is done with it.
                    }
                }
                Err(err) if lock(&self.shared).ready.is_some() => {
                    return lock(&self.shared).fail(err);
                }
                Err(err) => note(format!("hyperliquid: {err}")),
            }
            note("hyperliquid: reconnecting".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Connects, subscribes to the account's orders, fills and ledger, and the touch of what
    /// it trades, sends the orders that waited for a connection, and starts reading the
    /// account.
    async fn open(&mut self, outbox: &mut UnboundedReceiver<Request>) -> Result<Socket, String> {
        let fail = |err: &dyn std::fmt::Display| format!("Hyperliquid: {err}");
        let url = hyperliquid::ws_url(!self.mainnet);
        let mut socket = ws::connect(url).await.map_err(|err| fail(&err))?;
        self.since = self.heard;
        // Those unanswered went with the old connection: the reading finds what became of them.
        self.posts.clear();
        let user = self.keys.account.clone();
        let mut subscriptions = vec![
            json!({"type": "orderUpdates", "user": user}),
            json!({"type": "userFills", "user": user}),
            json!({"type": "userNonFundingLedgerUpdates", "user": user}),
        ];
        subscriptions
            .extend((self.instruments.iter()).map(|i| json!({"type": "bbo", "coin": i.symbol})));
        let mut messages: Vec<Value> = (subscriptions.into_iter())
            .map(|subscription| json!({"method": "subscribe", "subscription": subscription}))
            .collect();
        while let Ok(request) = outbox.try_recv() {
            messages.extend(self.request(request));
        }
        messages.extend(self.reconcile());
        for message in messages {
            let sent = socket.send(Message::text(message.to_string())).await;
            sent.map_err(|err| fail(&err))?;
        }
        Ok(socket)
    }

    /// Passes the engine's requests on and Hyperliquid's answers back. False once the engine
    /// is gone, true when the connection drops.
    async fn serve(&mut self, mut socket: Socket, outbox: &mut UnboundedReceiver<Request>) -> bool {
        let mut ping = tokio::time::interval(PING);
        loop {
            let send = tokio::select! {
                request = outbox.recv() => match request {
                    Some(request) => self.request(request),
                    None => return false,
                },
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        self.heard = now();
                        self.answer(&text);
                        None
                    }
                    Some(Ok(_)) => None, // Pings, which tungstenite answers.
                    Some(Err(err)) => {
                        note(format!("hyperliquid: {err}"));
                        return true;
                    }
                    None => return true,
                },
                _ = ping.tick() => Some(json!({"method": "ping"})),
            };
            if let Some(message) = send
                && socket
                    .send(Message::text(message.to_string()))
                    .await
                    .is_err()
            {
                return true; // What it asked is found out by the next reading.
            }
        }
    }

    /// The post a request makes, if it can be made.
    fn request(&mut self, request: Request) -> Option<Value> {
        match request {
            Request::Place(order) => {
                let cloid = cloid(self.tag, order.id);
                match self.order_action(&order) {
                    Ok(action) => Some(self.action(cloid, action)),
                    Err(why) => {
                        self.refused(&cloid, &why);
                        None
                    }
                }
            }
            Request::Cancel(order) => {
                let cloid = cloid(self.tag, order.id);
                let asset = Pack::Int(self.assets[order.inst.index()].0.into());
                let cancel = Pack::Map(vec![("asset", asset), ("cloid", cloid.as_str().into())]);
                let action = Pack::Map(vec![
                    ("type", "cancelByCloid".into()),
                    ("cancels", Pack::List(vec![cancel])),
                ]);
                Some(self.action(format!("cancel-{cloid}"), action))
            }
        }
    }

    fn order_action(&self, order: &Order) -> Result<Pack, String> {
        let i = order.inst.index();
        let (asset, size_decimals) = self.assets[i];
        let decimals = 6u32.saturating_sub(size_decimals);
        let buy = order.side == Side::Buy;
        let past = |price: f64| match buy {
            true => price * (1.0 + SLIPPAGE),
            false => price * (1.0 - SLIPPAGE),
        };
        let limit = |tif: &str| Pack::Map(vec![("limit", Pack::Map(vec![("tif", tif.into())]))]);
        let (price, kind) = match order.kind {
            OrderKind::Limit(price) => (price.to_f64(), limit("Gtc")),
            OrderKind::Market => {
                let (bid, ask) = self.touch[i].ok_or("no price yet to bound a market order")?;
                (past(if buy { ask } else { bid }), limit("Ioc"))
            }
            OrderKind::Stop(price) => {
                let trigger = Pack::Map(vec![
                    ("isMarket", Pack::Bool(true)),
                    ("triggerPx", wire_price(price.to_f64(), decimals).into()),
                    ("tpsl", "sl".into()),
                ]);
                (past(price.to_f64()), Pack::Map(vec![("trigger", trigger)]))
            }
        };
        let wire = Pack::Map(vec![
            ("a", Pack::Int(asset.into())),
            ("b", Pack::Bool(buy)),
            ("p", wire_price(price, decimals).into()),
            ("s", order.qty.to_string().into()),
            ("r", Pack::Bool(false)),
            ("t", kind),
            ("c", cloid(self.tag, order.id).into()),
        ]);
        Ok(Pack::Map(vec![
            ("type", "order".into()),
            ("orders", Pack::List(vec![wire])),
            ("grouping", "na".into()),
        ]))
    }

    /// A post of `action`, signed, whose answer is told by `what`.
    fn action(&mut self, what: String, action: Pack) -> Value {
        self.nonce = (self.nonce + 1).max((now() / MS) as u64);
        let signature = self.keys.sign(&action, self.nonce, self.mainnet);
        let payload = json!({
            "action": action.json(),
            "nonce": self.nonce,
            "signature": signature,
            "vaultAddress": null,
        });
        self.post(what, "action", payload)
    }

    /// A post of `payload`, an `info` request or an `action`, whose answer is told by `what`.
    fn post(&mut self, what: String, kind: &str, payload: Value) -> Value {
        self.last_post += 1;
        self.posts.insert(self.last_post, what);
        json!({"method": "post", "id": self.last_post, "request": {"type": kind, "payload": payload}})
    }

    /// Starts reading the account: its margin and positions, and what became of this run's
    /// open orders. Order updates are held back until it's done, and until the ledger
    /// Hyperliquid sends on subscribing is in. Returns the posts that ask.
    fn reconcile(&mut self) -> Vec<Value> {
        let user = self.keys.account.clone();
        let mut shared = lock(&self.shared);
        shared.started += 1;
        let n = shared.started;
        let mut asks = vec![(
            "account".to_owned(),
            json!({"type": "clearinghouseState", "user": user}),
        )];
        for order in shared.open.keys() {
            let cloid = cloid(self.tag, *order);
            let status = json!({"type": "orderStatus", "user": user, "oid": cloid});
            asks.push((format!("status-{cloid}"), status));
        }
        let mut waiting: Vec<String> = asks.iter().map(|(what, _)| what.clone()).collect();
        waiting.push("ledger".into());
        let earlier = shared.reconciling.take();
        shared.reconciling = Some(Reconciling::new(waiting, self.instruments.len(), earlier));
        drop(shared);
        (asks.into_iter())
            .map(|(what, payload)| self.post(format!("sync{n}-{what}"), "info", payload))
            .collect()
    }

    /// Takes the answer to `what` of the reading under way, as `take` reads it, and ends the
    /// reading with the last.
    fn reconciled(&self, what: &str, take: impl FnOnce(&mut Reconciling) -> Result<(), String>) {
        let mut shared = lock(&self.shared);
        let Some(reading) = &mut shared.reconciling else {
            return;
        };
        if reading.answered(what) {
            let taken = take(reading);
            shared.settle(VENUE, taken, &self.events, &self.instruments);
        }
    }

    fn answer(&mut self, text: &str) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let data = &message["data"];
        match message["channel"].as_str() {
            Some("post") => self.posted(data),
            Some("orderUpdates") => {
                for update in data.as_array().into_iter().flatten() {
                    self.order_update(update);
                }
            }
            // What came while away is in the account.
            Some("userFills") if data["isSnapshot"] != true => {
                for fill in data["fills"].as_array().into_iter().flatten() {
                    self.fill(fill.clone());
                }
            }
            Some("userNonFundingLedgerUpdates") => {
                let snapshot = data["isSnapshot"] == true;
                let moved: Vec<Event> = (data["nonFundingLedgerUpdates"].as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|update| transfer(update, &self.keys.account))
                    .filter(|moved| !snapshot || moved.ts() > self.since)
                    .collect();
                lock(&self.shared).emit(&self.events, moved);
                if snapshot {
                    self.reconciled("ledger", |_| Ok(()));
                }
            }
            Some("bbo") => {
                let coin = &data["coin"];
                let i = (self.instruments.iter()).position(|i| coin == i.symbol.as_str());
                let px = |side: usize| number(&data["bbo"][side]["px"]);
                if let (Some(i), Some(bid), Some(ask)) = (i, px(0), px(1)) {
                    self.touch[i] = Some((bid, ask));
                }
            }
            _ => {}
        }
    }

    /// Takes the answer to a post: a reading's, or an order's or a cancel's.
    fn posted(&mut self, data: &Value) {
        let Some(what) = data["id"].as_u64().and_then(|id| self.posts.remove(&id)) else {
            return;
        };
        let (response, payload) = (&data["response"], &data["response"]["payload"]);
        let why = |reason: &Value| reason.as_str().unwrap_or("no reason given").to_owned();
        if let Some((n, what)) = what
            .strip_prefix("sync")
            .and_then(|rest| rest.split_once('-'))
        {
            if n.parse() != Ok(lock(&self.shared).started) {
                return; // An earlier reading's.
            }
            let answer = (response["type"] == "info").then_some(&payload["data"]);
            return self.reconciled(what, |reading| match what.strip_prefix("status-") {
                Some(cloid) => {
                    order_status(reading, order_of(self.tag, cloid), answer);
                    Ok(())
                }
                None => match answer {
                    Some(state) => take_account(reading, state, &self.instruments),
                    None => Err(why(payload)),
                },
            });
        }
        let status = &payload["response"]["data"]["statuses"][0];
        let refusal = match (response["type"].as_str(), payload["status"].as_str()) {
            (Some("action"), Some("ok")) => status["error"].as_str().map(str::to_owned),
            (Some("action"), _) => Some(why(&payload["response"])),
            _ => Some(why(payload)),
        };
        if let Some(why) = refusal {
            return self.refused(&what, &why);
        }
        let placed = status.get("resting").or(status.get("filled"));
        if let (Some(order), Some(oid)) = (
            order_of(self.tag, &what),
            placed.and_then(|placed| placed["oid"].as_u64()),
        ) {
            self.learn(oid, order);
        }
    }

    /// Says why Hyperliquid turned `what` down, and closes the order if it was one.
    fn refused(&self, what: &str, why: &str) {
        match order_of(self.tag, what) {
            Some(order) => {
                note(format!("hyperliquid: order {} refused: {why}", order.0));
                let closed = Event::Closed { order, ts: now() };
                lock(&self.shared).emit(&self.events, [closed]);
            }
            None => note(format!("hyperliquid: {what}: {why}")),
        }
    }

    fn order_update(&mut self, update: &Value) {
        let order = &update["order"];
        let Some(ours) = order["cloid"].as_str().and_then(|c| order_of(self.tag, c)) else {
            return;
        };
        if let Some(oid) = order["oid"].as_u64() {
            self.learn(oid, ours);
        }
        if !WORKING.iter().any(|status| update["status"] == *status) {
            let ts = update["statusTimestamp"]
                .as_i64()
                .map_or_else(now, |ms| ms * MS);
            let closed = Event::Closed { order: ours, ts };
            lock(&self.shared).emit(&self.events, [closed]);
        }
    }

    /// Knows this run's `order` by Hyperliquid's `oid` from now on, and lets its parked fills
    /// through.
    fn learn(&mut self, oid: u64, order: OrderId) {
        if self.oids.insert(oid, order).is_some() {
            return;
        }
        let (now_known, still): (Vec<_>, Vec<_>) = std::mem::take(&mut self.parked)
            .into_iter()
            .partition(|(_, fill)| fill["oid"].as_u64() == Some(oid));
        self.parked = still;
        for (_, fill) in now_known {
            self.fill(fill);
        }
    }

    fn fill(&mut self, fill: Value) {
        let coin = &fill["coin"];
        let Some(i) = (self.instruments.iter()).position(|i| coin == i.symbol.as_str()) else {
            return;
        };
        let Some(&order) = fill["oid"].as_u64().and_then(|oid| self.oids.get(&oid)) else {
            let now = now();
            self.parked.retain(|(at, _)| now - at < PARKED);
            self.parked.push((now, fill));
            return;
        };
        if let Some(fill) = parse_fill(&fill, order, &self.instruments[i]) {
            lock(&self.shared).emit(&self.events, [Event::Fill(fill)]);
        }
    }
}

/// Takes a clearinghouseState: the account's value less its positions' unrealized gains,
/// which leaves its cash, and the run's positions with their entry prices.
fn take_account(
    reading: &mut Reconciling,
    state: &Value,
    instruments: &[Instrument],
) -> Result<(), String> {
    let value = number(&state["marginSummary"]["accountValue"]).ok_or("no account value")?;
    let mut unrealized = 0.0;
    for position in state["assetPositions"].as_array().ok_or("no positions")? {
        let position = &position["position"];
        unrealized += number(&position["unrealizedPnl"]).unwrap_or(0.0);
        let coin = &position["coin"];
        let Some(i) = (instruments.iter()).position(|i| coin == i.symbol.as_str()) else {
            continue; // Not this run's.
        };
        let qty = number(&position["szi"]).unwrap_or(0.0);
        let entry = number(&position["entryPx"]);
        if qty != 0.0 && entry.is_none() {
            return Err(format!("no entry price for {}", instruments[i].symbol));
        }
        reading.held[i] = (qty, entry);
    }
    reading.wallet = value - unrealized;
    reading.as_of = state["time"].as_i64().map_or(0, |ms| ms * MS);
    Ok(())
}

/// Takes what an order status request says of `order`: what is left of it, which is nothing
/// if it left the book, or if Hyperliquid doesn't know it, as when the connection dropped
/// before the order reached it. Without an answer, the engine's own count stands.
fn order_status(reading: &mut Reconciling, order: Option<OrderId>, answer: Option<&Value>) {
    let Some(order) = order else {
        return;
    };
    let Some(answer) = answer else {
        return note(format!(
            "hyperliquid: order {}'s status couldn't be read",
            order.0
        ));
    };
    let status = &answer["order"];
    let working = answer["status"] == "order" && WORKING.iter().any(|s| status["status"] == *s);
    let left = match working {
        true => match number(&status["order"]["sz"]) {
            Some(left) => Qty::from_f64(left),
            None => return,
        },
        false => Qty::ZERO,
    };
    reading.left.push((order, left, None));
}

/// The money a ledger entry moved into the account from outside the run, if it did: a
/// deposit, a withdrawal, a transfer from or to spot, or another account's transfer.
fn transfer(update: &Value, account: &str) -> Option<Event> {
    let delta = &update["delta"];
    let usdc = number(&delta["usdc"])?;
    let is = |field: &str| (delta[field].as_str()).is_some_and(|a| a.eq_ignore_ascii_case(account));
    let amount = match delta["type"].as_str()? {
        "deposit" => usdc,
        "withdraw" => -usdc,
        "accountClassTransfer" if delta["toPerp"] == true => usdc,
        "accountClassTransfer" => -usdc,
        "internalTransfer" | "subAccountTransfer" if is("destination") => usdc,
        "internalTransfer" | "subAccountTransfer" if is("user") => -usdc,
        _ => return None,
    };
    Some(Event::Transfer {
        ts: update["time"].as_i64()? * MS,
        amount: Money::from_f64(amount),
    })
}

/// A fill as Hyperliquid sends it, with its fee in USDC: negative is a rebate.
fn parse_fill(fill: &Value, order: OrderId, instrument: &Instrument) -> Option<Fill> {
    let side = match fill["side"].as_str()? {
        "B" => Side::Buy,
        "A" => Side::Sell,
        _ => return None,
    };
    let charged = number(&fill["fee"]).unwrap_or(0.0);
    let fee = match fill["feeToken"].as_str() {
        None | Some("USDC") => Money::from_f64(charged),
        Some(token) => {
            note(format!(
                "hyperliquid: a fee of {charged} {token} isn't counted"
            ));
            Money::ZERO
        }
    };
    Some(Fill {
        order,
        inst: instrument.id,
        ts: fill["time"].as_i64()? * MS,
        side,
        price: Price::from_f64(number(&fill["px"])?),
        qty: Qty::from_f64(number(&fill["sz"])?),
        fee,
    })
}

#[cfg(test)]
mod tests {
    use quantika_core::{AssetClass, InstrumentId};

    use super::*;

    /// The Python SDK's test key, whose signatures its tests give.
    const KEY: &str = "0x0123456789012345678901234567890123456789012345678901234567890123";

    fn btc() -> Instrument {
        Instrument {
            id: InstrumentId(0),
            symbol: "BTC".into(),
            venue: VENUE.into(),
            asset_class: AssetClass::Future,
            currency: "USDC".into(),
            tick: Price::from_f64(0.1),
            lot: Qty::from_f64(0.00001),
            multiplier: 1,
            name: "BTC/USDC perpetual".into(),
        }
    }

    fn order(asset: u64, price: &str, size: &str, tif: &str, cloid: Option<&str>) -> Pack {
        let limit = Pack::Map(vec![("limit", Pack::Map(vec![("tif", tif.into())]))]);
        let mut wire = vec![
            ("a", Pack::Int(asset)),
            ("b", Pack::Bool(true)),
            ("p", price.into()),
            ("s", size.into()),
            ("r", Pack::Bool(false)),
            ("t", limit),
        ];
        wire.extend(cloid.map(|cloid| ("c", cloid.into())));
        Pack::Map(vec![
            ("type", "order".into()),
            ("orders", Pack::List(vec![Pack::Map(wire)])),
            ("grouping", "na".into()),
        ])
    }

    /// `(r, s, v)` as the SDK writes them, without leading zeros.
    fn signed(action: &Pack, mainnet: bool) -> (String, String, u64) {
        let signature = Keys::new(KEY, None).unwrap().sign(action, 0, mainnet);
        let short = |field: &str| {
            let hex = signature[field].as_str().unwrap().trim_start_matches("0x");
            format!("0x{}", hex.trim_start_matches('0'))
        };
        (short("r"), short("s"), signature["v"].as_u64().unwrap())
    }

    #[test]
    fn signs_as_the_python_sdk_does() {
        // Its tests' vectors: the hash an order is signed under, then signatures.
        let mut packed = Vec::new();
        order(4, "1670.1", "0.0147", "Ioc", None).pack(&mut packed);
        packed.extend(1_677_777_606_040u64.to_be_bytes());
        packed.push(0);
        assert_eq!(
            hex(&keccak(&packed)),
            "0fcbeda5ae3c4950a548021552a4fea2226858c4453571bf3f24ba017eac2908"
        );
        let dummy = Pack::Map(vec![
            ("type", "dummy".into()),
            ("num", Pack::Int(100_000_000_000)),
        ]);
        assert_eq!(
            signed(&dummy, true),
            (
                "0x53749d5b30552aeb2fca34b530185976545bb22d0b3ce6f62e31be961a59298".into(),
                "0x755c40ba9bf05223521753995abb2f73ab3229be8ec921f350cb447e384d8ed8".into(),
                27
            )
        );
        assert_eq!(
            signed(&dummy, false),
            (
                "0x542af61ef1f429707e3c76c5293c80d01f74ef853e34b76efffcb57e574f9510".into(),
                "0x17b8b32f086e8cdede991f1e2c529f5dd5297cbe8128500e00cbaf766204a613".into(),
                28
            )
        );
        assert_eq!(
            signed(&order(1, "100", "100", "Gtc", None), true),
            (
                "0xd65369825a9df5d80099e513cce430311d7d26ddf477f5b3a33d2806b100d78e".into(),
                "0x2b54116ff64054968aa237c20ca9ff68000f977c93289157748a3162b6ea940e".into(),
                28
            )
        );
        let with_cloid = order(
            1,
            "100",
            "100",
            "Gtc",
            Some("0x00000000000000000000000000000001"),
        );
        assert_eq!(
            signed(&with_cloid, false),
            (
                "0xeba0664bed2676fc4e5a743bf89e5c7501aa6d870bdb9446e122c9466c5cd16d".into(),
                "0x7f3e74825c9114bc59086f1eebea2928c190fdfbfde144827cb02b85bbe90988".into(),
                28
            )
        );
        let keys = Keys::new(&format!(" {KEY}\n"), None).unwrap();
        assert_eq!(keys.account, "0x14791697260e4c9a71f18484c9f997b308e59325");
        let agent = Keys::new(KEY, Some("0xABC".into())).unwrap();
        assert_eq!(
            agent.account, "0xabc",
            "an API wallet's key trades for its account"
        );
        assert!(Keys::new("0x12", None).is_err() && Keys::new("not hex", None).is_err());
    }

    #[test]
    fn prices_round_as_hyperliquid_takes_them() {
        assert_eq!(wire_price(1670.1, 2), "1670.1");
        assert_eq!(wire_price(46_856.7, 1), "46857", "five significant figures");
        assert_eq!(wire_price(123_456.7, 1), "123457", "whole numbers stand");
        assert_eq!(wire_price(0.012_345_6, 5), "0.01235");
        assert_eq!(
            wire_price(0.000_123_456, 4),
            "0.0001",
            "four decimals at most"
        );
        assert_eq!(wire_price(100.0, 2), "100");
        let id = cloid(0x18f_0000_0001, OrderId(12));
        assert_eq!(id, "0x0000018f00000001000000000000000c");
        assert_eq!(order_of(0x18f_0000_0001, &id), Some(OrderId(12)));
        assert_eq!(order_of(0x18f_0000_0002, &id), None, "another run's");
        assert_eq!(order_of(0x18f_0000_0001, &format!("cancel-{id}")), None);
    }

    /// A session on the testnet, the events it sends, and what it tells `connect`.
    fn session() -> (
        Session,
        mpsc::Receiver<Event>,
        mpsc::Receiver<Result<(), String>>,
    ) {
        let (events, received) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            ..Shared::default()
        }));
        let keys = Keys::new(KEY, None).unwrap();
        let mut session = Session::new(false, keys, vec![btc()], vec![(3, 5)], events, shared);
        session.tag = 7;
        (session, received, started)
    }

    fn answer(session: &mut Session, message: Value) {
        session.answer(&message.to_string());
    }

    #[test]
    fn a_run_takes_the_account_and_the_updates_it_lacks() {
        let (mut session, events, started) = session();
        session.since = 1_000 * MS; // When it last heard, before a reconnect.
        lock(&session.shared).open.insert(OrderId(3), "BTC".into());
        let posts = session.reconcile();
        assert_eq!(posts[0]["request"]["payload"]["type"], "clearinghouseState");
        let status = &posts[1]["request"]["payload"];
        assert_eq!(
            (&status["type"], &status["oid"]),
            (&json!("orderStatus"), &json!(cloid(7, OrderId(3))))
        );

        // While it reads: order 3 is known by Hyperliquid's id, fills of it come, one in the
        // account and one after, and the ledger has a deposit made while away.
        let cloid3 = cloid(7, OrderId(3));
        answer(
            &mut session,
            json!({"channel": "orderUpdates", "data": [{"order": {"coin": "BTC",
            "side": "B", "limitPx": "40000", "sz": "0.3", "oid": 77, "timestamp": 900,
            "origSz": "1", "cloid": cloid3}, "status": "open", "statusTimestamp": 900}]}),
        );
        let fill = |ms: i64| {
            json!({"coin": "BTC", "px": "40000.0", "sz": "0.1", "side": "B",
            "time": ms, "oid": 77, "fee": "1.5", "feeToken": "USDC", "tid": ms})
        };
        answer(
            &mut session,
            json!({"channel": "userFills", "data": {"isSnapshot": true,
            "user": "0x", "fills": [fill(500)]}}),
        );
        answer(
            &mut session,
            json!({"channel": "userFills", "data": {"user": "0x",
            "fills": [fill(1_900), fill(3_000)]}}),
        );
        assert!(events.try_recv().is_err(), "held back");
        answer(
            &mut session,
            json!({"channel": "post", "data": {"id": 1, "response": {"type": "info",
            "payload": {"type": "clearinghouseState", "data": {"time": 2_000,
                "marginSummary": {"accountValue": "1100.0"},
                "assetPositions": [
                    {"type": "oneWay", "position": {"coin": "BTC", "szi": "0.5",
                        "entryPx": "40000.0", "unrealizedPnl": "100.0"}},
                    {"type": "oneWay", "position": {"coin": "ETH", "szi": "-1.0",
                        "entryPx": "2000.0", "unrealizedPnl": "-50.0"}}]}}}}}),
        );
        answer(
            &mut session,
            json!({"channel": "post", "data": {"id": 2, "response": {"type": "info",
            "payload": {"type": "orderStatus", "data": {"status": "order", "order": {"order":
                {"coin": "BTC", "sz": "0.3", "origSz": "1", "oid": 77, "cloid": cloid3},
                "status": "open", "statusTimestamp": 900}}}}}}),
        );
        assert!(events.try_recv().is_err(), "waits for the ledger");
        let moved = |kind: &str, ms: i64| {
            json!({"time": ms, "hash": "0x",
            "delta": {"type": kind, "usdc": "250.0"}})
        };
        answer(
            &mut session,
            json!({"channel": "userNonFundingLedgerUpdates", "data": {
            "isSnapshot": true, "user": "0x", "nonFundingLedgerUpdates": [
                moved("deposit", 800), moved("deposit", 1_500), moved("vaultDeposit", 1_600)]}}),
        );

        let sent: Vec<Event> = events.try_iter().collect();
        let [
            Event::Transfer { ts, amount },
            Event::Account { .. },
            Event::Fill(late),
        ] = sent[..]
        else {
            panic!("{sent:?}")
        };
        assert_eq!(
            (ts, amount),
            (1_500 * MS, Money::from_f64(250.0)),
            "made while away"
        );
        assert_eq!((late.ts, late.fee), (3_000 * MS, Money::from_f64(1.5)));
        let shared = lock(&session.shared);
        assert_eq!(
            shared.accounts.front(),
            Some(&Account {
                // 1100 less the 50 unrealized gain, less what 0.5 BTC cost.
                cash: Money::from_f64(1_050.0 - 20_000.0),
                held: vec![(
                    InstrumentId(0),
                    Qty::from_f64(0.5),
                    Some(Price::from_f64(40_000.0))
                )],
                orders: vec![(OrderId(3), Qty::from_f64(0.3))],
            })
        );
        assert_eq!(started.try_recv(), Ok(Ok(())));
    }

    #[test]
    fn orders_go_out_signed_and_their_answers_come_back() {
        let (mut session, events, _) = session();
        lock(&session.shared).reconciling = None;
        let market = Order {
            id: OrderId(4),
            inst: InstrumentId(0),
            side: Side::Buy,
            qty: Qty::from_f64(0.001),
            kind: OrderKind::Market,
            ts: 0,
        };
        assert!(
            session.request(Request::Place(market)).is_none(),
            "no touch yet"
        );
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Closed {
                order: OrderId(4),
                ..
            })
        ));

        answer(
            &mut session,
            json!({"channel": "bbo", "data": {"coin": "BTC", "time": 1,
            "bbo": [{"px": "46856.0", "sz": "1", "n": 1}, {"px": "46857.0", "sz": "1", "n": 1}]}}),
        );
        let placed = session.request(Request::Place(market)).unwrap();
        let payload = &placed["request"]["payload"];
        let wire = &payload["action"]["orders"][0];
        assert_eq!(
            (
                &wire["a"],
                &wire["p"],
                &wire["s"],
                &wire["t"]["limit"]["tif"]
            ),
            (&json!(3), &json!("49200"), &json!("0.001"), &json!("Ioc")),
            "5% past the ask, at five figures"
        );
        assert_eq!(
            payload["signature"]["v"]
                .as_u64()
                .map(|v| v == 27 || v == 28),
            Some(true)
        );
        let stop = Order {
            id: OrderId(5),
            side: Side::Sell,
            kind: OrderKind::Stop(Price::from_f64(45_000.0)),
            ..market
        };
        let stopped = session.request(Request::Place(stop)).unwrap();
        let wire = &stopped["request"]["payload"]["action"]["orders"][0];
        assert_eq!(
            (
                &wire["p"],
                &wire["t"]["trigger"]["triggerPx"],
                &wire["t"]["trigger"]["tpsl"]
            ),
            (&json!("42750"), &json!("45000"), &json!("sl"))
        );
        let cancel = session.request(Request::Cancel(stop)).unwrap();
        assert_eq!(
            cancel["request"]["payload"]["action"]["cancels"][0]["cloid"],
            cloid(7, OrderId(5))
        );

        // The market order's fill comes before its answer, which names its id.
        let id = |post: &Value| post["id"].clone();
        let fill = json!({"coin": "BTC", "px": "46860.0", "sz": "0.001", "side": "B",
            "time": 5, "oid": 91, "fee": "-0.01", "feeToken": "USDC"});
        answer(
            &mut session,
            json!({"channel": "userFills", "data": {"fills": [fill]}}),
        );
        assert!(events.try_recv().is_err(), "parked");
        answer(
            &mut session,
            json!({"channel": "post", "data": {"id": id(&placed), "response": {
            "type": "action", "payload": {"status": "ok", "response": {"type": "order",
            "data": {"statuses": [{"filled": {"totalSz": "0.001", "avgPx": "46860.0", "oid": 91}}]}}}}}}),
        );
        let Ok(Event::Fill(filled)) = events.try_recv() else {
            panic!("not let through")
        };
        assert_eq!(
            (filled.order, filled.fee),
            (OrderId(4), Money::from_f64(-0.01)),
            "a rebate"
        );
        answer(
            &mut session,
            json!({"channel": "orderUpdates", "data": [{"order": {"coin": "BTC",
            "oid": 91, "cloid": cloid(7, OrderId(4))}, "status": "filled", "statusTimestamp": 6}]}),
        );
        assert_eq!(
            events.try_recv(),
            Ok(Event::Closed {
                order: OrderId(4),
                ts: 6 * MS
            })
        );

        // The stop is refused, and the cancel too, which closes nothing.
        answer(
            &mut session,
            json!({"channel": "post", "data": {"id": id(&stopped), "response": {
            "type": "action", "payload": {"status": "ok", "response": {"type": "order",
            "data": {"statuses": [{"error": "Order must have minimum value of $10."}]}}}}}}),
        );
        assert!(matches!(
            events.try_recv(),
            Ok(Event::Closed {
                order: OrderId(5),
                ..
            })
        ));
        answer(
            &mut session,
            json!({"channel": "post", "data": {"id": id(&cancel), "response": {
            "type": "action", "payload": {"status": "err", "response": "User or API Wallet 0x1 does not exist."}}}}),
        );
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn deposits_and_withdrawals_are_transfers() {
        let account = "0xabc";
        let moved =
            |delta: Value| transfer(&json!({"time": 5, "hash": "0x", "delta": delta}), account);
        let amount = |delta: Value| match moved(delta) {
            Some(Event::Transfer { ts, amount }) => Some((ts, amount.to_f64())),
            _ => None,
        };
        assert_eq!(
            amount(json!({"type": "deposit", "usdc": "100.5"})),
            Some((5 * MS, 100.5))
        );
        assert_eq!(
            amount(json!({"type": "withdraw", "usdc": "40", "nonce": 1, "fee": "1"})),
            Some((5 * MS, -40.0))
        );
        let spot = |to_perp: bool| {
            amount(json!({"type": "accountClassTransfer", "usdc": "10", "toPerp": to_perp}))
        };
        assert_eq!(
            (spot(true), spot(false)),
            (Some((5 * MS, 10.0)), Some((5 * MS, -10.0)))
        );
        let sent = json!({"type": "internalTransfer", "usdc": "7", "user": "0xABC", "destination": "0xdef", "fee": "0"});
        assert_eq!(amount(sent), Some((5 * MS, -7.0)));
        let got = json!({"type": "subAccountTransfer", "usdc": "7", "user": "0xdef", "destination": "0xabc"});
        assert_eq!(amount(got), Some((5 * MS, 7.0)));
        assert_eq!(
            amount(json!({"type": "vaultDeposit", "vault": "0x1", "usdc": "3"})),
            None
        );
    }
}
