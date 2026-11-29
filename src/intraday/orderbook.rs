//! Limit order book with price-time priority, as on a continuous intraday market.

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use super::{OrderId, ParticipantId, Price, Qty, Side, eur};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeInForce {
    /// Rests in the book until filled or cancelled.
    Gtc,
    /// Immediate-or-cancel: fills what it can, drops the rest.
    Ioc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestingOrder {
    pub id: OrderId,
    pub owner: ParticipantId,
    pub side: Side,
    pub price: Price,
    pub qty: Qty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trade {
    pub maker_order: OrderId,
    pub maker: ParticipantId,
    pub taker_order: OrderId,
    pub taker: ParticipantId,
    pub taker_side: Side,
    /// Always the resting (maker) order's price.
    pub price: Price,
    pub qty: Qty,
}

#[derive(Debug, Default)]
pub struct OrderBook {
    bids: BTreeMap<Price, VecDeque<RestingOrder>>,
    asks: BTreeMap<Price, VecDeque<RestingOrder>>,
    index: HashMap<OrderId, (Side, Price)>,
}

impl OrderBook {
    pub fn new() -> Self {
        Self::default()
    }

    /// Match an incoming limit order against the opposite side: best price
    /// first, then FIFO within a price level. Returns the trades and the
    /// quantity left resting in the book (always 0 for IOC).
    pub fn submit(
        &mut self,
        id: OrderId,
        owner: ParticipantId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
    ) -> (Vec<Trade>, Qty) {
        let mut remaining = qty;
        let mut trades = Vec::new();
        let opposite = match side {
            Side::Buy => &mut self.asks,
            Side::Sell => &mut self.bids,
        };

        while remaining > 0 {
            let best = match side {
                Side::Buy => opposite.keys().next().copied(),
                Side::Sell => opposite.keys().next_back().copied(),
            };
            let Some(level) = best else { break };
            let crosses = match side {
                Side::Buy => level <= price,
                Side::Sell => level >= price,
            };
            if !crosses {
                break;
            }
            let queue = opposite.get_mut(&level).expect("level exists");
            while remaining > 0
                && let Some(maker) = queue.front_mut()
            {
                let q = remaining.min(maker.qty);
                maker.qty -= q;
                remaining -= q;
                trades.push(Trade {
                    maker_order: maker.id,
                    maker: maker.owner,
                    taker_order: id,
                    taker: owner,
                    taker_side: side,
                    price: level,
                    qty: q,
                });
                if maker.qty == 0 {
                    let filled = maker.id;
                    self.index.remove(&filled);
                    queue.pop_front();
                }
            }
            if queue.is_empty() {
                opposite.remove(&level);
            }
        }

        if remaining == 0 || tif == TimeInForce::Ioc {
            return (trades, 0);
        }
        self.levels_mut(side)
            .entry(price)
            .or_default()
            .push_back(RestingOrder {
                id,
                owner,
                side,
                price,
                qty: remaining,
            });
        self.index.insert(id, (side, price));
        (trades, remaining)
    }

    pub fn cancel(&mut self, id: OrderId) -> Option<RestingOrder> {
        let (side, price) = self.index.remove(&id)?;
        let levels = self.levels_mut(side);
        let queue = levels.get_mut(&price)?;
        let pos = queue.iter().position(|o| o.id == id)?;
        let order = queue.remove(pos);
        if queue.is_empty() {
            levels.remove(&price);
        }
        order
    }

    pub fn get(&self, id: OrderId) -> Option<&RestingOrder> {
        let (side, price) = self.index.get(&id)?;
        self.levels(*side).get(price)?.iter().find(|o| o.id == id)
    }

    /// Best bid price and total quantity at that level.
    pub fn best_bid(&self) -> Option<(Price, Qty)> {
        self.bids
            .iter()
            .next_back()
            .map(|(p, q)| (*p, q.iter().map(|o| o.qty).sum()))
    }

    pub fn best_ask(&self) -> Option<(Price, Qty)> {
        self.asks
            .iter()
            .next()
            .map(|(p, q)| (*p, q.iter().map(|o| o.qty).sum()))
    }

    /// Mid price in EUR/MWh, if both sides are quoted.
    pub fn mid(&self) -> Option<f64> {
        Some((eur(self.best_bid()?.0) + eur(self.best_ask()?.0)) / 2.0)
    }

    /// Top `n` price levels of one side, best first.
    pub fn depth(&self, side: Side, n: usize) -> Vec<(Price, Qty)> {
        let level = |(p, q): (&Price, &VecDeque<RestingOrder>)| (*p, q.iter().map(|o| o.qty).sum());
        match side {
            Side::Buy => self.bids.iter().rev().take(n).map(level).collect(),
            Side::Sell => self.asks.iter().take(n).map(level).collect(),
        }
    }

    /// Remove every resting order (e.g. at gate closure).
    pub fn clear(&mut self) -> Vec<RestingOrder> {
        self.index.clear();
        let bids = std::mem::take(&mut self.bids);
        let asks = std::mem::take(&mut self.asks);
        bids.into_values()
            .chain(asks.into_values())
            .flatten()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    fn levels(&self, side: Side) -> &BTreeMap<Price, VecDeque<RestingOrder>> {
        match side {
            Side::Buy => &self.bids,
            Side::Sell => &self.asks,
        }
    }

    fn levels_mut(&mut self, side: Side) -> &mut BTreeMap<Price, VecDeque<RestingOrder>> {
        match side {
            Side::Buy => &mut self.bids,
            Side::Sell => &mut self.asks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Side::*;
    use TimeInForce::*;

    #[test]
    fn rests_when_not_crossing() {
        let mut b = OrderBook::new();
        assert_eq!(b.submit(1, 1, Buy, 5000, 10, Gtc), (vec![], 10));
        assert_eq!(b.submit(2, 2, Sell, 5100, 20, Gtc), (vec![], 20));
        assert_eq!(b.best_bid(), Some((5000, 10)));
        assert_eq!(b.best_ask(), Some((5100, 20)));
        assert_eq!(b.mid(), Some(50.5));
    }

    #[test]
    fn matches_best_price_first_at_maker_price() {
        let mut b = OrderBook::new();
        b.submit(1, 1, Sell, 5200, 10, Gtc);
        b.submit(2, 1, Sell, 5100, 10, Gtc);
        let (trades, rested) = b.submit(3, 2, Buy, 5300, 15, Gtc);
        assert_eq!(rested, 0);
        assert_eq!(
            trades
                .iter()
                .map(|t| (t.maker_order, t.price, t.qty))
                .collect::<Vec<_>>(),
            vec![(2, 5100, 10), (1, 5200, 5)]
        );
        assert_eq!(b.best_ask(), Some((5200, 5)));
    }

    #[test]
    fn fifo_within_a_level() {
        let mut b = OrderBook::new();
        b.submit(1, 1, Buy, 5000, 10, Gtc);
        b.submit(2, 2, Buy, 5000, 10, Gtc);
        let (trades, _) = b.submit(3, 3, Sell, 5000, 12, Gtc);
        assert_eq!(trades[0].maker_order, 1);
        assert_eq!(trades[1].maker_order, 2);
        assert_eq!(b.get(2).unwrap().qty, 8);
    }

    #[test]
    fn partial_fill_rests_remainder() {
        let mut b = OrderBook::new();
        b.submit(1, 1, Sell, 5000, 5, Gtc);
        let (trades, rested) = b.submit(2, 2, Buy, 5000, 8, Gtc);
        assert_eq!((trades.len(), rested), (1, 3));
        assert_eq!(b.best_bid(), Some((5000, 3)));
        assert_eq!(b.best_ask(), None);
    }

    #[test]
    fn ioc_never_rests() {
        let mut b = OrderBook::new();
        b.submit(1, 1, Sell, 5000, 5, Gtc);
        let (trades, rested) = b.submit(2, 2, Buy, 5000, 8, Ioc);
        assert_eq!((trades.len(), rested), (1, 0));
        assert!(b.is_empty());
    }

    #[test]
    fn cancel_removes_order_and_empty_level() {
        let mut b = OrderBook::new();
        b.submit(1, 1, Buy, 5000, 5, Gtc);
        b.submit(2, 1, Buy, 4900, 5, Gtc);
        assert_eq!(b.cancel(1).map(|o| o.id), Some(1));
        assert_eq!(b.cancel(1), None);
        assert_eq!(b.best_bid(), Some((4900, 5)));
        assert_eq!(b.depth(Buy, 5), vec![(4900, 5)]);
    }
}
