//! Market-making strategies for `matching-sim`, and their calibration.
//!
//! - [`AvellanedaStoikov`]: quotes around a reservation price shifted against inventory,
//!   with the Avellaneda–Stoikov (2008) spread, in its constant-horizon form.
//! - [`FixedSpread`]: a baseline that joins the touch or quotes a fixed distance from mid.
//! - [`Inside`]: steps one tick inside the best price, down to a floor.
//! - [`race`]: strategies against each other on one venue, each with its own latency
//!   (also the `race` command); [`demo`]: a synthetic market to try it on.
//! - [`money`]: who gets the money in the recorded trades: makers, takers or the exchange.
//! - [`Calibrator`]: estimates σ² (mid variance per second) and the trade-arrival decay
//!   `k` (λ(δ) = A·e^(−kδ)) from replayed events.
//!
//! Units: prices in ticks, time in seconds, inventory `q` in order sizes. So σ² is in
//! ticks²/s, `k` and `γ` in 1/ticks.

use book_feed::{Book, Event, Feed, Side};
use matching_sim::{Action, Fill, OpenOrder, Strategy};

pub mod demo;
pub mod money;
pub mod race;

/// Avellaneda–Stoikov parameters.
#[derive(Debug, Clone, Copy)]
pub struct AsParams {
    /// Risk aversion γ, 1/ticks.
    pub gamma: f64,
    /// Mid variance σ², ticks²/s.
    pub sigma2: f64,
    /// Trade-arrival decay k, 1/ticks.
    pub k: f64,
    /// Horizon τ, seconds (the constant-horizon form uses a fixed T − t).
    pub tau_s: f64,
    /// Order size, lots.
    pub size: u64,
    /// Inventory limit in order sizes: no more quotes on the side that would exceed it.
    pub q_max: i64,
    /// Keep a resting quote while it is within this many ticks of its target.
    pub requote_ticks: i64,
}

impl AsParams {
    /// Inventory shift of the reservation price per order size of inventory, ticks.
    pub fn skew(&self) -> f64 {
        self.gamma * self.sigma2 * self.tau_s
    }

    /// Total optimal spread, ticks.
    pub fn spread(&self) -> f64 {
        self.skew() + (2.0 / self.gamma) * (1.0 + self.gamma / self.k).ln()
    }
}

/// Quote placement shared by the strategies, for your own ones too: given a target price
/// per side (`None` = no quote), keep one order of `size` lots per side within `requote`
/// ticks of it, and cancel the rest.
pub fn manage(
    targets: [(Side, Option<i64>); 2],
    size: u64,
    requote: i64,
    orders: &[OpenOrder],
) -> Vec<Action> {
    let mut out = Vec::new();
    for (side, target) in targets {
        let mut kept = false;
        for o in orders.iter().filter(|o| o.side == side && !o.cancelling) {
            let ok = target.is_some_and(|t| (o.px - t).abs() <= requote);
            if ok && !kept {
                kept = true;
            } else {
                out.push(Action::Cancel(o.id));
            }
        }
        let busy = orders
            .iter()
            .any(|o| o.side == side && (o.cancelling || !o.live));
        if let (false, false, Some(px)) = (kept, busy, target) {
            out.push(Action::Place {
                side,
                px,
                qty: size,
            });
        }
    }
    out
}

/// Cancel every open order, e.g. while the book is unknown.
pub fn cancel_all(orders: &[OpenOrder]) -> Vec<Action> {
    orders
        .iter()
        .filter(|o| !o.cancelling)
        .map(|o| Action::Cancel(o.id))
        .collect()
}

fn signed(f: &Fill) -> i64 {
    match f.side {
        Side::Bid => f.qty as i64,
        Side::Ask => -(f.qty as i64),
    }
}

/// The Avellaneda–Stoikov quoter.
#[derive(Debug, Clone)]
pub struct AvellanedaStoikov {
    /// Parameters.
    pub p: AsParams,
    /// Inventory as the strategy knows it (from delivered fills), lots.
    pub inventory: i64,
}

impl AvellanedaStoikov {
    /// A new quoter, flat.
    pub fn new(p: AsParams) -> Self {
        Self { p, inventory: 0 }
    }

