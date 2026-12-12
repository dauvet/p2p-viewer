//! Phase 1.1 synthetic streaming. No capture, codec or OS input injection.
pub mod optimize;
mod resources;
use crate::{video, Session, SETUP};
use anyhow::{ensure, Context, Result};
use optimize::Pacing;
use protocol::{DatagramHeader, InputEvent, Kind, HEADER};
pub use resources::Meter;
pub use resources::Resources;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::time::{sleep_until, timeout, timeout_at, Instant};

pub(crate) const MAGIC: &[u8; 4] = b"ST01";
const DRAIN: Duration = Duration::from_millis(300);
const PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const INPUT_PERIOD: Duration = Duration::from_millis(20);

#[derive(Debug, Copy, Clone, Serialize)]
pub struct Case {
    pub id: u8,
    pub mbps: u8,
    pub fps: u8,
    pub seconds: u8,
}
impl Case {
    pub fn new(id: u8, mbps: u8, fps: u8, seconds: u8) -> Result<Self> {
        ensure!(
            (1..=127).contains(&id)
                && matches!(mbps, 0 | 10 | 25 | 50 | 100)
                && matches!(fps, 30 | 60 | 120)
                && (1..=60).contains(&seconds),
            "expected 0/10/25/50/100 Mbps, 30/60/120 fps, 1..60 seconds"
        );
        Ok(Self {
            id,
            mbps,
            fps,
            seconds,
        })
    }
    fn duration(self) -> Duration {
        Duration::from_secs(self.seconds.into())
    }
    fn frames(self) -> u32 {
        if self.mbps == 0 {
            0
        } else {
            self.seconds as u32 * self.fps as u32
        }
    }
    fn base(self) -> u32 {
        (self.id as u32) << 24
    }
    fn frame_len(self, i: u32) -> usize {
        // Difference of cumulative budgets avoids rounding drift.
        let bytes = |k: u32| k as u64 * self.mbps as u64 * 125000 / self.fps as u64;
        (bytes(i + 1) - bytes(i)) as usize
    }
    fn at(self, i: u32) -> Duration {
        Duration::from_nanos(i as u64 * 1_000_000_000 / self.fps as u64)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SenderStats {
    pub queued_frames: u32,
    pub skipped_late: u32,
    pub skipped_backpressure: u32,
    pub partial_frames: u32,
    pub queued_chunks: u64,
    pub queued_bytes: u64,
    pub peak_queue_bytes: usize,
    pub resources: Resources,
}

async fn generate(
    session: &Session,
    case: Case,
    start: Instant,
    pacing: Pacing,
) -> Result<SenderStats> {
    let mut stats = SenderStats::default();
    let meter = Meter::start();
    let capacity = session.conn.datagram_send_buffer_space();
    let size = case.frame_len(0) + 1;
    let data = vec![case.id; size];
    let payload = session.limit - HEADER;
    for i in 0..case.frames() {
        let due = start + case.at(i);
        let deadline = start + case.at(i + 1);
        if due > Instant::now() {
            sleep_until(due).await;
        }
        if Instant::now() >= deadline {
            stats.skipped_late += 1;
            continue;
        }
        let len = case.frame_len(i);
        let wire = len + len.div_ceil(payload) * HEADER;
        let free = session.conn.datagram_send_buffer_space();
        let backlog = capacity.saturating_sub(free);
        stats.peak_queue_bytes = stats.peak_queue_bytes.max(backlog);
        // Do not accumulate stale video. Admit only a complete frame budget.
        if free < wire || backlog > wire {
            stats.skipped_backpressure += 1;
            continue;
        }
        let mut complete = true;
        let (group, fraction) = pacing.plan(backlog, wire);
        let chunks = len.div_ceil(payload);
        let window = deadline
            .saturating_duration_since(Instant::now())
            .mul_f64(fraction);
        let frame_start = Instant::now();
        for (n, packet) in
            video::packetize(&data[..len], case.base() + i, 0, session.limit)?.enumerate()
        {
            if group != 0 && n > 0 && n % group == 0 {
                let target = frame_start + window.mul_f64(n as f64 / chunks as f64);
                if target > Instant::now() {
                    sleep_until(target).await;
                }
            }
            if Instant::now() >= deadline {
                complete = false;
                break;
            }
            let bytes = packet.len() - HEADER;
            session.conn.send_datagram(packet)?;
            stats.queued_bytes += bytes as u64;
            stats.queued_chunks += 1;
            if n % 16 == 15 {
                tokio::task::yield_now().await
            }
        }
        stats.peak_queue_bytes = stats
            .peak_queue_bytes
            .max(capacity.saturating_sub(session.conn.datagram_send_buffer_space()));
        if complete {
            stats.queued_frames += 1
        } else {
            stats.partial_frames += 1
        }
    }
    sleep_until(start + case.duration()).await;
    stats.resources = meter.finish();
    Ok(stats)
}

async fn echo_input(session: &Session) -> Result<()> {
    loop {
        let event = session.recv_input().await?;
        ensure!(
            matches!(event, InputEvent::MouseWheel { .. }),
            "invalid diagnostic event"
        );
        session.send_input(&event).await?;
    }
}

pub(crate) async fn serve(session: &Session, req: &[u8], mut tx: quinn::SendStream) -> Result<()> {
    ensure!(req.len() == 8, "invalid ST01 length");
    let case = Case::new(req[4], req[5], req[6], req[7])?;
    #[cfg(windows)]
    let _timer = resources::Timer::start();
    tx.write_all(MAGIC).await?;
    let start = Instant::now();
    let run = async {
        let stats = generate(session, case, start, Pacing::Burst).await?;
        tx.write_all(&serde_json::to_vec(&stats)?).await?;
        tx.finish()?;
        // Keep replying to input already in flight after the final burst.
        sleep_until(start + case.duration() + DRAIN).await;
        Ok(())
    };
    tokio::select! {
        result = run => result,
        result = echo_input(session) => result,
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ReceiverStats {
    pub complete_frames: u32,
    pub received_chunks: u64,
    pub received_bytes: u64,
    pub complete_bytes: u64,
    pub invalid_chunks: u64,
    pub gap_events: u32,
    pub assembly_ms: Vec<f64>,
}

async fn collect(
    session: &Session,
    case: Case,
    end: Instant,
    mut mouse: impl FnMut(&[u8], Instant),
) -> Result<ReceiverStats> {
    let mut stats = ReceiverStats::default();
    let mut state = video::Depacketizer::default();
    let mut current = None;
    let mut first = Instant::now();
    let payload = session.limit - HEADER;
    while Instant::now() < end {
        let Ok(data) = timeout_at(end, session.conn.read_datagram()).await else {
            break;
        };
        let data = data?;
        let now = Instant::now();
        if data.first() == Some(&(Kind::MouseMove as u8)) {
            mouse(&data, now);
            continue;
        }
        let Ok((h, body)) = DatagramHeader::parse(data.clone()) else {
            stats.invalid_chunks += 1;
            continue;
        };
        if h.kind != Kind::Video || h.frame_id >> 24 != case.id as u32 {
            continue;
        }
        let i = h.frame_id - case.base();
        let len = case.frame_len(i);
        let expected = len
            .saturating_sub(h.chunk_idx as usize * payload)
            .min(payload);
        if i >= case.frames()
            || h.total_chunks as usize != len.div_ceil(payload)
            || body.len() != expected
            || body.iter().any(|b| *b != case.id)
        {
            stats.invalid_chunks += 1;
            continue;
        }
        // A continuously readable video socket must still let input probes run.
        if stats.received_chunks % 16 == 15 {
            tokio::task::yield_now().await;
        }
        stats.received_chunks += 1;
        stats.received_bytes += body.len() as u64;
        if current.is_none_or(|id| i > id) {
            current = Some(i);
            first = now;
        }
        let update = state.push(data)?;
        if update.request_idr {
            stats.gap_events += 1;
        }
        if let Some(frame) = update.frame {
            let bytes = frame.chunks.iter().map(|c| c.len()).sum::<usize>();
            ensure!(bytes == len, "incorrect frame reassembly");
            stats.complete_bytes += bytes as u64;
            stats.complete_frames += 1;
            stats.assembly_ms.push((now - first).as_secs_f64() * 1000.0);
        }
    }
    Ok(stats)
}

// Synthetic wheel sequence numbers are only echoed. No OS event is created.
async fn input(session: &Session, case: Case, start: Instant) -> Result<Vec<Option<f64>>> {
    let mut samples = vec![];
    let end = start + case.duration();
    let mut next = start;
    while next < end {
        sleep_until(next).await;
        let sent = Instant::now();
        if sent >= end {
            break;
        }
        let event = InputEvent::MouseWheel {
            delta: (case.base() + samples.len() as u32) as i32,
        };
        let result = timeout(PROBE_TIMEOUT, async {
            session.send_input(&event).await?;
            loop {
                if session.recv_input().await? == event {
                    return Ok::<_, anyhow::Error>(sent.elapsed());
                }
            }
        })
        .await;
        samples.push(
            result
                .ok()
                .transpose()?
                .filter(|d| *d < PROBE_TIMEOUT)
                .map(|d| d.as_secs_f64() * 1000.0),
        );
        next += INPUT_PERIOD;
        while next < Instant::now() {
            next += INPUT_PERIOD
        }
    }
    Ok(samples)
}

#[derive(Debug, Serialize)]
pub struct Run {
    pub case: Case,
    pub target_frames: u32,
    pub sender: SenderStats,
    pub receiver: ReceiverStats,
    pub client_resources: Resources,
    pub input_ms: Vec<Option<f64>>,
}

pub async fn run(session: &Session, case: Case) -> Result<Run> {
    let case = Case::new(case.id, case.mbps, case.fps, case.seconds)?;
    let mut rx = timeout(SETUP, async {
        let (mut tx, mut rx) = session.conn.open_bi().await?;
        let mut req = [0; 8];
        req[..4].copy_from_slice(MAGIC);
        req[4..].copy_from_slice(&[case.id, case.mbps, case.fps, case.seconds]);
        tx.write_all(&req).await?;
        tx.finish()?;
        let mut ack = [0; 4];
        rx.read_exact(&mut ack).await?;
        ensure!(&ack == MAGIC, "unexpected ST01 reply");
        Ok::<_, anyhow::Error>(rx)
    })
    .await
    .context("stress handshake timeout")?
    .context("restart the updated ST01 host")?;
    let start = Instant::now();
    let meter = Meter::start();
    let video = collect(session, case, start + case.duration() + DRAIN, |_, _| {});
    let probes = async {
        let samples = input(session, case, start).await?;
        sleep_until(start + case.duration()).await;
        Ok::<_, anyhow::Error>((samples, meter.finish()))
    };
    let (receiver, (input_ms, client_resources)) = tokio::try_join!(video, probes)?;
    let sender: SenderStats =
        serde_json::from_slice(&timeout(SETUP, rx.read_to_end(4096)).await??)?;
    ensure!(
        sender.queued_frames as u64
            + sender.partial_frames as u64
            + sender.skipped_late as u64
            + sender.skipped_backpressure as u64
            == case.frames() as u64,
        "inconsistent sender totals"
    );
    Ok(Run {
        case,
        target_frames: case.frames(),
        sender,
        receiver,
        client_resources,
        input_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_payload_and_clock_budget() {
        for rate in [10, 25, 50, 100] {
            for fps in [30, 60, 120] {
                let case = Case::new(2, rate, fps, 7).unwrap();
                assert_eq!(
                    (0..case.frames()).map(|i| case.frame_len(i)).sum::<usize>(),
                    7 * 125000 * rate as usize
                );
                assert_eq!(case.at(case.frames()), case.duration());
            }
        }
        assert_eq!(Case::new(1, 0, 60, 3).unwrap().frames(), 0);
        assert!(Case::new(0, 50, 60, 3).is_err());
        assert!(Case::new(2, 50, 0, 3).is_err());
        assert!(Case::new(2, 255, 60, 3).is_err());
    }
}
