# electricity

A short-term power trading toolkit in Rust, with two parts:

- **Intraday robot.** A simulated continuous intraday market (SIDC/XBID-style, 15-minute products) and an asset-backed trading robot that hedges a wind farm's forecast errors. Around the robot sit the production concerns a trading desk depends on: pre-trade risk checks, a kill switch, an idempotent execution gateway, cancel-on-disconnect recovery, real-time P&L, imbalance settlement and an audit journal that can be replayed.
- **Day-ahead backtester.** Battery arbitrage on day-ahead auction prices, with three strategies and a dynamic-programming benchmark.

There are no external services: everything runs in-process, is deterministic for a given seed, and a full session takes about one second.

```sh
cargo run --release -- intraday run                  # one session, with injected failures
cargo run --release -- intraday replay out/journal.jsonl
cargo run --release -- day-ahead backtest
cargo test
```

## Documentation

| Document | Read it for |
| --- | --- |
| [docs/MARKET_PRIMER.md](docs/MARKET_PRIMER.md) | The market concepts behind the code: day-ahead, intraday, gate closure, imbalance, order books, execution. Includes a worked example. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | How the robot is built: timeline, module map, event loop, each component, order lifecycle and failure handling (sequence diagrams), P&L formulas, simulation model, testing, path to production |
| [docs/JOURNAL.md](docs/JOURNAL.md) | The audit journal: every event type, examples, invariants, replay and `jq` recipes |
| [docs/DEMO.md](docs/DEMO.md) | A 10-minute guided walkthrough, with answers to the questions likely to come up |

## Browser trading screen (WebAssembly)

