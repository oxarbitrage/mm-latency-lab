//! Simulated exchange: replay recorded market data and fill a strategy's orders under a
//! queue model.
//!
//! The replay clock is whatever time the caller passes to [`Sim::step`]: the venue's own
//! timestamps for latency work (see `event_log::VenueClock`), or local receive times. The
//! venue applies each event at its time. The strategy sees it, through its own copy of
//! the book, [`Config::feed_latency_ns`] later, and its places and cancels reach the venue
//! [`Config::order_latency_ns`] after it sends them; fills reach the strategy with the
//! feed latency too. Our orders never change the recorded book (no market impact): fills
//! are counterfactual. Simplification: the strategy's list of open orders is the venue's
//! current one (acks are not delayed).
//!
//! Two fill models ([`FillModel`]):
//!
//! - **Pessimistic** (the research verdict's model): an order fills only on a trade
//!   strictly *through* its price.
//! - **Queue** (order-level data only): on arrival, the order queues behind exactly the
//!   orders resting at its price. A trade at our price fills us once its maker is not one
//!   of those orders. An ahead order that leaves the book (cancel, fill, loss of priority)
//!   stops blocking us; its fill can still be reported just after its delete (venues don't
//!   order their trade and order channels with each other), so it stays "ahead" for
//!   [`Config::ahead_grace_ns`]. Trades through our price fill us as in the pessimistic
//!   model. On a level-only book this model falls back to pessimistic.
//!
//! Orders are post-only: one that would cross the book on arrival is rejected.

use std::collections::{HashMap, HashSet, VecDeque};

use book_feed::{Book, Event, Feed, OrderEvent, OrderId, Px, Qty, Side};

/// Which fill rule to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillModel {
    /// Fill only on trades strictly through our price.
    Pessimistic,
    /// Exact queue position on order-level data (pessimistic on level data).
    Queue,
}

/// Simulation settings.
#[derive(Debug, Clone)]
pub struct Config {
    /// Fill rule.
    pub model: FillModel,
    /// Strategy → venue delay for places and cancels, ns.
    pub order_latency_ns: u64,
    /// Venue → strategy delay for market data and fills, ns.
    pub feed_latency_ns: u64,
    /// How long a removed ahead order still blocks fills at our price, ns.
    pub ahead_grace_ns: u64,
    /// Maker fee in basis points of notional (negative = rebate).
    pub maker_fee_bps: f64,
    /// Price of one tick in quote currency.
    pub tick: f64,
    /// Size of one lot in base currency.
    pub lot: f64,
    /// Markout horizons, ns.
    pub markout_ns: Vec<u64>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: FillModel::Pessimistic,
            order_latency_ns: 0,
            feed_latency_ns: 0,
            ahead_grace_ns: 100_000_000,
            maker_fee_bps: 0.0,
            tick: 1.0,
            lot: 1.0,
            markout_ns: vec![1_000_000_000, 10_000_000_000, 60_000_000_000],
        }
    }
}

/// Our order id.
pub type OurId = u64;

/// What a strategy asks the venue to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Place a post-only limit order.
    Place {
        /// Side.
        side: Side,
        /// Price (ticks).
        px: Px,
        /// Quantity (lots).
        qty: Qty,
    },
    /// Cancel one of our orders.
    Cancel(OurId),
}

/// One of our orders as the strategy sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenOrder {
    /// Our id.
    pub id: OurId,
    /// Side.
    pub side: Side,
    /// Price.
    pub px: Px,
    /// Quantity not yet filled.
    pub left: Qty,
    /// Whether it has reached the venue (else it's still in flight).
    pub live: bool,
    /// Whether a cancel for it has been sent.
    pub cancelling: bool,
}

/// A fill of one of our orders.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fill {
    /// Time (replay clock), ns.
    pub t: u64,
    /// Our id.
    pub id: OurId,
    /// Side of our order.
    pub side: Side,
    /// Fill price (our limit price).
    pub px: Px,
    /// Filled quantity.
    pub qty: Qty,
    /// Fee paid in quote currency (negative = rebate).
    pub fee: f64,
    /// Mid at the fill, ticks (if the book was synced).
    pub mid: Option<f64>,
}

