//! Interactive Brokers order entry, US stocks and ETFs, through the TWS or IB Gateway that
//! quantika-data's `ibkr` finds, on a connection of its own. What becomes of orders comes back
//! on IB's order updates as [`Event::Fill`] and [`Event::Closed`]; a fill waits for its
//! commission, which IB reports just after it. The gateway's account is the one traded: a
//! paper one, unless mainnet is asked for, which must be a live one.
//!
//! A run takes the account as it is, as at the other venues: as it starts, and after every
//! reconnect or restored link to IB, it reads the cash and positions, and asks after its open
//! orders. ibapi reconnects by itself; TWS doesn't replay what was missed meanwhile, which the
//! reading makes up for. Market orders are day orders, which IB keeps for the open when the
//! market is closed; limits and stops are good till canceled.
//!
//! ponytail: whole shares, accounts in USD. Fills are stamped as they come, as IB's times
//! may name a zone ibapi doesn't resolve, so one that comes while the account is read may
//! count twice. Execution corrections aren't taken in. Money moved in or out while a run
//! trades counts as its gain or loss.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ibapi::accounts::{AccountSummaryResult, AccountSummaryTags, PositionUpdate};
use ibapi::client::blocking::{Client, Subscription};
use ibapi::contracts::{Contract, SecurityType};
use ibapi::notices::{Notice, NoticeEvent};
use ibapi::orders::{ExecutionSide, Order as IbOrder, OrderUpdate, Orders, TimeInForce};
use ibapi::subscriptions::{Gap, SubscriptionItem};
use quantika_core::time::now;
use quantika_core::{
    Event, Fill, Instrument, Money, Order, OrderId, OrderKind, Price, Qty, Side, Ts,
};
use quantika_data::ibkr::{self, VENUE};
use quantika_data::note;
use quantika_engine::{Account, Venue};

use crate::reconcile::{Reconciling, Shared, lock};

const ACCOUNT_VAR: &str = "QUANTIKA_IBKR_ACCOUNT";
/// How long a fill waits for its commission before it goes without one.
const FEE_WAIT: Duration = Duration::from_secs(5);
/// How long an answer to a reading's request is waited for.
const ANSWER: Duration = Duration::from_secs(20);
/// IB's codes for its link to IB restored, with data lost or kept.
const RESTORED: [i32; 2] = [1101, 1102];

/// What the engine asks of the connection.
enum Request {
    Place(Order),
    Cancel(Order),
}

/// This run's orders by IB's ids, which the requests side writes and the updates side reads:
/// `ours` from before one is sent, `ib` once it is.
#[derive(Default)]
struct Ids {
    ours: HashMap<i32, OrderId>,
    ib: HashMap<OrderId, i32>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine's side of an IB connection: orders go out through it.
pub struct Ibkr {
    requests: Sender<Request>,
    shared: Arc<Mutex<Shared>>,
}

impl Ibkr {
    /// Connects to the gateway, checks that its account is a live one if `mainnet`, else a
    /// paper one, and sends what becomes of the orders of `instruments`, as the engine numbers
    /// them, into `events`. Returns once the account is read, so [`Event::Account`] comes first
    /// in `events`.
    pub fn connect(
        mainnet: bool,
        instruments: Vec<Instrument>,
        events: Sender<Event>,
    ) -> Result<Ibkr, String> {
        let client = Arc::new(ibkr::connect(ibkr::client_id(true))?);
        let accounts = client
            .managed_accounts()
            .map_err(|err| format!("ibkr: {err}"))?;
        let account = pick_account(&accounts, std::env::var(ACCOUNT_VAR).ok(), mainnet)?;
        let (requests, inbox) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Shared {
            ready: Some(ready),
            ..Shared::default()
        }));
        let ids = Arc::new(Mutex::new(Ids::default()));
        let tag = format!("quantika-{}", now() / 1_000_000);
        let worker = Worker {
            client: Arc::clone(&client),
            tag,
            instruments: instruments.clone(),
            events: events.clone(),
            shared: Arc::clone(&shared),
            ids: Arc::clone(&ids),
        };
        thread::spawn(move || worker.run(inbox));
        let updates = Updates {
            client,
            account,
            events,
            shared: Arc::clone(&shared),
            book: Book::new(instruments, ids),
        };
        thread::spawn(move || updates.run());
        started
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| "IB didn't give the account in a minute".to_owned())??;
        Ok(Ibkr { requests, shared })
    }
}

