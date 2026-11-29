# Audit journal reference

Every intraday run writes an append-only journal (`out/journal.jsonl` by default). It records what the robot saw, what it decided, what the exchange answered and how each product was settled. Two properties are intended:

- **Explainability.** For every order, the journal shows the forecast that motivated it, the risk decision, the exchange response and every fill. This is the kind of traceability REMIT requires.
- **Completeness.** Positions and P&L can be rebuilt from the journal alone. `intraday replay` checks this on every file.

## Format

The file is JSON Lines: one object per line, in the order the events happened. Every record has:

| Field | Type | Meaning |
| --- | --- | --- |
| `t` | integer | Simulation minute since the session opened (D-1 15:00) |
| `ts` | string | Wall-clock time `YYYY-MM-DD HH:MM` |
| `event` | string | Event type (see below) |
| (other fields) | | Specific to the event type |

Units: prices are in EUR/MWh, quantities in MW (one quarter-hour product), cash in EUR. `product` is the quarter-hour index 0 to 95 (product 50 = 12:30–12:45).

## Event types

### Session

| Event | Fields | When |
| --- | --- | --- |
| `session_start` | `delivery_day`, `products`, `capacity_mw`, `seed` | First line |
| `day_ahead_position` | `product`, `sold_mw`, `price` | At start, once per product: the auction result |
| `forecast_update` | `products_revised`, `total_mwh` | When a new forecast is picked up (hourly) |
| `gate_closure` | `product`, `net_sold_mw`, `forecast_mw` | When a product stops trading: the final position against the last forecast |
| `settlement` | `product`, `actual_mw`, `net_sold_mw`, `imbalance_mw`, `long_price`, `short_price`, `cash` | After the last gate closure, once per product |
| `session_end` | `da_revenue`, `intraday_cash`, `imbalance_cash`, `total_pnl` | Last line |

### Orders

| Event | Fields | When |
| --- | --- | --- |
| `order_sent` | `cl_ord_id`, `product`, `side`, `price`, `qty_mw`, `reason` | Before the order is sent. `reason` is `passive` or `take`. |
| `order_acked` | `cl_ord_id`, `order_id` | Exchange accepted the order |
| `ack_timeout` | `cl_ord_id` | The acknowledgement was lost; a retry with the same id follows |
| `order_recovered` | `cl_ord_id`, `order_id` | The retry was rejected as a duplicate and the order was found by id |
| `order_rejected` | `cl_ord_id`, `reason` | Exchange rejected the order (`ProductClosed`, `PriceOutOfLimits`, ...) |
| `risk_rejected` | `product`, `side`, `price`, `qty_mw`, `check` | Pre-trade checks blocked it, so it never reached the exchange. `check` is `KillSwitch`, `OrderSize`, `PositionLimit`, `PriceCollar` or `Throttle`. |
| `cancel_sent` | `cl_ord_id` | A cancel was requested |
| `order_cancelled` | `cl_ord_id`, `reason` | Cancel confirmed. `reason` is `Requested`, `GateClosure`, `CancelOnDisconnect` or `ImmediateOrCancel`. |
| `fill` | `trade_id`, `cl_ord_id`, `product`, `side`, `price`, `qty_mw`, `recovered` | A new execution was applied to positions. `recovered: true` means it came from the drop copy after a reconnect. |

### Operations

| Event | Fields | When |
| --- | --- | --- |
| `disconnected` | — | Exchange session lost |
| `reconnected` | — | Session restored, followed by reconciliation |
| `reconciled` | `orders_closed`, `fills_recovered` | Result of the reconciliation |
| `kill_switch` | `reason` | Trading stopped; all working orders are being cancelled |

## Examples

These lines are taken from a default run.

