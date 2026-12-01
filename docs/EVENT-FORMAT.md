# Event format, version 1

A venue-neutral file of market-data events for one market, for deterministic replay. Read and written
by the [`event-log`](../crates/event-log) crate.

## File

- JSON Lines, UTF-8. Blank lines are skipped. Compression (e.g. `.jsonl.gz`) is up to the caller.
- **One market per file.** Line 1 is the header; every other line is one record.
- Records are in **non-decreasing local receive time** (`t`). The reader rejects a file that goes
  backwards. A converter whose source interleaves several connections must sort first.
- **All prices and quantities are integers**, in ticks and lots as the header defines, so book levels are
  exact map keys and a replay gives the same result every time.

## Header

```json
{"v":1,"venue":"example","symbol":"BTC-USD","tick":"0.01","lot":"0.00001"}
```

| Field | Meaning |
|---|---|
| `v` | Format version (1) |
| `venue`, `symbol` | The market, in the venue's own spelling |
| `tick` | Price of one tick, a decimal string. Record price = round(price / tick) |
| `lot` | Size of one lot, a decimal string. Record quantity = round(qty / lot) |

## Records

Every record has:

| Field | Meaning |
|---|---|
| `t` | Local receive time, ns since the Unix epoch. **The replay clock.** |
| `et` | The venue's own timestamp, ns since the Unix epoch. Optional. |
| `k` | Kind: `snap`, `delta` or `trade` |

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

Trades don't change the book. The simulator uses them for queue depletion and fills.

## Unknown fields

Unknown keys inside a record are rejected, so a typo can't silently drop data. A format change bumps `v`.
