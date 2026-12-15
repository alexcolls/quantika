//! What every venue's connection does alike: it reads the account as a live run starts, and
//! after each reconnect, holding the venue's order updates back meanwhile. The engine takes the
//! reading all at once as [`Event::Account`], then the updates the account didn't have yet.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::{Mutex, MutexGuard, PoisonError};

use quantika_core::time::now;
use quantika_core::{Event, Instrument, Money, OrderId, Price, Qty, Ts};
use quantika_data::note;
use quantika_engine::Account;

/// What the engine's side of a connection and the connection's share.
#[derive(Default)]
pub(crate) struct Shared {
    /// This run's orders that may still be open at the venue, and their symbols.
    pub open: HashMap<OrderId, String>,
    /// The account as each reading found it, for the engine to take one per
    /// [`Event::Account`].
    pub accounts: VecDeque<Account>,
    /// The reading under way, if one is.
    pub reconciling: Option<Reconciling>,
    /// How many readings have started, which tells one's answers from another's.
    pub started: u32,
    /// Told when the first reading is done, or the connection failed before.
    pub ready: Option<SyncSender<Result<(), String>>>,
}

pub(crate) fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// Sends `events` to the engine, or holds them back while the account is being read.
    pub fn emit(&mut self, to: &Sender<Event>, events: impl IntoIterator<Item = Event>) {
        for event in events {
            match &mut self.reconciling {
                Some(reconciling) => reconciling.held_back.push(event),
                None => self.send(to, event),
            }
        }
    }

    pub fn send(&mut self, to: &Sender<Event>, event: Event) {
        if let Event::Closed { order, .. } = event {
            self.open.remove(&order);
        }
        let _ = to.send(event);
    }

    /// Tells the venue's `connect` why it failed, while it waits.
    pub fn fail(&mut self, why: String) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Err(why));
        }
    }

    /// Ends the reading under way, once `taken`, the last answer read, leaves it waiting for
    /// none, or failed. The run then takes the account, and the updates it lacks; without
    /// the account, the held updates are all there is.
    pub fn settle(
        &mut self,
        venue: &str,
        taken: Result<(), String>,
        to: &Sender<Event>,
        instruments: &[Instrument],
    ) {
        let done = (self.reconciling.as_ref()).is_some_and(|r| r.waiting.is_empty());
        let Some(reconciling) = self.reconciling.take_if(|_| taken.is_err() || done) else {
            return;
        };
        if let Err(why) = taken {
            for event in reconciling.held_back {
                self.send(to, event);
            }
            match self.ready.take() {
                Some(ready) => drop(ready.send(Err(format!("{venue}: {why}")))),
                None => note(format!(
                    "{venue}: couldn't read the account: {why}. Order updates missed while \
                     reconnecting aren't recovered"
                )),
            }
            return;
        }
        let account = reconciling.account(instruments);
        note(reconciling.said(venue, &account, instruments));
        for (order, left) in &account.orders {
            if left.0 <= 0 {
                self.open.remove(order);
            }
        }
        self.accounts.push_back(account);
        // Fills and transfers up to the account's last update are in it already. Those
        // transfers go first even so, for the run to know that money came from outside.
        let as_of = reconciling.as_of;
        let (transferred, rest): (Vec<Event>, Vec<Event>) = (reconciling.held_back.into_iter())
            .partition(|event| matches!(event, Event::Transfer { ts, .. } if *ts <= as_of));
        for event in transferred {
            self.send(to, event);
        }
        let _ = to.send(Event::Account { ts: now() });
        for event in rest {
            if !matches!(event, Event::Fill(fill) if fill.ts <= as_of) {
                self.send(to, event);
            }
        }
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(Ok(()));
        }
    }
}

/// A reading of the account under way: what its answers have said so far.
#[derive(Default)]
pub(crate) struct Reconciling {
    /// The requests still unanswered, by what each asks.
    pub waiting: Vec<String>,
    /// The account's cash in the quote currency: spot's balance, or futures' wallet.
    pub wallet: f64,
    /// Each instrument's position, and its entry price if the venue keeps one, by engine id.
    pub held: Vec<(f64, Option<f64>)>,
    /// The time of the latest change the answers show: fills up to it are in them.
    pub as_of: Ts,
    /// What is left of each order asked after, and when the venue last changed it, if it
    /// says: else it's taken as of `as_of`.
    pub left: Vec<(OrderId, Qty, Option<Ts>)>,
    /// Order updates that came meanwhile, held back until the account is in.
    pub held_back: Vec<Event>,
}

impl Reconciling {
    /// A reading that waits for an answer to each of `waiting`, for a run trading
    /// `instruments` of them, after `earlier`, whose held updates are still owed to the engine.
    pub fn new(waiting: Vec<String>, instruments: usize, earlier: Option<Reconciling>) -> Self {
        Reconciling {
            waiting,
            held: vec![(0.0, None); instruments],
            held_back: earlier.map_or_else(Vec::new, |r| r.held_back),
            ..Reconciling::default()
        }
    }

    /// Strikes `what` off what it waits for. False if it wasn't waiting for it.
    pub fn answered(&mut self, what: &str) -> bool {
        let at = self.waiting.iter().position(|w| w == what);
        at.map(|at| self.waiting.swap_remove(at)).is_some()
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
                let changed = changed.unwrap_or(self.as_of);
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
    fn said(&self, venue: &str, account: &Account, instruments: &[Instrument]) -> String {
        let quote = instruments.first().map_or("", |i| i.currency.as_str());
        let mut said = format!("{venue}: the account holds {:.2} {quote}", self.wallet);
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
        said
    }
}
