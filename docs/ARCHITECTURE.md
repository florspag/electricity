# Architecture of the intraday robot

This document describes how the robot is built, why each component exists, and what would change in a production deployment.

## 1. Data flow

```text
                ┌──────────────────────────── Exchange (simulated SIDC) ────────────────────────────┐
                │  96 order books · gate closure · price limits · ClOrdId dedup · drop copy         │
                └───────▲───────────────────────────────┬───────────────────────────┬───────────────┘
                        │ orders / cancels              │ execution reports         │ public trades
                        │                               ▼                           ▼
 forecasts ──►  ┌───────┴────────┐   intent   ┌──────────────┐  ok  ┌──────────────┐   ┌─────────────┐
 (hourly)       │    Strategy    │──────────► │  Pre-trade   │────► │   Gateway    │   │  Analytics  │
                │  (wind hedge)  │            │     risk     │      │  (lifecycle) │   │ (VWAP, mid) │
                └───────▲────────┘            └──────┬───────┘      └──────┬───────┘   └──────┬──────┘
                        │ position, reference        │ reject              │ fills            │ reference
                        │                            ▼                     ▼                  │ price
                ┌───────┴────────────────────────────────────────────────────────┐          │
                │  Positions & P&L (dedup by trade id) ◄─────────────────────────┼──────────┘
                └───────────────────────────────┬────────────────────────────────┘
                                                ▼
                                   Journal (append-only JSONL) ──► Replay / audit / alerts
```

The robot runs as an event loop with one iteration per simulated minute (`Robot::on_tick`):

1. Ingest public trades into the per-product rolling VWAP.
2. Apply execution reports from the gateway to the positions.
3. Pick up a new forecast if one was published.
4. Check the loss limit every 15 minutes, using mark-to-market against the mid price.
5. Rebalance the products whose turn it is. Products are staggered across minutes so the order flow stays smooth: on each rebalance the robot cancels the working order, computes a new child order, passes it through risk and sends it.

## 2. Components

### Order book (`orderbook.rs`)
- Price-time priority. Bids and asks are stored as `BTreeMap<Price, VecDeque<Order>>`, with a `HashMap<OrderId, (Side, Price)>` index.
- Trades execute at the resting order's price. Supports GTC and IOC.
- Costs: getting the best price is O(log n), inserting an order is O(log n), and a cancel is O(log n) plus a scan of its price level.
- Prices and quantities are integers, so there are no rounding errors in matching.

### Exchange (`exchange.rs`)
It models the exchange behaviours that a robot has to handle:
- **Gate closure:** a product stops trading 30 minutes before delivery, and its resting orders are cancelled.
- **Client order id uniqueness:** a resent order is rejected as `DuplicateClOrdId` instead of being placed twice.
- **Cancel-on-disconnect:** when the session drops, all resting orders are pulled and in-flight reports are lost.
- **Execution recap (drop copy):** the full list of the participant's executions, used for reconciliation.
- **Harmonised intraday price limits:** ±9,999 EUR/MWh.

### Strategy (`robot/strategy.rs`)
The robot hedges an asset: its target position is the latest production forecast. The gap between target and position is executed with a TWAP whose urgency increases as gate closure approaches:
- **Quantity:** the remaining gap divided by the number of slices left before gate closure, with a minimum of 1 MW and a maximum of 10 MW.
- **Price:** while more than 60 minutes remain, the order is passive: one tick inside the spread, never through the reference price. In the last 60 minutes it takes the best opposite price.
- **Deadband:** gaps under 0.5 MW are left to imbalance settlement, to avoid churn.

The strategy is a pure function of (forecast, position, time to gate, book, reference), which makes it easy to unit-test.

### Pre-trade risk (`robot/risk.rs`)
Every order passes through these checks in order. The first failure rejects the order, and the rejection is journaled:

| Check | Protects against |
| --- | --- |
| Kill switch | Any trading after a stop |
| Order size ≤ 15 MW | Fat-finger quantities |
| Position after order within [−5, 110] MW sold | Over-selling beyond capacity, or turning into a buyer |
| Price within ±40 EUR of the reference | Fat-finger prices, stale or corrupt data |
| ≤ 60 orders per minute | Runaway loops |

The **kill switch** is triggered manually, by an intraday loss beyond the limit, or by 5 consecutive exchange rejects. It cancels every working order and blocks all new ones.

The reference price is the 60-minute VWAP on the product. If there have been no trades, it falls back to the mid price, then to the day-ahead price.

