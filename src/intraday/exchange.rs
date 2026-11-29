//! In-process exchange: one order book per product, gate closure, and the
//! session behaviour a robot must cope with (cancel-on-disconnect, duplicate
//! client order ids, execution recap).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::orderbook::{OrderBook, TimeInForce, Trade};
use super::*;

/// Harmonised intraday price limits: ±9,999 EUR/MWh.
pub const MIN_PRICE: Price = -999_900;
pub const MAX_PRICE: Price = 999_900;

#[derive(Debug, Clone, Copy)]
pub struct OrderRequest {
    pub cl_ord_id: ClOrdId,
    pub product: ProductId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub tif: TimeInForce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    NotConnected,
    DuplicateClOrdId,
    ProductClosed,
    PriceOutOfLimits,
    InvalidQuantity,
    UnknownOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelReason {
    Requested,
    CancelOnDisconnect,
    GateClosure,
    ImmediateOrCancel,
}

/// One fill, from the point of view of one participant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Execution {
    pub trade_id: TradeId,
    pub order_id: OrderId,
    pub product: ProductId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
    pub minute: Minute,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExecEvent {
    Fill(Execution),
    Cancelled {
        order_id: OrderId,
        reason: CancelReason,
    },
}

/// Public trade feed entry.
#[derive(Debug, Clone, Copy)]
pub struct TapeEntry {
    pub minute: Minute,
    pub product: ProductId,
    pub price: Price,
    pub qty: Qty,
}

#[derive(Debug, Clone, Copy)]
pub struct OpenOrder {
    pub order_id: OrderId,
    pub cl_ord_id: ClOrdId,
    pub product: ProductId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
}

/// A participant with a private session: gets execution reports, has its
/// client order ids checked, can be disconnected.
#[derive(Default)]
struct Member {
    connected: bool,
    outbox: Vec<ExecEvent>,
    executions: Vec<Execution>,
    cl_ord_ids: HashMap<ClOrdId, OrderId>,
}

pub struct Exchange {
    books: Vec<OrderBook>,
    open: Vec<bool>,
    next_order_id: OrderId,
    next_trade_id: TradeId,
    members: HashMap<ParticipantId, Member>,
    live: HashMap<OrderId, (ParticipantId, ClOrdId, ProductId)>,
    tape: Vec<TapeEntry>,
}

impl Exchange {
    pub fn new(products: usize) -> Self {
        Self {
            books: (0..products).map(|_| OrderBook::new()).collect(),
            open: vec![true; products],
            next_order_id: 1,
            next_trade_id: 1,
            members: HashMap::new(),
            live: HashMap::new(),
            tape: Vec::new(),
        }
    }

    pub fn add_member(&mut self, who: ParticipantId) {
        self.members.insert(
            who,
            Member {
                connected: true,
                ..Default::default()
            },
        );
    }

    pub fn submit(
        &mut self,
        now: Minute,
        who: ParticipantId,
        req: OrderRequest,
    ) -> Result<OrderId, RejectReason> {
        if let Some(m) = self.members.get(&who) {
            if !m.connected {
                return Err(RejectReason::NotConnected);
            }
            if m.cl_ord_ids.contains_key(&req.cl_ord_id) {
                return Err(RejectReason::DuplicateClOrdId);
            }
        }
        if !self.open.get(req.product).copied().unwrap_or(false) {
            return Err(RejectReason::ProductClosed);
        }
        if !(MIN_PRICE..=MAX_PRICE).contains(&req.price) {
            return Err(RejectReason::PriceOutOfLimits);
        }
        if req.qty <= 0 {
            return Err(RejectReason::InvalidQuantity);
        }

        let id = self.next_order_id;
        self.next_order_id += 1;
        if let Some(m) = self.members.get_mut(&who) {
            m.cl_ord_ids.insert(req.cl_ord_id, id);
        }
        let (trades, rested) =
            self.books[req.product].submit(id, who, req.side, req.price, req.qty, req.tif);
        let filled: Qty = trades.iter().map(|t| t.qty).sum();
        for t in &trades {
            self.record_trade(now, req.product, t);
        }
        if rested > 0 {
            self.live.insert(id, (who, req.cl_ord_id, req.product));
        } else if filled < req.qty {
            self.notify(
                who,
                ExecEvent::Cancelled {
                    order_id: id,
                    reason: CancelReason::ImmediateOrCancel,
                },
            );
        }
        Ok(id)
    }

