//! RV22 H.264 comparison. IDs also separate late probes and datagrams.
use super::*;
use crate::stress::optimize::{link, Link};
use quinn::Endpoint;
use std::sync::{Arc, Mutex};

pub const MAGIC22: &[u8; 4] = b"RV22";
pub const IDLE: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    pub paced: bool,
    pub long_gop: bool,
    pub priority: bool,
    pub stable_rate: bool,
    pub dual: bool,
}
pub const BASE: Profile = Profile {
    name: "baseline",
    paced: false,
    long_gop: false,
    priority: false,
    stable_rate: false,
    dual: false,
};
/// Selected for paired H.264 at 60 FPS. RV21 and RV22 retain their own policies.
pub const STREAM_PROFILE: Profile = Profile {
    name: "paced-dual",
    paced: true,
    dual: true,
    ..BASE
};
const COMBINED: Profile = Profile {
    name: "combined",
    paced: true,
    long_gop: true,
    priority: true,
    stable_rate: true,
    dual: false,
};
pub const CASES: [Profile; 9] = [
    BASE,
    Profile {
        name: "paced",
        paced: true,
        ..BASE
    },
    Profile {
        name: "gop",
        long_gop: true,
        ..BASE
    },
    Profile {
        name: "priority",
        priority: true,
        ..BASE
    },
    Profile {
        name: "rate",
        stable_rate: true,
        ..BASE
    },
    Profile {
        name: "dual",
        dual: true,
        ..BASE
    },
    COMBINED,
    Profile {
        name: "combined-dual",
        dual: true,
        ..COMBINED
    },
    STREAM_PROFILE,
];

// Give an echo a short head start over the next group of video datagrams.
// A QUIC stream priority alone would only order it against other streams.
#[derive(Clone, Default)]
pub struct EchoGate(Arc<Mutex<Option<Instant>>>);
impl EchoGate {
    pub fn spawn(&self, s: Arc<Session>) {
        let gate = self.clone();
        tokio::spawn(async move {
            while let Ok(e @ InputEvent::MouseWheel { delta }) = s.recv_input().await {
                let case = (delta as u32 >> 24) & 0x7f;
                if CASES.get(case as usize).is_some_and(|p| p.priority) {
                    *gate.0.lock().unwrap() = Some(Instant::now() + Duration::from_micros(750));
                }
                if s.send_input(&e).await.is_err() {
                    break;
                }
            }
        });
    }
    async fn defer(&self) {
        tokio::task::yield_now().await;
        let until = *self.0.lock().unwrap();
        if let Some(t) = until.filter(|t| *t > Instant::now()) {
            tokio::time::sleep_until(t).await;
        }
    }
}

