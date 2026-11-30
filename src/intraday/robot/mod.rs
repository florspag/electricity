//! The trading robot: market data in, strategy, pre-trade risk, execution
//! gateway, positions. Everything it does is written to the journal.

pub mod gateway;
pub mod positions;
pub mod risk;
pub mod strategy;

use gateway::Gateway;
use positions::Positions;
use risk::{RiskEngine, RiskLimits};
use strategy::{HedgeConfig, WindHedge};

use super::analytics::RollingVwap;
use super::exchange::Exchange;
use super::journal::{Event, Journal};
use super::scenario::Scenario;
use super::*;

/// An order the strategy wants to send, before risk checks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrderIntent {
    pub product: ProductId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct RobotConfig {
    pub hedge: HedgeConfig,
    pub risk: RiskLimits,
    pub lost_ack_prob: f64,
    pub seed: u64,
}

pub struct Robot {
    strategy: WindHedge,
    pub risk: RiskEngine,
    pub gateway: Gateway,
    pub positions: Positions,
    vwap: Vec<RollingVwap>,
    md_cursor: usize,
    forecast: Vec<f64>,
    forecast_minute: Option<Minute>,
    connected: bool,
    fat_finger_pending: bool,
}

impl Robot {
    /// Start the session holding the day-ahead position: the DA forecast was sold in the auction.
    pub fn new(cfg: RobotConfig, sc: &Scenario, j: &mut Journal) -> Self {
        let mut positions = Positions::new(PRODUCTS);
        for (p, pos) in positions.products.iter_mut().enumerate() {
            pos.da_sold = lots(sc.da_forecast_mw[p]);
            pos.da_price = sc.da_price[p];
            j.log(
                0,
                Event::DayAheadPosition {
                    product: p,
                    sold_mw: mw(pos.da_sold),
                    price: pos.da_price,
                },
            );
        }
        Self {
            strategy: WindHedge { cfg: cfg.hedge },
            risk: RiskEngine::new(cfg.risk),
            gateway: Gateway::new(cfg.lost_ack_prob, cfg.seed),
            positions,
            vwap: (0..PRODUCTS).map(|_| RollingVwap::new(60)).collect(),
            md_cursor: 0,
            forecast: sc.da_forecast_mw.clone(),
            forecast_minute: None,
            connected: true,
            fat_finger_pending: false,
        }
    }

    pub fn on_tick(&mut self, now: Minute, ex: &mut Exchange, sc: &Scenario, j: &mut Journal) {
        self.ingest_market_data(ex);
        if !self.connected {
            return;
        }
        self.sync(now, ex, j);
        self.refresh_forecast(now, sc, j);
        if self.risk.kill_reason().is_some() {
            return;
        }
        if now % 15 == 0 {
            let mtm = self.positions.intraday_mtm(|p| ex.book(p).mid());
            if let Some(reason) = self.risk.check_loss(mtm) {
                return self.kill(now, ex, j, reason);
            }
        }
        let every = self.strategy.cfg.slice_every_min;
        for p in 0..PRODUCTS {
            let gate = sc.gate_closure(p);
            // Stagger products so the order flow is spread over time.
            if now < gate && (now + p as Minute) % every == 0 {
                self.rebalance(now, p, gate - now, ex, sc, j);
            }
            if self.risk.kill_reason().is_some() {
                break;
            }
        }
    }

    fn rebalance(
        &mut self,
        now: Minute,
        p: ProductId,
        minutes_to_gate: Minute,
        ex: &mut Exchange,
        sc: &Scenario,
        j: &mut Journal,
    ) {
        if let Some(o) = self.gateway.active(p) {
            self.gateway.cancel(now, ex, o.cl_ord_id, j);
            self.sync(now, ex, j);
        }
        let reference = self.reference_price(now, p, ex, sc);
        let net_sold = self.positions.products[p].net_sold();
        let Some(mut order) = self.strategy.child_order(
            p,
            self.forecast[p],
            net_sold,
            minutes_to_gate,
            ex.book(p),
            reference,
        ) else {
            return;
        };
        if self.fat_finger_pending {
            // Injected bug: price off by a factor of ten.
            self.fat_finger_pending = false;
            order.price *= 10;
        }
        match self.risk.check(now, &order, net_sold, reference) {
            Err(check) => j.log(
                now,
                Event::RiskRejected {
                    product: p,
                    side: order.side,
                    price: eur(order.price),
                    qty_mw: mw(order.qty),
                    check,
                },
            ),
            Ok(()) => {
                let accepted = self.gateway.send(now, ex, &order, j).is_ok();
                if let Some(reason) = self.risk.on_exchange_response(accepted) {
                    return self.kill(now, ex, j, reason);
                }
                self.sync(now, ex, j);
            }
        }
    }

