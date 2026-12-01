# Results: latency sweep, step 3a (2026-12-01)

**Question:** how much does a passive market maker lose as its latency to the venue grows?

**Answer on one venue:** adverse selection grows steadily with latency, and the effect is measurable. On a 13-day
held-out test, the 1 s markout of every strategy worsens by about **0.4 bp at 10 ms, 0.7 bp at 25 ms and 0.7–1.3 bp at
50–100 ms**, compared with 1 ms. None of the strategies has positive gross edge at any latency above zero, even
before fees. The latency curve is real; the strategy is not.

## Setup

| Item | Value |
|---|---|
| Market | Bitstamp BTC/EUR, order-level (L3) feed, converted to [event format v2](EVENT-FORMAT.md). Recorded by the authors; the recordings are not redistributed |
| Days | Calibration and selection: 2026-11-08 and 11-09 (31 h). **Held out:** 2026-11-10 → 11-22 (13 days, all run once after the choice was frozen) |
| Clock | Venue time (`et`), re-sorted within a 2 s window (`event_log::VenueClock`). Latency is measured from the venue, not from the recording point |
| Latency `L` | One-way and symmetric: the bot sees each event `L` after the venue, and its orders reach the venue `L` after it sends them (round trip `2L`). Swept over 0, 0.1, 0.5, 1, 2, 5, 10, 25, 50 and 100 ms |
| Fill models | **Pessimistic:** filled only by trades strictly through our price. **Queue:** exact queue position from L3 data; filled once every order ahead of us has traded or left |
| Strategies | `join`: one order per side at the best price. `as:γ`: Avellaneda–Stoikov (crate `mm-bot`) at γ = 1e-4 (selected) and γ = 1e-6 (runner-up) |
| Fixed parameters | size 0.01 BTC, max inventory 5 orders, requote when 25 ticks off target, τ = 30 s, post-only, maker fee 0 (fees are compared afterwards) |
| Calibration | σ² = 342,137 ticks²/s (σ ≈ €5.85/√s) from one-second mid changes; k = 0.000986 /tick from trade depths (median 224 ticks) |
| Selection | γ chosen on the calibration days by mean ÷ SE of daily P&L at 1 ms with pessimistic fills, then frozen |
| Runtime | 13 days × 3 strategies × 2 models × 10 latencies: 26 min on 13 threads, 2.6 GB peak memory |

Each figure below is a **paired** difference against the same strategy at 1 ms on the same day: mean ± standard error
over the 13 days. Markouts are in bp of notional, measured on the mid of an uncrossed book; negative means the market
moved against our fill.

## 1. Adverse selection rises with latency

Change in the 1 s markout compared with 1 ms (bp, Pessimistic model; the Queue model agrees within 0.1 bp for AS and
is ~0.15 bp milder for `join`):

| L (ms) | as:1e-4 | as:1e-6 | join |
|---:|---:|---:|---:|
| 0.1 | −0.01 ± 0.06 | −0.02 ± 0.07 | +0.05 ± 0.02 |
| 2 | +0.09 ± 0.10 | +0.09 ± 0.09 | −0.07 ± 0.02 |
| 5 | −0.14 ± 0.13 | −0.15 ± 0.11 | −0.18 ± 0.03 |
| 10 | −0.39 ± 0.19 | −0.33 ± 0.18 | −0.37 ± 0.08 |
| 25 | −0.71 ± 0.24 | −0.66 ± 0.26 | −0.68 ± 0.13 |
| 50 | −1.19 ± 0.28 | −1.05 ± 0.30 | −0.74 ± 0.10 |
| 100 | −1.25 ± 0.33 | −1.10 ± 0.31 | −0.84 ± 0.10 |

- The curve is flat below ~2 ms and falls steadily from 5 ms. By 25 ms the loss is 3–5 standard errors in every
  strategy. The 10 s and 60 s markouts fall in the same way.
- Measured from the venue, a bot on a home connection (~100–250 ms away) is at the far end of this curve before
  its own reaction time.
- A slower `join` bot also trades **more** (Pessimistic volume per day +29 % from 1 to 100 ms, and about double
  from 0 ms): its stale quotes are left at prices the market has already moved through, and they get picked off.

## 2. No edge to protect

Gross edge (P&L ÷ volume, before fees) at 1 ms: `as:1e-4` −0.38 bp, `as:1e-6` −0.76 bp, `join` −0.83 bp
(Pessimistic). It is negative at every latency for `as:1e-4` and `join` (except `as:1e-4`'s idealised 0 ms at
−0.06), and never above +0.8 bp for any strategy; the small positive values of `as:1e-6` at 25–100 ms are inventory
noise (see below). Bitstamp's maker fee
runs from 30 bp (retail) down to about 6 bp at the top public tier, so a naive quoter on this book loses money at any
latency we can test. The study measures **how much latency costs**, not whether this strategy pays.

- **Out of sample, the selection did not hold.** `as:1e-4` made +1.3 bp gross on the calibration days and loses
  0.38 bp on the held-out days at the same setting. Two calibration days were too few.
- `as:1e-6` quotes close to mid and sits near its inventory limit, so its P&L is dominated by inventory drift
  (SE ≈ 20 × the daily mean). Use its markouts, not its P&L.

## 3. Queue model vs pessimistic model

For AS, which quotes about 2 bp behind the touch, the two models give the same fills: the market trades through
its price or doesn't reach it. For `join` at the touch, the Queue model gives 1.1–1.7× the volume (1.4× at 1 ms): it adds
the fills where we reach the front of the queue and are filled at our own price. Their 1 s markout is similar (−0.63
vs −0.56 bp at 1 ms), and the Queue model's markout degrades a little less with latency (table 1). The latency effect
does not depend on the fill model.

## Caveats

- **Venue timestamps are millisecond-resolution** in these recordings (the venue sends microseconds; the recorder
  kept milliseconds). Within one millisecond events run in receive order, so 0.1 ms and 0.5 ms give **identical**
  results, and the 0 ms row (the bot acts at the same instant as the event that triggered it) is an idealisation, not
  a latency. Read the curve from 1 ms.
- One venue, one market, 13 days. Bitstamp is a slow book; a crowded, faster venue may have a steeper curve.
- No market impact: our orders don't change what other participants do. Simulated competitors are step 4.
- Order acknowledgements are not delayed: the bot knows its open orders as of the venue's current state.
- Fixed size and inventory limit; no fee tiers or rebates in the P&L (fees are compared afterwards).
- The network path is modelled as a fixed delay. Jitter, loss and kernel queuing are step 3b (`tc netem`), not built.

## Reproduce

```sh
cargo build --release -p mm-bot --examples
B=target/release/examples/sweep
$B calibrate <calibration days>.jsonl.gz
$B run --sigma2 342136.7063 --k 0.000986 \
  --lat-ms 0,0.1,0.5,1,2,5,10,25,50,100 \
  --strategy as:1e-4 --strategy as:1e-6 --strategy join \
  --threads 13 --csv sweep.csv <held-out days>.jsonl.gz
```

The input files are event-format v2 files; any order-level feed converted to that format will work.
