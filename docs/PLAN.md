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

### 1c. `matching-sim` (done)
- Replays events on the receive-time clock; after each event the strategy sees the book and returns
  places/cancels, which reach the venue `order_latency_ns` later. Post-only: an order that would cross on
  arrival is rejected. Our orders don't change the recorded book (no market impact).
- **Two fill models, run side by side:**
  - *Pessimistic* (the verdict model): fill only on trades strictly through our price.
  - *Queue* (order-level data): on arrival we queue behind exactly the orders resting at our price; a trade
    at our price fills us once its maker isn't one of them. A removed ahead order keeps blocking for a grace
    window (100 ms), because venues report a fill's delete and its trade on unordered channels.
- Maker fee in bps as configuration. Output: fills, inventory, cash, P&L at the last mid, markouts at 1 s /
  10 s / 60 s. The mid counts only on an uncrossed book.
- Baseline: `cargo run --release -p matching-sim --example fixed_spread -- [--join] FILE...` (a fixed-spread
  quoter; runs both models in one pass; a day of BTC/EUR order-level data takes ~5 s).

### Done when (met 2026-12-01)
- A full recorded day replays deterministically (same input, same output). ✅
- A trivial fixed-spread quoter runs against it and produces fills, markouts and P&L. ✅
- Gap and resync behaviour is covered by tests. ✅

## Step 2: market-making bot (done)
`mm-bot` crate:
- `AvellanedaStoikov`: reservation price `mid − q·γσ²τ` (q in order sizes), spread
  `γσ²τ + (2/γ)·ln(1 + γ/k)`, constant horizon τ; never crosses; inventory limit `q_max`; keeps a quote
  while it is within `requote_ticks` of its target.
- `FixedSpread`: baseline that joins the touch or quotes a fixed distance from mid.
- `Calibrator`: σ² from one-second mid changes; `k`, `A` from a log-linear fit of how often trades reach
  depth δ from mid (λ(δ) = A·e^(−kδ)).
- Metrics per run (from `matching-sim`): fills, volume, P&L, markouts at 1 s / 10 s / 60 s (adverse
  selection), max and time-weighted mean |inventory|.
- GLFT: later.

## Step 3: latency sweep
### 3a. In-process sweep (done)
- `matching-sim` has a feed latency (venue → bot: market data and fills, through the bot's own copy of the
  book) and an order latency (bot → venue). The sweep sets both to `L` (round trip `2L`).
- Replays run on the **venue's clock** (`event_log::VenueClock`): the recording point's own delay (~140 ms
  for these Bitstamp recordings) would otherwise swamp sub-millisecond latencies.
- `cargo run --release -p mm-bot --example sweep -- run ...`: every strategy × fill model × latency in one
  pass per day, days in parallel; a CSV row per run and a summary across days (mean P&L/day ± standard error).
- Protocol: calibrate and choose γ on calibration days only, then freeze; sweep the held-out days. Results:
  [RESULTS.md](RESULTS.md).

### 3b. Network sweep with `tc netem` (not built)
Bot and simulated exchange as separate processes over veth, `tc netem` delay, jitter and loss in both
directions. Its job is to check 3a against a real network stack (jitter, loss, kernel queuing) at a few
points, not to replace it: netem delays wall-clock time, so a replay must run in real time (a day takes a
day), which limits it to short windows.

## Step 4: simulated competitors
Agent-based market makers with different latencies and quoting rules; injected spikes, gaps and toxic
flow. Target result: "1 ms faster than competitor X takes Y % of the fills".

### 4a. Competing agents on one venue (done)
- `Sim::with_agents`: several strategies, each with its own `Latency`, on the same simulated venue.
  A trade's quantity goes to the simulated orders in price priority, then in order of arrival at the
  venue, after the recorded orders ahead of them (Queue model). An order that would cross another
  agent's resting order is rejected.
- Agents see the recorded book, not each other's orders (4b adds that), and the recorded participants don't react to
  them (no market impact).
- `sweep run --field SPEC@MS`: our strategy at each swept latency against a fixed field of competitors.

### 4b. Agents that see each other (done)
- `Config::show_agents` (`sweep run --show-agents`): a joint book. Each agent's feed also carries the
  other agents' resting orders, after its own feed delay. Order-level books only.
- `Inside` (`inside:FLOOR_BPS`): steps one tick inside the best price it sees, down to a floor.
- `FillModel::LevelQueue` (`--models level`): an estimated queue position for level (L2) books.
- When the recording ends, agents stop seeing each other's new orders. Two that keep answering each
  other would otherwise never finish.

### Racing bots (done)
- `mm_bot::race` and the `race` command: any strategies against each other, each at its own latency, all together
  or every pair (`--round-robin`). Your own strategy goes in through `Entry::new` (`examples/my_strategy.rs`).
- `mm_bot::demo`: a synthetic order-level market for trying it without data. A toy, not a source of results.

### Who gets the money (done)
- `mm_bot::money` and `examples/money.rs`: the recorded trades split between makers, takers and the exchange.
  Method: [MONEY.md](MONEY.md).
- `race` ends with the same split for the bots; a test checks that it sums to zero.

### 4c. Later
Injected spikes, gaps and toxic flow; competitors with requote thresholds and message limits.

## Step 5 (optional): speed work
Only where step 3's curve shows speed matters: CPU governor, core pinning, IRQ affinity, busy-poll,
AF_XDP (generic mode on veth).
