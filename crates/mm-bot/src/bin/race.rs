//! Race market-making bots against each other on one venue.

use std::sync::Mutex;

use event_log::VenueClock;
use matching_sim::FillModel;
use mm_bot::race::{csv, run, table, Entry, Params, Row, Rules};
use mm_bot::{demo, Calibrator};

const USAGE: &str = "\
Race market-making bots against each other, each with its own strategy and latency.

  race [options] BOT BOT... FILE...      on your data (event format, .jsonl or .jsonl.gz)
  race [options] BOT BOT... --demo       on a built-in synthetic market

BOT is STRATEGY@MS, with MS the one-way latency in milliseconds. Strategies:
  join              quote at the best price
  inside:FLOOR_BPS  one tick inside the best price, no closer to mid than the floor
  fixed:BPS         a fixed distance from mid
  as:GAMMA          Avellaneda-Stoikov (on your data: also --sigma2 and --k)

Options:
  --round-robin         race every pair separately, not all bots together
  --blind               bots don't see each other's quotes
  --models pess,queue   fill models: pess (default), queue (order-level data), level
  --size BASE           order size, base currency (default 0.01)
  --q-max N             inventory limit, in orders (default 5)
  --requote TICKS       keep a quote this close to its target (default 25; inside: 0)
  --fee-bps F           maker fee (default 0)
  --taker-fee-bps F     fee of the takers who hit the bots, for the money table (default 0)
  --sigma2 X --k Y      Avellaneda-Stoikov fit (`sweep calibrate`)
  --threads N           files in parallel (default 4)
  --csv PATH            write every result";

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn one_file(file: &str, entries: &[Entry], rules: &Rules) -> Result<Vec<Row>, String> {
    let err = |e: &dyn std::fmt::Display| format!("{file}: {e}");
    let r = event_log::open(file).map_err(|e| err(&e))?;
    let h = r.header().clone();
    let units = (
        h.tick.parse().map_err(|e| err(&e))?,
        h.lot.parse().map_err(|e| err(&e))?,
    );
    let name = std::path::Path::new(file)
        .file_name()
        .map_or(file.into(), |n| n.to_string_lossy());
    let day = name.trim_end_matches(".gz").trim_end_matches(".jsonl");
    let ev = VenueClock::new(r, 2_000_000_000).map(|x| x.map(|(t, r)| (t, r.event)));
    run(day, units, ev, entries, rules)
}

fn main() -> std::process::ExitCode {
    match real_main() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn real_main() -> Res<()> {
    let mut rules = Rules::default();
    let mut p = Params::default();
    let (mut sigma2, mut k) = (None, None);
    let (mut bots, mut files) = (Vec::new(), Vec::new());
    let (mut use_demo, mut threads, mut out) = (false, 4usize, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut v = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--demo" => use_demo = true,
            "--round-robin" => rules.round_robin = true,
            "--blind" => rules.show_agents = false,
            "--models" => {
                rules.models = v()?
                    .split(',')
                    .map(|m| match m {
                        "pess" => Ok(FillModel::Pessimistic),
                        "queue" => Ok(FillModel::Queue),
                        "level" => Ok(FillModel::LevelQueue),
                        _ => Err(format!("unknown model {m} (pess, queue, level)")),
                    })
                    .collect::<Result<_, _>>()?
            }
            "--size" => p.size = v()?.parse()?,
            "--q-max" => p.q_max = v()?.parse()?,
            "--requote" => p.requote_ticks = v()?.parse()?,
            "--fee-bps" => rules.fee_bps = v()?.parse()?,
            "--taker-fee-bps" => rules.taker_fee_bps = v()?.parse()?,
            "--sigma2" => sigma2 = Some(v()?.parse()?),
            "--k" => k = Some(v()?.parse()?),
            "--threads" => threads = v()?.parse()?,
            "--csv" => out = Some(v()?),
            _ if a.starts_with('-') => return Err(format!("unknown option {a}").into()),
            _ if a.ends_with(".jsonl") || a.ends_with(".gz") => files.push(a),
            _ => bots.push(a),
        }
    }
    if bots.len() < 2 || use_demo != files.is_empty() {
        return Err(format!("need two or more bots, and either files or --demo\n\n{USAGE}").into());
    }
    p.as_fit = sigma2.zip(k);
    if use_demo && p.as_fit.is_none() {
        // fit Avellaneda–Stoikov on a different stretch of the same toy market
        let mut c = Calibrator::new();
        for (t, e) in demo::market(2, 3_600) {
            c.step(t, &e);
        }
        p.as_fit = c.finish().map(|c| (c.sigma2, c.k));
    }
    let entries = bots
        .iter()
        .map(|b| Entry::parse(b, &p))
        .collect::<Result<Vec<_>, _>>()?;

    let mut rows = if use_demo {
        println!(
            "Synthetic demo market, 1 hour: shows the tool, says nothing about real markets.\n"
        );
        let ev = demo::market(1, 3_600).into_iter().map(Ok::<_, String>);
        run("demo", (demo::TICK, demo::LOT), ev, &entries, &rules)?
    } else {
        let (next, done) = (Mutex::new(files.iter()), Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for _ in 0..threads.clamp(1, files.len()) {
                s.spawn(|| loop {
                    let Some(f) = next.lock().unwrap().next() else {
                        break;
                    };
                    let r = one_file(f, &entries, &rules);
                    eprintln!("done {f}");
                    done.lock().unwrap().push(r);
                });
            }
        });
        let all: Result<Vec<_>, _> = done.into_inner().unwrap().into_iter().collect();
        all?.concat()
    };
    rows.sort_by(|a, b| (a.race, &a.day).cmp(&(b.race, &b.day)));
    if let Some(path) = out {
        std::fs::write(path, csv(&rows, &entries, &rules))?;
    }
    print!("{}", table(&rows, &entries, &rules));
    Ok(())
}
