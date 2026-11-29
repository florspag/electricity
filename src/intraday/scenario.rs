//! A delivery day for one wind farm: actual production, forecast revisions,
//! day-ahead result, intraday fair value and imbalance prices.
//!
//! Forecast errors shrink as delivery approaches and are correlated across
//! products (the same weather front moves all of them). The intraday price
//! reacts to forecast revisions, because the rest of the market's wind fleet
//! sees the same weather: when our forecast drops, prices rise. Hedging is
//! therefore never free, but it beats paying the imbalance penalty.

use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::{Minute, PRODUCTS, ProductId};

#[derive(Debug, Clone)]
pub struct ScenarioConfig {
    pub seed: u64,
    pub delivery_day: NaiveDate,
    pub capacity_mw: f64,
    /// Trading stops this many minutes before delivery.
    pub gate_closure_min: Minute,
    /// A new weather forecast arrives this often.
    pub forecast_every_min: Minute,
    /// Price move per MW of wind forecast revision, EUR/MWh.
    pub price_impact: f64,
    /// Imbalance price penalty versus intraday fair value, EUR/MWh.
    pub imbalance_penalty: f64,
}

impl Default for ScenarioConfig {
    fn default() -> Self {
        Self {
            seed: 7,
            delivery_day: NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            capacity_mw: 100.0,
            gate_closure_min: 30,
            forecast_every_min: 60,
            price_impact: 0.4,
            imbalance_penalty: 25.0,
        }
    }
}

/// The day-ahead forecast is made at 11:00 on D-1, before the auction.
const DA_FORECAST_MINUTE: Minute = -240;
/// Intraday trading for day D opens at 15:00 on D-1; D starts 9 hours later.
const DELIVERY_OFFSET: Minute = 9 * 60;

pub struct Scenario {
    pub cfg: ScenarioConfig,
    pub session_open: NaiveDateTime,
    pub actual_mw: Vec<f64>,
    pub da_forecast_mw: Vec<f64>,
    pub da_price: Vec<f64>,
    pub imbalance_long: Vec<f64>,
    pub imbalance_short: Vec<f64>,
    forecasts: Vec<(Minute, Vec<f64>)>,
    fundamental: Vec<f64>,
}