    /// `(bid, ask)` targets for a book, before inventory limits.
    pub fn quotes(&self, book: &Book) -> Option<(i64, i64)> {
        let (b, _) = book.best_bid()?;
        let (a, _) = book.best_ask()?;
        if b >= a {
            return None;
        }
        let mid = (a + b) as f64 / 2.0;
        let q = self.inventory as f64 / self.p.size as f64;
        let r = mid - q * self.p.skew();
        let half = self.p.spread() / 2.0;
        let bid = ((r - half).floor() as i64).min(a - 1);
        let ask = ((r + half).ceil() as i64).max(b + 1);
        Some((bid, ask))
    }
}

impl Strategy for AvellanedaStoikov {
    fn on_market(&mut self, _now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        let Some((bid, ask)) = book.and_then(|b| self.quotes(b)) else {
            return cancel_all(orders);
        };
        let q = self.inventory / self.p.size as i64;
        let bid = (q < self.p.q_max).then_some(bid);
        let ask = (q > -self.p.q_max).then_some(ask);
        manage(
            [(Side::Bid, bid), (Side::Ask, ask)],
            self.p.size,
            self.p.requote_ticks,
            orders,
        )
    }

    fn on_fill(&mut self, f: &Fill) {
        self.inventory += signed(f);
    }
}

/// Fixed-spread baseline: joins the best bid and ask (`off_bps = None`), or quotes
/// `off_bps` from mid, never crossing.
#[derive(Debug, Clone)]
pub struct FixedSpread {
    /// Distance from mid in bps; `None` joins the touch.
    pub off_bps: Option<f64>,
    /// Order size, lots.
    pub size: u64,
    /// Inventory limit in order sizes.
    pub q_max: i64,
    /// Keep a resting quote while it is within this many ticks of its target.
    pub requote_ticks: i64,
    /// Inventory as the strategy knows it, lots.
    pub inventory: i64,
}

impl Strategy for FixedSpread {
    fn on_market(&mut self, _now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        let Some(book) = book else {
            return cancel_all(orders);
        };
        let (Some((b, _)), Some((a, _))) = (book.best_bid(), book.best_ask()) else {
            return cancel_all(orders);
        };
        if b >= a {
            return cancel_all(orders);
        }
        let (bid, ask) = match self.off_bps {
            None => (b, a),
            Some(off) => {
                let mid = (a + b) as f64 / 2.0;
                (
                    ((mid * (1.0 - off / 1e4)).floor() as i64).min(a - 1),
                    ((mid * (1.0 + off / 1e4)).ceil() as i64).max(b + 1),
                )
            }
        };
        let q = self.inventory / self.size as i64;
        manage(
            [
                (Side::Bid, (q < self.q_max).then_some(bid)),
                (Side::Ask, (q > -self.q_max).then_some(ask)),
            ],
            self.size,
            self.requote_ticks,
            orders,
        )
    }

    fn on_fill(&mut self, f: &Fill) {
        self.inventory += signed(f);
    }
}

/// Steps one tick inside the best price it sees (its own orders are not in its view),
/// but never closer to mid than `floor_bps`. With a joint book
/// (`Config::show_agents`) it reacts to the other agents' quotes too, so two of them bid
/// against each other down to the floor.
#[derive(Debug, Clone)]
pub struct Inside {
    /// Minimum distance from mid, bps.
    pub floor_bps: f64,
    /// Order size, lots.
    pub size: u64,
    /// Inventory limit in order sizes.
    pub q_max: i64,
    /// Inventory as the strategy knows it, lots.
    pub inventory: i64,
}

impl Inside {
    /// Target bid and ask for a book, or `None` if it has no two-sided, uncrossed touch.
    pub fn quotes(&self, book: &Book) -> Option<(i64, i64)> {
        let (b, _) = book.best_bid()?;
        let (a, _) = book.best_ask()?;
        if b >= a {
            return None;
        }
        let mid = (a + b) as f64 / 2.0;
        let bid_cap = (mid * (1.0 - self.floor_bps / 1e4)).floor() as i64;
        let ask_cap = (mid * (1.0 + self.floor_bps / 1e4)).ceil() as i64;
        Some((
            (b + 1).min(bid_cap).min(a - 1),
            (a - 1).max(ask_cap).max(b + 1),
        ))
    }
}

impl Strategy for Inside {
    fn on_market(&mut self, _now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        let Some((bid, ask)) = book.and_then(|b| self.quotes(b)) else {
            return cancel_all(orders);
        };
        let q = self.inventory / self.size as i64;
        manage(
            [
                (Side::Bid, (q < self.q_max).then_some(bid)),
                (Side::Ask, (q > -self.q_max).then_some(ask)),
            ],
            self.size,
            0,
            orders,
        )
    }

