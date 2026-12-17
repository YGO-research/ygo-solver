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
    pub fn listen(add: bool) -> bool {
        // SAFETY: 回调为静态系统函数，仅设置原子标志，不碰对局和数据库。
        unsafe { SetConsoleCtrlHandler(Some(on_signal), i32::from(add)) != 0 }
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
#[cfg(not(windows))]
mod native {
    use super::*;
    pub fn listen(_: bool) -> bool {
        false
    }
    pub fn usage() -> Usage {
        Usage::default()
    }
}
pub(super) fn usage() -> Usage {
    native::usage()
}

pub struct ConsoleGuard(bool);
impl ConsoleGuard {
    pub fn listen() -> Self {
        CANCEL.store(false, Ordering::Relaxed);
        Self(native::listen(true))
    }
}
impl Drop for ConsoleGuard {
    fn drop(&mut self) {
        if self.0 {
            native::listen(false);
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