/// The account a run trades: the gateway's one, or the one `asked` names of several. A paper
/// account's id starts with D.
fn pick_account(
    accounts: &[String],
    asked: Option<String>,
    mainnet: bool,
) -> Result<String, String> {
    let account = match (asked, accounts) {
        (Some(asked), _) if accounts.contains(&asked) => asked,
        (Some(asked), _) => return Err(format!("ibkr: the gateway has no account {asked}")),
        (None, [one]) => one.clone(),
        (None, []) => return Err("ibkr: the gateway has no account".into()),
        (None, _) => {
            return Err(format!(
                "ibkr: the gateway has accounts {}: say which with {ACCOUNT_VAR}",
                accounts.join(", ")
            ));
        }
    };
    match (mainnet, account.starts_with('D')) {
        (true, true) => Err(format!(
            "ibkr: --mainnet, but {account} is a paper account: log the gateway into a live one"
        )),
        (false, false) => Err(format!(
            "ibkr: {account} is a live account: trading it takes --mainnet, else log the \
             gateway into a paper one"
        )),
        _ => Ok(account),
    }
}

// A closed channel means the connection's thread has ended, which it says itself.
impl Venue for Ibkr {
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

/// The order's IB form. Market orders last the day; limits and stops until canceled.
fn ib_order(tag: &str, order: &Order) -> Result<IbOrder, String> {
    let qty = order.qty.to_f64();
    let builder = IbOrder::builder();
    let builder = match order.side {
        Side::Buy => builder.buy(qty),
        Side::Sell => builder.sell(qty),
    };
    let builder = match order.kind {
        OrderKind::Market => builder.market().time_in_force(TimeInForce::Day),
        OrderKind::Limit(price) => {
            (builder.limit(cents(price))).time_in_force(TimeInForce::GoodTillCanceled)
        }
        OrderKind::Stop(price) => {
            (builder.stop(cents(price))).time_in_force(TimeInForce::GoodTillCanceled)
        }
    };
    let built = builder.order_ref(format!("{tag}-{}", order.id.0)).build();
    built.map_err(|err| err.to_string())
}

/// A price to the cent, or a hundredth of one under a dollar, as US stocks take them.
fn cents(price: Price) -> f64 {
    let scale = if price.to_f64() >= 1.0 {
        100.0
    } else {
        10_000.0
    };
    (price.to_f64() * scale).round() / scale
}

/// Which of `instruments` `contract` is: a US stock of the same symbol, not its options.
fn which(contract: &Contract, instruments: &[Instrument]) -> Option<usize> {
    let stock = contract.security_type == Some(SecurityType::Stock) && contract.currency.0 == "USD";
    (instruments.iter()).position(|i| stock && contract.symbol.0 == i.symbol)
}

/// The requests side, on a thread of its own.
struct Worker {
    client: Arc<Client>,
    tag: String,
    instruments: Vec<Instrument>,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    ids: Arc<Mutex<Ids>>,
}

impl Worker {
    fn run(self, inbox: Receiver<Request>) {
        for request in inbox {
            match request {
                Request::Place(order) => self.place(&order),
                Request::Cancel(order) => self.cancel(&order),
            }
        }
    }

    fn place(&self, order: &Order) {
        let symbol = &self.instruments[order.inst.index()].symbol;
        // Known before it goes, as its first update may come before the send returns.
        let id = self.client.next_order_id();
        locked(&self.ids).ours.insert(id, order.id);
        let sent = ib_order(&self.tag, order).and_then(|ib| {
            let submitted = self.client.submit_order(id, &ibkr::contract(symbol), &ib);
            submitted.map_err(|err| err.to_string())
        });
        match sent {
            Ok(()) => drop(locked(&self.ids).ib.insert(order.id, id)),
            Err(why) => {
                note(format!("ibkr: order {} refused: {why}", order.id.0));
                let closed = Event::Closed {
                    order: order.id,
                    ts: now(),
                };
                lock(&self.shared).emit(&self.events, [closed]);
            }
        }
    }

