//! Rebuild positions and P&L from a journal, independently of the robot, and
//! check them against what the robot recorded. This is the audit trail test:
//! if the journal is complete, the numbers must match exactly.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result};

use super::journal::{Event, Record};
use super::{PRODUCTS, QH_HOURS, Side};

#[derive(Debug, Default)]
pub struct ReplayReport {
    pub events: usize,
    pub by_type: BTreeMap<String, usize>,
    pub fills_applied: usize,
    pub duplicate_fills: usize,
    pub settlement_mismatches: usize,
    pub da_revenue: f64,
    pub intraday_cash: f64,
    pub imbalance_cash: f64,
    pub recorded_total: Option<f64>,
}

impl ReplayReport {
    pub fn recomputed_total(&self) -> f64 {
        self.da_revenue + self.intraday_cash + self.imbalance_cash
    }

    pub fn ok(&self) -> bool {
        self.settlement_mismatches == 0
            && self
                .recorded_total
                .is_some_and(|t| (t - self.recomputed_total()).abs() < 0.01)
    }

    pub fn print(&self) {
        println!("{} events", self.events);
        for (k, n) in &self.by_type {
            println!("  {k:<20} {n:>7}");
        }
        println!(
            "\nfills applied {} (duplicates ignored: {})",
            self.fills_applied, self.duplicate_fills
        );
        println!("recomputed P&L  {:>12.2} EUR", self.recomputed_total());
        match self.recorded_total {
            Some(t) => println!("recorded P&L    {t:>12.2} EUR"),
            None => println!("recorded P&L    missing (session did not end cleanly)"),
        }
        println!("settlement mismatches: {}", self.settlement_mismatches);
        println!(
            "\nreplay {}",
            if self.ok() {
                "OK: journal fully explains the P&L"
            } else {
                "FAILED"
            }
        );
    }
}

pub fn replay(path: &Path) -> Result<ReplayReport> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut r = ReplayReport::default();
    let mut net_sold = vec![0.0; PRODUCTS];
    let mut seen = HashSet::new();

    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value =
            serde_json::from_str(&line).with_context(|| format!("line {}", i + 1))?;
        let kind = value["event"].as_str().unwrap_or("?").to_string();
        let rec: Record =
            serde_json::from_value(value).with_context(|| format!("line {}", i + 1))?;
        r.events += 1;
        *r.by_type.entry(kind).or_default() += 1;

        match rec.event {
            Event::DayAheadPosition {
                product,
                sold_mw,
                price,
            } => {
                net_sold[product] += sold_mw;
                r.da_revenue += sold_mw * price * QH_HOURS;
            }
            Event::Fill {
                trade_id,
                product,
                side,
                price,
                qty_mw,
                ..
            } => {
                if !seen.insert(trade_id) {
                    r.duplicate_fills += 1;
                    continue;
                }
                r.fills_applied += 1;
                let sign = if side == Side::Sell { 1.0 } else { -1.0 };
                net_sold[product] += sign * qty_mw;
                r.intraday_cash += sign * price * qty_mw * QH_HOURS;
            }
            Event::Settlement {
                product,
                actual_mw,
                net_sold_mw,
                long_price,
                short_price,
                cash,
                ..
            } => {
                let imbalance = actual_mw - net_sold[product];
                let price = if imbalance >= 0.0 {
                    long_price
                } else {
                    short_price
                };
                let recomputed = imbalance * price * QH_HOURS;
                if (net_sold[product] - net_sold_mw).abs() > 1e-6
                    || (recomputed - cash).abs() > 1e-6
                {
                    r.settlement_mismatches += 1;
                }
                r.imbalance_cash += recomputed;
            }
            Event::SessionEnd { total_pnl, .. } => r.recorded_total = Some(total_pnl),
            _ => {}
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intraday::session::{SessionConfig, run};

    #[test]
    fn journal_round_trip_reproduces_pnl() {
        let (report, journal) = run(&SessionConfig::default());
        let path = std::env::temp_dir().join(format!("journal-test-{}.jsonl", std::process::id()));
        journal.write_jsonl(&path).unwrap();
        let replayed = replay(&path).unwrap();
        std::fs::remove_file(&path).ok();
        assert!(replayed.ok(), "{replayed:?}");
        assert!((replayed.recomputed_total() - report.total).abs() < 0.01);
    }
}
