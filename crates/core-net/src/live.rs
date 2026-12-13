//! RV21: two encoded streams, one paired connection. Only metadata goes on streams.
pub mod tune;
use crate::{video::Depacketizer, Session, SETUP};
use anyhow::{ensure, Context, Result};
use protocol::{ControlMessage, DatagramHeader, InputEvent};
use quinn::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::{interval, timeout, Instant, MissedTickBehavior};

const MAGIC: &[u8; 4] = b"RV21";
const DRAIN: Duration = Duration::from_millis(300);

#[derive(Serialize, Deserialize)]
pub struct Sender {
    pub width: u32,
    pub height: u32,
    pub target_fps: u32,
    pub elapsed: f64,
    pub encoded: usize,
    pub bytes: usize,
    pub queued: u64,
    pub drops: usize,
    pub keys: usize,
    pub cpu_pct: Option<f64>,
    pub encode_p95_ms: f64,
    pub pointer_only: u32,
    pub merged: u32,
    pub timeouts: u32,
    pub late: u64,
    pub skipped: u64,
    pub over_budget: usize,
    pub final_mbps: u32,
}

pub struct Host {
    pub trial: tune::Trial,
    side: Option<std::sync::Arc<Session>>,
    tx: SendStream,
    rx: RecvStream,
}
impl Host {
    pub async fn accept(s: &Session, secs: u64, pattern: bool) -> Result<Self> {
        Self::handshake(s, secs, u8::from(pattern), MAGIC).await
    }
    async fn handshake(s: &Session, secs: u64, flags: u8, expected: &[u8; 4]) -> Result<Self> {
        ensure!((1..=3600).contains(&secs), "invalid duration");
        timeout(SETUP, async {
            let (mut tx, mut rx) = s.conn.accept_bi().await?;
            let mut magic = [0; 4];
            rx.read_exact(&mut magic).await?;
            ensure!(&magic == expected, "client and host benchmark modes differ");
            tx.write_all(expected).await?;
            tx.write_all(&(secs as u16).to_be_bytes()).await?;
            tx.write_all(&[flags]).await?;
            Ok(Self {
                tx,
                rx,
                trial: Default::default(),
                side: None,
            })
        })
        .await?
    }
    pub async fn complete(mut self) -> Result<()> {
        self.tx.write_all(&[2]).await?;
        self.tx.finish()?;
        timeout(SETUP, self.tx.stopped()).await??;
        Ok(())
    }
    pub async fn start(&mut self, hevc: bool) -> Result<()> {
        self.tx.write_all(&[hevc as u8]).await?;
        Ok(())
    }
    pub async fn finish(&mut self, stats: &Sender) -> Result<()> {
        let data = serde_json::to_vec(stats)?;
        self.tx
            .write_all(&(data.len() as u32).to_be_bytes())
            .await?;
        self.tx.write_all(&data).await?;
        let mut ack = [0];
        timeout(SETUP, self.rx.read_exact(&mut ack)).await??;
        ensure!(ack == [1], "expected case ack");
        Ok(())
    }
}

async fn sender(rx: &mut RecvStream) -> Result<Sender> {
    let mut len = [0; 4];
    rx.read_exact(&mut len).await?;
    let size = u32::from_be_bytes(len) as usize;
    ensure!(size <= 4096, "oversized summary");
    let mut data = vec![0; size];
    rx.read_exact(&mut data).await?;
    let stats: Sender = serde_json::from_slice(&data)?;
    ensure!(
        stats.elapsed > 0.
            && stats.encoded > 0
            && stats.target_fps > 0
            && stats.target_fps <= 60
            && stats.drops <= stats.encoded,
        "invalid sender stats"
    );
    Ok(stats)
}

struct Probe {
    sent: Instant,
    ms: Option<f64>,
}
async fn probes(s: &Session, base: u32, end: Instant) -> Result<Vec<Probe>> {
    let mut samples = Vec::<Probe>::new();
    let mut ticker = interval(Duration::from_millis(20));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let stop = tokio::time::sleep_until(end + DRAIN);
    tokio::pin!(stop);
    // Keep stream reads alive across timer ticks. A cancelled read could discard an echo.
    let mut reply = Box::pin(s.recv_input());
    loop {
        tokio::select! {
            _=&mut stop=>break,
            _=ticker.tick(),if Instant::now()<end=>{
                let sent=Instant::now();
                if sent>=end {continue}
                let id=base|samples.len() as u32;
                s.send_input(&InputEvent::MouseWheel{delta:id as i32}).await?;
                samples.push(Probe{sent,ms:None});
            }
            event=&mut reply=>{
                if let InputEvent::MouseWheel{delta}=event?{
                    let id=delta as u32;
                    if id>>24==base>>24 {
                        if let Some(p)=samples.get_mut((id^base) as usize){
                            let ms=p.sent.elapsed().as_secs_f64()*1000.;
                            if ms<=250. && p.ms.is_none(){p.ms=Some(ms);}
                        }
                    }
                }
                reply=Box::pin(s.recv_input());
            }
        }
    }
    Ok(samples)
}

