//! Blocking C entry points. Call on a dedicated thread, outside a Tokio runtime.
use anyhow::{ensure, Context, Result};
use core_net::cursor::{Cursor, Shape};
use core_net::desktop::Action;
use core_net::{discovery::Discovery, video::Depacketizer};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, AtomicU8, Ordering},
    Arc, Mutex,
};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    net::SocketAddrV4,
    ptr,
    time::Duration,
};
use tokio::runtime::Builder;
use tokio::sync::watch;
use tokio::sync::Notify;

const INPUT_CAPACITY: usize = 128;

#[derive(Default)]
struct InputQueue {
    actions: Mutex<VecDeque<Action>>,
    wake: Notify,
}
impl InputQueue {
    // The single consumer never holds the lock during QUIC or an await.
    // Both move formats contain totals. Never merge across a reliable action.
    fn push(&self, action: Action) -> bool {
        let mut q = self.actions.lock().unwrap_or_else(|e| e.into_inner());
        // Focus loss must discard queued input, including a full queue.
        // The reliable Release clears any presses already delivered.
        if action == Action::Release {
            q.clear();
        }
        if matches!(action, Action::Move(..) | Action::Relative(..)) {
            if let Some(last) = q.back_mut() {
                if matches!(
                    (&*last, &action),
                    (Action::Move(..), Action::Move(..))
                        | (Action::Relative(..), Action::Relative(..))
                ) {
                    *last = action;
                    return true;
                }
            }
            // Reserve room for key/button releases and lease records.
            if q.len() >= INPUT_CAPACITY - 8 {
                return true;
            }
        }
        if q.len() >= INPUT_CAPACITY {
            return false;
        }
        let wake = q.is_empty();
        q.push_back(action);
        drop(q);
        if wake {
            self.wake.notify_one();
        }
        true
    }

    async fn pop(&self) -> Action {
        loop {
            if let Some(a) = self
                .actions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
            {
                return a;
            }
            self.wake.notified().await;
        }
    }
}

pub struct PvInput {
    ready: Arc<AtomicBool>,
    controlling: watch::Sender<bool>,
    cursor: watch::Sender<(bool, Cursor)>,
    cursor_ready: Arc<AtomicBool>,
    input_status: Arc<AtomicU8>,
    refresh: Arc<tokio::sync::Notify>,
    relative: Arc<AtomicBool>,
    queue: Arc<InputQueue>,
    started: AtomicBool,
}

#[no_mangle]
pub extern "C" fn pv_input_new() -> *mut PvInput {
    Box::into_raw(Box::new(PvInput {
        ready: Arc::default(),
        controlling: watch::channel(false).0,
        cursor: watch::channel((false, Cursor::default())).0,
        cursor_ready: Arc::default(),
        input_status: Arc::default(),
        refresh: Arc::default(),
        relative: Arc::default(),
        queue: Arc::default(),
        started: AtomicBool::new(false),
    }))
}

/// # Safety
/// Free once after pv_view_control and all event calls have returned.
#[no_mangle]
pub unsafe extern "C" fn pv_input_free(input: *mut PvInput) {
    if !input.is_null() {
        drop(Box::from_raw(input));
    }
}

/// # Safety
/// Pass a live handle from pv_input_new. RC04 is sent after host approval and encoder startup.
#[no_mangle]
pub unsafe extern "C" fn pv_control_ready(input: *const PvInput) -> bool {
    input
        .as_ref()
        .is_some_and(|p| p.ready.load(Ordering::Acquire))
}

/// # Safety
/// Pass a live handle from pv_input_new. Request a fresh keyframe without enabling input.
#[no_mangle]
pub unsafe extern "C" fn pv_refresh_video(input: *const PvInput) {
    if pv_control_ready(input) {
        (*input).refresh.notify_one();
    }
}

/// # Safety
/// Pass a live viewer handle or null. Returns the latest IE01 flags.
#[no_mangle]
pub unsafe extern "C" fn pv_input_status(input: *const PvInput) -> u8 {
    input
        .as_ref()
        .map_or(0, |p| p.input_status.load(Ordering::Acquire))
}

