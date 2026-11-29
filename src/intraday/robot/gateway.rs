//! Execution gateway: owns the order lifecycle and the exchange session.
//!
//! Idempotency: every order gets a client order id before it is sent. If the
//! acknowledgement is lost, the gateway retries with the *same* id; the
//! exchange rejects the duplicate, and the gateway recovers the order by id.
//! The same order can never be placed twice.

use std::collections::{BTreeMap, HashMap, HashSet};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use super::OrderIntent;
use crate::intraday::exchange::{
    CancelReason, Exchange, ExecEvent, Execution, OrderRequest, RejectReason,
};
use crate::intraday::journal::{Event, Journal};
use crate::intraday::orderbook::TimeInForce;
use crate::intraday::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderState {
    PendingNew,
    Live,
    Filled,
    Cancelled,
    Rejected,
}

#[derive(Debug, Clone, Copy)]
pub struct WorkingOrder {
    pub cl_ord_id: ClOrdId,
    pub order_id: Option<OrderId>,
    pub product: ProductId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub filled: Qty,
    pub state: OrderState,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GatewayStats {
    pub sent: usize,
    pub rejected: usize,
    pub ack_timeouts: usize,
    pub recovered: usize,
    pub cancels: usize,
}

pub struct Gateway {
    next_cl_ord_id: ClOrdId,
    orders: BTreeMap<ClOrdId, WorkingOrder>,
    by_order_id: HashMap<OrderId, ClOrdId>,
    active: HashMap<ProductId, ClOrdId>,
    lost_ack_prob: f64,
    rng: StdRng,
    pub stats: GatewayStats,
}

impl Gateway {
    pub fn new(lost_ack_prob: f64, seed: u64) -> Self {
        Self {
            next_cl_ord_id: 1,
            orders: BTreeMap::new(),
            by_order_id: HashMap::new(),
            active: HashMap::new(),
            lost_ack_prob,
            rng: StdRng::seed_from_u64(seed.wrapping_add(2)),
            stats: GatewayStats::default(),
        }
    }

    /// The robot keeps at most one working order per product.
    pub fn active(&self, product: ProductId) -> Option<WorkingOrder> {
        self.active.get(&product).map(|cl| self.orders[cl])
    }

    pub fn active_ids(&self) -> Vec<ClOrdId> {
        self.active.values().copied().collect()
    }

    pub fn send(
        &mut self,
        now: Minute,
        ex: &mut Exchange,
        o: &OrderIntent,
        j: &mut Journal,
    ) -> Result<ClOrdId, RejectReason> {
        let cl = self.next_cl_ord_id;
        self.next_cl_ord_id += 1;
        self.stats.sent += 1;
        self.orders.insert(
            cl,
            WorkingOrder {
                cl_ord_id: cl,
                order_id: None,
                product: o.product,
                side: o.side,
                price: o.price,
                qty: o.qty,
                filled: 0,
                state: OrderState::PendingNew,
            },
        );
        j.log(
            now,
            Event::OrderSent {
                cl_ord_id: cl,
                product: o.product,
                side: o.side,
                price: eur(o.price),
                qty_mw: mw(o.qty),
                reason: o.reason.to_string(),
            },
        );

        let req = OrderRequest {
            cl_ord_id: cl,
            product: o.product,
            side: o.side,
            price: o.price,
            qty: o.qty,
            tif: TimeInForce::Gtc,
        };
        let mut result = ex.submit(now, ROBOT, req);
        if result.is_ok() && self.rng.r#gen::<f64>() < self.lost_ack_prob {
            // The order reached the exchange but the ack never came back.
            self.stats.ack_timeouts += 1;
            j.log(now, Event::AckTimeout { cl_ord_id: cl });
            result = match ex.submit(now, ROBOT, req) {
                Err(RejectReason::DuplicateClOrdId) => {
                    let id = ex
                        .order_by_cl_ord_id(ROBOT, cl)
                        .expect("exchange knows the order");
                    self.stats.recovered += 1;
                    j.log(
                        now,
                        Event::OrderRecovered {
                            cl_ord_id: cl,
                            order_id: id,
                        },
                    );
                    Ok(id)
                }
                other => other,
            };
        }

