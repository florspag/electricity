//! Physical battery model and how its actions settle against market prices.

use anyhow::{Result, ensure};

/// What the battery does during one delivery period. Charging and discharging
/// always happen at full rated power (clamped by state of charge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Charge,
    Idle,
    Discharge,
}

#[derive(Debug, Clone, Copy)]
pub struct BatterySpec {
    /// Usable energy capacity, MWh.
    pub capacity_mwh: f64,
    /// Max charge/discharge power, MW.
    pub power_mw: f64,
    /// Round-trip efficiency in (0, 1], applied when discharging.
    pub efficiency: f64,
    /// Cost per MWh traded (exchange fees + degradation), EUR/MWh.
    pub fee_per_mwh: f64,
}

impl BatterySpec {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.capacity_mwh > 0.0, "capacity must be positive");
        ensure!(self.power_mw > 0.0, "power must be positive");
        ensure!(
            self.efficiency > 0.0 && self.efficiency <= 1.0,
            "efficiency must be in (0, 1]"
        );
        ensure!(self.fee_per_mwh >= 0.0, "fee must be non-negative");
        Ok(())
    }
}

/// Result of applying one action for one period.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Fill {
    /// Energy bought from the grid, MWh.
    pub bought_mwh: f64,
    /// Energy delivered to the grid, MWh (after efficiency losses).
    pub sold_mwh: f64,
    /// Net cash flow, EUR (positive = money received).
    pub cash: f64,
}

#[derive(Debug, Clone)]
pub struct Battery {
    spec: BatterySpec,
    soc_mwh: f64,
}

impl Battery {
    pub fn new(spec: BatterySpec) -> Self {
        Self { spec, soc_mwh: 0.0 }
    }

    pub fn spec(&self) -> &BatterySpec {
        &self.spec
    }

    pub fn soc_mwh(&self) -> f64 {
        self.soc_mwh
    }

    pub fn apply(&mut self, action: Action, price: f64, dt_hours: f64) -> Fill {
        let max_energy = self.spec.power_mw * dt_hours;
        match action {
            Action::Idle => Fill::default(),
            Action::Charge => {
                let e = max_energy
                    .min(self.spec.capacity_mwh - self.soc_mwh)
                    .max(0.0);
                self.soc_mwh += e;
                Fill {
                    bought_mwh: e,
                    sold_mwh: 0.0,
                    cash: -(price + self.spec.fee_per_mwh) * e,
                }
            }
            Action::Discharge => {
                let e = max_energy.min(self.soc_mwh).max(0.0);
                self.soc_mwh -= e;
                let delivered = e * self.spec.efficiency;
                Fill {
                    bought_mwh: 0.0,
                    sold_mwh: delivered,
                    cash: (price - self.spec.fee_per_mwh) * delivered,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> BatterySpec {
        BatterySpec {
            capacity_mwh: 2.0,
            power_mw: 1.0,
            efficiency: 0.9,
            fee_per_mwh: 1.0,
        }
    }

    #[test]
    fn respects_capacity_and_empty_limits() {
        let mut b = Battery::new(spec());
        assert_eq!(b.apply(Action::Discharge, 100.0, 1.0), Fill::default());
        b.apply(Action::Charge, 10.0, 1.0);
        b.apply(Action::Charge, 10.0, 1.0);
        let f = b.apply(Action::Charge, 10.0, 1.0);
        assert_eq!(f.bought_mwh, 0.0);
        assert_eq!(b.soc_mwh(), 2.0);
    }

    #[test]
    fn settles_cash_with_fees_and_losses() {
        let mut b = Battery::new(spec());
        let buy = b.apply(Action::Charge, 20.0, 1.0);
        assert_eq!(buy.cash, -21.0);
        let sell = b.apply(Action::Discharge, 100.0, 1.0);
        assert!((sell.cash - 0.9 * 99.0).abs() < 1e-9);
    }

    #[test]
    fn charging_at_negative_prices_earns_money() {
        let mut b = Battery::new(spec());
        assert!(b.apply(Action::Charge, -30.0, 1.0).cash > 0.0);
    }
}