    fn on_fill(&mut self, f: &Fill) {
        self.inventory += signed(f);
    }
}

/// Estimates σ² and the trade-arrival curve from a replay.
#[derive(Debug, Default)]
pub struct Calibrator {
    feed: Feed,
    next_sample: Option<u64>,
    last_mid: Option<f64>,
    sum_sq: f64,
    samples: u64,
    depths: Vec<f64>,
    first: Option<u64>,
    last: u64,
}

/// Calibration result.
#[derive(Debug, Clone, Copy)]
pub struct Calibration {
    /// Mid variance, ticks²/s.
    pub sigma2: f64,
    /// Trade-arrival decay, 1/ticks.
    pub k: f64,
    /// Trade-arrival rate at δ = 0, trades/s.
    pub a: f64,
    /// Median trade distance from mid, ticks.
    pub median_depth: f64,
    /// Trades used.
    pub trades: usize,
    /// Hours replayed.
    pub hours: f64,
}

impl Calibrator {
    /// A new calibrator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one event at time `t` (ns, non-decreasing).
    pub fn step(&mut self, t: u64, e: &Event) {
        self.first.get_or_insert(t);
        self.last = t;
        let mid = self.feed.book().and_then(|b| {
            let (bp, _) = b.best_bid()?;
            let (ap, _) = b.best_ask()?;
            (bp < ap).then_some((bp + ap) as f64 / 2.0)
        });
        if let (
            Event::Trade {
                px,
                taker: Some(side),
                ..
            },
            Some(m),
        ) = (e, mid)
        {
            let d = match side {
                Side::Bid => *px as f64 - m,
                Side::Ask => m - *px as f64,
            };
            self.depths.push(d.max(0.0));
        }
        self.feed.apply(e);
        // one mid sample per second of replay time
        let due = *self.next_sample.get_or_insert(t);
        if t >= due {
            if let Some(m) = mid {
                if let Some(prev) = self.last_mid {
                    let steps = ((t - due) / 1_000_000_000 + 1) as f64;
                    self.sum_sq += (m - prev).powi(2) / steps;
                    self.samples += 1;
                }
                self.last_mid = Some(m);
            } else {
                self.last_mid = None;
            }
            self.next_sample = Some(due + 1_000_000_000 * ((t - due) / 1_000_000_000 + 1));
        }
    }