#[derive(Default)]
struct Video {
    packets: u64,
    bytes: usize,
    frames: Vec<(u32, f64, usize, bool)>,
    requests: usize,
    recovery: Vec<f64>,
    pending: Option<Instant>,
    keys: usize,
    probe: Option<Instant>,
    probe_ms: Option<f64>,
}
impl Video {
    async fn request(&mut self, s: &Session, probe: bool) -> Result<()> {
        if probe {
            self.probe = Some(Instant::now());
        } else {
            self.pending.get_or_insert_with(Instant::now);
        }
        let (mut tx, _) = s.conn.open_bi().await?;
        tx.write_all(&ControlMessage::RequestIDR.encode()?).await?;
        tx.finish()?;
        self.requests += 1;
        Ok(())
    }
}

async fn receive(
    s: &Session,
    rx: &mut RecvStream,
    base: u32,
    start: Instant,
) -> Result<(Sender, Video)> {
    let mut video = Video::default();
    let mut state = Depacketizer::default();
    let mut stats = None;
    let summary = sender(rx);
    tokio::pin!(summary);
    let mut drain = None;
    let mut first = true;
    loop {
        tokio::select! {
            biased;
            result=&mut summary,if stats.is_none()=>{
                stats=Some(result?);
                drain=Some(Instant::now()+DRAIN);
            }
            _=async{if let Some(end)=drain{tokio::time::sleep_until(end).await}},if drain.is_some()=>break,
            packet=s.conn.read_datagram()=>{
                let packet=packet?;
                ensure!(packet.len()<=s.limit(),"oversized video packet");
                let (h,_)=DatagramHeader::parse(packet.clone())?;
                if h.frame_id>>24!=base>>24 {continue}
                ensure!((h.flags&2!=0)==(base>>31!=0),"wrong codec");
                video.packets+=1;
                let update=state.push(packet)?;
                if update.request_idr || (first && h.frame_id!=base){
                    video.request(s,false).await?;
                }
                first=false;
                if let Some(f)=update.frame{
                    let head=&f.chunks[0];
                    ensure!(head.starts_with(&[0,0,1])||head.starts_with(&[0,0,0,1]),"invalid Annex B");
                    let key=f.flags&1!=0;
                    if key{
                        video.keys+=1;
                        if let Some(t)=video.probe.take(){video.probe_ms=Some(t.elapsed().as_secs_f64()*1000.);}
                        if let Some(t)=video.pending.take(){video.recovery.push(t.elapsed().as_secs_f64()*1000.);}
                    }
                    let bytes=f.chunks.iter().map(|c|c.len()).sum::<usize>();
                    video.bytes+=bytes;
                    video.frames.push((f.id^base,start.elapsed().as_secs_f64()*1000.,bytes,key));
                    // Request one extra IDR between regular keyframes even on a lossless link.
                    if video.frames.len()==30 && video.pending.is_none() && stats.is_none(){
                        video.request(s,true).await?;
                    }
                }
            }
        }
    }
    Ok((stats.context("missing sender summary")?, video))
}

fn p95(values: Vec<f64>) -> Option<f64> {
    percentile(values, 95)
}
fn percentile(mut values: Vec<f64>, pct: usize) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    values
        .get((values.len() * pct).div_ceil(100).checked_sub(1)?)
        .copied()
}

#[derive(Serialize)]
struct Report {
    codec: &'static str,
    pattern: bool,
    seconds: u64,
    encoded_fps: f64,
    received_fps: f64,
    complete_frames: usize,
    complete_pct: f64,
    received_mbps: f64,
    received_datagrams: u64,
    missing_datagrams: u64,
    datagram_loss_pct: Option<f64>,
    jitter_p95_ms: Option<f64>,
    idr_received: usize,
    idr_requests: usize,
    idr_probe_ms: Option<f64>,
    idr_probe_pending: bool,
    recovery_ms: Vec<f64>,
    recovery_pending: bool,
    input_sent: usize,
    input_timeouts: usize,
    input_p95_ms: Option<f64>,
    input_p99_ms: Option<f64>,
    meets_targets: bool,
    sender: Sender,
}

