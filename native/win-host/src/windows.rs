pub(crate) mod agent;
mod input;
mod pointer;
use anyhow::{bail, ensure, Context, Result};
use core_net::live::{
    tune::{Suite, Trial, CASES},
    Host, Sender,
};
use core_net::{discovery::Discovery, stress::Meter, Session};
use std::{
    ffi::{c_char, c_void, CStr},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

extern "C" {
    fn hw_open(
        fps: u32,
        mbps: u32,
        hevc: i32,
        pattern: i32,
        adaptive_gop: i32,
        au_bytes: u32,
    ) -> *mut c_void;
    fn hw_stats(ctx: *const c_void) -> HwStats;
    fn hw_error() -> *const c_char;
    fn hw_next(
        ctx: *mut c_void,
        idr: i32,
        mbps: u32,
        wait_ms: u32,
        data: *mut *const u8,
        len: *mut u32,
        us: *mut u32,
    ) -> i32;
    fn hw_reopen(ctx: *mut *mut c_void, mbps: u32) -> i32;
    fn hw_close(ctx: *mut c_void);
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum Source {
    Desktop = 0,
    Control = -1,
    Pattern1080 = 1,
    Pattern1440 = 2,
    #[cfg(test)]
    Detail1440 = 3,
}

#[derive(Default)]
#[repr(C)]
struct HwStats {
    width: u32,
    height: u32,
    fps: u32,
    pointer_only: u32,
    merged: u32,
    timeouts: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

// A rate-control hint for complete AVC access units, not a packet or buffer limit.
const VIEWER_AU_BYTES: u32 = 192 * 1024;

#[derive(Debug)]
struct ReopenRequired(String);
impl std::fmt::Display for ReopenRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

const RECOVERY_LIMIT: Duration = Duration::from_secs(8);

struct Encoder {
    ctx: *mut c_void,
    wait_ms: u32,
    retry_pointer: bool,
    cursor: CursorSlots,
    pointer: Option<pointer::Tracker>,
}

#[derive(Default)]
struct CursorSlots {
    affected: u64,
    encoded: u64,
    timeout: u64,
    exhausted: u64,
}

impl CursorSlots {
    // DXGI releases each pointer-only lease before returning status 2.
    // Keep the original deadline even if several cursor events arrive.
    fn acquire(
        &mut self,
        budget_ms: u32,
        mut poll: impl FnMut(u32) -> i32,
        elapsed: impl Fn() -> Duration,
    ) -> i32 {
        let mut status = poll(budget_ms);
        if status != 2 {
            return status;
        }
        self.affected += 1;
        let budget = Duration::from_millis(budget_ms.into());
        while status == 2 {
            let remaining = budget.saturating_sub(elapsed()).as_millis() as u32;
            if remaining == 0 {
                self.exhausted += 1;
                return 0;
            }
            status = poll(remaining);
        }
        match status {
            1 => self.encoded += 1,
            0 => self.timeout += 1,
            _ => {}
        }
        status
    }
}

#[test]
fn cursor_events_share_one_acquisition_deadline() {
    use std::cell::Cell;
    let mut slots = CursorSlots::default();
    let clock = Cell::new(0);
    let mut waits = vec![];
    let status = slots.acquire(
        16,
        |ms| {
            waits.push(ms);
            clock.set(clock.get() + 3500);
            if waits.len() == 3 {
                1
            } else {
                2
            }
        },
        || Duration::from_micros(clock.get()),
    );
    assert_eq!(status, 1);
    assert_eq!(waits, [16, 12, 9]);
    assert_eq!((slots.affected, slots.encoded), (1, 1));
}

#[test]
fn cursor_retry_preserves_timeout_error_and_exhaustion() {
    let mut slots = CursorSlots::default();
    for result in [0, -1] {
        let mut events = [2, result].into_iter();
        assert_eq!(
            slots.acquire(16, |_| events.next().unwrap(), || Duration::from_millis(2)),
            result
        );
    }
    assert_eq!(
        slots.acquire(
            16,
            |ms| {
                assert_eq!(ms, 16);
                2
            },
            || Duration::from_micros(15500)
        ),
        0
    );
    assert_eq!(slots.acquire(16, |_| 0, || panic!("no retry")), 0);
    assert_eq!((slots.affected, slots.timeout, slots.exhausted), (3, 1, 1));
}
fn error() -> anyhow::Error {
    // Native diagnostics live in a NUL-terminated thread-local buffer.
    anyhow::anyhow!(
        "{}",
        unsafe { CStr::from_ptr(hw_error()) }.to_string_lossy()
    )
}
impl Encoder {
    fn stats(&self) -> HwStats {
        // The context is owned by this encoder and remains on the calling thread.
        unsafe { hw_stats(self.ctx) }
    }
    fn open(fps: u32, hevc: bool, source: Source, adaptive: bool, au_bytes: u32) -> Result<Self> {
        let ctx = unsafe {
            hw_open(
                fps,
                25,
                hevc.into(),
                (source as i32).max(0),
                adaptive.into(),
                au_bytes,
            )
        };
        if ctx.is_null() {
            return Err(error());
        }
        // Use the actual display-capped FPS selected during native initialization.
        let actual = unsafe { hw_stats(ctx) }.fps;
        Ok(Self {
            ctx,
            wait_ms: 1000 / actual,
            retry_pointer: false,
            cursor: CursorSlots::default(),
            pointer: None,
        })
    }
    // On a transient failure the native context retains the output identity
    // but cannot acquire again until a later reopen succeeds.
    fn reopen(&mut self, rate: u32) -> Result<bool> {
        match unsafe { hw_reopen(&mut self.ctx, rate) } {
            1 => {
                self.wait_ms = 1000 / self.stats().fps;
                if let Some(tracker) = self.pointer.as_mut() {
                    tracker.enable(self.ctx);
                }
                Ok(true)
            }
            0 => Ok(false),
            _ => Err(error().context("reopening DXGI capture")),
        }
    }
    async fn restore(
        &mut self,
        rate: u32,
        since: Instant,
        stop: impl Fn() -> bool,
    ) -> Result<Option<HwStats>> {
        loop {
            if stop() {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            if stop() {
                return Ok(None);
            }
            ensure!(
                since.elapsed() < RECOVERY_LIMIT,
                "DXGI recovery timed out: {}",
                error()
            );
            if self.reopen(rate)? {
                return Ok(Some(self.stats()));
            }
        }
    }

    fn next(&mut self, idr: bool, rate: u32) -> Result<Option<(&[u8], u32)>> {
        let (mut data, mut len, mut us) = (std::ptr::null(), 0, 0);
        // The exclusive borrow keeps the AMF buffer alive through the send.
        let mut poll = |wait_ms| unsafe {
            let code = hw_next(
                self.ctx,
                idr.into(),
                rate,
                wait_ms,
                &mut data,
                &mut len,
                &mut us,
            );
            if let Some(tracker) = &mut self.pointer {
                match code {
                    1 | 2 => tracker.poll(self.ctx),
                    -2 => tracker.reset(),
                    _ => {}
                }
            }
            code
        };
        let status = if self.retry_pointer {
            let start = Instant::now();
            self.cursor.acquire(self.wait_ms, poll, || start.elapsed())
        } else {
            poll(self.wait_ms)
        };
        match status {
            1 => Ok(Some((
                unsafe { std::slice::from_raw_parts(data, len as usize) },
                us,
            ))),
            0 | 2 => Ok(None),
            -2 => Err(anyhow::Error::msg(ReopenRequired(error().to_string()))),
            _ => Err(error()),
        }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { hw_close(self.ctx) }
    }
}

fn flags(data: &[u8], hevc: bool) -> Result<u8> {
    ensure!(
        data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]),
        "expected Annex B"
    );
    let key = data.windows(4).any(|n| {
        n[..3] == [0, 0, 1]
            && if hevc {
                matches!((n[3] >> 1) & 63, 19 | 20)
            } else {
                n[3] & 31 == 5
            }
    });
    Ok(u8::from(key) | u8::from(hevc) << 1)
}

pub(crate) async fn run(binding: Option<&agent::Binding>) -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_default();
    if !matches!(
        mode.as_str(),
        "bench"
            | "serve"
            | "control"
            | "agent"
            | "pattern"
            | "pattern1440"
            | "test-stream"
            | "live"
            | "live-pattern"
            | "tune"
            | "tune-pattern"
            | "verify"
            | "verify-pattern"
            | "isolate"
            | "isolate-pattern"
    ) {
        println!("win-host doctor [agent]");
        println!("win-host control 60 h264 600 45321 --relisten");
        println!("win-host isolate|isolate-pattern [seconds_per_phase=300] [port=45321]");
        println!("win-host verify|verify-pattern [seconds_per_case=300] [port=45321]");
        println!("win-host tune|tune-pattern [seconds_per_case=30] [port=45321]");
        println!("win-host live|live-pattern [seconds_per_codec=300] [port=45321]");
        println!("win-host bench|serve|control|agent|pattern|pattern1440|test-stream [60|120] [h264|hevc] [seconds=30] [port=45321]");
        return Ok(());
    }
    let isolate = matches!(mode.as_str(), "isolate" | "isolate-pattern");
    let verify = isolate || matches!(mode.as_str(), "verify" | "verify-pattern");
    let suite = if isolate {
        Suite::Isolate
    } else if verify {
        Suite::Verify
    } else {
        Suite::Full
    };
    let tune = verify || matches!(mode.as_str(), "tune" | "tune-pattern");
    let live = tune || matches!(mode.as_str(), "live" | "live-pattern");
    let fps = if live {
        60
    } else {
        args.next().unwrap_or_else(|| "60".into()).parse::<u32>()?
    };
    let hevc = match (if live { None } else { args.next() }).as_deref() {
        None | Some("h264") => false,
        Some("hevc") => true,
        _ => bail!("expected h264 or hevc"),
    };
    let secs = args
        .next()
        .unwrap_or_else(|| {
            if verify || (live && !tune) {
                "300"
            } else {
                "30"
            }
            .into()
        })
        .parse::<u64>()?;
    let port = args
        .next()
        .unwrap_or_else(|| "45321".into())
        .parse::<u16>()?;
    let relisten = match args.next().as_deref() {
        None => false,
        Some("--relisten") if mode == "control" => true,
        _ => bail!("only standalone control supports --relisten after the port"),
    };
    ensure!(
        matches!(fps, 60 | 120) && (1..=3600).contains(&secs) && args.next().is_none(),
        "expected 60 or 120 FPS and 1..3600 seconds"
    );
    let source = match mode.as_str() {
        "pattern" | "test-stream" => Source::Pattern1080,
        "pattern1440" | "live-pattern" | "tune-pattern" | "verify-pattern" | "isolate-pattern" => {
            Source::Pattern1440
        }
        "control" | "agent" => {
            use windows_sys::Win32::UI::HiDpi::*;
            ensure!(
                unsafe {
                    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                } != 0,
                "Cannot enable per-monitor coordinates"
            );
            println!("CONTROL enabled for the paired peer on this desktop. Ctrl+C stops sharing.");
            Source::Control
        }
        _ => Source::Desktop,
    };
    if matches!(mode.as_str(), "bench" | "pattern" | "pattern1440") {
        return capture(None, fps, hevc, secs, source, None, &AtomicBool::new(true))
            .await
            .map(|_| ());
    }
    let test_peer = std::env::var_os("P2P_VIEWER_TEST_PEER")
        .map(|value| value.to_string_lossy().parse::<std::net::Ipv4Addr>())
        .transpose()
        .context("P2P_VIEWER_TEST_PEER must be one private IPv4 address")?;
    if let Some(peer) = test_peer {
        ensure!(
            peer.is_private() || peer.is_loopback(),
            "test peer must be private IPv4 or loopback"
        );
    }
    let (ep, hash) = core_net::host(&core_net::state_dir()?, port)?;
    let port = ep.local_addr()?.port();
    let label = if matches!(
        mode.as_str(),
        "test-stream" | "live-pattern" | "tune-pattern" | "verify-pattern" | "isolate-pattern"
    ) {
        "GPU pattern"
    } else {
        "first active AMD desktop"
    };
    let total = if tune {
        secs * suite.indices().len() as u64
    } else if live {
        secs * 2
    } else {
        secs
    };
    println!(
        "Sharing {label} after PIN pairing for {total}s of capture | UDP {port}\nSHA-256 {hash}"
    );
    let _mdns = Discovery::new()
        .and_then(|d| {
            d.advertise(&format!("p2p-{}", &hash[..12]), port)?;
            Ok(d)
        })
        .map_err(|e| eprintln!("mDNS: {e}, use IP"))
        .ok();
    if let Some(peer) = test_peer {
        eprintln!("TEST ONLY | fixed PIN 1 | only {peer} allowed | clear P2P_VIEWER_TEST_PEER for random PIN");
    }
    if mode == "control" && test_peer.is_some() {
        eprintln!("TEST ONLY | pairing grants immediate desktop control without console confirmation. Verify the peer IP now.");
    }
    let pair = |previous: Option<std::net::IpAddr>| {
        let ep = &ep;
        async move {
            let c = loop {
                let incoming = ep.accept().await.context("endpoint closed")?;
                let ip = incoming.remote_address().ip();
                if previous.is_some_and(|peer| peer != ip)
                    || test_peer.is_some_and(|peer| peer != ip)
                {
                    incoming.refuse();
                    continue;
                }
                break incoming.await?;
            };
            let addr = c.remote_address();
            let session = Arc::new(if let Some(peer) = test_peer {
                core_net::accept_test_peer(c, peer, |_| println!("{addr} | TEST PIN 1 (60s)"))
                    .await?
            } else {
                core_net::accept(c, |pin| {
                    println!(
                        "{addr} | PIN {} (one use, 60s)",
                        String::from_utf8_lossy(&pin)
                    )
                })
                .await?
            });
            Ok::<_, anyhow::Error>((session, addr))
        }
    };
    let mut retry: Option<(Instant, std::net::IpAddr)> = None;
    loop {
        let (session, addr) = if let Some((end, previous)) = retry {
            let wait = Duration::from_secs(60).min(end.saturating_duration_since(Instant::now()));
            println!("Control lease expired. Waiting up to {}s for fresh PIN pairing on UDP {port}. Ctrl+C to stop.",wait.as_secs());
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => return Ok(()),
                result = tokio::time::timeout(wait, pair(Some(previous))) => match result {
                    Ok(result) => result?,
                    Err(_) => { println!("Pairing window closed."); return Ok(()); }
                }
            }
        } else {
            pair(None).await?
        };
        let secs = retry.map_or(secs, |(end, _)| {
            end.saturating_duration_since(Instant::now()).as_secs()
        });
        if secs == 0 {
            session.close();
            return Ok(());
        }
        let deadline = retry.map_or_else(
            || Instant::now() + Duration::from_secs(secs),
            |(end, _)| end,
        );
        if let Some(binding) = binding {
            binding.attach(&session)?;
            tokio::task::yield_now().await;
        }
        if mode == "agent" && test_peer.is_some() {
            println!("TEST PIN. Type allow on Windows to grant {addr} control of this desktop.");
            let (tx, rx) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let mut answer = String::new();
                let _ = tx.send(std::io::stdin().read_line(&mut answer).map(|_| answer));
            });
            let answer = tokio::time::timeout(Duration::from_secs(60), rx)
                .await
                .context("approval expired")?
                .context("approval prompt closed")?
                .context("cannot read host approval")?;
            ensure!(
                answer.trim() == "allow" && !session.disconnected(),
                "control denied"
            );
        }
        println!("Sharing {label} with {addr}. Ctrl+C to stop.");
        let result = async {
            let mut channel = if tune {
                Some(Host::tune(&session, &ep, secs, mode.ends_with("-pattern"), suite).await?)
            } else if live {
                Some(Host::accept(&session, secs, mode == "live-pattern").await?)
            } else {
                None
            };
            let refresh = Arc::new(AtomicBool::new(true));
            let request = refresh.clone();
            let s = session.clone();
            let endpoint = ep.clone();
            tokio::spawn(async move {
                if !live {
                    let _ = core_net::live::stream_control(&s, &endpoint, &request).await;
                } else {
                    while let Ok(protocol::ControlMessage::RequestIDR) = s.recv_control().await {
                        request.store(true, Ordering::Relaxed);
                    }
                }
                s.close();
            });
            let mut end = CaptureEnd::Finished;
            if let Some(ch) = &channel {
                ch.trial.gate.spawn(session.clone());
            }
            if tune {
                let ch = channel.as_mut().context("missing RV22 session")?;
                for (position, &index) in suite.indices().iter().enumerate() {
                    println!(
                        "Trial {} of {} | {}",
                        position + 1,
                        suite.indices().len(),
                        CASES[index].name
                    );
                    let idle = suite.idle(index, secs);
                    println!("Waiting {idle:?} for input probes without desktop capture.");
                    ch.begin(index, idle).await?;
                    capture(Some(&session), fps, false, secs, source, Some(ch), &refresh).await?;
                }
            } else {
                end = capture(
                    Some(&session),
                    fps,
                    hevc,
                    secs,
                    source,
                    channel.as_mut(),
                    &refresh,
                )
                .await?;
                if live {
                    capture(
                        Some(&session),
                        fps,
                        true,
                        secs,
                        source,
                        channel.as_mut(),
                        &refresh,
                    )
                    .await?;
                }
            }
            if let Some(ch) = channel {
                ch.complete().await?;
            }
            Ok(end)
        }
        .await;
        session.close();
        if relisten
            && matches!(result, Ok(CaptureEnd::LeaseExpired))
            && deadline.saturating_duration_since(Instant::now()).as_secs() > 0
        {
            binding.context("missing console supervisor")?.detach()?;
            retry = Some((deadline, addr.ip()));
            continue;
        }
        ep.wait_idle().await;
        return result.map(|_| ());
    }
}

