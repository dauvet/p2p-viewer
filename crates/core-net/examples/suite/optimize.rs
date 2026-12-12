use anyhow::{ensure, Result};
use core_net::{
    stress::{
        optimize::{Event, Link, Measurement, Pacing, Trial},
        Case,
    },
    Session,
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Plan {
    seconds: u8,
    rates: Vec<u32>,
    mbps: u8,
}

impl Plan {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let seconds = args.next().unwrap_or_else(|| "5".into()).parse()?;
        let rates = match args.next().as_deref() {
            Some("125") => vec![125],
            Some("500") => vec![500],
            Some("1000") => vec![1000],
            None | Some("all") => vec![125, 500, 1000],
            _ => anyhow::bail!("expected all, 125, 500 or 1000 Hz"),
        };
        let mbps = args.next().unwrap_or_else(|| "50".into()).parse()?;
        ensure!(
            (1..=30).contains(&seconds)
                && matches!(mbps, 10 | 25 | 50 | 100)
                && args.next().is_none(),
            "expected seconds 1..30 and 10/25/50/100 Mbps"
        );
        Ok(Self {
            seconds,
            rates,
            mbps,
        })
    }

    fn trials(&self) -> Result<Vec<Trial>> {
        let mut trials = vec![];
        for (round, &mouse_hz) in self.rates.iter().enumerate() {
            let mut add = |mbps, pacing, dual| -> Result<()> {
                let case = Case::new(trials.len() as u8 + 1, mbps, 60, self.seconds)?;
                trials.push(Trial {
                    case,
                    pacing,
                    dual,
                    mouse_hz,
                });
                Ok(())
            };
            add(0, Pacing::Burst, false)?;
            for (i, &pacing) in Pacing::ALL.iter().enumerate() {
                let first_dual = (round + i) % 2 == 1;
                add(self.mbps, pacing, first_dual)?;
                add(self.mbps, pacing, !first_dual)?;
            }
        }
        Ok(trials)
    }

    pub async fn run(
        self,
        session: &Session,
        ep: &quinn::Endpoint,
        dir: &Path,
        mdns: bool,
    ) -> Result<()> {
        let link = Link::open(session, ep).await?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let folder = dir.join("benchmarks").join(format!("optimize-{stamp}"));
        fs::create_dir_all(&folder)?;
        let mut csv = BufWriter::new(File::create_new(folder.join("events.csv"))?);
        writeln!(
            csv,
            "case,mbps,pacing,dual,mouse_hz,channel,sequence,status,schedule_lag_ms,rtt_ms"
        )?;
        let mut report = Report {
            started_unix_ms: stamp,
            mdns,
            datagram_limit: session.limit(),
            results: vec![],
            selection: vec![],
        };
        let trials = self.trials()?;
        println!(
            "OP12 | {} cases, {}s each | {}",
            trials.len(),
            self.seconds,
            folder.display()
        );
        println!("ID   Hz  Plan       Link     FPS  Drop%  Assembly  Mouse  Keys   Miss% M/K   (all p95 in ms)");
        for trial in trials {
            let mut run = link.measure(trial).await?;
            let mouse = metrics(&run.mouse);
            let keyboard = metrics(&run.keyboard);
            for (name, events) in [("mouse", &run.mouse), ("key", &run.keyboard)] {
                for (i, e) in events.iter().enumerate() {
                    writeln!(
                        csv,
                        "{},{},{:?},{},{},{},{},{},{},{}",
                        trial.case.id,
                        trial.case.mbps,
                        trial.pacing,
                        trial.dual,
                        trial.mouse_hz,
                        name,
                        i,
                        e.status,
                        number(e.schedule_lag_ms),
                        number(e.rtt_ms)
                    )?;
                }
            }
            csv.flush()?;
            run.mouse = vec![];
            run.keyboard = vec![];
            let row = Row::new(run, mouse, keyboard);
            row.print();
            report.results.push(row);
            fs::write(
                folder.join("optimize.json"),
                serde_json::to_vec_pretty(&report)?,
            )?;
        }
        for hz in self.rates {
            let choice = select(&report.results, hz);
            println!(
                "{hz} Hz | baseline #{} | {}",
                choice.baseline_id,
                choice
                    .selected_id
                    .map(|id| format!("best qualifying case #{id}"))
                    .unwrap_or_else(|| "no case met all targets".into())
            );
            report.selection.push(choice)
        }
        fs::write(
            folder.join("optimize.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        println!("Saved optimize.json and events.csv in {}", folder.display());
        Ok(())
    }
}

fn number(v: Option<f64>) -> String {
    v.map(|t| format!("{t:.6}")).unwrap_or_default()
}
fn pct(v: &[f64], rank: usize) -> Option<f64> {
    (!v.is_empty()).then(|| v[(v.len() * rank).div_ceil(100) - 1])
}
#[derive(Serialize)]
struct Metrics {
    scheduled: usize,
    skipped: usize,
    missing: usize,
    late: usize,
    miss_pct: f64,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_ms: Option<f64>,
    schedule_p95_ms: Option<f64>,
}
fn metrics(events: &[Event]) -> Metrics {
    let count = |s| events.iter().filter(|e| e.status == s).count();
    let skipped = count("skipped");
    let missing = count("missing");
    let late = count("late");
    let mut rtt: Vec<_> = events.iter().filter_map(|e| e.rtt_ms).collect();
    let mut lag: Vec<_> = events.iter().filter_map(|e| e.schedule_lag_ms).collect();
    rtt.sort_unstable_by(f64::total_cmp);
    lag.sort_unstable_by(f64::total_cmp);
    Metrics {
        scheduled: events.len(),
        skipped,
        missing,
        late,
        miss_pct: 100.0 * (skipped + missing + late) as f64 / events.len() as f64,
        p50_ms: pct(&rtt, 50),
        p95_ms: pct(&rtt, 95),
        p99_ms: pct(&rtt, 99),
        max_ms: rtt.last().copied(),
        schedule_p95_ms: pct(&lag, 95),
    }
}
impl Metrics {
    fn pass(&self) -> bool {
        self.miss_pct < 1.0
            && self.late == 0
            && self.missing == 0
            && self.p95_ms.is_some_and(|v| v < 10.)
            && self.p99_ms.is_some_and(|v| v < 20.)
    }
}

#[derive(Serialize)]
struct Report {
    started_unix_ms: u64,
    mdns: bool,
    datagram_limit: usize,
    results: Vec<Row>,
    selection: Vec<Choice>,
}
#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    run: Measurement,
    complete_fps: f64,
    frame_drop_pct: Option<f64>,
    useful_mbps: f64,
    assembly_p95_ms: Option<f64>,
    mouse: Metrics,
    keyboard: Metrics,
    qualifies: bool,
}
impl Row {
    fn new(run: Measurement, mouse: Metrics, keyboard: Metrics) -> Self {
        let case = run.trial.case;
        let complete_fps = run.receiver.complete_frames as f64 / case.seconds as f64;
        let useful_mbps = run.receiver.complete_bytes as f64 / 125000. / case.seconds as f64;
        let frame_drop_pct = (case.mbps > 0).then(|| 100. * (1. - complete_fps / case.fps as f64));
        let mut ms = run.receiver.assembly_ms.clone();
        ms.sort_unstable_by(f64::total_cmp);
        let assembly_p95_ms = pct(&ms, 95);
        let qualifies = case.mbps != 0
            && complete_fps >= 59.4
            && useful_mbps >= case.mbps as f64 * 0.95
            && assembly_p95_ms.is_some_and(|v| v < 10.)
            && run.receiver.invalid_chunks == 0
            && mouse.pass()
            && keyboard.pass();
        Self {
            run,
            complete_fps,
            frame_drop_pct,
            useful_mbps,
            assembly_p95_ms,
            mouse,
            keyboard,
            qualifies,
        }
    }
    fn score(&self) -> f64 {
        self.mouse
            .p95_ms
            .unwrap_or(f64::INFINITY)
            .max(self.keyboard.p95_ms.unwrap_or(f64::INFINITY))
    }
    fn print(&self) {
        let v = super::value;
        let t = self.run.trial;
        let plan = if t.case.mbps == 0 {
            "Idle".into()
        } else {
            format!("{:?}", t.pacing)
        };
        println!(
            "{:2} {:4}  {plan:9} {:6} {:5.1} {:>6} {:>8} {:>7} {:>7}  {:.2}/{:.2} {}",
            t.case.id,
            t.mouse_hz,
            if t.dual { "dual" } else { "shared" },
            self.complete_fps,
            v(self.frame_drop_pct),
            v(self.assembly_p95_ms),
            v(self.mouse.p95_ms),
            v(self.keyboard.p95_ms),
            self.mouse.miss_pct,
            self.keyboard.miss_pct,
            if self.qualifies { "PASS" } else { "" }
        );
    }
}
#[derive(Serialize)]
struct Choice {
    mouse_hz: u32,
    baseline_id: u8,
    selected_id: Option<u8>,
    worst_p95_improvement_ms: Option<f64>,
}
fn select(rows: &[Row], hz: u32) -> Choice {
    let loaded = rows
        .iter()
        .filter(|row| row.run.trial.mouse_hz == hz && row.run.trial.case.mbps > 0);
    let baseline = loaded
        .clone()
        .find(|row| !row.run.trial.dual && row.run.trial.pacing == Pacing::Burst)
        .expect("matrix includes the reference");
    let best = loaded.filter(|row| row.qualifies).min_by(|a, b| {
        a.score()
            .total_cmp(&b.score())
            .then_with(|| a.assembly_p95_ms.partial_cmp(&b.assembly_p95_ms).unwrap())
    });
    Choice {
        mouse_hz: hz,
        baseline_id: baseline.run.trial.case.id,
        selected_id: best.map(|r| r.run.trial.case.id),
        worst_p95_improvement_ms: best
            .map(|r| baseline.score() - r.score())
            .filter(|v| v.is_finite()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balanced_matrix_and_bounded_arguments() {
        let plan = Plan::parse(std::iter::empty()).unwrap();
        let cases = plan.trials().unwrap();
        assert_eq!(cases.len(), 33);
        for hz in plan.rates {
            for pacing in Pacing::ALL {
                for dual in [true, false] {
                    assert_eq!(
                        cases
                            .iter()
                            .filter(|t| t.mouse_hz == hz
                                && t.pacing == pacing
                                && t.dual == dual
                                && t.case.mbps == 50)
                            .count(),
                        1
                    );
                }
            }
        }
        for bad in ["0", "1 700", "1 all 17", "2 500 50 extra"] {
            assert!(Plan::parse(bad.split_whitespace().map(String::from)).is_err());
        }
    }
    #[test]
    fn fast_replies_cannot_hide_missing_events() {
        let mut e = vec![Event {
            status: "ok",
            schedule_lag_ms: Some(0.),
            rtt_ms: Some(2.),
        }];
        assert!(metrics(&e).pass());
        e.push(Event {
            status: "missing",
            schedule_lag_ms: Some(1.),
            rtt_ms: None,
        });
        assert!(!metrics(&e).pass());
        assert_eq!(metrics(&e).miss_pct, 50.);
    }
}
