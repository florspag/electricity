//! Continuous intraday market simulation and an asset-backed trading robot.
//!
//! Prices and quantities are integers, as on the exchange: prices in ticks of
//! 0.01 EUR/MWh and quantities in lots of 0.1 MW. Each product is one
//! quarter-hour of the delivery day.

pub mod agents;
pub mod analytics;
pub mod exchange;
pub mod journal;
pub mod orderbook;
pub mod replay;
pub mod robot;
pub mod scenario;
pub mod session;

use serde::{Deserialize, Serialize};

/// Price in ticks of 0.01 EUR/MWh.
pub type Price = i64;
/// Quantity in lots of 0.1 MW.
pub type Qty = i64;
/// Simulation clock: minutes since the trading session opened.
pub type Minute = i64;
/// Quarter-hour index within the delivery day (0 = 00:00-00:15).
pub type ProductId = usize;
pub type ParticipantId = u32;
pub type OrderId = u64;
/// Client order id, chosen by the sender and unique per participant.
pub type ClOrdId = u64;
pub type TradeId = u64;

pub const ROBOT: ParticipantId = 0;
pub const PRODUCTS: usize = 96;
pub const QH_HOURS: f64 = 0.25;

pub fn eur(p: Price) -> f64 {
    p as f64 / 100.0
}

pub fn ticks(eur: f64) -> Price {
    (eur * 100.0).round() as Price
}

pub fn mw(q: Qty) -> f64 {
    q as f64 / 10.0
}

pub fn lots(mw: f64) -> Qty {
    (mw * 10.0).round() as Qty
}

/// Cash value in EUR of `q` traded at `p` for one quarter-hour.
pub fn notional(p: Price, q: Qty) -> f64 {
    eur(p) * mw(q) * QH_HOURS
}

/// Delivery start of a product, as "HH:MM".
pub fn product_label(p: ProductId) -> String {
    format!("{:02}:{:02}", p / 4, (p % 4) * 15)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn opposite(self) -> Self {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}