#[derive(Default)]
struct NextFrame {
    total: u64,
    dropped: u64,
}

#[derive(Default)]
struct IdrFollow {
    previous_recovery: Option<bool>,
    regular: NextFrame,
    recovery: NextFrame,
}

impl IdrFollow {
    // Classify by the preceding admitted IDR. The last IDR may have no successor.
    fn record(&mut self, sent: bool, key: bool, recovery: bool) {
        if let Some(previous) = self.previous_recovery {
            let counter = if previous {
                &mut self.recovery
            } else {
                &mut self.regular
            };
            counter.total += 1;
            counter.dropped += u64::from(!sent);
        }
        self.previous_recovery = (sent && key).then_some(recovery);
    }
}

#[test]
fn count_only_immediate_successors_of_admitted_idrs() {
    let mut stats = IdrFollow::default();
    stats.record(true, true, false);
    stats.record(false, false, false);
    stats.record(false, true, true);
    stats.record(true, true, true);
    stats.record(true, false, false);
    stats.record(false, false, false);
    stats.record(true, true, true);
    stats.record(false, true, true);
    stats.record(true, true, true);
    assert_eq!((stats.regular.dropped, stats.regular.total), (1, 1));
    assert_eq!((stats.recovery.dropped, stats.recovery.total), (1, 2));
}

