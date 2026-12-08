# mm-latency-lab

**Speed or strategy: which wins the fill?** Race market-making bots against each other on order-book data,
each with its own strategy and latency.

```sh
git clone https://github.com/oxarbitrage/mm-latency-lab && cd mm-latency-lab
cargo run --release --bin race -- inside:0.5@1 inside:0.5@5 --demo
```

This races two copies of the same [strategy](#the-strategies), one 1 ms from the exchange and one 5 ms. `--demo` is a
small synthetic market, so it runs without any data. It shows how the tool works and says nothing about real markets.

For engineers and researchers who want to know how much latency matters to a quoting strategy before
building it. It's a simulator, not a trading bot.

## The strategies

Every bot does the same job: keep one buy order below the market price and one sell order above it, and try to earn the
gap. They differ in how far from the middle of the market (*mid*) they quote:

| Bot | In plain words | Distance from mid here |
|---|---|---:|
| `join` | Match the best price, whatever it is. | 0.5 bp |
| `inside:0.5` | Beat the best price by one tick, but never go closer than 0.5 bp to mid. When the gap is already tight, stand back. | 0.7 bp |
| `fixed:2` | Always stay 2 bp from mid. | 2 bp |
| `as:1e-4` | Avellaneda–Stoikov, the textbook model: a distance based on volatility and how often trades arrive. After buying, it lowers both prices so that it sells sooner, and the reverse. | 2.2 bp |

1 bp is 0.01 %, about €6.70 on one BTC. Distances are averages over the 13 days (for `as`, when it holds no inventory).
All four stop buying or selling at a position limit. The number after the colon is the setting, and `@10` means 10 ms
from the exchange. Latencies are one-way: 10 ms is a 20 ms round trip.

## Results so far

**Price first, then speed.** A slow bot quoting close to the market beats a fast bot quoting far from it. Speed decides
between bots that follow the same rule.

| Race | Who gets more fills | Share |
|---|---|---:|
| `inside` at 1 ms vs `inside` at 10 ms | the faster one | 74 % |
| `join` at 1 ms vs `join` at 10 ms | the faster one | 62 % |
| `fixed` at 1 ms vs `fixed` at 10 ms | the faster one, just | 58 % |
| `inside` at 50 ms vs `fixed` at 1 ms | **the slower one** | 83 % |
| `join` at 50 ms vs `fixed` at 1 ms | **the slower one** | 79 % |
| `inside` at 10 ms vs `join` at 1 ms | **the slower one**, probably | 55–62 % |

- **A small head start is enough.** Between two `inside` bots, the one that is 1 ms faster gets 2 out of 3 fills.
- **Winning fills is not winning money.** No bot here shows a reliable profit, even before fees.

Simulated on 13 days of real Bitstamp BTC/EUR order-level data, with bots that see each other's quotes.
[All the results](docs/RESULTS.md), including all 66 races.

### Who gets the money

Not the bots this time: every real trade recorded on those 13 days. Per 10,000 traded, 10 seconds after the trade:

| Market | Makers, before fees | Takers, before fees | Exchange, at its lowest public fees |
|---|---:|---:|---:|
| BTC/EUR | +0.5 ± 0.4 | −0.5 ± 0.4 | 3.0 |
| ETH/EUR | +0.2 ± 0.6 | −0.2 ± 0.6 | 3.0 |
| SOL/EUR | −1.3 ± 0.2 | **+1.3 ± 0.2** | 3.0 |
| XRP/EUR | −1.7 ± 0.2 | **+1.7 ± 0.2** | 3.0 |
| EUR/USD | +0.4 ± 0.2 | −0.4 ± 0.2 | 0.6 |

**At public fees, the exchange takes more than makers and takers win from each other.** Before fees, takers are ahead
on SOL and XRP. On BTC and ETH the difference is too small to call. On EUR/USD makers may be slightly ahead, and the
exchange's lead is within noise.

A *maker*'s order waits in the book; a *taker* trades against it. The fee column is what the exchange would collect if
everyone were on its cheapest public tier (makers 0, takers 0.03 %, or 0.006 % on EUR/USD). Real fees are not visible:
most tiers pay more, and some customers pay less. Gains are measured against the market price, not realised profit.
[Method](docs/MONEY.md) and [details](docs/RESULTS.md#who-gets-the-money-2026-12-08).

### What latency costs one bot

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/latency-dark.svg">
  <img src="docs/img/latency-light.svg" width="760" alt="Line chart: compared with 1 ms, the 1 s markout on four crypto books worsens by 0.7 to 1.2 bp at 25 ms and then flattens; EUR/USD stays nearly flat.">
</picture>

Bitstamp order-level data, 13 held-out days; a quoter that joins the best price, filled only by trades through its
price. Standard errors are 0.22 bp or less; the numbers, method and caveats are in [docs/RESULTS.md](docs/RESULTS.md).

Slower bots get worse fills: the price moves against them more in the second after each trade (the *1 s markout*).
Most of the damage is done by 25 ms. Compared with 1 ms, quoting at the best
price from 25 ms away worsens the 1 s markout by 0.7–1.2 bp on four crypto books. On EUR/USD, the
control, it is nearly flat.

## Use it

**Your data.** Convert it to the [event format](docs/EVENT-FORMAT.md) (JSON Lines, one market per file), then:

```sh
cargo run --release --bin race -- inside:0.5@10 join@1 day1.jsonl.gz day2.jsonl.gz
```

With several files, results are means per file ± standard error. Bots see each other's quotes only on order-level (L3)
data. Set `--size` and `--requote` for your market; `--round-robin` races every pair, and `--help` lists the rest.
Each race ends with a table of who got the money: the bots, the takers who hit them and the exchange (`--fee-bps`,
`--taker-fee-bps`).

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
