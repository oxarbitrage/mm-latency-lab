# Event format, version 2

A venue-neutral file of market-data events for one market, for deterministic replay. Read and written
by the [`event-log`](../crates/event-log) crate.

Version 2 adds order-level (L3) records (`osnap`, `add`, `mod`, `del`), `reset`, and the maker and taker order
ids on trades. Readers accept versions 1 and 2; a version 1 file is a valid version 2 file with `"v":1`.

## File

- JSON Lines, UTF-8. Blank lines are skipped. `event_log::open` decompresses names ending in `.gz`.
- **One market per file.** Line 1 is the header; every other line is one record.
- Records are in **non-decreasing local receive time** (`t`). The reader rejects a file that goes
  backwards. A converter whose source interleaves several connections must sort first.
- **All prices and quantities are integers**, in ticks and lots as the header defines, so book levels are
  exact map keys and a replay gives the same result every time.

## Header

```json
{"v":2,"venue":"example","symbol":"BTC-USD","tick":"0.01","lot":"0.00001"}
```

| Field | Meaning |
|---|---|
| `v` | Format version (1 or 2) |
| `venue`, `symbol` | The market, in the venue's own spelling |
| `tick` | Price of one tick, a decimal string. Record price = round(price / tick) |
| `lot` | Size of one lot, a decimal string. Record quantity = round(qty / lot) |

## Records

Every record has:

| Field | Meaning |
|---|---|
| `t` | Local receive time, ns since the Unix epoch. **The replay clock.** |
| `et` | The venue's own timestamp, ns since the Unix epoch. Optional. |
| `k` | Kind: `snap`, `delta`, `trade` (level books); `osnap`, `add`, `mod`, `del` (order-level books); `reset` |

`t − et` is the measured feed delay. Keeping both clocks lets a replay use the recorded delay, or replace
it with a chosen one for the latency sweep.

### `snap`: a book image

```json
{"t":1000,"et":990,"k":"snap","seq":10,"b":[[9999,500],[9998,700]],"a":[[10001,300]]}
```

| Field | Meaning |
|---|---|
| `seq` | The venue's sequence number for the image. Optional: polled snapshots often have none |
| `depth` | Optional. `n` means only the top `n` levels per side are known (a top-of-book quote is `depth: 1`). Absent means the full book |
| `b`, `a` | `[price, qty]` levels; bids and asks, in any order |

A snapshot replaces the book completely and makes the feed **synced**.

### `delta`: level changes

```json
{"t":2000,"k":"delta","s0":11,"s1":11,"c":[["b",10000,200],["a",10001,0]]}
```

| Field | Meaning |
|---|---|
| `s0`, `s1` | The range of venue sequence numbers the delta covers (`s0 ≤ s1`). A venue with one number per update uses `s0 = s1` |
| `c` | `[side, price, qty]` changes, applied in order. `side` is `"b"` or `"a"`. `qty` is the new level size; `0` removes the level |

With `applied` = the last sequence number the book reflects:

| Condition | Result |
|---|---|
| `s1 ≤ applied` | stale (normal right after a snapshot): ignored |
| `s0 ≤ applied + 1 ≤ s1` | continuous: applied |
| anything else | **gap**: the book is dropped and the feed is **unsynced** until the next `snap` |

A delta after a snapshot with no `seq` can't be checked, so it counts as a gap. A delta while unsynced is
ignored.

### `trade`: a print

```json
{"t":3000,"et":2950,"k":"trade","px":10001,"qty":100,"taker":"b"}
```

| Field | Meaning |
|---|---|
| `px`, `qty` | Price and quantity |
| `taker` | Optional. `"b"`: buyer-initiated (it lifted asks). `"a"`: seller-initiated (it hit bids) |
| `mo`, `to` | Optional (v2). The maker (resting) and taker (incoming) order ids |

Trades don't change the book: on an order-level feed the venue's own `mod`/`del` records do that. Venues may
send the maker's `del` a few milliseconds **before** the trade that filled it.

## Order-level records (v2)

A book is either level-based (`snap`/`delta`) or order-based (`osnap`/`add`/`mod`/`del`); a record for the other
mode is counted as an anomaly.

### `osnap`: an order-level book image

```json
{"t":1000,"et":900,"k":"osnap","b":[[1,9999,500],[2,9999,300]],"a":[[4,10001,200]]}
```

`b`, `a`: `[order id, price, qty]`. **Within a price, list order is queue order** (front first). It replaces the
book and makes the feed synced.

### `add`, `mod`, `del`

```json
{"t":2000,"k":"add","id":6,"sd":"b","px":9999,"qty":100}
{"t":3000,"k":"mod","id":1,"px":9999,"qty":300}
{"t":4000,"k":"del","id":2}
```

| Record | Effect |
|---|---|
| `add` | A new order joins the **back** of the queue at `px` |
| `mod` | New price / remaining quantity. A smaller quantity at the same price (a partial fill) **keeps** the order's place; a new price or a larger quantity sends it to the back. `qty: 0` removes it |
| `del` | The order left the book (cancelled or fully filled) |

Order-level feeds often have no sequence numbers, so a lost message can't be detected from the stream. An
`add` for a resting id, or a `mod`/`del` for an unknown id, is counted as an anomaly and not applied.

## `reset`

```json
{"t":5000,"k":"reset"}
```

The stream lost continuity (a disconnect, a silence, a missing file). The book is dropped and the feed is
unsynced until the next `snap` or `osnap`.

## Unknown fields

Unknown keys inside a record are rejected, so a typo can't silently drop data. A format change bumps `v`.