#[derive(Default)]
struct DrainStats {
    attempts: u64,
    recovered: u64,
    expired: u64,
    no_slack: u64,
    max_wait: Duration,
    total_wait: Duration,
}

// Only poll when over budget. Never hold a QUIC lock between samples.
fn wait_for_sample(start: Instant, target: Duration) {
    while start.elapsed() < target {
        std::hint::spin_loop();
    }
}

impl DrainStats {
    // Called only when the initial backlog exceeds one average frame.
    // The capture thread owns the AMF buffer. QUIC drains on runtime workers.
    fn recheck(
        &mut self,
        slack: Duration,
        budget: usize,
        mut sample: impl FnMut(Duration) -> (Duration, usize),
    ) -> bool {
        let limit = slack.min(Duration::from_millis(1));
        if limit < Duration::from_micros(250) {
            self.no_slack += 1;
            return false;
        }
        self.attempts += 1;
        // Absolute offsets prevent drift. Leave 1/8 of the window for the
        // final queue read instead of scheduling it exactly at the deadline.
        let mut elapsed = Duration::ZERO;
        let mut admitted = false;
        for tick in [1, 3, 5, 7] {
            let target = limit * tick / 8;
            if target <= elapsed {
                continue;
            }
            let (observed, backlog) = sample(target);
            elapsed = observed;
            if observed > limit {
                self.expired += 1;
                break;
            }
            if backlog <= budget {
                self.recovered += 1;
                admitted = true;
                break;
            }
        }
        self.max_wait = self.max_wait.max(elapsed);
        self.total_wait += elapsed;
        admitted
    }
}

