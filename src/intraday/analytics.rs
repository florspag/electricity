//! Streaming indicators, O(1) amortised per update.

use std::collections::VecDeque;

use super::{Minute, Price, Qty, eur, mw};

/// Volume-weighted average price over a sliding time window.
#[derive(Debug, Clone)]
pub struct RollingVwap {
    window: Minute,
    trades: VecDeque<(Minute, f64, f64)>,
    price_volume: f64,
    volume: f64,
}

impl RollingVwap {
    pub fn new(window: Minute) -> Self {
        Self {
            window,
            trades: VecDeque::new(),
            price_volume: 0.0,
            volume: 0.0,
        }
    }

    pub fn push(&mut self, minute: Minute, price: Price, qty: Qty) {
        let (p, q) = (eur(price), mw(qty));
        self.price_volume += p * q;
        self.volume += q;
        self.trades.push_back((minute, p, q));
    }

    /// VWAP of trades in `(now - window, now]`, or `None` if there were none.
    pub fn value(&mut self, now: Minute) -> Option<f64> {
        while let Some(&(t, p, q)) = self.trades.front() {
            if t > now - self.window {
                break;
            }
            self.price_volume -= p * q;
            self.volume -= q;
            self.trades.pop_front();
        }
        if self.trades.is_empty() {
            // Reset to avoid accumulating floating-point drift.
            self.price_volume = 0.0;
            self.volume = 0.0;
            return None;
        }
        Some(self.price_volume / self.volume)
    }
}

/// Simple moving average over the last `n` values.
#[derive(Debug, Clone)]
pub struct MovingAverage {
    n: usize,
    values: VecDeque<f64>,
    sum: f64,
}

impl MovingAverage {
    pub fn new(n: usize) -> Self {
        assert!(n > 0);
        Self {
            n,
            values: VecDeque::with_capacity(n),
            sum: 0.0,
        }
    }

    /// Add a value and return the current average.
    pub fn push(&mut self, x: f64) -> f64 {
        self.values.push_back(x);
        self.sum += x;
        if self.values.len() > self.n {
            self.sum -= self.values.pop_front().unwrap();
        }
        self.sum / self.values.len() as f64
    }

    pub fn is_full(&self) -> bool {
        self.values.len() == self.n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vwap_weights_by_volume_and_expires_old_trades() {
        let mut v = RollingVwap::new(10);
        assert_eq!(v.value(0), None);
        v.push(0, 5000, 10); // 50 EUR, 1 MW
        v.push(5, 6000, 30); // 60 EUR, 3 MW
        assert!((v.value(5).unwrap() - 57.5).abs() < 1e-9);
        assert!((v.value(12).unwrap() - 60.0).abs() < 1e-9);
        assert_eq!(v.value(20), None);
    }

    #[test]
    fn moving_average_slides() {
        let mut m = MovingAverage::new(3);
        assert_eq!(m.push(1.0), 1.0);
        assert_eq!(m.push(2.0), 1.5);
        assert_eq!(m.push(3.0), 2.0);
        assert!(m.is_full());
        assert_eq!(m.push(10.0), 5.0);
    }
}
