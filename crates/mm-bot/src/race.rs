//! Race strategies against each other: same venue, same data, each bot with its own
//! strategy and latency.
//!
//! An [`Entry`] is a bot: a name, a one-way latency and a way to build its strategy.
//! Built-in bots come from a spec such as `inside:0.5@10` ([`Entry::parse`]); your own
//! strategy goes in with [`Entry::new`] (see `examples/my_strategy.rs`).

use std::fmt::Write as _;

use book_feed::Event;
use matching_sim::{Config, FillModel, Latency, Sim, Strategy};

use crate::{AsParams, AvellanedaStoikov, FixedSpread, Inside};

/// Settings shared by the built-in strategies.
#[derive(Debug, Clone)]
pub struct Params {
    /// Order size, base currency.
    pub size: f64,
    /// Inventory limit in order sizes.
    pub q_max: i64,
    /// Keep a resting quote while it is within this many ticks of its target.
    pub requote_ticks: i64,
    /// σ² (ticks²/s) and k (1/ticks) from [`crate::Calibrator`]; only `as:` needs them.
    pub as_fit: Option<(f64, f64)>,
    /// Avellaneda–Stoikov horizon, seconds.
    pub tau_s: f64,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            size: 0.01,
            q_max: 5,
            requote_ticks: 25,
            as_fit: None,
            tau_s: 30.0,
        }
    }
}

impl Params {
    /// Build a strategy from its spec, for a market with this lot size:
    /// - `join`: quote at the best price;
    /// - `fixed:BPS`: a fixed distance from mid;
    /// - `inside:FLOOR_BPS`: one tick inside the best price, no closer to mid than the floor;
    /// - `as:GAMMA`: Avellaneda–Stoikov.
    pub fn strategy(&self, spec: &str, lot: f64) -> Result<Box<dyn Strategy>, String> {
        let size = (self.size / lot).round() as u64;
        if size == 0 {
            return Err(format!("order size {} is below one lot ({lot})", self.size));
        }
        let (name, arg) = match spec.split_once(':') {
            Some((n, a)) => {
                let a: f64 = a.parse().map_err(|_| format!("bad number in {spec}"))?;
                (n, Some(a))
            }
            None => (spec, None),
        };
        let (q_max, requote_ticks) = (self.q_max, self.requote_ticks);
        Ok(match (name, arg) {
            ("join", None) | ("fixed", Some(_)) => Box::new(FixedSpread {
                off_bps: arg,
                size,
                q_max,
                requote_ticks,
                inventory: 0,
            }),
            ("inside", Some(floor_bps)) => Box::new(Inside {
                floor_bps,
                size,
                q_max,
                inventory: 0,
            }),
            ("as", Some(gamma)) => {
                let (sigma2, k) = self
                    .as_fit
                    .ok_or("as: needs --sigma2 and --k (run `sweep calibrate` on your data)")?;
                Box::new(AvellanedaStoikov::new(AsParams {
                    gamma,
                    sigma2,
                    k,
                    tau_s: self.tau_s,
                    size,
                    q_max,
                    requote_ticks,
                }))
            }
            _ => {
                return Err(format!(
                    "unknown strategy {spec} (join, fixed:BPS, inside:FLOOR_BPS, as:GAMMA)"
                ))
            }
        })
    }
}

type Make = Box<dyn Fn(f64) -> Result<Box<dyn Strategy>, String> + Send + Sync>;

/// A bot in the race.
pub struct Entry {
    /// Name shown in the results.
    pub name: String,
    /// Its network delays.
    pub latency: Latency,
    make: Make,
}

