use super::{MarketView, Strategy};
use crate::dayahead::battery::{Action, Battery};

/// Charge when the current price is below the `low` quantile of recent prices,
/// discharge when above the `high` quantile. Uses only past prices, so it
/// also works as a template for intraday / real-time strategies.
pub struct RollingThreshold {
    pub lookback_hours: f64,
    pub low: f64,
    pub high: f64,
}

impl Default for RollingThreshold {
    fn default() -> Self {
        Self {
            lookback_hours: 7.0 * 24.0,
            low: 0.25,
            high: 0.75,
        }
    }
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    let pos = q * (sorted.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
}

impl Strategy for RollingThreshold {
    fn name(&self) -> String {
        format!(
            "threshold(q{:.0}/q{:.0})",
            self.low * 100.0,
            self.high * 100.0
        )
    }

    fn decide(&mut self, view: &MarketView, battery: &Battery) -> Action {
        let n = (self.lookback_hours / view.dt_hours).round() as usize;
        let window = &view.prices[view.t.saturating_sub(n)..view.t];
        if window.len() < n / 2 {
            return Action::Idle; // warm-up
        }
        let mut sorted = window.to_vec();
        sorted.sort_by(f64::total_cmp);
        let (lo, hi) = (quantile(&sorted, self.low), quantile(&sorted, self.high));

        let spec = battery.spec();
        let p = view.price();
        // Only sell if it beats the typical buy price after losses and fees.
        if p >= hi && (p - spec.fee_per_mwh) * spec.efficiency > lo + spec.fee_per_mwh {
            Action::Discharge
        } else if p <= lo {
            Action::Charge
        } else {
            Action::Idle
        }
    }
}
