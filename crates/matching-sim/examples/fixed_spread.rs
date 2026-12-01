//! Run a fixed-spread quoter over event files, under both fill models at once.
//!
//! ```text
//! cargo run --release -p matching-sim --example fixed_spread -- \
//!     [--join] [--off-bps 2] [--size 0.01] [--max-inv 0.05] [--requote-bps 1] [--latency-ms 0] [--fee-bps 0] FILE...
//! ```
//!
//! The quoter keeps one bid at `mid × (1 − off)` and one ask at `mid × (1 + off)`, never
//! crossing the book (with `--join`: at the best bid and ask, joining their queues), re-quotes when its target moves by more than `requote`, and stops
//! adding to a side once |inventory| reaches `max-inv`. It cancels everything while the
//! feed is unsynced. It is a baseline for checking the simulator, not a strategy.

use book_feed::{Book, Side};
use matching_sim::{Action, Config, FillModel, OpenOrder, Sim, Strategy};

struct FixedSpread {
    join: bool,
    off: f64,
    requote: f64,
    size: u64,
    max_inv: i64,
    inv: i64,
}

impl FixedSpread {
    fn target(&self, side: Side, book: &Book) -> Option<i64> {
        let (b, _) = book.best_bid()?;
        let (a, _) = book.best_ask()?;
        let mid = (a + b) as f64 / 2.0;
        if self.join {
            return Some(match side {
                Side::Bid => b,
                Side::Ask => a,
            });
        }
        Some(match side {
            Side::Bid => ((mid * (1.0 - self.off)).floor() as i64).min(a - 1),
            Side::Ask => ((mid * (1.0 + self.off)).ceil() as i64).max(b + 1),
        })
    }
}

impl Strategy for FixedSpread {
    fn on_market(&mut self, _now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        let mut out = Vec::new();
        let Some(book) = book else {
            for o in orders.iter().filter(|o| !o.cancelling) {
                out.push(Action::Cancel(o.id));
            }
            return out;
        };
        for side in [Side::Bid, Side::Ask] {
            let mine: Vec<&OpenOrder> = orders
                .iter()
                .filter(|o| o.side == side && !o.cancelling)
                .collect();
            let allowed = match side {
                Side::Bid => self.inv < self.max_inv,
                Side::Ask => self.inv > -self.max_inv,
            };
            let target = self.target(side, book);
            let keep = |o: &&OpenOrder| {
                allowed
                    && target.is_some_and(|t| ((o.px - t).abs() as f64) <= self.requote * t as f64)
            };
            let mut kept = false;
            for o in &mine {
                if !kept && keep(o) {
                    kept = true;
                } else {
                    out.push(Action::Cancel(o.id));
                }
            }
            // place only once nothing on this side is in flight or being cancelled
            let busy = orders
                .iter()
                .any(|o| o.side == side && (o.cancelling || !o.live));
            if !kept && allowed && !busy {
                if let Some(px) = target {
                    out.push(Action::Place {
                        side,
                        px,
                        qty: self.size,
                    });
                }
            }
        }
        out
    }

    fn on_fill(&mut self, f: &matching_sim::Fill) {
        self.inv += match f.side {
            Side::Bid => f.qty as i64,
            Side::Ask => -(f.qty as i64),
        };
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1).peekable();
    let (mut off_bps, mut size, mut max_inv, mut requote_bps, mut latency_ms, mut fee_bps) =
        (2.0, 0.01, 0.05, 1.0, 0.0, 0.0);
    let mut files = Vec::new();
    let mut join = false;
    while let Some(a) = args.next() {
        let mut val = |name: &str| -> Result<f64, Box<dyn std::error::Error>> {
            Ok(args
                .next()
                .ok_or(format!("{name} needs a value"))?
                .parse()?)
        };
        match a.as_str() {
            "--join" => join = true,
            "--off-bps" => off_bps = val(&a)?,
            "--size" => size = val(&a)?,
            "--max-inv" => max_inv = val(&a)?,
            "--requote-bps" => requote_bps = val(&a)?,
            "--latency-ms" => latency_ms = val(&a)?,
            "--fee-bps" => fee_bps = val(&a)?,
            _ => files.push(a),
        }
    }
    if files.is_empty() {
        return Err("usage: fixed_spread [options] FILE...".into());
    }
    let header = event_log::open(&files[0])?.header().clone();
    let (tick, lot): (f64, f64) = (header.tick.parse()?, header.lot.parse()?);
    let lots = |x: f64| (x / lot).round() as u64;
    let make = |model| {
        let cfg = Config {
            model,
            order_latency_ns: (latency_ms * 1e6) as u64,
            maker_fee_bps: fee_bps,
            tick,
            lot,
            ..Config::default()
        };
        let q = FixedSpread {
            join,
            off: off_bps / 1e4,
            requote: requote_bps / 1e4,
            size: lots(size),
            max_inv: lots(max_inv) as i64,
            inv: 0,
        };
        (cfg.clone(), Sim::new(cfg, q))
    };
    let mut sims = [make(FillModel::Pessimistic), make(FillModel::Queue)];
    let (mut first, mut last) = (None, 0);
    for f in &files {
        for rec in event_log::open(f)? {
            let rec = rec?;
            first.get_or_insert(rec.recv_ns);
            last = rec.recv_ns;
            for (_, sim) in &mut sims {
                sim.step(rec.recv_ns, &rec.event);
            }
        }
    }
    let hours = (last - first.unwrap_or(last)) as f64 / 3.6e12;
    println!(
        "{} {}: {:.1} h; {}, size {size}, max inv {max_inv}, requote {requote_bps} bps, latency {latency_ms} ms, maker fee {fee_bps} bps",
        header.venue,
        header.symbol,
        hours,
        if join { "join the touch".to_string() } else { format!("off {off_bps} bps") }
    );
    println!(
        "{:<12} {:>7} {:>7} {:>9} {:>6} {:>12} {:>10} {:>10} {:>9}  markout bps (1s/10s/60s)",
        "model", "placed", "reject", "cancels", "fills", "volume", "fees", "pnl", "inv"
    );
    for (cfg, sim) in sims {
        let r = sim.finish();
        let vol = r.volume(&cfg);
        let mk: Vec<String> = r
            .markouts
            .iter()
            .map(|(_, n, sum)| {
                if *n == 0 || vol == 0.0 {
                    "-".into()
                } else {
                    format!("{:.2}", sum / vol * 1e4)
                }
            })
            .collect();
        println!(
            "{:<12} {:>7} {:>7} {:>9} {:>6} {:>12.2} {:>10.2} {:>10.2} {:>9.4}  {}",
            format!("{:?}", cfg.model),
            r.placed,
            r.rejected,
            r.cancels,
            r.fills.len(),
            vol,
            r.fees,
            r.pnl(&cfg),
            r.inventory as f64 * lot,
            mk.join(" / ")
        );
    }
    Ok(())
}
