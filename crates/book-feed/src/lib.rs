//! Order book with explicit sync states, sequence-gap detection and resync.
//!
//! A [`Feed`] holds one market's book in one of two modes:
//!
//! - **Level (L2):** [`Event::Snapshot`] and [`Event::Delta`] set the size per price.
//! - **Order (L3):** [`Event::OrderSnapshot`] and [`Event::Order`] track each resting
//!   order, with a FIFO queue per price, so [`Book::qty_ahead`] gives an order's exact
//!   queue position.
//!
//! The feed starts [`SyncState::Unsynced`]; a snapshot of either kind syncs it.
//!
//! A [`Event::Delta`] carries a range of venue sequence numbers `first..=last`:
//! `last <= applied` is stale and ignored; `first <= applied + 1 <= last` is applied;
//! anything else is a gap, which drops the book until the next snapshot. A delta after
//! an unsequenced snapshot can't be checked, so it counts as a gap.
//!
//! Order-level feeds often carry no sequence numbers. Their consistency problems (an
//! add for an id already resting, a change or delete for an unknown id) are counted as
//! [`Anomaly`]s and leave the book as it was. An [`Event::Reset`] (e.g. a disconnect)
//! drops the book until the next snapshot.
//!
//! Prices and quantities are integers (ticks and lots), so book levels can be map
//! keys and replays are exact.

use std::collections::{BTreeMap, HashMap, VecDeque};

/// Price in ticks.
pub type Px = i64;
/// Quantity in lots.
pub type Qty = u64;
/// Venue sequence number.
pub type Seq = u64;
/// Venue order id.
pub type OrderId = u64;

/// Book side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// Bids (for a trade's taker: the buyer).
    Bid,
    /// Asks (for a trade's taker: the seller).
    Ask,
}

/// One level change inside a delta. `qty == 0` removes the level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// Side of the level.
    pub side: Side,
    /// Level price.
    pub px: Px,
    /// New quantity at that level.
    pub qty: Qty,
}

/// One resting order in an order-level snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestingOrder {
    /// Venue order id.
    pub id: OrderId,
    /// Price.
    pub px: Px,
    /// Remaining quantity.
    pub qty: Qty,
}

/// A change to one order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderEvent {
    /// A new resting order joins the back of its price's queue.
    Add {
        /// Venue order id.
        id: OrderId,
        /// Side.
        side: Side,
        /// Price.
        px: Px,
        /// Quantity.
        qty: Qty,
    },
    /// An order's price or remaining quantity changed. A smaller quantity at the same
    /// price keeps the order's place; a new price or a larger quantity sends it to the
    /// back of the queue. `qty == 0` removes it.
    Modify {
        /// Venue order id.
        id: OrderId,
        /// New price.
        px: Px,
        /// New remaining quantity.
        qty: Qty,
    },
    /// The order left the book (cancelled or fully filled).
    Delete {
        /// Venue order id.
        id: OrderId,
    },
}

/// One market-data event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A level book image. Replaces whatever the feed held.
    Snapshot {
        /// Venue sequence number of the image, if the venue gives one.
        seq: Option<Seq>,
        /// `None`: the full book. `Some(n)`: only the top `n` levels per side are known.
        depth: Option<u32>,
        /// `(price, qty)` bid levels.
        bids: Vec<(Px, Qty)>,
        /// `(price, qty)` ask levels.
        asks: Vec<(Px, Qty)>,
    },
    /// An order-level book image. Replaces whatever the feed held. Within a price,
    /// list order is queue order (front first).
    OrderSnapshot {
        /// Resting bids.
        bids: Vec<RestingOrder>,
        /// Resting asks.
        asks: Vec<RestingOrder>,
    },
    /// Level changes covering venue sequence numbers `first..=last`.
    Delta {
        /// First sequence number covered.
        first: Seq,
        /// Last sequence number covered.
        last: Seq,
        /// The level changes, applied in order.
        changes: Vec<Change>,
    },
    /// A change to one order.
    Order(OrderEvent),
    /// A trade print. Doesn't change the book: the venue's order events do that.
    Trade {
        /// Trade price.
        px: Px,
        /// Trade quantity.
        qty: Qty,
        /// The taker's side, if known (`Bid` = buyer-initiated).
        taker: Option<Side>,
        /// The resting (maker) order that was hit, if known.
        maker_order: Option<OrderId>,
        /// The incoming (taker) order, if known.
        taker_order: Option<OrderId>,
    },
    /// The feed lost continuity (e.g. a disconnect): drop the book until the next snapshot.
    Reset,
}

