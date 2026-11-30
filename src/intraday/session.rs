//! Runs one intraday session end to end: market, robot, injected failures,
//! gate closures and imbalance settlement.

use super::agents::Agents;
use super::exchange::Exchange;
use super::journal::{Event, Journal, Record};
use super::robot::risk::RiskLimits;
use super::robot::strategy::HedgeConfig;
use super::robot::{Robot, RobotConfig};
use super::scenario::{Scenario, ScenarioConfig};
use super::*;

/// Failures injected to exercise the robot's safety mechanisms.
#[derive(Debug, Clone, Default)]
pub struct FailureConfig {
    /// Exchange session drops at the first minute and comes back at the second.
    pub disconnect: Option<(Minute, Minute)>,
    /// Probability that an order acknowledgement is lost.
    pub lost_ack_prob: f64,
    /// A buggy order with a 10x price is generated at this minute.
    pub fat_finger_at: Option<Minute>,
    /// Manual kill switch at this minute.
    pub kill_at: Option<Minute>,
}

impl FailureConfig {
    pub fn demo() -> Self {
        Self {
            disconnect: Scenario::minute_of("16:00").zip(Scenario::minute_of("16:10")),
            lost_ack_prob: 0.01,
            fat_finger_at: Scenario::minute_of("11:00"),
            kill_at: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub scenario: ScenarioConfig,
    pub hedge: HedgeConfig,
    pub risk: RiskLimits,
    pub failures: FailureConfig,
}

impl Default for SessionConfig {
    fn default() -> Self {
        let scenario = ScenarioConfig::default();
        Self {
            risk: RiskLimits::for_capacity(scenario.capacity_mw),
            scenario,
            hedge: HedgeConfig::default(),
            failures: FailureConfig::demo(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HourRow {
    pub da_sold_mwh: f64,
    pub final_forecast_mwh: f64,
    pub actual_mwh: f64,
    pub intraday_net_bought_mwh: f64,
    pub imbalance_mwh: f64,
    pub imbalance_no_robot_mwh: f64,
}

#[derive(Debug, Clone)]
pub struct SessionReport {
    pub delivery_day: String,
    pub da_revenue: f64,
    pub intraday_cash: f64,
    pub imbalance_cash: f64,
    pub total: f64,
    pub no_robot_imbalance_cash: f64,
    pub no_robot_total: f64,
    pub abs_imbalance_mwh: f64,
    pub abs_imbalance_no_robot_mwh: f64,
    pub bought_mwh: f64,
    pub sold_mwh: f64,
    pub orders_sent: usize,
    pub robot_fills: usize,
    pub market_trades: usize,
    pub ack_timeouts: usize,
    pub acks_recovered: usize,
    pub risk_rejects: usize,
    pub exchange_rejects: usize,
    pub kill_reason: Option<String>,
    pub alerts: Vec<String>,
    pub hours: Vec<HourRow>,
}

fn settle(actual_mw: f64, net_sold_mw: f64, long: f64, short: f64) -> (f64, f64) {
    let imbalance = actual_mw - net_sold_mw;
    let price = if imbalance >= 0.0 { long } else { short };
    (imbalance, imbalance * price * QH_HOURS)
}

/// One intraday session that can be advanced minute by minute (for a live
/// GUI) or run to the end in one go (see [`run`]).
pub struct Session {
    cfg: SessionConfig,
    pub sc: Scenario,
    pub ex: Exchange,
    agents: Agents,
    pub robot: Robot,
    pub journal: Journal,
    next: Minute,
    report: Option<SessionReport>,
}

impl Session {
    pub fn new(cfg: SessionConfig) -> Self {
        let sc = Scenario::generate(cfg.scenario.clone());
        let mut journal = Journal::new(sc.session_open);
        journal.log(
            0,
            Event::SessionStart {
                delivery_day: cfg.scenario.delivery_day.to_string(),
                products: PRODUCTS,
                capacity_mw: cfg.scenario.capacity_mw,
                seed: cfg.scenario.seed,
            },
        );
        let mut ex = Exchange::new(PRODUCTS);
        ex.add_member(ROBOT);
        let agents = Agents::new(cfg.scenario.seed);
        let robot_cfg = RobotConfig {
            hedge: cfg.hedge.clone(),
            risk: cfg.risk.clone(),
            lost_ack_prob: cfg.failures.lost_ack_prob,
            seed: cfg.scenario.seed,
        };
        let robot = Robot::new(robot_cfg, &sc, &mut journal);
        Self {
            cfg,
            sc,
            ex,
            agents,
            robot,
            journal,
            next: 0,
            report: None,
        }
    }

    /// The next minute to be simulated (the current simulated time).
    pub fn now(&self) -> Minute {
        self.next.min(self.sc.end_minute())
    }

    pub fn is_finished(&self) -> bool {
        self.report.is_some()
    }

    /// Final report, available once the session is settled.
    pub fn report(&self) -> Option<&SessionReport> {
        self.report.as_ref()
    }

    /// Simulate one minute; after the last gate closure, settle. Returns false once finished.
    pub fn step(&mut self) -> bool {
        if self.report.is_some() {
            return false;
        }
        let now = self.next;
        if now > self.sc.end_minute() {
            self.report = Some(self.settle());
            return false;
        }
        let (sc, ex, j) = (&self.sc, &mut self.ex, &mut self.journal);
        for p in (0..PRODUCTS).filter(|&p| sc.gate_closure(p) == now) {
            ex.close_gate(p);
            self.robot.on_gate_closure(now, p, ex, j);
        }
        self.agents.act(now, ex, sc);
        let f = &self.cfg.failures;
        if let Some((down, up)) = f.disconnect {
            if now == down && self.robot.is_connected() {
                ex.disconnect(ROBOT);
                self.robot.on_disconnect(now, j);
            }
            if now == up && !self.robot.is_connected() {
                ex.reconnect(ROBOT);
                self.robot.on_reconnect(now, ex, j);
            }
        }
        if f.fat_finger_at == Some(now) {
            self.robot.inject_fat_finger();
        }
        if f.kill_at == Some(now) {
            self.robot.kill(now, ex, j, "manual kill switch".into());
        }
        self.robot.on_tick(now, ex, sc, j);
        self.next += 1;
        true
    }

    pub fn run_to_end(&mut self) {
        while self.step() {}
    }

    /// Operator actions, applied at the current minute.
    pub fn kill(&mut self, reason: &str) {
        let now = self.now();
        self.robot
            .kill(now, &mut self.ex, &mut self.journal, reason.to_string());
    }

    pub fn inject_fat_finger(&mut self) {
        self.robot.inject_fat_finger();
    }

    pub fn set_connected(&mut self, connected: bool) {
        let now = self.now();
        if connected && !self.robot.is_connected() {
            self.ex.reconnect(ROBOT);
            self.robot
                .on_reconnect(now, &mut self.ex, &mut self.journal);
        } else if !connected && self.robot.is_connected() {
            self.ex.disconnect(ROBOT);
            self.robot.on_disconnect(now, &mut self.journal);
        }
    }

    pub fn into_parts(mut self) -> (SessionReport, Journal) {
        self.run_to_end();
        (self.report.take().unwrap(), self.journal)
    }

    /// Delivery and imbalance settlement.
    fn settle(&mut self) -> SessionReport {
        let (sc, robot, j) = (&self.sc, &self.robot, &mut self.journal);
        let end = sc.end_minute();
        let mut hours = vec![HourRow::default(); 24];
        let (mut imbalance_cash, mut no_robot_cash) = (0.0, 0.0);
        let (mut abs_imb, mut abs_imb_no_robot) = (0.0, 0.0);
        for p in 0..PRODUCTS {
            let pos = robot.positions.products[p];
            let (long, short) = (sc.imbalance_long[p], sc.imbalance_short[p]);
            let actual = sc.actual_mw[p];
            let (imb, cash) = settle(actual, mw(pos.net_sold()), long, short);
            let (imb0, cash0) = settle(actual, mw(pos.da_sold), long, short);
            imbalance_cash += cash;
            no_robot_cash += cash0;
            abs_imb += imb.abs() * QH_HOURS;
            abs_imb_no_robot += imb0.abs() * QH_HOURS;
            j.log(
                end,
                Event::Settlement {
                    product: p,
                    actual_mw: actual,
                    net_sold_mw: mw(pos.net_sold()),
                    imbalance_mw: imb,
                    long_price: long,
                    short_price: short,
                    cash,
                },
            );

            let h = &mut hours[p / 4];
            let final_fc = sc
                .latest_forecast(sc.gate_closure(p))
                .map_or(sc.da_forecast_mw[p], |(_, fc)| fc[p]);
            h.da_sold_mwh += mw(pos.da_sold) * QH_HOURS;
            h.final_forecast_mwh += final_fc * QH_HOURS;
            h.actual_mwh += actual * QH_HOURS;
            h.intraday_net_bought_mwh += mw(pos.bought - pos.sold) * QH_HOURS;
            h.imbalance_mwh += imb * QH_HOURS;
            h.imbalance_no_robot_mwh += imb0 * QH_HOURS;
        }

        let da_revenue = robot.positions.da_revenue();
        let intraday_cash = robot.positions.intraday_cash();
        let total = da_revenue + intraday_cash + imbalance_cash;
        j.log(
            end,
            Event::SessionEnd {
                da_revenue,
                intraday_cash,
                imbalance_cash,
                total_pnl: total,
            },
        );

        let qty = |side| {
            robot
                .positions
                .products
                .iter()
                .map(|p| mw(if side == Side::Buy { p.bought } else { p.sold }))
                .sum::<f64>()
                * QH_HOURS
        };
        let stats = robot.gateway.stats;
        SessionReport {
            delivery_day: self.cfg.scenario.delivery_day.to_string(),
            da_revenue,
            intraday_cash,
            imbalance_cash,
            total,
            no_robot_imbalance_cash: no_robot_cash,
            no_robot_total: da_revenue + no_robot_cash,
            abs_imbalance_mwh: abs_imb,
            abs_imbalance_no_robot_mwh: abs_imb_no_robot,
            bought_mwh: qty(Side::Buy),
            sold_mwh: qty(Side::Sell),
            orders_sent: stats.sent,
            robot_fills: self.ex.executions(ROBOT).len(),
            market_trades: self.ex.tape().len(),
            ack_timeouts: stats.ack_timeouts,
            acks_recovered: stats.recovered,
            risk_rejects: robot.risk.rejects,
            exchange_rejects: stats.rejected,
            kill_reason: robot.risk.kill_reason().map(str::to_string),
            alerts: j.records().iter().filter_map(alert_text).collect(),
            hours,
        }
    }
}

pub fn run(cfg: &SessionConfig) -> (SessionReport, Journal) {
    Session::new(cfg.clone()).into_parts()
}

/// Operational events a supervisor would want to see.
pub fn alert_text(r: &Record) -> Option<String> {
    let msg = match &r.event {
        Event::Disconnected => "exchange session lost; orders cancelled by exchange".to_string(),
        Event::Reconnected => "exchange session restored".to_string(),
        Event::Reconciled {
            orders_closed,
            fills_recovered,
        } => {
            format!(
                "reconciled: {orders_closed} orders closed, {fills_recovered} lost fills recovered from drop copy"
            )
        }
        Event::RiskRejected {
            product,
            side,
            price,
            qty_mw,
            check,
        } => format!(
            "pre-trade reject {check:?}: {side:?} {qty_mw} MW @ {price:.2} on {}",
            product_label(*product)
        ),
        Event::OrderRejected { cl_ord_id, reason } => {
            format!("exchange reject #{cl_ord_id}: {reason:?}")
        }
        Event::KillSwitch { reason } => format!("KILL SWITCH: {reason}"),
        _ => return None,
    };
    Some(format!("{}  {msg}", r.ts))
}

impl SessionReport {
    pub fn print(&self) {
        println!(
            "Intraday session, delivery {} | 100 MW wind farm | 96 quarter-hour products\n",
            self.delivery_day
        );
        println!(
            "{:<6} {:>9} {:>10} {:>9} {:>11} {:>11} {:>11}",
            "hour", "DA sold", "forecast", "actual", "ID net buy", "imbalance", "no robot"
        );
        println!(
            "{:<6} {:>9} {:>10} {:>9} {:>11} {:>11} {:>11}",
            "", "MWh", "@gate MWh", "MWh", "MWh", "MWh", "MWh"
        );
        println!("{}", "-".repeat(74));
        for (h, r) in self.hours.iter().enumerate() {
            println!(
                "{:02}:00  {:>9.1} {:>10.1} {:>9.1} {:>11.1} {:>11.1} {:>11.1}",
                h,
                r.da_sold_mwh,
                r.final_forecast_mwh,
                r.actual_mwh,
                r.intraday_net_bought_mwh,
                r.imbalance_mwh,
                r.imbalance_no_robot_mwh
            );
        }

        println!("\nP&L (EUR)                    robot    no robot");
        println!(
            "  day-ahead sales      {:>12.0} {:>11.0}",
            self.da_revenue, self.da_revenue
        );
        println!(
            "  intraday trading     {:>12.0} {:>11.0}",
            self.intraday_cash, 0.0
        );
        println!(
            "  imbalance settlement {:>12.0} {:>11.0}",
            self.imbalance_cash, self.no_robot_imbalance_cash
        );
        println!(
            "  total                {:>12.0} {:>11.0}   ({:+.0} EUR from the robot)",
            self.total,
            self.no_robot_total,
            self.total - self.no_robot_total
        );
        println!(
            "\nImbalance: {:.1} MWh with the robot vs {:.1} MWh without ({:.0}% less)",
            self.abs_imbalance_mwh,
            self.abs_imbalance_no_robot_mwh,
            100.0 * (1.0 - self.abs_imbalance_mwh / self.abs_imbalance_no_robot_mwh.max(1e-9))
        );
        println!(
            "Execution: {} orders, {} fills ({:.1} MWh bought, {:.1} MWh sold) | {} market trades",
            self.orders_sent, self.robot_fills, self.bought_mwh, self.sold_mwh, self.market_trades
        );
        println!(
            "Safety:    {} lost acks ({} recovered by ClOrdId, 0 duplicates) | {} pre-trade rejects | {} exchange rejects | kill switch: {}",
            self.ack_timeouts,
            self.acks_recovered,
            self.risk_rejects,
            self.exchange_rejects,
            self.kill_reason.as_deref().unwrap_or("not triggered")
        );
        if !self.alerts.is_empty() {
            println!("\nAlerts");
            for a in &self.alerts {
                println!("  {a}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robot_reduces_imbalance_and_beats_doing_nothing() {
        let (r, _) = run(&SessionConfig::default());
        assert!(
            r.abs_imbalance_mwh < 0.5 * r.abs_imbalance_no_robot_mwh,
            "{r:?}"
        );
        assert!(r.total > r.no_robot_total, "{r:?}");
    }

    #[test]
    fn safety_mechanisms_fire_under_injected_failures() {
        let (r, j) = run(&SessionConfig::default());
        assert_eq!(r.ack_timeouts, r.acks_recovered);
        assert!(r.risk_rejects >= 1, "fat finger must be caught");
        assert!(
            j.records()
                .iter()
                .any(|x| matches!(x.event, Event::Reconciled { .. }))
        );
    }

    #[test]
    fn kill_switch_stops_trading() {
        let mut cfg = SessionConfig::default();
        cfg.failures.kill_at = Scenario::minute_of("06:00");
        let (r, j) = run(&cfg);
        assert_eq!(r.kill_reason.as_deref(), Some("manual kill switch"));
        let kill_t = j
            .records()
            .iter()
            .find(|x| matches!(x.event, Event::KillSwitch { .. }))
            .unwrap()
            .t;
        assert!(
            !j.records()
                .iter()
                .any(|x| x.t > kill_t && matches!(x.event, Event::OrderSent { .. }))
        );
    }

    #[test]
    fn deterministic_for_a_given_seed() {
        let (a, _) = run(&SessionConfig::default());
        let (b, _) = run(&SessionConfig::default());
        assert_eq!(a.total, b.total);
        assert_eq!(a.orders_sent, b.orders_sent);
    }
}