/// A trading strategy driven by the simulator.
pub trait Strategy {
    /// Called after every market event. `book` is `None` while the feed is unsynced.
    fn on_market(&mut self, now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action>;
    /// Called on each of our fills.
    fn on_fill(&mut self, _fill: &Fill) {}
}

/// Totals for a run.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Events replayed.
    pub events: u64,
    /// Orders placed (sent).
    pub placed: u64,
    /// Orders rejected because they would have crossed.
    pub rejected: u64,
    /// Cancels sent.
    pub cancels: u64,
    /// All fills.
    pub fills: Vec<Fill>,
    /// Position in lots (positive = long).
    pub inventory: i64,
    /// Cash in quote currency, after fees.
    pub cash: f64,
    /// Fees paid in quote currency.
    pub fees: f64,
    /// Last mid seen, ticks.
    pub last_mid: Option<f64>,
    /// Per horizon: (horizon ns, fills measured, summed markout in quote currency).
    pub markouts: Vec<(u64, u64, f64)>,
    /// Largest |inventory| reached, lots.
    pub max_abs_inventory: i64,
    /// Time integral of |inventory|, lot·ns.
    pub abs_inventory_ns: f64,
    /// First and last replay time seen.
    pub span: Option<(u64, u64)>,
}

impl Report {
    /// Cash plus inventory at the last mid, quote currency.
    pub fn pnl(&self, cfg: &Config) -> f64 {
        let inv = self.inventory as f64 * cfg.lot;
        self.cash + self.last_mid.map_or(0.0, |m| inv * m * cfg.tick)
    }

    /// Time-weighted mean |inventory|, base currency.
    pub fn mean_abs_inventory(&self, cfg: &Config) -> f64 {
        match self.span {
            Some((a, b)) if b > a => self.abs_inventory_ns / (b - a) as f64 * cfg.lot,
            _ => 0.0,
        }
    }

    /// Traded notional, quote currency.
    pub fn volume(&self, cfg: &Config) -> f64 {
        self.fills
            .iter()
            .map(|f| f.px as f64 * cfg.tick * f.qty as f64 * cfg.lot)
            .sum()
    }
}

#[derive(Debug, Clone)]
struct Ours {
    id: OurId,
    side: Side,
    px: Px,
    left: Qty,
    live: bool,
    cancelling: bool,
    ahead: HashSet<OrderId>,
    removed_ahead: HashMap<OrderId, u64>,
}

#[derive(Debug, Clone)]
enum ViewItem {
    Market(Event),
    Fill(Fill),
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    arrive: u64,
    action: Action,
    id: OurId,
}

/// The simulator. Feed it records in time order with [`Sim::step`], then take the
/// [`Report`] with [`Sim::finish`].
pub struct Sim<S> {
    cfg: Config,
    feed: Feed,
    view: Feed,
    view_queue: VecDeque<(u64, ViewItem)>,
    strategy: S,
    next_id: OurId,
    orders: Vec<Ours>,
    pending: VecDeque<Pending>,
    markout_queue: Vec<VecDeque<(u64, Side, Px, Qty)>>,
    report: Report,
}

/// The mid, ticks, only for a synced, uncrossed book: a crossed book (a taker order
/// shown just before it matches, or a stale order) has no meaningful mid.
fn mid(book: Option<&Book>) -> Option<f64> {
    let b = book?;
    let (bp, _) = b.best_bid()?;
    let (ap, _) = b.best_ask()?;
    (bp < ap).then_some((bp + ap) as f64 / 2.0)
}

/// For a trade at `px` with the taker on side `taker`: does it trade through our order
/// (strictly better than our price), and is it exactly at our price?
fn crosses(our: Side, our_px: Px, px: Px, taker: Option<Side>) -> (bool, bool) {
    // A trade can only fill our bid if the taker sold (and vice versa).
    if taker == Some(our) {
        return (false, false);
    }
    match our {
        Side::Bid => (px < our_px, px == our_px),
        Side::Ask => (px > our_px, px == our_px),
    }
}

impl<S: Strategy> Sim<S> {
    /// A new simulator.
    pub fn new(cfg: Config, strategy: S) -> Self {
        let report = Report {
            markouts: cfg.markout_ns.iter().map(|h| (*h, 0, 0.0)).collect(),
            ..Report::default()
        };
        Self {
            markout_queue: vec![VecDeque::new(); cfg.markout_ns.len()],
            cfg,
            feed: Feed::new(),
            view: Feed::new(),
            view_queue: VecDeque::new(),
            strategy,
            next_id: 1,
            orders: Vec::new(),
            pending: VecDeque::new(),
            report,
        }
    }

    /// The strategy, e.g. to read its state after a run.
    pub fn strategy(&self) -> &S {
        &self.strategy
    }

