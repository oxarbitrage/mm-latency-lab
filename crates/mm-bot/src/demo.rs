//! A synthetic order-level market, so the tools run without any recorded data.
//!
//! It is a toy, not a model of a real venue: a fair value that drifts and sometimes
//! jumps, a three-level book that follows it at once, small random takers, and takers
//! that arrive 1–60 ms after a jump and trade at the new price, through any quote that
//! has not moved yet. Results on it show how the tool works and nothing about real markets.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use book_feed::{Event, OrderEvent, OrderId, Px, RestingOrder, Side};

/// Price of one tick.
pub const TICK: f64 = 0.01;
/// Size of one lot.
pub const LOT: f64 = 0.001;

const MS: u64 = 1_000_000;
/// Distance of each book level from fair value, ticks, and its size, lots.
const LEVELS: [(Px, u64); 3] = [(10, 100), (16, 200), (25, 400)];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in `lo..=hi`.
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
    /// Exponential waiting time with the given mean, ns.
    fn wait(&mut self, mean_ns: u64) -> u64 {
        let u = (self.next() >> 11) as f64 / (1u64 << 53) as f64;
        (-(1.0 - u).ln() * mean_ns as f64) as u64 + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Fair,
    Noise,
    /// A taker chasing a jump; `true` buys.
    Chase(bool),
}

struct Market {
    fair: Px,
    next_id: OrderId,
    /// Resting orders per side (bids, asks), best first: id, price, lots.
    book: [[(OrderId, Px, u64); 3]; 2],
    out: Vec<(u64, Event)>,
}

impl Market {
    fn target(&self, side: usize, level: usize) -> Px {
        let off = LEVELS[level].0;
        if side == 0 {
            self.fair - off
        } else {
            self.fair + off
        }
    }

    fn replace(&mut self, t: u64, side: usize, level: usize) {
        let (old, _, left) = self.book[side][level];
        if left > 0 {
            self.out
                .push((t, Event::Order(OrderEvent::Delete { id: old })));
        }
        let (id, px, qty) = (self.next_id, self.target(side, level), LEVELS[level].1);
        self.next_id += 1;
        self.book[side][level] = (id, px, qty);
        let side = [Side::Bid, Side::Ask][side];
        self.out
            .push((t, Event::Order(OrderEvent::Add { id, side, px, qty })));
    }

    fn move_fair(&mut self, t: u64, by: Px) {
        self.fair += by;
        // the side that moves away goes first, so the book never crosses
        let first = usize::from(by > 0);
        for side in [first, 1 - first] {
            for level in 0..LEVELS.len() {
                self.replace(t, side, level);
            }
        }
    }

    fn take(&mut self, t: u64, buy: bool, mut qty: u64) {
        let side = usize::from(buy);
        for level in 0..LEVELS.len() {
            let (id, px, left) = self.book[side][level];
            let q = qty.min(left);
            if q == 0 {
                break;
            }
            qty -= q;
            self.out.push((
                t,
                Event::Trade {
                    px,
                    qty: q,
                    taker: Some(if buy { Side::Bid } else { Side::Ask }),
                    maker_order: Some(id),
                    taker_order: None,
                },
            ));
            self.book[side][level].2 = left - q;
            let ev = if q == left {
                OrderEvent::Delete { id }
            } else {
                OrderEvent::Modify {
                    id,
                    px,
                    qty: left - q,
                }
            };
            self.out.push((t, Event::Order(ev)));
        }
        for level in 0..LEVELS.len() {
            if self.book[side][level].2 == 0 {
                self.replace(t, side, level);
            }
        }
    }
}

/// `seconds` of the synthetic market, as `(time in ns, event)` in time order. The same
/// seed always gives the same market.
pub fn market(seed: u64, seconds: u64) -> Vec<(u64, Event)> {
    let mut rng = Rng(seed);
    let mut m = Market {
        fair: 100_000,
        next_id: 1,
        book: [[(0, 0, 0); 3]; 2],
        out: Vec::new(),
    };
    for side in 0..2 {
        for (level, &(_, qty)) in LEVELS.iter().enumerate() {
            m.book[side][level] = (m.next_id, m.target(side, level), qty);
            m.next_id += 1;
        }
    }
    let image = |s: &[(OrderId, Px, u64); 3]| {
        s.iter()
            .map(|&(id, px, qty)| RestingOrder { id, px, qty })
            .collect()
    };
    let snap = Event::OrderSnapshot {
        bids: image(&m.book[0]),
        asks: image(&m.book[1]),
    };
    m.out.push((0, snap));

    let mut todo = BinaryHeap::from([
        Reverse((rng.wait(50 * MS), Step::Fair)),
        Reverse((rng.wait(1_000 * MS), Step::Noise)),
    ]);
    while let Some(Reverse((t, step))) = todo.pop() {
        if t > seconds * 1_000 * MS {
            break;
        }
        match step {
            Step::Fair => {
                let up = rng.range(0, 1) == 1;
                let jump = rng.range(1, 100) == 1;
                let by = if jump {
                    rng.range(15, 40)
                } else {
                    rng.range(0, 3)
                };
                if by > 0 {
                    m.move_fair(t, if up { by } else { -by });
                }
                if jump {
                    let at = t + rng.range(1, 60) as u64 * MS;
                    todo.push(Reverse((at, Step::Chase(up))));
                }
                todo.push(Reverse((t + rng.wait(50 * MS), Step::Fair)));
            }
            Step::Noise => {
                let buy = rng.range(0, 1) == 1;
                let qty = rng.range(5, 150) as u64;
                m.take(t, buy, qty);
                todo.push(Reverse((t + rng.wait(1_000 * MS), Step::Noise)));
            }
            Step::Chase(buy) => {
                let qty = rng.range(20, 80) as u64;
                m.take(t, buy, qty);
            }
        }
    }
    m.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use book_feed::{Applied, Feed};

    #[test]
    fn the_demo_market_is_consistent_and_repeatable() {
        let a = market(1, 120);
        assert_eq!(a, market(1, 120));
        assert_ne!(a, market(2, 120));
        let mut f = Feed::new();
        let (mut last, mut trades) = (0, 0);
        for (t, e) in &a {
            assert!(*t >= last);
            last = *t;
            trades += u32::from(matches!(e, Event::Trade { .. }));
            assert!(!matches!(f.apply(e), Applied::Anomaly(_)), "{e:?}");
            let b = f.book().unwrap();
            if let (Some(bid), Some(ask)) = (b.best_bid(), b.best_ask()) {
                assert!(bid.0 < ask.0, "crossed at {t}");
            }
        }
        assert!(trades > 60);
    }
}