    /// Asks IB to cancel `order`, whose close comes with its updates.
    fn cancel(&self, order: &Order) {
        let Some(&id) = locked(&self.ids).ib.get(&order.id) else {
            return;
        };
        if let Err(err) = self.client.cancel_order(id) {
            note(format!("ibkr: couldn't cancel order {}: {err}", order.id.0));
        }
    }
}

/// What becomes of this run's orders, from IB's updates.
struct Book {
    instruments: Vec<Instrument>,
    ids: Arc<Mutex<Ids>>,
    /// Orders already said to be closed: IB repeats a status.
    closed: HashSet<OrderId>,
    /// Fills waiting for their commission, by execution id, and since when.
    unpaid: HashMap<String, (Fill, Instant)>,
    /// Closed orders whose close waits for their fills.
    closing: HashSet<OrderId>,
}

impl Book {
    fn new(instruments: Vec<Instrument>, ids: Arc<Mutex<Ids>>) -> Book {
        Book {
            instruments,
            ids,
            closed: HashSet::new(),
            unpaid: HashMap::new(),
            closing: HashSet::new(),
        }
    }

    /// This run's order IB numbers `id`.
    fn ours(&self, id: i32) -> Option<OrderId> {
        locked(&self.ids).ours.get(&id).copied()
    }

    /// What `update` makes of this run's orders. A fill waits for its commission.
    fn update(&mut self, update: OrderUpdate) -> Vec<Event> {
        match update {
            OrderUpdate::OrderStatus(status) => {
                let ours = self.ours(status.order_id);
                match ours.filter(|_| status.status.is_terminal()) {
                    Some(ours) => self.close(ours),
                    None => Vec::new(),
                }
            }
            OrderUpdate::ExecutionData(data) => {
                let execution = &data.execution;
                let instrument = which(&data.contract, &self.instruments);
                if let (Some(ours), Some(instrument)) = (self.ours(execution.order_id), instrument)
                {
                    let fill = Fill {
                        order: ours,
                        inst: self.instruments[instrument].id,
                        ts: now(),
                        side: match execution.side {
                            ExecutionSide::Bought => Side::Buy,
                            ExecutionSide::Sold => Side::Sell,
                        },
                        price: Price::from_f64(execution.price),
                        qty: Qty::from_f64(execution.shares),
                        fee: Money::ZERO,
                    };
                    let since = Instant::now();
                    self.unpaid
                        .insert(execution.execution_id.clone(), (fill, since));
                }
                Vec::new()
            }
            OrderUpdate::CommissionAndFeesReport(report) => {
                let Some((mut fill, _)) = self.unpaid.remove(&report.execution_id) else {
                    return Vec::new();
                };
                fill.fee = match report.currency.as_str() {
                    "USD" | "" => Money::from_f64(report.commission_and_fees),
                    other => {
                        let fee = report.commission_and_fees;
                        note(format!("ibkr: a commission of {fee} {other} isn't counted"));
                        Money::ZERO
                    }
                };
                self.pay(fill)
            }
            OrderUpdate::OpenOrder(_) | OrderUpdate::OrderBound(_) => Vec::new(),
        }
    }

    /// The close of the order `notice` refuses, if one of this run's. It never modifies an
    /// order, so a refusal is of a new one, which IB made nothing of.
    fn refused(&mut self, notice: &Notice) -> Vec<Event> {
        let ours = notice.request_id.and_then(|id| self.ours(id));
        match ours.filter(|_| notice.is_order_rejection()) {
            Some(ours) => self.close(ours),
            None => Vec::new(),
        }
    }

    /// The fills whose commission hasn't come in [`FEE_WAIT`] by `at`, without one.
    fn pay_late(&mut self, at: Instant) -> Vec<Event> {
        let late = |since: &Instant| at.duration_since(*since) >= FEE_WAIT;
        let late: Vec<String> = (self.unpaid.iter())
            .filter(|(_, (_, since))| late(since))
            .map(|(id, _)| id.clone())
            .collect();
        let mut events = Vec::new();
        for id in late {
            if let Some((fill, _)) = self.unpaid.remove(&id) {
                note(format!(
                    "ibkr: no commission came for a fill of order {}",
                    fill.order.0
                ));
                events.extend(self.pay(fill));
            }
        }
        events
    }

    /// `order`'s close, once, and only after its fills waiting for their commission.
    fn close(&mut self, order: OrderId) -> Vec<Event> {
        if !self.closed.insert(order) {
            return Vec::new();
        }
        if self.unpaid.values().any(|(fill, _)| fill.order == order) {
            self.closing.insert(order);
            return Vec::new();
        }
        vec![Event::Closed { order, ts: now() }]
    }

    /// `fill`, then its order's close if that waited for its last fill.
    fn pay(&mut self, fill: Fill) -> Vec<Event> {
        let order = fill.order;
        let mut events = vec![Event::Fill(fill)];
        let last = !self.unpaid.values().any(|(fill, _)| fill.order == order);
        if last && self.closing.remove(&order) {
            events.push(Event::Closed { order, ts: now() });
        }
        events
    }

