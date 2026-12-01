//! Order book with explicit sync states, sequence-gap detection and resync.
//!
//! A [`Feed`] starts [`SyncState::Unsynced`]. A [`Event::Snapshot`] makes it
//! [`SyncState::Synced`]. A [`Event::Delta`] whose sequence number is not exactly
//! `last + 1` is a gap: the feed drops its book, goes `Unsynced` and waits for the
//! next snapshot. Deltas at or below the snapshot's sequence are stale and ignored.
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
    /// Bids.
    Bid,
    /// Asks.
    Ask,
}

/// One market-data event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Full book. Replaces whatever the feed held.
    Snapshot {
        /// Sequence number of the snapshot.
        seq: Seq,
        /// `(price, qty)` bid levels.
        bids: Vec<(Px, Qty)>,
        /// `(price, qty)` ask levels.
        asks: Vec<(Px, Qty)>,
    },
    /// Set one level's quantity; `qty == 0` removes the level.
    Delta {
        /// Sequence number; must be exactly the previous one plus one.
        seq: Seq,
        /// Side of the level.
        side: Side,
        /// Level price.
        px: Px,
        /// New quantity at that level.
        qty: Qty,
    },
}

/// Whether the book can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    /// No valid book: consumers must not quote.
    Unsynced,
    /// The book reflects every update up to `last_seq`.
    Synced {
        /// Last applied sequence number.
        last_seq: Seq,
    },
}

/// What applying one event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The book changed.
    Updated,
    /// A stale or pre-snapshot event; nothing changed.
    Ignored,
    /// A sequence gap: the book was dropped and the feed is now unsynced.
    Gap {
        /// Sequence number expected.
        expected: Seq,
        /// Sequence number received.
        got: Seq,
    },
}

/// Price levels of one book.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Book {
    bids: BTreeMap<Px, Qty>,
    asks: BTreeMap<Px, Qty>,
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

    /// Displayed quantity at a price on one side.
    pub fn qty_at(&self, side: Side, px: Px) -> Qty {
        self.levels(side).get(&px).copied().unwrap_or(0)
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
        match (event, self.state) {
            (Event::Snapshot { seq, bids, asks }, _) => {
                self.book = Book::default();
                for &(px, qty) in bids {
                    self.book.set(Side::Bid, px, qty);
                }
                for &(px, qty) in asks {
                    self.book.set(Side::Ask, px, qty);
                }
                self.state = SyncState::Synced { last_seq: *seq };
                Applied::Updated
            }
            (Event::Delta { .. }, SyncState::Unsynced) => Applied::Ignored,
            (Event::Delta { seq, side, px, qty }, SyncState::Synced { last_seq }) => {
                if *seq <= last_seq {
                    Applied::Ignored
                } else if *seq == last_seq + 1 {
                    self.book.set(*side, *px, *qty);
                    self.state = SyncState::Synced { last_seq: *seq };
                    Applied::Updated
                } else {
                    self.book = Book::default();
                    self.state = SyncState::Unsynced;
                    self.gaps += 1;
                    Applied::Gap {
                        expected: last_seq + 1,
                        got: *seq,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(seq: Seq) -> Event {
        Event::Snapshot {
            seq,
            bids: vec![(99, 5), (98, 7)],
            asks: vec![(101, 3), (102, 4)],
        }
    }

    fn delta(seq: Seq, side: Side, px: Px, qty: Qty) -> Event {
        Event::Delta { seq, side, px, qty }
    }

    #[test]
    fn starts_unsynced_and_ignores_deltas() {
        let mut f = Feed::new();
        assert_eq!(f.state(), SyncState::Unsynced);
        assert_eq!(f.apply(&delta(1, Side::Bid, 99, 1)), Applied::Ignored);
        assert!(f.book().is_none());
    }

    #[test]
    fn snapshot_then_in_order_deltas() {
        let mut f = Feed::new();
        f.apply(&snap(10));
        assert_eq!(f.book().unwrap().best_bid(), Some((99, 5)));
        assert_eq!(f.apply(&delta(11, Side::Bid, 100, 2)), Applied::Updated);
        assert_eq!(f.apply(&delta(12, Side::Ask, 101, 0)), Applied::Updated);
        let b = f.book().unwrap();
        assert_eq!(b.best_bid(), Some((100, 2)));
        assert_eq!(b.best_ask(), Some((102, 4)));
        assert_eq!(f.state(), SyncState::Synced { last_seq: 12 });
    }

    #[test]
    fn stale_deltas_after_snapshot_are_ignored() {
        let mut f = Feed::new();
        f.apply(&snap(10));
        assert_eq!(f.apply(&delta(9, Side::Bid, 99, 1)), Applied::Ignored);
        assert_eq!(f.apply(&delta(10, Side::Bid, 99, 1)), Applied::Ignored);
        assert_eq!(f.book().unwrap().qty_at(Side::Bid, 99), 5);
    }

    #[test]
    fn gap_drops_book_until_next_snapshot() {
        let mut f = Feed::new();
        f.apply(&snap(10));
        assert_eq!(
            f.apply(&delta(12, Side::Bid, 99, 1)),
            Applied::Gap {
                expected: 11,
                got: 12
            }
        );
        assert_eq!(f.state(), SyncState::Unsynced);
        assert!(f.book().is_none());
        assert_eq!(f.gaps(), 1);
        assert_eq!(f.apply(&delta(13, Side::Bid, 99, 1)), Applied::Ignored);
        f.apply(&snap(20));
        assert_eq!(f.apply(&delta(21, Side::Bid, 99, 1)), Applied::Updated);
        assert_eq!(f.book().unwrap().best_bid(), Some((99, 1)));
    }
}