    pub fn cancel(&mut self, who: ParticipantId, order_id: OrderId) -> Result<(), RejectReason> {
        if self.members.get(&who).is_some_and(|m| !m.connected) {
            return Err(RejectReason::NotConnected);
        }
        match self.live.get(&order_id) {
            Some((owner, _, product)) if *owner == who => {
                let product = *product;
                self.books[product].cancel(order_id);
                self.live.remove(&order_id);
                self.notify(
                    who,
                    ExecEvent::Cancelled {
                        order_id,
                        reason: CancelReason::Requested,
                    },
                );
                Ok(())
            }
            _ => Err(RejectReason::UnknownOrder),
        }
    }

    /// Look up an order by client order id, e.g. after a lost acknowledgement.
    pub fn order_by_cl_ord_id(&self, who: ParticipantId, cl: ClOrdId) -> Option<OrderId> {
        self.members.get(&who)?.cl_ord_ids.get(&cl).copied()
    }

    pub fn open_orders(&self, who: ParticipantId) -> Vec<OpenOrder> {
        self.live
            .iter()
            .filter(|(_, (owner, _, _))| *owner == who)
            .filter_map(|(&order_id, &(_, cl_ord_id, product))| {
                let o = self.books[product].get(order_id)?;
                Some(OpenOrder {
                    order_id,
                    cl_ord_id,
                    product,
                    side: o.side,
                    price: o.price,
                    qty: o.qty,
                })
            })
            .collect()
    }

    /// Every execution of a member since the start of the session (drop copy).
    pub fn executions(&self, who: ParticipantId) -> &[Execution] {
        self.members
            .get(&who)
            .map(|m| m.executions.as_slice())
            .unwrap_or(&[])
    }

    /// Execution reports waiting for a member. Nothing is delivered while it is disconnected.
    pub fn drain(&mut self, who: ParticipantId) -> Vec<ExecEvent> {
        match self.members.get_mut(&who) {
            Some(m) if m.connected => std::mem::take(&mut m.outbox),
            _ => Vec::new(),
        }
    }

    /// Session drop: messages in flight are lost and all resting orders of the
    /// member are cancelled by the exchange (cancel-on-disconnect).
    pub fn disconnect(&mut self, who: ParticipantId) {
        let Some(m) = self.members.get_mut(&who) else {
            return;
        };
        m.connected = false;
        m.outbox.clear();
        let ids: Vec<OrderId> = self
            .live
            .iter()
            .filter(|(_, (o, _, _))| *o == who)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let (_, _, product) = self.live.remove(&id).unwrap();
            self.books[product].cancel(id);
        }
    }

    pub fn reconnect(&mut self, who: ParticipantId) {
        if let Some(m) = self.members.get_mut(&who) {
            m.connected = true;
        }
    }

    /// Stop trading a product: every resting order is cancelled.
    pub fn close_gate(&mut self, product: ProductId) {
        self.open[product] = false;
        for order in self.books[product].clear() {
            if let Some((who, _, _)) = self.live.remove(&order.id) {
                self.notify(
                    who,
                    ExecEvent::Cancelled {
                        order_id: order.id,
                        reason: CancelReason::GateClosure,
                    },
                );
            }
        }
    }

    pub fn is_open(&self, product: ProductId) -> bool {
        self.open[product]
    }

    pub fn book(&self, product: ProductId) -> &OrderBook {
        &self.books[product]
    }

    pub fn tape(&self) -> &[TapeEntry] {
        &self.tape
    }