/// # Safety
/// Input is a live handle from pv_input_new. Does not wait for network transmission or space in the queue.
#[no_mangle]
pub unsafe extern "C" fn pv_input_send(
    input: *const PvInput,
    op: u8,
    value: i32,
    x: u16,
    y: u16,
) -> bool {
    let Some(port) = input.as_ref() else {
        return false;
    };
    if !port.ready.load(Ordering::Acquire) {
        return false;
    }
    let a = match op {
        0 => Action::Move(x, y),
        1 | 2 => Action::Event(protocol::InputEvent::Key {
            scan_code: value as u16,
            down: op == 1,
        }),
        3 | 4 => Action::Button(value as u8, op == 3, x, y),
        5 => Action::Event(protocol::InputEvent::MouseWheel {
            delta: value.clamp(-12000, 12000),
        }),
        6 => Action::Release,
        7 => Action::Heartbeat,
        8 if port.relative.load(Ordering::Acquire) => Action::RelativeLease(x, y),
        9 | 10 if port.relative.load(Ordering::Acquire) => {
            Action::RelativeButton(value as u8, op == 9, x, y)
        }
        11 if port.relative.load(Ordering::Acquire) => Action::Relative(x, y),
        _ => return false,
    };
    if !port.queue.push(a) {
        port.ready.store(false, Ordering::Release);
        return false;
    }
    if matches!(op, 6..=8) {
        port.controlling.send_if_modified(|active| {
            let changed = *active != (op != 6);
            *active = op != 6;
            changed
        });
        port.cursor.send_if_modified(|(locked, _)| {
            let changed = *locked != (op == 8);
            *locked = op == 8;
            changed
        });
    }
    true
}

impl PvInput {
    fn start(&self, s: Arc<core_net::Session>) -> Result<()> {
        ensure!(
            !self.started.swap(true, Ordering::AcqRel),
            "input already used"
        );
        let queue = self.queue.clone();
        let ready = self.ready.clone();
        let relative = self.relative.clone();
        let cursor = self.cursor.clone();
        let available = self.cursor_ready.clone();
        let status = self.input_status.clone();
        let refresh = self.refresh.clone();
        tokio::spawn(async move {
            if s.wait_for_control().await.is_err() {
                return;
            }
            ready.store(true, Ordering::Release);
            let peer = s.clone();
            tokio::spawn(async move {
                if peer.wait_for_relative().await.is_ok() {
                    relative.store(true, Ordering::Release);
                    let monitor = peer.clone();
                    tokio::spawn(async move {
                        let _ = monitor
                            .read_input_status(|mask| status.store(mask, Ordering::Release))
                            .await;
                        status.store(0, Ordering::Release);
                    });
                    let _ = peer
                        .receive_cursor(|c| {
                            cursor.send_if_modified(|(locked, latest)| {
                                *latest = c;
                                *locked
                            });
                            available.store(true, Ordering::Release);
                        })
                        .await;
                    available.store(false, Ordering::Release);
                    cursor.send_replace((false, Cursor::default()));
                }
            });
            for seq in 1..u32::MAX {
                let a = tokio::select! {
                    action = queue.pop() => action,
                    _ = refresh.notified() => {
                        if s.request_idr().await.is_err() { break; }
                        continue;
                    }
                };
                if !ready.load(Ordering::Acquire) || s.desktop_send(seq, a).await.is_err() {
                    break;
                }
            }
            ready.store(false, Ordering::Release);
            s.close();
        });
        Ok(())
    }
}

#[repr(C)]
pub struct PvCallbacks {
    pub context: *mut c_void,
    /// Write six ASCII digits only after checking the fingerprint. False cancels.
    pub challenge: extern "C" fn(*mut c_void, *const c_char, bool, *mut u8) -> bool,
    pub paired: extern "C" fn(*mut c_void),
    pub stopped: extern "C" fn(*mut c_void) -> bool,
    /// Takes ownership even on failure. Return false to request a fresh IDR.
    pub frame: extern "C" fn(*mut c_void, *const u8, usize, u32, u8) -> bool,
}

