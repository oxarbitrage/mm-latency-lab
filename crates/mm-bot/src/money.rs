//! Who gets the money: each trade split between the maker, the taker and the exchange.
//!
//! Before fees a trade is zero-sum at any horizon: what the maker gains against the mid,
//! the taker loses. [`Trades`] measures this for the recorded trades of one file (no
//! bots). Method: `docs/MONEY.md`.

use std::collections::VecDeque;

use book_feed::{Book, Event, Feed, Side};

/// Horizons, ns: 1, 10 and 60 s.
pub const HORIZONS_NS: [u64; 3] = [1_000_000_000, 10_000_000_000, 60_000_000_000];

/// The makers' side of one file's recorded trades. Money is in quote currency; the
/// takers' side is the negative of each amount.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Split {
    /// Trades measured at all three horizons.
    pub used: u64,
    /// Their traded value.
    pub value: f64,
    /// Half-spread the makers earned at the trade, against the mid before it.
    pub half_spread: f64,
    /// Makers' gain per horizon, at the first valid mid at or after it.
    pub maker: [f64; 3],
    /// The same at the last valid mid at or before the horizon (a check).
    pub maker_prevailing: [f64; 3],
    /// Left out: the taker's side is unknown.
    pub no_side: u64,
    /// Left out: no two-sided, uncrossed book just before the trade.
    pub no_mid: u64,
    /// Left out: a horizon runs past the end of the file or across a recording gap.
    pub no_horizon: u64,
    /// Traded value of all the trades left out.
    pub left_out_value: f64,
}

struct Open {
    t: u64,
    /// +1 if the maker bought, −1 if it sold.
    sign: f64,
    px: f64,
    qty: f64,
    before: f64,
    first_after: [Option<f64>; 3],
    prevailing: [Option<f64>; 3],
}

/// Measures the recorded trades. Feed it every event in venue-time order.
#[derive(Default)]
pub struct Trades {
    tick: f64,
    lot: f64,
    feed: Feed,
    now: Option<u64>,
    /// Valid mid of the book as it stood before the current timestamp.
    before: Option<f64>,
    last_valid: Option<f64>,
    open: VecDeque<Open>,
    out: Split,
}

fn mid(book: Option<&Book>) -> Option<f64> {
    let b = book?;
    let (bid, ask) = (b.best_bid()?.0, b.best_ask()?.0);
    (bid < ask).then_some((bid + ask) as f64 / 2.0)
}

impl Trades {
    /// For a market with this tick and lot size.
    pub fn new(tick: f64, lot: f64) -> Self {
        Self {
            tick,
            lot,
            ..Self::default()
        }
    }

    /// Process one event.
    pub fn step(&mut self, t: u64, event: &Event) {
        if self.now != Some(t) {
            self.now = Some(t);
            self.before = mid(self.feed.book());
            for o in &mut self.open {
                for (p, h) in o.prevailing.iter_mut().zip(HORIZONS_NS) {
                    if p.is_none() && o.t + h < t {
                        *p = self.last_valid;
                    }
                }
            }
            self.settle();
        }
        match event {
            Event::Trade { px, qty, taker, .. } => self.trade(t, *px as f64, *qty as f64, *taker),
            Event::Reset => {
                // prices across the gap are unknown
                for o in std::mem::take(&mut self.open) {
                    self.leave_out(o.px, o.qty);
                    self.out.no_horizon += 1;
                }
                self.last_valid = None;
            }
            _ => {}
        }
        self.feed.apply(event);
        let Some(m) = mid(self.feed.book()) else {
            return;
        };
        self.last_valid = Some(m);
        for o in &mut self.open {
            for (f, h) in o.first_after.iter_mut().zip(HORIZONS_NS) {
                if f.is_none() && o.t + h <= t {
                    *f = Some(m);
                }
            }
        }
    }

    fn trade(&mut self, t: u64, px: f64, qty: f64, taker: Option<Side>) {
        let Some(taker) = taker else {
            self.out.no_side += 1;
            return self.leave_out(px, qty);
        };
        let Some(before) = self.before else {
            self.out.no_mid += 1;
            return self.leave_out(px, qty);
        };
        self.open.push_back(Open {
            t,
            sign: if taker == Side::Ask { 1.0 } else { -1.0 },
            px,
            qty,
            before,
            first_after: [None; 3],
            prevailing: [None; 3],
        });
    }

    fn leave_out(&mut self, px: f64, qty: f64) {
        self.out.left_out_value += px * self.tick * qty * self.lot;
    }

