//! Blocking C entry points. Call on a dedicated thread, outside a Tokio runtime.
use anyhow::{ensure, Context, Result};
use core_net::desktop::Action;
use core_net::{discovery::Discovery, video::Depacketizer};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    net::SocketAddrV4,
    ptr,
    time::Duration,
};
use tokio::runtime::Builder;
use tokio::sync::mpsc;

pub struct PvInput {
    ready: Arc<AtomicBool>,
    refresh: Arc<tokio::sync::Notify>,
    relative: Arc<AtomicBool>,
    tx: mpsc::Sender<Action>,
    rx: Mutex<Option<mpsc::Receiver<Action>>>,
}

#[no_mangle]
pub extern "C" fn pv_input_new() -> *mut PvInput {
    let (tx, rx) = mpsc::channel(128);
    Box::into_raw(Box::new(PvInput {
        ready: Arc::default(),
        refresh: Arc::default(),
        relative: Arc::default(),
        tx,
        rx: Mutex::new(Some(rx)),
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
/// Input is a live handle from pv_input_new. Never blocks the UI thread.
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
    match port.tx.try_send(a) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(Action::Move(..) | Action::Relative(..))) => true,
        Err(_) => {
            port.ready.store(false, Ordering::Release);
            false
        }
    }
}

impl PvInput {
    fn start(&self, s: Arc<core_net::Session>) -> Result<()> {
        let mut rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .context("input already used")?;
        let ready = self.ready.clone();
        let relative = self.relative.clone();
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
                }
            });
            for seq in 1..u32::MAX {
                let a = tokio::select! {
                    action = rx.recv() => match action {
                        Some(action) => action,
                        None => break,
                    },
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
            loop {
                let frame = tokio::select! {
                    biased;
                    _ = &mut cancel => break,
                    result = session.recv_viewer_video(&mut state) => match result {
                        Err(error) if core_net::is_stream_end(&error) => break,
                        other => other?,
                    },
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
    #[test]
    fn input_requires_offer_and_fails_closed_under_backpressure() {
        unsafe {
            let port = pv_input_new();
            assert!(!pv_control_ready(port));
            assert!(!pv_input_send(port, 7, 0, 0, 0));
            (*port).ready.store(true, Ordering::Release);
            assert!(pv_control_ready(port));
            for _ in 0..129 {
                assert!(pv_input_send(port, 0, 0, 1, 1));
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
            let request=async {
                while !unsafe{pv_control_ready(&*port)}{
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                // The request attempted before RC04 must never be replayed.
                assert!(tokio::time::timeout(Duration::from_millis(100),host.recv_control()).await.is_err());
                unsafe{pv_refresh_video(&*port);}
                assert!(matches!(host.recv_control().await?,protocol::ControlMessage::RequestIDR));
                Ok::<(),anyhow::Error>(())
            };
            tokio::select!{
                result=request=>result,
                result=host.desktop_host(|_|panic!("refresh injected input"))=>panic!("unexpected end {result:?}")
            }
        }).await?
    }

    #[test]
    fn malformed_samples() {
        for data in [&[][..], &[1, 2], &[0, 0, 1], &[0, 0, 1, 0, 0, 1, 5]] {
            assert!(sample(data.iter().copied()).is_err());
        }
    }
}
