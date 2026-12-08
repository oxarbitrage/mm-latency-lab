# mm-latency-lab

**Speed or strategy: which wins the fill?** Race market-making bots against each other on order-book data,
each with its own strategy and latency.

```sh
git clone https://github.com/oxarbitrage/mm-latency-lab && cd mm-latency-lab
cargo run --release --bin race -- inside:0.5@1 inside:0.5@5 --demo
```

This races two identical bots that step inside the best price, one 1 ms from the exchange and one 5 ms. `--demo` is
a small synthetic market, so it runs without any data. It shows how the tool works and says nothing about real markets.

For engineers and researchers who want to know how much latency matters to a quoting strategy before
building it. It's a simulator, not a trading bot.

## Results so far

On 13 days of real Bitstamp BTC/EUR order-level data, with bots that see each other's quotes:

- **Same strategy: speed decides.** Of two identical `inside` bots, the one that is **1 ms faster gets 2 out of 3
  fills**, and 4 ms faster gets 3 out of 4. It got more fills on every one of the 13 days. With `join` bots, 4 ms gets
  about 2 out of 3.
- **Different strategies: where you quote can matter more than speed.** Bots quoting at or inside the best price get
  75–92 % of the fills against two that quote wider, even at 50 ms against 1 ms. Between the two close ones, `inside` at
  10 ms gets better fills than `join` at 1 ms (1 s markout +0.4 bp) and probably more of them (55–62 %, ahead on 9–10 of
  13 days).
- **More fills is not more money.** No bot here shows a reliable profit, even before fees.

All 66 pairings of four strategies and three speeds: [tournament](docs/RESULTS.md#tournament-every-pair-2026-12-08).

### What latency costs one bot

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/latency-dark.svg">
  <img src="docs/img/latency-light.svg" width="760" alt="Line chart: compared with 1 ms, the 1 s markout on four crypto books worsens by 0.7 to 1.2 bp at 25 ms and then flattens; EUR/USD stays nearly flat.">
</picture>

Bitstamp order-level data, 13 held-out days; a quoter that joins the best price, filled only by trades through its
price. Standard errors are 0.22 bp or less; the numbers, method and caveats are in [docs/RESULTS.md](docs/RESULTS.md).

Latency costs adverse selection, mostly in the first 25 ms. Compared with 1 ms, quoting at the best
price from 25 ms away worsens the 1 s markout by 0.7–1.2 bp on four crypto books. On EUR/USD, the
control, it is nearly flat.

## Use it

**Your data.** Convert it to the [event format](docs/EVENT-FORMAT.md) (JSON Lines, one market per file), then:

```sh
cargo run --release --bin race -- inside:0.5@10 join@1 day1.jsonl.gz day2.jsonl.gz
```

With several files, results are means per file ± standard error. Bots see each other's quotes only on order-level (L3)
data. Set `--size` and `--requote` for your market; `--round-robin` races every pair, and `--help` lists the rest.

**Your strategy.** Copy [`my_strategy.rs`](crates/mm-bot/examples/my_strategy.rs): one function gets the book and your
open orders, and returns what to place and cancel.

```sh
cargo run --release -p mm-bot --example my_strategy
```

**Limits.** All results so far come from one venue. The recorded participants don't react to the bots, and delays are
fixed: a check against a real network stack with `tc netem` is planned, not built.

## Plan

1. **Replay and a simulated exchange.** Recorded L2/L3 books replayed into a local matching engine
   with a pessimistic queue model: our order joins behind all displayed size and fills only on
   trades through our price. The feed has explicit `Synced` / `Unsynced` states with gap detection
   and resync.
2. **A market-making bot.** Avellaneda–Stoikov first, GLFT later. Tracks fill rate, forward
   markouts, adverse selection, inventory and P&L.
3. **A latency sweep**, both directions (feed → bot, orders → exchange), from 0 to 100 ms. In-process
   first (3a), then a few points checked with `tc netem` on loopback/veth (3b).
4. **Simulated competitors.** Other market-making agents with different latencies and quoting
   rules, plus injected events (spikes, gaps, toxic flow).
5. **Later, only where the curve says speed matters:** kernel tuning and kernel bypass.

Details: [docs/PLAN.md](docs/PLAN.md).

## Crates

| Crate | What it is |
|---|---|
| [`book-feed`](crates/book-feed) | Order book with explicit sync states, sequence-gap detection and resync |
| [`event-log`](crates/event-log) | Venue-neutral event files (JSON Lines) for deterministic replay: [docs/EVENT-FORMAT.md](docs/EVENT-FORMAT.md) |
| [`matching-sim`](crates/matching-sim) | Simulated exchange: replay, competing agents, feed and order latency, three fill models (pessimistic, exact queue, estimated queue) |
| [`mm-bot`](crates/mm-bot) | Avellaneda–Stoikov, fixed-spread and inside quoters, calibration, the `race` command and the latency sweep runner |

## Scope

Simulation only. Injected events and competing agents exist only inside the simulator; nothing
here sends orders to a real venue.

## Test

```sh
cargo test --workspace
```

The recordings behind the results are not redistributed. The fixtures are tiny synthetic files.

## License

MIT OR Apache-2.0, at your option.