fn report(
    dir: &Path,
    codec: &'static str,
    pattern: bool,
    seconds: u64,
    start: Instant,
    (stats, video): (Sender, Video),
    probes: Vec<Probe>,
) -> Result<Report> {
    let n = video.frames.len();
    ensure!(
        n <= stats.encoded && video.packets <= stats.queued,
        "inconsistent sender totals"
    );
    let mut frames = BufWriter::new(fs::File::create(dir.join(format!("{codec}-frames.csv")))?);
    writeln!(frames, "frame_id,arrival_ms,bytes,idr,interval_ms")?;
    let mut previous = None;
    let mut jitter = Vec::new();
    for (id, at, len, key) in video.frames {
        let gap = previous.map(|prev: f64| at - prev);
        if let Some(ms) = gap {
            jitter.push((ms - 1000. / stats.target_fps as f64).abs());
        }
        writeln!(
            frames,
            "{id},{at:.3},{len},{key},{}",
            gap.map(|v| format!("{v:.3}")).unwrap_or_default()
        )?;
        previous = Some(at);
    }
    frames.flush()?;
    let metrics = write_input(dir, codec, start, &probes)?;
    let input_timeouts = metrics.timeouts;
    let input_p95_ms = metrics.p95_ms;
    let complete_pct = n as f64 * 100. / stats.encoded as f64;
    let encoded_fps = stats.encoded as f64 / stats.elapsed;
    let missing = stats.queued - video.packets;
    let meets_targets = !pattern
        && seconds >= 300
        && stats.elapsed >= seconds as f64 - 0.05
        && stats.width == 2560
        && stats.height == 1440
        && encoded_fps >= 59.
        && stats.encode_p95_ms < 5.
        && stats.cpu_pct.is_some_and(|v| v < 5.)
        && complete_pct >= 99.5
        && input_p95_ms.is_some_and(|v| v < 10.)
        && input_timeouts == 0
        && video.keys > 0
        && video.pending.is_none()
        && video.probe.is_none();
    Ok(Report {
        codec,
        pattern,
        seconds,
        encoded_fps,
        received_fps: n as f64 / stats.elapsed,
        complete_frames: n,
        complete_pct,
        received_mbps: video.bytes as f64 * 8e-6 / stats.elapsed,
        received_datagrams: video.packets,
        missing_datagrams: missing,
        datagram_loss_pct: (stats.queued > 0).then(|| missing as f64 * 100. / stats.queued as f64),
        jitter_p95_ms: p95(jitter),
        idr_received: video.keys,
        idr_requests: video.requests,
        idr_probe_ms: video.probe_ms,
        idr_probe_pending: video.probe.is_some(),
        recovery_ms: video.recovery,
        recovery_pending: video.pending.is_some(),
        input_sent: probes.len(),
        input_timeouts,
        input_p95_ms,
        input_p99_ms: metrics.p99_ms,
        meets_targets,
        sender: stats,
    })
}

pub async fn run(s: &Session, root: &Path) -> Result<()> {
    let (mut tx, mut rx) = s.conn.open_bi().await?;
    tx.write_all(MAGIC).await?;
    let mut header = [0; 7];
    timeout(SETUP, rx.read_exact(&mut header)).await??;
    let secs = u16::from_be_bytes([header[4], header[5]]) as u64;
    ensure!(
        &header[..4] == MAGIC && (1..=3600).contains(&secs) && header[6] <= 1,
        "invalid RV21 header"
    );
    let pattern = header[6] == 1;
    let dir = root.join(format!(
        "live-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()
    ));
    fs::create_dir(&dir)?;
    println!("Reports: {} | synthetic={pattern}", dir.display());
    let mut reports = Vec::new();
    for (i, codec) in ["h264", "hevc"].into_iter().enumerate() {
        let mut tag = [0];
        timeout(Duration::from_secs(20), rx.read_exact(&mut tag)).await??;
        ensure!(tag[0] == i as u8, "unexpected codec order");
        println!("Receiving {codec} for {secs}s");
        let start = Instant::now();
        let duration = Duration::from_secs(secs);
        let base = (i as u32) << 31;
        let ((stats, video), input) = timeout(duration + Duration::from_secs(10), async {
            tokio::try_join!(
                receive(s, &mut rx, base, start),
                probes(s, base, start + duration)
            )
        })
        .await??;
        let r = report(&dir, codec, pattern, secs, start, (stats, video), input)?;
        let rtt = r
            .input_p95_ms
            .map(|v| format!("{v:.3} ms"))
            .unwrap_or_else(|| "n/a".into());
        let verdict = if pattern || secs < 300 {
            "diagnostic only"
        } else if r.meets_targets {
            "PASS"
        } else {
            "targets missed"
        };
        println!("{codec} | {:.2} fps | {}/{} complete ({:.3}%) | missing datagrams {} | input p95 {rtt} | {verdict}",r.received_fps,r.complete_frames,r.sender.encoded,r.complete_pct,r.missing_datagrams);
        reports.push(r);
        fs::write(dir.join("live.json"), serde_json::to_vec_pretty(&reports)?)?;
        tx.write_all(&[1]).await?;
    }
    tx.finish()?;
    let mut done = [0];
    timeout(SETUP, rx.read_exact(&mut done)).await??;
    ensure!(done == [2], "missing completion marker");
    Ok(())
}

