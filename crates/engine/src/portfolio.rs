//! The account: cash in each currency, positions, and what they are worth in the base currency.

use quantika_core::num::SCALE;
use quantika_core::{Fill, Instrument, InstrumentId, Money, Price, Qty, notional};

/// `price × qty × multiplier` in 1e-18ths: [`notional`] before it rounds.
fn raw(price: Price, qty: Qty, multiplier: i64) -> i128 {
    price.0 as i128 * qty.0 as i128 * multiplier as i128
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    /// Up for long, down for short.
    pub qty: Qty,
    /// What the open quantity cost, on average.
    pub avg: Price,
    /// What closing has made, in the instrument's currency, before fees.
    pub realized: Money,
}

pub struct Portfolio {
    /// Currency codes. The first is the base.
    currencies: Vec<String>,
    cash: Vec<Money>,
    /// What the positions in each currency are worth at their last prices, unrounded: in
    /// 1e-18ths, as price × quantity comes, so marking bar after bar adds no rounding error.
    value: Vec<i128>,
    /// Each currency's base-currency rate. The base's is 1.
    rate: Vec<f64>,
    /// The currency each instrument is priced in.
    currency_of: Vec<usize>,
    /// The currency whose rate each instrument's price is, if it is one.
    rate_for: Vec<Option<usize>>,
    multiplier: Vec<i64>,
    positions: Vec<Position>,
    last: Vec<Price>,
    /// Fees paid, in the base currency.
    pub fees: f64,
    /// Value traded, in the base currency.
    pub traded: f64,
    /// Each closing fill's realized PnL, in the base currency, before fees.
    pub trades: Vec<f64>,
    /// Each closing fill's PnL after its share of the fees to open and close what it closed, as
    /// a share of the equity when its position opened.
    pub trade_returns: Vec<f64>,
    /// Each instrument's equity when its position opened.
    opened: Vec<f64>,
    /// Each instrument's fees to open its position, in the base currency, that no trade has
    /// paid yet.
    entry_fees: Vec<f64>,
}

impl Portfolio {
    /// `cash` in `base`, with `instruments` to trade starting at prices `first`. `fx` names, for
    /// each other currency an instrument is priced in, the instrument whose price is its base
    /// rate.
    pub fn new(
        instruments: &[Instrument],
        base: &str,
        cash: Money,
        fx: &[(String, InstrumentId)],
        first: &[Price],
    ) -> Result<Portfolio, String> {
        let mut currencies = vec![base.to_owned()];
        let mut currency_of = Vec::with_capacity(instruments.len());
        for instrument in instruments {
            let at = match currencies.iter().position(|c| *c == instrument.currency) {
                Some(at) => at,
                None => {
                    currencies.push(instrument.currency.clone());
                    currencies.len() - 1
                }
            };
            currency_of.push(at);
        }
        let mut rate_for = vec![None; instruments.len()];
        let mut rate = vec![1.0; currencies.len()];
        for (at, currency) in currencies.iter().enumerate().skip(1) {
            let Some((_, id)) = fx.iter().find(|(c, _)| c == currency) else {
                return Err(format!(
                    "no {currency}/{base} rate to value {currency} positions in {base}"
                ));
            };
            rate_for[id.index()] = Some(at);
            rate[at] = first[id.index()].to_f64();
        }
        let mut balances = vec![Money::ZERO; currencies.len()];
        balances[0] = cash;
        Ok(Portfolio {
            value: vec![0; currencies.len()],
            cash: balances,
            rate,
            currency_of,
            rate_for,
            multiplier: instruments.iter().map(|i| i.multiplier).collect(),
            positions: vec![Position::default(); instruments.len()],
            last: first.to_vec(),
            currencies,
            fees: 0.0,
            traded: 0.0,
            trades: Vec::new(),
            trade_returns: Vec::new(),
            opened: vec![0.0; instruments.len()],
            entry_fees: vec![0.0; instruments.len()],
        })
    }

    pub fn position(&self, id: InstrumentId) -> &Position {
        &self.positions[id.index()]
    }

    pub fn last(&self, id: InstrumentId) -> Price {
        self.last[id.index()]
    }

    /// Cash in `currency`.
    pub fn cash(&self, currency: &str) -> Money {
        (self.currencies.iter().position(|c| c == currency)).map_or(Money::ZERO, |at| self.cash[at])
    }