```json
{"t":0,"ts":"2026-11-30 15:00","event":"session_start","delivery_day":"2026-12-01","products":96,"capacity_mw":100.0,"seed":7}
{"t":0,"ts":"2026-11-30 15:00","event":"day_ahead_position","product":0,"sold_mw":42.2,"price":70.03}
{"t":0,"ts":"2026-11-30 15:00","event":"forecast_update","products_revised":94,"total_mwh":613.8998399791811}
{"t":0,"ts":"2026-11-30 15:00","event":"order_sent","cl_ord_id":1,"product":0,"side":"buy","price":70.03,"qty_mw":1.0,"reason":"passive"}
{"t":0,"ts":"2026-11-30 15:00","event":"ack_timeout","cl_ord_id":8}
{"t":0,"ts":"2026-11-30 15:00","event":"order_recovered","cl_ord_id":8,"order_id":314}
{"t":5,"ts":"2026-11-30 15:05","event":"order_cancelled","cl_ord_id":1,"reason":"Requested"}
{"t":5,"ts":"2026-11-30 15:05","event":"fill","trade_id":23,"cl_ord_id":47,"product":43,"side":"buy","price":84.77,"qty_mw":1.0,"recovered":false}
{"t":510,"ts":"2026-11-30 23:30","event":"gate_closure","product":0,"net_sold_mw":52.0,"forecast_mw":52.0947473387584}
{"t":1200,"ts":"2026-12-01 11:00","event":"risk_rejected","product":50,"side":"sell","price":707.8,"qty_mw":1.0,"check":"PriceCollar"}
{"t":1500,"ts":"2026-12-01 16:00","event":"disconnected"}
{"t":1510,"ts":"2026-12-01 16:10","event":"reconciled","orders_closed":20,"fills_recovered":0}
{"t":1935,"ts":"2026-12-01 23:15","event":"settlement","product":0,"actual_mw":52.68,"net_sold_mw":52.0,"imbalance_mw":0.68,"long_price":43.02,"short_price":93.02,"cash":7.31}
{"t":1935,"ts":"2026-12-01 23:15","event":"session_end","da_revenue":69540.66,"intraday_cash":14414.27,"imbalance_cash":4162.20,"total_pnl":88117.13}
```

The `settlement` and `session_end` values are rounded here for readability; the file contains full precision.

Reading product 0 across these lines: the farm sold 42.2 MW day-ahead. The forecast rose, so the robot sold about 10 MW more intraday, and at gate closure it was at 52.0 MW for a forecast of 52.1 MW. Actual production was 52.7 MW, so the farm was 0.7 MW long and sold the surplus at the long price, 43.02 EUR/MWh.

## Invariants

These properties always hold. `replay` checks the ones marked ✓.

1. Every `order_acked`, `order_rejected` and `cancel_sent` refers to an earlier `order_sent` with the same `cl_ord_id`.
2. Every `order_recovered` is preceded by an `ack_timeout` for the same `cl_ord_id`, and the order appears only once on the exchange.
3. Each `trade_id` appears in at most one `fill` line. ✓ (`duplicate_fills` must be 0)
4. No `order_sent` appears after a `kill_switch`. (Session test `kill_switch_stops_trading`)
5. No `order_sent` for a product appears after its `gate_closure`.
6. For every product: net sold = `day_ahead_position.sold_mw` + Σ sell fills − Σ buy fills, and it equals `settlement.net_sold_mw`. ✓
7. `settlement.cash` = (actual − net sold) × (long or short price) × 0.25. ✓
8. `session_end.total_pnl` = Σ day-ahead revenue + Σ fill cash + Σ settlement cash. ✓

## Replay

```text
$ cargo run --release -- intraday replay out/journal.jsonl
81625 events
  ack_timeout              208
  cancel_sent            18622
  ...
fills applied 2404 (duplicates ignored: 0)
recomputed P&L      88117.13 EUR
recorded P&L        88117.13 EUR
settlement mismatches: 0

replay OK: journal fully explains the P&L
```

Replay deliberately uses no robot code. It reads only the journal format (`journal::Record`), so a bug in the robot's P&L cannot be hidden by the same bug in the check. The command exits with an error if the totals differ.

## Querying with jq

```sh
J=out/journal.jsonl

# Everything that went wrong
jq -c 'select(.event | IN("risk_rejected","order_rejected","ack_timeout","disconnected","reconciled","kill_switch"))' $J

# Full story of one order
jq -c 'select(.cl_ord_id == 8)' $J

# All activity on product 72 (18:00-18:15)
jq -c 'select(.product == 72)' $J

# Intraday volume per side
jq -s 'map(select(.event=="fill")) | group_by(.side) | map({side: .[0].side, mw: (map(.qty_mw) | add)})' $J

# Worst five imbalance settlements
jq -s 'map(select(.event=="settlement")) | sort_by(.cash) | .[:5] | map({product, imbalance_mw, cash})' $J

# Final position against forecast at each gate closure, as CSV
jq -r 'select(.event=="gate_closure") | [.ts, .product, .net_sold_mw, .forecast_mw] | @csv' $J
```

## In production

A file is enough for a simulation. In production, the same events would go to a durable, ordered log such as a Kafka topic partitioned by portfolio, with a retention period that matches regulatory requirements. The REMIT transaction reports, the trader dashboards and the end-of-day P&L reconciliation would all read from that log, so they cannot disagree with each other.
