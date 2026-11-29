//! Pre-trade risk controls and the kill switch. Every order goes through
//! `check` before it reaches the gateway.

use serde::{Deserialize, Serialize};

use super::OrderIntent;
use crate::intraday::*;

#[derive(Debug, Clone)]
pub struct RiskLimits {
    pub max_order_mw: f64,
    /// Allowed range for the net sold position of a product, MW.
    pub min_net_sold_mw: f64,
    pub max_net_sold_mw: f64,
    /// Max distance between the order price and the reference price, EUR/MWh.
    pub price_collar_eur: f64,
    pub max_orders_per_minute: u32,
    /// Kill switch threshold on intraday mark-to-market, EUR.
    pub max_intraday_loss_eur: f64,
    /// Kill switch after this many exchange rejects in a row.
    pub max_consecutive_rejects: u32,
}

impl RiskLimits {
    pub fn for_capacity(capacity_mw: f64) -> Self {
        Self {
            max_order_mw: 15.0,
            min_net_sold_mw: -5.0,
            max_net_sold_mw: capacity_mw * 1.1,
            price_collar_eur: 40.0,
            max_orders_per_minute: 60,
            max_intraday_loss_eur: 100_000.0,
            max_consecutive_rejects: 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskCheck {
    KillSwitch,
    OrderSize,
    PositionLimit,
    PriceCollar,
    Throttle,
}

pub struct RiskEngine {
    pub limits: RiskLimits,
    killed: Option<String>,
    window: (Minute, u32),
    consecutive_rejects: u32,
    pub rejects: usize,
}

impl RiskEngine {
    pub fn new(limits: RiskLimits) -> Self {
        Self {
            limits,
            killed: None,
            window: (Minute::MIN, 0),
            consecutive_rejects: 0,
            rejects: 0,
        }
    }

    /// `net_sold` is the current committed position of the product and
    /// `reference` a recent market price for it (EUR/MWh).
    pub fn check(
        &mut self,
        now: Minute,
        order: &OrderIntent,
        net_sold: Qty,
        reference: f64,
    ) -> Result<(), RiskCheck> {
        let result = self.evaluate(now, order, net_sold, reference);
        if result.is_err() {
            self.rejects += 1;
        }
        result
    }

    fn evaluate(
        &mut self,
        now: Minute,
        order: &OrderIntent,
        net_sold: Qty,
        reference: f64,
    ) -> Result<(), RiskCheck> {
        let l = &self.limits;
        if self.killed.is_some() {
            return Err(RiskCheck::KillSwitch);
        }
        if order.qty <= 0 || mw(order.qty) > l.max_order_mw {
            return Err(RiskCheck::OrderSize);
        }
        let after = match order.side {
            Side::Sell => net_sold + order.qty,
            Side::Buy => net_sold - order.qty,
        };
        if mw(after) > l.max_net_sold_mw || mw(after) < l.min_net_sold_mw {
            return Err(RiskCheck::PositionLimit);
        }
        if (eur(order.price) - reference).abs() > l.price_collar_eur {
            return Err(RiskCheck::PriceCollar);
        }
        if self.window.0 != now {
            self.window = (now, 0);
        }
        if self.window.1 >= l.max_orders_per_minute {
            return Err(RiskCheck::Throttle);
        }
        self.window.1 += 1;
        Ok(())
    }

    /// Track exchange responses; returns a kill reason if too many rejects in a row.
    pub fn on_exchange_response(&mut self, accepted: bool) -> Option<String> {
        self.consecutive_rejects = if accepted {
            0
        } else {
            self.consecutive_rejects + 1
        };
        (self.consecutive_rejects >= self.limits.max_consecutive_rejects)
            .then(|| format!("{} consecutive exchange rejects", self.consecutive_rejects))
    }

    pub fn check_loss(&self, intraday_mtm: f64) -> Option<String> {
        (intraday_mtm < -self.limits.max_intraday_loss_eur)
            .then(|| format!("intraday loss {intraday_mtm:.0} EUR beyond limit"))
    }

    pub fn kill(&mut self, reason: String) {
        self.killed.get_or_insert(reason);
    }

    pub fn kill_reason(&self) -> Option<&str> {
        self.killed.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(side: Side, price_eur: f64, mw_: f64) -> OrderIntent {
        OrderIntent {
            product: 0,
            side,
            price: ticks(price_eur),
            qty: lots(mw_),
            reason: "test",
        }
    }

    fn engine() -> RiskEngine {
        RiskEngine::new(RiskLimits::for_capacity(100.0))
    }

    #[test]
    fn accepts_a_sane_order() {
        assert_eq!(
            engine().check(0, &order(Side::Buy, 80.0, 5.0), lots(50.0), 82.0),
            Ok(())
        );
    }

    #[test]
    fn catches_fat_finger_price_and_size() {
        let mut r = engine();
        assert_eq!(
            r.check(0, &order(Side::Sell, 800.0, 5.0), lots(50.0), 80.0),
            Err(RiskCheck::PriceCollar)
        );
        assert_eq!(
            r.check(0, &order(Side::Sell, 80.0, 50.0), lots(50.0), 80.0),
            Err(RiskCheck::OrderSize)
        );
        assert_eq!(r.rejects, 2);
    }

    #[test]
    fn position_limits_include_the_new_order() {
        let mut r = engine();
        assert_eq!(
            r.check(0, &order(Side::Sell, 80.0, 10.0), lots(105.0), 80.0),
            Err(RiskCheck::PositionLimit)
        );
        assert_eq!(
            r.check(0, &order(Side::Buy, 80.0, 10.0), lots(2.0), 80.0),
            Err(RiskCheck::PositionLimit)
        );
    }

    #[test]
    fn throttles_per_minute() {
        let mut r = engine();
        r.limits.max_orders_per_minute = 2;
        let o = order(Side::Buy, 80.0, 1.0);
        assert!(r.check(5, &o, lots(50.0), 80.0).is_ok());
        assert!(r.check(5, &o, lots(50.0), 80.0).is_ok());
        assert_eq!(r.check(5, &o, lots(50.0), 80.0), Err(RiskCheck::Throttle));
        assert!(r.check(6, &o, lots(50.0), 80.0).is_ok());
    }

    #[test]
    fn kill_switch_blocks_everything_and_keeps_first_reason() {
        let mut r = engine();
        r.kill("manual".into());
        r.kill("other".into());
        assert_eq!(
            r.check(0, &order(Side::Buy, 80.0, 1.0), lots(50.0), 80.0),
            Err(RiskCheck::KillSwitch)
        );
        assert_eq!(r.kill_reason(), Some("manual"));
    }

    #[test]
    fn consecutive_rejects_trip_the_kill_switch() {
        let mut r = engine();
        for _ in 0..4 {
            assert_eq!(r.on_exchange_response(false), None);
        }
        assert!(r.on_exchange_response(false).is_some());
        assert_eq!(r.on_exchange_response(true), None);
    }
}
