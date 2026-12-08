//! Your own strategy in a race. Copy this file and change `on_market`.
//!
//! `cargo run --release -p mm-bot --example my_strategy`
//!
//! This one quotes at the best price, but moves both quotes down when it is long and up
//! when it is short. It races the built-in `join`, which is faster, on the synthetic demo market.

use book_feed::{Book, Side};
use matching_sim::{Action, Fill, OpenOrder, Strategy};
use mm_bot::race::{run, table, Entry, Params, Rules};
use mm_bot::{cancel_all, demo, manage};

struct Leaning {
    /// Order size, lots.
    size: u64,
    /// Ticks to move both quotes per order of inventory.
    lean: i64,
    /// Inventory, lots.
    inventory: i64,
}

impl Strategy for Leaning {
    /// Called on every market update this bot sees, after its own delay.
    fn on_market(&mut self, _now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        let Some((bid, ask)) = book.and_then(|b| Some((b.best_bid()?.0, b.best_ask()?.0))) else {
            return cancel_all(orders);
        };
        let shift = -self.lean * self.inventory / self.size as i64;
        // never quote through the other side of the book
        let my_bid = (bid + shift).min(ask - 1);
        let my_ask = (ask + shift).max(bid + 1);
        // place, keep or cancel orders so that one rests near each target price
        let targets = [(Side::Bid, Some(my_bid)), (Side::Ask, Some(my_ask))];
        manage(targets, self.size, 2, orders)
    }

    fn on_fill(&mut self, f: &Fill) {
        self.inventory += match f.side {
            Side::Bid => f.qty as i64,
            Side::Ask => -(f.qty as i64),
        };
    }
}

fn main() -> Result<(), String> {
    let entries = [
        Entry::new("leaning", 5.0, |lot| Leaning {
            size: (0.01 / lot).round() as u64,
            lean: 3,
            inventory: 0,
        }),
        Entry::parse("join@1", &Params::default())?,
    ];
    let rules = Rules::default();
    let events = demo::market(1, 3_600).into_iter().map(Ok::<_, String>);
    let rows = run("demo", (demo::TICK, demo::LOT), events, &entries, &rules)?;
    print!("{}", table(&rows, &entries, &rules));
    Ok(())
}