    /// Replay one record at time `t` (non-decreasing): first everything scheduled up to
    /// `t` (our orders reaching the venue, market data and fills reaching the strategy),
    /// then the venue applies the event and fills our orders.
    pub fn step(&mut self, t: u64, event: &Event) {
        self.report.events += 1;
        self.advance(t);
        match self.report.span {
            None => self.report.span = Some((t, t)),
            Some((a, last)) => {
                self.report.abs_inventory_ns +=
                    self.report.inventory.unsigned_abs() as f64 * t.saturating_sub(last) as f64;
                self.report.span = Some((a, t.max(last)));
            }
        }
        match event {
            Event::Trade {
                px,
                qty,
                taker,
                maker_order,
                ..
            } => self.on_trade(t, *px, *qty, *taker, *maker_order),
            Event::Order(ev) => self.track_ahead(t, ev),
            _ => {}
        }
        self.feed.apply(event);
        let m = mid(self.feed.book());
        if m.is_some() {
            self.report.last_mid = m;
        }
        self.settle_markouts(t, m);
        self.view_queue.push_back((
            t + self.cfg.feed_latency_ns,
            ViewItem::Market(event.clone()),
        ));
    }

    /// Process, in time order, our orders reaching the venue and market data / fills
    /// reaching the strategy, up to and including `t`. On a tie the venue side goes first.
    fn advance(&mut self, t: u64) {
        loop {
            let venue = self.pending.front().map(|p| p.arrive).filter(|a| *a <= t);
            let view = self.view_queue.front().map(|v| v.0).filter(|a| *a <= t);
            match (venue, view) {
                (Some(a), Some(v)) if a <= v => self.deliver_one(),
                (Some(_), None) => self.deliver_one(),
                (_, Some(v)) => {
                    let (_, item) = self.view_queue.pop_front().expect("checked");
                    match item {
                        ViewItem::Fill(f) => self.strategy.on_fill(&f),
                        ViewItem::Market(e) => {
                            self.view.apply(&e);
                            let orders: Vec<OpenOrder> = self
                                .orders
                                .iter()
                                .map(|o| OpenOrder {
                                    id: o.id,
                                    side: o.side,
                                    px: o.px,
                                    left: o.left,
                                    live: o.live,
                                    cancelling: o.cancelling,
                                })
                                .collect();
                            let actions = self.strategy.on_market(v, self.view.book(), &orders);
                            for action in actions {
                                self.send(v, action);
                            }
                        }
                    }
                }
                (None, None) => break,
            }
        }
    }

    /// Deliver everything still scheduled (in-flight orders, market data and fills not
    /// yet seen by the strategy).
    pub fn drain(&mut self) {
        self.advance(u64::MAX);
    }

    /// End the run and return the report.
    pub fn finish(mut self) -> Report {
        self.drain();
        self.report
    }

    fn send(&mut self, t: u64, action: Action) {
        let id = match action {
            Action::Place { side, px, qty } => {
                let id = self.next_id;
                self.next_id += 1;
                self.report.placed += 1;
                self.orders.push(Ours {
                    id,
                    side,
                    px,
                    left: qty,
                    live: false,
                    cancelling: false,
                    ahead: HashSet::new(),
                    removed_ahead: HashMap::new(),
                });
                id
            }
            Action::Cancel(id) => {
                let Some(o) = self.orders.iter_mut().find(|o| o.id == id) else {
                    return;
                };
                if o.cancelling {
                    return;
                }
                o.cancelling = true;
                self.report.cancels += 1;
                id
            }
        };
        self.pending.push_back(Pending {
            arrive: t + self.cfg.order_latency_ns,
            action,
            id,
        });
    }

    fn deliver_one(&mut self) {
        let p = self.pending.pop_front().expect("checked");
        match p.action {
            Action::Cancel(id) => self.orders.retain(|o| o.id != id),
            Action::Place { side, px, .. } => {
                let book = self.feed.book();
                let would_cross = book.is_some_and(|b| match side {
                    Side::Bid => b.best_ask().is_some_and(|(a, _)| px >= a),
                    Side::Ask => b.best_bid().is_some_and(|(b, _)| px <= b),
                });
                if would_cross {
                    self.report.rejected += 1;
                    self.orders.retain(|o| o.id != p.id);
                    return;
                }
                let ahead: HashSet<OrderId> = book
                    .map(|b| b.queue(side, px).into_iter().map(|(id, _)| id).collect())
                    .unwrap_or_default();
                if let Some(o) = self.orders.iter_mut().find(|o| o.id == p.id) {
                    o.live = true;
                    o.ahead = ahead;
                }
            }
        }
    }

