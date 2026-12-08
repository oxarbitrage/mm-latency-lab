//! Calibrate, and sweep strategies × fill models × latencies over day files.
//!
//! ```text
//! # σ², k, A on the calibration days (venue clock)
//! cargo run --release -p mm-bot --example sweep -- calibrate DAY_FILE...
//!
//! # one row per (day, strategy, model, latency) to --csv, and a summary across days
//! cargo run --release -p mm-bot --example sweep -- run \
//!     --sigma2 S --k K --size 0.01 --q-max 5 --requote-ticks 25 --tau 30 \
//!     --lat-ms 0,0.1,1,10 --strategy as:1e-4 --strategy join [--threads 10] [--csv out.csv] \
//!     [--field join@1 ...] DAY_FILE...
//! ```
//!
//! Latency is one-way and symmetric: the bot sees market data and fills `L` after the
//! venue, and its orders reach the venue `L` after it sends them (round trip `2L`).
//! Replays run on the venue's clock (`event_log::VenueClock`, 2 s re-ordering window).
//! Each day is an independent run that starts flat.
//!
//! `--field SPEC@MS` (repeatable) adds simulated competitors (step 4): every run then has
//! our strategy at latency `L` plus each field agent at its own fixed latency, all on the
//! same venue (`Sim::with_agents`). Our rows are labelled `SPEC+FIELD`; each field agent
//! also gets rows, labelled `field:SPEC@MS`, keyed by *our* latency. `--show-agents`
//! turns on the joint book (step 4b): agents see each other's quotes. `--models pess,queue,level`
//! picks the fill models (default `pess,queue`; `level` estimates the queue on level books).
//! `--fee-bps F` charges a maker fee (default 0: gross P&L). `--fills-csv PATH` writes every
//! fill of our strategy (not the field agents'). `--feed-ms F` gives our strategy a feed delay of
//! `F` while `--lat-ms` stays its order delay.
//!
//! Strategies: `as:GAMMA` (Avellaneda–Stoikov), `join` (the touch), `fixed:BPS` (a fixed
//! distance from mid), `inside:FLOOR_BPS` (one tick inside the best price, not closer to
//! mid than the floor).

use std::fmt::Write as _;
use std::sync::Mutex;

use book_feed::Book;
use event_log::VenueClock;
use matching_sim::{Action, Config, Fill, FillModel, Latency, OpenOrder, Report, Sim, Strategy};
use mm_bot::{AsParams, AvellanedaStoikov, Calibrator, FixedSpread, Inside};

type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
enum Bot {
    As(AvellanedaStoikov),
    Fixed(FixedSpread),
    Inside(Inside),
}

impl Strategy for Bot {
    fn on_market(&mut self, now: u64, book: Option<&Book>, orders: &[OpenOrder]) -> Vec<Action> {
        match self {
            Bot::As(s) => s.on_market(now, book, orders),
            Bot::Fixed(s) => s.on_market(now, book, orders),
            Bot::Inside(s) => s.on_market(now, book, orders),
        }
    }
    fn on_fill(&mut self, f: &Fill) {
        match self {
            Bot::As(s) => s.on_fill(f),
            Bot::Fixed(s) => s.on_fill(f),
            Bot::Inside(s) => s.on_fill(f),
        }
    }
}

struct Opts {
    sigma2: f64,
    k: f64,
    size: f64,
    q_max: i64,
    requote: i64,
    tau: f64,
    lats: Vec<f64>,
    strategies: Vec<String>,
    threads: usize,
    csv: Option<String>,
    fills_csv: Option<String>,
    /// Our feed delay if it differs from the order delay (`--lat-ms`).
    feed_ms: Option<f64>,
    field: Vec<(String, f64)>,
    show_agents: bool,
    models: Vec<FillModel>,
    fee_bps: f64,
    files: Vec<String>,
}

fn venue_records(
    file: &str,
) -> Res<(
    event_log::Header,
    VenueClock<impl Iterator<Item = Result<event_log::Record, event_log::Error>>>,
)> {
    let r = event_log::open(file)?;
    let h = r.header().clone();
    Ok((h, VenueClock::new(r, 2_000_000_000)))
}

