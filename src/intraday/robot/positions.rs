//! Per-product positions and cash. Fills are deduplicated by trade id, so
//! applying the same execution twice (live report + drop copy) is harmless.

use std::collections::HashSet;

use crate::intraday::exchange::Execution;
use crate::intraday::*;

#[derive(Debug, Clone, Copy, Default)]
pub struct ProductPosition {
    pub da_sold: Qty,
    pub da_price: f64,
    pub bought: Qty,
    pub sold: Qty,
    /// Intraday cash, EUR (sales positive, purchases negative).
    pub cash: f64,
}

impl ProductPosition {
    /// What the farm has committed to deliver, in lots.
    pub fn net_sold(&self) -> Qty {
        self.da_sold + self.sold - self.bought
    }

    pub fn da_revenue(&self) -> f64 {
        mw(self.da_sold) * self.da_price * QH_HOURS
    }
}

#[derive(Debug, Clone)]
pub struct Positions {
    pub products: Vec<ProductPosition>,
    seen: HashSet<TradeId>,
}

impl Positions {
    pub fn new(products: usize) -> Self {
        Self {
            products: vec![ProductPosition::default(); products],
            seen: HashSet::new(),
        }
    }

    /// Returns false if this trade was already applied.
    pub fn apply(&mut self, e: &Execution) -> bool {
        if !self.seen.insert(e.trade_id) {
            return false;
        }
        let pos = &mut self.products[e.product];
        match e.side {
            Side::Buy => {
                pos.bought += e.qty;
                pos.cash -= notional(e.price, e.qty);
            }
            Side::Sell => {
                pos.sold += e.qty;
                pos.cash += notional(e.price, e.qty);
            }
        }
        true
    }

    pub fn intraday_cash(&self) -> f64 {
        self.products.iter().map(|p| p.cash).sum()
    }

    pub fn da_revenue(&self) -> f64 {
        self.products.iter().map(|p| p.da_revenue()).sum()
    }

    /// Mark-to-market P&L of intraday trades against `mark` (EUR/MWh per product).
    pub fn intraday_mtm(&self, mark: impl Fn(ProductId) -> Option<f64>) -> f64 {
        self.products
            .iter()
            .enumerate()
            .map(|(i, p)| p.cash + mark(i).map_or(0.0, |m| mw(p.bought - p.sold) * m * QH_HOURS))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_fills_are_ignored() {
        let mut pos = Positions::new(1);
        pos.products[0].da_sold = lots(50.0);
        let e = Execution {
            trade_id: 7,
            order_id: 1,
            product: 0,
            side: Side::Buy,
            price: 8000,
            qty: lots(10.0),
            minute: 0,
        };
        assert!(pos.apply(&e));
        assert!(!pos.apply(&e));
        assert_eq!(pos.products[0].net_sold(), lots(40.0));
        assert_eq!(pos.intraday_cash(), -200.0);
        assert_eq!(pos.intraday_mtm(|_| Some(90.0)), 25.0);
    }
}
