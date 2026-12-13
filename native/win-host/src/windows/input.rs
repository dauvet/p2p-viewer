use super::{Arc, HwStats, Session};
use anyhow::{ensure, Result};
use core_net::desktop::Action;
use protocol::InputEvent;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

#[derive(Clone, Copy, PartialEq)]
enum Press {
    Key(u16),
    Button(u8),
}
const BACKOFF: Duration = Duration::from_millis(250);

#[derive(Debug)]
struct Declined(&'static str, u32);
impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SendInput declined {} (Win32 {})", self.0, self.1)
    }
}
impl std::error::Error for Declined {}

fn send(input: INPUT) -> Result<()> {
    // Never issue an event to a different desktop between supervisor checks.
    super::agent::current_desktop()?;
    unsafe {
        windows_sys::Win32::Foundation::SetLastError(0);
        if SendInput(1, &input, size_of::<INPUT>() as i32) != 1 {
            let code = windows_sys::Win32::Foundation::GetLastError();
            let kind = if input.r#type == INPUT_MOUSE {
                "mouse"
            } else {
                "keyboard"
            };
            return Err(Declined(kind, code).into());
        }
    }
    Ok(())
}
fn mouse(flags: u32, x: i32, y: i32, data: u32) -> Result<()> {
    send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    })
}
fn press(p: Press, down: bool) -> Result<()> {
    match p {
        Press::Key(scan) => {
            let flags = KEYEVENTF_SCANCODE
                | if scan > 255 { KEYEVENTF_EXTENDEDKEY } else { 0 }
                | if down { 0 } else { KEYEVENTF_KEYUP };
            send(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wScan: scan & 255,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            })
        }
        Press::Button(b) => {
            let (on, off) = match b {
                1 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                2 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                3 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                _ => anyhow::bail!("unsupported button"),
            };
            mouse(if down { on } else { off }, 0, 0, 0)
        }
    }
}
fn axis(value: u16, start: i32, end: i32, origin: i32, span: i32) -> Result<i32> {
    ensure!(
        span > 0 && end > start && start >= origin && end <= origin + span,
        "invalid desktop geometry"
    );
    let pixel =
        i64::from(start - origin) + (i64::from(value) * i64::from(end - start - 1) + 32767) / 65535;
    Ok(((pixel * 65536 + 32768) / i64::from(span)) as i32)
}
#[derive(Default)]
struct Events {
    received: u64,
    accepted: u64,
    denied: u64,
}
impl std::fmt::Display for Events {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}/{}/{}/{}",
            self.received,
            self.accepted,
            self.denied,
            self.received - self.accepted - self.denied
        )
    }
}

#[derive(Default)]
struct Stats {
    mode: &'static str,
    leases: u64,
    releases: u64,
    events: [Events; 4],
    error: Option<u32>,
    failures: [Option<u32>; 4],
    positioning: u64,
    positioning_skips: u64,
    cleanup_failures: u64,
}

const MOVE: usize = 0;
const BUTTON: usize = 1;
const KEY: usize = 2;
const WHEEL: usize = 3;
const LABELS: [&str; 4] = ["motion", "buttons", "keyboard", "wheel"];

impl Press {
    fn channel(self) -> usize {
        match self {
            Self::Key(_) => KEY,
            Self::Button(_) => BUTTON,
        }
    }
}

type Mouse = fn(u32, i32, i32, u32) -> Result<()>;

