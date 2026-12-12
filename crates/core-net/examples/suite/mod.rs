pub mod optimize;
pub mod stress;
use anyhow::{ensure, Result};
use core_net::{
    benchmark::{Client, Mode, Sample, MIN_BYTES},
    Session,
};
use serde::Serialize;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const WARMUP: u32 = 10;
pub struct Plan {
    count: u32,
    sizes: Vec<usize>,
    gaps: Vec<usize>,
}
fn list(input: Option<String>, defaults: &str, min: usize, max: usize) -> Result<Vec<usize>> {
    let mut items = vec![];
    for raw in input.as_deref().unwrap_or(defaults).split(',') {
        let n = raw.parse()?;
        ensure!(
            (min..=max).contains(&n) && !items.contains(&n) && items.len() < 16,
            "expected up to 16 unique integers in {min}..={max}"
        );
        items.push(n)
    }
    Ok(items)
}

#[derive(Serialize)]
struct Stats {
    received: usize,
    lost_late: usize,
    loss_pct: f64,
    below_2ms: usize,
    min_ms: Option<f64>,
    mean_ms: Option<f64>,
    p50_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_ms: Option<f64>,
    jitter_ms: Option<f64>,
    mean_host_us: Option<f64>,
}
#[derive(Serialize)]
struct Pair {
    bytes: usize,
    gap_ms: usize,
    first: &'static str,
    udp: Stats,
    quic: Stats,
    quic_minus_udp_ms: Option<f64>,
}
#[derive(Serialize)]
struct Report {
    started_unix_ms: u64,
    mdns: bool,
    datagram_limit: usize,
    samples_per_transport: u32,
    warmup: u32,
    timeout_ms: u64,
    results: Vec<Pair>,
}

fn ms(s: &Sample) -> f64 {
    s.rtt.as_secs_f64() * 1e3
}
fn stats(samples: &[Option<Sample>]) -> Stats {
    let mut rtt: Vec<_> = samples.iter().flatten().map(ms).collect();
    let n = rtt.len();
    let mean = |total: f64| (n > 0).then(|| total / n as f64);
    let mut diffs = 0;
    let mut sum = 0.0;
    for w in samples.windows(2) {
        if let [Some(a), Some(b)] = w {
            sum += (ms(a) - ms(b)).abs();
            diffs += 1;
        }
    }
    rtt.sort_unstable_by(f64::total_cmp);
    let p = |rank: usize| (n > 0).then(|| rtt[(rank * n).div_ceil(100) - 1]);
    Stats {
        received: n,
        lost_late: samples.len() - n,
        loss_pct: 100.0 * (samples.len() - n) as f64 / samples.len() as f64,
        below_2ms: rtt.iter().filter(|&&t| t < 2.0).count(),
        min_ms: rtt.first().copied(),
        mean_ms: mean(rtt.iter().sum()),
        p50_ms: p(50),
        p95_ms: p(95),
        p99_ms: p(99),
        max_ms: rtt.last().copied(),
        jitter_ms: (diffs > 0).then(|| sum / diffs as f64),
        mean_host_us: mean(
            samples
                .iter()
                .flatten()
                .map(|s| s.host.as_secs_f64() * 1e6)
                .sum(),
        ),
    }
}

fn value(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.3}")).unwrap_or_else(|| "n/a".into())
}

async fn measure(
    client: &mut Client<'_>,
    mode: Mode,
    size: usize,
    gap: usize,
    count: u32,
    csv: &mut impl Write,
) -> Result<Stats> {
    let mut samples = Vec::with_capacity(count as usize);
    let pause = Duration::from_millis(gap as u64);
    for i in 0..count + WARMUP {
        let reply = client.probe(mode, size).await?;
        if i >= WARMUP {
            samples.push(reply)
        }
        if !pause.is_zero() {
            tokio::time::sleep(pause).await
        }
    }
    // Keep formatting and filesystem activity outside the timed sequence.
    for (i, sample) in samples.iter().enumerate() {
        write!(csv, "{mode:?},{size},{gap},{},", i + 1)?;
        match sample {
            Some(s) => writeln!(csv, "ok,{:.6},{:.3}", ms(s), s.host.as_secs_f64() * 1e6)?,
            None => writeln!(csv, "lost_or_late,,")?,
        }
    }
    csv.flush()?;
    let s = stats(&samples);
    println!(
        "{mode:4?}  {size:4}  {gap:3}  {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>7.2}% {:>6}/{count}",
        value(s.mean_ms),
        value(s.p50_ms),
        value(s.p95_ms),
        value(s.p99_ms),
        value(s.jitter_ms),
        value(s.mean_host_us),
        s.loss_pct,
        s.below_2ms
    );
    Ok(s)
}

