//! Append-only audit journal of everything the robot saw and did.
//!
//! One JSON object per line. It is enough to explain every order (REMIT-style
//! traceability) and to rebuild positions and P&L offline (see `replay`).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::Result;
use chrono::{NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};

use super::exchange::{CancelReason, RejectReason};
use super::robot::risk::RiskCheck;
use super::{ClOrdId, Minute, OrderId, ProductId, Side, TradeId};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    SessionStart {
        delivery_day: String,
        products: usize,
        capacity_mw: f64,
        seed: u64,
    },
    DayAheadPosition {
        product: ProductId,
        sold_mw: f64,
        price: f64,
    },
    ForecastUpdate {
        products_revised: usize,
        total_mwh: f64,
    },
    OrderSent {
        cl_ord_id: ClOrdId,
        product: ProductId,
        side: Side,
        price: f64,
        qty_mw: f64,
        reason: String,
    },
    OrderAcked {
        cl_ord_id: ClOrdId,
        order_id: OrderId,
    },
    AckTimeout {
        cl_ord_id: ClOrdId,
    },
    OrderRecovered {
        cl_ord_id: ClOrdId,
        order_id: OrderId,
    },
    OrderRejected {
        cl_ord_id: ClOrdId,
        reason: RejectReason,
    },
    RiskRejected {
        product: ProductId,
        side: Side,
        price: f64,
        qty_mw: f64,
        check: RiskCheck,
    },
    CancelSent {
        cl_ord_id: ClOrdId,
    },
    OrderCancelled {
        cl_ord_id: ClOrdId,
        reason: CancelReason,
    },
    Fill {
        trade_id: TradeId,
        cl_ord_id: Option<ClOrdId>,
        product: ProductId,
        side: Side,
        price: f64,
        qty_mw: f64,
        recovered: bool,
    },
    Disconnected,
    Reconnected,
    Reconciled {
        orders_closed: usize,
        fills_recovered: usize,
    },
    KillSwitch {
        reason: String,
    },
    GateClosure {
        product: ProductId,
        net_sold_mw: f64,
        forecast_mw: f64,
    },
    Settlement {
        product: ProductId,
        actual_mw: f64,
        net_sold_mw: f64,
        imbalance_mw: f64,
        long_price: f64,
        short_price: f64,
        cash: f64,
    },
    SessionEnd {
        da_revenue: f64,
        intraday_cash: f64,
        imbalance_cash: f64,
        total_pnl: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub t: Minute,
    pub ts: String,
    #[serde(flatten)]
    pub event: Event,
}

pub struct Journal {
    session_open: NaiveDateTime,
    records: Vec<Record>,
}

impl Journal {
    pub fn new(session_open: NaiveDateTime) -> Self {
        Self {
            session_open,
            records: Vec::new(),
        }
    }

    pub fn log(&mut self, t: Minute, event: Event) {
        let ts = (self.session_open + TimeDelta::minutes(t))
            .format("%Y-%m-%d %H:%M")
            .to_string();
        self.records.push(Record { t, ts, event });
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn write_jsonl(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut w = BufWriter::new(File::create(path)?);
        for r in &self.records {
            serde_json::to_writer(&mut w, r)?;
            w.write_all(b"\n")?;
        }
        w.flush()?;
        Ok(())
    }
}