struct Desktop {
    inject: fn(Press, bool) -> Result<()>,
    held: Vec<Press>,
    screen: HwStats,
    paused: bool,
    lease_expired: bool,
    mouse: Mouse,
    metric: fn(i32) -> i32,
    blocked_until: [Option<Instant>; 4],
    pending: Vec<Press>,
    status: Option<tokio::sync::watch::Sender<u8>>,
    stats: Stats,
}
impl Desktop {
    fn position(&self, x: u16, y: u16) -> Result<()> {
        let s = &self.screen;
        let metric = self.metric;
        let x = axis(
            x,
            s.left,
            s.right,
            metric(SM_XVIRTUALSCREEN),
            metric(SM_CXVIRTUALSCREEN),
        )?;
        let y = axis(
            y,
            s.top,
            s.bottom,
            metric(SM_YVIRTUALSCREEN),
            metric(SM_CYVIRTUALSCREEN),
        )?;
        (self.mouse)(
            MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
            x,
            y,
            0,
        )
    }
    fn mask(&self) -> u8 {
        let mut mask = (u8::from(self.paused) << 4) | (u8::from(!self.pending.is_empty()) << 5);
        for (i, until) in self.blocked_until.iter().enumerate() {
            if until.is_some() {
                mask |= 1 << i;
            }
        }
        mask
    }
    fn publish(&self) {
        if let Some(tx) = &self.status {
            let mask = self.mask();
            tx.send_if_modified(|current| {
                let changed = *current != mask;
                *current = mask;
                changed
            });
        }
    }
    fn cooling(&self, channel: usize) -> bool {
        self.blocked_until[channel].is_some_and(|t| Instant::now() < t)
    }
    // Only SendInput refusals are recoverable. Protocol and geometry errors propagate.
    fn attempt(&mut self, channel: usize, result: Result<()>) -> Result<bool> {
        match result {
            Ok(()) => {
                if self.blocked_until[channel].take().is_some() {
                    eprintln!("Windows accepted {} again", LABELS[channel]);
                    self.publish();
                }
                Ok(true)
            }
            Err(e) => {
                let Some(Declined(_, code)) = e.downcast_ref::<Declined>() else {
                    return Err(e);
                };
                self.stats.error = Some(*code);
                self.stats.failures[channel] = Some(*code);
                if self.blocked_until[channel].is_none() {
                    eprintln!(
                        "Windows declined {} (Win32 {code}). Video continues.",
                        LABELS[channel]
                    );
                }
                self.blocked_until[channel] = Some(Instant::now() + BACKOFF);
                self.publish();
                Ok(false)
            }
        }
    }
    // A held release always gets a chance, even during backoff. Never retry a down event.
    fn transition(&mut self, p: Press, down: bool) -> Result<bool> {
        let result = (self.inject)(p, down);
        let ok = self.attempt(p.channel(), result)?;
        if down {
            if ok && !self.held.contains(&p) {
                self.held.push(p);
            }
        } else {
            if ok {
                self.held.retain(|v| *v != p);
                self.pending.retain(|v| *v != p);
            } else if !self.pending.contains(&p) {
                self.pending.push(p);
            }
            self.publish();
        }
        Ok(ok)
    }
    fn cleanup(&mut self, presses: Vec<Press>) -> Result<()> {
        let mut result = Ok(());
        for p in presses {
            match self.transition(p, false) {
                Ok(true) => {}
                Ok(false) => self.stats.cleanup_failures += 1,
                Err(e) => result = Err(e),
            }
        }
        result
    }
    fn release_held(&mut self) -> Result<()> {
        self.cleanup(self.held.clone())
    }
    fn retry_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let due = self
            .pending
            .iter()
            .copied()
            .filter(|p| !self.cooling(p.channel()))
            .collect();
        self.cleanup(due)
    }
    fn apply(&mut self, a: Action) -> Result<()> {
        let (channel, press) = match a {
            Action::Release => {
                self.stats.mode = "off";
                self.stats.releases += 1;
                return self.release_held();
            }
            Action::Move(..) | Action::Delta(..) => (MOVE, None),
            Action::Button(b, d, ..)
            | Action::Event(InputEvent::MouseButton { button: b, down: d }) => {
                (BUTTON, Some((Press::Button(b), d)))
            }
            Action::Event(InputEvent::Key { scan_code, down }) => {
                (KEY, Some((Press::Key(scan_code), down)))
            }
            Action::Event(InputEvent::MouseWheel { .. }) => (WHEEL, None),
            _ => anyhow::bail!("unexpected action"),
        };
        self.stats.events[channel].received += 1;
        if self.paused {
            return Ok(());
        }
        let releasing = matches!(press, Some((_, false)));
        if let Some((p, false)) = press {
            if !self.held.contains(&p) {
                return Ok(());
            }
        }
        if !releasing && (self.cooling(channel) || !self.pending.is_empty()) {
            return Ok(());
        }

        // Never click at a stale location. For a drag ending during a motion
        // refusal still release the previously accepted button at its current location.
        if let Action::Button(_, _, x, y) = a {
            if self.cooling(MOVE) {
                self.stats.positioning_skips += 1;
                if !releasing {
                    return Ok(());
                }
            } else {
                let result = self.position(x, y);
                if !self.attempt(MOVE, result)? {
                    self.stats.positioning += 1;
                    if !releasing {
                        return Ok(());
                    }
                }
            }
        }
        let ok = if let Some((p, down)) = press {
            self.transition(p, down)?
        } else {
            let result = match a {
                Action::Move(x, y) => self.position(x, y),
                Action::Delta(dx, dy) => (self.mouse)(MOUSEEVENTF_MOVE, dx.into(), dy.into(), 0),
                Action::Event(InputEvent::MouseWheel { delta }) => {
                    (self.mouse)(MOUSEEVENTF_WHEEL, 0, 0, delta as u32)
                }
                _ => unreachable!(),
            };
            self.attempt(channel, result)?
        };
        if ok {
            self.stats.events[channel].accepted += 1;
        } else {
            self.stats.events[channel].denied += 1;
        }
        Ok(())
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.release_held();
    }
}