    /// Recent VWAP on the product, else mid, else the day-ahead price.
    fn reference_price(&mut self, now: Minute, p: ProductId, ex: &Exchange, sc: &Scenario) -> f64 {
        self.vwap[p]
            .value(now)
            .or_else(|| ex.book(p).mid())
            .unwrap_or(sc.da_price[p])
    }

    fn ingest_market_data(&mut self, ex: &Exchange) {
        for t in &ex.tape()[self.md_cursor..] {
            self.vwap[t.product].push(t.minute, t.price, t.qty);
        }
        self.md_cursor = ex.tape().len();
    }

    fn refresh_forecast(&mut self, now: Minute, sc: &Scenario, j: &mut Journal) {
        let Some((published, fc)) = sc.latest_forecast(now) else {
            return;
        };
        if self.forecast_minute == Some(published) {
            return;
        }
        let revised = (0..PRODUCTS)
            .filter(|&p| now < sc.gate_closure(p) && (fc[p] - self.forecast[p]).abs() > 0.05)
            .count();
        self.forecast.copy_from_slice(fc);
        self.forecast_minute = Some(published);
        j.log(
            now,
            Event::ForecastUpdate {
                products_revised: revised,
                total_mwh: fc.iter().sum::<f64>() * QH_HOURS,
            },
        );
    }

    /// Apply execution reports to positions.
    fn sync(&mut self, now: Minute, ex: &mut Exchange, j: &mut Journal) {
        for (cl, e) in self.gateway.poll(now, ex, j) {
            if self.positions.apply(&e) {
                j.log(now, fill_event(cl, &e, false));
            }
        }
    }

    pub fn on_gate_closure(
        &mut self,
        now: Minute,
        p: ProductId,
        ex: &mut Exchange,
        j: &mut Journal,
    ) {
        if self.connected {
            self.sync(now, ex, j);
        }
        let net_sold_mw = mw(self.positions.products[p].net_sold());
        j.log(
            now,
            Event::GateClosure {
                product: p,
                net_sold_mw,
                forecast_mw: self.forecast[p],
            },
        );
    }

    pub fn on_disconnect(&mut self, now: Minute, j: &mut Journal) {
        self.connected = false;
        j.log(now, Event::Disconnected);
    }

    pub fn on_reconnect(&mut self, now: Minute, ex: &mut Exchange, j: &mut Journal) {
        self.connected = true;
        j.log(now, Event::Reconnected);
        let (orders_closed, recap) = self.gateway.reconcile(now, ex, j);
        let mut fills_recovered = 0;
        for (cl, e) in recap {
            if self.positions.apply(&e) {
                fills_recovered += 1;
                j.log(now, fill_event(cl, &e, true));
            }
        }
        j.log(
            now,
            Event::Reconciled {
                orders_closed,
                fills_recovered,
            },
        );
    }

    /// Stop trading and pull every working order.
    pub fn kill(&mut self, now: Minute, ex: &mut Exchange, j: &mut Journal, reason: String) {
        if self.risk.kill_reason().is_some() {
            return;
        }
        j.log(
            now,
            Event::KillSwitch {
                reason: reason.clone(),
            },
        );
        self.risk.kill(reason);
        if self.connected {
            for cl in self.gateway.active_ids() {
                self.gateway.cancel(now, ex, cl, j);
            }
            self.sync(now, ex, j);
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Latest production forecast the robot has seen, MW per product.
    pub fn forecast(&self) -> &[f64] {
        &self.forecast
    }

    /// Failure injection: the next order is sent with a price ten times too large.
    pub fn inject_fat_finger(&mut self) {
        self.fat_finger_pending = true;
    }
}

fn fill_event(cl: Option<ClOrdId>, e: &exchange::Execution, recovered: bool) -> Event {
    Event::Fill {
        trade_id: e.trade_id,
        cl_ord_id: cl,
        product: e.product,
        side: e.side,
        price: eur(e.price),
        qty_mw: mw(e.qty),
        recovered,
    }
}