#[test]
fn backlog_bursts_and_sustained_pressure() {
    let mut stats = DrainStats::default();
    let mut admitted = 0;
    for frame in 0..10_000 {
        let mut polls = 0;
        let ok = stats.recheck(Duration::from_millis(4), 52083, |target| {
            polls += 1;
            (
                target,
                if frame % 2 == 0 && polls == 2 {
                    52083
                } else {
                    459456
                },
            )
        });
        assert_eq!(polls, if ok { 2 } else { 4 });
        admitted += usize::from(ok);
    }
    assert_eq!(admitted, 5000);
    assert_eq!(stats.recovered, 5000);
    assert_eq!(stats.max_wait, Duration::from_micros(875));
    assert_eq!(stats.total_wait, Duration::from_millis(6250));
}

#[test]
fn backlog_check_rejects_late_wakes_and_preserves_send_reserve() {
    let mut stats = DrainStats::default();
    assert!(!stats.recheck(Duration::from_micros(249), 10, |_| panic!("no slack")));
    assert!(!stats.recheck(Duration::from_micros(400), 10, |_| (
        Duration::from_micros(401),
        0
    )));
    assert!(stats.recheck(Duration::from_micros(250), 10, |step| (step, 0)));
    assert_eq!(
        (
            stats.attempts,
            stats.no_slack,
            stats.expired,
            stats.recovered
        ),
        (2, 1, 1, 1)
    );
}

