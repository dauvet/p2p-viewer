//! Optional LocalService lifecycle gate. No sockets, tokens, desktop or input.
#[cfg(windows)]
mod scm {
    use std::sync::{mpsc, Mutex};
    use windows_sys::{core::w, Win32::System::Services::*};

    static COMMAND: Mutex<Option<mpsc::Sender<u32>>> = Mutex::new(None);

    unsafe extern "system" fn handler(
        code: u32,
        _: u32,
        _: *mut std::ffi::c_void,
        _: *mut std::ffi::c_void,
    ) -> u32 {
        match code {
            SERVICE_CONTROL_INTERROGATE => return 0,
            SERVICE_CONTROL_STOP
            | SERVICE_CONTROL_SHUTDOWN
            | SERVICE_CONTROL_PAUSE
            | SERVICE_CONTROL_CONTINUE => {}
            _ => return windows_sys::Win32::Foundation::ERROR_CALL_NOT_IMPLEMENTED,
        }
        if let Ok(tx) = COMMAND.lock() {
            if let Some(tx) = tx.as_ref() {
                let _ = tx.send(code);
            }
        }
        0
    }

    fn transition(state: u32, code: u32) -> u32 {
        match code {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => SERVICE_STOPPED,
            SERVICE_CONTROL_PAUSE => SERVICE_PAUSED,
            SERVICE_CONTROL_CONTINUE => SERVICE_RUNNING,
            _ => state,
        }
    }

    unsafe extern "system" fn entry(_: u32, _: *mut *mut u16) {
        let (tx, rx) = mpsc::channel();
        let Ok(mut slot) = COMMAND.lock() else { return };
        *slot = Some(tx);
        drop(slot);
        let handle =
            RegisterServiceCtrlHandlerExW(w!("P2PViewerHost"), Some(handler), std::ptr::null_mut());
        if handle.is_null() {
            return;
        }
        let mut state = SERVICE_RUNNING;
        loop {
            let status = SERVICE_STATUS {
                dwServiceType: SERVICE_WIN32_OWN_PROCESS,
                dwCurrentState: state,
                dwControlsAccepted: if state == SERVICE_STOPPED {
                    0
                } else {
                    SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_PAUSE_CONTINUE
                },
                ..Default::default()
            };
            if SetServiceStatus(handle, &status) == 0 || state == SERVICE_STOPPED {
                break;
            }
            let Ok(code) = rx.recv() else { break };
            state = transition(state, code);
        }
    }
    pub fn run() -> std::io::Result<()> {
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: w!("P2PViewerHost").cast_mut(),
                lpServiceProc: Some(entry),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[test]
    fn lifecycle() {
        let paused = transition(SERVICE_RUNNING, SERVICE_CONTROL_PAUSE);
        assert_eq!(paused, SERVICE_PAUSED);
        assert_eq!(
            transition(paused, SERVICE_CONTROL_CONTINUE),
            SERVICE_RUNNING
        );
        assert_eq!(transition(paused, SERVICE_CONTROL_STOP), SERVICE_STOPPED);
        assert_eq!(
            transition(SERVICE_RUNNING, SERVICE_CONTROL_SHUTDOWN),
            SERVICE_STOPPED
        );
    }
}
#[cfg(windows)]
fn main() -> std::io::Result<()> {
    scm::run()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("host-service requires Windows");
}