    fn record_trade(&mut self, now: Minute, product: ProductId, t: &Trade) {
        let trade_id = self.next_trade_id;
        self.next_trade_id += 1;
        self.tape.push(TapeEntry {
            minute: now,
            product,
            price: t.price,
            qty: t.qty,
        });
        for (who, order_id, side) in [
            (t.maker, t.maker_order, t.taker_side.opposite()),
            (t.taker, t.taker_order, t.taker_side),
        ] {
            if let Some(m) = self.members.get_mut(&who) {
                let e = Execution {
                    trade_id,
                    order_id,
                    product,
                    side,
                    price: t.price,
                    qty: t.qty,
                    minute: now,
                };
                m.executions.push(e);
                m.outbox.push(ExecEvent::Fill(e));
            }
        }
        if self.books[product].get(t.maker_order).is_none() {
            self.live.remove(&t.maker_order);
        }
    }

    fn notify(&mut self, who: ParticipantId, event: ExecEvent) {
        if let Some(m) = self.members.get_mut(&who) {
            m.outbox.push(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: ParticipantId = 9;

    fn req(cl: ClOrdId, side: Side, price: Price, qty: Qty) -> OrderRequest {
        OrderRequest {
            cl_ord_id: cl,
            product: 0,
            side,
            price,
            qty,
            tif: TimeInForce::Gtc,
        }
    }

    fn exchange() -> Exchange {
        let mut ex = Exchange::new(2);
        ex.add_member(ROBOT);
        ex
    }

    #[test]
    fn duplicate_cl_ord_id_is_rejected_not_doubled() {
        let mut ex = exchange();
        let id = ex.submit(0, ROBOT, req(1, Side::Buy, 5000, 10)).unwrap();
        assert_eq!(
            ex.submit(0, ROBOT, req(1, Side::Buy, 5000, 10)),
            Err(RejectReason::DuplicateClOrdId)
        );
        assert_eq!(ex.order_by_cl_ord_id(ROBOT, 1), Some(id));
        assert_eq!(ex.open_orders(ROBOT).len(), 1);
    }

    #[test]
    fn both_sides_of_a_trade_get_reports() {
        let mut ex = exchange();
        ex.submit(0, ROBOT, req(1, Side::Sell, 5000, 10)).unwrap();
        ex.submit(1, AGENT, req(0, Side::Buy, 5100, 4)).unwrap();
        let events = ex.drain(ROBOT);
        assert!(matches!(
            events[..],
            [ExecEvent::Fill(Execution {
                side: Side::Sell,
                qty: 4,
                price: 5000,
                ..
            })]
        ));
        assert_eq!(ex.tape().len(), 1);
    }

    #[test]
    fn disconnect_cancels_orders_and_loses_messages() {
        let mut ex = exchange();
        ex.submit(0, ROBOT, req(1, Side::Sell, 5000, 10)).unwrap();
        ex.submit(0, AGENT, req(0, Side::Buy, 5000, 3)).unwrap();
        ex.disconnect(ROBOT);
        assert!(ex.open_orders(ROBOT).is_empty());
        assert!(ex.book(0).is_empty());
        assert_eq!(
            ex.submit(1, ROBOT, req(2, Side::Sell, 5000, 1)),
            Err(RejectReason::NotConnected)
        );
        ex.reconnect(ROBOT);
        assert!(ex.drain(ROBOT).is_empty(), "fill report was lost in flight");
        assert_eq!(
            ex.executions(ROBOT).len(),
            1,
            "but the drop copy still has it"
        );
    }

    #[test]
    fn gate_closure_cancels_and_rejects() {
        let mut ex = exchange();
        let id = ex.submit(0, ROBOT, req(1, Side::Buy, 5000, 10)).unwrap();
        ex.close_gate(0);
        assert_eq!(
            ex.drain(ROBOT),
            vec![ExecEvent::Cancelled {
                order_id: id,
                reason: CancelReason::GateClosure
            }]
        );
        assert_eq!(
            ex.submit(1, ROBOT, req(2, Side::Buy, 5000, 1)),
            Err(RejectReason::ProductClosed)
        );
    }

    #[test]
    fn rejects_prices_outside_harmonised_limits() {
        let mut ex = exchange();
        assert_eq!(
            ex.submit(0, ROBOT, req(1, Side::Buy, 1_000_000, 1)),
            Err(RejectReason::PriceOutOfLimits)
        );
    }
}