#[test]
fn backlog_recheck_skips_missed_offsets() {
    let mut stats = DrainStats::default();
    let mut offsets = vec![];
    assert!(stats.recheck(Duration::from_millis(1), 100, |target| {
        offsets.push(target.as_micros());
        if offsets.len() == 1 {
            (Duration::from_micros(640), 101)
        } else {
            (target, 100)
        }
    }));
    assert_eq!(offsets, [125, 875]);
}

#[test]
#[ignore = "wall-clock comparison, run on Windows without other load"]
fn compare_recheck_timing() {
    // Synthetic queue draining after 400 us. Report rather than assert timing
    // because preemption depends on machine load.
    for spin in [false, true] {
        let mut stats = DrainStats::default();
        for _ in 0..200 {
            let start = Instant::now();
            if spin {
                stats.recheck(Duration::from_millis(1), 0, |target| {
                    wait_for_sample(start, target);
                    let elapsed = start.elapsed();
                    (elapsed, usize::from(elapsed < Duration::from_micros(400)))
                });
            } else {
                stats.attempts += 1;
                loop {
                    std::thread::sleep(Duration::from_micros(250));
                    let elapsed = start.elapsed();
                    if elapsed > Duration::from_millis(1) {
                        stats.expired += 1;
                    } else if elapsed >= Duration::from_micros(400) {
                        stats.recovered += 1;
                    } else if elapsed <= Duration::from_micros(750) {
                        continue;
                    }
                    stats.total_wait += elapsed;
                    break;
                }
            }
        }
        println!(
            "spin={spin} admitted={} late={} mean={:?}",
            stats.recovered,
            stats.expired,
            stats.total_wait / 200
        );
        assert_eq!(stats.recovered + stats.expired, stats.attempts);
    }
}

enum CaptureEnd {
    Finished,
    LeaseExpired,
}

