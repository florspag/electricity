//! Perfect-foresight schedule optimisation by dynamic programming.

use crate::dayahead::battery::{Action, BatterySpec};

/// Best charge/discharge schedule for a known price vector.
///
/// State of charge is discretised in steps of `power * dt` (one full-power period),
/// so the result is exact when capacity is a multiple of that step. Energy left
/// in the battery at the end is valued at zero.
pub fn optimal_schedule(
    prices: &[f64],
    spec: &BatterySpec,
    dt_hours: f64,
    start_soc: f64,
) -> Vec<Action> {
    let step = spec.power_mw * dt_hours;
    let max_level = (spec.capacity_mwh / step + 1e-9).floor() as usize;
    let start = ((start_soc / step + 1e-9).floor() as usize).min(max_level);
    let buy = |p: f64| -(p + spec.fee_per_mwh) * step;
    let sell = |p: f64| (p - spec.fee_per_mwh) * step * spec.efficiency;

    // Backward pass: value[l] = best cash obtainable from t onwards at level l.
    let mut value = vec![0.0; max_level + 1];
    let mut choice = vec![vec![Action::Idle; max_level + 1]; prices.len()];
    for (t, &p) in prices.iter().enumerate().rev() {
        let mut current = vec![0.0; max_level + 1];
        for l in 0..=max_level {
            let mut best = (value[l], Action::Idle);
            if l < max_level {
                let v = buy(p) + value[l + 1];
                if v > best.0 {
                    best = (v, Action::Charge);
                }
            }
            if l > 0 {
                let v = sell(p) + value[l - 1];
                if v > best.0 {
                    best = (v, Action::Discharge);
                }
            }
            current[l] = best.0;
            choice[t][l] = best.1;
        }
        value = current;
    }

    // Forward pass: follow the decisions from the starting level.
    let mut level = start;
    choice
        .iter()
        .map(|row| {
            let a = row[level];
            match a {
                Action::Charge => level += 1,
                Action::Discharge => level -= 1,
                Action::Idle => {}
            }
            a
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn spec(fee: f64) -> BatterySpec {
        BatterySpec {
            capacity_mwh: 1.0,
            power_mw: 1.0,
            efficiency: 1.0,
            fee_per_mwh: fee,
        }
    }

    #[test]
    fn buys_low_sells_high() {
        let plan = optimal_schedule(&[50.0, 10.0, 30.0, 90.0], &spec(0.0), 1.0, 0.0);
        assert_eq!(plan, vec![Idle, Charge, Idle, Discharge]);
    }

    #[test]
    fn skips_trades_that_fees_make_unprofitable() {
        let plan = optimal_schedule(&[10.0, 14.0], &spec(3.0), 1.0, 0.0);
        assert_eq!(plan, vec![Idle, Idle]);
    }

    #[test]
    fn sells_existing_charge() {
        let plan = optimal_schedule(&[40.0, 80.0], &spec(0.0), 1.0, 1.0);
        assert_eq!(plan, vec![Idle, Discharge]);
    }
}
