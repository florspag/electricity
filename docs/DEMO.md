# Demo walkthrough

A guided tour of the project in about 10 minutes, in an order that tells a story: the problem, the robot, what goes wrong, how it is handled, and how it is proved afterwards.

Build once before starting:

```sh
cargo build --release
```

## 0. Option: do the demo in the browser

`./gui/build.sh serve`, then open <http://localhost:8080>. The browser screen tells the same story visually, and the CLI steps below still apply for the journal and replay:

1. Let it play at 20–60 min/s on the **Portfolio** tab: the orange position converges to the blue forecast product by product, as the red gate frontier moves right.
2. Open **Product 18:00**: the order book ladder shows the robot's resting order in yellow. The hedge chart shows the slow passive phase, then the catch-up in the last hour.
3. At any time, press **Fat finger**: the next order is caught by the price collar and appears in Alerts. Press **Disconnect**, wait, then **Reconnect**: reconciliation appears in Alerts.
4. Press **KILL SWITCH**: status turns red and the order flow stops. **Restart**, then **⏭ To end** opens the Settlement tab.

Deep links for a quick start: `?at=17:25&tab=product&product=72&paused`, `?at=end`.

## 1. The problem (1 min)

> A 100 MW wind farm sold its forecast in yesterday's day-ahead auction. Today the weather forecast changes every hour. Whatever gap is left at delivery is settled at the imbalance price, which is penalising. The robot's job is to close that gap on the continuous intraday market, product by product, before each gate closure.