fn normal(rng: &mut StdRng) -> f64 {
    let (u1, u2): (f64, f64) = (rng.r#gen::<f64>().max(1e-12), rng.r#gen());
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

pub fn delivery_start(p: ProductId) -> Minute {
    DELIVERY_OFFSET + 15 * p as Minute
}

impl Scenario {
    pub fn generate(cfg: ScenarioConfig) -> Self {
        let mut rng = StdRng::seed_from_u64(cfg.seed);
        let cap = cfg.capacity_mw;
        let session_open = (cfg.delivery_day - TimeDelta::days(1))
            .and_hms_opt(15, 0, 0)
            .unwrap();

        // Actual production: mean-reverting capacity factor, plus a front that
        // makes the wind drop in the afternoon.
        let mut cf = 0.55;
        let actual_mw: Vec<f64> = (0..PRODUCTS)
            .map(|q| {
                cf += 0.04 * (0.55 - cf) + 0.025 * normal(&mut rng);
                let front = -0.3 / (1.0 + (-(q as f64 - 56.0) / 4.0).exp());
                (cf + front).clamp(0.02, 0.95) * cap
            })
            .collect();

        let end = delivery_start(PRODUCTS - 1) - cfg.gate_closure_min;
        let mut update_minutes = vec![DA_FORECAST_MINUTE];
        update_minutes.extend((0..=end).step_by(cfg.forecast_every_min as usize));

        // Forecast error = sigma(horizon) * z, with z autocorrelated across
        // updates and correlated across products through a common factor.
        let rho: f64 = 0.85;
        let mut z = vec![0.0; PRODUCTS];
        let mut da_forecast_mw = Vec::new();
        let mut forecasts = Vec::new();
        for (k, &u) in update_minutes.iter().enumerate() {
            let common = normal(&mut rng);
            let fc: Vec<f64> = (0..PRODUCTS)
                .map(|p| {
                    let eps = 0.8 * common + 0.6 * normal(&mut rng);
                    z[p] = if k == 0 {
                        eps
                    } else {
                        rho * z[p] + (1.0 - rho * rho).sqrt() * eps
                    };
                    let hours = ((delivery_start(p) - u) as f64 / 60.0).max(0.0);
                    let sigma = 1.5 + 2.2 * hours.sqrt();
                    (actual_mw[p] + sigma * z[p]).clamp(0.0, cap)
                })
                .collect();
            if k == 0 {
                da_forecast_mw = fc;
            } else {
                forecasts.push((u, fc));
            }
        }

        let bump = |h: f64, c: f64, w: f64| (-((h - c) / w).powi(2) / 2.0).exp();
        let da_price: Vec<f64> = (0..PRODUCTS)
            .map(|p| {
                let h = p as f64 / 4.0 + 0.125;
                let shape = 75.0 + 30.0 * bump(h, 8.5, 1.5) + 45.0 * bump(h, 18.5, 2.0)
                    - 15.0 * bump(h, 3.5, 2.5);
                let wind = -0.5 * cfg.price_impact * (da_forecast_mw[p] - 0.5 * cap);
                ((shape + wind + 2.0 * normal(&mut rng)) * 100.0).round() / 100.0
            })
            .collect();

        // Intraday fair value: DA price, moved by forecast revisions and noise.
        let mut walk = vec![0.0; PRODUCTS];
        let mut fundamental = Vec::with_capacity((end as usize + 1) * PRODUCTS);
        let mut idx = 0;
        for m in 0..=end {
            while idx + 1 < forecasts.len() && forecasts[idx + 1].0 <= m {
                idx += 1;
            }
            for p in 0..PRODUCTS {
                walk[p] += 0.12 * normal(&mut rng);
                let revision = forecasts[idx].1[p] - da_forecast_mw[p];
                fundamental.push(da_price[p] - cfg.price_impact * revision + walk[p]);
            }
        }

        let mut sc = Self {
            cfg,
            session_open,
            actual_mw,
            da_forecast_mw,
            da_price,
            imbalance_long: vec![],
            imbalance_short: vec![],
            forecasts,
            fundamental,
        };
        // Imbalance price: fair value at gate closure, moved by the final
        // forecast surprise, plus a penalty for being on the wrong side.
        for p in 0..PRODUCTS {
            let g = sc.gate_closure(p);
            let surprise = sc.actual_mw[p]
                - sc.latest_forecast(g)
                    .map_or(sc.da_forecast_mw[p], |(_, f)| f[p]);
            let reference = sc.fundamental(g, p) - sc.cfg.price_impact * surprise;
            sc.imbalance_long.push(reference - sc.cfg.imbalance_penalty);
            sc.imbalance_short
                .push(reference + sc.cfg.imbalance_penalty);
        }
        sc
    }

    pub fn gate_closure(&self, p: ProductId) -> Minute {
        delivery_start(p) - self.cfg.gate_closure_min
    }

    /// Last minute of the session (gate closure of the last product).
    pub fn end_minute(&self) -> Minute {
        self.gate_closure(PRODUCTS - 1)
    }

    pub fn timestamp(&self, m: Minute) -> NaiveDateTime {
        self.session_open + TimeDelta::minutes(m)
    }

    /// Convert "HH:MM" on the delivery day to a session minute.
    pub fn minute_of(hh_mm: &str) -> Option<Minute> {
        let (h, m) = hh_mm.split_once(':')?;
        let (h, m): (Minute, Minute) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some(DELIVERY_OFFSET + h * 60 + m)
    }

    /// Most recent forecast published at or before `now`.
    pub fn latest_forecast(&self, now: Minute) -> Option<(Minute, &[f64])> {
        let i = self.forecasts.partition_point(|(u, _)| *u <= now);
        (i > 0).then(|| (self.forecasts[i - 1].0, self.forecasts[i - 1].1.as_slice()))
    }

    /// Fair value the market makers quote around. Not visible to the robot.
    pub fn fundamental(&self, now: Minute, p: ProductId) -> f64 {
        let m = now.clamp(0, self.end_minute()) as usize;
        self.fundamental[m * PRODUCTS + p]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forecasts_converge_to_actual() {
        let sc = Scenario::generate(ScenarioConfig::default());
        let err = |fc: &[f64]| {
            fc.iter()
                .zip(&sc.actual_mw)
                .map(|(f, a)| (f - a).abs())
                .sum::<f64>()
                / PRODUCTS as f64
        };
        let early = err(&sc.da_forecast_mw);
        let late = err(sc.latest_forecast(sc.end_minute()).unwrap().1);
        assert!(late < early, "late {late} should be below early {early}");
    }

    #[test]
    fn timeline() {
        let sc = Scenario::generate(ScenarioConfig::default());
        assert_eq!(sc.timestamp(0).to_string(), "2026-11-30 15:00:00");
        assert_eq!(
            sc.timestamp(delivery_start(0)).to_string(),
            "2026-12-01 00:00:00"
        );
        assert_eq!(
            sc.timestamp(sc.end_minute()).to_string(),
            "2026-12-01 23:15:00"
        );
        assert_eq!(Scenario::minute_of("16:00"), Some(9 * 60 + 16 * 60));
        assert!(sc.latest_forecast(-1).is_none());
    }
}
