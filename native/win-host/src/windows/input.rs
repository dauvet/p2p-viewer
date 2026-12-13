use super::{Arc, HwStats, Session};
use anyhow::{ensure, Result};
use core_net::desktop::Action;
use protocol::InputEvent;
use std::sync::Mutex;
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

#[derive(Clone, Copy, PartialEq)]
enum Press {
    Key(u16),
    Button(u8),
}
fn send(input: INPUT) -> Result<()> {
    ensure!(
        unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } == 1,
        "Windows declined input"
    );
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
        self.held.retain(|p| (self.inject)(*p, false).is_err());
        ensure!(self.held.is_empty(), "could not release input");
        Ok(())
    }
    fn apply(&mut self, a: Action) -> Result<()> {
        if self.paused {
            return Ok(());
        }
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
            Action::Release => return self.release(),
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
        desktop.release()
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
    })));
    let input = gate.clone();
    tokio::spawn(async move {
        tokio::select! {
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
fn virtual_screen_with_negative_origin() {
    assert_eq!(axis(0, -1920, 0, -1920, 4480).unwrap(), 7);
    assert_eq!(axis(65535, 0, 2560, -1920, 4480).unwrap(), 65528);
    assert!(axis(0, 0, 2560, 0, 1920).is_err());
}
