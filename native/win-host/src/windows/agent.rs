//! The agent is always started explicitly by the console user. Losing the
//! service or the interactive session terminates this invocation.
use anyhow::{ensure, Context, Result};
use std::{
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::CloseHandle,
        Security::*,
        System::{RemoteDesktop::*, Services::*, StationsAndDesktops::*, Threading::*},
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
            "start desktop control from a non-elevated terminal"
        );
    }
    Ok(())
}

fn permitted(session: &WTSINFOEX_LEVEL1_W, console: u32) -> bool {
    console != u32::MAX
        && session.SessionId != 0
        && session.SessionId == console
        && session.SessionState == WTSActive
        && session.SessionFlags == WTS_SESSIONSTATE_UNLOCK as i32
}

// Inspect only our own borrowed desktop handle. Never switch desktops.
pub(super) fn current_desktop() -> Result<()> {
    let mut active = 0i32;
    unsafe {
        let desk = GetThreadDesktop(GetCurrentThreadId());
        if desk.is_null()
            || GetUserObjectInformationW(
                desk,
                UOI_IO,
                (&mut active as *mut i32).cast(),
                size_of::<i32>() as u32,
                null_mut(),
            ) == 0
        {
            return Err(std::io::Error::last_os_error())
                .context("cannot verify interactive desktop");
        }
    }
    ensure!(
        active != 0,
        "desktop changed. Complete local prompts or unlock Windows and pair again"
    );
    Ok(())
}

fn check_console(managed: bool) -> Result<()> {
    current_desktop()?;
    let mut bytes = 0;
    unsafe {
        let mut session = 0;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0 {
            return Err(std::io::Error::last_os_error()).context("cannot verify console session");
        }
        ensure!(
            session != 0 && session != u32::MAX && session == WTSGetActiveConsoleSessionId(),
            "control requires the active local console"
        );
        // Standalone control doesn't depend on Terminal Services. The managed
        // agent also requires an explicit unlocked WTS session.
        if !managed {
            return Ok(());
        }
        let mut buffer = null_mut();
        if WTSQuerySessionInformationW(
            null_mut(),
            session,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        ) == 0
            || buffer.is_null()
        {
            return Err(std::io::Error::last_os_error())
                .context("cannot read managed session state");
        }
        let allowed = bytes as usize >= size_of::<WTSINFOEXW>() && {
            let info = &*buffer.cast::<WTSINFOEXW>();
            info.Level == 1 && permitted(&info.Data.WTSInfoExLevel1, WTSGetActiveConsoleSessionId())
        };
        WTSFreeMemory(buffer.cast());
        ensure!(allowed, "control requires the unlocked local console");
    }
    Ok(())
}

fn open_service() -> Result<Handle> {
    unsafe {
        let manager = open(OpenSCManagerW(
            std::ptr::null(),
            std::ptr::null(),
            SC_MANAGER_CONNECT,
        ))
        .context("cannot query Windows Service Control Manager")?;
        open(OpenServiceW(
            manager.0,
            w!("P2PViewerHost"),
            SERVICE_QUERY_STATUS,
        ))
        .context("P2PViewerHost unavailable, use control for standalone mode")
    }
}

fn service_pid(service: &Handle) -> Result<u32> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut bytes = 0;
    if unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("cannot read service state");
    }
    ensure!(
        status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0,
        "P2PViewerHost must be running (state {})",
        status.dwCurrentState
    );
    Ok(status.dwProcessId)
}

// A process hosts one interactive session. Latch short pause/resume cycles
// between polls without giving an SCM callback ownership of an agent pointer.
static REVOKED: AtomicBool = AtomicBool::new(false);
fn revoking_event(mask: u32) -> bool {
    mask & (SERVICE_NOTIFY_STOP_PENDING
        | SERVICE_NOTIFY_STOPPED
        | SERVICE_NOTIFY_PAUSE_PENDING
        | SERVICE_NOTIFY_PAUSED
        | SERVICE_NOTIFY_DELETE_PENDING)
        != 0
}
unsafe extern "system" fn changed(mask: u32, _: *const std::ffi::c_void) {
    if revoking_event(mask) {
        REVOKED.store(true, Ordering::Release);
    }
}
struct Subscription(PSC_NOTIFICATION_REGISTRATION);
impl Drop for Subscription {
    fn drop(&mut self) {
        unsafe { UnsubscribeServiceChangeNotifications(self.0) }
    }
}

struct Managed {
    _subscription: Subscription,
    service: Handle,
    pid: u32,
}
impl Managed {
    fn start() -> Result<Self> {
        let service = open_service()?;
        let pid = service_pid(&service)?;
        let mut subscription = 0;
        let code = unsafe {
            SubscribeServiceChangeNotifications(
                service.0,
                SC_EVENT_STATUS_CHANGE,
                Some(changed),
                std::ptr::null(),
                &mut subscription,
            )
        };
        if code != 0 {
            return Err(std::io::Error::from_raw_os_error(code as i32))
                .context("cannot monitor service changes");
        }
        let managed = Self {
            _subscription: Subscription(subscription),
            service,
            pid,
        };
        managed.check()?;
        Ok(managed)
    }
    fn check(&self) -> Result<()> {
        ensure!(
            self.pid == service_pid(&self.service)? && !REVOKED.load(Ordering::Acquire),
            "service paused, stopped or restarted. Pair again"
        );
        Ok(())
    }
}