    /// Book the oldest trades once every horizon is known.
    fn settle(&mut self) {
        let done = |x: &[Option<f64>; 3]| x.iter().all(Option::is_some);
        while self
            .open
            .front()
            .is_some_and(|o| done(&o.first_after) && done(&o.prevailing))
        {
            let o = self.open.pop_front().expect("checked");
            let size = o.qty * self.lot;
            let gain = |m: f64, from: f64| o.sign * (m - from) * self.tick * size;
            self.out.used += 1;
            self.out.value += o.px * self.tick * size;
            self.out.half_spread += gain(o.before, o.px);
            for k in 0..3 {
                self.out.maker[k] += gain(o.first_after[k].expect("done"), o.px);
                self.out.maker_prevailing[k] += gain(o.prevailing[k].expect("done"), o.px);
            }
        }
    }

    /// End of the file.
    pub fn finish(mut self) -> Split {
        self.settle();
        for o in std::mem::take(&mut self.open) {
            self.leave_out(o.px, o.qty);
            self.out.no_horizon += 1;
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use book_feed::{OrderEvent, RestingOrder};

    const S: u64 = 1_000_000_000;

    fn book(bid: i64, ask: i64) -> Event {
        let o = |id, px| RestingOrder { id, px, qty: 5 };
        Event::OrderSnapshot {
            bids: vec![o(1, bid)],
            asks: vec![o(2, ask)],
        }
    }

    fn trade(px: i64, qty: u64, taker: Option<Side>) -> Event {
        Event::Trade {
            px,
            qty,
            taker,
            maker_order: None,
            taker_order: None,
        }
    }

    fn run(events: &[(u64, Event)]) -> Split {
        let mut m = Trades::new(1.0, 1.0);
        for (t, e) in events {
            m.step(*t, e);
        }
        m.finish()
    }

    #[test]
    fn splits_the_makers_side_into_half_spread_and_price_move() {
        // mid 100; a taker buys 2 at 101; the mid is 103 after 1 s, 100 after 10 s, 99 after 60 s
        let r = run(&[
            (0, book(99, 101)),
            (S, trade(101, 2, Some(Side::Bid))),
            (2 * S, book(102, 104)),
            (11 * S, book(99, 101)),
            (61 * S, book(98, 100)),
            (62 * S, book(98, 100)),
        ]);
        assert_eq!((r.used, r.value), (1, 202.0));
        assert_eq!(r.half_spread, 2.0);
        // the maker sold at 101
        assert_eq!(r.maker, [-4.0, 2.0, 4.0]);
        assert_eq!(r.maker_prevailing, r.maker);
    }

    #[test]
    fn the_mid_before_ignores_the_trades_own_millisecond() {
        // the taker order shows up in the book and crosses it, in the trade's own timestamp
        let cross = Event::Order(OrderEvent::Add {
            id: 9,
            side: Side::Ask,
            px: 99,
            qty: 1,
        });
        let r = run(&[
            (0, book(99, 101)),
            (S, cross),
            (S, trade(99, 1, Some(Side::Ask))),
            (S, book(97, 101)),
            (100 * S, book(97, 101)),
            (101 * S, book(97, 101)),
        ]);
        assert_eq!((r.used, r.half_spread), (1, 1.0));
        // the maker bought at 99 and the mid stays at 99
        assert_eq!(r.maker, [0.0; 3]);
    }

    #[test]
    fn the_two_mid_rules_differ_when_the_book_is_quiet() {
        let r = run(&[
            (0, book(99, 101)),
            (S, trade(99, 1, Some(Side::Ask))),
            (100 * S, book(109, 111)),
            (101 * S, book(109, 111)),
        ]);
        assert_eq!(r.maker, [11.0; 3]);
        assert_eq!(r.maker_prevailing, [1.0; 3]);
    }

    #[test]
    fn left_out_trades_are_counted_by_reason() {
        let r = run(&[
            (0, trade(100, 1, Some(Side::Bid))), // no book yet
            (S, book(99, 101)),
            (2 * S, trade(101, 1, None)),            // no side
            (3 * S, trade(101, 1, Some(Side::Bid))), // a gap follows within 60 s
            (5 * S, Event::Reset),
            (6 * S, book(99, 101)),
            (7 * S, trade(99, 1, Some(Side::Ask))), // the file ends
            (20 * S, book(99, 101)),
        ]);
        assert_eq!((r.used, r.no_mid, r.no_side, r.no_horizon), (0, 1, 1, 2));
        assert_eq!(r.left_out_value, 401.0);
    }
}