#[derive(Clone)]
pub(super) struct Gate(Arc<Mutex<Desktop>>);

impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, Desktop> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn report(&self, elapsed: Duration) -> String {
        let mut d = self.lock();
        let mode = if d.stats.mode.is_empty() {
            "off"
        } else {
            d.stats.mode
        };
        let stats = std::mem::replace(
            &mut d.stats,
            Stats {
                mode,
                ..Default::default()
            },
        );
        let (held, paused, mask, pending) = (d.held.len(), d.paused, d.mask(), d.pending.len());
        let blocked = mask & 15 != 0;
        let cooling = (0..4)
            .filter(|&i| d.cooling(i))
            .fold(0u8, |m, i| m | (1 << i));
        drop(d);
        let [motion, buttons, keys, wheel] = stats.events;
        format!("INPUT +{:.1}s mode={mode} leases={} releases={} paused={paused} blocked={blocked} held={held} move={motion} button={buttons} key={keys} wheel={wheel} win32={:?} refused=0x{:x} cooling=0x{cooling:x} pending={pending} positionDenied={} positionSkipped={} cleanupDenied={} errors={:?}", elapsed.as_secs_f64(), stats.leases, stats.releases, stats.error,mask & 15,stats.positioning,stats.positioning_skips,stats.cleanup_failures,stats.failures)
    }
    pub(super) fn can_pair_again(&self) -> bool {
        let d = self.lock();
        d.lease_expired && d.paused && d.held.is_empty() && d.pending.is_empty()
    }
    pub(super) fn pause(&self) -> Result<()> {
        let mut desktop = self.lock();
        desktop.paused = true;
        desktop.publish();
        desktop.release_held()
    }
    pub(super) fn resume(&self, screen: HwStats) {
        let mut desktop = self.lock();
        desktop.screen = screen;
        desktop.paused = false;
        desktop.publish();
    }
}

struct InputLog {
    file: std::fs::File,
    start: Instant,
    gate: Gate,
}

impl InputLog {
    fn open(gate: &Gate) -> Result<Self> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        let path = core_net::state_dir()?.join(format!("input-{stamp}.log"));
        let file = std::fs::File::create_new(&path)?;
        eprintln!("Input log {}", path.display());
        let mut log = Self {
            file,
            start: Instant::now(),
            gate: gate.clone(),
        };
        log.line("INPUT per interval received/accepted/denied/skipped | accepted means SendInput succeeded, not game delivery");
        Ok(log)
    }

    fn line(&mut self, line: &str) {
        use std::io::Write;
        eprintln!("{line}");
        if let Err(e) = writeln!(self.file, "{line}") {
            eprintln!("Input log write failed: {e}");
        }
    }

    fn sample(&mut self) {
        self.line(&self.gate.report(self.start.elapsed()));
    }
}
impl Drop for InputLog {
    fn drop(&mut self) {
        self.sample();
    }
}