/// Whether the book can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    /// No valid book: consumers must not quote.
    Unsynced,
    /// The book is valid.
    Synced {
        /// Last applied sequence number; `None` after an unsequenced snapshot.
        applied: Option<Seq>,
    },
}

/// A consistency problem in an order-level stream, or an event for the wrong mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anomaly {
    /// An add for an id that is already resting.
    DuplicateAdd,
    /// A change or delete for an id that isn't resting.
    UnknownOrder,
    /// A level event on an order-level book, or the reverse.
    WrongMode,
}

/// What applying one event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The book changed.
    Updated,
    /// The book didn't change (a stale delta, an event while unsynced, or a trade).
    Unchanged,
    /// A sequence gap: the book was dropped and the feed is now unsynced.
    Gap {
        /// Sequence number expected next (`None` if the book had no sequence).
        expected: Option<Seq>,
        /// First sequence number received.
        got: Seq,
    },
    /// A reset: the book was dropped and the feed is now unsynced.
    Reset,
    /// The event was inconsistent with the book and was not applied.
    Anomaly(Anomaly),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Resting {
    side: Side,
    px: Px,
    qty: Qty,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Orders {
    by_id: HashMap<OrderId, Resting>,
    queues: HashMap<(Side, Px), VecDeque<OrderId>>,
}

/// Price levels of one book, plus each resting order when the book is order-level.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Book {
    bids: BTreeMap<Px, Qty>,
    asks: BTreeMap<Px, Qty>,
    depth: Option<u32>,
    orders: Option<Orders>,
}

impl Book {
    /// Best bid `(price, qty)`.
    pub fn best_bid(&self) -> Option<(Px, Qty)> {
        self.bids.iter().next_back().map(|(p, q)| (*p, *q))
    }

    /// Best ask `(price, qty)`.
    pub fn best_ask(&self) -> Option<(Px, Qty)> {
        self.asks.iter().next().map(|(p, q)| (*p, *q))
    }

    /// Displayed quantity at a price on one side (0 if the level is absent).
    pub fn qty_at(&self, side: Side, px: Px) -> Qty {
        self.levels(side).get(&px).copied().unwrap_or(0)
    }

    /// `Some(n)` if only the top `n` levels per side are known.
    pub fn depth(&self) -> Option<u32> {
        self.depth
    }

    /// Whether the book tracks individual orders.
    pub fn is_order_level(&self) -> bool {
        self.orders.is_some()
    }

    /// A resting order's `(side, price, remaining qty)`.
    pub fn order(&self, id: OrderId) -> Option<(Side, Px, Qty)> {
        let r = self.orders.as_ref()?.by_id.get(&id)?;
        Some((r.side, r.px, r.qty))
    }

    /// Number of resting orders (0 for a level book).
    pub fn order_count(&self) -> usize {
        self.orders.as_ref().map_or(0, |o| o.by_id.len())
    }

    /// The queue at one price, front first, as `(id, qty)`.
    pub fn queue(&self, side: Side, px: Px) -> Vec<(OrderId, Qty)> {
        let Some(o) = &self.orders else {
            return Vec::new();
        };
        o.queues
            .get(&(side, px))
            .map(|q| q.iter().map(|id| (*id, o.by_id[id].qty)).collect())
            .unwrap_or_default()
    }

    /// Total quantity resting ahead of an order in its queue.
    pub fn qty_ahead(&self, id: OrderId) -> Option<Qty> {
        let o = self.orders.as_ref()?;
        let r = o.by_id.get(&id)?;
        let mut ahead = 0;
        for other in o.queues.get(&(r.side, r.px))? {
            if *other == id {
                return Some(ahead);
            }
            ahead += o.by_id[other].qty;
        }
        None
    }

