# mm-latency-lab

How much is a millisecond worth to a market maker?

A localhost lab: recorded order books are replayed into a simulated exchange, a market-making bot
quotes against it, and `tc netem` adds delay, jitter and loss between them. Sweeping the latency
gives the main result, a **P&L-vs-latency curve** for a given strategy and venue.

> Status: step 1 (replay and simulated exchange) done; step 2 (the market-making bot) next. No results yet.

## Plan

1. **Replay and a simulated exchange.** Recorded L2/L3 books replayed into a local matching engine
   with a pessimistic queue model: our order joins behind all displayed size and fills only on
   trades through our price. The feed has explicit `Synced` / `Unsynced` states with gap detection
   and resync.
2. **A market-making bot.** Avellaneda–Stoikov first, GLFT later. Tracks fill rate, forward
   markouts, adverse selection, inventory and P&L.
3. **A latency sweep.** `tc netem` on loopback/veth, both directions (feed → bot, orders →
   exchange), at e.g. 0.1, 1, 10 and 50 ms.
4. **Simulated competitors.** Other market-making agents with different latencies and quoting
   rules, plus injected events (spikes, gaps, toxic flow).
5. **Later, only where the curve says speed matters:** kernel tuning and kernel bypass.

Details: [docs/PLAN.md](docs/PLAN.md).

## Crates

| Crate | What it is |
|---|---|
| [`book-feed`](crates/book-feed) | Order book with explicit sync states, sequence-gap detection and resync |
| [`event-log`](crates/event-log) | Venue-neutral event files (JSON Lines) for deterministic replay: [docs/EVENT-FORMAT.md](docs/EVENT-FORMAT.md) |
| [`matching-sim`](crates/matching-sim) | Simulated exchange: replay, latency, pessimistic and exact-queue fill models |

## Scope

Simulation only. Injected events and competing agents exist only inside the simulator; nothing
here sends orders to a real venue.

## Build

```sh
cargo test --workspace
```

## License

MIT OR Apache-2.0, at your option.
