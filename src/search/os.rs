use super::SearchResult;
use std::{
    fs::{File, OpenOptions},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

static CANCEL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default)]
pub(super) struct Usage {
    pub private: u64,
    pub resident: u64,
    pub peak_resident: u64,
}

pub(super) fn cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows_sys::Win32::System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    };
    unsafe extern "system" fn on_signal(code: u32) -> i32 {
        if matches!(code, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            CANCEL.store(true, Ordering::Relaxed);
            1
        } else {
            0
        }
    }
    pub struct Handler;
    pub fn listen() -> Option<Handler> {
        // SAFETY: 回调为静态系统函数，仅设置原子标志，不碰对局和数据库。
        (unsafe { SetConsoleCtrlHandler(Some(on_signal), 1) } != 0).then_some(Handler)
    }
    impl Drop for Handler {
        fn drop(&mut self) {
            // SAFETY: 仅注销本次搜索注册的回调。
            unsafe { SetConsoleCtrlHandler(Some(on_signal), 0) };
        }
    }
    pub fn usage() -> Usage {
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: EX 的前缀与 PROCESS_MEMORY_COUNTERS 相同，cb 为完整缓冲区长度。
        let ok = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut m).cast(), m.cb)
        };
        if ok == 0 {
            return Usage::default();
        }
        Usage {
            private: m.PrivateUsage as u64,
            resident: m.WorkingSetSize as u64,
            peak_resident: m.PeakWorkingSetSize as u64,
        }
    }
}
#[cfg(unix)]
mod native {
    use super::*;

    pub struct Handler(libc::sigaction);

    extern "C" fn on_interrupt(_: libc::c_int) {
        CANCEL.store(true, Ordering::Relaxed);
    }

    pub fn listen() -> Option<Handler> {
        // SAFETY: sigaction 复制处理器及信号掩码。回调只设置原子标志，
        // 数据库提交和线程回收由搜索循环在批次边界完成。
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            let mut previous = std::mem::MaybeUninit::uninit();
            action.sa_sigaction = on_interrupt as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            if libc::sigemptyset(&mut action.sa_mask) != 0
                || libc::sigaction(libc::SIGINT, &action, previous.as_mut_ptr()) != 0
            {
                return None;
            }
            Some(Handler(previous.assume_init()))
        }
    }

    impl Drop for Handler {
        fn drop(&mut self) {
            // SAFETY: 恢复注册前的处理器，保证 serve 空闲时仍能用 Ctrl+C 退出。
            unsafe { libc::sigaction(libc::SIGINT, &self.0, std::ptr::null_mut()) };
        }
    }

    #[cfg(target_os = "linux")]
    pub fn usage() -> Usage {
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return peak_usage();
        };
        let mut m = Usage::default();
        for line in status.lines() {
            let Some((field, value)) = line.split_once(':') else {
                continue;
            };
            let dst = match field {
                "VmHWM" => &mut m.peak_resident,
                "VmRSS" => &mut m.resident,
                "RssAnon" | "VmSwap" => &mut m.private,
                _ => continue,
            };
            if let Some(kib) = value
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok())
            {
                *dst += kib * 1024;
            }
        }
        if m.private == 0 {
            m.private = m.resident;
        }
        m.peak_resident = m.peak_resident.max(m.resident);
        m
    }

    #[cfg(target_os = "macos")]
    pub fn usage() -> Usage {
        let mut m = peak_usage();
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        // SAFETY: 指针指向与 RUSAGE_INFO_V0 对应的完整结构，只在调用成功后读取。
        unsafe {
            if libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V0,
                info.as_mut_ptr().cast(),
            ) == 0
            {
                let info = info.assume_init();
                m.private = info.ri_phys_footprint;
                m.resident = info.ri_resident_size;
                m.peak_resident = m.peak_resident.max(m.resident);
            }
        }
        m
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn usage() -> Usage {
        peak_usage()
    }

    fn peak_usage() -> Usage {
        let mut info = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: 内核写入当前进程的 rusage，仅在成功后读取。
        let peak = unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, info.as_mut_ptr()) != 0 {
                return Usage::default();
            }
            info.assume_init().ru_maxrss.max(0) as u64
        };
        #[cfg(not(target_os = "macos"))]
        let peak = peak * 1024;
        Usage {
            private: peak,
            resident: peak,
            peak_resident: peak,
        }
    }
}
pub(super) fn usage() -> Usage {
    native::usage()
}

pub struct ConsoleGuard {
    _handler: Option<native::Handler>,
}
impl ConsoleGuard {
    pub fn listen() -> Self {
        CANCEL.store(false, Ordering::Relaxed);
        Self {
            _handler: native::listen(),
        }
    }
}

pub(super) fn writer(dir: &Path, create: bool) -> SearchResult<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(create)
        .open(dir.join("worker.lock"))?;
    f.try_lock()
        .map_err(|e| format!("不能取得搜索写锁，已有进程运行或目录不可写。{e}"))?;
    Ok(f)
}

pub(super) fn busy(dir: &Path) -> SearchResult<bool> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("worker.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}
