# Plan

## Step 1: replay and a simulated exchange

**Goal:** given a recorded day of one market, replay it deterministically through a simulated
exchange that accepts our orders and fills them under a pessimistic queue model.

### 1a. `book-feed` (done)
- Event types: `Snapshot` (sequence optional, depth optional), `Delta` (a sequence range, batched
  level changes), `Trade` (taker side optional).
- `Book`: price levels per side, best bid/ask, depth.
- `Feed` state machine:
  - starts `Unsynced`; a `Snapshot` makes it `Synced`;
  - a `Delta` covering `first..=last` applies if `first <= applied + 1 <= last`, is stale if
    `last <= applied`, and is otherwise a gap: the feed goes `Unsynced`, drops the book, and waits for
    the next snapshot;
  - while `Unsynced`, consumers must not quote. The simulator counts time spent unsynced.
- Tests use recorded fixtures and hand-written sequences only, never the network.

### 1b. Event file format (done)
- `event-log` crate; spec in [EVENT-FORMAT.md](EVENT-FORMAT.md). JSON Lines, one market per file,
  integer ticks and lots, two clocks (local receive time `t` drives replay; venue time `et` optional).
- A binary format comes later only if replay speed needs it.
- Version 2 adds order-level records and `reset`; `book-feed` keeps a FIFO queue per price, so an order's
  queue position (`qty_ahead`) is exact on order-level data.
- `cargo run --release -p event-log --example replay_stats -- FILE...` replays files and reports sync time,
  crossed-book time, anomalies, and where each trade's maker order was.
- Converters from a recorder's own format live with the recorder, not here. Fixtures in this repo are
  short captures from public venues, or synthetic (`fixtures/synthetic-*.jsonl`).

### 1c. `matching-sim`
- Replays events in timestamp order; our orders enter the same clock.
- **Pessimistic queue:** an order joins behind all displayed size at its price; it fills only on
  trades strictly through its price (and optionally at its price once the queue ahead is consumed,
  reported separately as the optimistic bound).
- Maker/taker fees per venue tier, as configuration.
- Output per run: fills, markouts at fixed horizons, inventory and P&L.

### Done when
- A full recorded day replays deterministically (same input, same output).
- A trivial fixed-spread quoter runs against it and produces fills, markouts and P&L.
- Gap and resync behaviour is covered by tests.

## Step 2: market-making bot
Avellaneda–Stoikov with inventory skew; GLFT later. Reports fill rate, markouts, adverse selection,
inventory and P&L.

## Step 3: latency sweep
Bot and simulated exchange as separate processes over loopback/veth, `tc netem` delay, jitter and loss
in both directions. Output: P&L vs latency (0.1, 1, 10, 50 ms), with run-to-run variance.

## Step 4: simulated competitors
Agent-based market makers with different latencies and quoting rules; injected spikes, gaps and toxic
flow. Target result: "1 ms faster than competitor X takes Y % of the fills".

## Step 5 (optional): speed work
Only where step 3's curve shows speed matters: CPU governor, core pinning, IRQ affinity, busy-poll,
AF_XDP (generic mode on veth).