pub(super) fn start(s: Arc<Session>, screen: HwStats) -> Gate {
    let (tx, rx) = tokio::sync::watch::channel(0u8);
    let gate = Gate(Arc::new(Mutex::new(Desktop {
        inject: press,
        held: vec![],
        screen,
        paused: false,
        lease_expired: false,
        mouse,
        metric: |id| unsafe { GetSystemMetrics(id) },
        blocked_until: [None; 4],
        pending: vec![],
        status: Some(tx),
        stats: Default::default(),
    })));
    let input = gate.clone();
    tokio::spawn(async move {
        let mut log = if std::env::var_os("P2P_VIEWER_INPUT_LOG").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            InputLog::open(&input)
                .map_err(|e| eprintln!("Input log unavailable: {e}"))
                .ok()
        } else {
            None
        };
        // Retry only releases of previously accepted presses, even if the
        // viewer loses focus and sends no further actions.
        let cleanup = async {
            loop {
                tokio::time::sleep(BACKOFF).await;
                let mut desktop = input.lock();
                if let Err(e) = desktop.retry_pending() {
                    break e;
                }
            }
        };
        let reason = tokio::select! {
            _ = async {
                if let Some(log) = &mut log {
                    loop {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        log.sample();
                    }
                }
                std::future::pending::<()>().await
            } => unreachable!(),
            e = cleanup => { eprintln!("Control cleanup stopped: {e}"); "cleanup error" },
            result=s.desktop_host_with_status(rx,|a|input.lock().apply(a), |relative| {
                let mut d = input.lock();
                d.stats.mode = if relative { "relative" } else { "absolute" };
                d.stats.leases += 1;
            })=>{
                match result {
                    Err(e) if !s.disconnected() => {
                        eprintln!("Control stopped: {e}");
                        if e.to_string() == "control lease expired" { "lease expired" } else { "control error" }
                    }
                    _ => "disconnected",
                }
            }
            _=tokio::signal::ctrl_c()=> "Ctrl+C",
        };
        if let Some(log) = &mut log {
            log.line(&format!("INPUT stop={reason}"));
        }
        drop(log);
        if input.pause().is_ok() && reason == "lease expired" {
            input.lock().lease_expired = true;
        }
        s.close();
    });
    gate
}
#[test]
fn disconnect_releases_repeated_key_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RELEASES: AtomicUsize = AtomicUsize::new(0);
    let mut desktop = fake_desktop();
    desktop.inject = |key, down| {
        assert!(key == Press::Key(42));
        if !down {
            RELEASES.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    };
    for _ in 0..2 {
        desktop
            .apply(Action::Event(InputEvent::Key {
                scan_code: 42,
                down: true,
            }))
            .unwrap();
    }
    drop(desktop);
    assert_eq!(RELEASES.load(Ordering::Relaxed), 1);
}

#[test]
fn capture_loss_releases_and_suppresses_input_until_remapped() {
    let mut desktop = fake_desktop();
    desktop.held = vec![Press::Button(1)];
    desktop.inject = |p, down| {
        assert!(p == Press::Button(1) && !down);
        Ok(())
    };
    let gate = Gate(Arc::new(Mutex::new(desktop)));
    gate.pause().unwrap();
    assert!(gate.lock().held.is_empty());
    gate.lock()
        .apply(Action::Event(InputEvent::Key {
            scan_code: 42,
            down: true,
        }))
        .unwrap();
    assert!(gate.lock().held.is_empty());
    gate.resume(HwStats {
        right: 1920,
        bottom: 1080,
        ..Default::default()
    });
    let desktop = gate.lock();
    assert!(!desktop.paused);
    assert_eq!(desktop.screen.right, 1920);
    drop(desktop);
    let report = gate.report(Duration::from_secs(5));
    assert!(report.contains("key=1/0/0/1"));
    assert!(gate.report(Duration::from_secs(10)).contains("key=0/0/0/0"));
}