    fn levels(&self, side: Side) -> &BTreeMap<Px, Qty> {
        match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        }
    }

    fn levels_mut(&mut self, side: Side) -> &mut BTreeMap<Px, Qty> {
        match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        }
    }

    fn set(&mut self, side: Side, px: Px, qty: Qty) {
        let levels = self.levels_mut(side);
        if qty == 0 {
            levels.remove(&px);
        } else {
            levels.insert(px, qty);
        }
    }

    fn level_add(&mut self, side: Side, px: Px, qty: Qty) {
        *self.levels_mut(side).entry(px).or_insert(0) += qty;
    }

    fn level_sub(&mut self, side: Side, px: Px, qty: Qty) {
        let levels = self.levels_mut(side);
        if let Some(l) = levels.get_mut(&px) {
            *l = l.saturating_sub(qty);
            if *l == 0 {
                levels.remove(&px);
            }
        }
    }

    fn order_add(&mut self, id: OrderId, side: Side, px: Px, qty: Qty) -> Applied {
        let o = self.orders.as_mut().expect("order-level book");
        if o.by_id.contains_key(&id) {
            return Applied::Anomaly(Anomaly::DuplicateAdd);
        }
        if qty == 0 {
            return Applied::Unchanged;
        }
        o.by_id.insert(id, Resting { side, px, qty });
        o.queues.entry((side, px)).or_default().push_back(id);
        self.level_add(side, px, qty);
        Applied::Updated
    }

    fn order_remove(&mut self, id: OrderId) -> Option<Resting> {
        let o = self.orders.as_mut().expect("order-level book");
        let r = o.by_id.remove(&id)?;
        if let Some(q) = o.queues.get_mut(&(r.side, r.px)) {
            if let Some(i) = q.iter().position(|x| *x == id) {
                q.remove(i);
            }
            if q.is_empty() {
                o.queues.remove(&(r.side, r.px));
            }
        }
        self.level_sub(r.side, r.px, r.qty);
        Some(r)
    }

    fn order_modify(&mut self, id: OrderId, px: Px, qty: Qty) -> Applied {
        let o = self.orders.as_mut().expect("order-level book");
        let Some(r) = o.by_id.get_mut(&id) else {
            return Applied::Anomaly(Anomaly::UnknownOrder);
        };
        if qty == 0 {
            self.order_remove(id);
            return Applied::Updated;
        }
        if px == r.px && qty <= r.qty {
            let (side, old) = (r.side, r.qty);
            r.qty = qty;
            self.level_sub(side, px, old - qty);
            return Applied::Updated;
        }
        let side = r.side;
        self.order_remove(id);
        self.order_add(id, side, px, qty)
    }
}

/// A book plus its sync state.
#[derive(Debug, Clone)]
pub struct Feed {
    book: Book,
    state: SyncState,
    gaps: u64,
    resets: u64,
    anomalies: u64,
}

impl Default for Feed {
    fn default() -> Self {
        Self::new()
    }
}

impl Feed {
    /// A new, unsynced feed.
    pub fn new() -> Self {
        Self {
            book: Book::default(),
            state: SyncState::Unsynced,
            gaps: 0,
            resets: 0,
            anomalies: 0,
        }
    }

    /// Current sync state.
    pub fn state(&self) -> SyncState {
        self.state
    }

    /// The book, only while synced.
    pub fn book(&self) -> Option<&Book> {
        match self.state {
            SyncState::Synced { .. } => Some(&self.book),
            SyncState::Unsynced => None,
        }
    }

    /// Number of sequence gaps seen so far.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// Number of resets seen so far.
    pub fn resets(&self) -> u64 {
        self.resets
    }

    /// Number of anomalies seen so far.
    pub fn anomalies(&self) -> u64 {
        self.anomalies
    }

    fn drop_book(&mut self) {
        self.book = Book::default();
        self.state = SyncState::Unsynced;
    }