#[derive(Serialize)]
struct InputStats {
    sent: usize,
    timeouts: usize,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
}
fn write_input(dir: &Path, codec: &str, start: Instant, probes: &[Probe]) -> Result<InputStats> {
    let mut input = BufWriter::new(fs::File::create(dir.join(format!("{codec}-input.csv")))?);
    writeln!(input, "probe_id,sent_ms,rtt_ms")?;
    let mut samples = Vec::new();
    for (id, p) in probes.iter().enumerate() {
        if let Some(ms) = p.ms {
            samples.push(ms);
        }
        writeln!(
            input,
            "{id},{:.3},{}",
            p.sent.duration_since(start).as_secs_f64() * 1000.,
            p.ms.map(|v| format!("{v:.3}")).unwrap_or_default()
        )?;
    }
    input.flush()?;
    Ok(InputStats {
        sent: probes.len(),
        timeouts: probes.len() - samples.len(),
        p95_ms: p95(samples.clone()),
        p99_ms: percentile(samples, 99),
    })
}

/// Host control loop for a paired video-only or video-plus-input session.
/// Video-only peers can request an IDR without ever opening the secondary link.
pub async fn stream_control(
    s: &Session,
    ep: &quinn::Endpoint,
    refresh: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    use crate::stress::optimize::link;
    use std::sync::atomic::Ordering;
    let side = loop {
        let (tx, mut rx) = s.conn.accept_bi().await?;
        let data = timeout(SETUP, rx.read_to_end(4)).await??;
        if data == link::LINK {
            let conn = timeout(SETUP, link::accept_direct(s, ep, tx)).await??;
            break Session {
                conn,
                limit: s.limit(),
            };
        }
        ensure!(
            matches!(ControlMessage::decode(&data)?, ControlMessage::RequestIDR),
            "unexpected video control"
        );
        refresh.store(true, Ordering::Relaxed);
    };
    let echoes = async {
        loop {
            let probe = side.recv_input().await?;
            ensure!(
                matches!(probe, InputEvent::MouseWheel { .. }),
                "expected wheel probe"
            );
            side.send_input(&probe).await?;
        }
    };
    let control = async {
        loop {
            ensure!(
                matches!(s.recv_control().await?, ControlMessage::RequestIDR),
                "expected refresh"
            );
            refresh.store(true, Ordering::Relaxed);
        }
    };
    tokio::select! {
        result=echoes=>result,
        result=control=>result,
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use crate::stress::optimize::Link;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires UDP loopback"]
    async fn refresh_before_and_after_binding_input() -> Result<()> {
        timeout(Duration::from_secs(10), async {
            let dir = tempfile::tempdir()?;
            let (ep, hash) = crate::host(dir.path(), 0)?;
            let addr = ([127, 0, 0, 1], ep.local_addr()?.port()).into();
            let (tx, rx) = std::sync::mpsc::channel();
            let listener = ep.clone();
            let accept = tokio::spawn(async move {
                let c = listener.accept().await.unwrap().await?;
                crate::accept(c, |pin| tx.send(pin).unwrap()).await
            });
            let (client_ep, primary) = crate::connect(addr, dir.path(), |fp, _| {
                assert_eq!(fp, hash);
                Ok(rx.recv_timeout(Duration::from_secs(2))?)
            })
            .await?;
            let host = accept.await??;
            let refresh = AtomicBool::new(false);
            let check_refresh = || async {
                let (mut tx, _) = primary.conn.open_bi().await?;
                tx.write_all(&ControlMessage::RequestIDR.encode()?).await?;
                tx.finish()?;
                while !refresh.swap(false, Ordering::Relaxed) {
                    tokio::task::yield_now().await;
                }
                Ok::<_, anyhow::Error>(())
            };
            let peer = async {
                check_refresh().await?;
                let link = Link::open(&primary, &client_ep).await?;
                let side = Session {
                    conn: link.side.clone(),
                    limit: primary.limit(),
                };
                let probe = InputEvent::MouseWheel { delta: 42 };
                side.send_input(&probe).await?;
                assert!(side.recv_input().await? == probe);
                check_refresh().await?;
                Ok::<_, anyhow::Error>(())
            };
            tokio::select! {
                result=peer=>result,
                result=stream_control(&host,&ep,&refresh)=>result,
            }
        })
        .await?
    }
}
