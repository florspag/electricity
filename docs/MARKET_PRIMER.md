# Short-term power markets: a primer for this codebase

This primer explains the European short-term electricity market concepts that the code models, and points to where each one lives. It covers only what is needed to read the code; see the references at the end for more.

## 1. Why electricity is different

| Property | Consequence | In the code |
| --- | --- | --- |
| Hardly storable at scale | Supply must equal demand at every moment, so prices can spike or go negative | Day-ahead backtester: batteries earn money from these swings |
| Product = delivery period + zone | A MWh delivered at 08:00 is not the same product as one at 14:00 | `ProductId` = one quarter-hour of the delivery day, 96 products |
| Network constraints | Prices differ between bidding zones | Not modelled (one zone) |
| Weather-driven supply | Wind and solar forecasts change hour by hour | `scenario.rs`: hourly forecast revisions |

Power vs energy: a product is quoted in **MW** (power held over the period) and priced in **EUR/MWh**. Over a 15-minute product, 10 MW = 2.5 MWh. That is why `notional()` multiplies by `QH_HOURS = 0.25`.

## 2. The timeline of markets

```text
years ... weeks          D-1 12:00            D-1 15:00 ──────────────► D, until H−30min    after delivery
   │                         │                     │                           │                  │
 Futures (EEX)        Day-ahead auction     Continuous intraday            Balancing          Imbalance
 base / peak          (SDAC, one blind      (SIDC/XBID order book,         (TSO activates     settlement
 hedges               auction, 15-min       pay-as-bid, 24/7)              reserves)          (BRP pays
                      prices since Oct 2025)                                                  its gap)
                             │                     │                                               │
                      dayahead/               intraday/                                     session.rs
                                              (this robot)                                  settle()
```

- **Day-ahead (SDAC).** One auction the day before delivery, which sets a price for every period at once. The `dayahead/` backtester uses these prices. The intraday robot starts from a day-ahead position: the farm sold its 11:00 forecast in the auction.
- **Continuous intraday (SIDC).** An order book per product, which trades until shortly before delivery. Trades happen at the resting order's price ("pay-as-bid" from the taker's point of view). This is where robots operate, because there are hundreds of products, the book changes constantly and forecasts keep moving. → `orderbook.rs`, `exchange.rs`
- **Gate closure.** Trading for a product stops a fixed time before delivery: up to about 60 minutes cross-border, less on some local markets. The code uses 30 minutes. → `Scenario::gate_closure`, `Exchange::close_gate`
- **Imbalance settlement.** After delivery, each balance responsible party (BRP) settles the gap between what it sold and what it actually produced at the imbalance price set by the TSO. → `session::settle`

## 3. Imbalance: the cost the robot avoids

A wind farm commits to delivering its forecast. When reality differs, the farm is settled at the imbalance price, which is designed to be worse than the market:

| Situation | Imbalance | Settled at | In the code |
| --- | --- | --- | --- |
| Produced more than sold (long) | actual − sold > 0 | Surplus sold at the **long** price, below market | `imbalance_long = ref − 25` |
| Produced less than sold (short) | actual − sold < 0 | Shortfall bought at the **short** price, above market | `imbalance_short = ref + 25` |

A real TSO computes this price from the activated balancing energy. Using one price for each direction (dual pricing) captures the essential incentive: an unhedged gap costs you, whichever way it goes.

### Worked example

Product 18:00–18:15. The farm sold 50 MW day-ahead at 95 EUR/MWh. At 08:00 the forecast drops to 40 MW.

| Option | What happens | Cash on the 10 MW gap (2.5 MWh) |
| --- | --- | --- |
| Do nothing | Short 10 MW at the short price, about 99 + 25 = 124 EUR/MWh | −2.5 × 124 = **−310 EUR** |
| Robot buys back 10 MW intraday | Price has risen with the forecast revision to about 99 EUR, plus about 1 EUR of spread | −2.5 × 100 = **−250 EUR** |

The robot saves about 60 EUR on one quarter-hour. Over 96 products and every forecast revision, this adds up to the +4,400 EUR per day shown in the session report.