impl Entry {
    /// Your own strategy at a one-way latency of `ms` each way. `make` gets the market's
    /// lot size and builds a fresh strategy for every file and fill model.
    pub fn new<S: Strategy + 'static>(
        name: &str,
        ms: f64,
        make: impl Fn(f64) -> S + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: format!("{name}@{ms}"),
            latency: Latency::symmetric((ms * 1e6).round() as u64),
            make: Box::new(move |lot| Ok(Box::new(make(lot)))),
        }
    }

    /// A built-in bot, `SPEC@MS`: e.g. `join@1` or `inside:0.5@10`.
    pub fn parse(s: &str, p: &Params) -> Result<Self, String> {
        let (spec, ms) = s
            .rsplit_once('@')
            .ok_or(format!("{s}: expected STRATEGY@MS, e.g. join@1"))?;
        let ms: f64 = ms
            .parse()
            .ok()
            .filter(|m: &f64| m.is_finite() && *m >= 0.0)
            .ok_or(format!("{s}: bad latency"))?;
        p.strategy(spec, p.size)?; // report a bad spec now, not mid-run
        let (p, spec) = (p.clone(), spec.to_string());
        Ok(Self {
            name: s.to_string(),
            latency: Latency::symmetric((ms * 1e6).round() as u64),
            make: Box::new(move |lot| p.strategy(&spec, lot)),
        })
    }
}

/// How to run the races.
#[derive(Debug, Clone)]
pub struct Rules {
    /// Fill models; every race runs once under each.
    pub models: Vec<FillModel>,
    /// Bots see each other's quotes (order-level data only).
    pub show_agents: bool,
    /// Maker fee, bps.
    pub fee_bps: f64,
    /// Race every pair separately instead of all bots together.
    pub round_robin: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            models: vec![FillModel::Pessimistic],
            show_agents: true,
            fee_bps: 0.0,
            round_robin: false,
        }
    }
}

impl Rules {
    /// The races for `n` bots, as lists of entry indices.
    pub fn races(&self, n: usize) -> Vec<Vec<usize>> {
        if !self.round_robin {
            return vec![(0..n).collect()];
        }
        (0..n)
            .flat_map(|i| (i + 1..n).map(move |j| vec![i, j]))
            .collect()
    }
}

/// One bot's result in one race on one file.
#[derive(Debug, Clone)]
pub struct Row {
    /// File (or day) label.
    pub day: String,
    /// Index into [`Rules::races`].
    pub race: usize,
    /// Fill model.
    pub model: FillModel,
    /// Index of the entry.
    pub bot: usize,
    /// Number of fills.
    pub fills: usize,
    /// This bot's fraction of all the bots' fills (NaN if nobody was filled).
    pub share: f64,
    /// Traded notional, quote currency.
    pub volume: f64,
    /// P&L after `fee_bps`, quote currency.
    pub pnl: f64,
    /// Markouts at 1, 10 and 60 s, bps of notional (NaN without fills).
    pub markouts_bps: [f64; 3],
}

/// Run every race over one market's events, in one pass.
pub fn run<E>(
    day: &str,
    (tick, lot): (f64, f64),
    events: impl Iterator<Item = Result<(u64, Event), E>>,
    entries: &[Entry],
    rules: &Rules,
) -> Result<Vec<Row>, String>
where
    E: std::fmt::Display,
{
    let races = rules.races(entries.len());
    let mut sims = Vec::new();
    for (i, race) in races.iter().enumerate() {
        for &model in &rules.models {
            let cfg = Config {
                model,
                show_agents: rules.show_agents,
                maker_fee_bps: rules.fee_bps,
                tick,
                lot,
                ..Config::default()
            };
            let agents = race
                .iter()
                .map(|&b| Ok((entries[b].latency, (entries[b].make)(lot)?)))
                .collect::<Result<_, String>>()?;
            sims.push((i, cfg.clone(), Sim::with_agents(cfg, agents)));
        }
    }
    for x in events {
        let (t, e) = x.map_err(|e| format!("{day}: {e}"))?;
        for s in &mut sims {
            s.2.step(t, &e);
        }
    }
    let mut rows = Vec::new();
    for (race, cfg, sim) in sims {
        let reports = sim.finish_all();
        let total: usize = reports.iter().map(|r| r.fills.len()).sum();
        for (&bot, r) in races[race].iter().zip(&reports) {
            let volume = r.volume(&cfg);
            let mut markouts_bps = [f64::NAN; 3];
            for (o, (_, n, sum)) in markouts_bps.iter_mut().zip(&r.markouts) {
                if *n > 0 && volume > 0.0 {
                    *o = sum / volume * 1e4;
                }
            }
            rows.push(Row {
                day: day.to_string(),
                race,
                model: cfg.model,
                bot,
                fills: r.fills.len(),
                share: r.fills.len() as f64 / total as f64,
                volume,
                pnl: r.pnl(&cfg),
                markouts_bps,
            });
        }
    }
    Ok(rows)
}

