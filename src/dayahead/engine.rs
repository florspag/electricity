//! Backtest loop and performance metrics.

use std::path::Path;

use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime};

use crate::dayahead::battery::{Action, Battery, BatterySpec};
use crate::dayahead::data::PriceSeries;
use crate::dayahead::strategy::{MarketView, Strategy};

#[derive(Debug, Clone)]
pub struct StepRecord {
    pub timestamp: NaiveDateTime,
    pub price: f64,
    pub action: Action,
    pub soc_mwh: f64,
    pub cash: f64,
    pub sold_mwh: f64,
}

#[derive(Debug, Clone)]
pub struct BacktestResult {
    pub strategy: String,
    pub spec: BatterySpec,
    pub steps: Vec<StepRecord>,
}

#[derive(Debug, Clone)]
pub struct Metrics {
    pub total_pnl: f64,
    pub days: usize,
    pub avg_daily_pnl: f64,
    /// Annualised Sharpe ratio of daily PnL (risk-free rate = 0).
    pub sharpe: f64,
    pub max_drawdown: f64,
    pub profitable_days: f64,
    /// Full equivalent cycles (energy discharged / capacity).
    pub cycles: f64,
}

pub fn run(series: &PriceSeries, spec: BatterySpec, strategy: &mut dyn Strategy) -> BacktestResult {
    let prices = series.prices();
    let dt = series.step_hours();
    let mut battery = Battery::new(spec);
    let mut steps = Vec::with_capacity(series.len());

    for day in series.day_ranges() {
        for t in day.clone() {
            let view = MarketView {
                t,
                prices: &prices[..day.end],
                day: day.clone(),
                dt_hours: dt,
            };
            let action = strategy.decide(&view, &battery);
            let fill = battery.apply(action, prices[t], dt);
            steps.push(StepRecord {
                timestamp: series.points()[t].timestamp,
                price: prices[t],
                action,
                soc_mwh: battery.soc_mwh(),
                cash: fill.cash,
                sold_mwh: fill.sold_mwh,
            });
        }
    }
    BacktestResult {
        strategy: strategy.name(),
        spec,
        steps,
    }
}

impl BacktestResult {
    pub fn daily_pnl(&self) -> Vec<(NaiveDate, f64)> {
        let mut out: Vec<(NaiveDate, f64)> = Vec::new();
        for s in &self.steps {
            let d = s.timestamp.date();
            match out.last_mut() {
                Some((day, pnl)) if *day == d => *pnl += s.cash,
                _ => out.push((d, s.cash)),
            }
        }
        out
    }

    pub fn metrics(&self) -> Metrics {
        let daily: Vec<f64> = self.daily_pnl().into_iter().map(|(_, p)| p).collect();
        let n = daily.len().max(1) as f64;
        let total: f64 = daily.iter().sum();
        let mean = total / n;
        let var = daily.iter().map(|p| (p - mean).powi(2)).sum::<f64>() / (n - 1.0).max(1.0);
        let sharpe = if var > 0.0 {
            mean / var.sqrt() * 365f64.sqrt()
        } else {
            0.0
        };

        let (mut equity, mut peak, mut max_dd) = (0.0f64, 0.0f64, 0.0f64);
        for p in &daily {
            equity += p;
            peak = peak.max(equity);
            max_dd = max_dd.max(peak - equity);
        }
        let discharged: f64 = self
            .steps
            .iter()
            .map(|s| s.sold_mwh / self.spec.efficiency)
            .sum();

        Metrics {
            total_pnl: total,
            days: daily.len(),
            avg_daily_pnl: mean,
            sharpe,
            max_drawdown: max_dd,
            profitable_days: daily.iter().filter(|p| **p > 0.0).count() as f64 / n,
            cycles: discharged / self.spec.capacity_mwh,
        }
    }

    /// Write the per-period trade log with a running PnL column.
    pub fn write_csv(&self, path: &Path) -> Result<()> {
        let mut w = csv::Writer::from_path(path)?;
        w.write_record(["timestamp", "price", "action", "soc_mwh", "cash", "cum_pnl"])?;
        let mut cum = 0.0;
        for s in &self.steps {
            cum += s.cash;
            w.write_record([
                s.timestamp.format("%Y-%m-%d %H:%M").to_string(),
                format!("{:.2}", s.price),
                format!("{:?}", s.action).to_lowercase(),
                format!("{:.3}", s.soc_mwh),
                format!("{:.2}", s.cash),
                format!("{:.2}", cum),
            ])?;
        }
        w.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dayahead::data::synthetic;
    use crate::dayahead::strategy::{DailySpread, DayAheadOptimal, RollingThreshold};

    fn spec() -> BatterySpec {
        BatterySpec {
            capacity_mwh: 2.0,
            power_mw: 1.0,
            efficiency: 0.88,
            fee_per_mwh: 0.5,
        }
    }

    #[test]
    fn da_optimal_beats_heuristics() {
        let series = synthetic(120, 60, 7);
        let opt = run(&series, spec(), &mut DayAheadOptimal::default()).metrics();
        let spread = run(&series, spec(), &mut DailySpread::new(0.0)).metrics();
        let thr = run(&series, spec(), &mut RollingThreshold::default()).metrics();
        assert!(opt.total_pnl > 0.0);
        assert!(opt.total_pnl >= spread.total_pnl, "{opt:?} vs {spread:?}");
        assert!(opt.total_pnl >= thr.total_pnl, "{opt:?} vs {thr:?}");
    }

    #[test]
    fn soc_stays_within_bounds() {
        let series = synthetic(30, 15, 3);
        let r = run(&series, spec(), &mut RollingThreshold::default());
        assert!(
            r.steps
                .iter()
                .all(|s| (0.0..=2.0 + 1e-9).contains(&s.soc_mwh))
        );
    }
}