    /// Whether any position is open.
    pub fn exposed(&self) -> bool {
        self.positions.iter().any(|p| !p.qty.is_zero())
    }

    /// Cash and positions, in the base currency.
    pub fn equity(&self) -> f64 {
        (self.cash.iter().zip(&self.value).zip(&self.rate))
            .map(|((cash, value), rate)| (*cash + Money(value / SCALE as i128)).to_f64() * rate)
            .sum()
    }

    /// What `qty` of `id` is worth at its last price, in the base currency, either way.
    /// In f64, not exact: it sizes orders and checks limits, and runs for every instrument on
    /// each order, where i128 division would cost.
    pub fn exposure(&self, id: InstrumentId, qty: Qty) -> f64 {
        let i = id.index();
        (self.last[i].to_f64() * qty.to_f64() * self.multiplier[i] as f64).abs()
            * self.rate[self.currency_of[i]]
    }

    /// `id`'s new last price.
    pub fn mark(&mut self, id: InstrumentId, price: Price) {
        let i = id.index();
        let qty = self.positions[i].qty;
        if !qty.is_zero() {
            self.value[self.currency_of[i]] += raw(price - self.last[i], qty, self.multiplier[i]);
        }
        self.last[i] = price;
        if let Some(currency) = self.rate_for[i] {
            self.rate[currency] = price.to_f64();
        }
    }

    /// Takes `qty` of `id` at average price `avg` as held, as the venue says the account does:
    /// no trade, and cash stays. Without `avg`, an unchanged position keeps its own, and
    /// another takes the last price.
    pub fn hold(&mut self, id: InstrumentId, qty: Qty, avg: Option<Price>) {
        let i = id.index();
        let old = self.positions[i];
        self.value[self.currency_of[i]] += raw(self.last[i], qty - old.qty, self.multiplier[i]);
        if old.qty.0.signum() != qty.0.signum() {
            self.opened[i] = self.equity(); // ponytail: as held now; the venue doesn't say.
            self.entry_fees[i] = 0.0;
        }
        let avg = match avg {
            _ if qty.is_zero() => Price::ZERO,
            Some(avg) => avg,
            None if qty == old.qty => old.avg,
            None => self.last[i],
        };
        self.positions[i] = Position { qty, avg, ..old };
    }

    /// Sets the cash in the base currency, as the venue says the account holds.
    pub fn set_cash(&mut self, cash: Money) {
        self.cash[0] = cash;
    }

    pub fn apply(&mut self, fill: &Fill) {
        let before = self.equity();
        let i = fill.inst.index();
        let (currency, multiplier) = (self.currency_of[i], self.multiplier[i]);
        let rate = self.rate[currency];
        let qty = Qty(fill.qty.0 * fill.side.sign());
        let cost = notional(fill.price, qty, multiplier);
        self.cash[currency] -= cost + fill.fee;
        // Held from here on at the last price, which marks move.
        self.value[currency] += raw(self.last[i], qty, multiplier);
        let fee = fill.fee.to_f64() * rate;
        self.fees += fee;
        self.traded += cost.abs().to_f64() * rate;

        let position = &mut self.positions[i];
        let old = position.qty;
        let new = old + qty;
        if old.0 == 0 {
            self.opened[i] = before;
        }
        if old.0 == 0 || old.0.signum() == qty.0.signum() {
            // Opening or adding: a new average.
            self.entry_fees[i] += fee;
            let sum = position.avg.0 as i128 * old.0.abs() as i128
                + fill.price.0 as i128 * qty.0.abs() as i128;
            position.avg = Price((sum / new.0.abs() as i128) as i64);
        } else {
            let closed = old.0.abs().min(qty.0.abs());
            let pnl = notional(
                fill.price - position.avg,
                Qty(closed * old.0.signum()),
                multiplier,
            );
            position.realized += pnl;
            self.trades.push(pnl.to_f64() * rate);
            // The closed part's share of what opened it, and of this fill's fee.
            let entry = self.entry_fees[i] * closed as f64 / old.0.abs() as f64;
            let closing = fee * closed as f64 / qty.0.abs() as f64;
            self.entry_fees[i] -= entry;
            let net = pnl.to_f64() * rate - entry - closing;
            self.trade_returns.push(net / self.opened[i]);
            if new.is_zero() {
                position.avg = Price::ZERO;
            } else if new.0.signum() != old.0.signum() {
                position.avg = fill.price; // Flipped: the rest opened at this price.
                self.opened[i] = before;
                self.entry_fees[i] = fee - closing;
            }
        }
        position.qty = new;
    }
}

