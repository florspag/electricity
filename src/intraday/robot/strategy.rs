//! Asset-backed wind hedging: keep the committed position equal to the latest
//! production forecast, executing the gap with a schedule that becomes more
//! aggressive as gate closure approaches.

use super::OrderIntent;
use crate::intraday::orderbook::OrderBook;
use crate::intraday::*;

#[derive(Debug, Clone)]
pub struct HedgeConfig {
    /// Gaps smaller than this are left to imbalance settlement, MW.
    pub deadband_mw: f64,
    /// Each product is rebalanced every `slice_every_min` minutes.
    pub slice_every_min: Minute,
    /// Within this many minutes of gate closure, cross the spread.
    pub aggressive_window_min: Minute,
    pub max_child_mw: f64,
}

impl Default for HedgeConfig {
    fn default() -> Self {
        Self {
            deadband_mw: 0.5,
            slice_every_min: 5,
            aggressive_window_min: 60,
            max_child_mw: 10.0,
        }
    }
}

pub struct WindHedge {
    pub cfg: HedgeConfig,
}

impl WindHedge {
    /// Next child order for a product, or `None` if the position is close enough to target.
    ///
    /// - quantity: the remaining gap spread evenly over the slices left before
    ///   gate closure (TWAP), capped at `max_child_mw`;
    /// - price: passive (one tick inside the spread, never through the
    ///   reference) far from gate closure, then take liquidity.
    pub fn child_order(
        &self,
        product: ProductId,
        forecast_mw: f64,
        net_sold: Qty,
        minutes_to_gate: Minute,
        book: &OrderBook,
        reference: f64,
    ) -> Option<OrderIntent> {
        let gap = lots(forecast_mw) - net_sold; // > 0: sell more, < 0: buy back
        if mw(gap.abs()) < self.cfg.deadband_mw {
            return None;
        }
        let side = if gap > 0 { Side::Sell } else { Side::Buy };
        let slices_left = (minutes_to_gate / self.cfg.slice_every_min).max(1);
        let qty = (gap.abs() + slices_left - 1) / slices_left;
        let qty = qty
            .max(lots(1.0))
            .min(gap.abs())
            .min(lots(self.cfg.max_child_mw));

        let aggressive = minutes_to_gate <= self.cfg.aggressive_window_min;
        let reference_ticks = ticks(reference);
        let (price, reason) = match (side, aggressive) {
            (Side::Buy, true) => (book.best_ask().map(|(p, _)| p), "take"),
            (Side::Sell, true) => (book.best_bid().map(|(p, _)| p), "take"),
            (Side::Buy, false) => (
                book.best_bid().map(|(p, _)| (p + 1).min(reference_ticks)),
                "passive",
            ),
            (Side::Sell, false) => (
                book.best_ask().map(|(p, _)| (p - 1).max(reference_ticks)),
                "passive",
            ),
        };
        let price = price.unwrap_or(reference_ticks);
        Some(OrderIntent {
            product,
            side,
            price,
            qty,
            reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intraday::orderbook::TimeInForce;

    fn book() -> OrderBook {
        let mut b = OrderBook::new();
        b.submit(1, 1, Side::Buy, 7900, 50, TimeInForce::Gtc);
        b.submit(2, 1, Side::Sell, 8100, 50, TimeInForce::Gtc);
        b
    }

    fn strategy() -> WindHedge {
        WindHedge {
            cfg: HedgeConfig::default(),
        }
    }

    #[test]
    fn buys_back_when_forecast_drops() {
        let o = strategy()
            .child_order(0, 40.0, lots(50.0), 600, &book(), 80.0)
            .unwrap();
        assert_eq!(o.side, Side::Buy);
        assert_eq!(o.price, 7901, "passive: one tick above best bid");
        assert_eq!(o.qty, lots(1.0), "10 MW over 120 slices, floored at 1 MW");
    }

    #[test]
    fn crosses_the_spread_near_gate_closure() {
        let o = strategy()
            .child_order(0, 60.0, lots(50.0), 30, &book(), 80.0)
            .unwrap();
        assert_eq!((o.side, o.price), (Side::Sell, 7900));
        assert_eq!(o.qty, lots(10.0) / 6 + 1);
    }

    #[test]
    fn respects_deadband() {
        assert!(
            strategy()
                .child_order(0, 50.3, lots(50.0), 300, &book(), 80.0)
                .is_none()
        );
    }
}
