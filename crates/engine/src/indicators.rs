//! Indicators that update in O(1) per bar, allocating only when made.

/// Simple moving average of the last `n` values.
pub struct Sma {
    window: Vec<f64>,
    next: usize,
    sum: f64,
    filled: bool,
}

impl Sma {
    pub fn new(n: usize) -> Sma {
        Sma {
            window: vec![0.0; n.max(1)],
            next: 0,
            sum: 0.0,
            filled: false,
        }
    }

    pub fn update(&mut self, value: f64) {
        self.sum += value - self.window[self.next];
        self.window[self.next] = value;
        self.next += 1;
        if self.next == self.window.len() {
            self.next = 0;
            self.filled = true;
        }
    }

    /// `None` until `n` values have come.
    pub fn value(&self) -> Option<f64> {
        self.filled.then(|| self.sum / self.window.len() as f64)
    }
}

/// Exponential moving average with smoothing 2 / (n + 1), seeded with the first value.
pub struct Ema {
    alpha: f64,
    value: Option<f64>,
}

impl Ema {
    pub fn new(n: usize) -> Ema {
        Ema {
            alpha: 2.0 / (n.max(1) as f64 + 1.0),
            value: None,
        }
    }

    pub fn update(&mut self, value: f64) {
        self.value = Some(match self.value {
            Some(last) => last + self.alpha * (value - last),
            None => value,
        });
    }

    pub fn value(&self) -> Option<f64> {
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sma_waits_for_its_window_then_slides() {
        let mut sma = Sma::new(3);
        sma.update(1.0);
        sma.update(2.0);
        assert_eq!(sma.value(), None);
        sma.update(3.0);
        assert_eq!(sma.value(), Some(2.0));
        sma.update(10.0);
        assert_eq!(sma.value(), Some(5.0));
    }

    #[test]
    fn ema_starts_at_the_first_value() {
        let mut ema = Ema::new(3);
        ema.update(10.0);
        assert_eq!(ema.value(), Some(10.0));
        ema.update(20.0);
        assert_eq!(ema.value(), Some(15.0));
    }

    #[test]
    fn sma_of_a_zero_window_is_the_last_value() {
        let mut sma = Sma::new(0);
        sma.update(4.0);
        assert_eq!(sma.value(), Some(4.0));
        sma.update(7.0);
        assert_eq!(sma.value(), Some(7.0));
    }

    #[test]
    fn ema_converges_to_a_constant_input() {
        let mut ema = Ema::new(10);
        ema.update(0.0);
        for _ in 0..500 {
            ema.update(50.0);
        }
        assert!((ema.value().unwrap() - 50.0).abs() < 1e-9);
    }
}
