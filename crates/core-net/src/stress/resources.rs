use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Default, Debug, Serialize, Deserialize)]
pub struct Resources {
    pub cpu_pct_one_core: Option<f64>,
    pub process_peak_rss_mib: Option<f64>,
}
pub(super) struct Meter(Instant, Option<f64>);
impl Meter {
    pub fn start() -> Self {
        Self(Instant::now(), sample().map(|x| x.0))
    }
    pub fn finish(self) -> Resources {
        let Some((cpu, bytes)) = sample() else {
            return Resources::default();
        };
        Resources {
            cpu_pct_one_core: self.1.map(|start| {
                100.0 * (cpu - start).max(0.0) / self.0.elapsed().as_secs_f64().max(1e-6)
            }),
            process_peak_rss_mib: Some(bytes / 1048576.0),
        }
    }
}

#[cfg(windows)]
fn sample() -> Option<(f64, f64)> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let mut times = [FILETIME::default(); 4];
    let mut mem = PROCESS_MEMORY_COUNTERS::default();
    let len = std::mem::size_of_val(&mem) as u32;
    // SAFETY: the pseudo-handle is for this process. All outputs are distinct,
    // initialized structures of the size required by the Windows API.
    unsafe {
        let p = GetCurrentProcess();
        if GetProcessTimes(
            p,
            &mut times[0],
            &mut times[1],
            &mut times[2],
            &mut times[3],
        ) == 0
            || GetProcessMemoryInfo(p, &mut mem, len) == 0
        {
            return None;
        }
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    Some((
        (ticks(times[2]) + ticks(times[3])) as f64 / 1e7,
        mem.PeakWorkingSetSize as f64,
    ))
}
#[cfg(unix)]
fn sample() -> Option<(f64, f64)> {
    let mut buf = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the structure on success only.
    let r = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, buf.as_mut_ptr()) != 0 {
            return None;
        }
        buf.assume_init()
    };
    let sec = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    let unit = if cfg!(target_os = "macos") {
        1.0
    } else {
        1024.0
    };
    Some((sec(r.ru_utime) + sec(r.ru_stime), r.ru_maxrss as f64 * unit))
}

#[cfg(windows)]
pub(super) struct Timer(bool);
#[cfg(windows)]
impl Timer {
    pub fn start() -> Self {
        // SAFETY: request a 1 ms period, balanced by Drop even on cancellation.
        Self(unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) == 0 })
    }
}
#[cfg(windows)]
impl Drop for Timer {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balance only a successful request with the same period.
            unsafe {
                windows_sys::Win32::Media::timeEndPeriod(1);
            }
        }
    }
}
