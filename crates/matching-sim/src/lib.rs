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
//! Several strategies can compete on one venue ([`Sim::with_agents`]), each with its own
//! [`Latency`]: see [`Sim`] for how they share fills.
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

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

use book_feed::{Book, Event, Feed, OrderEvent, OrderId, Px, Qty, Side};

/// Which fill rule to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillModel {
    /// Fill only on trades strictly through our price.
    Pessimistic,
    /// Exact queue position on order-level data (pessimistic on level data).
    Queue,
    /// Estimated queue position on a level book: on arrival the order queues behind the
    /// displayed size at its price; prints at its price use up that size first, then fill
    /// it. Cancels ahead are not credited (conservative). Prints through the price fill it.
    LevelQueue,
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
    /// Joint book (step 4b): each agent's market data also carries the other agents'
    /// resting orders (adds, fills, cancels), so a competitor's quote can be the best price
    /// it sees. Order-level books only. Agents never see their own orders in the feed.
    pub show_agents: bool,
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
            show_agents: false,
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

/// Simulated orders appear in a joint book ([`Config::show_agents`]) under this id plus
/// their [`OurId`], far above any venue id seen in practice.
pub const SIM_ORDER_ID_BASE: OrderId = 1 << 62;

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

impl<S: Strategy + ?Sized> Strategy for Box<S> {
    fn on_market(&mut self, now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        (**self).on_market(now, book, orders)
    }
    fn on_fill(&mut self, fill: &Fill) {
        (**self).on_fill(fill)
    }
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
    /// Per horizon: the markout of each measured fill in quote currency, in fill order
    /// (the first entry belongs to the first fill). Fills too late to reach the horizon
    /// are missing at the end.
    pub fill_markouts: Vec<Vec<f64>>,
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

/// One agent's network delays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Latency {
    /// Strategy → venue delay for places and cancels, ns.
    pub order_ns: u64,
    /// Venue → strategy delay for market data and fills, ns.
    pub feed_ns: u64,
    /// Added to `order_ns` for cancels only, ns (a venue that holds cancels back). The
    /// order can still be filled meanwhile.
    pub cancel_extra_ns: u64,
}