### Gateway (`robot/gateway.rs`)
- Each order has a state machine: `PendingNew → Live → Filled | Cancelled | Rejected`.
- **Idempotent send:** the client order id is assigned before sending. If the acknowledgement is lost, the gateway retries with the same id. The exchange answers `DuplicateClOrdId`, and the gateway looks the order up by id. As a result, a timeout can never produce a duplicate order.
- **Cancels are requests:** an order counts as gone only when the exchange confirms it. Fills can race with a cancel, and this is handled.
- **Reconciliation after reconnect:** any order the robot believes is live but the exchange does not list is closed locally. The execution recap is then applied to recover fills that were lost in flight.

### Positions (`robot/positions.rs`)
- Fills are deduplicated by trade id. The live report and the drop copy can therefore both be applied safely: applying a fill is idempotent.
- Intraday cash and mark-to-market are tracked per product. The day-ahead position is loaded at start.

### Journal and replay (`journal.rs`, `replay.rs`)
- Every decision and every event is appended as one JSON line: forecast, order, acknowledgement, timeout, recovery, risk reject, cancel, fill, disconnect, reconciliation, kill switch, gate closure and settlement.
- `replay` rebuilds positions and P&L from the journal alone, recomputes every settlement, and checks the total against the recorded one. This shows that the journal fully explains the P&L, which is the property a REMIT inquiry or a post-mortem needs: every order can be explained after the fact.

## 3. Simulation model (`scenario.rs`, `agents.rs`)

| Element | Model |
| --- | --- |
| Production | Mean-reverting capacity factor, plus a weather front that makes the wind drop in the afternoon |
| Forecast | `actual + σ(h)·z`. σ shrinks with the horizon h as `1.5 + 2.2·√h` MW. z is autocorrelated across updates (ρ = 0.85) and shares a common factor across products. Updated hourly. |
| Day-ahead price | Winter daily shape (morning and evening peaks), lowered by high wind |
| Intraday fair value | Day-ahead price − 0.4 EUR/MWh per MW of forecast revision, plus a random walk. The market sees the same weather, so the hedge is costly. |
| Imbalance price | Fair value at gate closure, adjusted for the final surprise, ± a 25 EUR/MWh penalty |
| Market makers | 2 agents with 3 levels each side, requoting every 3 or 5 minutes. Spreads tighten and size grows near gate closure. |
| Noise traders | IOC orders with an arrival rate that grows near gate closure |

Information discipline: the robot only reads forecasts published at or before the current minute, plus the public order book and trades. It never sees the fair value or the actual production.

Random number streams for weather, market and failures are seeded separately, so the robot's own behaviour does not change the weather or the market agents' random draws.

## 4. Design choices

- **Single-threaded, deterministic event loop.** Determinism makes every run reproducible and every test exact. In production, the same core would sit behind asynchronous I/O: the strategy, risk and positions stay as pure, synchronous logic, and only the gateway deals with the network.
- **Integers on the order path, floating point for analytics.** Matching and limits use ticks and lots. P&L uses f64.
- **Risk is a separate component the strategy cannot bypass.** The robot only reaches the gateway through `RiskEngine::check`.
- **One working order per product.** This keeps the state small and the reasoning simple. The cost is a cancel/replace on every rebalance, which a production version would reduce by amending orders in place when the exchange supports it.

## 5. Path to production

| Here | In production |
| --- | --- |
| In-process exchange | Exchange API (e.g. EPEX/Nord Pool via the M7 platform, or a vendor gateway such as Trayport), with heartbeats and sequence numbers |
| Minute ticks | Event-driven processing of order book deltas, at sub-second latency |
| Forecasts from the scenario | Forecast service (wind/solar models, consumption, plant availability) published on a message bus (Kafka) |
| JSONL journal | Durable event store (Kafka topic plus a time-series database); REMIT transaction reporting fed from it |
| Printed alerts | Metrics (Prometheus), dashboards for traders, on-call alerting, kill switch exposed in the trading UI |
| One wind farm | Portfolio netting across assets (wind, solar, batteries, CCGT) before going to the market |
| TWAP | Liquidity-aware execution (participation rate, order book imbalance) and cross-border routing |
| Unit and scenario tests | The same tests, plus record-and-replay of real market days, paper trading, then gradual rollout behind limits |

## 6. Known simplifications

- Market makers do not manage inventory and there is no self-trade prevention.
- No latency or queue modelling between the robot and the exchange: actions are instantaneous.
- No block products, no cross-border capacity, no intraday auctions (IDA).
- The imbalance price is a simple dual-price model, not a real TSO's formula.
- The day-ahead position is taken as given; the day-ahead bid is not optimised.