    /// Drops the fills an account reading as of `as_of` has, those still waiting for their
    /// commission too, and gives the closes that waited for them.
    fn read_as_of(&mut self, as_of: Ts) -> Vec<Event> {
        self.unpaid.retain(|_, (fill, _)| fill.ts > as_of);
        let unpaid = &self.unpaid;
        let paid = |order: &OrderId| !unpaid.values().any(|(fill, _)| fill.order == *order);
        (self.closing.extract_if(paid))
            .map(|order| Event::Closed { order, ts: now() })
            .collect()
    }
}

/// The order updates side, on a thread of its own: it also reads the account.
struct Updates {
    client: Arc<Client>,
    account: String,
    events: Sender<Event>,
    shared: Arc<Mutex<Shared>>,
    book: Book,
}

impl Updates {
    fn run(mut self) {
        let notices = self.client.notice_stream();
        let mut stream = None;
        loop {
            let Some(updates) = &stream else {
                match self.client.order_update_stream() {
                    Ok(updates) => {
                        self.read(&updates);
                        stream = Some(updates);
                    }
                    Err(err) => {
                        if lock(&self.shared).ready.is_some() {
                            return lock(&self.shared).fail(format!("ibkr: {err}"));
                        }
                        note(format!("ibkr: order updates: {err}"));
                        thread::sleep(Duration::from_secs(5));
                    }
                }
                continue;
            };
            match updates.next_timeout(Duration::from_millis(500)) {
                Some(Ok(item)) => {
                    if self.take(item) {
                        self.read(updates);
                    }
                }
                Some(Err(err)) => {
                    note(format!("ibkr: order updates: {err}"));
                    stream = None;
                    continue;
                }
                None => {}
            }
            let mut restored = false;
            while let Some(event) = notices.try_next() {
                if let NoticeEvent::Notice(notice) = event {
                    restored |= RESTORED.contains(&notice.code);
                }
            }
            if restored {
                self.read(updates);
            }
            let late = self.book.pay_late(Instant::now());
            self.emit(late);
        }
    }

    fn emit(&self, events: Vec<Event>) {
        if !events.is_empty() {
            lock(&self.shared).emit(&self.events, events);
        }
    }

    /// Takes in an update. True if updates were lost, so the account needs reading.
    fn take(&mut self, item: SubscriptionItem<OrderUpdate>) -> bool {
        let events = match item {
            SubscriptionItem::Data(update) => self.book.update(update),
            SubscriptionItem::Gap(Gap::Reconnected) => return true,
            SubscriptionItem::Notice(notice) => {
                note(format!("ibkr: {notice}"));
                self.book.refused(&notice)
            }
            SubscriptionItem::Gap(_) => Vec::new(),
        };
        self.emit(events);
        false
    }

    /// Reads the account, holding updates back meanwhile, and ends the reading.
    fn read(&mut self, updates: &Subscription<OrderUpdate>) {
        let instruments = &self.book.instruments;
        let open: Vec<OrderId> = {
            let mut shared = lock(&self.shared);
            let earlier = shared.reconciling.take();
            let n = instruments.len();
            shared.reconciling = Some(Reconciling::new(vec!["account".into()], n, earlier));
            shared.open.keys().copied().collect()
        };
        let as_of = now();
        let taken = self.account_now(&open);
        let mut again = false;
        while let Some(Ok(item)) = updates.try_next() {
            again |= self.take(item);
        }
        let closes = self.book.read_as_of(as_of);
        let mut shared = lock(&self.shared);
        shared.emit(&self.events, closes);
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
        shared.settle(VENUE, taken, &self.events, &self.book.instruments);
        drop(shared);
        if again {
            self.read(updates); // It reconnected meanwhile.
        }
    }