fn calibrate(files: &[String]) -> Res<()> {
    let mut c = Calibrator::new();
    let mut tick = 0.0;
    for f in files {
        let (h, recs) = venue_records(f)?;
        tick = h.tick.parse()?;
        for x in recs {
            let (t, r) = x?;
            c.step(t, &r.event);
        }
    }
    let cal = c.finish().ok_or("not enough data")?;
    println!(
        "hours {:.1}  trades {}  sigma2 {:.2} ticks²/s (σ {:.2} ticks/√s = {:.4} quote/√s)  k {:.5} /tick  A {:.4} /s  median trade depth {:.1} ticks",
        cal.hours,
        cal.trades,
        cal.sigma2,
        cal.sigma2.sqrt(),
        cal.sigma2.sqrt() * tick,
        cal.k,
        cal.a,
        cal.median_depth
    );
    println!("--sigma2 {:.4} --k {:.6}", cal.sigma2, cal.k);
    Ok(())
}

fn make_bot(spec: &str, o: &Opts, lot: f64) -> Res<Bot> {
    let size = (o.size / lot).round() as u64;
    if spec == "join" {
        return Ok(Bot::Fixed(FixedSpread {
            off_bps: None,
            size,
            q_max: o.q_max,
            requote_ticks: o.requote,
            inventory: 0,
        }));
    }
    if let Some(g) = spec.strip_prefix("as:") {
        return Ok(Bot::As(AvellanedaStoikov::new(AsParams {
            gamma: g.parse()?,
            sigma2: o.sigma2,
            k: o.k,
            tau_s: o.tau,
            size,
            q_max: o.q_max,
            requote_ticks: o.requote,
        })));
    }
    if let Some(b) = spec.strip_prefix("fixed:") {
        return Ok(Bot::Fixed(FixedSpread {
            off_bps: Some(b.parse()?),
            size,
            q_max: o.q_max,
            requote_ticks: o.requote,
            inventory: 0,
        }));
    }
    if let Some(b) = spec.strip_prefix("inside:") {
        return Ok(Bot::Inside(Inside {
            floor_bps: b.parse()?,
            size,
            q_max: o.q_max,
            inventory: 0,
        }));
    }
    Err(format!("unknown strategy {spec}").into())
}

struct Row {
    day: String,
    strategy: String,
    model: FillModel,
    lat_ms: f64,
    hours: f64,
    placed: u64,
    rejected: u64,
    cancels: u64,
    fills: usize,
    volume: f64,
    pnl: f64,
    max_inv: f64,
    mean_inv: f64,
    markouts_bps: Vec<f64>,
    late: u64,
    /// `--fills-csv` lines.
    fill_lines: String,
}

fn ms_to_ns(ms: f64) -> u64 {
    (ms * 1e6).round() as u64
}

fn row(
    day: &str,
    strategy: String,
    lat_ms: f64,
    hours: f64,
    late: u64,
    cfg: &Config,
    r: &Report,
) -> Row {
    let vol = r.volume(cfg);
    Row {
        day: day.to_string(),
        strategy,
        model: cfg.model,
        lat_ms,
        hours,
        placed: r.placed,
        rejected: r.rejected,
        cancels: r.cancels,
        fills: r.fills.len(),
        volume: vol,
        pnl: r.pnl(cfg),
        max_inv: r.max_abs_inventory as f64 * cfg.lot,
        mean_inv: r.mean_abs_inventory(cfg),
        markouts_bps: r
            .markouts
            .iter()
            .map(|(_, n, s)| {
                if *n > 0 && vol > 0.0 {
                    s / vol * 1e4
                } else {
                    f64::NAN
                }
            })
            .collect(),
        late,
        fill_lines: String::new(),
    }
}