    /// Fit: σ² from per-second mid changes; ln N(δ) = ln(A·T) − kδ by least squares over
    /// the depth range between the 10th and 95th percentiles.
    pub fn finish(mut self) -> Option<Calibration> {
        let secs = (self.last - self.first?) as f64 / 1e9;
        if self.samples < 10 || self.depths.len() < 100 || secs <= 0.0 {
            return None;
        }
        self.depths.sort_by(f64::total_cmp);
        let n = self.depths.len();
        let pct = |p: f64| self.depths[((n - 1) as f64 * p) as usize];
        let (lo, hi) = (pct(0.10), pct(0.95));
        let steps = 20;
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        for i in 0..=steps {
            let d = lo + (hi - lo) * i as f64 / steps as f64;
            let count = n - self.depths.partition_point(|x| *x < d);
            if count >= 30 {
                xs.push(d);
                ys.push((count as f64).ln());
            }
        }
        if xs.len() < 3 {
            return None;
        }
        let m = xs.len() as f64;
        let (mx, my) = (xs.iter().sum::<f64>() / m, ys.iter().sum::<f64>() / m);
        let sxy: f64 = xs.iter().zip(&ys).map(|(x, y)| (x - mx) * (y - my)).sum();
        let sxx: f64 = xs.iter().map(|x| (x - mx).powi(2)).sum();
        let slope = sxy / sxx;
        let intercept = my - slope * mx;
        Some(Calibration {
            sigma2: self.sum_sq / self.samples as f64,
            k: -slope,
            a: intercept.exp() / secs,
            median_depth: pct(0.5),
            trades: n,
            hours: secs / 3600.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use book_feed::RestingOrder;

    fn params() -> AsParams {
        AsParams {
            gamma: 0.01,
            sigma2: 100.0,
            k: 0.05,
            tau_s: 10.0,
            size: 10,
            q_max: 3,
            requote_ticks: 2,
        }
    }

    fn book(bid: i64, ask: i64) -> Feed {
        let mut f = Feed::new();
        f.apply(&Event::OrderSnapshot {
            bids: vec![RestingOrder {
                id: 1,
                px: bid,
                qty: 5,
            }],
            asks: vec![RestingOrder {
                id: 2,
                px: ask,
                qty: 5,
            }],
        });
        f
    }

    #[test]
    fn as_spread_and_skew_formulas() {
        let p = params();
        assert!((p.skew() - 10.0).abs() < 1e-12);
        let expected = 10.0 + 200.0 * (1.0f64 + 0.2).ln();
        assert!((p.spread() - expected).abs() < 1e-9);
    }

    #[test]
    fn as_quotes_shift_against_inventory() {
        let f = book(900, 1100);
        let mut s = AvellanedaStoikov::new(params());
        let (b0, a0) = s.quotes(f.book().unwrap()).unwrap();
        assert!(b0 < 1000 && a0 > 1000);
        assert_eq!(1000 - b0, a0 - 1000);
        s.inventory = 20; // long two sizes: both quotes move down by 2 × skew
        let (b1, a1) = s.quotes(f.book().unwrap()).unwrap();
        assert_eq!((b0 - b1, a0 - a1), (20, 20));
    }

    #[test]
    fn as_never_crosses_and_respects_limits() {
        let f = book(999, 1001);
        let mut s = AvellanedaStoikov::new(AsParams {
            gamma: 10.0,
            sigma2: 1.0,
            k: 1000.0,
            tau_s: 0.001,
            ..params()
        });
        let (b, a) = s.quotes(f.book().unwrap()).unwrap();
        assert!(b <= 1000 && a >= 1000 && b < a);
        s.inventory = 30; // at q_max: no bid
        let acts = s.on_market(0, f.book(), &[]);
        assert!(acts.iter().all(|a| matches!(
            a,
            Action::Place {
                side: Side::Ask,
                ..
            }
        )));
    }

    #[test]
    fn calibrator_recovers_variance_and_decay() {
        // mid steps ±10 ticks every second; trades at depth d with frequency ∝ e^{-0.1 d}
        let mut c = Calibrator::new();
        let mut t = 0u64;
        let mut mid = 10_000i64;
        let mut seed = 12345u64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 1_000_000) as f64 / 1e6
        };
        for i in 0..4000 {
            let up = rnd() < 0.5;
            mid += if up { 10 } else { -10 };
            c.step(t, &{
                let f = book(mid - 50, mid + 50);
                let b = f.book().unwrap();
                Event::OrderSnapshot {
                    bids: vec![RestingOrder {
                        id: 1,
                        px: b.best_bid().unwrap().0,
                        qty: 5,
                    }],
                    asks: vec![RestingOrder {
                        id: 2,
                        px: b.best_ask().unwrap().0,
                        qty: 5,
                    }],
                }
            });
            // exponential depth with mean 10 ticks (k = 0.1)
            let d = (-10.0 * (1.0 - rnd()).ln()).round() as i64;
            let side = if i % 2 == 0 { Side::Bid } else { Side::Ask };
            let px = if side == Side::Bid { mid + d } else { mid - d };
            c.step(
                t + 1,
                &Event::Trade {
                    px,
                    qty: 1,
                    taker: Some(side),
                    maker_order: None,
                    taker_order: None,
                },
            );
            t += 1_000_000_000;
        }
        let cal = c.finish().unwrap();
        assert!((cal.sigma2 - 100.0).abs() < 1e-9, "{}", cal.sigma2);
        assert!((cal.k - 0.1).abs() < 0.015, "{}", cal.k);
    }

    #[test]
    fn inside_steps_one_tick_in_but_not_past_the_floor() {
        let mut f = Feed::new();
        f.apply(&Event::Snapshot {
            seq: None,
            depth: None,
            bids: vec![(9_990, 1)],
            asks: vec![(10_010, 1)],
        });
        let s = Inside {
            floor_bps: 5.0,
            size: 1,
            q_max: 5,
            inventory: 0,
        };
        // mid 10,000: one tick inside is 9,991 / 10,009, inside the 5 bp floor (9,995 / 10,005)
        assert_eq!(s.quotes(f.book().unwrap()), Some((9_991, 10_009)));
        let tight = Inside {
            floor_bps: 9.5,
            ..s
        };
        // the floor binds: 10,000 × (1 ∓ 9.5 bp) = 9,990.5 / 10,009.5 → 9,990 / 10,010
        assert_eq!(tight.quotes(f.book().unwrap()), Some((9_990, 10_010)));
    }
}
