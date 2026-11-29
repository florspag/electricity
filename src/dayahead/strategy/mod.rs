//! Trading strategies.
//!
//! A strategy is asked for one [`Action`] per delivery period. It only sees what
//! a real day-ahead trader would: the auction clears every period of a delivery
//! day at once, so prices up to the end of the *current* day are visible, but
//! nothing beyond it.

mod da_optimal;
mod daily_spread;
mod threshold;

use std::ops::Range;

pub use da_optimal::DayAheadOptimal;
pub use daily_spread::DailySpread;
pub use threshold::RollingThreshold;

use crate::dayahead::battery::{Action, Battery};

pub struct MarketView<'a> {
    /// Index of the period being decided.
    pub t: usize,
    /// All visible prices: history plus the rest of the current delivery day.
    pub prices: &'a [f64],
    /// Index range of the current delivery day within `prices`.
    pub day: Range<usize>,
    /// Length of one period in hours.
    pub dt_hours: f64,
}

impl MarketView<'_> {
    pub fn price(&self) -> f64 {
        self.prices[self.t]
    }

    pub fn day_prices(&self) -> &[f64] {
        &self.prices[self.day.clone()]
    }

    pub fn is_day_start(&self) -> bool {
        self.t == self.day.start
    }
}

pub trait Strategy {
    fn name(&self) -> String;
    fn decide(&mut self, view: &MarketView, battery: &Battery) -> Action;
}