fn run_day(file: &str, o: &Opts) -> Res<Vec<Row>> {
    let (h, mut recs) = venue_records(file)?;
    let (tick, lot): (f64, f64) = (h.tick.parse()?, h.lot.parse()?);
    let day = std::path::Path::new(file)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(file)
        .trim_end_matches(".jsonl.gz")
        .to_string();
    let mut sims = Vec::new();
    for spec in &o.strategies {
        for &model in &o.models {
            for &lat in &o.lats {
                let ns = ms_to_ns(lat);
                let cfg = Config {
                    model,
                    order_latency_ns: ns,
                    feed_latency_ns: ns,
                    show_agents: o.show_agents,
                    maker_fee_bps: o.fee_bps,
                    tick,
                    lot,
                    ..Config::default()
                };
                let ours = Latency {
                    order_ns: ns,
                    feed_ns: o.feed_ms.map_or(ns, ms_to_ns),
                };
                let mut agents = vec![(ours, make_bot(spec, o, lot)?)];
                for (fspec, flat) in &o.field {
                    agents.push((
                        Latency::symmetric(ms_to_ns(*flat)),
                        make_bot(fspec, o, lot)?,
                    ));
                }
                sims.push((
                    spec.clone(),
                    lat,
                    cfg.clone(),
                    Sim::with_agents(cfg, agents),
                ));
            }
        }
    }
    let (mut first, mut last) = (None, 0);
    for x in recs.by_ref() {
        let (t, r) = x?;
        first.get_or_insert(t);
        last = t;
        for s in &mut sims {
            s.3.step(t, &r.event);
        }
    }
    let hours = (last - first.unwrap_or(last)) as f64 / 3.6e12;
    let late = recs.late();
    let field: Vec<String> = o.field.iter().map(|(f, l)| format!("{f}@{l}")).collect();
    let mut rows = Vec::new();
    for (spec, lat, cfg, sim) in sims {
        let reports = sim.finish_all();
        let ours = if field.is_empty() {
            spec
        } else {
            format!("{spec}+{}", field.join("+"))
        };
        let mut ours = row(&day, ours, lat, hours, late, &cfg, &reports[0]);
        if o.fills_csv.is_some() {
            for f in &reports[0].fills {
                let _ = writeln!(
                    ours.fill_lines,
                    "{},{},{:?},{},{},{},{},{},{},{}",
                    ours.day,
                    ours.strategy,
                    ours.model,
                    lat,
                    f.t,
                    if f.side == book_feed::Side::Bid {
                        1
                    } else {
                        -1
                    },
                    f.px as f64 * tick,
                    f.qty as f64 * lot,
                    f.fee,
                    f.mid.map_or(f64::NAN, |m| m * tick)
                );
            }
        }
        rows.push(ours);
        for (name, r) in field.iter().zip(&reports[1..]) {
            rows.push(row(
                &day,
                format!("field:{name}"),
                lat,
                hours,
                late,
                &cfg,
                r,
            ));
        }
    }
    Ok(rows)
}

fn parse(mut args: impl Iterator<Item = String>) -> Res<Opts> {
    let mut o = Opts {
        sigma2: f64::NAN,
        k: f64::NAN,
        size: 0.01,
        q_max: 5,
        requote: 25,
        tau: 30.0,
        lats: vec![0.0],
        strategies: Vec::new(),
        threads: 8,
        csv: None,
        fills_csv: None,
        feed_ms: None,
        field: Vec::new(),
        show_agents: false,
        models: vec![FillModel::Pessimistic, FillModel::Queue],
        fee_bps: 0.0,
        files: Vec::new(),
    };
    while let Some(a) = args.next() {
        let mut v = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--sigma2" => o.sigma2 = v()?.parse()?,
            "--k" => o.k = v()?.parse()?,
            "--size" => o.size = v()?.parse()?,
            "--q-max" => o.q_max = v()?.parse()?,
            "--requote-ticks" => o.requote = v()?.parse()?,
            "--tau" => o.tau = v()?.parse()?,
            "--lat-ms" => o.lats = v()?.split(',').map(str::parse).collect::<Result<_, _>>()?,
            "--strategy" => o.strategies.push(v()?),
            "--threads" => o.threads = v()?.parse()?,
            "--csv" => o.csv = Some(v()?),
            "--feed-ms" => o.feed_ms = Some(v()?.parse()?),
            "--fills-csv" => o.fills_csv = Some(v()?),
            "--show-agents" => o.show_agents = true,
            "--fee-bps" => o.fee_bps = v()?.parse()?,
            "--models" => {
                o.models = v()?
                    .split(',')
                    .map(|m| match m {
                        "pess" => Ok(FillModel::Pessimistic),
                        "queue" => Ok(FillModel::Queue),
                        "level" => Ok(FillModel::LevelQueue),
                        _ => Err(format!("unknown model {m} (pess, queue, level)")),
                    })
                    .collect::<Result<_, _>>()?
            }
            "--field" => {
                let f = v()?;
                let (spec, ms) = f.rsplit_once('@').ok_or("--field needs SPEC@MS")?;
                o.field.push((spec.to_string(), ms.parse()?));
            }
            _ => o.files.push(a),
        }
    }
    Ok(o)
}

