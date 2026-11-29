use super::{MarketView, Strategy};
use crate::dayahead::battery::{Action, Battery};

/// Classic heuristic: once day-ahead prices are known, charge in the cheapest
/// periods and discharge in the most expensive ones, if the spread pays for
/// losses and fees. Ignores ordering, so it misses some value when the peak
/// comes before the trough.
pub struct DailySpread {
    /// Minimum net margin per MWh required to trade the day, EUR/MWh.
    pub min_spread: f64,
    plan: Vec<Action>,
    day_start: usize,
}

impl DailySpread {
    pub fn new(min_spread: f64) -> Self {
        Self {
            min_spread,
            plan: Vec::new(),
            day_start: 0,
        }
    }
}

impl Strategy for DailySpread {
    fn name(&self) -> String {
        "daily-spread".into()
    }

    fn decide(&mut self, view: &MarketView, battery: &Battery) -> Action {
        if view.is_day_start() {
            let spec = battery.spec();
            let prices = view.day_prices();
            let periods_to_fill =
                (spec.capacity_mwh / (spec.power_mw * view.dt_hours)).ceil() as usize;
            let k = periods_to_fill.min(prices.len() / 2);

            let mut order: Vec<usize> = (0..prices.len()).collect();
            order.sort_by(|&a, &b| prices[a].total_cmp(&prices[b]));
            let (cheap, expensive) = (&order[..k], &order[order.len() - k..]);
            let avg = |idx: &[usize]| idx.iter().map(|&i| prices[i]).sum::<f64>() / k.max(1) as f64;
            let margin = (avg(expensive) - spec.fee_per_mwh) * spec.efficiency
                - avg(cheap)
                - spec.fee_per_mwh;

            self.plan = vec![Action::Idle; prices.len()];
            self.day_start = view.day.start;
            if k > 0 && margin >= self.min_spread {
                cheap.iter().for_each(|&i| self.plan[i] = Action::Charge);
                expensive
                    .iter()
                    .for_each(|&i| self.plan[i] = Action::Discharge);
            }
        }
        self.plan[view.t - self.day_start]
    }
}