impl Plan {
    pub fn parse(count: u32, sizes: Option<String>, gaps: Option<String>) -> Result<Self> {
        Ok(Self {
            count,
            sizes: list(sizes, "64,512,1100", MIN_BYTES, protocol::MTU)?,
            gaps: list(gaps, "0,1,5,10,16", 0, 1000)?,
        })
    }

    pub async fn run(&self, session: &Session, dir: &Path, mdns: bool) -> Result<()> {
        ensure!(
            self.sizes.iter().all(|&s| s <= session.limit()),
            "negotiated maximum is {} bytes",
            session.limit()
        );
        let mut client = Client::start(session).await?;
        let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let folder = dir.join("benchmarks").join(started.to_string());
        fs::create_dir_all(&folder)?;
        let mut csv = BufWriter::new(File::create_new(folder.join("samples.csv"))?);
        writeln!(csv, "transport,bytes,gap_ms,probe,status,rtt_ms,host_us")?;
        let mut report = Report {
            started_unix_ms: started,
            mdns,
            datagram_limit: session.limit(),
            samples_per_transport: self.count,
            warmup: WARMUP,
            timeout_ms: core_net::benchmark::TIMEOUT_MS,
            results: vec![],
        };
        println!(
            "Paired | {} pairs | {} samples per row | {}",
            self.sizes.len() * self.gaps.len(),
            self.count,
            folder.display()
        );
        println!("Mode  Bytes Gap   Mean ms      p50      p95      p99   Jitter  Host us     Loss   RTT<2ms");

        for &size in &self.sizes {
            for &gap in &self.gaps {
                let udp_first = report.results.len().is_multiple_of(2);
                let (a, b) = if udp_first {
                    (Mode::Udp, Mode::Quic)
                } else {
                    (Mode::Quic, Mode::Udp)
                };
                let first = measure(&mut client, a, size, gap, self.count, &mut csv).await?;
                let second = measure(&mut client, b, size, gap, self.count, &mut csv).await?;
                let (udp, quic) = if udp_first {
                    (first, second)
                } else {
                    (second, first)
                };
                let delta = quic.mean_ms.zip(udp.mean_ms).map(|(q, u)| q - u);
                println!("  QUIC - UDP mean: {} ms", value(delta));

                report.results.push(Pair {
                    bytes: size,
                    gap_ms: gap,
                    first: if udp_first { "UDP" } else { "QUIC" },
                    udp,
                    quic,
                    quic_minus_udp_ms: delta,
                });
                fs::write(
                    folder.join("summary.json"),
                    serde_json::to_vec_pretty(&report)?,
                )?;
                ensure!(delta.is_some(), "no responses for one transport. Inspect samples.csv and check UDP firewall scope");
            }
        }
        println!("Saved summary.json and samples.csv in {}", folder.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summary_uses_adjacent_replies() {
        let s = |ms| {
            Some(Sample {
                rtt: Duration::from_millis(ms),
                host: Duration::from_micros(3),
            })
        };
        let t = stats(&[s(1), s(3), None, s(2), s(6)]);
        assert_eq!(t.mean_ms, Some(3.0));
        assert_eq!(t.jitter_ms, Some(3.0));
        assert_eq!(t.p50_ms, Some(2.0));
        assert_eq!(t.p95_ms, Some(6.0));
        assert_eq!(t.loss_pct, 20.0);
        assert_eq!(t.below_2ms, 1);
        assert_eq!(t.mean_host_us, Some(3.0));
        let empty = serde_json::to_value(stats(&[None, None])).unwrap();
        assert!(empty["mean_ms"].is_null());
        assert_eq!(empty["loss_pct"], 100.0);
    }
    #[test]
    fn matrix() {
        let p = Plan::parse(100, None, None).unwrap();
        assert_eq!(p.sizes.len() * p.gaps.len(), 15);
        assert!(Plan::parse(100, Some("54".into()), Some("0,10".into())).is_ok());
        for invalid in ["", "1", "1201", "64,64"] {
            assert!(Plan::parse(100, Some(invalid.into()), None).is_err());
        }
    }
}