/// Mean and standard error of the finite values (`NaN` error for fewer than two).
pub fn mean_se(x: impl Iterator<Item = f64>) -> (f64, f64) {
    let v: Vec<f64> = x.filter(|x| x.is_finite()).collect();
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    let var = v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0);
    (m, (var / n).sqrt())
}

/// A text table per race and fill model: means over the files, ± standard error.
pub fn table(rows: &[Row], entries: &[Entry], rules: &Rules) -> String {
    let cell = |(m, se): (f64, f64), d: usize| {
        if m.is_nan() {
            "-".to_string()
        } else if se.is_nan() {
            format!("{m:.d$}")
        } else {
            format!("{m:.d$} ± {se:.d$}")
        }
    };
    let w = entries.iter().map(|e| e.name.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (i, race) in rules.races(entries.len()).iter().enumerate() {
        for &model in &rules.models {
            let _ = writeln!(
                out,
                "{:<w$}  {:>14}  {:>14}  {:>16}  {:>18}   ({model:?} fills)",
                "bot", "fills", "share %", "1 s markout bp", "P&L"
            );
            for &b in race {
                let g: Vec<&Row> = rows
                    .iter()
                    .filter(|r| r.race == i && r.model == model && r.bot == b)
                    .collect();
                let _ = writeln!(
                    out,
                    "{:<w$}  {:>14}  {:>14}  {:>16}  {:>18}",
                    entries[b].name,
                    cell(mean_se(g.iter().map(|r| r.fills as f64)), 0),
                    cell(mean_se(g.iter().map(|r| r.share * 100.0)), 1),
                    cell(mean_se(g.iter().map(|r| r.markouts_bps[0])), 2),
                    cell(mean_se(g.iter().map(|r| r.pnl)), 2),
                );
            }
            out.push('\n');
        }
    }
    out
}

/// Every row as CSV, with a header line.
pub fn csv(rows: &[Row], entries: &[Entry], rules: &Rules) -> String {
    let races = rules.races(entries.len());
    let mut out =
        String::from("day,race,model,bot,fills,share,volume,pnl,mo1s_bps,mo10s_bps,mo60s_bps\n");
    for r in rows {
        let names: Vec<&str> = races[r.race]
            .iter()
            .map(|&b| entries[b].name.as_str())
            .collect();
        let [a, b, c] = r.markouts_bps;
        let _ = writeln!(
            out,
            "{},{},{:?},{},{},{:.4},{:.2},{:.4},{a:.4},{b:.4},{c:.4}",
            r.day,
            names.join(" vs "),
            r.model,
            entries[r.bot].name,
            r.fills,
            r.share,
            r.volume,
            r.pnl,
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;

    fn demo_race(bots: &[&str], rules: &Rules) -> Vec<Row> {
        let p = Params::default();
        let e: Vec<Entry> = bots.iter().map(|b| Entry::parse(b, &p).unwrap()).collect();
        let ev = demo::market(1, 300).into_iter().map(Ok::<_, String>);
        run("demo", (demo::TICK, demo::LOT), ev, &e, rules).unwrap()
    }

    #[test]
    fn a_race_reports_every_bot_and_shares_add_up() {
        let r = demo_race(&["inside:0.5@1", "inside:0.5@20"], &Rules::default());
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(|r| r.fills > 0), "{r:?}");
        assert!((r[0].share + r[1].share - 1.0).abs() < 1e-12);
    }

    #[test]
    fn round_robin_races_every_pair() {
        let rules = Rules {
            round_robin: true,
            ..Rules::default()
        };
        assert_eq!(rules.races(3), vec![vec![0, 1], vec![0, 2], vec![1, 2]]);
        let r = demo_race(&["join@1", "inside:0.5@1", "fixed:2@5"], &rules);
        assert_eq!(r.len(), 6);
    }

    #[test]
    fn bad_bots_are_rejected_up_front() {
        let p = Params::default();
        for s in [
            "join",
            "join@x",
            "join@-1",
            "nope@1",
            "inside@1",
            "as:1e-4@1",
        ] {
            assert!(Entry::parse(s, &p).is_err(), "{s}");
        }
    }
}