fn main() -> Res<()> {
    let mut args = std::env::args().skip(1);
    let cmd = args.next().ok_or("usage: sweep calibrate|run ...")?;
    let o = parse(args)?;
    if cmd == "calibrate" {
        return calibrate(&o.files);
    }
    if o.strategies.is_empty() || o.files.is_empty() {
        return Err("run needs --strategy and day files".into());
    }
    let rows: Mutex<Vec<Row>> = Mutex::new(Vec::new());
    let errors: Mutex<Vec<String>> = Mutex::new(Vec::new());
    for chunk in o.files.chunks(o.threads.max(1)) {
        std::thread::scope(|s| {
            for f in chunk {
                let (rows, errors, o) = (&rows, &errors, &o);
                s.spawn(move || match run_day(f, o) {
                    Ok(r) => {
                        eprintln!("done {f}");
                        rows.lock().unwrap().extend(r)
                    }
                    Err(e) => errors.lock().unwrap().push(format!("{f}: {e}")),
                });
            }
        });
    }
    let errors = errors.into_inner().unwrap();
    if !errors.is_empty() {
        return Err(errors.join("; ").into());
    }
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by(|a, b| {
        (&a.strategy, format!("{:?}", a.model), &a.day)
            .cmp(&(&b.strategy, format!("{:?}", b.model), &b.day))
            .then(a.lat_ms.total_cmp(&b.lat_ms))
    });
    if let Some(path) = &o.csv {
        let mut out = String::from(
            "day,strategy,model,lat_ms,hours,placed,rejected,cancels,fills,volume,pnl,max_inv,mean_abs_inv,mo1s_bps,mo10s_bps,mo60s_bps,late\n",
        );
        for r in &rows {
            let _ = writeln!(
                out,
                "{},{},{:?},{},{:.3},{},{},{},{},{:.2},{:.4},{:.6},{:.6},{:.4},{:.4},{:.4},{}",
                r.day,
                r.strategy,
                r.model,
                r.lat_ms,
                r.hours,
                r.placed,
                r.rejected,
                r.cancels,
                r.fills,
                r.volume,
                r.pnl,
                r.max_inv,
                r.mean_inv,
                r.markouts_bps[0],
                r.markouts_bps[1],
                r.markouts_bps[2],
                r.late
            );
        }
        std::fs::write(path, out)?;
    }
    if let Some(path) = &o.fills_csv {
        let mut out = String::from("day,strategy,model,lat_ms,t_ns,side,px,qty,fee,mid\n");
        for r in &rows {
            out.push_str(&r.fill_lines);
        }
        std::fs::write(path, out)?;
    }
    // summary across days
    println!(
        "{:<14} {:<11} {:>7} {:>4} {:>10} {:>8} {:>11} {:>7} {:>8} {:>8} {:>9}",
        "strategy",
        "model",
        "lat_ms",
        "days",
        "pnl/day",
        "±se",
        "volume/day",
        "fills",
        "gross_bp",
        "mo1s_bp",
        "mean|inv|"
    );
    let mut keys: Vec<(String, String, f64)> = rows
        .iter()
        .map(|r| (r.strategy.clone(), format!("{:?}", r.model), r.lat_ms))
        .collect();
    keys.dedup();
    keys.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)).then(a.2.total_cmp(&b.2)));
    keys.dedup();
    for (st, model, lat) in keys {
        let g: Vec<&Row> = rows
            .iter()
            .filter(|r| r.strategy == st && format!("{:?}", r.model) == model && r.lat_ms == lat)
            .collect();
        let n = g.len() as f64;
        let mean = |f: &dyn Fn(&Row) -> f64| g.iter().map(|r| f(r)).sum::<f64>() / n;
        let pnl = mean(&|r| r.pnl);
        let se = if n > 1.0 {
            (g.iter().map(|r| (r.pnl - pnl).powi(2)).sum::<f64>() / (n - 1.0)).sqrt() / n.sqrt()
        } else {
            f64::NAN
        };
        let vol = mean(&|r| r.volume);
        let fills = mean(&|r| r.fills as f64);
        let mo1: Vec<f64> = g
            .iter()
            .map(|r| r.markouts_bps[0])
            .filter(|x| x.is_finite())
            .collect();
        println!(
            "{:<14} {:<11} {:>7} {:>4} {:>10.2} {:>8.2} {:>11.0} {:>7.0} {:>8.3} {:>8.3} {:>9.4}",
            st,
            model,
            lat,
            g.len(),
            pnl,
            se,
            vol,
            fills,
            if vol > 0.0 { pnl / vol * 1e4 } else { f64::NAN },
            mo1.iter().sum::<f64>() / mo1.len().max(1) as f64,
            mean(&|r| r.mean_inv)
        );
    }
    Ok(())
}