#[test]
fn denied_input_is_discarded_and_fresh_input_recovers() {
    let mut desktop = fake_desktop();
    desktop.inject = |_, _| Err(Declined("keyboard", 0).into());
    let key = |scan_code, down| Action::Event(InputEvent::Key { scan_code, down });
    desktop.apply(key(30, true)).unwrap();
    assert!(desktop.blocked_until[KEY].is_some());
    assert!(desktop.held.is_empty());
    desktop.inject = |_, _| panic!("backoff should drop this event");
    desktop.blocked_until[KEY] = Some(Instant::now() + Duration::from_secs(30));
    desktop.apply(key(31, true)).unwrap();
    desktop.blocked_until[KEY] = Some(Instant::now());
    desktop.apply(key(30, false)).unwrap();
    assert!(desktop.blocked_until[KEY].is_some());
    desktop.inject = |p, _| {
        assert!(p == Press::Key(32));
        Ok(())
    };
    desktop.apply(key(32, true)).unwrap();
    assert!(desktop.blocked_until[KEY].is_none());
    assert!(desktop.held == [Press::Key(32)]);
    assert_eq!(desktop.stats.events[2].to_string(), "4/1/1/2");
    assert_eq!(desktop.stats.error, Some(0));
    desktop.apply(Action::Release).unwrap();
    assert!(desktop.held.is_empty());
    assert!(desktop.apply(Action::Heartbeat).is_err());
}

#[test]
fn denied_release_survives_capture_pause_and_blocks_new_presses() {
    let mut desktop = fake_desktop();
    desktop.held = vec![Press::Button(1), Press::Key(42)];
    desktop.inject = |p, down| {
        assert!(!down);
        if p == Press::Button(1) {
            return Err(Declined("mouse", 5).into());
        }
        Ok(())
    };
    let gate = Gate(Arc::new(Mutex::new(desktop)));
    gate.pause().unwrap();
    gate.resume(HwStats::default());
    let mut desktop = gate.lock();
    assert!(desktop.held == [Press::Button(1)]);
    assert!(desktop.pending == [Press::Button(1)]);
    desktop
        .apply(Action::Event(InputEvent::Key {
            scan_code: 30,
            down: true,
        }))
        .unwrap();
    assert!(desktop.held == [Press::Button(1)]);
    desktop.inject = |p, down| {
        assert!(!down && p == Press::Button(1));
        Ok(())
    };
    desktop.release_held().unwrap();
    assert!(desktop.held.is_empty());
}

#[test]
fn log_flushes_partial_interval_without_key_values() {
    let path = std::env::temp_dir().join(format!("p2p-input-test-{}.log", std::process::id()));
    let mut desktop = fake_desktop();
    desktop.inject = |_, _| Ok(());
    let gate = Gate(Arc::new(Mutex::new(desktop)));
    let mut log = InputLog {
        file: std::fs::File::create_new(&path).unwrap(),
        gate: gate.clone(),
        start: Instant::now(),
    };
    log.sample();
    gate.lock()
        .apply(Action::Event(InputEvent::Key {
            scan_code: 12345,
            down: true,
        }))
        .unwrap();
    drop(log);
    let data = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(data.lines().count(), 2);
    assert!(data.contains("key=1/1/0/0"));
    assert!(!data.contains("12345"));
}

#[cfg(test)]
fn fake_desktop() -> Desktop {
    Desktop {
        screen: HwStats {
            right: 1920,
            bottom: 1080,
            ..Default::default()
        },
        held: vec![],
        pending: vec![],
        paused: false,
        lease_expired: false,
        stats: Default::default(),
        blocked_until: [None; 4],
        status: None,
        inject: |_, _| Ok(()),
        mouse: |_, _, _, _| Ok(()),
        metric: |id| match id {
            SM_CXVIRTUALSCREEN => 1920,
            SM_CYVIRTUALSCREEN => 1080,
            _ => 0,
        },
    }
}

