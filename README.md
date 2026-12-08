# mm-latency-lab

How much is a millisecond worth to a market maker?

A localhost lab: recorded order books are replayed into a simulated exchange, and a market-making bot
quotes against it with a chosen delay in both directions. Sweeping the delay shows what latency costs a
given strategy on a given venue.

## Results so far

Bitstamp order-level data, 13 held-out days. Details and caveats: [docs/RESULTS.md](docs/RESULTS.md).

- **Latency costs adverse selection, mostly in the first 25 ms.** Compared with 1 ms, quoting at the best
  price from 25 ms away worsens the 1 s markout by 0.7–1.2 bp on four crypto books. On EUR/USD, the
  control, it is nearly flat.
- **Against a faster copy of itself, a quoter that steps inside the best price gets about a quarter of
  the fills**, whether it is 4 ms or 99 ms behind.
- **No strategy here makes money after fees.** The lab measures what latency costs; it doesn't offer a
  trading strategy.

Status: steps 1, 2, 3a, 4a and 4b are done. The `tc netem` check against a real network stack (3b) is not
built.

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
| [`mm-bot`](crates/mm-bot) | Avellaneda–Stoikov, fixed-spread and inside quoters, calibration, and the latency sweep runner |

## Scope

Simulation only. Injected events and competing agents exist only inside the simulator; nothing
here sends orders to a real venue.

## Build

```sh
cargo test --workspace
cargo run --release -p event-log --example replay_stats -- fixtures/synthetic-l3.jsonl
```

The recordings behind the results are not redistributed, and the fixtures are tiny synthetic files. To run
the sweep, convert your own data to the [event format](docs/EVENT-FORMAT.md).

## License

MIT OR Apache-2.0, at your option.