#[cfg(test)]
mod tests {
    use quantika_core::{AssetClass, OrderId, Side};

    use super::*;

    fn instrument(symbol: &str, currency: &str, multiplier: i64) -> Instrument {
        Instrument {
            id: InstrumentId(0),
            symbol: symbol.into(),
            venue: "test".into(),
            asset_class: AssetClass::Equity,
            currency: currency.into(),
            tick: Price::from_f64(0.01),
            lot: Qty::from_f64(1.0),
            multiplier,
            name: symbol.into(),
        }
    }

    fn fill(inst: u32, side: Side, price: f64, qty: f64, fee: f64) -> Fill {
        Fill {
            order: OrderId(0),
            inst: InstrumentId(inst),
            ts: 0,
            side,
            price: Price::from_f64(price),
            qty: Qty::from_f64(qty),
            fee: Money::from_f64(fee),
        }
    }

    fn usd(instruments: &[Instrument]) -> Portfolio {
        let first = vec![Price::from_f64(100.0); instruments.len()];
        Portfolio::new(instruments, "USD", Money::from_f64(10_000.0), &[], &first).unwrap()
    }

    #[test]
    fn long_then_sold_in_two_steps() {
        let mut p = usd(&[instrument("A", "USD", 1)]);
        let a = InstrumentId(0);
        p.apply(&fill(0, Side::Buy, 100.0, 10.0, 1.0));
        assert_eq!(p.cash("USD").to_f64(), 8_999.0);
        assert_eq!(p.equity(), 9_999.0, "cash plus 10 at the last price of 100");
        p.mark(a, Price::from_f64(110.0));
        assert_eq!(p.equity(), 10_099.0);
        p.apply(&fill(0, Side::Sell, 110.0, 4.0, 1.0));
        p.apply(&fill(0, Side::Sell, 120.0, 6.0, 1.0));
        assert_eq!(p.trades, [40.0, 120.0]);
        // Each pays its share of the buy's fee, 0.4 then 0.6, and all of its own.
        let returns = [
            (40.0 - 0.4 - 1.0) / 10_000.0,
            (120.0 - 0.6 - 1.0) / 10_000.0,
        ];
        for (got, want) in p.trade_returns.iter().zip(returns) {
            assert!(
                (got - want).abs() < 1e-15,
                "{:?}, of the 10,000 it opened at",
                p.trade_returns
            );
        }
        assert_eq!(p.position(a).qty, Qty::ZERO);
        assert_eq!(p.position(a).realized.to_f64(), 160.0);
        assert_eq!(p.cash("USD").to_f64(), 10_157.0, "160 made, 3 in fees");
        p.mark(a, Price::from_f64(50.0));
        assert_eq!(p.equity(), 10_157.0, "nothing held");
        assert_eq!((p.fees, p.traded), (3.0, 1000.0 + 440.0 + 720.0));
    }

    #[test]
    fn short_flips_long_with_a_multiplier() {
        let mut p = usd(&[instrument("ES", "USD", 50)]);
        let es = InstrumentId(0);
        p.apply(&fill(0, Side::Sell, 100.0, 2.0, 0.0));
        assert_eq!(p.equity(), 10_000.0);
        p.mark(es, Price::from_f64(98.0));
        assert_eq!(p.equity(), 10_200.0, "2 contracts × 2 points × 50");
        p.apply(&fill(0, Side::Buy, 98.0, 3.0, 0.0));
        assert_eq!(p.trades, [200.0]);
        assert_eq!(p.position(es).qty, Qty::from_f64(1.0));
        assert_eq!(
            p.position(es).avg,
            Price::from_f64(98.0),
            "the flip opens at its price"
        );
        p.mark(es, Price::from_f64(99.0));
        assert_eq!(p.equity(), 10_250.0);
        p.apply(&fill(0, Side::Sell, 99.0, 1.0, 0.0));
        assert_eq!(
            p.trade_returns,
            [0.02, 50.0 / 10_200.0],
            "the long opened at the flip, with 10,200"
        );
    }