Note that the price *rises* when the forecast drops: the rest of the market's wind fleet sees the same weather and buys too. Hedging is never free. The model encodes this as `price_impact = 0.4 EUR/MWh per MW` of revision.

## 4. The order book

```text
        BIDS (buy)                     ASKS (sell)
  price   qty   orders           price   qty   orders
  78.40   4.0   [mm1]            79.20   2.0   [mm1, robot]  ← best ask
  78.10   8.0   [mm2, mm1] ← best bid
  77.40   6.0   [mm1]            80.20   3.0   [mm1]
                                 81.00   8.0   [mm2]
```

- **Price-time priority:** the best price trades first; at the same price, the earliest order trades first.
- **Maker and taker:** the resting order is the maker and sets the trade price. The incoming order that crosses the spread is the taker.
- **GTC / IOC:** good-till-cancelled orders rest in the book; immediate-or-cancel orders fill what they can and drop the rest. SIDC supports both, as well as FOK and iceberg orders.
- **Spread and depth:** far from delivery, spreads are wide and depth is thin. Close to gate closure, liquidity concentrates. → `agents.rs` urgency factor.

## 5. Execution: passive vs aggressive

| | Passive (join or improve the best price) | Aggressive (cross the spread) |
| --- | --- | --- |
| Price | Better: earns the spread | Worse: pays the spread |
| Certainty | May not fill | Fills at once |
| Hidden cost | Adverse selection: fills often come just as the price moves against you | Market impact on large size |

The robot's schedule (`strategy.rs`) is passive while there is time and aggressive in the last hour before gate closure. Quantity is spread over the remaining time (TWAP). This is the usual balance between **price risk** (waiting) and **execution cost** (crossing).

Other common execution algorithms, which are not implemented here:

- **VWAP:** follows the market's volume profile. `analytics.rs` has the streaming VWAP needed to measure against it.
- **POV:** trades a fixed percentage of observed volume.
- **Iceberg:** shows only part of the size in the book.

## 6. Trading-system vocabulary used in the code

| Term | Meaning | Where |
| --- | --- | --- |
| ClOrdId | Client order id, chosen by the sender and unique per session | `gateway.rs` |
| Ack | The exchange's confirmation that an order was accepted | `Event::OrderAcked` |
| Cancel-on-disconnect | The exchange pulls all your orders if your session drops | `Exchange::disconnect` |
| Drop copy | An independent feed of your executions, used to reconcile | `Exchange::executions` |
| Reconciliation | Making local state agree with the exchange's | `Gateway::reconcile` |
| Pre-trade checks | Limits applied before an order leaves | `risk.rs` |
| Price collar | Maximum distance from a reference price | `RiskCheck::PriceCollar` |
| Fat finger | A wrong price or quantity typed or generated by mistake | `--fat-finger-at` |
| Kill switch | Stop all trading and pull all orders | `RiskEngine::kill`, `Robot::kill` |
| Mark-to-market | Valuing open positions at current market prices | `Positions::intraday_mtm` |
| BRP | Balance responsible party, which pays for its imbalance | The wind farm here |
| REMIT | EU regulation on wholesale energy market integrity: transaction reporting, no manipulation, every order must be explainable | `journal.rs`, `replay.rs` |

## 7. Day-ahead batteries (the other half of the repo)

The day-ahead auction publishes all of tomorrow's prices at once. A battery buys in cheap periods and sells in expensive ones, subject to its capacity (MWh), power (MW), round-trip efficiency and fees. With all of a day's prices known, the optimal schedule is a small dynamic program over the state of charge (`dayahead/optimizer.rs`). The `threshold` and `daily-spread` strategies show how much of that optimum simple rules capture.

## References

- EPEX SPOT: [market segments and trading rules](https://www.epexspot.com/en)
- ENTSO-E: [single day-ahead and intraday coupling (SDAC/SIDC)](https://www.entsoe.eu/network_codes/cacm/implementation/)
- ACER: [REMIT](https://www.acer.europa.eu/remit) and the harmonised price limits decisions
- ENTSO-E Transparency Platform: [historical day-ahead prices](https://transparency.entsoe.eu/), usable with `day-ahead backtest --data`
