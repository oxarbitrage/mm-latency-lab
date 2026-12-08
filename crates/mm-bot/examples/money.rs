//! Who gets the money in the recorded trades of one market: makers, takers or the
//! exchange. Method: `docs/MONEY.md`.
//!
//! `cargo run --release -p mm-bot --example money -- day1.jsonl.gz day2.jsonl.gz`

use event_log::VenueClock;
use mm_bot::money::{Split, Trades};
use mm_bot::race::mean_se;

fn one_file(file: &str) -> Result<Split, Box<dyn std::error::Error>> {
    let r = event_log::open(file)?;
    let h = r.header().clone();
    let mut m = Trades::new(h.tick.parse()?, h.lot.parse()?);
    for x in VenueClock::new(r, 2_000_000_000) {
        let (t, r) = x?;
        m.step(t, &r.event);
    }
    Ok(m.finish())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        return Err("usage: money FILE... (one market, one file per day)".into());
    }
    let mut days = Vec::new();
    for f in &files {
        days.push(one_file(f)?);
    }
    let sum = |f: fn(&Split) -> u64| days.iter().map(f).sum::<u64>();
    let value: f64 = days.iter().map(|d| d.value).sum();
    let left: f64 = days.iter().map(|d| d.left_out_value).sum();
    println!(
        "{} trades used, {:.0} traded per file. Left out: {} no side, {} no mid before, {} no horizon ({:.2} % of value)\n",
        sum(|d| d.used),
        value / days.len() as f64,
        sum(|d| d.no_side),
        sum(|d| d.no_mid),
        sum(|d| d.no_horizon),
        left / (left + value) * 100.0,
    );
    println!("Makers' side before fees, quote currency; mean per file ± standard error.");
    println!("The takers' side is the same with the sign flipped.\n");
    println!("{:<34}{:>20}{:>24}", "", "per 10,000 traded", "per file");
    let line = |name: &str, f: &dyn Fn(&Split) -> f64| {
        let (a, ae) = mean_se(days.iter().map(|d| f(d) / d.value * 1e4));
        let (b, be) = mean_se(days.iter().map(f));
        println!(
            "{name:<34}{:>20}{:>24}",
            format!("{a:.3} ± {ae:.3}"),
            format!("{b:.1} ± {be:.1}")
        );
    };
    line("half-spread earned", &|d| d.half_spread);
    for (k, h) in ["1 s", "10 s", "60 s"].iter().enumerate() {
        line(&format!("price move after {h}"), &|d| {
            d.maker[k] - d.half_spread
        });
        line(&format!("total at {h}"), &|d| d.maker[k]);
        line(&format!("total at {h}, prevailing mid"), &|d| {
            d.maker_prevailing[k]
        });
    }
    Ok(())
}
