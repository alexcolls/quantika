//! Binance order entry, spot and USDⓈ-M futures, over its WebSocket API. One connection, logged
//! on once with an Ed25519 key, places and cancels orders without signing each one. What becomes
//! of them comes back from the account's user data stream as [`Event::Fill`] and
//! [`Event::Closed`]. The testnet unless mainnet is asked for.
//!
//! ponytail: a run starts flat on its own cash and follows only its own orders, and an update
//! lost while reconnecting isn't recovered. Read the account's balances, positions and open
//! orders on start and on reconnect when runs need to pick up where they left off.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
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
use quantika_engine::Venue;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, WeakUnboundedSender};
use tokio::task::JoinHandle;

const KEY_VAR: &str = "QUANTIKA_BINANCE_KEY";
const SECRET_VAR: &str = "QUANTIKA_BINANCE_SECRET_FILE";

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
}

impl Binance {
    /// Connects to `market`'s WebSocket API, logs on with `keys`, and sends what becomes of
    /// the orders of `instruments`, as the engine numbers them, into `events`. Returns once
    /// logged on; after that it reconnects by itself.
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
        let session = Session {
            market,
            mainnet,
            keys,
            tag: tag.clone(),
            instruments,
            events,
            offset: Arc::clone(&offset),
            requests: requests.downgrade(),
        };
        thread::spawn(move || match ws::runtime() {
            Ok(runtime) => runtime.block_on(session.run(outbox, ready)),
            Err(err) => drop(ready.send(Err(err))),
        });
        started
            .recv_timeout(Duration::from_secs(30))
            .map_err(|_| "Binance didn't answer the logon in 30 seconds".to_owned())??;
        Ok(Binance {
            market,
            requests,
            tag,
            offset,
        })
    }

    fn timestamp(&self) -> i64 {
        now() / MS + self.offset.load(Ordering::Relaxed)
    }

    fn client_id(&self, order: OrderId) -> String {
        format!("{}-{}", self.tag, order.0)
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
        let _ = self.requests.send(self.place(order, instrument));
    }

    fn cancel(&mut self, order: &Order, instrument: &Instrument) {
        let _ = self.requests.send(self.cancel_request(order, instrument));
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
    /// For the futures user data stream to ask for a new key. Weak, so the session ends when
    /// the engine lets go of [`Binance`].
    requests: WeakUnboundedSender<String>,
}

impl Session {
    async fn run(
        self,
        mut outbox: UnboundedReceiver<String>,
        ready: SyncSender<Result<(), String>>,
    ) {
        let session = Arc::new(self);
        let mut ready = Some(ready);
        let mut private = None;
        loop {
            match session.open().await {
                Ok(socket) => {
                    match ready.take() {
                        Some(ready) => drop(ready.send(Ok(()))),
                        None => note("binance: reconnected".into()),
                    }
                    if !session.serve(socket, &mut outbox, &mut private).await {
                        return; // The engine is done with it.
                    }
                }
                Err(err) => match ready.take() {
                    Some(ready) => return drop(ready.send(Err(err))),
                    None => note(format!("binance: {err}")),
                },
            }
            note("binance: reconnecting".into());
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Connects, logs on, and asks for the account's order updates.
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
        let updates = match self.market {
            Market::Spot => json!({"id": "subscribe", "method": "userDataStream.subscribe"}),
            Market::UsdM => self.listen(),
        };
        socket
            .send(Message::text(updates.to_string()))
            .await
            .map_err(|err| fail(&err))?;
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
                let _ = self.events.send(Event::Closed { order, ts: now() });
            }
            None => note(format!("binance: {id}: {why}")),
        }
    }

    fn report(&self, update: &Value) {
        for event in updates(update, &self.tag, &self.instruments) {
            let _ = self.events.send(event);
        }
    }

    /// Futures' user data stream, on a connection of its own, until its key expires.
    async fn private(self: Arc<Self>, key: String) {
        let url = private_url(self.mainnet, &key);
        loop {
            match ws::connect(&url).await {
                Ok(mut socket) => {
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
    let done = [
        "FILLED",
        "CANCELED",
        "EXPIRED",
        "EXPIRED_IN_MATCH",
        "REJECTED",
    ];
    if done.iter().any(|status| update["X"] == *status) {
        events.push(Event::Closed { order, ts });
    }
    events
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