fn run(operation: impl FnOnce() -> Result<()>) -> *mut c_char {
    let text = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation)) {
        Ok(Ok(())) => return ptr::null_mut(),
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => "Internal viewer error".into(),
    }
    .replace('\0', " ");
    CString::new(text).expect("NUL removed").into_raw()
}

/// # Safety
/// Pass a null pointer or an error returned by pv_view or pv_browse exactly once.
#[no_mangle]
pub unsafe extern "C" fn pv_error_free(error: *mut c_char) {
    if !error.is_null() {
        drop(CString::from_raw(error));
    }
}

/// # Safety
/// Keep context and callback alive until return. Strings are borrowed only during
/// the callback. Free any returned error with pv_error_free.
#[no_mangle]
pub unsafe extern "C" fn pv_browse(
    context: *mut c_void,
    found: extern "C" fn(*mut c_void, *const c_char, *const c_char),
) -> *mut c_char {
    run(|| {
        let browser = Discovery::new()?;
        let rt = Builder::new_current_thread().enable_all().build()?;
        for (name, addr) in rt.block_on(browser.browse(Duration::from_secs(5)))? {
            let name = CString::new(name)?;
            let addr = CString::new(addr.to_string())?;
            found(context, name.as_ptr(), addr.as_ptr());
        }
        Ok(())
    })
}

/// Convert Annex B to four-byte length-prefixed NAL units, including start
/// codes split across datagrams. Never copy a decoded pixel buffer.
fn sample(bytes: impl Iterator<Item = u8>) -> Result<Box<[u8]>> {
    let mut out = Vec::with_capacity(bytes.size_hint().0);
    let mut zeros = 0usize;
    let mut prefix = None;
    let finish = |out: &mut Vec<u8>, start: usize| -> Result<()> {
        let len = u32::try_from(out.len() - start - 4)?;
        ensure!(len > 0, "empty NAL");
        out[start..start + 4].copy_from_slice(&len.to_be_bytes());
        Ok(())
    };
    for byte in bytes {
        if byte == 0 {
            zeros += 1;
            continue;
        }
        if byte == 1 && zeros >= 2 {
            if let Some(start) = prefix {
                finish(&mut out, start)?;
            }
            prefix = Some(out.len());
            out.extend_from_slice(&[0; 4]);
        } else {
            ensure!(prefix.is_some(), "invalid Annex B prefix");
            out.resize(out.len() + zeros, 0);
            out.push(byte);
        }
        zeros = 0;
    }
    finish(&mut out, prefix.context("missing NAL")?)?;
    Ok(out.into_boxed_slice())
}

/// # Safety
/// Pass exactly the original data pointer and length from frame once, after
/// the final reader (including CoreMedia) has released the sample.
#[no_mangle]
pub unsafe extern "C" fn pv_frame_free(data: *const u8, len: usize) {
    drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
        data.cast_mut(),
        len,
    )));
}

/// # Safety
/// Address is a NUL-terminated IPv4:port. Keep all callbacks and their context
/// valid until return. Callbacks run serially on the caller's thread. Challenge
/// pointers are borrowed for that call. Free any returned error with pv_error_free.
#[no_mangle]
pub unsafe extern "C" fn pv_view(address: *const c_char, cb: PvCallbacks) -> *mut c_char {
    pv_view_control(address, cb, ptr::null())
}

/// # Safety
/// Same requirements as pv_view. The optional single-session input handle
/// must stay alive until return.
#[no_mangle]
pub unsafe extern "C" fn pv_view_control(
    address: *const c_char,
    cb: PvCallbacks,
    input: *const PvInput,
) -> *mut c_char {
    view(address, cb, input, None)
}

/// # Safety
/// Pass a live viewer handle or null. Refresh the current frame after a resize.
#[no_mangle]
pub unsafe extern "C" fn pv_redraw(input: *const PvInput) {
    if let Some(p) = input.as_ref() {
        p.cursor.send_modify(|_| {});
    }
}

/// # Safety
/// Pass a live input handle. Only lock the local pointer after CU01 negotiation.
#[no_mangle]
pub unsafe extern "C" fn pv_cursor_ready(input: *const PvInput) -> bool {
    input
        .as_ref()
        .is_some_and(|p| p.cursor_ready.load(Ordering::Acquire))
}

