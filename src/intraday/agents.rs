//! The rest of the market: market makers quoting around fair value and
//! noise traders taking liquidity. Liquidity and activity grow as gate
//! closure approaches, as on the real intraday market.

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::exchange::{Exchange, OrderRequest};
use super::orderbook::TimeInForce;
use super::scenario::Scenario;
use super::*;

/// 0 far from gate closure, 1 at gate closure.
fn urgency(minutes_to_gate: Minute) -> f64 {
    (-(minutes_to_gate as f64) / 240.0).exp()
}

struct MarketMaker {
    id: ParticipantId,
    half_spread: (f64, f64),
    size_mw: (f64, f64),
    levels: usize,
    requote_every: Minute,
    quotes: Vec<Vec<OrderId>>,
}

pub struct Agents {
    makers: Vec<MarketMaker>,
    taker_id: ParticipantId,
    rng: StdRng,
}

impl Agents {
    pub fn new(seed: u64) -> Self {
        let maker = |id, half_spread, size_mw, requote_every| MarketMaker {
            id,
            half_spread,
            size_mw,
            levels: 3,
            requote_every,
            quotes: vec![Vec::new(); PRODUCTS],
        };
        Self {
            makers: vec![
                maker(1, (2.5, 0.4), (1.0, 4.0), 3),
                maker(2, (4.0, 1.0), (2.0, 8.0), 5),
            ],
            taker_id: 3,
            rng: StdRng::seed_from_u64(seed.wrapping_add(1)),
        }
    }

    pub fn act(&mut self, now: Minute, ex: &mut Exchange, sc: &Scenario) {
        for p in 0..PRODUCTS {
            let gate = sc.gate_closure(p);
            if now >= gate {
                continue;
            }
            let u = urgency(gate - now);
            let fair = sc.fundamental(now, p);

            for mm in &mut self.makers {
                if (now + p as Minute + mm.id as Minute) % mm.requote_every != 0 {
                    continue;
                }
                for id in mm.quotes[p].drain(..) {
                    let _ = ex.cancel(mm.id, id); // may already be filled
                }
                let half = mm.half_spread.0 + (mm.half_spread.1 - mm.half_spread.0) * u;
                let size = mm.size_mw.0 + (mm.size_mw.1 - mm.size_mw.0) * u;
                let centre = fair + 0.3 * normal(&mut self.rng);
                for lvl in 0..mm.levels {
                    let offset = half + lvl as f64;
                    let qty = lots(size * (1.0 + 0.5 * lvl as f64));
                    for (side, price) in
                        [(Side::Buy, centre - offset), (Side::Sell, centre + offset)]
                    {
                        let req = OrderRequest {
                            cl_ord_id: 0,
                            product: p,
                            side,
                            price: ticks(price),
                            qty,
                            tif: TimeInForce::Gtc,
                        };
                        if let Ok(id) = ex.submit(now, mm.id, req) {
                            mm.quotes[p].push(id);
                        }
                    }
                }
            }

            if self.rng.r#gen::<f64>() < 0.02 + 0.25 * u {
                let side = if self.rng.r#gen() {
                    Side::Buy
                } else {
                    Side::Sell
                };
                let price = match side {
                    Side::Buy => fair + 15.0,
                    Side::Sell => fair - 15.0,
                };
                let qty = lots(self.rng.gen_range(0.5..4.0));
                let req = OrderRequest {
                    cl_ord_id: 0,
                    product: p,
                    side,
                    price: ticks(price),
                    qty,
                    tif: TimeInForce::Ioc,
                };
                let _ = ex.submit(now, self.taker_id, req);
            }
        }
    }
}

fn normal(rng: &mut StdRng) -> f64 {
    let (u1, u2): (f64, f64) = (rng.r#gen::<f64>().max(1e-12), rng.r#gen());
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}