        let order = self.orders.get_mut(&cl).unwrap();
        match result {
            Ok(id) => {
                order.order_id = Some(id);
                order.state = OrderState::Live;
                self.by_order_id.insert(id, cl);
                self.active.insert(o.product, cl);
                j.log(
                    now,
                    Event::OrderAcked {
                        cl_ord_id: cl,
                        order_id: id,
                    },
                );
                Ok(cl)
            }
            Err(reason) => {
                order.state = OrderState::Rejected;
                self.stats.rejected += 1;
                j.log(
                    now,
                    Event::OrderRejected {
                        cl_ord_id: cl,
                        reason,
                    },
                );
                Err(reason)
            }
        }
    }

    /// Request a cancel. The order is only considered gone once the exchange confirms it.
    pub fn cancel(&mut self, now: Minute, ex: &mut Exchange, cl: ClOrdId, j: &mut Journal) {
        let Some(order_id) = self.orders.get(&cl).and_then(|o| o.order_id) else {
            return;
        };
        self.stats.cancels += 1;
        j.log(now, Event::CancelSent { cl_ord_id: cl });
        // UnknownOrder means it was filled or cancelled meanwhile: the report is on its way.
        let _ = ex.cancel(ROBOT, order_id);
    }

    /// Process execution reports. Returns fills, with the client order id when known.
    pub fn poll(
        &mut self,
        now: Minute,
        ex: &mut Exchange,
        j: &mut Journal,
    ) -> Vec<(Option<ClOrdId>, Execution)> {
        let mut fills = Vec::new();
        for event in ex.drain(ROBOT) {
            match event {
                ExecEvent::Fill(e) => {
                    let cl = self.by_order_id.get(&e.order_id).copied();
                    if let Some(cl) = cl {
                        let o = self.orders.get_mut(&cl).unwrap();
                        o.filled += e.qty;
                        if o.filled >= o.qty {
                            o.state = OrderState::Filled;
                            self.retire(cl);
                        }
                    }
                    fills.push((cl, e));
                }
                ExecEvent::Cancelled { order_id, reason } => {
                    if let Some(&cl) = self.by_order_id.get(&order_id) {
                        self.orders.get_mut(&cl).unwrap().state = OrderState::Cancelled;
                        self.retire(cl);
                        j.log(
                            now,
                            Event::OrderCancelled {
                                cl_ord_id: cl,
                                reason,
                            },
                        );
                    }
                }
            }
        }
        fills
    }

    /// After a reconnect: anything we think is live but the exchange does not
    /// is closed, and the full execution recap is returned so that fills lost
    /// in flight can be applied.
    pub fn reconcile(
        &mut self,
        now: Minute,
        ex: &Exchange,
        j: &mut Journal,
    ) -> (usize, Vec<(Option<ClOrdId>, Execution)>) {
        let open: HashSet<OrderId> = ex.open_orders(ROBOT).iter().map(|o| o.order_id).collect();
        let mut closed = 0;
        for cl in self.active_ids() {
            let o = self.orders.get_mut(&cl).unwrap();
            if o.order_id.is_none_or(|id| !open.contains(&id)) {
                o.state = OrderState::Cancelled;
                self.retire(cl);
                closed += 1;
                j.log(
                    now,
                    Event::OrderCancelled {
                        cl_ord_id: cl,
                        reason: CancelReason::CancelOnDisconnect,
                    },
                );
            }
        }
        let recap = ex
            .executions(ROBOT)
            .iter()
            .map(|e| (self.by_order_id.get(&e.order_id).copied(), *e))
            .collect();
        (closed, recap)
    }

    fn retire(&mut self, cl: ClOrdId) {
        let product = self.orders[&cl].product;
        if self.active.get(&product) == Some(&cl) {
            self.active.remove(&product);
        }
    }
}
