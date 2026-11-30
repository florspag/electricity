# Architecture of the intraday robot

This document describes how the intraday robot is built: what each component does, the guarantees it provides, how the components interact over a trading session, and what would change in production.

Related documents:

- [MARKET_PRIMER.md](MARKET_PRIMER.md): the market concepts the code models
- [JOURNAL.md](JOURNAL.md): the audit journal format
- [DEMO.md](DEMO.md): a guided walkthrough

Contents

1. [Goals and non-goals](#1-goals-and-non-goals)
2. [Session timeline](#2-session-timeline)
3. [Module map](#3-module-map)
4. [Data flow](#4-data-flow)
5. [The event loop](#5-the-event-loop)
6. [Components](#6-components)
7. [Order lifecycle and failure handling](#7-order-lifecycle-and-failure-handling)
8. [P&L and settlement](#8-pl-and-settlement)
9. [Simulation model](#9-simulation-model)
10. [Determinism and performance](#10-determinism-and-performance)
11. [Testing strategy](#11-testing-strategy)
12. [Extending the system](#12-extending-the-system)
13. [Design choices](#13-design-choices)
14. [Path to production](#14-path-to-production)
15. [Known simplifications](#15-known-simplifications)
16. [Browser trading screen](#16-browser-trading-screen)

---

## 1. Goals and non-goals

### Goals

- Model one realistic asset-backed trading problem from end to end: hedging the forecast error of a wind farm on the continuous intraday market.
- Treat the parts that matter in production as first-class concerns, not afterthoughts: pre-trade risk, a kill switch, idempotent order handling, recovery after a disconnect, and a complete audit trail.
- Be deterministic and fast, so that every behaviour can be reproduced exactly and checked by a test.
- Keep trading logic (strategy, risk, positions) independent of I/O, so it would carry over unchanged to a real exchange connection.

### Non-goals

- Realistic latency or queue modelling. The exchange is in-process and responds instantly.
- Price prediction. The robot trades on production forecasts, not on a view of where prices will go.
- A multi-asset portfolio. There is one wind farm and one bidding zone.

---

## 2. Session timeline

All times are local. The delivery day D is 2026-12-01. The simulation clock (`Minute`) counts minutes since the intraday session opened.

```text
D-1 11:00      D-1 15:00             D 00:00        D 00:15  ...  D 23:15        D 23:45
   │              │                     │              │             │              │
   │ DA forecast  │ intraday opens      │ delivery of  │             │ last gate    │ last
   │ (sold in     │ minute 0            │ product 0    │             │ closure      │ delivery
   │  the auction)│ forecasts hourly    │ minute 540   │             │ minute 1935  │
   ▼              ▼                     ▼              ▼             ▼              ▼
───●──────────────●─────────────────────●──────────────●─────────────●──────────────●──►
  -240            0                    540            555          1935           1965

Product p (quarter-hour p of day D):
  delivery start = 540 + 15·p
  gate closure   = delivery start − 30   (product 0 closes at D-1 23:30, minute 510)
```

- All 96 products open together at minute 0. Each product closes at its own gate closure, so the number of tradable products falls during the delivery day.
- A new weather forecast is published every 60 minutes, starting at minute 0.
- Imbalance settlement happens after the last gate closure, at minute 1935.

---

## 3. Module map

```text
intraday/
├── mod.rs              shared types: Price, Qty, Side, ids, unit conversions
├── orderbook.rs        OrderBook                           (no dependencies)
├── exchange.rs         Exchange ──uses──► OrderBook
├── analytics.rs        RollingVwap, MovingAverage          (no dependencies)
├── scenario.rs         Scenario: production, forecasts, prices
├── agents.rs           Agents ──trade on──► Exchange, read Scenario
├── journal.rs          Event, Record, Journal
├── robot/
│   ├── strategy.rs     WindHedge   (pure function of its inputs)
│   ├── risk.rs         RiskEngine  (pure, plus a small amount of state)
│   ├── positions.rs    Positions   (pure)
│   ├── gateway.rs      Gateway ──talks to──► Exchange, writes ──► Journal
│   └── mod.rs          Robot: wires strategy → risk → gateway → positions
├── session.rs          run(): wires Scenario, Exchange, Agents, Robot, Journal
└── replay.rs           replay(): reads a Journal file, depends on nothing else
```

Dependencies only point inwards. `strategy`, `risk` and `positions` know nothing about the exchange connection. Only `gateway` talks to `Exchange`. `replay` depends only on the journal format, so an audit tool built on it cannot share a bug with the robot.

---

## 4. Data flow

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

What the robot can see:

| Input | Source | Visible to the robot? |
| --- | --- | --- |
| Day-ahead position and price | Auction result, loaded at start | Yes |
| Production forecast | Latest publication at or before `now` | Yes, never a future one |
| Order book (best bid/ask, depth) | `Exchange::book` | Yes (public) |
| Public trades | `Exchange::tape` | Yes (public) |
| Own executions | Gateway reports, or the drop copy after a reconnect | Yes (private) |
| Fair value used by the market makers | `Scenario::fundamental` | **No** |
| Actual production | `Scenario::actual_mw` | **No**, only revealed at settlement |

This restriction is what keeps the backtest honest. The robot's decisions use only information it would have at that moment.

---

## 5. The event loop

### 5.1 Session loop (`session::run`)

Each simulated minute runs these steps in a fixed order:

```text
for now in 0..=1935:
    1. gate closures       ex.close_gate(p) for products closing now; robot.on_gate_closure(p)
    2. market agents act   market makers requote, noise traders send IOC orders
    3. failure injection   disconnect / reconnect, fat-finger flag, manual kill
    4. robot.on_tick(now)
then:
    5. settlement          imbalance per product, then the SessionEnd event
```

The order matters. Agents trade *before* a scheduled disconnect, so fills on the robot's orders can be in flight when the session drops. This is exactly the case that reconciliation has to handle.

### 5.2 Robot tick (`Robot::on_tick`)

```text
1. ingest public trades since the last tick  → per-product 60-min rolling VWAP
2. if disconnected: stop here
3. sync: drain execution reports           → positions (deduplicated by trade id) + journal
4. pick up a newly published forecast      → journal ForecastUpdate
5. if the kill switch is on: stop here
6. every 15 minutes: mark-to-market check  → may trigger the kill switch
7. for each open product whose turn it is ((now + p) % 5 == 0):
       rebalance(p)
```

`rebalance(p)` runs five steps for one product:

```text
cancel the working order, if any → sync
reference = VWAP(60 min) ▸ else mid ▸ else day-ahead price
intent    = strategy.child_order(forecast, net position, minutes to gate, book, reference)
risk.check(intent)  ── reject ──► journal RiskRejected
        │ ok
gateway.send(intent) → risk.on_exchange_response → sync
```

Staggering products across minutes spreads about 19 rebalances over each minute instead of 96 at once, which keeps the robot well under the 60 orders/minute throttle.

---

## 6. Components

### 6.1 Shared types (`intraday/mod.rs`)

| Type | Meaning | Why |
| --- | --- | --- |
| `Price = i64` | Ticks of 0.01 EUR/MWh | Exact comparisons in matching and limits |
| `Qty = i64` | Lots of 0.1 MW | The exchange's minimum quantity step |
| `Minute = i64` | Minutes since session open | One clock for the scenario, exchange and robot |
| `ProductId = usize` | Quarter-hour index, 0 to 95 | |
| `ClOrdId`, `OrderId`, `TradeId` | Client id, exchange id, trade id | Kept distinct on purpose: they come from different systems |

`notional(price, qty)` = EUR/MWh × MW × 0.25 h gives the cash value of a quarter-hour trade.

### 6.2 Order book (`orderbook.rs`)

**Responsibility:** continuous matching for one product.

**Data structure:**
```text
bids:  BTreeMap<Price, VecDeque<RestingOrder>>   best bid = last key
asks:  BTreeMap<Price, VecDeque<RestingOrder>>   best ask = first key
index: HashMap<OrderId, (Side, Price)>           find any order's level directly
```

**Matching rules:**

- An incoming buy matches asks priced at or below its limit, best price first and FIFO within a level. Sells mirror this.
- Each trade executes at the **resting (maker)** order's price, so an aggressive order gets price improvement.
- GTC remainders rest in the book. IOC remainders are dropped.

**Invariants (covered by tests):** no empty price levels remain in the maps; every resting order is in `index`; a fully filled maker is removed from both.

| Operation | Cost |
| --- | --- |
| Best bid or ask | O(log L), with L price levels |
| Insert | O(log L) |
| Cancel | O(log L) plus a scan of one level |
| Match | O(trades + levels consumed) |

### 6.3 Exchange (`exchange.rs`)

**Responsibility:** hold one book per product and reproduce the exchange behaviours a robot must handle.

The exchange distinguishes *members*, which have a private session, from anonymous participants (the simulated market). Members receive execution reports, have their client order ids checked, and can be disconnected.

| Behaviour | Implementation | What the robot must do |
| --- | --- | --- |
| Gate closure | `close_gate(p)`: product closed, resting orders cancelled with `GateClosure` | Stop trading the product and accept the final position |
| ClOrdId uniqueness | A second submit with the same id returns `DuplicateClOrdId` | Use this to make retries safe |
| Order lookup | `order_by_cl_ord_id` | Recover an order whose acknowledgement was lost |
| Cancel-on-disconnect | `disconnect()`: resting orders pulled, outbox cleared | Assume it has no live orders, then reconcile |
| Drop copy | `executions(who)`: all fills since the session started | Recover fills that were lost in flight |
| Price limits | ±9,999 EUR/MWh → `PriceOutOfLimits` | Last line of defence after pre-trade risk |
| Reports only while connected | `drain()` returns nothing while disconnected | |

### 6.4 Analytics (`analytics.rs`)

- `RollingVwap(window)`: VWAP over `(now − window, now]`. It keeps running sums of price × volume and volume, evicting expired trades from the front of a deque. Each update is amortised O(1). The sums are reset when the window empties, so floating-point drift cannot build up.
- `MovingAverage(n)`: a simple moving average using a ring buffer and a running sum.

The robot keeps one 60-minute VWAP per product and uses it as the **reference price** for the price collar and for passive pricing.

### 6.5 Strategy (`robot/strategy.rs`)

**Responsibility:** decide the next child order for one product. It is a pure function:

```text
child_order(product, forecast_mw, net_sold, minutes_to_gate, book, reference) → Option<OrderIntent>
```

**Target:** the net sold position should equal the latest forecast.

```text
gap = forecast − net_sold          gap > 0 → sell more     gap < 0 → buy back
|gap| < 0.5 MW                     → do nothing (deadband)
```

**Quantity (TWAP):**
```text
slices_left = max(1, minutes_to_gate / 5)
qty = clamp(ceil(|gap| / slices_left), min = 1 MW, max = min(|gap|, 10 MW))
```
The gap is spread over the time left. Far from gate closure each slice is small, and slices grow as the deadline approaches.

**Price (urgency schedule):**

| Phase | Buy | Sell |
| --- | --- | --- |
| More than 60 min to gate (passive) | best bid + 1 tick, never above reference | best ask − 1 tick, never below reference |
| 60 min or less to gate (take) | best ask | best bid |
| Empty book | reference | reference |

The trade-off: early in the session, forecasts are still noisy and spreads are wide, so the robot avoids paying the spread on a position it may have to reverse. Near gate closure, any unhedged gap will cost the imbalance penalty, so crossing the spread is cheaper.

**Example:** the farm sold 50 MW day-ahead for product 18:00, and the forecast drops to 40 MW at 08:00, 9.5 hours before gate closure. The gap is −10 MW and there are 114 slices left, so the robot bids 1 MW (the minimum) one tick above the best bid every 5 minutes. If those bids don't fill, the remaining gap is taken in larger slices during the last hour.

### 6.6 Pre-trade risk (`robot/risk.rs`)

**Responsibility:** decide whether an order may leave the robot. The strategy cannot bypass it: the only path to `Gateway::send` goes through `RiskEngine::check`.

Checks run in this order, and the first failure rejects the order:

| # | Check | Default | Catches |
| --- | --- | --- | --- |
| 1 | Kill switch | — | Anything after a stop |
| 2 | Order size | ≤ 15 MW | Fat-finger quantity, sizing bugs |
| 3 | Position after the order | Net sold in [−5, 110] MW (capacity × 1.1) | Over-selling; turning a producer into a net buyer |
| 4 | Price collar | Within ±40 EUR/MWh of the reference | Fat-finger price, stale or corrupt market data |
| 5 | Throttle | ≤ 60 orders per minute | Runaway loops, exchange rate limits |

**Kill switch triggers:**

- manual (`--kill-at`)
- intraday mark-to-market below −100,000 EUR (checked every 15 minutes, marked at mid)
- 5 consecutive exchange rejects, which usually means the robot and the exchange disagree about state

When the kill switch fires, it records the first reason (later reasons do not overwrite it), cancels every working order and blocks all new ones. It is never cleared automatically: restarting is a human decision.

**Why these limits:** the limits are set from the asset's physical capacity and the size of normal price moves, not from the strategy's needs. A buggy strategy then still produces orders that are bounded and close to the market price.

### 6.7 Gateway (`robot/gateway.rs`)

**Responsibility:** own the order lifecycle and everything that can go wrong on the exchange connection.

- It assigns client order ids itself, in sequence, *before* sending.
- It keeps at most one active order per product (`active: ProductId → ClOrdId`).
- It maps exchange order ids back to client ids so execution reports can be matched.
- It counts what happened (`GatewayStats`): sent, rejected, acknowledgement timeouts, recovered orders, cancels.

The order lifecycle is described in [section 7](#7-order-lifecycle-and-failure-handling).

### 6.8 Positions (`robot/positions.rs`)

For each product:
```text
da_sold, da_price             loaded from the auction result at start
bought, sold                  intraday lots
cash                          intraday cash (sales +, purchases −)
net_sold = da_sold + sold − bought
```

`apply(execution)` is **idempotent**: it keeps a set of trade ids already applied and returns `false` for a duplicate. That makes it safe to apply both the live report and the drop-copy recap of the same fill, which is how reconciliation works.

### 6.9 Journal and replay

See [JOURNAL.md](JOURNAL.md). In short: every decision and every event is an append-only JSON line, and `replay` rebuilds the P&L from the journal alone and checks it against the recorded total.

---

## 7. Order lifecycle and failure handling

### 7.1 State machine

```mermaid
stateDiagram-v2
    [*] --> PendingNew: ClOrdId assigned, OrderSent journaled
    PendingNew --> Live: ack (or recovered by ClOrdId)
    PendingNew --> Rejected: exchange reject
    Live --> Live: partial fill
    Live --> Filled: fully filled
    Live --> Cancelled: cancel confirmed / gate closure / disconnect
    Filled --> [*]
    Cancelled --> [*]
    Rejected --> [*]
```

A cancel is a *request*. The order stays `Live` until the exchange confirms the cancel, because a fill can arrive first, and that fill must still be applied.

### 7.2 Normal path

```mermaid
sequenceDiagram
    participant S as Strategy
    participant R as Risk
    participant G as Gateway
    participant X as Exchange
    participant P as Positions
    S->>R: OrderIntent
    R-->>S: ok
    S->>G: send
    G->>G: ClOrdId = n, journal OrderSent
    G->>X: submit(ClOrdId n)
    X-->>G: OrderId 314
    G->>G: journal OrderAcked
    X-->>G: Fill (trade 23)
    G->>P: apply(trade 23)
    P-->>G: new, journal Fill
```

### 7.3 Lost acknowledgement (idempotent retry)

```mermaid
sequenceDiagram
    participant G as Gateway
    participant X as Exchange
    G->>X: submit(ClOrdId 8)
    Note over X: order 314 placed
    X--xG: ack lost
    G->>G: journal AckTimeout
    G->>X: submit(ClOrdId 8) again
    X-->>G: reject DuplicateClOrdId
    G->>X: order_by_cl_ord_id(8)
    X-->>G: OrderId 314
    G->>G: journal OrderRecovered, then OrderAcked
```

Retrying with a *new* id would leave two live orders, doubling the position. Because the id is reused, the worst outcome of a timeout is one extra round trip. In the default run, 208 acknowledgements are lost, all 208 are recovered, and no order is duplicated.

### 7.4 Disconnect and reconciliation

```mermaid
sequenceDiagram
    participant A as Market agents
    participant X as Exchange
    participant G as Gateway / Robot
    A->>X: hits robot order (fill report queued)
    Note over X,G: session drops
    X->>X: cancel-on-disconnect, outbox cleared
    G->>G: journal Disconnected, stop trading
    Note over X,G: 10 minutes later
    X-->>G: session restored
    G->>X: open_orders()
    X-->>G: [] (all cancelled)
    G->>G: close stale local orders (CancelOnDisconnect)
    G->>X: executions() (drop copy)
    X-->>G: full fill history
    G->>G: apply all, duplicates ignored by trade id
    G->>G: journal Reconciled {orders_closed, fills_recovered}
```

Afterwards, local state matches the exchange again, whatever was lost in flight. The robot then resumes trading at the next rebalance slot.

### 7.5 Fat-finger order

At 11:00 the demo injects a bug that multiplies the next order's price by 10: a passive sell at 70.78 becomes 707.80 EUR/MWh. The price collar rejects it, because it is 40 EUR/MWh or more from the reference. Nothing reaches the exchange, and the reject is journaled and appears in the alerts.

### 7.6 Summary

| Failure | Detected by | Handled by | Visible in |
| --- | --- | --- | --- |
| Lost ack | Simulated timeout | Retry with the same ClOrdId, then look up by id | `ack_timeout`, `order_recovered` |
| Fat-finger price or size | Pre-trade checks | Order dropped before the exchange | `risk_rejected`, alerts |
| Runaway loop | Throttle | Orders over 60/min rejected | `risk_rejected` (Throttle) |
| Session drop | Exchange | Cancel-on-disconnect; reconcile on reconnect | `disconnected`, `reconciled` |
| Fill racing a cancel | `UnknownOrder` on cancel | Fill applied from its report | `fill` after `cancel_sent` |
| Duplicate fill | Trade id seen before | Ignored | Not journaled twice |
| State divergence | 5 rejects in a row | Kill switch | `kill_switch` |
| Losses | Mark-to-market below the limit | Kill switch | `kill_switch` |

---

## 8. P&L and settlement

For each product p (energy = MW × 0.25 h):

```text
day-ahead revenue   = da_sold · da_price · 0.25
intraday cash       = Σ sells (price · qty · 0.25) − Σ buys (price · qty · 0.25)
imbalance           = actual − net_sold            (MW)
imbalance price     = long price   if imbalance ≥ 0   (surplus is sold to the TSO cheap)
                      short price  if imbalance < 0   (shortfall is bought from the TSO dear)
imbalance cash      = imbalance · imbalance price · 0.25

total               = day-ahead revenue + intraday cash + imbalance cash
```

**Benchmark ("no robot"):** the same farm and prices, with `net_sold = da_sold`. The robot's value is `total − benchmark total`. The benchmark ignores the robot's market impact, which slightly flatters the robot.

**Where the robot's value comes from:** each MWh it hedges replaces an imbalance settlement, which carries a ±25 EUR/MWh penalty, with an intraday trade that costs half the spread plus the adverse price move. The robot gains whenever the penalty exceeds that cost.

**Real-time P&L:** intraday mark-to-market = cash + (bought − sold) × mid × 0.25, summed over products. It feeds the loss limit.

---

## 9. Simulation model

### 9.1 Production and forecasts (`scenario.rs`)

```text
capacity factor:  cf(q+1) = cf(q) + 0.04·(0.55 − cf(q)) + 0.025·ε        (mean-reverting)
weather front:    −0.30 / (1 + exp(−(q − 56)/4))                         (wind drops after ~14:00)
actual(q)       = clamp(cf + front, 0.02, 0.95) · capacity

forecast(p, u)  = clamp(actual(p) + σ(h) · z(p, u), 0, capacity)
σ(h)            = 1.5 + 2.2 · √h  MW          h = hours from publication u to delivery
z(p, u)         = 0.85 · z(p, u−1) + √(1−0.85²) · (0.8 · common(u) + 0.6 · ε(p, u))
```

- The error is about 15 MW at the day-ahead horizon (h ≈ 37 h) and about 3 MW close to delivery.
- Autocorrelation across updates means revisions persist: a forecast that goes down tends to stay down.
- The common factor makes all products move together, as a weather front does. Hedging volume therefore comes in bursts.

### 9.2 Prices

```text
day-ahead price(p) = winter shape(peaks ~08:30 and ~18:30, night trough)
                     − 0.2 · (DA forecast − 50)  + noise
fair value(t, p)   = DA price − 0.4 · (forecast(t) − DA forecast) + random walk(σ = 0.12/√min)
imbalance ref(p)   = fair value(gate) − 0.4 · (actual − forecast at gate)
long / short price = ref ∓ 25
```

The −0.4 EUR/MWh per MW term stands in for the rest of the market's wind fleet seeing the same weather. When the robot needs to buy back, everyone else does too, so prices rise. Hedging always pays this adverse move.

### 9.3 Market participants (`agents.rs`)

The urgency factor u = exp(−minutes_to_gate / 240) goes from 0 far from gate closure to 1 at gate closure.

| Agent | Behaviour |
| --- | --- |
| Market maker 1 | 3 levels each side, 1 EUR apart. Half-spread 2.5 → 0.4 EUR and size 1 → 4 MW as u grows. Requotes every 3 min. |
| Market maker 2 | Same structure: half-spread 4.0 → 1.0 EUR, size 2 → 8 MW. Requotes every 5 min. |
| Noise trader | Per product per minute, with probability 0.02 + 0.25·u, an IOC buy or sell of 0.5 to 4 MW at fair value ± 15 EUR |

Market makers requote around the fair value. When the fair value moves, their new quotes can cross the robot's resting passive orders. This is **adverse selection**: the robot's passive orders get filled exactly when the price has moved against them. It is the realistic cost of resting in the book.

---

## 10. Determinism and performance

- **Separate random streams:** the scenario uses `seed`, the agents `seed + 1` and the gateway's lost-ack draws `seed + 2`. Changing the robot's behaviour therefore never changes the weather or the market agents' random draws. Two runs with the same configuration produce identical reports, and a test checks this.
- **Single-threaded,** with no wall-clock time and no hash-order dependence in the outputs.
- **Size of a default run** (Apple Silicon, release build): about 1.5 s end to end, about 2,000 minutes × 96 products, about 20,000 robot orders, about 14,000 market trades, and a journal of about 82,000 events (8.5 MB).

---

## 11. Testing strategy

| Level | Examples | What it protects |
| --- | --- | --- |
| Unit: matching | Price priority, FIFO, partial fills, IOC, cancel | Correctness of the book |
| Unit: exchange | Duplicate ClOrdId, cancel-on-disconnect losing messages, gate closure, price limits | The behaviours the robot depends on |
| Unit: strategy | Buys back when the forecast drops, crosses near gate closure, deadband | Decision logic, as a pure function |
| Unit: risk | Every check, throttle window, kill switch keeps its first reason, consecutive rejects | Each safety rule on its own |
| Unit: positions | Duplicate fills ignored, mark-to-market | Idempotency |
| Scenario | Forecasts converge to actual production; timeline | Model sanity |
| Session | Robot reduces imbalance and beats doing nothing; failures fire and are handled; kill switch stops all orders; determinism | End-to-end behaviour |
| Audit | Journal round trip: replay P&L = recorded P&L | Completeness of the audit trail |

Run them with `cargo test`. All 41 tests take under a second in release mode.

---

## 12. Extending the system

**A new strategy.** Write a function with the same inputs as `WindHedge::child_order` that returns an `OrderIntent`, and call it from `Robot::rebalance`. Risk, gateway, journal and replay work unchanged. Candidates: a participation-rate (POV) execution that sizes from recent tape volume, or a battery that trades spreads between products.

**A new risk check.** Add a variant to `RiskCheck` and a condition in `RiskEngine::evaluate`, plus a unit test. Rejects with the new reason appear in the journal and the alerts automatically.

**A new failure.** Add a field to `FailureConfig` and trigger it in the session loop. Examples: a stale market data feed (freeze the tape and check the robot notices), or the exchange rejecting all orders (check that the consecutive-rejects kill switch fires).

**A real exchange.** Implement the same operations the gateway uses (`submit`, `cancel`, `order_by_cl_ord_id`, `open_orders`, `executions`, `drain`) over the exchange API. Making them a trait is the first refactoring step; strategy, risk and positions don't change.

---

## 13. Design choices

| Choice | Alternative | Why |
| --- | --- | --- |
| Deterministic minute-tick loop | Async, event-driven | Reproducible runs and exact tests. In production, the pure core stays the same and only the gateway becomes asynchronous. |
| Integers on the order path | f64 everywhere | Exact matching, limits and equality checks. f64 is used only for analytics and P&L. |
| Risk as a separate, mandatory component | Checks inside the strategy | A strategy bug cannot disable the checks. Risk limits are owned by different people than the strategy. |
| One working order per product, cancel/replace | Several orders, amend in place | Small state that is easy to reason about. Costs about 18,000 cancels per session. |
| Client-assigned order ids | Exchange-assigned only | The only way to make retries safe. |
| Fills deduplicated by trade id | Trust every report exactly once | Allows replaying the drop copy without double counting. |
| Append-only journal plus independent replay | Logs only | Logs explain; a replayable journal *proves*. |

---

## 14. Path to production

| Here | In production |
| --- | --- |
| In-process `Exchange` | Exchange API (EPEX/Nord Pool via M7, or a vendor gateway such as Trayport), with heartbeats, sequence numbers and gap fill |
| Minute ticks | Event-driven order book deltas at sub-second latency; the strategy reacts to book changes as well as a timer |
| Forecasts from `Scenario` | Forecast service (wind/solar models, consumption, plant availability) on a message bus such as Kafka |
| One process | Separate services for market data, strategy, risk and order gateway, plus a position service as the source of truth |
| JSONL journal | Durable event log (Kafka plus a time-series database); REMIT transaction reporting fed from it |
| Printed alerts | Metrics (Prometheus), trader dashboards, on-call alerting, a kill switch button in the trading UI |
| One wind farm | Portfolio netting across assets (wind, solar, batteries, CCGT) before going to the market |
| TWAP | Liquidity-aware execution: participation rate, order book imbalance, cross-border routing |
| Hard-coded limits | Limits managed by the risk team, versioned and audited, changeable without a deployment |
| Unit and scenario tests | The same tests, plus record-and-replay of real market days, paper trading, then gradual rollout behind tight limits |

---

## 15. Known simplifications

- Market makers do not manage inventory, and there is no self-trade prevention.
- No latency or queue position: actions are instantaneous and the robot sees its fills at once.
- No block products, no cross-border capacity, no intraday auctions (IDA).
- The imbalance price is a simple dual-price model, not a real TSO's formula.
- The day-ahead position is given; the day-ahead bid itself is not optimised.
- The "no robot" benchmark ignores the robot's market impact.

---

## 16. Browser trading screen

The `gui/` crate compiles the whole system to WebAssembly and puts an [egui](https://github.com/emilk/egui) trading screen on top of it.

### Steppable session

`session::Session` exposes the simulation loop one minute at a time:

```text
Session::new(cfg)          build scenario, exchange, agents, robot, journal
session.step() -> bool     simulate one minute (settles after the last gate closure)
session.now()              current simulated minute
session.kill(reason)       operator actions, applied at the current minute
session.inject_fat_finger()
session.set_connected(bool)
session.report()           final report once settled
```

`session::run()` is a thin wrapper that steps to the end, so the CLI, the tests and the GUI all exercise the same code path. Operator actions go through the same robot methods as scheduled failures, so they are journaled and handled identically.

### GUI architecture

```text
requestAnimationFrame ──► TradingApp::ui()
                            │
                            ├─ advance(dt): speed × dt minutes → session.step() → History::record()
                            │                                     (series per product, MtM, fills, log)
                            └─ draw panels from Session (live state) + History (time series)
```

- **Immediate mode:** each frame redraws everything from the current state, so there is no UI state to keep in sync with the model.
- **History** is the only extra state. It samples mid price, forecast and position for every open product each minute, plus intraday mark-to-market, and tails the journal for fills, alerts and the event feed. Its memory is bounded: about 96 × 1,935 points per series, and at most 500 log lines.
- **Information discipline still holds:** charts show only what the robot knows. Actual production is hidden until you tick "Reveal actual production" or the session is settled.
- **Determinism:** randomness comes only from seeded generators, without OS entropy (`rand` is built without `getrandom`). The browser therefore reproduces the CLI's numbers exactly for the same seed.

### Build

`wasm-pack build --target web` produces `gui/web/pkg/` (about 4 MB of wasm plus JS glue). `index.html` loads it and calls `WebHandle::start(canvas, location.search)`. The query string can fast-forward to a time and open a view (`?at=16:20&tab=product&product=72`).