#[test]
fn movement_refusal_does_not_release_modifiers_or_suppress_other_channels() {
    let mut d = fake_desktop();
    let (tx, rx) = tokio::sync::watch::channel(0);
    d.status = Some(tx);
    d.mouse = |flags, _, _, _| {
        if flags == MOUSEEVENTF_WHEEL {
            Ok(())
        } else {
            Err(Declined("mouse", 87).into())
        }
    };
    let key = |down| {
        Action::Event(InputEvent::Key {
            scan_code: 42,
            down,
        })
    };
    d.apply(key(true)).unwrap();
    d.apply(Action::Delta(1, -1)).unwrap();
    assert_eq!(*rx.borrow(), 1);
    d.blocked_until[MOVE] = Some(Instant::now() + Duration::from_secs(20));
    d.apply(Action::Move(0, 0)).unwrap();
    d.retry_pending().unwrap();
    assert!(d.held == [Press::Key(42)]);
    d.apply(Action::Event(InputEvent::MouseWheel { delta: 120 }))
        .unwrap();
    for down in [true, false] {
        d.apply(Action::Event(InputEvent::MouseButton { button: 1, down }))
            .unwrap();
    }
    d.apply(key(false)).unwrap();
    assert!(d.held.is_empty());
    assert_eq!(d.stats.events[MOVE].to_string(), "2/0/1/1");
    assert_eq!(d.stats.events[KEY].accepted, 2);
    assert_eq!(d.stats.events[WHEEL].accepted, 1);
    assert_eq!(d.stats.events[BUTTON].accepted, 2);
    assert_eq!(*rx.borrow(), 1);
    d.blocked_until[MOVE] = Some(Instant::now());
    d.mouse = |_, _, _, _| Ok(());
    d.apply(Action::Delta(1, 0)).unwrap();
    assert_eq!(*rx.borrow(), 0);
}

#[test]
fn absolute_click_requires_position_but_drag_release_does_not() {
    let mut d = fake_desktop();
    d.mouse = |_, _, _, _| Err(Declined("mouse", 87).into());
    d.inject = |_, _| panic!("must not click at an old position");
    d.apply(Action::Button(1, true, 10, 20)).unwrap();
    assert_eq!(d.stats.positioning, 1);
    assert_eq!(d.stats.failures, [Some(87), None, None, None]);
    assert_eq!(d.stats.events[BUTTON].to_string(), "1/0/0/1");
    d.blocked_until[MOVE] = Some(Instant::now() + Duration::from_secs(20));
    d.apply(Action::Button(1, true, 11, 20)).unwrap();
    assert_eq!(d.stats.positioning_skips, 1);
    d.held.push(Press::Button(1));
    d.inject = |p, down| {
        assert!(p == Press::Button(1) && !down);
        Ok(())
    };
    d.apply(Action::Button(1, false, 12, 20)).unwrap();
    assert!(d.held.is_empty());
    assert_eq!(d.mask(), 1);
}

#[test]
fn retry_only_failed_release_and_keep_other_held_keys() {
    let mut d = fake_desktop();
    d.held = vec![Press::Button(1), Press::Key(42)];
    d.inject = |p, down| {
        assert!(p == Press::Button(1) && !down);
        Err(Declined("mouse", 5).into())
    };
    d.apply(Action::Event(InputEvent::MouseButton {
        button: 1,
        down: false,
    }))
    .unwrap();
    assert_eq!(d.mask(), 34);
    d.blocked_until[BUTTON] = Some(Instant::now());
    d.inject = |p, down| {
        assert!(p == Press::Button(1) && !down);
        Ok(())
    };
    d.retry_pending().unwrap();
    assert!(d.held == [Press::Key(42)]);
    assert_eq!(d.mask(), 0);
    d.inject = |_, _| Ok(());
}

#[test]
fn virtual_screen_with_negative_origin() {
    assert_eq!(axis(0, -1920, 0, -1920, 4480).unwrap(), 7);
    assert_eq!(axis(65535, 0, 2560, -1920, 4480).unwrap(), 65528);
    assert!(axis(0, 0, 2560, 0, 1920).is_err());
}

#[test]
fn pairing_requires_expiry_and_complete_cleanup() {
    let gate = Gate(Arc::new(Mutex::new(fake_desktop())));
    gate.pause().unwrap();
    assert!(!gate.can_pair_again());
    gate.lock().lease_expired = true;
    assert!(gate.can_pair_again());
    gate.lock().pending.push(Press::Key(42));
    assert!(!gate.can_pair_again());
    gate.lock().pending.clear();
    gate.lock().held.push(Press::Key(42));
    assert!(!gate.can_pair_again());
    gate.lock().held.clear();
}