The same simulation also runs in the browser, compiled to WebAssembly with [egui](https://github.com/emilk/egui). It works like a live trading screen: the session plays minute by minute, and you act as the operator.

```sh
./gui/build.sh serve        # needs wasm-pack; then open http://localhost:8080
```

| Area | Shows |
| --- | --- |
| Top bar | Session clock, play/pause (Space), +1 min / +1 h, fast-forward, speed, and operator actions: **kill switch**, **fat finger**, **disconnect/reconnect** |
| Left panel | Live P&L (day-ahead, intraday cash, mark-to-market), execution and safety counters, product picker, scenario settings (seed, capacity, penalty, lost-ack rate, scheduled failures) |
| Portfolio tab | Day-ahead sold, latest forecast and current position for all 96 quarter-hours, the gate-closure frontier, intraday P&L over time |
| Product tab | Live order book ladder with the robot's working order, position facts, mid price with the robot's fills, forecast vs position up to gate closure |
| Settlement tab | After the last gate closure: imbalance with and without the robot per hour, final P&L |
| Bottom panel | Event feed filtered by type (ops, orders, fills, market) and alerts |

URL parameters open a given state directly, which is useful in a demo: `?at=17:25&tab=product&product=72&paused` or `?at=end`.

Nothing is computed on a server. The scenario, exchange, market agents and robot all run inside the page, and given the same seed they produce exactly the same numbers as the CLI.

## The intraday problem

A 100 MW wind farm sold its **day-ahead forecast** in the auction the day before delivery. Then the weather forecast changes every hour. If the farm does nothing, the gap between what it sold and what it actually produces is settled at the **imbalance price**, which is penalising: it buys missing energy above market and sells surplus below it.

The robot keeps the sold position equal to the latest forecast by trading each quarter-hour product on the continuous intraday market, up to **gate closure** (30 minutes before delivery):

```text
target (MW)    = latest production forecast
position (MW)  = day-ahead sold + intraday sold - intraday bought
order          = (target - position), spread over the time left (TWAP),
                 passive far from gate closure, crossing the spread in the last hour
```

The simulation includes the main features of the real market. Liquidity concentrates near gate closure. Forecast errors shrink as delivery approaches and are correlated across products. Prices move against the hedger, because the whole market's wind fleet sees the same weather.

## Sample output

```text
$ cargo run --release -- intraday run

P&L (EUR)                    robot    no robot
  day-ahead sales             69541       69541
  intraday trading            14414           0
  imbalance settlement         4162       14133
  total                       88117       83674   (+4443 EUR from the robot)

Imbalance: 94.8 MWh with the robot vs 265.1 MWh without (64% less)
Execution: 20607 orders, 2404 fills (189.2 MWh bought, 357.7 MWh sold) | 13914 market trades
Safety:    208 lost acks (208 recovered by ClOrdId, 0 duplicates) | 1 pre-trade rejects | 0 exchange rejects | kill switch: not triggered

Alerts
  2026-12-01 11:00  pre-trade reject PriceCollar: Sell 1 MW @ 707.80 on 12:30
  2026-12-01 16:00  exchange session lost; orders cancelled by exchange
  2026-12-01 16:10  exchange session restored
  2026-12-01 16:10  reconciled: 20 orders closed, 0 lost fills recovered from drop copy
```

The full output also has an hourly table comparing what was sold day-ahead, the forecast at gate closure, actual production, intraday volume, and the remaining imbalance with and without the robot.

```text
$ cargo run --release -- intraday replay out/journal.jsonl
...
recomputed P&L      88117.13 EUR
recorded P&L        88117.13 EUR
replay OK: journal fully explains the P&L
```

## Failure injection

By default a run injects failures, so each safety mechanism can be seen working:

| Failure | Flag (default) | Expected behaviour |
| --- | --- | --- |
| Lost order acknowledgement | `--lost-ack-prob 0.01` | Retry with the same client order id; the exchange rejects the duplicate, and the gateway recovers the order by id. No order is ever placed twice. |
| Bug producing a 10x price | `--fat-finger-at 11:00` | The pre-trade price collar rejects it. Nothing reaches the exchange. |
| Exchange session drop | `--disconnect 16:00-16:10` | The exchange cancels all resting orders (cancel-on-disconnect) and in-flight reports are lost. On reconnect, the robot closes stale orders locally and replays the execution recap (drop copy) to recover missed fills. |
| Manual kill switch | `--kill-at HH:MM` | All working orders are cancelled and no further orders are sent. The remaining exposure goes to imbalance. |

`--clean` disables all of them. Times are on the delivery day.

Comparing runs gives a concrete figure for the cost of stopping the robot. With `--kill-at 06:00`, the robot's gain drops from about 4,400 EUR to about 1,400 EUR, and the imbalance reduction drops from 64% to 18%.

## Day-ahead battery backtester

```sh
cargo run --release -- day-ahead backtest                      # 1 year synthetic, hourly
cargo run --release -- day-ahead backtest --step-minutes 15 --capacity 4
cargo run --release -- day-ahead backtest --data prices.csv --export out/
cargo run --release -- day-ahead generate --days 730 -o prices.csv
```

| Strategy | Information used | Idea |
| --- | --- | --- |
| `threshold` | Past prices only | Charge below the rolling 7-day 25th percentile, discharge above the 75th |
| `daily-spread` | The day's auction results | Charge in the k cheapest periods, discharge in the k most expensive |
| `da-optimal` | The day's auction results | Dynamic programming over state of charge: the best schedule per day (benchmark) |

Strategies only see prices up to the end of the current delivery day, as with the real auction, so there is no look-ahead bias. Real data: any CSV with `timestamp,price` columns (EUR/MWh), e.g. ENTSO-E Transparency exports.

## Layout

```text
src/
  main.rs                 CLI
  intraday/
    orderbook.rs          limit order book, price-time priority, GTC/IOC
    exchange.rs           books per product, gate closure, ClOrdId dedup,
                          cancel-on-disconnect, execution recap
    analytics.rs          streaming VWAP and moving average
    scenario.rs           wind production, forecast revisions, prices
    agents.rs             market makers and noise traders
    robot/
      strategy.rs         wind hedge: target position + execution schedule
      risk.rs             pre-trade checks, throttle, kill switch
      gateway.rs          order lifecycle, idempotent retries, reconciliation
      positions.rs        positions and cash, fills deduplicated by trade id
      mod.rs              robot event loop
    session.rs            simulation loop, settlement, report
    journal.rs            JSONL audit events
    replay.rs             rebuild P&L from the journal
  dayahead/
    battery.rs, optimizer.rs, engine.rs, data.rs, strategy/
gui/                      browser trading screen (separate crate, wasm32)
  src/app.rs              egui UI: panels, order book ladder, charts, operator actions
  src/history.rs          time series and event feed recorded from the live session
  web/index.html          page that loads the wasm bundle
  build.sh                wasm-pack build (+ optional local server)
docs/
  MARKET_PRIMER.md, ARCHITECTURE.md, JOURNAL.md, DEMO.md
```

## Conventions

- Prices are integer ticks of 0.01 EUR/MWh and quantities are integer lots of 0.1 MW, as on the exchange. Floating point is only used for analytics and P&L.
- One product is one quarter-hour of the delivery day. Energy = MW × 0.25 h.
- Sign convention: "net sold" is what the farm has committed to deliver. Imbalance = actual − net sold: a positive imbalance means the farm is long and sells at the long price; a negative one means it is short and pays the short price.