#[repr(C)]
#[derive(Default)]
pub struct PvCursor {
    pub x: i32,
    pub y: i32,
    pub screen_width: u32,
    pub screen_height: u32,
    pub width: u32,
    pub height: u32,
    pub masked: bool,
    pub bgra: *const u8,
}

fn cursor_info(locked: bool, c: Cursor, previous: &mut Option<Arc<Shape>>) -> PvCursor {
    let mut info = PvCursor::default();
    if let Some(shape) = c.shape.filter(|_| locked) {
        info.x = c.x;
        info.y = c.y;
        [info.screen_width, info.screen_height] = c.screen;
        info.width = shape.width;
        info.height = shape.height;
        info.masked = shape.masked;
        if !previous
            .as_ref()
            .is_some_and(|old| Arc::ptr_eq(old, &shape))
        {
            info.bgra = shape.bgra.as_ptr();
        }
        *previous = Some(shape);
    } else {
        *previous = None;
    }
    info
}

/// # Safety
/// Same as pv_view_control. Cursor data is borrowed only for this callback.
/// Return false for a busy renderer to retry without blocking video.
/// A zero width hides the overlay. Null pixels reuse the last visible shape.
#[no_mangle]
pub unsafe extern "C" fn pv_view_cursor(
    address: *const c_char,
    cb: PvCallbacks,
    input: *const PvInput,
    cursor: extern "C" fn(*mut c_void, *const PvCursor) -> bool,
) -> *mut c_char {
    view(address, cb, input, Some(cursor))
}

