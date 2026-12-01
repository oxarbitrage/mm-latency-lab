//! Order book with explicit sync states, sequence-gap detection and resync.
//!
//! A [`Feed`] starts [`SyncState::Unsynced`]. A [`Event::Snapshot`] makes it
//! [`SyncState::Synced`]. A [`Event::Delta`] carries a range of venue sequence
//! numbers `first..=last`:
//!
//! - `last <= applied`: stale (normal right after a snapshot), ignored;
//! - `first <= applied + 1 <= last`: continuous, applied;
//! - otherwise: a gap. The feed drops its book, goes `Unsynced` and waits for the
//!   next snapshot.
//!
//! A single-update venue simply uses `first == last`. A snapshot without a sequence
//! number (top-of-book or top-N polls) syncs the book, but a delta can't be checked
//! against it, so a delta after an unsequenced snapshot counts as a gap.
//!
//! Prices and quantities are integers (ticks and lots), so book levels can be map
//! keys and replays are exact.

use std::collections::BTreeMap;

/// Price in ticks.
pub type Px = i64;
/// Quantity in lots.
pub type Qty = u64;
/// Venue sequence number.
pub type Seq = u64;

/// Book side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// One market-data event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A book image. Replaces whatever the feed held.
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
    /// Level changes covering venue sequence numbers `first..=last`.
    Delta {
        /// First sequence number covered.
        first: Seq,
        /// Last sequence number covered.
        last: Seq,
        /// The level changes, applied in order.
        changes: Vec<Change>,
    },
    /// A trade print. Doesn't change the book.
    Trade {
        /// Trade price.
        px: Px,
        /// Trade quantity.
        qty: Qty,
        /// The taker's side, if known (`Bid` = buyer-initiated).
        taker: Option<Side>,
    },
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

/// What applying one event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The book changed.
    Updated,
    /// The book didn't change (a stale delta, a delta while unsynced, or a trade).
    Unchanged,
    /// A sequence gap: the book was dropped and the feed is now unsynced.
    Gap {
        /// Sequence number expected next (`None` if the book had no sequence).
        expected: Option<Seq>,
        /// First sequence number received.
        got: Seq,
    },
}

/// Price levels of one book.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Book {
    bids: BTreeMap<Px, Qty>,
    asks: BTreeMap<Px, Qty>,
    depth: Option<u32>,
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

    fn levels(&self, side: Side) -> &BTreeMap<Px, Qty> {
        match side {
            Side::Bid => &self.bids,
            Side::Ask => &self.asks,
        }
    }

    fn set(&mut self, side: Side, px: Px, qty: Qty) {
        let levels = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };
        if qty == 0 {
            levels.remove(&px);
        } else {
            levels.insert(px, qty);
        }
    }
}

/// A book plus its sync state.
#[derive(Debug, Clone)]
pub struct Feed {
    book: Book,
    state: SyncState,
    gaps: u64,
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

    /// Number of gaps seen so far.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// Apply one event.
    pub fn apply(&mut self, event: &Event) -> Applied {
        match event {
            Event::Trade { .. } => Applied::Unchanged,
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
            Event::Delta {
                first,
                last,
                changes,
            } => {
                let applied = match self.state {
                    SyncState::Unsynced => return Applied::Unchanged,
                    SyncState::Synced { applied } => applied,
                };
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
                        self.book = Book::default();
                        self.state = SyncState::Unsynced;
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

    #[test]
    fn starts_unsynced_and_ignores_deltas() {
        let mut f = Feed::new();
        assert_eq!(f.state(), SyncState::Unsynced);
        assert_eq!(f.apply(&delta(1, 1, Side::Bid, 99, 1)), Applied::Unchanged);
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
        let t = Event::Trade {
            px: 101,
            qty: 1,
            taker: Some(Side::Bid),
        };
        assert_eq!(f.apply(&t), Applied::Unchanged);
        assert_eq!(f.book().unwrap().best_ask(), Some((101, 3)));
    }
}