    /// The account's cash, the run's positions, and what is left of its `open` orders.
    #[allow(clippy::type_complexity)]
    fn account_now(
        &self,
        open: &[OrderId],
    ) -> Result<
        (
            f64,
            Vec<(f64, Option<f64>)>,
            Vec<(OrderId, Qty, Option<Ts>)>,
        ),
        String,
    > {
        let text = |err: ibapi::Error| err.to_string();
        let mut cash = None;
        let summary = (self
            .client
            .account_summary("All", &[AccountSummaryTags::TOTAL_CASH_VALUE]))
        .map_err(text)?;
        loop {
            match summary.next_timeout(ANSWER) {
                Some(Ok(SubscriptionItem::Data(AccountSummaryResult::Summary(line)))) => {
                    if line.account == self.account
                        && line.tag == AccountSummaryTags::TOTAL_CASH_VALUE
                    {
                        if !line.currency.is_empty() && line.currency != "USD" {
                            return Err(format!("the account is in {}, not USD", line.currency));
                        }
                        cash = line.value.parse::<f64>().ok();
                    }
                }
                Some(Ok(SubscriptionItem::Data(AccountSummaryResult::End))) => break,
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(text(err)),
                None => return Err("no account summary in time".into()),
            }
        }
        summary.cancel();
        let cash = cash.ok_or_else(|| format!("no cash for {}", self.account))?;

        let mut held = vec![(0.0, None); self.book.instruments.len()];
        let positions = self.client.positions().map_err(text)?;
        loop {
            match positions.next_timeout(ANSWER) {
                Some(Ok(SubscriptionItem::Data(PositionUpdate::Position(position)))) => {
                    if position.account == self.account
                        && let Some(i) = which(&position.contract, &self.book.instruments)
                    {
                        held[i].0 = position.position;
                    }
                }
                Some(Ok(SubscriptionItem::Data(PositionUpdate::End))) => break,
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(text(err)),
                None => return Err("no positions in time".into()),
            }
        }
        positions.cancel();

        // Each open order's remaining quantity; those not open any more have none. Those not
        // sent yet are left as they are: TWS can't know them.
        let sent: Vec<(OrderId, i32)> = {
            let ids = locked(&self.book.ids);
            (open.iter())
                .filter_map(|order| ids.ib.get(order).map(|&id| (*order, id)))
                .collect()
        };
        // Not in time is a failure, not an empty list: TWS holds it back while cut off from IB.
        let orders = (self.client.open_orders())
            .and_then(|orders| orders.collect_to_end_within(ANSWER))
            .map_err(text)?;
        let remaining: HashMap<i32, f64> = (orders.into_iter())
            .filter_map(|update| match update {
                Orders::OrderStatus(status) if !status.status.is_terminal() => {
                    Some((status.order_id, status.remaining))
                }
                _ => None,
            })
            .collect();
        let left = (sent.into_iter())
            .map(|(order, id)| {
                let left = remaining
                    .get(&id)
                    .map_or(Qty::ZERO, |&left| Qty::from_f64(left));
                (order, left, None)
            })
            .collect();
        Ok((cash, held, left))
    }
}

#[cfg(test)]
mod tests {
    use ibapi::orders::{
        CommissionAndFeesReport, Execution, ExecutionData, OrderStatus, OrderStatusKind, OrderType,
    };
    use quantika_core::InstrumentId;

    use super::*;

    fn order(side: Side, kind: OrderKind) -> Order {
        Order {
            id: OrderId(7),
            inst: InstrumentId(0),
            side,
            qty: Qty::from_f64(10.0),
            kind,
            ts: 0,
        }
    }

    #[test]
    fn orders_go_out_as_ib_takes_them() {
        let market = ib_order("quantika-1", &order(Side::Buy, OrderKind::Market)).unwrap();
        assert_eq!(
            (market.order_type, market.tif.clone()),
            (Some(OrderType::Market), TimeInForce::Day)
        );
        assert_eq!(
            (market.total_quantity, market.order_ref.as_str()),
            (10.0, "quantika-1-7")
        );
        let limit = OrderKind::Limit(Price::from_f64(189.456));
        let limit = ib_order("quantika-1", &order(Side::Sell, limit)).unwrap();
        assert_eq!(limit.limit_price, Some(189.46));
        assert_eq!(limit.tif, TimeInForce::GoodTillCanceled);
        let stop = OrderKind::Stop(Price::from_f64(0.51234));
        let stop = ib_order("quantika-1", &order(Side::Sell, stop)).unwrap();
        assert_eq!(
            (stop.order_type, stop.aux_price),
            (Some(OrderType::Stop), Some(0.5123))
        );
    }

    fn status(id: i32, status: OrderStatusKind) -> OrderUpdate {
        let status = OrderStatus {
            order_id: id,
            status,
            ..OrderStatus::default()
        };
        OrderUpdate::OrderStatus(status)
    }

    fn execution(id: i32, execution_id: &str, shares: f64) -> OrderUpdate {
        OrderUpdate::ExecutionData(ExecutionData {
            contract: Contract::stock("AAPL").build(),
            execution: Execution {
                order_id: id,
                execution_id: execution_id.into(),
                side: ExecutionSide::Bought,
                shares,
                price: 190.0,
                ..Execution::default()
            },
            ..ExecutionData::default()
        })
    }

