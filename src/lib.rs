//! Short-term power trading toolkit.
//!
//! - [`dayahead`]: battery arbitrage backtester on day-ahead auction prices.
//! - [`intraday`]: simulated continuous intraday market (SIDC-style) and an
//!   asset-backed trading robot with risk controls, an idempotent execution
//!   gateway, an audit journal and replay.

pub mod dayahead;
pub mod intraday;