    #[test]
    fn a_flip_splits_its_fee_between_the_trade_it_closes_and_the_one_it_opens() {
        let mut p = usd(&[instrument("A", "USD", 1)]);
        p.apply(&fill(0, Side::Buy, 100.0, 10.0, 2.0));
        // 15 sold: 10 close the long, paying 2 of the fee, and 5 open a short with the other 1.
        p.apply(&fill(0, Side::Sell, 110.0, 15.0, 3.0));
        p.apply(&fill(0, Side::Buy, 100.0, 5.0, 1.0));
        assert_eq!(p.trades, [100.0, 50.0]);
        // The short opened on 9,998: 8,998 in cash and 10 held at the last price of 100.
        assert_eq!(p.trade_returns, [96.0 / 10_000.0, 48.0 / 9_998.0]);
    }

    #[test]
    fn held_positions_trade_from_the_equity_they_came_with() {
        let mut p = usd(&[instrument("A", "USD", 1)]);
        let a = InstrumentId(0);
        p.mark(a, Price::from_f64(110.0));
        // A buy whose fee no trade pays: the venue says it's gone.
        p.apply(&fill(0, Side::Buy, 110.0, 1.0, 5.0));
        p.hold(a, Qty::ZERO, None);
        // As a venue's account comes: its cash, then its positions.
        p.set_cash(Money::from_f64(550.0));
        p.hold(a, Qty::from_f64(5.0), Some(Price::from_f64(90.0)));
        p.hold(a, Qty::from_f64(6.0), Some(Price::from_f64(90.0)));
        p.apply(&fill(0, Side::Sell, 110.0, 6.0, 0.0));
        assert_eq!(
            p.trade_returns,
            [120.0 / 1_100.0],
            "adding keeps when it opened"
        );
    }

    #[test]
    fn held_positions_come_from_the_venue_without_trading() {
        let mut p = usd(&[instrument("A", "USD", 1)]);
        let a = InstrumentId(0);
        p.mark(a, Price::from_f64(110.0));
        // A futures account: 5 bought at 90, with its wallet's cash less their cost.
        p.hold(a, Qty::from_f64(5.0), Some(Price::from_f64(90.0)));
        p.set_cash(Money::from_f64(1_000.0 - 450.0));
        assert_eq!(
            p.equity(),
            1_100.0,
            "1,000 in the wallet and 100 unrealized"
        );
        assert_eq!(p.position(a).avg, Price::from_f64(90.0));
        assert_eq!((p.trades.len(), p.traded), (0, 0.0), "no trade");
        // Spot says no price: the same quantity keeps the run's, another takes the last price.
        p.hold(a, Qty::from_f64(5.0), None);
        assert_eq!(p.position(a).avg, Price::from_f64(90.0));
        p.hold(a, Qty::from_f64(-2.0), None);
        assert_eq!(p.position(a).avg, Price::from_f64(110.0));
        p.mark(a, Price::from_f64(100.0));
        assert_eq!(p.equity(), 550.0 - 200.0, "short 2 marked at 100");
        p.hold(a, Qty::ZERO, None);
        assert_eq!((p.position(a).avg, p.equity()), (Price::ZERO, 550.0));
    }

    #[test]
    fn foreign_positions_are_worth_their_rate() {
        let instruments = [
            instrument("SAP", "EUR", 1),
            instrument("EURUSD=X", "USD", 1),
        ];
        let fx = [("EUR".to_owned(), InstrumentId(1))];
        let first = [Price::from_f64(100.0), Price::from_f64(1.10)];
        let mut p =
            Portfolio::new(&instruments, "USD", Money::from_f64(10_000.0), &fx, &first).unwrap();
        p.apply(&fill(0, Side::Buy, 100.0, 10.0, 0.0));
        assert_eq!(p.cash("EUR").to_f64(), -1_000.0, "bought on euro credit");
        assert!((p.equity() - 10_000.0).abs() < 1e-9);
        p.mark(InstrumentId(0), Price::from_f64(110.0));
        p.mark(InstrumentId(1), Price::from_f64(1.20));
        assert!(
            (p.equity() - 10_120.0).abs() < 1e-9,
            "100 euros made, at 1.20"
        );
        assert!((p.exposure(InstrumentId(0), Qty::from_f64(10.0)) - 1_320.0).abs() < 1e-9);
        let err = Portfolio::new(&instruments, "USD", Money::ZERO, &[], &first).err();
        assert_eq!(
            err.as_deref(),
            Some("no EUR/USD rate to value EUR positions in USD")
        );
    }
}