    fn commission(execution_id: &str, fee: f64) -> OrderUpdate {
        OrderUpdate::CommissionAndFeesReport(CommissionAndFeesReport {
            execution_id: execution_id.into(),
            commission_and_fees: fee,
            currency: "USD".into(),
            ..CommissionAndFeesReport::default()
        })
    }

    /// The fills' quantities and fees, and the closed orders, in order.
    fn said(events: Vec<Event>) -> Vec<String> {
        (events.iter())
            .map(|event| match event {
                Event::Fill(fill) => format!("fill {} {} {}", fill.order.0, fill.qty, fill.fee),
                Event::Closed { order, .. } => format!("closed {}", order.0),
                _ => "other".into(),
            })
            .collect()
    }

    #[test]
    fn closes_wait_for_their_fills_commission() {
        let ids = Arc::new(Mutex::new(Ids::default()));
        locked(&ids)
            .ours
            .extend((100..104).map(|id| (id, OrderId(id as u64 - 93))));
        let mut book = Book::new(vec![quantika_data::ibkr::instrument("AAPL")], ids);

        // A fill, its order filled, then its commission: the fill goes first.
        assert!(book.update(execution(100, "e1", 4.0)).is_empty());
        assert!(book.update(status(100, OrderStatusKind::Filled)).is_empty());
        let paid = book.update(commission("e1", 1.25));
        assert_eq!(said(paid), ["fill 7 4 1.25", "closed 7"]);
        assert!(book.update(status(100, OrderStatusKind::Filled)).is_empty());

        // A commission that doesn't come: the fill goes without one.
        assert!(book.update(execution(101, "e2", 2.0)).is_empty());
        assert!(book.pay_late(Instant::now()).is_empty());
        let late = book.pay_late(Instant::now() + FEE_WAIT);
        assert_eq!(said(late), ["fill 8 2 0"]);

        // Refused outright, with no status.
        let refusal = |code| Notice {
            request_id: Some(102),
            code,
            message: "Order rejected".into(),
            error_time: None,
            advanced_order_reject_json: None,
        };
        assert!(book.refused(&refusal(2104)).is_empty());
        assert_eq!(said(book.refused(&refusal(201))), ["closed 9"]);

        // Canceled after a fill the account reading has.
        assert!(book.update(execution(103, "e3", 1.0)).is_empty());
        assert!(
            book.update(status(103, OrderStatusKind::Cancelled))
                .is_empty()
        );
        assert_eq!(said(book.read_as_of(now())), ["closed 10"]);
        assert!(book.update(commission("e3", 1.0)).is_empty());

        // Not this run's.
        assert!(book.update(execution(99, "e4", 1.0)).is_empty());
        assert!(
            book.update(status(99, OrderStatusKind::Cancelled))
                .is_empty()
        );
        assert!(book.pay_late(Instant::now() + FEE_WAIT).is_empty());
    }

    #[test]
    fn only_the_us_stock_is_the_instrument() {
        let aapl = quantika_data::ibkr::instrument("AAPL");
        let instruments = [aapl];
        assert_eq!(
            which(&Contract::stock("AAPL").build(), &instruments),
            Some(0)
        );
        assert_eq!(which(&Contract::stock("MSFT").build(), &instruments), None);
        let option = Contract {
            security_type: Some(SecurityType::Option),
            ..Contract::stock("AAPL").build()
        };
        assert_eq!(which(&option, &instruments), None);
    }

    #[test]
    fn the_account_must_be_the_kind_asked_for() {
        let paper = vec!["DU123".to_owned()];
        assert_eq!(pick_account(&paper, None, false), Ok("DU123".into()));
        assert!(
            pick_account(&paper, None, true)
                .unwrap_err()
                .contains("paper account")
        );
        let live = vec!["U456".to_owned()];
        assert_eq!(pick_account(&live, None, true), Ok("U456".into()));
        assert!(
            pick_account(&live, None, false)
                .unwrap_err()
                .contains("--mainnet")
        );
        let both = vec!["DU1".to_owned(), "DU2".to_owned()];
        assert!(
            pick_account(&both, None, false)
                .unwrap_err()
                .contains("QUANTIKA_IBKR_ACCOUNT")
        );
        assert_eq!(
            pick_account(&both, Some("DU2".into()), false),
            Ok("DU2".into())
        );
        assert!(pick_account(&both, Some("DU3".into()), false).is_err());
    }
}
