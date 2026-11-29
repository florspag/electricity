//! Price time series: loading, saving and synthetic generation.

use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeDelta, Timelike, Weekday};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};

/// One delivery period on the day-ahead market. Price is in EUR/MWh.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PricePoint {
    pub timestamp: NaiveDateTime,
    pub price: f64,
}

/// A regularly spaced series of day-ahead prices (hourly or 15-minute).
#[derive(Debug, Clone)]
pub struct PriceSeries {
    points: Vec<PricePoint>,
    step: TimeDelta,
}

impl PriceSeries {
    pub fn new(mut points: Vec<PricePoint>) -> Result<Self> {
        ensure!(points.len() >= 2, "need at least two price points");
        points.sort_by_key(|p| p.timestamp);
        let step = points[1].timestamp - points[0].timestamp;
        ensure!(step > TimeDelta::zero(), "duplicate timestamps");
        for w in points.windows(2) {
            let d = w[1].timestamp - w[0].timestamp;
            if d != step {
                bail!(
                    "irregular spacing at {}: expected {} min, got {} min",
                    w[1].timestamp,
                    step.num_minutes(),
                    d.num_minutes()
                );
            }
        }
        Ok(Self { points, step })
    }

    pub fn points(&self) -> &[PricePoint] {
        &self.points
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn prices(&self) -> Vec<f64> {
        self.points.iter().map(|p| p.price).collect()
    }

    /// Length of one delivery period, in hours (1.0 for hourly, 0.25 for 15-min).
    pub fn step_hours(&self) -> f64 {
        self.step.num_minutes() as f64 / 60.0
    }

    /// Index ranges grouping the series by calendar (delivery) day.
    pub fn day_ranges(&self) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        let mut start = 0;
        for i in 1..self.points.len() {
            if self.points[i].timestamp.date() != self.points[i - 1].timestamp.date() {
                ranges.push(start..i);
                start = i;
            }
        }
        ranges.push(start..self.points.len());
        ranges
    }
}

#[derive(Serialize, Deserialize)]
struct CsvRow {
    timestamp: String,
    price: f64,
}

fn parse_timestamp(s: &str) -> Result<NaiveDateTime> {
    let s = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.naive_local());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(dt);
        }
    }
    bail!("unrecognised timestamp {s:?}")
}

/// Load a CSV with header `timestamp,price` (price in EUR/MWh).
pub fn load_csv(path: &Path) -> Result<PriceSeries> {
    let mut reader =
        csv::Reader::from_path(path).with_context(|| format!("opening {}", path.display()))?;
    let mut points = Vec::new();
    for (i, row) in reader.deserialize::<CsvRow>().enumerate() {
        let row = row.with_context(|| format!("row {}", i + 2))?;
        points.push(PricePoint {
            timestamp: parse_timestamp(&row.timestamp).with_context(|| format!("row {}", i + 2))?,
            price: row.price,
        });
    }
    PriceSeries::new(points)
}

pub fn write_csv(series: &PriceSeries, path: &Path) -> Result<()> {
    let mut writer =
        csv::Writer::from_path(path).with_context(|| format!("creating {}", path.display()))?;
    for p in series.points() {
        writer.serialize(CsvRow {
            timestamp: p.timestamp.format("%Y-%m-%d %H:%M").to_string(),
            price: p.price,
        })?;
    }
    writer.flush()?;
    Ok(())
}

/// Generate a plausible-looking day-ahead price series: winter/summer seasonality,
/// morning and evening peaks, a solar dip at midday (deeper in summer, sometimes
/// negative), weekend discount, autocorrelated noise and rare scarcity spikes.
pub fn synthetic(days: u32, step_minutes: u32, seed: u64) -> PriceSeries {
    assert!(
        step_minutes > 0 && 1440 % step_minutes == 0,
        "step must divide a day"
    );
    let mut rng = StdRng::seed_from_u64(seed);
    let start = NaiveDate::from_ymd_opt(2025, 1, 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap();
    let steps_per_day = 1440 / step_minutes;
    let bump = |h: f64, centre: f64, width: f64| (-((h - centre) / width).powi(2) / 2.0).exp();
    let tau = std::f64::consts::TAU;

    let mut noise = 0.0;
    let mut points = Vec::with_capacity((days * steps_per_day) as usize);
    for i in 0..days * steps_per_day {
        let ts = start + TimeDelta::minutes((i * step_minutes) as i64);
        let h = ts.hour() as f64 + ts.minute() as f64 / 60.0;
        let doy = ts.ordinal() as f64;
        let summer = 0.5 + 0.5 * (tau * (doy - 172.0) / 365.0).cos();

        let seasonal = 15.0 * (tau * (doy - 15.0) / 365.0).cos();
        let peaks = 25.0 * bump(h, 8.0, 1.5) + 35.0 * bump(h, 19.0, 2.0);
        let solar = 55.0 * (0.3 + 0.7 * summer) * bump(h, 13.0, 2.5);
        let weekend = match ts.weekday() {
            Weekday::Sat | Weekday::Sun => -12.0,
            _ => 0.0,
        };
        // Box-Muller standard normal.
        let (u1, u2): (f64, f64) = (rng.r#gen::<f64>().max(1e-12), rng.r#gen());
        let z = (-2.0 * u1.ln()).sqrt() * (tau * u2).cos();
        noise = 0.9 * noise + 6.0 * z;
        let spike = if rng.r#gen::<f64>() < 0.004 {
            rng.gen_range(80.0..250.0)
        } else {
            0.0
        };

        let price = 70.0 + seasonal + peaks - solar + weekend + noise + spike;
        points.push(PricePoint {
            timestamp: ts,
            price: (price * 100.0).round() / 100.0,
        });
    }
    PriceSeries::new(points).expect("synthetic series is regular")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_has_expected_shape() {
        let s = synthetic(3, 60, 1);
        assert_eq!(s.len(), 72);
        assert_eq!(s.step_hours(), 1.0);
        assert_eq!(s.day_ranges(), vec![0..24, 24..48, 48..72]);

        let q = synthetic(2, 15, 1);
        assert_eq!(q.len(), 192);
        assert_eq!(q.step_hours(), 0.25);
    }

    #[test]
    fn rejects_irregular_series() {
        let t0 = parse_timestamp("2025-01-01 00:00").unwrap();
        let pts = [0, 60, 180]
            .iter()
            .map(|m| PricePoint {
                timestamp: t0 + TimeDelta::minutes(*m),
                price: 1.0,
            })
            .collect();
        assert!(PriceSeries::new(pts).is_err());
    }

    #[test]
    fn parses_common_timestamp_formats() {
        for s in [
            "2025-03-01 13:00",
            "2025-03-01T13:00:00",
            "2025-03-01T13:00:00+01:00",
        ] {
            assert_eq!(parse_timestamp(s).unwrap().hour(), 13, "{s}");
        }
    }
}