    /// Apply one event.
    pub fn apply(&mut self, event: &Event) -> Applied {
        let out = self.apply_inner(event);
        if let Applied::Anomaly(_) = out {
            self.anomalies += 1;
        }
        out
    }

    fn apply_inner(&mut self, event: &Event) -> Applied {
        match event {
            Event::Trade { .. } => Applied::Unchanged,
            Event::Reset => {
                self.drop_book();
                self.resets += 1;
                Applied::Reset
            }
            Event::Snapshot {
                seq,
                depth,
                bids,
                asks,
            } => {
                self.book = Book {
                    depth: *depth,
                    ..Book::default()
                };
                for &(px, qty) in bids {
                    self.book.set(Side::Bid, px, qty);
                }
                for &(px, qty) in asks {
                    self.book.set(Side::Ask, px, qty);
                }
                self.state = SyncState::Synced { applied: *seq };
                Applied::Updated
            }
            Event::OrderSnapshot { bids, asks } => {
                self.book = Book {
                    orders: Some(Orders::default()),
                    ..Book::default()
                };
                for (side, list) in [(Side::Bid, bids), (Side::Ask, asks)] {
                    for o in list {
                        if let Applied::Anomaly(_) = self.book.order_add(o.id, side, o.px, o.qty) {
                            self.anomalies += 1;
                        }
                    }
                }
                self.state = SyncState::Synced { applied: None };
                Applied::Updated
            }
            Event::Order(ev) => {
                if self.state == SyncState::Unsynced {
                    return Applied::Unchanged;
                }
                if !self.book.is_order_level() {
                    return Applied::Anomaly(Anomaly::WrongMode);
                }
                match *ev {
                    OrderEvent::Add { id, side, px, qty } => self.book.order_add(id, side, px, qty),
                    OrderEvent::Modify { id, px, qty } => self.book.order_modify(id, px, qty),
                    OrderEvent::Delete { id } => match self.book.order_remove(id) {
                        Some(_) => Applied::Updated,
                        None => Applied::Anomaly(Anomaly::UnknownOrder),
                    },
                }
            }
            Event::Delta {
                first,
                last,
                changes,
            } => {
                let applied = match self.state {
                    SyncState::Unsynced => return Applied::Unchanged,
                    SyncState::Synced { applied } => applied,
                };
                if self.book.is_order_level() {
                    return Applied::Anomaly(Anomaly::WrongMode);
                }
                match applied {
                    Some(a) if *last <= a => Applied::Unchanged,
                    Some(a) if *first <= a + 1 => {
                        for c in changes {
                            self.book.set(c.side, c.px, c.qty);
                        }
                        self.state = SyncState::Synced {
                            applied: Some(*last),
                        };
                        Applied::Updated
                    }
                    _ => {
                        self.drop_book();
                        self.gaps += 1;
                        Applied::Gap {
                            expected: applied.map(|a| a + 1),
                            got: *first,
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(seq: Option<Seq>) -> Event {
        Event::Snapshot {
            seq,
            depth: None,
            bids: vec![(99, 5), (98, 7)],
            asks: vec![(101, 3), (102, 4)],
        }
    }

    fn delta(first: Seq, last: Seq, side: Side, px: Px, qty: Qty) -> Event {
        Event::Delta {
            first,
            last,
            changes: vec![Change { side, px, qty }],
        }
    }

    fn trade() -> Event {
        Event::Trade {
            px: 101,
            qty: 1,
            taker: Some(Side::Bid),
            maker_order: None,
            taker_order: None,
        }
    }

    fn osnap() -> Event {
        let o = |id, px, qty| RestingOrder { id, px, qty };
        Event::OrderSnapshot {
            bids: vec![o(1, 99, 5), o(2, 99, 3), o(3, 98, 7)],
            asks: vec![o(4, 101, 2), o(5, 101, 4)],
        }
    }

    fn add(id: OrderId, side: Side, px: Px, qty: Qty) -> Event {
        Event::Order(OrderEvent::Add { id, side, px, qty })
    }

    fn modify(id: OrderId, px: Px, qty: Qty) -> Event {
        Event::Order(OrderEvent::Modify { id, px, qty })
    }

    fn del(id: OrderId) -> Event {
        Event::Order(OrderEvent::Delete { id })
    }

    #[test]
    fn starts_unsynced_and_ignores_deltas() {
        let mut f = Feed::new();
        assert_eq!(f.state(), SyncState::Unsynced);
        assert_eq!(f.apply(&delta(1, 1, Side::Bid, 99, 1)), Applied::Unchanged);
        assert_eq!(f.apply(&add(1, Side::Bid, 99, 1)), Applied::Unchanged);
        assert!(f.book().is_none());
    }

    #[test]
    fn snapshot_then_in_order_deltas() {
        let mut f = Feed::new();
        f.apply(&snap(Some(10)));
        assert_eq!(f.book().unwrap().best_bid(), Some((99, 5)));
        assert_eq!(f.apply(&delta(11, 11, Side::Bid, 100, 2)), Applied::Updated);
        assert_eq!(f.apply(&delta(12, 12, Side::Ask, 101, 0)), Applied::Updated);
        let b = f.book().unwrap();
        assert_eq!(b.best_bid(), Some((100, 2)));
        assert_eq!(b.best_ask(), Some((102, 4)));
        assert_eq!(f.state(), SyncState::Synced { applied: Some(12) });
    }

    #[test]
    fn stale_deltas_after_snapshot_are_ignored() {
        let mut f = Feed::new();
        f.apply(&snap(Some(10)));
        assert_eq!(f.apply(&delta(8, 9, Side::Bid, 99, 1)), Applied::Unchanged);
        assert_eq!(
            f.apply(&delta(10, 10, Side::Bid, 99, 1)),
            Applied::Unchanged
        );
        assert_eq!(f.book().unwrap().qty_at(Side::Bid, 99), 5);
    }

    #[test]
    fn range_delta_straddling_the_snapshot_is_applied() {
        // Binance-style: the first delta after a snapshot at 10 may cover 8..=12.
        let mut f = Feed::new();
        f.apply(&snap(Some(10)));
        assert_eq!(f.apply(&delta(8, 12, Side::Bid, 99, 1)), Applied::Updated);
        assert_eq!(f.apply(&delta(13, 15, Side::Bid, 99, 2)), Applied::Updated);
        assert_eq!(f.state(), SyncState::Synced { applied: Some(15) });
    }

    #[test]
    fn gap_drops_book_until_next_snapshot() {
        let mut f = Feed::new();
        f.apply(&snap(Some(10)));
        assert_eq!(
            f.apply(&delta(12, 12, Side::Bid, 99, 1)),
            Applied::Gap {
                expected: Some(11),
                got: 12
            }
        );
        assert_eq!(f.state(), SyncState::Unsynced);
        assert!(f.book().is_none());
        assert_eq!(f.gaps(), 1);
        assert_eq!(
            f.apply(&delta(13, 13, Side::Bid, 99, 1)),
            Applied::Unchanged
        );
        f.apply(&snap(Some(20)));
        assert_eq!(f.apply(&delta(21, 21, Side::Bid, 99, 1)), Applied::Updated);
        assert_eq!(f.book().unwrap().best_bid(), Some((99, 1)));
    }

    #[test]
    fn unsequenced_snapshots_sync_but_reject_deltas() {
        let mut f = Feed::new();
        f.apply(&snap(None));
        assert_eq!(f.state(), SyncState::Synced { applied: None });
        assert_eq!(
            f.apply(&delta(5, 5, Side::Bid, 99, 1)),
            Applied::Gap {
                expected: None,
                got: 5
            }
        );
    }

    #[test]
    fn partial_depth_is_recorded_and_trades_change_nothing() {
        let mut f = Feed::new();
        f.apply(&Event::Snapshot {
            seq: None,
            depth: Some(1),
            bids: vec![(99, 5)],
            asks: vec![(101, 3)],
        });
        assert_eq!(f.book().unwrap().depth(), Some(1));
        assert_eq!(f.apply(&trade()), Applied::Unchanged);
        assert_eq!(f.book().unwrap().best_ask(), Some((101, 3)));
    }

    #[test]
    fn order_snapshot_builds_levels_and_queues() {
        let mut f = Feed::new();
        f.apply(&osnap());
        let b = f.book().unwrap();
        assert!(b.is_order_level());
        assert_eq!(b.order_count(), 5);
        assert_eq!(b.best_bid(), Some((99, 8)));
        assert_eq!(b.best_ask(), Some((101, 6)));
        assert_eq!(b.queue(Side::Bid, 99), vec![(1, 5), (2, 3)]);
        assert_eq!(b.qty_ahead(1), Some(0));
        assert_eq!(b.qty_ahead(2), Some(5));
        assert_eq!(b.qty_ahead(5), Some(2));
    }

    #[test]
    fn add_joins_the_back_and_delete_moves_the_queue_up() {
        let mut f = Feed::new();
        f.apply(&osnap());
        assert_eq!(f.apply(&add(6, Side::Bid, 99, 4)), Applied::Updated);
        assert_eq!(f.book().unwrap().qty_ahead(6), Some(8));
        assert_eq!(f.apply(&del(1)), Applied::Updated);
        let b = f.book().unwrap();
        assert_eq!(b.qty_ahead(6), Some(3));
        assert_eq!(b.qty_at(Side::Bid, 99), 7);
        assert_eq!(b.order(1), None);
    }

    #[test]
    fn partial_fill_keeps_priority_but_increase_or_reprice_loses_it() {
        let mut f = Feed::new();
        f.apply(&osnap());
        // order 1 partly filled: stays at the front
        assert_eq!(f.apply(&modify(1, 99, 2)), Applied::Updated);
        let b = f.book().unwrap();
        assert_eq!(b.queue(Side::Bid, 99), vec![(1, 2), (2, 3)]);
        assert_eq!(b.qty_at(Side::Bid, 99), 5);
        // order 1 size increased: to the back
        f.apply(&modify(1, 99, 6));
        assert_eq!(f.book().unwrap().queue(Side::Bid, 99), vec![(2, 3), (1, 6)]);
        // order 2 repriced: leaves 99, joins 100
        f.apply(&modify(2, 100, 3));
        let b = f.book().unwrap();
        assert_eq!(b.queue(Side::Bid, 99), vec![(1, 6)]);
        assert_eq!(b.best_bid(), Some((100, 3)));
        // modify to zero removes it
        f.apply(&modify(2, 100, 0));
        assert_eq!(f.book().unwrap().best_bid(), Some((99, 6)));
    }

    #[test]
    fn order_anomalies_are_counted_and_not_applied() {
        let mut f = Feed::new();
        f.apply(&osnap());
        assert_eq!(
            f.apply(&add(1, Side::Bid, 97, 1)),
            Applied::Anomaly(Anomaly::DuplicateAdd)
        );
        assert_eq!(f.apply(&del(42)), Applied::Anomaly(Anomaly::UnknownOrder));
        assert_eq!(
            f.apply(&modify(42, 99, 1)),
            Applied::Anomaly(Anomaly::UnknownOrder)
        );
        assert_eq!(
            f.apply(&delta(1, 1, Side::Bid, 99, 1)),
            Applied::Anomaly(Anomaly::WrongMode)
        );
        assert_eq!(f.anomalies(), 4);
        assert_eq!(f.book().unwrap().order_count(), 5);
        let mut l2 = Feed::new();
        l2.apply(&snap(None));
        assert_eq!(l2.apply(&del(1)), Applied::Anomaly(Anomaly::WrongMode));
    }

    #[test]
    fn reset_drops_the_book_until_a_snapshot() {
        let mut f = Feed::new();
        f.apply(&osnap());
        assert_eq!(f.apply(&Event::Reset), Applied::Reset);
        assert!(f.book().is_none());
        assert_eq!(f.resets(), 1);
        assert_eq!(f.apply(&del(1)), Applied::Unchanged);
        f.apply(&osnap());
        assert_eq!(f.book().unwrap().order_count(), 5);
    }
}
