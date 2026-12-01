//! Replay event files through a `book-feed` and print consistency statistics.
//!
//! `cargo run --release -p event-log --example replay_stats -- FILE...`
//!
//! Files are replayed in the order given, through one feed, so consecutive files of
//! one market continue each other.

use std::collections::{BTreeMap, HashMap, HashSet};

use book_feed::{Anomaly, Applied, Event, Feed, OrderEvent};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        return Err("usage: replay_stats FILE...".into());
    }
    let mut feed = Feed::new();
    let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
    let mut results: BTreeMap<String, u64> = BTreeMap::new();
    let (mut first_t, mut last_t, mut synced_ns, mut crossed_ns) = (None, 0u64, 0u64, 0u64);
    let (mut trades, mut trades_maker_known, mut trades_maker_resting) = (0u64, 0u64, 0u64);
    let mut was_synced_crossed: Option<(bool, bool)> = None;
    // Where the maker of each trade was: resting, deleted shortly before, or never seen.
    let mut deleted_at: HashMap<u64, u64> = HashMap::new();
    let mut seen: HashSet<u64> = HashSet::new();
    let mut maker: BTreeMap<&str, u64> = BTreeMap::new();
    let mut cross_start: Option<u64> = None;
    let mut cross_ms: Vec<f64> = Vec::new();
    for f in &files {
        let r = event_log::open(f)?;
        eprintln!("{f}: {} {}", r.header().venue, r.header().symbol);
        for rec in r {
            let rec = rec?;
            first_t.get_or_insert(rec.recv_ns);
            if let Some((synced, crossed)) = was_synced_crossed {
                let dt = rec.recv_ns - last_t;
                if synced {
                    synced_ns += dt;
                }
                if crossed {
                    crossed_ns += dt;
                }
            }
            last_t = rec.recv_ns;
            let kind = match &rec.event {
                Event::Snapshot { .. } => "snap",
                Event::OrderSnapshot { .. } => "osnap",
                Event::Delta { .. } => "delta",
                Event::Order(_) => "order",
                Event::Trade { .. } => "trade",
                Event::Reset => "reset",
            };
            *kinds.entry(kind).or_default() += 1;
            if let Event::Trade { maker_order, .. } = &rec.event {
                trades += 1;
                if let (Some(id), Some(book)) = (maker_order, feed.book()) {
                    trades_maker_known += 1;
                    let cat = if book.order(*id).is_some() {
                        trades_maker_resting += 1;
                        "resting"
                    } else if let Some(d) = deleted_at.get(id) {
                        match (rec.recv_ns - d) / 1_000_000 {
                            0..=5 => "deleted <=5ms before",
                            6..=100 => "deleted <=100ms before",
                            _ => "deleted >100ms before",
                        }
                    } else if seen.contains(id) {
                        "seen, not resting"
                    } else {
                        "never seen"
                    };
                    *maker.entry(cat).or_default() += 1;
                }
            }
            let out = feed.apply(&rec.event);
            match &rec.event {
                Event::Order(OrderEvent::Delete { id }) => {
                    deleted_at.insert(*id, rec.recv_ns);
                }
                Event::Order(OrderEvent::Add { id, .. }) => {
                    seen.insert(*id);
                }
                Event::OrderSnapshot { bids, asks } => {
                    seen.extend(bids.iter().chain(asks).map(|o| o.id));
                }
                _ => {}
            }
            let label = match out {
                Applied::Anomaly(Anomaly::DuplicateAdd) => "anomaly:duplicate-add".to_string(),
                Applied::Anomaly(Anomaly::UnknownOrder) => "anomaly:unknown-order".to_string(),
                Applied::Anomaly(Anomaly::WrongMode) => "anomaly:wrong-mode".to_string(),
                Applied::Gap { .. } => "gap".to_string(),
                other => format!("{other:?}").to_lowercase(),
            };
            *results.entry(label).or_default() += 1;
            let book = feed.book();
            let crossed = book.is_some_and(|b| match (b.best_bid(), b.best_ask()) {
                (Some((bp, _)), Some((ap, _))) => bp >= ap,
                _ => false,
            });
            match (crossed, cross_start) {
                (true, None) => cross_start = Some(rec.recv_ns),
                (false, Some(s)) => {
                    cross_ms.push((rec.recv_ns - s) as f64 / 1e6);
                    cross_start = None;
                }
                _ => {}
            }
            was_synced_crossed = Some((book.is_some(), crossed));
        }
    }
    let span = last_t.saturating_sub(first_t.unwrap_or(last_t)) as f64;
    let pct = |x: u64| {
        if span > 0.0 {
            100.0 * x as f64 / span
        } else {
            0.0
        }
    };
    println!("span_h         {:.2}", span / 3.6e12);
    println!("events         {kinds:?}");
    println!("results        {results:?}");
    println!("synced_pct     {:.3}", pct(synced_ns));
    println!("crossed_pct    {:.4}", pct(crossed_ns));
    println!(
        "trades         {trades} (maker id known while synced: {trades_maker_known}, found resting: {trades_maker_resting})"
    );
    println!("trade makers   {maker:?}");
    cross_ms.sort_by(f64::total_cmp);
    if !cross_ms.is_empty() {
        let q = |p: f64| cross_ms[((cross_ms.len() - 1) as f64 * p) as usize];
        let long: Vec<f64> = cross_ms.iter().copied().filter(|x| *x > 1000.0).collect();
        println!(
            "crossed eps    {} (ms p50 {:.1} p90 {:.1} p99 {:.1} max {:.0}); >1 s: {} totalling {:.0} s",
            cross_ms.len(),
            q(0.5),
            q(0.9),
            q(0.99),
            q(1.0),
            long.len(),
            long.iter().sum::<f64>() / 1e3
        );
    }
    println!(
        "gaps/resets/anomalies {}/{}/{}",
        feed.gaps(),
        feed.resets(),
        feed.anomalies()
    );
    if let Some(b) = feed.book() {
        println!(
            "final          bid {:?} ask {:?} orders {}",
            b.best_bid(),
            b.best_ask(),
            b.order_count()
        );
    }
    Ok(())
}