    /// Before an order event is applied: an ahead order that leaves the book, or loses
    /// its priority, stops blocking us.
    fn track_ahead(&mut self, t: u64, ev: &OrderEvent) {
        let (id, keeps_place) = match *ev {
            OrderEvent::Add { .. } => return,
            OrderEvent::Delete { id } => (id, false),
            OrderEvent::Modify { id, px, qty } => {
                let keeps = self
                    .feed
                    .book()
                    .and_then(|b| b.order(id))
                    .is_some_and(|(_, opx, oqty)| opx == px && qty <= oqty && qty > 0);
                (id, keeps)
            }
        };
        if keeps_place {
            return;
        }
        for o in &mut self.orders {
            if o.ahead.remove(&id) {
                o.removed_ahead.insert(id, t);
            }
        }
    }

    fn on_trade(
        &mut self,
        t: u64,
        px: Px,
        qty: Qty,
        taker: Option<Side>,
        maker_order: Option<OrderId>,
    ) {
        let order_level = self.feed.book().is_some_and(|b| b.is_order_level());
        let grace = self.cfg.ahead_grace_ns;
        let model = self.cfg.model;
        let mut remaining = qty;
        let mut fills = Vec::new();
        for o in self.orders.iter_mut().filter(|o| o.live) {
            if remaining == 0 {
                break;
            }
            o.removed_ahead
                .retain(|_, at| t.saturating_sub(*at) <= grace);
            let (through, at_px) = crosses(o.side, o.px, px, taker);
            let queue_fill = model == FillModel::Queue
                && order_level
                && at_px
                && maker_order
                    .is_some_and(|m| !o.ahead.contains(&m) && !o.removed_ahead.contains_key(&m));
            if !(through || queue_fill) {
                continue;
            }
            let q = remaining.min(o.left);
            o.left -= q;
            remaining -= q;
            fills.push((o.id, o.side, o.px, q));
        }
        self.orders.retain(|o| o.left > 0);
        let m = mid(self.feed.book());
        for (id, side, opx, q) in fills {
            let notional = opx as f64 * self.cfg.tick * q as f64 * self.cfg.lot;
            let fee = notional * self.cfg.maker_fee_bps / 1e4;
            let sign = match side {
                Side::Bid => 1,
                Side::Ask => -1,
            };
            self.report.inventory += sign * q as i64;
            self.report.max_abs_inventory = self
                .report
                .max_abs_inventory
                .max(self.report.inventory.abs());
            self.report.cash -= sign as f64 * notional + fee;
            self.report.fees += fee;
            let fill = Fill {
                t,
                id,
                side,
                px: opx,
                qty: q,
                fee,
                mid: m,
            };
            for queue in &mut self.markout_queue {
                queue.push_back((t, side, opx, q));
            }
            self.view_queue
                .push_back((t + self.cfg.feed_latency_ns, ViewItem::Fill(fill)));
            self.report.fills.push(fill);
        }
    }

