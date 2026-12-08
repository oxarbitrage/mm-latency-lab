# Results

## In short

Everything here is simulated, on recorded Bitstamp order books.

1. **Being slow makes your fills worse.** The price moves against you more after each trade, and most of the damage
   is done by 25 ms. ([details](#latency-sweep-step-3a-2026-12-01), [more markets](#step-3a-on-four-more-books-2026-12-01))
2. **If two bots run the same strategy close to the market, the faster one wins.** With `inside`, being 1 ms faster gets 2 out
   of 3 fills. ([details](#step-4b-competitors-that-see-each-other-2026-12-08))
3. **A better price beats speed.** A bot quoting close to the market at 50 ms gets more fills than one quoting wide
   at 1 ms. ([details](#tournament-every-pair-2026-12-08))
4. **At public fees, the exchange takes more than makers and takers win from each other.** Before fees, takers are
   ahead on SOL and XRP; on BTC and ETH it is too close to call. ([details](#who-gets-the-money-2026-12-08))
5. **None of these bots makes money.** They are simple textbook rules. The results show what speed is worth, not how
   to profit.

**Words used below.** *Fill*: one of your orders trades. *Markout*: how far the price moved for you (+) or against you
(−) after a fill. *bp*: 0.01 %. *±* or *SE*: standard error; differences under about 2 SE could be luck. *Pessimistic*
and *Queue*: two ways of deciding whether a simulated order would have traded; Pessimistic is the stricter.

## Contents

1. [Latency sweep on BTC/EUR](#latency-sweep-step-3a-2026-12-01) (step 3a)
2. [The same sweep on four more books](#step-3a-on-four-more-books-2026-12-01)
3. [Competitors that can't see each other](#step-4a-one-competitor-or-two-2026-12-01) (step 4a)
4. [Competitors that can](#step-4b-competitors-that-see-each-other-2026-12-08) (step 4b)
5. [Tournament: every pair](#tournament-every-pair-2026-12-08)
6. [Who gets the money](#who-gets-the-money-2026-12-08)
7. [Reproduce](#reproduce)

# Latency sweep, step 3a (2026-12-01)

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
runs from 30 bp (retail) down to zero (over $100m a month), so a naive quoter on this book has nothing to pay a fee
with, and no reliable profit even at zero. (Corrected 2026-12-08: this said about 6 bp at the top public tier.) The study measures **how much latency costs**, not whether this strategy pays.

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

# Step 3a on four more books (2026-12-01)

**Question:** is the BTC/EUR curve specific to that book? The same protocol was run on Bitstamp's ETH/EUR, SOL/EUR,
XRP/EUR and EUR/USD order-level recordings for the same days. Each book was calibrated on 11-08/09, its γ chosen on
those days from {1e-2 … 1e-8} by the same rule, then frozen and swept on the 13 held-out days. Order size is about
€680 a side (as for BTC), and the requote threshold is 1 tick.

Change in the `join` strategy's 1 s markout compared with 1 ms (bp, Pessimistic model, paired over 13 days):

| L (ms) | BTC/EUR | ETH/EUR | SOL/EUR | XRP/EUR | EUR/USD |
|---:|---:|---:|---:|---:|---:|
| 5 | −0.18 ± 0.03 | −0.51 ± 0.17 | −0.27 ± 0.11 | −0.39 ± 0.10 | −0.01 ± 0.01 |
| 10 | −0.37 ± 0.08 | −0.83 ± 0.15 | −0.54 ± 0.13 | −0.59 ± 0.13 | −0.03 ± 0.02 |
| 25 | −0.68 ± 0.13 | −1.19 ± 0.17 | −0.94 ± 0.13 | −0.82 ± 0.11 | −0.06 ± 0.04 |
| 50 | −0.74 ± 0.10 | −1.15 ± 0.20 | −1.05 ± 0.16 | −0.88 ± 0.15 | −0.08 ± 0.04 |
| 100 | −0.84 ± 0.10 | −1.00 ± 0.22 | −1.03 ± 0.14 | −0.89 ± 0.14 | −0.13 ± 0.05 |
| 1 s markout at 1 ms | −0.56 | −1.44 | −2.14 | −2.18 | +0.42 |

- **The curve holds on every crypto book.** Adverse selection grows from about 5 ms, by 0.7–1.2 bp at 25 ms, and
  then flattens: most of the cost is in the first 25 ms. The AS strategy shows the same shape with wider errors
  (it fills far less often).
- **EUR/USD is the control, and it is nearly flat** (−0.13 bp at 100 ms). A slow FX book, with few informed
  takers, doesn't punish latency.
- **No book has a reliable edge, even before fees.** The best gross results are ETH/EUR `join` at 1 ms (+1.9 bp, P&L
  +11 ± 20 €/day) and EUR/USD AS (+0.9 bp, +4.9 ± 4.2 $/day); neither is distinguishable from zero. SOL/EUR and XRP/EUR
  lose 3–10 bp gross. (Corrected 2026-12-08: this said both were below the maker fee at any public tier. The top tiers
  charge makers nothing.)
- EUR/USD's selected γ (1e-2) is at the edge of the grid; the other books' choices are inside it.
- Data quality: the stale-order repair removed 151–391 orders per book over the 15 days, and none of them
  reappeared in a later venue snapshot.

# Step 4a: one competitor or two (2026-12-01)

**Question:** when another market maker quotes the same way, how much of the shared flow does each one get, by
latency?

**Setup:** the same 13 held-out BTC/EUR days. Our `join` at latency L ∈ {1, 5, 10, 25, 50, 100} ms against a field
of identical `join` agents at fixed latencies, on one simulated venue (`sweep run --field`). Fills go in price
priority, then in arrival order. Simultaneous arrivals from different agents are ordered pseudo-randomly (a fair
coin per instant). "Share" is our fills ÷ all simulated fills, the mean over days ± SE.

| Our L (ms) | vs `join@1`: share (Queue) | (Pessimistic) | vs `join@25`: share (Queue) | (Pessimistic) | vs both: share (Queue) |
|---:|---:|---:|---:|---:|---:|
| 1 | **50.5 ± 0.3 %** | 50.6 ± 0.3 % | 54.0 ± 0.7 % | 47.9 ± 0.8 % | 33.9 ± 0.4 % |
| 5 | 37.6 ± 1.0 % | 42.5 ± 0.7 % | 56.4 ± 0.7 % | 51.4 ± 0.8 % | 26.3 ± 0.9 % |
| 10 | 40.9 ± 0.8 % | 46.6 ± 0.9 % | 58.7 ± 0.7 % | 54.8 ± 0.7 % | 29.4 ± 0.6 % |
| 25 | 46.0 ± 0.7 % | 52.0 ± 0.8 % | **49.5 ± 0.4 %** | 49.3 ± 0.3 % | 28.6 ± 0.3 % |
| 50 | 49.2 ± 0.6 % | 55.5 ± 1.1 % | 41.0 ± 0.5 % | 43.9 ± 0.8 % | 28.4 ± 0.6 % |
| 100 | 51.3 ± 0.7 % | 58.3 ± 1.2 % | 44.7 ± 0.6 % | 48.5 ± 0.9 % | 32.7 ± 0.9 % |

- **Equal speed splits the flow evenly** (50.5 % at 1 ms vs 1 ms; 49.5 % at 25 ms vs 25 ms), which checks the
  tie rule.
- **Being slower than a fast competitor costs queue fills.** At 5 ms against a 1 ms competitor our share of the
  Queue model's fills drops to 38 %, and our fill count falls from 929 alone to 532 a day. Against a 25 ms
  competitor, being 15–24 ms faster gets 54–59 %.
- **Share is not monotonic, and the fills a slow agent gets back are worse ones.** From 10 ms on, our share
  climbs back toward 50 % and above. The faster agent has cancelled its stale quote and ours hasn't, so ours is
  the one left to be traded through. These fills have the worst markouts in the study (−1.3 to −1.4 bp at 1 s).
  Share counts fills, not their quality.
- **Our P&L does not get worse with a competitor present** (paired differences are within ~2 SE of zero, mostly
  positive). This strategy has negative edge, so fills the competitor takes are losses we don't make. With
  a losing quoter, P&L is the wrong measure of competition; fill share and markout are the right ones.

Caveats specific to 4a: the agents are identical and don't see each other's quotes (each sees the recorded book
only), so nobody improves the touch or backs off when crowded. The recorded participants don't react to any
simulated agent. Step 4b removes the first limit with a joint book; the second is a limit of any replay.

# Step 4b: competitors that see each other (2026-12-08)

**Question:** what changes when simulated market makers see, and react to, each other's quotes?

**Setup:** the same 13 held-out BTC/EUR days and latencies as 4a, with a joint book (`--show-agents`): each agent's
feed also carries the other agents' resting orders, after its own feed delay. A new quoter, `inside:0.5`, steps one
tick inside the best price it sees, but never closer than 0.5 bp to mid. It replaces its quote whenever its target
moves; `join` keeps a quote that is within 25 ticks of its target. The scenarios and the 0.5 bp floor were fixed
before any run. The competitor is always at 1 ms. Pessimistic model unless noted; the Queue model gives the same
picture.

| Our L (ms) | `inside` alone: fills/day | `inside` vs `inside@1`: fills/day, ours / theirs | our share | `inside` vs `join@1`: our share | `join` vs `join@1`: our share (blind book, 4a) |
|---:|---:|---:|---:|---:|---:|
| 1 | 1,660 | **250 / 244** | 50.5 ± 0.7 % | 62.5 ± 3.1 % | 50.3 ± 0.4 % (50.6 %) |
| 5 | 1,570 | 340 / 1,078 | 25.7 ± 1.2 % | 63.2 ± 3.2 % | 35.0 ± 1.0 % (42.5 %) |
| 10 | 1,489 | 362 / 1,193 | 25.8 ± 1.5 % | 61.5 ± 3.3 % | 37.7 ± 1.0 % (46.6 %) |
| 25 | 1,316 | 422 / 1,387 | 26.4 ± 1.9 % | 58.9 ± 3.3 % | 42.2 ± 1.0 % (52.0 %) |
| 50 | 1,158 | 464 / 1,487 | 26.8 ± 1.7 % | 56.1 ± 3.4 % | 46.3 ± 0.9 % (55.5 %) |
| 100 | 933 | 481 / 1,517 | 27.8 ± 1.9 % | 51.3 ± 3.3 % | 49.9 ± 1.0 % (58.3 %) |

- **Against a faster copy of itself, `inside` gets about a quarter of the fills, at any latency from 5 to 100 ms.**
  Being 4 ms behind costs the same share as being 99 ms behind. The fills still get worse with latency: the 1 s
  markout goes from −0.43 bp at 5 ms to −1.17 bp at 100 ms.
- **Even 1 ms matters.** The same race with smaller gaps (Pessimistic only; run after seeing the table above, so
  not part of the original design). The faster bot got more fills on all 13 days at every gap:

  | Our L (ms), vs `inside@1` | Gap (ms) | Fills/day, theirs / ours | Faster bot's share | Faster bot's 1 s markout minus ours (bp) |
  |---:|---:|---:|---:|---:|
  | 1.1 | 0.1 | 545 / 370 | 59.1 ± 0.8 % | −0.37 ± 0.07 |
  | 1.5 | 0.5 | 934 / 370 | 70.4 ± 0.9 % | −0.03 ± 0.07 |
  | 2 | 1 | 642 / 272 | **68.6 ± 1.1 %** | −0.10 ± 0.09 |
  | 3 | 2 | 1,035 / 383 | 72.1 ± 0.8 % | +0.02 ± 0.06 |

  Up to 2 ms the faster bot's fills are not better, only more numerous. Fill counts don't rise smoothly with the gap,
  probably because the two bots' quote cycles fall in and out of step. The recording's clock has 1 ms resolution, so
  treat the 0.1 and 0.5 ms rows as a property of the simulator.
- **Two equally fast `inside` quoters mostly cancel each other out.** Together they get 494 fills a day; one alone gets
  1,660. The price war does not tighten the market: they replace their quotes without ever settling (45 million
  orders a day each), so their quotes are rarely at the best price. On 2026-11-12 a simulated bid was at the best
  price 4 % of the time, against 18 % for one quoter alone, and the spread was unchanged (0.71 vs 0.72 bp).
  2026-11-16 looks the same. A real venue's message limits, or a requote threshold, would stop this.
- **Two `join` quotes that see each other hold each other up.** Each takes the other's quote for the touch, so both
  stay at prices the market has left. On 2026-11-12 (both at 1 ms), their bid was above the best recorded bid 32 % of
  the time (1.5 % for one alone), and the spread narrowed from 0.72 to 0.42 bp. They fill twice as often as with a
  blind book (1,004 against 480 a day), and at 1–10 ms those fills are worse: our 1 s markout drops by 0.15–0.32 bp
  (2–5 SE).
- **`inside` barely notices a `join` competitor.** It keeps 93–96 % of its solo fills, and its markout is at
  most 0.11 bp worse.
- **There is still no edge.** Daily P&L before fees is within about 2 SE of zero for our strategy in every scenario.
  The best gross edge is 1.2 bp. (Corrected 2026-12-08: this called it far below any public maker fee; the top tiers
  charge makers nothing.)

Caveats specific to 4b: these are simple rules that don't model each other, with no message limits or order costs.
The recorded participants still don't react to any simulated agent. The share of time at the best price and the
joint spread come from a separate diagnostic on single days, not from the 13-day runs.

# Tournament: every pair (2026-12-08)

**Question:** to get the fill, is it better to be faster or to quote a better price?

**Answer: price first, then speed.** A slow bot quoting close to the market beats a fast bot quoting far from it.
Speed decides between bots that follow the same rule.

The bots, from closest to the middle of the market to furthest: `join` (0.5 bp on average), `inside` (0.7 bp), `fixed`
(2 bp) and `as` (2.2 bp). [What each one does](../README.md#the-strategies).

Six of the 66 races:

| Race | Who gets more fills | Share |
|---|---|---:|
| `inside` at 1 ms vs `inside` at 10 ms | the faster one | 74 % |
| `join` at 1 ms vs `join` at 10 ms | the faster one | 62 % |
| `fixed` at 1 ms vs `fixed` at 10 ms | the faster one, just | 58 % |
| `inside` at 50 ms vs `fixed` at 1 ms | **the slower one** | 83 % |
| `join` at 50 ms vs `fixed` at 1 ms | **the slower one** | 79 % |
| `inside` at 10 ms vs `join` at 1 ms | **the slower one**, probably | 55–62 % |

- **Quoting close beats quoting wide, at any speed.** `join` and `inside` got 75–92 % of the fills against `as` and
  `fixed` in every race, on all 13 days. That is partly obvious: an order further from the market trades less. The
  point is that a 49 ms head start doesn't change it.
- **Speed matters most to the two bots that quote close.** Against a slower copy of itself, the faster `inside` gets 68–74 %
  of the fills, `join` 54–62 %, and `as` and `fixed` only 51–58 %, mostly within noise of even.
- **`inside` against `join` is the uncertain one.** `inside` at 10 ms got more fills than `join` at 1 ms on 9 or 10 of
  the 13 days, depending on the fill model. What is clear is that its fills were better: one second later, the price
  had moved 0.39 bp less against it. `inside` is not always the better price: it beats the best recorded price 31 % of
  the time (11–66 % by day). The rest of the time the spread is too tight for its 0.5 bp limit, and it waits behind
  `join`.
- **Winning fills is not winning money.** No bot shows a reliable profit, even before fees.

**Setup:** each strategy at 1, 10 and 50 ms makes 12 bots, and each pair races alone, with both bots seeing each
other's quotes, on the same 13 held-out BTC/EUR days. The design was fixed before the run, but the `join` and `inside`
races had partly been seen in 4b. Exact settings: `inside:0.5`, `as:1e-4`, `fixed:2`, none tuned for this. Shares are
means of 13 days with Pessimistic fills; the last row of the table gives both fill models. Of the 264 daily P&L
averages, none is more than 1.7 standard errors above zero, and 60 are more than 2 below. Every race:
[TOURNAMENT.md](TOURNAMENT.md).

# Who gets the money (2026-12-08)

**Question:** when a trade happens on Bitstamp, who ends up ahead: the maker, the taker or the exchange?

**Answer:** at public fees, the exchange. Even its cheapest public tier takes more than makers and takers win from each
other, on all five books (on EUR/USD by a margin within noise). Before fees, takers are ahead on SOL/EUR and XRP/EUR.

## The real trades

Every recorded trade on the 13 held-out days, no bots. The [method](MONEY.md) was written before any result. Makers' side
before fees, per 10,000 traded (so also in bp), mean of 13 days ± SE. The takers' side is the same with the sign flipped.

| Market | Trades | Half-spread earned | Price move after 10 s | Total at 1 s | **Total at 10 s** | Total at 60 s |
|---|---:|---:|---:|---:|---:|---:|
| BTC/EUR | 110,713 | +1.96 ± 0.38 | −1.47 ± 0.13 | +0.46 ± 0.37 | **+0.49 ± 0.38** | +0.48 ± 0.43 |
| ETH/EUR | 43,780 | +2.11 ± 0.47 | −1.88 ± 0.28 | −0.08 ± 0.44 | **+0.23 ± 0.56** | −0.15 ± 0.73 |
| SOL/EUR | 58,280 | +0.95 ± 0.10 | −2.27 ± 0.24 | −1.23 ± 0.14 | **−1.32 ± 0.19** | −1.02 ± 0.29 |
| XRP/EUR | 54,623 | +0.77 ± 0.10 | −2.43 ± 0.18 | −1.67 ± 0.13 | **−1.66 ± 0.16** | −1.46 ± 0.29 |
| EUR/USD | 19,853 | +0.62 ± 0.12 | −0.22 ± 0.09 | +0.28 ± 0.15 | **+0.40 ± 0.20** | +0.41 ± 0.22 |

The same per day, in quote currency:

| Market | Traded per day | Makers at 1 s | Makers at 10 s | Makers at 60 s |
|---|---:|---:|---:|---:|
| BTC/EUR | 12.30 m | +290 ± 341 | +289 ± 393 | +136 ± 585 |
| ETH/EUR | 4.42 m | +21 ± 206 | +105 ± 256 | −37 ± 317 |
| SOL/EUR | 2.48 m | −247 ± 30 | −252 ± 45 | −182 ± 71 |
| XRP/EUR | 2.70 m | −414 ± 51 | −386 ± 52 | −324 ± 108 |
| EUR/USD | 3.04 m | +138 ± 85 | +189 ± 111 | +209 ± 120 |

- **The maker earns the spread, then the price moves against them.** On SOL and XRP that move costs more than the spread
  pays, at all three horizons (3.5 SE or more).
- **BTC and ETH are too close to call.**
- **EUR/USD: makers may be slightly ahead.** It passes 2 SE at 10 s only, and not per day. With 15 market–horizon
  pairs, one such result can be luck.

After fees, per 10,000 traded at 10 s, if everyone paid that tier (maker / taker / exchange):

| Market | Top public tier | Middle tier (over $1.5m a month) | Retail |
|---|---:|---:|---:|
| BTC/EUR | +0.5 / −3.5 / 3.0 | −5.5 / −16.5 / 22 | −29.5 / −40.5 / 70 |
| ETH/EUR | +0.2 / −3.2 / 3.0 | −5.8 / −16.2 / 22 | −29.8 / −40.2 / 70 |
| SOL/EUR | −1.3 / −1.7 / 3.0 | −7.3 / −14.7 / 22 | −31.3 / −38.7 / 70 |
| XRP/EUR | −1.7 / −1.3 / 3.0 | −7.7 / −14.3 / 22 | −31.7 / −38.3 / 70 |
| EUR/USD | +0.4 / −1.0 / 0.6 | −0.8 / −3.6 / 4.4 | −5.6 / −8.4 / 14 |

**Break-even fees** are the totals themselves. Takers break even at 1.3 bp on SOL and 1.7 bp on XRP, below the lowest
public taker fee (3 bp); on the other three books they lose even without a fee, though not clearly. Makers break even
at about 0.5 bp on BTC, 0.2 on ETH and 0.4 on EUR/USD (none of them firm), and lose without any fee on SOL and XRP.

Caveats:
- The recording has order ids, not trader ids. It shows makers and takers, not who they are or how fast.
- A gain is a mark against the mid, not realised profit. Hedges and positions elsewhere are invisible.
- Real fees are not visible. Some customers pay less than the public tiers: per the fee schedule, Bitstamp UK clients who
  trade through Robinhood pay nothing.
- Left out: 407 trades, 0.05–0.27 % of each book's value (156 with no valid mid before them, 251 cut off by a gap or the
  end of a day; none lacked a taker side). Using the last mid before the horizon instead of the first one after it
  moves no total by more than 0.03.
- One venue, 13 days.

## The same split in a race

`race` now ends with this table. Two races from above, 13 days of BTC/EUR, Pessimistic fills, EUR per day after 10 s, with
the top tier's fees (maker 0, taker 3 bp):

| | `inside@1` vs `inside@5` | `inside@10` vs `join@1` |
|---|---:|---:|
| First bot | −0.9 ± 4.6 | −3.4 ± 5.1 |
| Second bot | −4.0 ± 2.4 | −17.8 ± 4.4 |
| Takers | −128 ± 29 | −176 ± 40 |
| Exchange | +133 ± 24 | +197 ± 34 |

The columns sum to zero. The takers' row mirrors the bots by construction, so it says nothing about real takers. These
days had already been studied. Queue fills give the same picture.

# Reproduce

```sh
cargo build --release -p mm-bot --examples
B=target/release/examples/sweep
$B calibrate <calibration days>.jsonl.gz
$B run --sigma2 342136.7063 --k 0.000986 \
  --lat-ms 0,0.1,0.5,1,2,5,10,25,50,100 \
  --strategy as:1e-4 --strategy as:1e-6 --strategy join \
  --threads 13 --csv sweep.csv <held-out days>.jsonl.gz
# step 4a: add a field of competitors
$B run ... --lat-ms 1,5,10,25,50,100 --strategy join --field join@1 [--field join@25] <held-out days>.jsonl.gz
# step 4b: agents see each other
$B run ... --lat-ms 1,5,10,25,50,100 --strategy inside:0.5 --field inside:0.5@1 --show-agents <held-out days>.jsonl.gz
# tournament
cargo run --release --bin race -- --round-robin --models pess,queue --sigma2 342136.7063 --k 0.000986 \
  {join,inside:0.5,as:1e-4,fixed:2}@{1,10,50} <held-out days>.jsonl.gz
# who gets the money in the recorded trades (one market at a time)
cargo run --release -p mm-bot --example money -- <held-out days>.jsonl.gz
```

The input files are event-format v2 files; any order-level feed converted to that format will work.
