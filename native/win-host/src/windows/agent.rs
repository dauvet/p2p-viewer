//! The agent is always started explicitly by the console user. Losing the
//! service or the interactive session terminates this invocation.
use anyhow::{ensure, Context, Result};
use std::{ptr::null_mut, time::Duration};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::CloseHandle,
        Security::*,
        System::{RemoteDesktop::*, Services::*, Threading::*},
    },
};

struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
fn open(raw: SC_HANDLE) -> Result<Handle> {
    if raw.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Handle(raw))
}

fn normal_user() -> Result<()> {
    let mut token = null_mut();
    let mut level = TOKEN_ELEVATION::default();
    let mut bytes = 0;
    unsafe {
        ensure!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0,
            "could not verify user token"
        );
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut level as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        );
        CloseHandle(token);
        ensure!(
            ok != 0 && level.TokenIsElevated == 0,
            "start the agent from a non-elevated terminal"
        );
    }
    Ok(())
}

fn permitted(state: u32, pid: u32, session: &WTSINFOEX_LEVEL1_W, console: u32) -> bool {
    state == SERVICE_RUNNING
        && pid != 0
        && session.SessionId != 0
        && session.SessionId == console
        && session.SessionState == WTSActive
        && session.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
}

fn check(service: &Handle) -> Result<u32> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut bytes = 0;
    unsafe {
        ensure!(
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut bytes
            ) != 0,
            "cannot read service state"
        );
        let mut buffer = null_mut();
        ensure!(
            WTSQuerySessionInformationW(
                null_mut(),
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut buffer,
                &mut bytes
            ) != 0
                && !buffer.is_null(),
            "cannot read session state"
        );
        let allowed = bytes as usize >= size_of::<WTSINFOEXW>() && {
            let info = &*buffer.cast::<WTSINFOEXW>();
            info.Level == 1
                && permitted(
                    status.dwCurrentState,
                    status.dwProcessId,
                    &info.Data.WTSInfoExLevel1,
                    WTSGetActiveConsoleSessionId(),
                )
        };
        WTSFreeMemory(buffer.cast());
        ensure!(
            allowed,
            "agent requires a running service and the unlocked local console"
        );
    }
    Ok(status.dwProcessId)
}

pub(super) type Binding = std::sync::OnceLock<std::sync::Weak<core_net::Session>>;

fn supervise(
    binding: &Binding,
    ready: tokio::sync::oneshot::Sender<()>,
    stop: std::sync::mpsc::Receiver<()>,
) -> Result<()> {
    normal_user()?;
    let service = unsafe {
        let manager = open(OpenSCManagerW(
            std::ptr::null(),
            std::ptr::null(),
            SC_MANAGER_CONNECT,
        ))?;
        open(OpenServiceW(
            manager.0,
            w!("P2PViewerHost"),
            SERVICE_QUERY_STATUS,
        ))
        .context("P2PViewerHost unavailable, use control for standalone mode")?
    };
    let pid = check(&service)?;
    if ready.send(()).is_err() {
        return Ok(());
    }
    while matches!(
        stop.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ) {
        if let Err(error) = check(&service).and_then(|current| {
            ensure!(current == pid, "service restarted, pair again");
            Ok(())
        }) {
            if let Some(session) = binding.get().and_then(|weak| weak.upgrade()) {
                session.close();
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) async fn run() -> Result<()> {
    // Blocking capture can take an entire scheduler slot or longer. Supervise
    // independently, including while the agent is waiting for PIN approval.
    let binding = std::sync::Arc::new(Binding::new());
    let watch = binding.clone();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (stop, done) = std::sync::mpsc::channel();
    let mut worker = tokio::task::spawn_blocking(move || supervise(&watch, ready, done));
    if started.await.is_err() {
        return worker.await?;
    }
    tokio::select! {
        biased;
        result=&mut worker=>result?,
        result=super::run(Some(&binding))=>{
            drop(stop);
            worker.await??;
            result
        }
    }
}

#[test]
fn requires_running_unlocked_local_console() {
    let mut user = WTSINFOEX_LEVEL1_W {
        SessionId: 3,
        SessionState: WTSActive,
        SessionFlags: WTS_SESSIONSTATE_UNLOCK as i32,
        ..Default::default()
    };
    assert!(permitted(SERVICE_RUNNING, 123, &user, 3));
    assert!(!permitted(SERVICE_PAUSED, 123, &user, 3));
    assert!(!permitted(SERVICE_STOPPED, 0, &user, 3));
    assert!(!permitted(SERVICE_RUNNING, 123, &user, 4));
    user.SessionFlags = WTS_SESSIONSTATE_LOCK as i32;
    assert!(!permitted(SERVICE_RUNNING, 123, &user, 3));
}
