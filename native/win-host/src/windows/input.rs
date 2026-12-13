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
struct Desktop {
    inject: fn(Press, bool) -> Result<()>,
    held: Vec<Press>,
    screen: HwStats,
    paused: bool,
    blocked_until: Option<Instant>,
}
impl Desktop {
    fn position(&self, x: u16, y: u16) -> Result<()> {
        let s = &self.screen;
        let metric = |id| unsafe { GetSystemMetrics(id) };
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
        mouse(
            MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
            x,
            y,
            0,
        )
    }
    fn release(&mut self) -> Result<()> {
        let mut result = Ok(());
        self.held.retain(|p| match (self.inject)(*p, false) {
            Ok(()) => false,
            Err(e) => {
                if result.is_ok() || !e.is::<Declined>() {
                    result = Err(e);
                }
                true
            }
        });
        result
    }
    fn handle(&mut self, result: Result<()>) -> Result<()> {
        match result {
            Err(e) if e.is::<Declined>() => {
                if self.blocked_until.is_none() {
                    eprintln!(
                        "{e} | video continues. Dropping input until Windows accepts new events."
                    );
                }
                self.blocked_until = Some(Instant::now() + BACKOFF);
                Ok(())
            }
            other => other,
        }
    }
    fn release_held(&mut self) -> Result<()> {
        let result = self.release();
        self.handle(result)
    }
    fn apply(&mut self, a: Action) -> Result<()> {
        if a == Action::Release {
            return self.release_held();
        }
        if self.paused || self.blocked_until.is_some_and(|t| Instant::now() < t) {
            return Ok(());
        }
        // Never replay denied actions or start a new press before cleanup.
        if self.blocked_until.is_some() {
            self.release_held()?;
            if !self.held.is_empty() {
                return Ok(());
            }
            if matches!(
                a,
                Action::Event(
                    InputEvent::Key { down: false, .. }
                        | InputEvent::MouseButton { down: false, .. }
                ) | Action::Button(_, false, ..)
            ) {
                return Ok(());
            }
        }
        let result = self.inject_action(a);
        if result.is_ok() && self.blocked_until.take().is_some() {
            eprintln!("Windows accepted input again | control resumed");
        }
        self.handle(result)
    }
    fn inject_action(&mut self, a: Action) -> Result<()> {
        let (p, down) = match a {
            Action::Move(x, y) => return self.position(x, y),
            Action::Delta(dx, dy) => return mouse(MOUSEEVENTF_MOVE, dx.into(), dy.into(), 0),
            Action::Event(InputEvent::MouseButton { button, down }) => {
                (Press::Button(button), down)
            }
            Action::Button(b, d, x, y) => {
                self.position(x, y)?;
                (Press::Button(b), d)
            }
            Action::Event(InputEvent::Key { scan_code, down }) => (Press::Key(scan_code), down),
            Action::Event(InputEvent::MouseWheel { delta }) => {
                return mouse(MOUSEEVENTF_WHEEL, 0, 0, delta as u32)
            }
            _ => anyhow::bail!("unexpected action"),
        };
        let held = self.held.contains(&p);
        if down || held {
            (self.inject)(p, down)?;
        }
        if down && !held {
            self.held.push(p);
        }
        if !down {
            self.held.retain(|v| *v != p);
        }
        Ok(())
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

#[derive(Clone)]
pub(super) struct Gate(Arc<Mutex<Desktop>>);

impl Gate {
    fn lock(&self) -> std::sync::MutexGuard<'_, Desktop> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(super) fn pause(&self) -> Result<()> {
        let mut desktop = self.lock();
        desktop.paused = true;
        desktop.release_held()
    }
    pub(super) fn resume(&self, screen: HwStats) {
        let mut desktop = self.lock();
        desktop.screen = screen;
        desktop.paused = false;
    }
}

pub(super) fn start(s: Arc<Session>, screen: HwStats) -> Gate {
    let gate = Gate(Arc::new(Mutex::new(Desktop {
        inject: press,
        held: vec![],
        screen,
        paused: false,
        blocked_until: None,
    })));
    let input = gate.clone();
    tokio::spawn(async move {
        // Retry only releases of previously accepted presses, even if the
        // viewer loses focus and sends no further actions.
        let cleanup = async {
            loop {
                tokio::time::sleep(BACKOFF).await;
                let mut desktop = input.lock();
                if desktop.blocked_until.is_some() && !desktop.held.is_empty() {
                    if let Err(e) = desktop.release_held() {
                        break e;
                    }
                }
            }
        };
        tokio::select! {
            e = cleanup => eprintln!("Control cleanup stopped: {e}"),
            result=s.desktop_host(|a|input.lock().apply(a))=>{
                if let Err(e)=result {if !s.disconnected(){eprintln!("Control stopped: {e}");}}
            }
            _=tokio::signal::ctrl_c()=>{}
        }
        let _ = input.pause();
        s.close();
    });
    gate
}
#[test]
fn disconnect_releases_repeated_key_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RELEASES: AtomicUsize = AtomicUsize::new(0);
    let mut desktop = Desktop {
        paused: false,
        blocked_until: None,
        screen: HwStats::default(),
        held: vec![],
        inject: |key, down| {
            assert!(key == Press::Key(42));
            if !down {
                RELEASES.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        },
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
    let gate = Gate(Arc::new(Mutex::new(Desktop {
        paused: false,
        blocked_until: None,
        screen: HwStats::default(),
        held: vec![Press::Button(1)],
        inject: |p, down| {
            assert!(p == Press::Button(1) && !down);
            Ok(())
        },
    })));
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
}

#[test]
fn denied_input_is_discarded_and_fresh_input_recovers() {
    let mut desktop = Desktop {
        paused: false,
        blocked_until: None,
        screen: HwStats::default(),
        held: vec![],
        inject: |_, _| Err(Declined("keyboard", 0).into()),
    };
    let key = |scan_code, down| Action::Event(InputEvent::Key { scan_code, down });
    desktop.apply(key(30, true)).unwrap();
    assert!(desktop.blocked_until.is_some());
    assert!(desktop.held.is_empty());
    desktop.inject = |_, _| panic!("backoff should drop this event");
    desktop.blocked_until = Some(Instant::now() + Duration::from_secs(30));
    desktop.apply(key(31, true)).unwrap();
    desktop.blocked_until = Some(Instant::now());
    desktop.apply(key(30, false)).unwrap();
    assert!(desktop.blocked_until.is_some());
    desktop.inject = |p, _| {
        assert!(p == Press::Key(32));
        Ok(())
    };
    desktop.apply(key(32, true)).unwrap();
    assert!(desktop.blocked_until.is_none());
    assert!(desktop.held == [Press::Key(32)]);
    desktop.apply(Action::Release).unwrap();
    assert!(desktop.held.is_empty());
    assert!(desktop.apply(Action::Heartbeat).is_err());
}

#[test]
fn denied_release_survives_capture_pause_and_blocks_new_presses() {
    let gate = Gate(Arc::new(Mutex::new(Desktop {
        paused: false,
        blocked_until: None,
        screen: HwStats::default(),
        held: vec![Press::Button(1), Press::Key(42)],
        inject: |p, down| {
            assert!(!down);
            if p == Press::Button(1) {
                return Err(Declined("mouse", 5).into());
            }
            Ok(())
        },
    })));
    gate.pause().unwrap();
    gate.resume(HwStats::default());
    let mut desktop = gate.lock();
    assert!(desktop.held == [Press::Button(1)]);
    desktop.blocked_until = Some(Instant::now());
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
fn virtual_screen_with_negative_origin() {
    assert_eq!(axis(0, -1920, 0, -1920, 4480).unwrap(), 7);
    assert_eq!(axis(65535, 0, 2560, -1920, 4480).unwrap(), 65528);
    assert!(axis(0, 0, 2560, 0, 1920).is_err());
}
