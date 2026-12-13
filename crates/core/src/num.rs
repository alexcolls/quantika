//! Fixed-point numbers. Prices and quantities are integers of 1e-9, so matching never compares
//! floats and a backtest gives the same result on every machine. Cash and PnL are `Money`, an
//! i128 of 1e-9, so `price × quantity` is exact before it is rounded once.
//!
//! ponytail: Qty is i64, so a quantity over 9.2e9 units (SHIB and the like) overflows. Make it
//! i128 when a venue needs that.

use std::fmt;
use std::ops::{Add, AddAssign, Mul, Neg, Sub, SubAssign};

use bytemuck::{Pod, Zeroable};

/// Units per 1.0.
pub const SCALE: i64 = 1_000_000_000;

macro_rules! fixed {
    ($name:ident, $raw:ty) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(transparent)]
        pub struct $name(pub $raw);

        impl $name {
            pub const ZERO: $name = $name(0);

            /// Rounded to the nearest 1e-9.
            pub fn from_f64(value: f64) -> $name {
                $name((value * SCALE as f64).round() as $raw)
            }

            pub fn to_f64(self) -> f64 {
                self.0 as f64 / SCALE as f64
            }

            pub fn abs(self) -> $name {
                $name(self.0.abs())
            }

            pub fn is_zero(self) -> bool {
                self.0 == 0
            }
        }

        impl Add for $name {
            type Output = $name;
            fn add(self, other: $name) -> $name {
                $name(self.0 + other.0)
            }
        }

        impl Sub for $name {
            type Output = $name;
            fn sub(self, other: $name) -> $name {
                $name(self.0 - other.0)
            }
        }

        impl Neg for $name {
            type Output = $name;
            fn neg(self) -> $name {
                $name(-self.0)
            }
        }

        impl AddAssign for $name {
            fn add_assign(&mut self, other: $name) {
                self.0 += other.0;
            }
        }

        impl SubAssign for $name {
            fn sub_assign(&mut self, other: $name) {
                self.0 -= other.0;
            }
        }

        /// Exact, without trailing zeros: `0.0001`, `47937.1`, `-3`. Venues take it as it is.
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                let raw = (self.0 as i128).unsigned_abs();
                let (whole, frac) = (raw / SCALE as u128, raw % SCALE as u128);
                let sign = if self.0 < 0 { "-" } else { "" };
                if frac == 0 {
                    return write!(f, "{sign}{whole}");
                }
                let digits = format!("{frac:09}");
                write!(f, "{sign}{whole}.{}", digits.trim_end_matches('0'))
            }
        }
    };
}

fixed!(Price, i64);
fixed!(Qty, i64);
fixed!(Money, i128);

// SAFETY: transparent wrappers of a plain integer, as bars store them.
unsafe impl Zeroable for Price {}
unsafe impl Pod for Price {}
unsafe impl Zeroable for Qty {}
unsafe impl Pod for Qty {}

impl Price {
    /// The nearest multiple of `tick`, halves up. A zero tick leaves it as it is.
    pub fn round_to(self, tick: Price) -> Price {
        if tick.0 <= 0 {
            return self;
        }
        let rest = self.0.rem_euclid(tick.0);
        let down = self.0 - rest;
        Price(if rest * 2 >= tick.0 {
            down + tick.0
        } else {
            down
        })
    }
}

impl Qty {
    /// Down to a multiple of `lot`, towards zero. A zero lot leaves it as it is.
    pub fn floor_to(self, lot: Qty) -> Qty {
        if lot.0 <= 0 {
            return self;
        }
        Qty(self.0 / lot.0 * lot.0)
    }
}

/// `price × qty × multiplier`, exact to 1e-9.
pub fn notional(price: Price, qty: Qty, multiplier: i64) -> Money {
    Money(price.0 as i128 * qty.0 as i128 * multiplier as i128 / SCALE as i128)
}

impl Mul<f64> for Money {
    type Output = Money;
    /// Scaled, for fees in basis points and FX rates: exact to f64's 15 digits.
    fn mul(self, factor: f64) -> Money {
        Money((self.0 as f64 * factor).round() as i128)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_is_exact_and_trims_zeros() {
        assert_eq!(Qty(10_000).to_string(), "0.00001");
        assert_eq!(Price::from_f64(47_937.1).to_string(), "47937.1");
        assert_eq!(Money(-3 * SCALE as i128).to_string(), "-3");
        assert_eq!(Price(1).to_string(), "0.000000001");
    }

    #[test]
    fn round_trips_and_rounds_at_a_billionth() {
        assert_eq!(Price::from_f64(123.45).0, 123_450_000_000);
        assert_eq!(Price::from_f64(-0.000_000_000_6).0, -1);
        assert_eq!(Price::from_f64(4500.123456789).to_f64(), 4500.123456789);
        assert_eq!(Qty::from_f64(0.000_000_01).0, 10, "a satoshi");
    }

    #[test]
    fn notional_is_exact() {
        // 0.1 × 3 is 0.30000000000000004 in f64, and exactly 0.3 here.
        let n = notional(Price::from_f64(0.1), Qty::from_f64(3.0), 1);
        assert_eq!(n, Money(300_000_000));
        let n = notional(Price::from_f64(4512.25), Qty::from_f64(2.0), 50);
        assert_eq!(n.to_f64(), 451_225.0, "two E-mini contracts");
        assert_eq!(
            notional(Price::from_f64(10.0), Qty::from_f64(-1.5), 1).to_f64(),
            -15.0
        );
    }

    #[test]
    fn ticks_and_lots() {
        let tick = Price::from_f64(0.01);
        assert_eq!(Price::from_f64(1.234).round_to(tick), Price::from_f64(1.23));
        assert_eq!(Price::from_f64(1.235).round_to(tick), Price::from_f64(1.24));
        assert_eq!(
            Price::from_f64(-1.234).round_to(tick),
            Price::from_f64(-1.23)
        );
        let lot = Qty::from_f64(1.0);
        assert_eq!(Qty::from_f64(2.9).floor_to(lot), Qty::from_f64(2.0));
        assert_eq!(Qty::from_f64(-2.9).floor_to(lot), Qty::from_f64(-2.0));
        assert_eq!(Qty::from_f64(2.9).floor_to(Qty::ZERO), Qty::from_f64(2.9));
    }

    #[test]
    fn money_scales() {
        assert_eq!((Money::from_f64(10_000.0) * 0.0005).to_f64(), 5.0);
    }
}