To make the point visually, open [MARKET_PRIMER.md §3](MARKET_PRIMER.md#3-imbalance-the-cost-the-robot-avoids) and go through the worked example.

## 2. Run a clean session (2 min)

```sh
cargo run --release -- intraday run --clean
```

Things to point out:

- **The hourly table.** Compare the `imbalance` column (with the robot) to `no robot`. A weather front cuts production in the afternoon, but the day-ahead forecast had overestimated the drop. As later forecasts corrected it upwards, the robot sold the extra production intraday: up to 17 MWh per hour around midday and late afternoon (negative `ID net buy`).
- **The P&L block:**

  ```text
    day-ahead sales             69541       69541
    intraday trading            14414           0
    imbalance settlement         4162       14133
    total                       88115       83674   (+4442 EUR from the robot)
  ```

  The intraday line is the hedging itself. The gain shows up as a smaller imbalance bill: it drops by 64%.
- **Hedging is not free.** When the forecast drops, prices rise, because the whole market's wind fleet sees the same weather. The robot still wins because the imbalance penalty costs more than the spread plus the price move.

## 3. Run with failures (3 min)

```sh
cargo run --release -- intraday run
```

The default run injects failures. Look at the `Safety` line and the `Alerts`:

```text
Safety:    208 lost acks (208 recovered by ClOrdId, 0 duplicates) | 1 pre-trade rejects | ...
Alerts
  2026-12-01 11:00  pre-trade reject PriceCollar: Sell 1 MW @ 707.80 on 12:30
  2026-12-01 16:00  exchange session lost; orders cancelled by exchange
  2026-12-01 16:10  exchange session restored
  2026-12-01 16:10  reconciled: 20 orders closed, 0 lost fills recovered from drop copy
```

Explain each one:

| Alert | Story |
| --- | --- |
| 208 lost acks, 0 duplicates | The order reached the exchange but the confirmation didn't come back. Retrying with a *new* id would double the position. The gateway retries with the *same* id, the exchange says "duplicate", and the gateway looks the order up. → [ARCHITECTURE §7.3](ARCHITECTURE.md#73-lost-acknowledgement-idempotent-retry) |
| PriceCollar at 707.80 | An injected bug multiplied a price by 10. The pre-trade collar (±40 EUR around the recent VWAP) stopped it before it reached the exchange. |
| Session lost / restored | The exchange cancelled all the robot's orders (cancel-on-disconnect). On reconnect, the robot closed 20 stale orders locally and replayed the drop copy to pick up any fills it missed. → [ARCHITECTURE §7.4](ARCHITECTURE.md#74-disconnect-and-reconciliation) |

The P&L is almost identical to the clean run (88,117 vs 88,115 EUR). The failures were absorbed.

## 4. Pull the kill switch (1 min)

```sh
cargo run --release -- intraday run --kill-at 06:00
```

The kill switch fires at 06:00. All working orders are pulled and nothing is sent afterwards, which a test also checks. The robot's gain falls from about 4,400 to about 1,400 EUR, and the imbalance reduction from 64% to 18%. That is a concrete figure for what stopping the robot costs, and a reason why a kill switch should be a deliberate decision with monitoring around it.

## 5. Prove it with the journal (2 min)

```sh
cargo run --release -- intraday replay out/journal.jsonl
jq -c 'select(.cl_ord_id == 8)' out/journal.jsonl
jq -c 'select(.event == "risk_rejected")' out/journal.jsonl
```

- Replay rebuilds the P&L from the journal alone, without using any robot code, and gets the same number to the cent.
- One order's full story: sent, ack timeout, recovered, cancelled. This is the traceability REMIT expects: every order can be explained after the fact.
- See [JOURNAL.md](JOURNAL.md) for the format and more queries.

## 6. Show the code (as time allows)

Suggested order, from simplest to most interesting:

1. [`orderbook.rs`](../src/intraday/orderbook.rs): `submit` is the whole matching engine in about 50 lines. Tests at the bottom.
2. [`robot/strategy.rs`](../src/intraday/robot/strategy.rs): the strategy is a pure function, so it is trivial to unit-test.
3. [`robot/risk.rs`](../src/intraday/robot/risk.rs): ordered checks. The strategy cannot bypass them.
4. [`robot/gateway.rs`](../src/intraday/robot/gateway.rs): `send` with the lost-ack retry, and `reconcile`.
5. [`robot/mod.rs`](../src/intraday/robot/mod.rs): `on_tick` and `rebalance` wire everything together.

Then run `cargo test` to show 41 tests passing in under a second.

## 7. Day-ahead backtester (optional, 1 min)

```sh
cargo run --release -- day-ahead backtest
```

The table compares three battery strategies against a dynamic-programming optimum. Simple rules capture 50–70% of the optimum. Strategies can only see the current day's auction prices, so there is no look-ahead bias.

---

## Questions to expect

**Why is the remaining imbalance not zero?**
Gate closure is 30 minutes before delivery, and the forecast is still about 3 MW wrong at that point. Gaps below the 0.5 MW deadband are also left on purpose, to avoid churn. The rest is the irreducible forecast error. The hourly table shows it as the gap between `forecast @gate` and `actual`.

**Why passive first, then aggressive?**
Early forecasts are noisy and spreads are wide, so paying the spread for a position that may reverse is wasteful. Near gate closure, any unhedged MW will cost the 25 EUR penalty, so crossing a 1 EUR spread is cheap in comparison.

**What is the cost of resting passively?**
Adverse selection. Market makers requote around the new fair value, and their new quotes hit the robot's resting orders exactly when the price has moved. The model reproduces this on purpose.

**How would you connect this to a real exchange?**
Only the gateway talks to the exchange. I'd turn the operations it uses (`submit`, `cancel`, `order_by_cl_ord_id`, `open_orders`, `executions`, `drain`) into a trait, implement it over the exchange API with heartbeats and sequence numbers, and leave strategy, risk and positions unchanged. → [ARCHITECTURE §14](ARCHITECTURE.md#14-path-to-production)

**How do you test a trading algorithm before production?**
In layers: pure unit tests for strategy and risk; scenario tests with injected failures; deterministic replays with fixed seeds; then record-and-replay of real market days, paper trading, and finally a gradual rollout behind tight limits.

**Why Rust?**
Predictable latency (no garbage collector), and the type system guards against whole classes of bugs, such as data races and use-after-free. The same design (pure core, I/O at the edges, integer prices) would work just as well in C# or Java.

**What does the 15-minute switch change?**
Four times as many products (96 per day here), more volatility per product, thinner books, and much more order flow. Automation stops being optional. The code is built on quarter-hour products from the start.

**What would you add next?**
Portfolio netting across several assets before going to the market, a battery as a second asset trading spreads between products, liquidity-aware execution (POV), a stale-market-data check in risk, and metrics with a live dashboard.