async fn capture(
    session: Option<&Arc<Session>>,
    fps: u32,
    hevc: bool,
    secs: u64,
    source: Source,
    mut channel: Option<&mut Host>,
    refresh: &AtomicBool,
) -> Result<CaptureEnd> {
    // Keep diagnostic suites and other requested modes on their own GOP policies.
    let viewer_avc = channel.is_none() && session.is_some() && !hevc && fps == 60;
    let adaptive = channel
        .as_ref()
        .map_or(viewer_avc, |ch| ch.trial.profile.long_gop);
    let au_bytes = if viewer_avc { VIEWER_AU_BYTES } else { 0 };
    let mut encoder = Encoder::open(fps, hevc, source, adaptive, au_bytes)?;
    let mut fps = encoder.stats().fps;
    let input = if matches!(source, Source::Control) {
        let peer = session.context("missing paired session")?.clone();
        encoder.pointer = Some(pointer::Tracker::start(encoder.ctx, peer.clone()));
        Some(input::start(peer, encoder.stats()))
    } else {
        None
    };
    let capacity = session.map_or(0, |s| s.video_space());
    let mut queued = 0;
    if let Some(ch) = channel.as_mut() {
        ch.start(hevc).await?;
    }
    let mut default_trial = Trial::default();
    let paced_viewer = channel.is_none() && session.is_some() && !hevc && fps == 60;
    encoder.retry_pointer = paced_viewer && matches!(source, Source::Desktop | Source::Control);
    let mut drain = DrainStats::default();
    let mut late_before_read = 0u64;
    let mut max_read = Duration::ZERO;
    if paced_viewer {
        default_trial.profile = core_net::live::tune::STREAM_PROFILE;
        // Keep the RV22 reference profiles unchanged.
        default_trial.profile.stable_rate = true;
        let gop = if adaptive {
            "adaptive GOP"
        } else {
            "fixed GOP"
        };
        println!("H.264 60 FPS | paced IDR | {gop} | stable rate | paired input link on demand");
    }
    let trial = channel.as_ref().map_or(&default_trial, |ch| &ch.trial);
    let base = if hevc { 1 << 31 } else { trial.base };
    let mut pressure = Pressure::default();
    let mut times = Vec::new();
    let (mut bytes, mut drops, mut keys) = (0usize, 0, 0);
    let (mut backlog_drops, mut timeouts, mut partial, mut key_drops) = (0u64, 0u64, 0u64, 0u64);
    let (mut retry_keys, mut requested_keys) = (0u64, 0u64);
    let mut peak_backlog = 0;
    let (mut reductions, mut increases) = (0u64, 0u64);
    let mut follow = IdrFollow::default();
    let mut key_sizes = Vec::new();
    let (mut oversized_keys, mut oversized_delta) = (0u64, 0u64);
    let mut rate = 25;
    let mut changed = Instant::now();
    let meter = Meter::start();
    let start = Instant::now();
    let mut period = Duration::from_secs_f64(1. / fps as f64);
    let mut epoch = start;
    let mut recovering: Option<Instant> = None;
    let mut restored_screen = None;
    let mut over = 0usize;
    let mut due = start;
    let mut slot = 0u64;
    let mut skipped = 0u64;
    let mut late = 0u64;
    let mut retry = false;
    let mut idr = true;
    'capture: while start.elapsed() < Duration::from_secs(secs) {
        if session.as_ref().is_some_and(|s| s.disconnected()) {
            break;
        }
        if due >= start + Duration::from_secs(secs) {
            std::thread::sleep(
                (start + Duration::from_secs(secs)).saturating_duration_since(Instant::now()),
            );
            break;
        }
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if due.elapsed() >= period {
            late += 1;
        }
        slot += 1;
        due = epoch + Duration::from_secs_f64(slot as f64 / fps as f64);
        if Instant::now().saturating_duration_since(due) > period {
            let previous = slot;
            slot = (epoch.elapsed().as_secs_f64() * fps as f64).ceil() as u64;
            skipped += slot - previous;
            due = epoch + Duration::from_secs_f64(slot as f64 / fps as f64);
        }
        idr |= refresh.swap(false, Ordering::Relaxed);
        if recovering.is_some_and(|since| since.elapsed() >= RECOVERY_LIMIT) {
            bail!("DXGI recovery timed out before a fresh keyframe was sent");
        }
        let (data, us) = match encoder.next(idr, rate) {
            Ok(Some(frame)) => frame,
            Ok(None) => continue,
            Err(e)
                if e.is::<ReopenRequired>()
                    && channel.is_none()
                    && matches!(source, Source::Control | Source::Desktop) =>
            {
                let since = *recovering.get_or_insert_with(Instant::now);
                if let Some(gate) = &input {
                    gate.pause()?;
                }
                eprintln!("{e} | reopening the same display for up to 8s");
                let Some(screen) = encoder
                    .restore(rate, since, || {
                        session.is_some_and(|s| s.disconnected())
                            || start.elapsed() >= Duration::from_secs(secs)
                    })
                    .await?
                else {
                    break 'capture;
                };
                fps = screen.fps;
                period = Duration::from_secs_f64(1. / fps as f64);
                epoch = Instant::now();
                due = epoch;
                slot = 0;
                idr = true;
                restored_screen = Some(screen);
                continue;
            }
            Err(e) => return Err(e),
        };
        over += usize::from(u64::from(us) * u64::from(fps) > 1_000_000);
        let flags = flags(data, hevc)?;
        ensure!(!idr || flags & 1 != 0, "AMF did not emit requested IDR");
        let recovery = idr && !times.is_empty();
        if recovery {
            if retry {
                retry_keys += 1;
            } else {
                requested_keys += 1;
            }
        }
        idr = false;
        retry = false;
        keys += usize::from(flags & 1);
        if au_bytes > 0 && data.len() > au_bytes as usize {
            if flags & 1 != 0 {
                oversized_keys += 1;
            } else {
                oversized_delta += 1;
            }
        }
        let id = times.len() as u32;
        times.push(us);
        bytes += data.len();
        if let Some(s) = &session {
            let free = s.video_space();
            let backlog = capacity.saturating_sub(free);
            let budget = rate as usize * 125000 / fps as usize;
            peak_backlog = peak_backlog.max(backlog);
            let check_start = Instant::now();
            let admitted = backlog <= budget
                || (paced_viewer && {
                    // Leave time for IDR pacing plus submission. Do not extend the send timeout.
                    let reserve = if flags & 1 != 0 { 7 } else { 1 };
                    let slack = period.saturating_sub(
                        Duration::from_micros(us.into()) + Duration::from_millis(reserve),
                    );
                    drain.recheck(slack, budget, |target| {
                        wait_for_sample(check_start, target);
                        let before = check_start.elapsed();
                        if before > slack.min(Duration::from_millis(1)) {
                            late_before_read += 1;
                            return (before, backlog);
                        }
                        let pending = capacity.saturating_sub(s.video_space());
                        let after = check_start.elapsed();
                        max_read = max_read.max(after - before);
                        (after, pending)
                    })
                });
            let sent = if !admitted {
                backlog_drops += 1;
                false
            } else {
                let before = queued;
                match tokio::time::timeout(
                    period.saturating_sub(check_start.elapsed()),
                    trial.send(s, data, base | id, flags, &mut queued),
                )
                .await
                {
                    Ok(Err(_)) if s.disconnected() => break,
                    Ok(r) => {
                        r?;
                        true
                    }
                    Err(_) => {
                        timeouts += 1;
                        partial += u64::from(queued > before);
                        false
                    }
                }
            };
            if sent && flags & 1 != 0 {
                if let Some(screen) = restored_screen.take() {
                    println!(
                        "DXGI recovered | {}x{} at {} FPS | IDR sent | session retained",
                        screen.width, screen.height, screen.fps
                    );
                    if let Some(gate) = &input {
                        gate.resume(screen);
                    }
                    recovering = None;
                }
            }
            if paced_viewer {
                let key = flags & 1 != 0;
                if key && sent {
                    key_sizes.push(data.len());
                }
                follow.record(sent, key, recovery);
            }
            if !sent {
                drops += 1;
                key_drops += u64::from(flags & 1);
                idr = true;
                retry = true;
            }
            if trial.profile.stable_rate {
                let next = pressure.update(rate, !sent, start.elapsed());
                reductions += u64::from(next < rate);
                increases += u64::from(next > rate);
                rate = next;
            } else if !sent {
                if changed.elapsed() >= Duration::from_millis(500) {
                    rate = (rate * 4 / 5).max(10);
                    changed = Instant::now();
                }
            } else if rate < 25 && changed.elapsed() >= Duration::from_secs(3) {
                rate += 1;
                changed = Instant::now();
            }
        } else if restored_screen.take().is_some() {
            recovering = None;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    println!("Scheduler starts late by >=1 frame {late} | slots skipped {skipped}");
    let cpu = meter.finish().cpu_pct_one_core;
    ensure!(
        !times.is_empty(),
        "no frames, move a window on the active display"
    );
    times.sort_unstable();
    let n = times.len();
    println!(
        "Encode over {:.3} ms budget: {over}/{n}",
        period.as_secs_f64() * 1000.
    );
    println!("{elapsed:.2}s | encoded {n} ({:.2} fps) | {:.2} Mbps | IDR {keys} | sender drops {drops} | final target {rate} Mbps",n as f64/elapsed,bytes as f64*8e-6/elapsed);
    println!(
        "Encode p50/p95/max {:.3}/{:.3}/{:.3} ms",
        times[n / 2] as f64 / 1000.,
        times[(n * 95).div_ceil(100) - 1] as f64 / 1000.,
        times[n - 1] as f64 / 1000.
    );
    if session.is_some() {
        if au_bytes > 0 {
            println!("Encoded over {au_bytes} B target | IDR {oversized_keys}/{keys} | delta {oversized_delta}/{}", n - keys);
        }
        if paced_viewer {
            let after_key = follow.regular.dropped + follow.recovery.dropped;
            println!("Rate changes | down {reductions} | up {increases} | drops immediately after sent IDR {after_key}");
            println!(
                "Next frame drops | startup/periodic {}/{} | recovery {}/{}",
                follow.regular.dropped,
                follow.regular.total,
                follow.recovery.dropped,
                follow.recovery.total
            );
            key_sizes.sort_unstable();
            if let Some(max) = key_sizes.last() {
                let n = key_sizes.len();
                println!(
                    "Sent IDR bytes p50/p95/max {}/{}/{max}",
                    key_sizes[(n - 1) / 2],
                    key_sizes[(n * 95).div_ceil(100) - 1]
                );
            }
            println!("Recheck timing | late before read {late_before_read} | late during read {} | max read {:.3} ms",
                drain.expired - late_before_read, max_read.as_secs_f64()*1000.);
            println!("Backlog recheck | attempts {} | admitted {} | late {} | still queued {} | no slack {} | max wait {:.3} ms | total wait {:.3} ms",
                drain.attempts, drain.recovered, drain.expired, drain.attempts - drain.recovered - drain.expired, drain.no_slack, drain.max_wait.as_secs_f64()*1000., drain.total_wait.as_secs_f64()*1000.);
        }
        println!("Sender drops by cause | backlog {backlog_drops} | timeout {timeouts} (partial {partial}) | IDR drops {key_drops} | peak backlog {peak_backlog} B");
        println!(
            "Forced IDR after startup | sender retry {retry_keys} | peer refresh {requested_keys}"
        );
    }
    if encoder.retry_pointer {
        let cursor = &encoder.cursor;
        println!("DXGI cursor slots | affected {} | encoded after cursor {} | timeout after cursor {} | budget exhausted {}",
            cursor.affected,cursor.encoded,cursor.timeout,cursor.exhausted);
    }
    let normalized =
        cpu.map(|v| v / std::thread::available_parallelism().map_or(1, usize::from) as f64);
    if let Some(ch) = channel {
        let hw = encoder.stats();
        ch.finish(&Sender {
            width: hw.width,
            height: hw.height,
            target_fps: fps,
            elapsed,
            encoded: n,
            bytes,
            queued,
            drops,
            keys,
            cpu_pct: normalized,
            encode_p95_ms: times[(n * 95).div_ceil(100) - 1] as f64 / 1000.,
            pointer_only: hw.pointer_only,
            merged: hw.merged,
            timeouts: hw.timeouts,
            late,
            skipped,
            over_budget: over,
            final_mbps: rate,
        })
        .await?;
    }
    if let Some(cpu) = cpu {
        println!(
            "Process CPU {:.2}% normalized | {cpu:.2}% of one core",
            cpu / std::thread::available_parallelism()?.get() as f64
        );
    }
    Ok(if input.as_ref().is_some_and(input::Gate::can_pair_again) {
        CaptureEnd::LeaseExpired
    } else {
        CaptureEnd::Finished
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_retry_propagates_duplication_failure() {
        let mut responses = [2, -2].into_iter();
        let mut slots = CursorSlots::default();
        assert_eq!(
            slots.acquire(16, |_| responses.next().unwrap(), || Duration::ZERO),
            -2
        );
        assert_eq!(slots.timeout + slots.exhausted, 0);
        let cause = anyhow::Error::msg(ReopenRequired(
            "ReleaseFrame: DXGI_ERROR_INVALID_CALL (0x887a0001)".into(),
        ));
        assert!(cause.is::<ReopenRequired>());
        assert!(cause
            .to_string()
            .contains("ReleaseFrame: DXGI_ERROR_INVALID_CALL"));
    }

    #[tokio::test]
    #[ignore = "requires unlocked AMD desktop and AMF"]
    async fn reopen_desktop_and_force_clean_frame() -> Result<()> {
        // Exercise real DXGI recreation without changing any display settings.
        let mut enc = Encoder::open(60, false, Source::Desktop, true, VIEWER_AU_BYTES)?;
        let original = enc.stats();
        assert!(enc.restore(20, Instant::now(), || true).await?.is_none());
        let rebuilt = enc.restore(20, Instant::now(), || false).await?.unwrap();
        assert_eq!(
            (rebuilt.left, rebuilt.top, rebuilt.width, rebuilt.height),
            (original.left, original.top, original.width, original.height)
        );
        for _ in 0..120 {
            if let Some((data, _)) = enc.next(true, 20)? {
                assert_eq!(flags(data, false)?, 1);
                return Ok(());
            }
        }
        bail!("no desktop update on reopened display")
    }

    #[test]
    fn annex_b_flags() {
        assert_eq!(flags(&[0, 0, 0, 1, 0x67, 0, 0, 1, 0x65], false).unwrap(), 1);
        assert_eq!(flags(&[0, 0, 1, 40], true).unwrap(), 3);
        assert_eq!(flags(&[0, 0, 1, 2], true).unwrap(), 2);
        assert!(flags(&[0, 0, 2, 5], false).is_err());
    }
    #[test]
    #[ignore = "requires AMD hardware, AMF and ffprobe on PATH"]
    fn amf_bitstreams() -> Result<()> {
        for hevc in [false, true] {
            let mut enc = Encoder::open(60, hevc, Source::Pattern1080, false, 0)?;
            let mut stream = Vec::new();
            for i in 0..65 {
                if i == 33 {
                    assert!(enc.reopen(20)?);
                }
                let request = i == 0 || i == 33;
                let (frame, _) = enc
                    .next(request, if i < 20 { 25 } else { 20 })?
                    .context("missing GPU pattern")?;
                let header = flags(frame, hevc)?;
                if request {
                    assert_eq!(header & 1, 1);
                }
                stream.extend_from_slice(frame);
            }
            verify_stream(&stream, hevc, 65)?;
        }
        Ok(())
    }

    pub(super) fn verify_stream(stream: &[u8], hevc: bool, expected: usize) -> Result<()> {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let mut probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-f",
                if hevc { "hevc" } else { "h264" },
                "-show_entries",
                "frame=pict_type",
                "-of",
                "csv=p=0",
                "pipe:0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        probe.stdin.take().unwrap().write_all(stream)?;
        let out = probe.wait_with_output()?;
        ensure!(
            out.status.success() && out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let types = String::from_utf8(out.stdout)?;
        let frames: Vec<_> = types.lines().filter(|s| !s.is_empty()).collect();
        assert_eq!(frames.len(), expected);
        assert!(frames.iter().all(|s| s.starts_with(['I', 'P'])));
        Ok(())
    }
}

#[derive(Default)]
struct Pressure {
    drops: std::collections::VecDeque<Duration>,
    last_change: Duration,
    last_drop: Duration,
}
impl Pressure {
    // Ignore isolated drops. Reduce only on repeated pressure in the last second.
    fn update(&mut self, rate: u32, dropped: bool, now: Duration) -> u32 {
        while self
            .drops
            .front()
            .is_some_and(|&t| now - t > Duration::from_secs(1))
        {
            self.drops.pop_front();
        }
        if dropped {
            self.last_drop = now;
            self.drops.push_back(now);
            if self.drops.len() >= 3 && now - self.last_change >= Duration::from_millis(500) {
                self.drops.clear();
                self.last_change = now;
                return (rate * 9 / 10).max(10);
            }
        } else if rate < 25 && now - self.last_drop.max(self.last_change) >= Duration::from_secs(3)
        {
            self.last_change = now;
            return rate + 1;
        }
        rate
    }
}

#[test]
fn isolated_drops_do_not_lower_rate() {
    let mut p = Pressure::default();
    for ms in [100, 1500, 1600] {
        assert_eq!(p.update(25, true, Duration::from_millis(ms)), 25);
    }
    assert_eq!(p.update(25, true, Duration::from_millis(1700)), 22);
    assert_eq!(p.update(22, false, Duration::from_millis(4600)), 22);
    assert_eq!(p.update(22, false, Duration::from_millis(4700)), 23);
}
#[test]
#[ignore = "requires AMD hardware and AMF"]
fn adaptive_refresh_honors_recovery_and_extends_clean_runs() -> Result<()> {
    let mut encoder = Encoder::open(60, false, Source::Pattern1080, true, 0)?;
    let mut keys = Vec::new();
    for i in 0..630 {
        let (bytes, _) = encoder
            .next(i == 0 || i == 201, 25)?
            .context("missing test frame")?;
        if flags(bytes, false)? & 1 != 0 {
            keys.push(i);
        }
    }
    assert_eq!(keys, [0, 60, 180, 201, 261, 381, 621]);
    Ok(())
}

#[test]
#[ignore = "requires AMD hardware, AMF and ffprobe on PATH"]
fn detailed_idr() -> Result<()> {
    // Report sizes rather than asserting a strict ceiling across driver versions.
    for cap in [0, VIEWER_AU_BYTES] {
        let mut encoder = Encoder::open(60, false, Source::Detail1440, true, cap)?;
        let mut stream = Vec::new();
        let mut sizes = Vec::new();
        for i in 0..121 {
            let (data, _) = encoder
                .next(i % 30 == 0, 25)?
                .context("missing test frame")?;
            if i % 30 == 0 {
                assert_eq!(flags(data, false)?, 1);
                sizes.push(data.len());
            }
            stream.extend_from_slice(data);
        }
        println!("Requested AU bytes {cap} | IDR sizes {sizes:?}");
        tests::verify_stream(&stream, false, 121)?;
    }
    Ok(())
}