pub(crate) fn doctor(managed: bool) -> Result<()> {
    let console = normal_user().and_then(|_| check_console(managed));
    match &console {
        Ok(()) => println!("Desktop control ready | non-elevated user | active local desktop"),
        Err(e) => eprintln!("Desktop control unavailable | {e:#}"),
    }
    if managed {
        let gate = Managed::start()?;
        println!(
            "P2PViewerHost running | PID {} | notifications active",
            gate.pid
        );
    }
    console
}

#[derive(Default)]
pub(crate) struct Binding(Mutex<State>);
#[derive(Default)]
enum State {
    #[default]
    Waiting,
    Connected(Weak<core_net::Session>),
    Revoked,
}
impl Binding {
    pub(super) fn attach(&self, session: &Arc<core_net::Session>) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            matches!(*state, State::Waiting),
            "console access ended before pairing"
        );
        *state = State::Connected(Arc::downgrade(session));
        Ok(())
    }
    pub(super) fn detach(&self) -> Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        ensure!(
            matches!(*state, State::Connected(_)),
            "console no longer available"
        );
        *state = State::Waiting;
        Ok(())
    }
    fn revoke(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let State::Connected(peer) = std::mem::replace(&mut *state, State::Revoked) {
            if let Some(s) = peer.upgrade() {
                s.end_desktop();
            }
        }
    }
}

fn supervise(
    binding: &Binding,
    managed: bool,
    ready: tokio::sync::oneshot::Sender<()>,
    stop: std::sync::mpsc::Receiver<()>,
) -> Result<()> {
    normal_user()?;
    check_console(managed)?;
    let gate = managed.then(Managed::start).transpose()?;
    if ready.send(()).is_err() {
        return Ok(());
    }
    while matches!(
        stop.recv_timeout(Duration::from_millis(100)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ) {
        if let Err(error) =
            check_console(managed).and_then(|_| gate.as_ref().map_or(Ok(()), Managed::check))
        {
            binding.revoke();
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) async fn run(managed: bool) -> Result<()> {
    // Blocking capture can take an entire scheduler slot or longer. Supervise
    // independently, including while the agent is waiting for PIN approval.
    let binding = std::sync::Arc::new(Binding::default());
    let watch = binding.clone();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (stop, done) = std::sync::mpsc::channel();
    let mut worker = tokio::task::spawn_blocking(move || supervise(&watch, managed, ready, done));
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
#[ignore = "requires the dedicated Windows service test runner"]
fn service_lifecycle_on_scm() -> Result<()> {
    use std::time::Instant;
    ensure!(
        std::env::var("P2P_SERVICE_CI").as_deref() == Ok("1"),
        "CI only"
    );
    let gate = Managed::start()?;
    let wait_for = |expected: u32| -> Result<()> {
        let start = Instant::now();
        loop {
            let mut status = SERVICE_STATUS::default();
            ensure!(
                unsafe { QueryServiceStatus(gate.service.0, &mut status) } != 0,
                "service query failed"
            );
            if status.dwCurrentState == expected {
                return Ok(());
            }
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "SCM transition timed out"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // The runner creates a fresh, demand-start LocalService in a disposable VM.
    ensure!(
        std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true"),
        "GitHub CI only"
    );
    let command = |verb: &str| -> Result<()> {
        let result = std::process::Command::new("sc.exe")
            .args([verb, "P2PViewerHost"])
            .status()?;
        ensure!(result.success(), "SCM {verb} failed");
        Ok(())
    };
    command("pause")?;
    wait_for(SERVICE_PAUSED)?;
    assert!(gate.check().is_err());
    command("continue")?;
    wait_for(SERVICE_RUNNING)?;
    let start = Instant::now();
    while !REVOKED.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(REVOKED.load(Ordering::Acquire));
    assert!(gate.check().is_err());
    command("stop")?;
    wait_for(SERVICE_STOPPED)?;
    Ok(())
}

#[test]
fn requires_running_unlocked_local_console() {
    let mut user = WTSINFOEX_LEVEL1_W {
        SessionId: 3,
        SessionState: WTSActive,
        SessionFlags: WTS_SESSIONSTATE_UNLOCK as i32,
        ..Default::default()
    };
    assert!(permitted(&user, 3));
    assert!(!permitted(&user, 4));
    assert!(!permitted(&user, u32::MAX));
    user.SessionFlags = WTS_SESSIONSTATE_LOCK as i32;
    assert!(!permitted(&user, 3));
    user.SessionFlags = WTS_SESSIONSTATE_UNLOCK as i32;
    user.SessionState = WTSDisconnected;
    assert!(!permitted(&user, 3));
    user.SessionState = WTSActive;
    user.SessionId = 0;
    assert!(!permitted(&user, 0));
}
#[test]
fn short_scm_interruptions_revoke_and_running_does_not() {
    for code in [
        SERVICE_NOTIFY_PAUSED,
        SERVICE_NOTIFY_PAUSE_PENDING,
        SERVICE_NOTIFY_STOPPED,
        SERVICE_NOTIFY_STOP_PENDING,
        SERVICE_NOTIFY_DELETE_PENDING,
    ] {
        assert!(revoking_event(code | SERVICE_NOTIFY_RUNNING));
    }
    assert!(!revoking_event(SERVICE_NOTIFY_RUNNING));
}
#[test]
fn revocation_before_pairing_is_terminal() {
    let binding = Binding::default();
    binding.revoke();
    binding.revoke();
    assert!(matches!(*binding.0.lock().unwrap(), State::Revoked));
}

#[test]
fn rearming_cannot_undo_console_revocation() {
    let binding = Binding(Mutex::new(State::Connected(Weak::new())));
    binding.detach().unwrap();
    assert!(binding.detach().is_err());
    binding.revoke();
    assert!(binding.detach().is_err());
}