impl Latency {
    /// The same one-way delay in both directions (round trip `2 · ns`).
    pub fn symmetric(ns: u64) -> Self {
        Self {
            order_ns: ns,
            feed_ns: ns,
            cancel_extra_ns: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Ours {
    agent: usize,
    id: OurId,
    side: Side,
    px: Px,
    left: Qty,
    live: bool,
    /// Venue arrival order, for time priority among simulated orders.
    arrived: u64,
    cancelling: bool,
    ahead: HashSet<OrderId>,
    removed_ahead: HashMap<OrderId, u64>,
    /// [`FillModel::LevelQueue`]: displayed size still ahead of us.
    ahead_qty: Qty,
}

#[derive(Debug, Clone)]
enum ViewItem {
    Market(Event),
    Fill(Fill),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Pending {
    arrive: u64,
    /// Breaks ties between agents arriving at the same instant (pseudo-random, fixed per
    /// instant and agent); one agent's own orders keep their send order.
    tie: u64,
    seq: u64,
    id: OurId,
    cancel: bool,
}

struct Agent<S> {
    lat: Latency,
    strategy: S,
    view: Feed,
    view_queue: VecDeque<(u64, ViewItem)>,
    markout_queue: Vec<VecDeque<(u64, Side, Px, Qty)>>,
    report: Report,
}

/// The simulator. Feed it records in time order with [`Sim::step`], then take the
/// [`Report`] with [`Sim::finish`] (or one per agent with [`Sim::finish_all`]).
///
/// With several agents ([`Sim::with_agents`]) all their orders rest on the same simulated
/// venue: a trade's quantity goes to them in price priority, then in order of arrival at
/// the venue, so a faster agent that reaches a price first is filled first. Agents see
/// the recorded book only, not each other's orders, unless [`Config::show_agents`] is set.
/// An order that would cross another
/// agent's resting order is rejected like one that would cross the book. (An agent's own
/// orders are not checked against each other, as in the single-agent simulator.)
pub struct Sim<S> {
    cfg: Config,
    feed: Feed,
    agents: Vec<Agent<S>>,
    next_id: OurId,
    seq: u64,
    arrivals: u64,
    orders: Vec<Ours>,
    pending: BinaryHeap<Reverse<Pending>>,
    /// Set while [`Sim::drain`] runs: no more joint-book updates.
    draining: bool,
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
    /// A simulator with one strategy, using [`Config::order_latency_ns`] and
    /// [`Config::feed_latency_ns`].
    pub fn new(cfg: Config, strategy: S) -> Self {
        let lat = Latency {
            order_ns: cfg.order_latency_ns,
            feed_ns: cfg.feed_latency_ns,
            cancel_extra_ns: 0,
        };
        Self::with_agents(cfg, vec![(lat, strategy)])
    }

    /// A simulator with several strategies competing on the same venue, each with its
    /// own latency. Reports come back in the same order.
    pub fn with_agents(cfg: Config, agents: Vec<(Latency, S)>) -> Self {
        let agents = agents
            .into_iter()
            .map(|(lat, strategy)| Agent {
                lat,
                strategy,
                view: Feed::new(),
                view_queue: VecDeque::new(),
                markout_queue: vec![VecDeque::new(); cfg.markout_ns.len()],
                report: Report {
                    markouts: cfg.markout_ns.iter().map(|h| (*h, 0, 0.0)).collect(),
                    fill_markouts: vec![Vec::new(); cfg.markout_ns.len()],
                    ..Report::default()
                },
            })
            .collect();
        Self {
            cfg,
            feed: Feed::new(),
            agents,
            next_id: 1,
            seq: 0,
            arrivals: 0,
            orders: Vec::new(),
            pending: BinaryHeap::new(),
            draining: false,
        }
    }

    /// The first agent's strategy, e.g. to read its state after a run.
    pub fn strategy(&self) -> &S {
        &self.agents[0].strategy
    }

    /// Agent `i`'s strategy.
    pub fn agent_strategy(&self, i: usize) -> &S {
        &self.agents[i].strategy
    }

    /// Replay one record at time `t` (non-decreasing): first everything scheduled up to
    /// `t` (orders reaching the venue, market data and fills reaching the strategies),
    /// then the venue applies the event and fills the simulated orders.
    pub fn step(&mut self, t: u64, event: &Event) {
        self.advance(t);
        for a in &mut self.agents {
            let r = &mut a.report;
            r.events += 1;
            match r.span {
                None => r.span = Some((t, t)),
                Some((first, last)) => {
                    r.abs_inventory_ns +=
                        r.inventory.unsigned_abs() as f64 * t.saturating_sub(last) as f64;
                    r.span = Some((first, t.max(last)));
                }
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
        for a in &mut self.agents {
            if m.is_some() {
                a.report.last_mid = m;
            }
            settle_markouts(&self.cfg, a, t, m);
            a.view_queue
                .push_back((t + a.lat.feed_ns, ViewItem::Market(event.clone())));
        }
        // a venue image includes every resting order, ours too
        if matches!(event, Event::OrderSnapshot { .. }) && self.joint() {
            let live: Vec<(usize, OrderEvent)> = self
                .orders
                .iter()
                .filter(|o| o.live)
                .map(|o| {
                    (
                        o.agent,
                        OrderEvent::Add {
                            id: SIM_ORDER_ID_BASE + o.id,
                            side: o.side,
                            px: o.px,
                            qty: o.left,
                        },
                    )
                })
                .collect();
            for (owner, ev) in live {
                self.publish(owner, t, ev);
            }
        }
    }

    /// Process, in time order, orders reaching the venue and market data / fills reaching
    /// the strategies, up to and including `t`. On a tie the venue goes first, then the
    /// agents in order.
    fn advance(&mut self, t: u64) {
        loop {
            let venue = self.pending.peek().map(|p| p.0.arrive).filter(|a| *a <= t);
            let view = self
                .agents
                .iter()
                .enumerate()
                .filter_map(|(i, a)| a.view_queue.front().map(|v| (v.0, i)))
                .filter(|(at, _)| *at <= t)
                .min();
            match (venue, view) {
                (Some(a), Some((v, _))) if a <= v => self.deliver_one(),
                (Some(_), None) => self.deliver_one(),
                (_, Some((v, i))) => self.view_one(i, v),
                (None, None) => break,
            }
        }
    }

    /// Whether simulated orders are shown in the agents' feeds right now.
    fn joint(&self) -> bool {
        self.cfg.show_agents
            && !self.draining
            && self.agents.len() > 1
            && self.feed.book().is_some_and(|b| b.is_order_level())
    }

    /// Show `ev` (about one of `owner`'s orders, at venue time `t`) to every other agent.
    fn publish(&mut self, owner: usize, t: u64, ev: OrderEvent) {
        for (j, a) in self.agents.iter_mut().enumerate() {
            if j == owner {
                continue;
            }
            let at = t + a.lat.feed_ns;
            let k = a
                .view_queue
                .iter()
                .rposition(|x| x.0 <= at)
                .map_or(0, |k| k + 1);
            a.view_queue
                .insert(k, (at, ViewItem::Market(Event::Order(ev))));
        }
    }

    fn view_one(&mut self, i: usize, v: u64) {
        let (_, item) = self.agents[i].view_queue.pop_front().expect("checked");
        match item {
            ViewItem::Fill(f) => self.agents[i].strategy.on_fill(&f),
            ViewItem::Market(e) => {
                let a = &mut self.agents[i];
                a.view.apply(&e);
                let orders: Vec<OpenOrder> = self
                    .orders
                    .iter()
                    .filter(|o| o.agent == i)
                    .map(|o| OpenOrder {
                        id: o.id,
                        side: o.side,
                        px: o.px,
                        left: o.left,
                        live: o.live,
                        cancelling: o.cancelling,
                    })
                    .collect();
                let actions = a.strategy.on_market(v, a.view.book(), &orders);
                for action in actions {
                    self.send(i, v, action);
                }
            }
        }
    }

    /// Deliver everything still scheduled (in-flight orders, market data and fills not
    /// yet seen by the strategies).
    ///
    /// In a joint book the agents' new orders are no longer shown to each other here:
    /// agents that answer each other's quotes would otherwise never run out of events.
    /// No trade is left to fill anyone, so fills and P&L don't depend on it.
    pub fn drain(&mut self) {
        self.draining = true;
        self.advance(u64::MAX);
        self.draining = false;
    }

    /// End the run and return the first agent's report.
    pub fn finish(self) -> Report {
        self.finish_all().swap_remove(0)
    }

    /// End the run and return every agent's report, in agent order.
    pub fn finish_all(mut self) -> Vec<Report> {
        self.drain();
        self.agents.into_iter().map(|a| a.report).collect()
    }

    fn send(&mut self, agent: usize, t: u64, action: Action) {
        let (id, cancel) = match action {
            Action::Place { side, px, qty } => {
                let id = self.next_id;
                self.next_id += 1;
                self.agents[agent].report.placed += 1;
                self.orders.push(Ours {
                    agent,
                    id,
                    side,
                    px,
                    left: qty,
                    live: false,
                    arrived: 0,
                    cancelling: false,
                    ahead: HashSet::new(),
                    removed_ahead: HashMap::new(),
                    ahead_qty: 0,
                });
                (id, false)
            }
            Action::Cancel(id) => {
                let Some(o) = self
                    .orders
                    .iter_mut()
                    .find(|o| o.id == id && o.agent == agent)
                else {
                    return;
                };
                if o.cancelling {
                    return;
                }
                o.cancelling = true;
                self.agents[agent].report.cancels += 1;
                (id, true)
            }
        };
        self.seq += 1;
        let lat = self.agents[agent].lat;
        let arrive = t + lat.order_ns + if cancel { lat.cancel_extra_ns } else { 0 };
        self.pending.push(Reverse(Pending {
            arrive,
            tie: splitmix64(arrive ^ (agent as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
            seq: self.seq,
            id,
            cancel,
        }));
    }

    fn deliver_one(&mut self) {
        let Reverse(p) = self.pending.pop().expect("checked");
        if p.cancel {
            if let Some(k) = self.orders.iter().position(|o| o.id == p.id) {
                let o = self.orders.remove(k);
                if o.live && self.joint() {
                    let id = SIM_ORDER_ID_BASE + o.id;
                    self.publish(o.agent, p.arrive, OrderEvent::Delete { id });
                }
            }
            return;
        }
        let Some(k) = self.orders.iter().position(|o| o.id == p.id) else {
            return;
        };
        let (agent, side, px) = (self.orders[k].agent, self.orders[k].side, self.orders[k].px);
        let book = self.feed.book();
        let crosses_book = book.is_some_and(|b| match side {
            Side::Bid => b.best_ask().is_some_and(|(a, _)| px >= a),
            Side::Ask => b.best_bid().is_some_and(|(b, _)| px <= b),
        });
        let crosses_sim = self.orders.iter().any(|o| {
            o.live
                && o.agent != agent
                && o.side != side
                && match side {
                    Side::Bid => px >= o.px,
                    Side::Ask => px <= o.px,
                }
        });
        if crosses_book || crosses_sim {
            self.agents[agent].report.rejected += 1;
            self.orders.remove(k);
            return;
        }
        let ahead: HashSet<OrderId> = book
            .map(|b| b.queue(side, px).into_iter().map(|(id, _)| id).collect())
            .unwrap_or_default();
        let ahead_qty = book.map_or(0, |b| b.qty_at(side, px));
        let o = &mut self.orders[k];
        o.ahead_qty = ahead_qty;
        self.arrivals += 1;
        o.live = true;
        o.arrived = self.arrivals;
        o.ahead = ahead;
        let ev = OrderEvent::Add {
            id: SIM_ORDER_ID_BASE + o.id,
            side: o.side,
            px: o.px,
            qty: o.left,
        };
        if self.joint() {
            self.publish(agent, p.arrive, ev);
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
        // eligible orders in venue priority: best price first, then first to arrive
        // (order index, most this print can fill it)
        let mut eligible: Vec<(usize, Qty)> = Vec::new();
        for (k, o) in self.orders.iter_mut().enumerate().filter(|(_, o)| o.live) {
            o.removed_ahead
                .retain(|_, at| t.saturating_sub(*at) <= grace);
            let (through, at_px) = crosses(o.side, o.px, px, taker);
            let queue_fill = model == FillModel::Queue
                && order_level
                && at_px
                && maker_order
                    .is_some_and(|m| !o.ahead.contains(&m) && !o.removed_ahead.contains_key(&m));
            if through || queue_fill {
                eligible.push((k, Qty::MAX));
            } else if model == FillModel::LevelQueue && at_px {
                let past = qty.saturating_sub(o.ahead_qty);
                o.ahead_qty = o.ahead_qty.saturating_sub(qty);
                if past > 0 {
                    eligible.push((k, past));
                }
            }
        }
        eligible.sort_by_key(|&(k, _)| {
            let o = &self.orders[k];
            let price_rank = match o.side {
                Side::Bid => -o.px,
                Side::Ask => o.px,
            };
            (price_rank, o.arrived)
        });
        let mut remaining = qty;
        let mut fills = Vec::new();
        for (k, cap) in eligible {
            if remaining == 0 {
                break;
            }
            let o = &mut self.orders[k];
            let q = remaining.min(o.left).min(cap);
            o.left -= q;
            remaining -= q;
            fills.push((o.agent, o.id, o.side, o.px, q));
        }
        if self.joint() {
            let updates: Vec<(usize, OrderEvent)> = fills
                .iter()
                .filter_map(|&(agent, id, _, px, _)| {
                    let o = self.orders.iter().find(|o| o.id == id)?;
                    let sid = SIM_ORDER_ID_BASE + id;
                    Some((
                        agent,
                        if o.left > 0 {
                            OrderEvent::Modify {
                                id: sid,
                                px,
                                qty: o.left,
                            }
                        } else {
                            OrderEvent::Delete { id: sid }
                        },
                    ))
                })
                .collect();
            for (agent, ev) in updates {
                self.publish(agent, t, ev);
            }
        }
        self.orders.retain(|o| o.left > 0);
        let m = mid(self.feed.book());
        for (agent, id, side, opx, q) in fills {
            let a = &mut self.agents[agent];
            let notional = opx as f64 * self.cfg.tick * q as f64 * self.cfg.lot;
            let fee = notional * self.cfg.maker_fee_bps / 1e4;
            let sign = match side {
                Side::Bid => 1,
                Side::Ask => -1,
            };
            let r = &mut a.report;
            r.inventory += sign * q as i64;
            r.max_abs_inventory = r.max_abs_inventory.max(r.inventory.abs());
            r.cash -= sign as f64 * notional + fee;
            r.fees += fee;
            let fill = Fill {
                t,
                id,
                side,
                px: opx,
                qty: q,
                fee,
                mid: m,
            };
            for queue in &mut a.markout_queue {
                queue.push_back((t, side, opx, q));
            }
            a.view_queue
                .push_back((t + a.lat.feed_ns, ViewItem::Fill(fill)));
            r.fills.push(fill);
        }
    }
}

fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn settle_markouts<S>(cfg: &Config, a: &mut Agent<S>, t: u64, m: Option<f64>) {
    let Some(m) = m else {
        return;
    };
    for (k, queue) in a.markout_queue.iter_mut().enumerate() {
        let h = cfg.markout_ns[k];
        while queue.front().is_some_and(|f| f.0 + h <= t) {
            let (_, side, px, q) = queue.pop_front().expect("checked");
            let sign = match side {
                Side::Bid => 1.0,
                Side::Ask => -1.0,
            };
            let mo = sign * (m - px as f64) * cfg.tick * q as f64 * cfg.lot;
            let e = &mut a.report.markouts[k];
            e.1 += 1;
            e.2 += mo;
            a.report.fill_markouts[k].push(mo);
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
        /// Best bid seen on each market update.
        seen: Vec<(u64, Option<(Px, Qty)>)>,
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
                seen: Vec::new(),
            }
        }
    }

    impl Strategy for Once {
        fn on_market(&mut self, now: u64, b: Option<&Book>, _o: &[OpenOrder]) -> Vec<Action> {
            self.seen.push((now, b.and_then(|b| b.best_bid())));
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

    /// Places one bid at 99 on the first update and cancels it on the next one.
    struct PlaceThenCancel;

    impl Strategy for PlaceThenCancel {
        fn on_market(&mut self, now: u64, _b: Option<&Book>, o: &[OpenOrder]) -> Vec<Action> {
            match o.first() {
                None if now == 0 => vec![Action::Place {
                    side: Side::Bid,
                    px: 99,
                    qty: 1,
                }],
                Some(o) if !o.cancelling => vec![Action::Cancel(o.id)],
                _ => Vec::new(),
            }
        }
    }

    #[test]
    fn cancel_extra_delays_cancels_only() {
        // placed at 0, live at 10; cancel sent at 20, at the venue at 30 + extra;
        // a trade through the order at 50
        let fills = |extra| {
            let lat = Latency {
                order_ns: 10,
                cancel_extra_ns: extra,
                ..Latency::default()
            };
            let mut sim =
                Sim::with_agents(cfg(FillModel::Pessimistic), vec![(lat, PlaceThenCancel)]);
            sim.step(0, &osnap());
            sim.step(20, &add(20, Side::Bid, 90, 1));
            sim.step(50, &sell(98, 1, 2));
            sim.finish().fills.len()
        };
        assert_eq!(fills(0), 0);
        assert_eq!(fills(19), 0);
        assert_eq!(fills(21), 1);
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

    fn run_two(
        c: Config,
        events: &[(u64, Event)],
        a: (Latency, Once),
        b: (Latency, Once),
    ) -> Vec<Report> {
        let mut sim = Sim::with_agents(c, vec![a, b]);
        for (t, e) in events {
            sim.step(*t, e);
        }
        sim.finish_all()
    }

    fn filled(r: &Report) -> Qty {
        r.fills.iter().map(|f| f.qty).sum()
    }

    #[test]
    fn the_faster_agent_is_filled_first() {
        // both bid 2 lots at 99; a 3-lot sell through 99 fills the first to arrive in full
        let ev = vec![(0, osnap()), (100, sell(98, 3, 2))];
        let fast = (Latency::symmetric(5), bid99());
        let slow = (Latency::symmetric(20), bid99());
        let r = run_two(cfg(FillModel::Pessimistic), &ev, slow, fast);
        assert_eq!((filled(&r[0]), filled(&r[1])), (1, 2));
        assert_eq!(r[1].inventory, 2);
    }

    #[test]
    fn a_better_price_beats_an_earlier_arrival() {
        let ev = vec![(0, osnap()), (100, sell(97, 2, 2))];
        let early = (Latency::symmetric(1), Once::new(0, Side::Bid, 98, 2));
        let better = (Latency::symmetric(30), bid99());
        let r = run_two(cfg(FillModel::Pessimistic), &ev, early, better);
        assert_eq!((filled(&r[0]), filled(&r[1])), (0, 2));
    }

    #[test]
    fn agents_share_the_queue_behind_recorded_orders() {
        // the trade against order 10 (behind both of us) has 3 lots: the first agent in
        // gets 2, the second 1
        let ev = queue_story();
        let a = (Latency::symmetric(3), bid99());
        let b = (Latency::symmetric(1), bid99());
        let r = run_two(cfg(FillModel::Queue), &ev, a, b);
        assert_eq!((filled(&r[0]), filled(&r[1])), (1, 2));
    }

    #[test]
    fn simultaneous_arrivals_do_not_always_favour_the_first_agent() {
        // two agents at the same latency place at the same instant, over many instants
        let mut wins = [0, 0];
        for start in 0..200u64 {
            let t0 = start * 1_000;
            let ev = vec![(t0, osnap()), (t0 + 100, sell(98, 2, 2))];
            let a = (Latency::symmetric(7), Once::new(t0, Side::Bid, 99, 2));
            let b = (Latency::symmetric(7), Once::new(t0, Side::Bid, 99, 2));
            let r = run_two(cfg(FillModel::Pessimistic), &ev, a, b);
            for (i, rep) in r.iter().enumerate() {
                if filled(rep) == 2 {
                    wins[i] += 1;
                }
            }
        }
        assert_eq!(wins[0] + wins[1], 200);
        assert!(wins[0] > 60 && wins[1] > 60, "{wins:?}");
    }

    /// A bids 2 lots at 100 (inside the recorded 99) at t = 0; B never trades. Returns the
    /// best bid B saw at each update.
    fn joint_story(show: bool, extra: Vec<(u64, Event)>) -> Vec<(u64, Option<(Px, Qty)>)> {
        let mut ev = vec![(0, osnap()), (10, add(20, Side::Bid, 97, 1))];
        ev.extend(extra);
        let c = Config {
            show_agents: show,
            ..cfg(FillModel::Pessimistic)
        };
        let a = (Latency::symmetric(5), Once::new(0, Side::Bid, 100, 2));
        let b = (Latency::symmetric(3), Once::new(u64::MAX, Side::Bid, 1, 1));
        let mut sim = Sim::with_agents(c, vec![a, b]);
        for (t, e) in &ev {
            sim.step(*t, e);
        }
        sim.drain();
        sim.agent_strategy(1).seen.clone()
    }

    #[test]
    fn joint_book_shows_other_agents_orders() {
        // A's bid reaches the venue at 5 + 5 = 10 and B sees it 3 ns later
        let seen = joint_story(true, vec![]);
        assert_eq!(seen.first(), Some(&(3, Some((99, 5)))));
        assert!(seen.contains(&(13, Some((100, 2)))), "{seen:?}");
        // off by default: B only ever sees the recorded book
        let seen = joint_story(false, vec![]);
        assert!(seen.iter().all(|s| s.1 == Some((99, 5))), "{seen:?}");
    }

    #[test]
    fn joint_book_follows_fills() {
        // a 1-lot sell through 100 leaves A with 1 lot, a second fills it
        let seen = joint_story(true, vec![(50, sell(99, 1, 1)), (80, sell(99, 1, 1))]);
        assert!(seen.contains(&(53, Some((100, 1)))), "{seen:?}");
        assert_eq!(seen.last().map(|s| s.1), Some(Some((99, 5))));
    }

    /// Places when it has no order, cancels when it has one: two of these in a joint book
    /// answer each other's every move.
    struct Restless(u32);

    impl Strategy for Restless {
        fn on_market(&mut self, _: u64, _: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
            self.0 += 1;
            assert!(self.0 < 10_000, "the agents never stop reacting");
            match orders.first() {
                None => vec![Action::Place {
                    side: Side::Bid,
                    px: 98,
                    qty: 1,
                }],
                Some(o) => vec![Action::Cancel(o.id)],
            }
        }
        fn on_fill(&mut self, _: &Fill) {}
    }

    #[test]
    fn a_run_ends_even_if_agents_keep_reacting_to_each_other() {
        let c = Config {
            show_agents: true,
            ..cfg(FillModel::Pessimistic)
        };
        let l = Latency::symmetric(5);
        let mut sim = Sim::with_agents(c, vec![(l, Restless(0)), (l, Restless(0))]);
        sim.step(0, &osnap());
        sim.step(100, &add(20, Side::Bid, 97, 1));
        // they do react to each other while the recording runs
        assert!(sim.agent_strategy(0).0 > 5);
        assert_eq!(sim.finish_all().len(), 2);
    }

    #[test]
    fn level_queue_waits_for_the_displayed_size() {
        // level book: bid 99 shows 5 lots when our 2-lot bid arrives
        let snap = Event::Snapshot {
            seq: None,
            depth: None,
            bids: vec![(99, 5)],
            asks: vec![(101, 5)],
        };
        let hit = |q| Event::Trade {
            px: 99,
            qty: q,
            taker: Some(Side::Ask),
            maker_order: None,
            taker_order: None,
        };
        // 3 lots trade at 99 (2 still ahead), then 3 more: 2 use up the queue, 1 fills us
        let ev = vec![(0, snap), (10, hit(3)), (20, hit(3))];
        let (r, _) = run(cfg(FillModel::LevelQueue), &ev, bid99());
        assert_eq!(
            r.fills.iter().map(|f| (f.t, f.qty)).collect::<Vec<_>>(),
            vec![(20, 1)]
        );
        // the queue model needs order ids: on a level book it fills only on trades through
        let (r, _) = run(cfg(FillModel::Queue), &ev, bid99());
        assert!(r.fills.is_empty());
    }

    #[test]
    fn an_order_crossing_another_agent_is_rejected() {
        let ev = vec![(0, osnap()), (50, osnap())];
        let bid = (Latency::symmetric(1), Once::new(0, Side::Bid, 100, 1));
        let ask = (Latency::symmetric(5), Once::new(0, Side::Ask, 100, 1));
        let r = run_two(cfg(FillModel::Pessimistic), &ev, bid, ask);
        assert_eq!((r[0].rejected, r[1].rejected), (0, 1));
    }
}