unsafe fn view(
    address: *const c_char,
    cb: PvCallbacks,
    input: *const PvInput,
    cursor: Option<extern "C" fn(*mut c_void, *const PvCursor) -> bool>,
) -> *mut c_char {
    run(|| {
        ensure!(!address.is_null(), "missing address");
        let addr: SocketAddrV4 = CStr::from_ptr(address).to_str()?.parse()?;
        ensure!(addr.port() != 0, "invalid port");
        let dir = core_net::state_dir()?;
        // QUIC timers and keepalives continue while the user enters the PIN.
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        rt.block_on(async {
            let ctx = cb.context;
            let connect = core_net::connect(addr.into(), &dir, |hash, first| {
                let hash = CString::new(hash)?;
                let mut digits = [0; 6];
                ensure!(
                    (cb.challenge)(ctx, hash.as_ptr(), first, digits.as_mut_ptr()),
                    "Pairing cancelled or expired"
                );
                ensure!(digits.iter().all(u8::is_ascii_digit), "invalid PIN");
                Ok(digits)
            });
            let cancel = async {
                while !(cb.stopped)(ctx) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            tokio::pin!(cancel);
            let (_endpoint, session) = tokio::select! {
                result = connect => result?,
                _ = &mut cancel => return Ok(()),
            };
            let session = Arc::new(session);
            if let Some(port) = input.as_ref() {
                port.start(session.clone())?;
            }
            (cb.paired)(ctx);
            let mut state = Depacketizer::default();
            let mut next = None;
            let mut first_frame = true;
            let mut updates = input.as_ref().map(|p| p.cursor.subscribe());
            let watchdog=async {
                if let Some(port)=input.as_ref() {
                    session.watch_control_link(port.controlling.subscribe()).await;
                    port.ready.store(false, Ordering::Release);
                    session.close();
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::pin!(watchdog);
            let mut previous: Option<Arc<Shape>> = None;
            let mut retry = None;
            'video: loop {
                // Keep the same depacketizer future alive through pointer-only updates.
                let frame = {
                    let receive = session.recv_viewer_video(&mut state);
                    tokio::pin!(receive);
                    loop {
                        tokio::select! {
                            _ = &mut cancel => break 'video,
                            _ = &mut watchdog => anyhow::bail!("Control link lost. Check Wi-Fi and pair again."),
                            result = &mut receive => match result {
                                Err(error) if core_net::is_stream_end(&error) => break 'video,
                                other => break other?,
                            },
                            _ = async {
                                if let Some(deadline) = retry {
                                    tokio::time::sleep_until(deadline).await;
                                } else {
                                    let _ = updates.as_mut().unwrap().changed().await;
                                }
                            }, if updates.is_some() && cursor.is_some() => {
                                let (locked, c) = updates.as_mut().unwrap().borrow_and_update().clone();
                                let info = cursor_info(locked, c, &mut previous);
                                // Coalesce while the GPU is busy. Retry even the final
                                // hide on an otherwise completely static desktop.
                                retry = cursor.filter(|publish| !publish(ctx, &info))
                                    .map(|_| tokio::time::Instant::now() + Duration::from_millis(8));
                            }
                        }
                    }
                };
                let initial = std::mem::take(&mut first_frame);
                if next != Some(frame.id) && frame.flags & 1 == 0 {
                    // recv_viewer_video already requested an IDR on a sequence gap.
                    if initial {
                        session.request_idr().await?;
                    }
                    next = None;
                    continue;
                }
                let data = sample(frame.chunks.iter().flatten().copied())?;
                let len = data.len();
                if (cb.frame)(ctx, Box::into_raw(data).cast(), len, frame.id, frame.flags) {
                    next = Some(frame.id.wrapping_add(1));
                } else {
                    next = None;
                    session.request_idr().await?;
                }
            }
            session.close();
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_prefix_and_escaped_payload() {
        let chunks: &[&[u8]] = &[&[0, 0], &[0, 1, 0x67, 0, 0, 3, 1, 0], &[0, 1, 0x68, 0, 0]];
        let data = sample(chunks.iter().flat_map(|s| s.iter().copied())).unwrap();
        assert_eq!(&*data, &[0, 0, 0, 5, 0x67, 0, 0, 3, 1, 0, 0, 0, 1, 0x68]);
        let len = data.len();
        unsafe { pv_frame_free(Box::into_raw(data).cast(), len) };
    }
    #[tokio::test]
    async fn motion_bursts_keep_latest_sample_and_preserve_reliable_boundaries() {
        let queue = InputQueue::default();
        for i in 0..4096 {
            assert!(queue.push(Action::Move(i, 0)));
        }
        assert!(queue.push(Action::Button(1, true, 4095, 0)));
        assert!(queue.push(Action::Move(9, 7)));
        assert_eq!(queue.actions.lock().unwrap().len(), 3);
        for expected in [
            Action::Move(4095, 0),
            Action::Button(1, true, 4095, 0),
            Action::Move(9, 7),
        ] {
            assert_eq!(queue.pop().await, expected);
        }
        assert!(queue.push(Action::Release));
        assert!(queue.push(Action::RelativeLease(0, 0)));
        for i in 0..4096 {
            assert!(queue.push(Action::Relative(0, i)));
        }
        assert_eq!(queue.actions.lock().unwrap().len(), 3);
        for expected in [
            Action::Release,
            Action::RelativeLease(0, 0),
            Action::Relative(0, 4095),
        ] {
            assert_eq!(queue.pop().await, expected);
        }
    }

    #[tokio::test]
    async fn focus_loss_replaces_full_queue_and_precedes_next_lease() {
        let queue = InputQueue::default();
        for _ in 0..INPUT_CAPACITY {
            assert!(queue.push(Action::Button(1, true, 30, 40)));
        }
        assert!(queue.push(Action::Release));
        assert!(queue.push(Action::Heartbeat));
        assert_eq!(queue.actions.lock().unwrap().len(), 2);
        assert_eq!(queue.pop().await, Action::Release);
        assert_eq!(queue.pop().await, Action::Heartbeat);
    }

    #[test]
    fn input_requires_offer_and_fails_closed_under_backpressure() {
        unsafe {
            let port = pv_input_new();
            assert!(!pv_control_ready(port));
            assert!(!pv_input_send(port, 7, 0, 0, 0));
            (*port).ready.store(true, Ordering::Release);
            assert!(pv_control_ready(port));
            for _ in 0..INPUT_CAPACITY {
                assert!(pv_input_send(port, 1, 29, 0, 0));
            }
            assert!(!pv_input_send(port, 2, 29, 0, 0));
            assert!(!pv_input_send(port, 7, 0, 0, 0));
            pv_input_free(port);
        }
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires UDP loopback"]
    async fn first_picture_refresh_waits_for_approval_without_sending_input() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10),async {
            let dir=tempfile::tempdir()?;
            let (ep,hash)=core_net::host(dir.path(),0)?;
            let address=([127,0,0,1],ep.local_addr()?.port()).into();
            let (tx,rx)=std::sync::mpsc::channel();
            let listener=ep.clone();
            let accept=tokio::spawn(async move {
                let c=listener.accept().await.unwrap().await?;
                core_net::accept(c,|pin|tx.send(pin).unwrap()).await
            });
            let (_client_ep,client)=core_net::connect(address,dir.path(),|fp,_|{
                assert_eq!(fp,hash);
                Ok(rx.recv_timeout(Duration::from_secs(2))?)
            }).await?;
            let host=accept.await??;
            let port=unsafe{Box::from_raw(pv_input_new())};
            port.start(Arc::new(client))?;
            unsafe {pv_refresh_video(&*port);}
            let (flags,updates)=watch::channel(0);
            let request=async {
                while !unsafe{pv_control_ready(&*port)}{
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                // The request attempted before RC04 must never be replayed.
                assert!(tokio::time::timeout(Duration::from_millis(100),host.recv_control()).await.is_err());
                for expected in [1, 9, 0] {
                    flags.send_replace(expected);
                    while unsafe{pv_input_status(&*port)}!=expected {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }
                unsafe{pv_refresh_video(&*port);}
                assert!(matches!(host.recv_control().await?,protocol::ControlMessage::RequestIDR));
                Ok::<(),anyhow::Error>(())
            };
            tokio::select!{
                result=request=>result,
                result=host.desktop_host_with_status(updates, |_|panic!("refresh injected input"), |_|panic!("unexpected lease"))=>panic!("unexpected end {result:?}")
            }
        }).await?
    }

    #[test]
    fn cursor_shape_is_borrowed_until_replaced_and_reloaded_after_hide() {
        let mut previous = None;
        let cursor = Cursor {
            x: -2,
            y: 3,
            screen: [2560, 1440],
            shape: Some(Arc::new(Shape {
                width: 1,
                height: 1,
                masked: true,
                bgra: vec![1, 2, 3, 255],
            })),
        };
        assert_eq!(cursor_info(false, cursor.clone(), &mut previous).width, 0);
        let info = cursor_info(true, cursor.clone(), &mut previous);
        assert_eq!(info.x, -2);
        assert!(info.masked);
        assert_eq!(info.bgra, previous.as_ref().unwrap().bgra.as_ptr());
        assert!(cursor_info(true, cursor.clone(), &mut previous)
            .bgra
            .is_null());
        assert_eq!(cursor_info(true, Cursor::default(), &mut previous).width, 0);
        assert!(!cursor_info(true, cursor, &mut previous).bgra.is_null());
    }

    #[test]
    fn cursor_visibility_follows_accepted_relative_lease_only() {
        unsafe {
            let port = Box::from_raw(pv_input_new());
            let mut rx = port.cursor.subscribe();
            port.ready.store(true, Ordering::Release);
            assert!(!pv_input_send(&*port, 8, 0, 0, 0));
            assert!(!rx.has_changed().unwrap());
            port.relative.store(true, Ordering::Release);
            assert!(pv_input_send(&*port, 8, 0, 0, 0));
            assert!(rx.borrow_and_update().0);
            assert!(pv_input_send(&*port, 8, 0, 0, 0));
            assert!(!rx.has_changed().unwrap());
            assert!(pv_input_send(&*port, 6, 0, 0, 0));
            assert!(!rx.borrow_and_update().0);
            assert!(pv_input_send(&*port, 7, 0, 0, 0));
            assert!(!rx.has_changed().unwrap());
        }
    }

    #[test]
    fn malformed_samples() {
        for data in [&[][..], &[1, 2], &[0, 0, 1], &[0, 0, 1, 0, 0, 1, 5]] {
            assert!(sample(data.iter().copied()).is_err());
        }
    }
}
