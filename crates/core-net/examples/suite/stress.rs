use anyhow::{ensure, Result};
use core_net::{
    stress::{self, Case, Run},
    Session,
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Plan(Vec<Case>);
impl Plan {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let mbps = args.next().unwrap_or_else(|| "50".into());
        let mut cases = vec![Case::new(1, 0, 60, 3)?];
        if mbps == "all" {
            let seconds = args.next().unwrap_or_else(|| "10".into()).parse()?;
            for rate in [10, 25, 50, 100] {
                for fps in [30, 60, 120] {
                    cases.push(Case::new(cases.len() as u8 + 1, rate, fps, seconds)?);
                }
            }
        } else {
            let rate = mbps.parse()?;
            ensure!(rate != 0, "the idle baseline is automatic");
            let fps = args.next().unwrap_or_else(|| "60".into()).parse()?;
            let seconds = args.next().unwrap_or_else(|| "10".into()).parse()?;
            cases.push(Case::new(2, rate, fps, seconds)?);
        }
        ensure!(args.next().is_none(), "unexpected arguments, see --help");
        Ok(Self(cases))
    }

    pub async fn run(&self, session: &Session, dir: &Path, mdns: bool) -> Result<()> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let folder = dir.join("benchmarks").join(format!("stress-{stamp}"));
        fs::create_dir_all(&folder)?;
        let mut csv = File::create_new(folder.join("input.csv"))?;
        writeln!(csv, "case,mbps,fps,probe,status,rtt_ms")?;
        let mut report = Report {
            started_unix_ms: stamp,
            mdns,
            datagram_limit: session.limit(),
            results: vec![],
        };
        println!(
            "ST01 | {} load cases + idle baseline | {}",
            self.0.len() - 1,
            folder.display()
        );
        let mut baseline = None;
        for &case in &self.0 {
            if case.mbps == 0 {
                println!("Idle input baseline (3 s)")
            } else {
                println!("{} Mbps / {} FPS ({} s)", case.mbps, case.fps, case.seconds)
            }
            let run = stress::run(session, case).await?;
            for (i, rtt) in run.input_ms.iter().enumerate() {
                write!(csv, "{},{},{},{},", case.id, case.mbps, case.fps, i + 1)?;
                if let Some(t) = rtt {
                    writeln!(csv, "ok,{t:.6}")?
                } else {
                    writeln!(csv, "timeout,")?
                }
            }
            csv.flush()?;
            let row = Summary::new(run, baseline);
            if case.mbps == 0 {
                baseline = row.input_p95_ms;
            }
            row.print();
            report.results.push(row);
            fs::write(
                folder.join("stress.json"),
                serde_json::to_vec_pretty(&report)?,
            )?;
        }
        println!("Saved stress.json and input.csv in {}", folder.display());
        Ok(())
    }
}
#[derive(Serialize)]
struct Report {
    started_unix_ms: u64,
    mdns: bool,
    datagram_limit: usize,
    results: Vec<Summary>,
}
#[derive(Serialize)]
struct Summary {
    received_mbps: f64,
    useful_mbps: f64,
    complete_fps: f64,
    frame_drop_pct: Option<f64>,
    incomplete_after_enqueue: u32,
    assembly_p95_ms: Option<f64>,
    input_p50_ms: Option<f64>,
    input_p95_ms: Option<f64>,
    input_p99_ms: Option<f64>,
    input_max_ms: Option<f64>,
    input_p95_delta_ms: Option<f64>,
    input_timeouts: usize,
    input_missed_slots: usize,
    #[serde(flatten)]
    run: Run,
}

fn percentile(sorted: &[f64], p: usize) -> Option<f64> {
    if sorted.is_empty() {
        None
    } else {
        Some(sorted[(sorted.len() * p).div_ceil(100) - 1])
    }
}
impl Summary {
    fn new(run: Run, baseline: Option<f64>) -> Self {
        let mut rtt: Vec<_> = run.input_ms.iter().flatten().copied().collect();
        rtt.sort_unstable_by(f64::total_cmp);
        let mut assembly = run.receiver.assembly_ms.clone();
        assembly.sort_unstable_by(f64::total_cmp);
        let seconds = f64::from(run.case.seconds);
        let done = run.receiver.complete_frames;
        let p95 = percentile(&rtt, 95);
        Self {
            received_mbps: run.receiver.received_bytes as f64 / 125000.0 / seconds,
            useful_mbps: run.receiver.complete_bytes as f64 / 125000.0 / seconds,
            complete_fps: done as f64 / seconds,
            frame_drop_pct: (run.target_frames > 0)
                .then(|| 100.0 * (run.target_frames - done) as f64 / run.target_frames as f64),
            incomplete_after_enqueue: run.sender.queued_frames.saturating_sub(done),
            assembly_p95_ms: percentile(&assembly, 95),
            input_p50_ms: percentile(&rtt, 50),
            input_p95_ms: p95,
            input_p99_ms: percentile(&rtt, 99),
            input_max_ms: rtt.last().copied(),
            input_p95_delta_ms: p95.zip(baseline).map(|(x, y)| x - y),
            input_timeouts: run.input_ms.len() - rtt.len(),
            input_missed_slots: (run.case.seconds as usize * 50).saturating_sub(run.input_ms.len()),
            run,
        }
    }
    fn print(&self) {
        let v = super::value;
        let r = &self.run;
        let s = &r.sender;
        if r.target_frames > 0 {
            println!(
                "  Frames {}/{} | {:.2} FPS | drop {}% | received {:.2} Mbps | usable {:.2} Mbps",
                r.receiver.complete_frames,
                r.target_frames,
                self.complete_fps,
                v(self.frame_drop_pct),
                self.received_mbps,
                self.useful_mbps
            );
            println!("  Host late {} | backpressure {} | partial {} | incomplete after enqueue {} | assembly p95 {} ms",s.skipped_late,s.skipped_backpressure,s.partial_frames,self.incomplete_after_enqueue,v(self.assembly_p95_ms));
        }
        println!(
            "  Input RTT ms p50 {} p95 {} p99 {} | p95 delta {} | timeout {} | skipped {}",
            v(self.input_p50_ms),
            v(self.input_p95_ms),
            v(self.input_p99_ms),
            v(self.input_p95_delta_ms),
            self.input_timeouts,
            self.input_missed_slots
        );
        for (name, m) in [("Host", &s.resources), ("Client", &r.client_resources)] {
            println!(
                "  {name} CPU {}% (one core) | peak RSS {} MiB",
                v(m.cpu_pct_one_core),
                v(m.process_peak_rss_mib)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cases() {
        let parse = |s: &str| Plan::parse(s.split_whitespace().map(String::from));
        assert_eq!(parse("").unwrap().0[1].mbps, 50);
        assert_eq!(parse("all 1").unwrap().0.len(), 13);
        for invalid in ["0", "255", "50 59", "50 60 61", "all 0", "all 1 extra"] {
            assert!(parse(invalid).is_err())
        }
        assert_eq!(percentile(&[], 95), None);
        assert_eq!(percentile(&[1., 2., 3.], 95), Some(3.));
    }
}
