//! Time series and event feeds recorded from a live session, for charting.

use std::collections::VecDeque;

use electricity::intraday::journal::{Event, Record};
use electricity::intraday::session::{Session, alert_text};
use electricity::intraday::{Minute, PRODUCTS, Side, mw, product_label};

pub struct FillMark {
    pub t: f64,
    pub price: f64,
    pub side: Side,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ops,
    Order,
    Fill,
    Info,
}

pub struct LogLine {
    pub kind: Kind,
    pub text: String,
}

const LOG_LINES: usize = 500;

pub struct History {
    /// Per product: [session minute, value] while the product is open.
    pub mid: Vec<Vec<[f64; 2]>>,
    pub net_sold: Vec<Vec<[f64; 2]>>,
    pub forecast: Vec<Vec<[f64; 2]>>,
    pub fills: Vec<Vec<FillMark>>,
    /// Intraday mark-to-market P&L over session time.
    pub mtm: Vec<[f64; 2]>,
    pub alerts: Vec<String>,
    pub log: VecDeque<LogLine>,
    last_mid: Vec<Option<f64>>,
    cursor: usize,
}

impl History {
    pub fn new() -> Self {
        let per_product = || (0..PRODUCTS).map(|_| Vec::new()).collect::<Vec<_>>();
        Self {
            mid: per_product(),
            net_sold: per_product(),
            forecast: per_product(),
            fills: (0..PRODUCTS).map(|_| Vec::new()).collect(),
            mtm: Vec::new(),
            alerts: Vec::new(),
            log: VecDeque::new(),
            last_mid: vec![None; PRODUCTS],
            cursor: 0,
        }
    }

    /// Record the state of the session after minute `t` was simulated.
    pub fn record(&mut self, s: &Session, t: Minute) {
        let x = t as f64;
        for p in 0..PRODUCTS {
            if t > s.sc.gate_closure(p) {
                continue;
            }
            if let Some(m) = s.ex.book(p).mid() {
                self.mid[p].push([x, m]);
                self.last_mid[p] = Some(m);
            }
            self.net_sold[p].push([x, mw(s.robot.positions.products[p].net_sold())]);
            self.forecast[p].push([x, s.robot.forecast()[p]]);
        }
        // Closed products are marked at their last traded mid.
        let marks = &self.last_mid;
        self.mtm.push([x, s.robot.positions.intraday_mtm(|p| marks[p])]);
        self.scan_journal(s);
    }

    /// Pick up journal records written since the last call.
    pub fn scan_journal(&mut self, s: &Session) {
        let records = s.journal.records();
        for r in &records[self.cursor..] {
            if let Event::Fill { product, side, price, .. } = r.event {
                self.fills[product].push(FillMark { t: r.t as f64, price, side });
            }
            if let Some(a) = alert_text(r) {
                self.alerts.push(a);
            }
            if self.log.len() == LOG_LINES {
                self.log.pop_front();
            }
            self.log.push_back(LogLine { kind: classify(&r.event), text: describe(r) });
        }
        self.cursor = records.len();
    }
}

fn classify(e: &Event) -> Kind {
    match e {
        Event::Disconnected
        | Event::Reconnected
        | Event::Reconciled { .. }
        | Event::KillSwitch { .. }
        | Event::RiskRejected { .. }
        | Event::OrderRejected { .. }
        | Event::AckTimeout { .. }
        | Event::OrderRecovered { .. } => Kind::Ops,
        Event::Fill { .. } => Kind::Fill,
        Event::OrderSent { .. }
        | Event::OrderAcked { .. }
        | Event::CancelSent { .. }
        | Event::OrderCancelled { .. } => Kind::Order,
        _ => Kind::Info,
    }
}

fn side(s: Side) -> &'static str {
    match s {
        Side::Buy => "BUY ",
        Side::Sell => "SELL",
    }
}

fn describe(r: &Record) -> String {
    let body = match &r.event {
        Event::OrderSent { cl_ord_id, product, side: s, price, qty_mw, reason } => {
            format!("order #{cl_ord_id:<6} {} {qty_mw:>5.1} MW @ {price:>8.2}  {}  ({reason})", side(*s), product_label(*product))
        }
        Event::OrderAcked { cl_ord_id, order_id } => format!("ack   #{cl_ord_id:<6} exchange id {order_id}"),
        Event::CancelSent { cl_ord_id } => format!("cancel #{cl_ord_id}"),
        Event::OrderCancelled { cl_ord_id, reason } => format!("cancelled #{cl_ord_id} ({reason:?})"),
        Event::Fill { trade_id, product, side: s, price, qty_mw, recovered, .. } => format!(
            "FILL  {} {qty_mw:>5.1} MW @ {price:>8.2}  {}  trade {trade_id}{}",
            side(*s),
            product_label(*product),
            if *recovered { "  (recovered from drop copy)" } else { "" }
        ),
        Event::AckTimeout { cl_ord_id } => format!("ack timeout #{cl_ord_id}, retrying with same ClOrdId"),
        Event::OrderRecovered { cl_ord_id, order_id } => format!("recovered #{cl_ord_id} as exchange id {order_id} (no duplicate)"),
        Event::ForecastUpdate { products_revised, total_mwh } => {
            format!("new forecast: {products_revised} products revised, {total_mwh:.0} MWh for the day")
        }
        Event::GateClosure { product, net_sold_mw, forecast_mw } => {
            format!("gate closed {}: sold {net_sold_mw:.1} MW vs forecast {forecast_mw:.1} MW", product_label(*product))
        }
        Event::Settlement { product, imbalance_mw, cash, .. } => {
            format!("settled {}: imbalance {imbalance_mw:+.1} MW, {cash:+.0} EUR", product_label(*product))
        }
        Event::SessionStart { delivery_day, capacity_mw, seed, .. } => {
            format!("session open: delivery {delivery_day}, {capacity_mw:.0} MW wind farm, seed {seed}")
        }
        Event::DayAheadPosition { product, sold_mw, price } => {
            format!("day-ahead: sold {sold_mw:>5.1} MW @ {price:>7.2}  {}", product_label(*product))
        }
        Event::SessionEnd { total_pnl, .. } => format!("SESSION END  total P&L {total_pnl:.0} EUR"),
        _ => alert_text(r).map(|a| a[18..].to_string()).unwrap_or_else(|| format!("{:?}", r.event)),
    };
    format!("{}  {body}", &r.ts[11..])
}