pub struct Trial {
    pub profile: Profile,
    pub base: u32,
    pub gate: EchoGate,
}
impl Default for Trial {
    fn default() -> Self {
        Self {
            profile: BASE,
            base: 0,
            gate: EchoGate::default(),
        }
    }
}
impl Trial {
    pub async fn send(
        &self,
        s: &Session,
        data: &[u8],
        id: u32,
        flags: u8,
        queued: &mut u64,
    ) -> Result<()> {
        let pace = self.profile.paced && flags & 1 != 0;
        if !pace && !self.profile.priority {
            return s.send_counted(data, id, flags, queued).await;
        }
        let start = Instant::now();
        let count = data.len().div_ceil(s.limit() - protocol::HEADER);
        for (i, packet) in crate::video::packetize(data, id, flags, s.limit())?.enumerate() {
            if pace && i > 0 && i % 32 == 0 {
                let due = start + Duration::from_micros((6000 * i / count) as u64);
                if due > Instant::now() {
                    tokio::time::sleep_until(due).await;
                }
            }
            if self.profile.priority && i % 16 == 0 {
                self.gate.defer().await;
            }
            s.conn.send_datagram_wait(packet).await?;
            *queued += 1;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    Full,
    Verify,
    Isolate,
}
impl Suite {
    pub fn indices(self) -> &'static [usize] {
        match self {
            Self::Full => &[0, 1, 2, 3, 4, 5, 6, 7],
            Self::Verify => &[0, 1, 5],
            Self::Isolate => &[5, 8],
        }
    }
    pub fn idle(self, index: usize, secs: u64) -> Duration {
        if self == Self::Isolate && index == 5 {
            Duration::from_secs(secs)
        } else {
            IDLE
        }
    }
    fn flags(self, pattern: bool) -> u8 {
        let suite = match self {
            Self::Full => 0,
            Self::Verify => 2,
            Self::Isolate => 4,
        };
        suite | u8::from(pattern)
    }
    fn decode(flags: u8) -> Result<(Self, bool)> {
        let suite = match flags & !1 {
            0 => Self::Full,
            2 => Self::Verify,
            4 => Self::Isolate,
            _ => anyhow::bail!("unknown RV22 flags"),
        };
        Ok((suite, flags & 1 != 0))
    }
}
impl Host {
    pub async fn tune(
        s: &Session,
        ep: &Endpoint,
        secs: u64,
        pattern: bool,
        suite: Suite,
    ) -> Result<Self> {
        let mut host = Self::handshake(s, secs, suite.flags(pattern), MAGIC22).await?;
        let conn = timeout(SETUP, async {
            let (tx, mut rx) = s.conn.accept_bi().await?;
            ensure!(
                rx.read_to_end(4).await? == link::LINK,
                "expected paired link"
            );
            link::accept_direct(s, ep, tx).await
        })
        .await??;
        let side = Arc::new(Session {
            conn,
            limit: s.limit(),
        });
        host.trial.gate.spawn(side.clone());
        host.side = Some(side);
        Ok(host)
    }
    pub async fn begin(&mut self, index: usize, idle: Duration) -> Result<()> {
        self.trial.profile = CASES[index];
        self.trial.base = (index as u32) << 24;
        self.tx.write_all(&[index as u8]).await?;
        let mut ready = [0];
        timeout(idle + SETUP, self.rx.read_exact(&mut ready)).await??;
        ensure!(ready == [3], "missing idle acknowledgement");
        Ok(())
    }
}

pub async fn run(s: &Session, ep: &Endpoint, root: &Path) -> Result<()> {
    let (mut tx, mut rx) = s.conn.open_bi().await?;
    tx.write_all(MAGIC22).await?;
    let mut header = [0; 7];
    timeout(SETUP, rx.read_exact(&mut header)).await??;
    let secs = u16::from_be_bytes([header[4], header[5]]) as u64;
    ensure!(
        &header[..4] == MAGIC22 && (1..=3600).contains(&secs),
        "expected win-host tune"
    );
    let (suite, pattern) = Suite::decode(header[6])?;
    let link = Link::open(s, ep).await?;
    let side = Session {
        conn: link.side.clone(),
        limit: s.limit(),
    };
    let dir = root.join(format!(
        "tune-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()
    ));
    fs::create_dir(&dir)?;
    println!("Reports: {} | synthetic={pattern}", dir.display());
    let mut results = Vec::new();
    let mut timeline = BufWriter::new(fs::File::create(dir.join("timeline.csv"))?);
    writeln!(
        timeline,
        "case,phase,second,sent,timeouts,rtt_ge_20_ms,p95_ms,p99_ms"
    )?;
    let mut csv = BufWriter::new(fs::File::create(dir.join("comparison.csv"))?);
    writeln!(csv,"case,pattern,seconds,dual,idle_p95_ms,input_p95_ms,p95_delta_ms,input_p99_ms,timeouts,encoded_fps,complete_pct,encode_p95_ms,cpu_pct,received_mbps,final_mbps,idrs,sender_drops,missing_datagrams")?;
    let ms = |x: Option<f64>| x.map(|v| format!("{v:.3}")).unwrap_or_default();
    for (position, &i) in suite.indices().iter().enumerate() {
        let p = &CASES[i];
        let mut tag = [0];
        timeout(SETUP, rx.read_exact(&mut tag)).await??;
        ensure!(tag == [i as u8], "unexpected trial");
        let input = if p.dual { &side } else { s };
        let base = (i as u32) << 24;
        let idle_duration = suite.idle(i, secs);
        println!(
            "{}/{} {} | {idle_duration:?} idle then {secs}s AVC",
            position + 1,
            suite.indices().len(),
            p.name
        );
        let idle_start = Instant::now();
        let idle = timeout(
            idle_duration + SETUP,
            probes(input, base | 1 << 31, idle_start + idle_duration),
        )
        .await??;
        let idle_stats = write_input(&dir, &format!("{}-idle", p.name), idle_start, &idle)?;
        write_timeline(&mut timeline, p.name, "idle", idle_start, &idle)?;
        tx.write_all(&[3]).await?;
        timeout(Duration::from_secs(20), rx.read_exact(&mut tag)).await??;
        ensure!(tag == [0], "expected H.264");
        let start = Instant::now();
        let duration = Duration::from_secs(secs);
        let (frames, loaded) = timeout(duration + Duration::from_secs(10), async {
            tokio::try_join!(
                receive(s, &mut rx, base, start),
                probes(input, base, start + duration)
            )
        })
        .await??;
        write_timeline(&mut timeline, p.name, "video", start, &loaded)?;
        let mut r = report(&dir, p.name, pattern, secs, start, frames, loaded)?;
        r.codec = "h264";
        r.meets_targets &= r.input_p99_ms.is_some_and(|v| v < 20.);
        let delta = r
            .input_p95_ms
            .zip(idle_stats.p95_ms)
            .map(|(loaded, idle)| loaded - idle);
        println!(
            "{} | complete {:.3}% | RTT p95 idle {} loaded {} p99 {} ms | timeouts {}",
            p.name,
            r.complete_pct,
            ms(idle_stats.p95_ms),
            ms(r.input_p95_ms),
            ms(r.input_p99_ms),
            r.input_timeouts
        );
        writeln!(
            csv,
            "{},{pattern},{secs},{},{},{},{},{},{},{:.3},{:.3},{:.3},{},{:.3},{},{},{},{}",
            p.name,
            p.dual,
            ms(idle_stats.p95_ms),
            ms(r.input_p95_ms),
            ms(delta),
            ms(r.input_p99_ms),
            r.input_timeouts,
            r.encoded_fps,
            r.complete_pct,
            r.sender.encode_p95_ms,
            ms(r.sender.cpu_pct),
            r.received_mbps,
            r.sender.final_mbps,
            r.idr_received,
            r.sender.drops,
            r.missing_datagrams
        )?;
        csv.flush()?;
        results.push(serde_json::json!({"case":p.name,"dual":p.dual,"idle_seconds":idle_duration.as_secs(),"idle":idle_stats,"loaded":r,"p95_delta_ms":delta}));
        fs::write(dir.join("tune.json"), serde_json::to_vec_pretty(&results)?)?;
        tx.write_all(&[1]).await?;
    }
    tx.finish()?;
    let mut done = [0];
    timeout(SETUP, rx.read_exact(&mut done)).await??;
    ensure!(done == [2], "missing completion marker");
    Ok(())
}
// Group by actual send time. A missed tick must not shift all subsequent bins.
fn write_timeline(
    out: &mut impl Write,
    name: &str,
    phase: &str,
    start: Instant,
    mut probes: &[Probe],
) -> Result<()> {
    while let Some(first) = probes.first() {
        let second = first.sent.duration_since(start).as_secs();
        let count = probes.partition_point(|p| p.sent.duration_since(start).as_secs() == second);
        let (current, rest) = probes.split_at(count);
        let replies: Vec<_> = current.iter().filter_map(|p| p.ms).collect();
        let timeouts = count - replies.len();
        let slow = replies.iter().filter(|&&v| v >= 20.).count();
        let metric = |pct| {
            percentile(replies.clone(), pct)
                .map(|v| format!("{v:.3}"))
                .unwrap_or_default()
        };
        writeln!(
            out,
            "{name},{phase},{second},{count},{timeouts},{slow},{},{}",
            metric(95),
            metric(99)
        )?;
        probes = rest;
    }
    out.flush()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suite_flags_preserve_trial_ids() {
        for suite in [Suite::Full, Suite::Verify, Suite::Isolate] {
            for pattern in [false, true] {
                assert_eq!(
                    Suite::decode(suite.flags(pattern)).unwrap(),
                    (suite, pattern)
                );
            }
        }
        assert!(Suite::decode(6).is_err());
        assert_eq!(Suite::Isolate.indices(), &[5, 8]);
        assert_eq!(Suite::Isolate.idle(5, 300), Duration::from_secs(300));
        assert_eq!(Suite::Isolate.idle(8, 300), IDLE);
        assert_eq!(
            CASES[8],
            Profile {
                name: "paced-dual",
                paced: true,
                ..CASES[5]
            }
        );
        assert!(Suite::Full.indices().iter().copied().eq(0..8));
        assert_eq!(
            Suite::Verify
                .indices()
                .iter()
                .map(|&i| CASES[i].name)
                .collect::<Vec<_>>(),
            ["baseline", "paced", "dual"]
        );
    }
    #[test]
    fn cases_isolate_one_change_before_combining() {
        let names = CASES
            .map(|p| p.name)
            .into_iter()
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(names.len(), CASES.len());
        let changes = CASES.map(|p| {
            [p.paced, p.long_gop, p.priority, p.stable_rate, p.dual]
                .iter()
                .filter(|&&x| x)
                .count()
        });
        assert_eq!(changes, [0, 1, 1, 1, 1, 1, 4, 5, 2]);
    }

    #[test]
    fn timeline_preserves_gaps_and_timeouts() {
        let start = Instant::now();
        let mut out = Vec::new();
        let probes = [(0, None), (2000, Some(20.)), (2010, Some(5.))].map(|(t, ms)| Probe {
            sent: start + Duration::from_millis(t),
            ms,
        });
        write_timeline(&mut out, "dual", "idle", start, &probes).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "dual,idle,0,1,1,0,,\ndual,idle,2,2,0,1,20.000,20.000\n"
        );
    }
    #[test]
    fn nearest_rank_uses_only_timed_replies() {
        let dir = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let mut probes: Vec<_> = (1..=100)
            .rev()
            .map(|i| Probe {
                sent: now,
                ms: Some(i as f64),
            })
            .collect();
        probes.push(Probe {
            sent: now,
            ms: None,
        });
        let stats = write_input(dir.path(), "test", now, &probes).unwrap();
        assert_eq!(stats.p95_ms, Some(95.));
        assert_eq!(stats.p99_ms, Some(99.));
        assert_eq!(stats.timeouts, 1);
    }
}