    fn settle_markouts(&mut self, t: u64, m: Option<f64>) {
        let Some(m) = m else {
            return;
        };
        for (k, queue) in self.markout_queue.iter_mut().enumerate() {
            let h = self.cfg.markout_ns[k];
            while queue.front().is_some_and(|f| f.0 + h <= t) {
                let (_, side, px, q) = queue.pop_front().expect("checked");
                let sign = match side {
                    Side::Bid => 1.0,
                    Side::Ask => -1.0,
                };
                let mo = sign * (m - px as f64) * self.cfg.tick * q as f64 * self.cfg.lot;
                let e = &mut self.report.markouts[k];
                e.1 += 1;
                e.2 += mo;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use book_feed::RestingOrder;

    /// Places one order at a fixed time and then does nothing.
    struct Once {
        at: u64,
        side: Side,
        px: Px,
        qty: Qty,
        done: bool,
        fills: Vec<Fill>,
    }

    impl Once {
        fn new(at: u64, side: Side, px: Px, qty: Qty) -> Self {
            Self {
                at,
                side,
                px,
                qty,
                done: false,
                fills: Vec::new(),
            }
        }
    }

    impl Strategy for Once {
        fn on_market(&mut self, now: u64, _b: Option<&Book>, _o: &[OpenOrder]) -> Vec<Action> {
            if self.done || now < self.at {
                return Vec::new();
            }
            self.done = true;
            vec![Action::Place {
                side: self.side,
                px: self.px,
                qty: self.qty,
            }]
        }
        fn on_fill(&mut self, f: &Fill) {
            self.fills.push(*f);
        }
    }

    fn osnap() -> Event {
        let o = |id, px, qty| RestingOrder { id, px, qty };
        Event::OrderSnapshot {
            bids: vec![o(1, 99, 5), o(2, 98, 5)],
            asks: vec![o(3, 101, 5)],
        }
    }

    fn sell(px: Px, qty: Qty, maker: OrderId) -> Event {
        Event::Trade {
            px,
            qty,
            taker: Some(Side::Ask),
            maker_order: Some(maker),
            taker_order: None,
        }
    }

    fn del(id: OrderId) -> Event {
        Event::Order(OrderEvent::Delete { id })
    }

    fn add(id: OrderId, side: Side, px: Px, qty: Qty) -> Event {
        Event::Order(OrderEvent::Add { id, side, px, qty })
    }

    fn modify(id: OrderId, px: Px, qty: Qty) -> Event {
        Event::Order(OrderEvent::Modify { id, px, qty })
    }

    fn cfg(model: FillModel) -> Config {
        Config {
            model,
            ..Config::default()
        }
    }

    fn run(c: Config, events: &[(u64, Event)], s: Once) -> (Report, Vec<Fill>) {
        let mut sim = Sim::new(c, s);
        for (t, e) in events {
            sim.step(*t, e);
        }
        sim.drain();
        let fills = sim.strategy().fills.clone();
        (sim.finish(), fills)
    }

    /// Our bid joins at 99 behind order 1 (5 lots). Order 1 is filled (its delete comes
    /// first, then its trade), then order 10 joins behind us and is hit.
    fn queue_story() -> Vec<(u64, Event)> {
        vec![
            (0, osnap()),
            (10, add(10, Side::Bid, 99, 4)),
            (20, del(1)),
            (25, sell(99, 5, 1)),
            (30, sell(99, 3, 10)),
        ]
    }

    fn bid99() -> Once {
        Once::new(0, Side::Bid, 99, 2)
    }

    #[test]
    fn pessimistic_needs_a_trade_through() {
        let (r, _) = run(cfg(FillModel::Pessimistic), &queue_story(), bid99());
        assert!(r.fills.is_empty());
        let mut ev = queue_story();
        ev.push((40, sell(98, 1, 2)));
        let (r, _) = run(cfg(FillModel::Pessimistic), &ev, bid99());
        assert_eq!(r.fills.len(), 1);
        assert_eq!((r.fills[0].px, r.fills[0].qty), (99, 1));
    }

    #[test]
    fn queue_fills_once_ahead_orders_are_gone() {
        let (r, fills) = run(cfg(FillModel::Queue), &queue_story(), bid99());
        // the trade against order 1 (ahead; its delete came 5 ns earlier) doesn't fill
        // us; the one against order 10 (behind us) does
        assert_eq!(r.fills.len(), 1);
        assert_eq!((r.fills[0].t, r.fills[0].qty), (30, 2));
        assert_eq!(fills.len(), 1);
        assert_eq!(r.inventory, 2);
    }

    #[test]
    fn grace_window_expires() {
        let ev = vec![(0, osnap()), (20, del(1)), (200, sell(99, 5, 1))];
        let c = Config {
            ahead_grace_ns: 100,
            ..cfg(FillModel::Queue)
        };
        let (r, _) = run(c, &ev, bid99());
        assert_eq!(r.fills.len(), 1);
    }

    #[test]
    fn partial_fill_keeps_an_ahead_order_ahead_but_growing_does_not() {
        let mut ev = vec![(0, osnap()), (10, modify(1, 99, 3)), (20, sell(99, 2, 1))];
        let (r, _) = run(cfg(FillModel::Queue), &ev, bid99());
        assert!(r.fills.is_empty());
        ev.push((30, modify(1, 99, 9)));
        ev.push((1_000_000_000, sell(99, 1, 1)));
        let (r, _) = run(cfg(FillModel::Queue), &ev, bid99());
        assert_eq!(r.fills.len(), 1, "order 1 grew, so it went behind us");
    }

    #[test]
    fn post_only_orders_that_would_cross_are_rejected() {
        let ev = [(0, osnap()), (1, osnap())];
        let (r, _) = run(cfg(FillModel::Queue), &ev, Once::new(0, Side::Bid, 101, 1));
        assert_eq!((r.placed, r.rejected), (1, 1));
    }

    #[test]
    fn latency_delays_arrival() {
        // sent at 0, arrives at 50: the trade through at 40 misses it, the one at 60 fills
        let ev = vec![(0, osnap()), (40, sell(98, 1, 2)), (60, sell(98, 1, 2))];
        let c = Config {
            order_latency_ns: 50,
            ..cfg(FillModel::Pessimistic)
        };
        let (r, _) = run(c, &ev, bid99());
        assert_eq!(r.fills.len(), 1);
        assert_eq!(r.fills[0].t, 60);
    }

    #[test]
    fn wrong_side_trades_do_not_fill() {
        let buy = Event::Trade {
            px: 98,
            qty: 1,
            taker: Some(Side::Bid),
            maker_order: None,
            taker_order: None,
        };
        let (r, _) = run(
            cfg(FillModel::Pessimistic),
            &[(0, osnap()), (10, buy)],
            bid99(),
        );
        assert!(r.fills.is_empty());
    }

    #[test]
    fn accounting_fees_and_markouts() {
        // buy 2 lots at 99 (tick 0.5, lot 0.1); then the book moves to bid 100 / ask 102
        let ev = vec![
            (0, osnap()),
            (10, sell(98, 2, 2)),
            (2_000_000_000, add(20, Side::Bid, 100, 1)),
            (2_000_000_001, add(21, Side::Ask, 102, 1)),
            (2_000_000_002, del(3)),
        ];
        let c = Config {
            tick: 0.5,
            lot: 0.1,
            maker_fee_bps: 10.0,
            markout_ns: vec![1_000_000_000],
            ..cfg(FillModel::Pessimistic)
        };
        let (r, _) = run(c.clone(), &ev, bid99());
        let notional = 99.0 * 0.5 * 2.0 * 0.1;
        assert!((r.fees - notional * 0.001).abs() < 1e-12);
        assert!((r.cash + notional * 1.001).abs() < 1e-12);
        assert_eq!(r.inventory, 2);
        // the 1 s markout settles at t = 2e9, when the mid is (100 + 101) / 2 = 100.5 ticks
        let (h, n, sum) = r.markouts[0];
        assert_eq!((h, n), (1_000_000_000, 1));
        assert!((sum - (100.5 - 99.0) * 0.5 * 2.0 * 0.1).abs() < 1e-12);
        // final mid (100 + 102) / 2 = 101 ticks
        let expected = 2.0 * 0.1 * 101.0 * 0.5 - notional * 1.001;
        assert!((r.pnl(&c) - expected).abs() < 1e-12);
    }

    #[test]
    fn crossed_book_has_no_mid() {
        let mut f = Feed::new();
        f.apply(&osnap());
        assert_eq!(mid(f.book()), Some(100.0));
        f.apply(&add(30, Side::Bid, 102, 1));
        assert_eq!(mid(f.book()), None);
    }

    #[test]
    fn feed_latency_delays_what_the_strategy_sees() {
        // with 50 ns feed latency, the order is placed when the strategy first sees the
        // book (t = 50), so the trade through at 40 misses it
        let ev = vec![(0, osnap()), (40, sell(98, 1, 2)), (60, sell(98, 1, 2))];
        let c = Config {
            feed_latency_ns: 50,
            ..cfg(FillModel::Pessimistic)
        };
        let (r, _) = run(c, &ev, bid99());
        assert_eq!(r.fills.len(), 1);
        assert_eq!(r.fills[0].t, 60);
    }

    #[test]
    fn inventory_statistics() {
        let ev = vec![(0, osnap()), (10, sell(98, 2, 2)), (110, sell(98, 1, 2))];
        let (r, _) = run(cfg(FillModel::Pessimistic), &ev, bid99());
        assert_eq!(r.max_abs_inventory, 2);
        // |inv| = 2 from t = 10 to 110, over a span of 110
        assert!((r.mean_abs_inventory(&cfg(FillModel::Pessimistic)) - 200.0 / 110.0).abs() < 1e-12);
    }

    #[test]
    fn deterministic() {
        let a = run(cfg(FillModel::Queue), &queue_story(), bid99()).0;
        let b = run(cfg(FillModel::Queue), &queue_story(), bid99()).0;
        assert_eq!(a.fills, b.fills);
        assert_eq!(a.cash.to_bits(), b.cash.to_bits());
    }
}
