use super::{MarketView, Strategy};
use crate::dayahead::battery::{Action, Battery};
use crate::dayahead::optimizer::optimal_schedule;

/// Solves each delivery day optimally (DP) once its prices are known.
/// This is the best a price-taker can do with day-ahead information only,
/// and a natural benchmark for the other strategies.
#[derive(Default)]
pub struct DayAheadOptimal {
    plan: Vec<Action>,
    day_start: usize,
}

impl Strategy for DayAheadOptimal {
    fn name(&self) -> String {
        "da-optimal".into()
    }

    fn decide(&mut self, view: &MarketView, battery: &Battery) -> Action {
        if view.is_day_start() {
            self.plan = optimal_schedule(
                view.day_prices(),
                battery.spec(),
                view.dt_hours,
                battery.soc_mwh(),
            );
            self.day_start = view.day.start;
        }
        self.plan[view.t - self.day_start]
    }
}
