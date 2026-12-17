//! 唯一的事务写入者仍是调度线程。另一个连接仅将已提交的 WAL 页回写主库。
//! 信号可以合并，事务及对局数据不会通过这个队列传递。
use super::{Result, profile};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Checkpoints {
    pub calls: u64,
    pub deferred: u64,
    pub busy: u64,
    pub work_ms: f64,
    pub peak_log_pages: i64,
    pub peak_remaining_pages: i64,
    pub target_pages: u64,
    pub page_bytes: u64,
    pub barriers: u64,
    pub barrier_ms: f64,
}
enum Request {
    Copy,
    Reuse(mpsc::Sender<bool>),
}
pub(super) struct Writer<'a> {
    db: &'a Connection,
    notify: Option<SyncSender<Request>>,
    thread: Option<JoinHandle<std::result::Result<Checkpoints, String>>>,
    deferred: u64,
    log: Arc<AtomicU64>,
    target: u64,
    barrier_ms: f64,
    every: u32,
    ticks: u32,
}
impl<'a> Writer<'a> {
    pub fn start(db: &'a Connection, dir: &Path, disk_mb: u64, every: u32) -> Result<Self> {
        let page_bytes: u64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let target = (disk_mb / 8).clamp(2, 64) * super::MIB / (page_bytes + 24);
        let log = Arc::new(AtomicU64::new(0));
        let active = Arc::clone(&log);
        let other = Connection::open_with_flags(
            dir.join("search.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        other.execute_batch(
            "PRAGMA synchronous=FULL;PRAGMA wal_autocheckpoint=0;PRAGMA cache_size=-1024;",
        )?;
        other.busy_timeout(std::time::Duration::from_millis(25))?;
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("wal-checkpoint".into())
            .spawn(move || {
                let mut total = Checkpoints {
                    target_pages: target,
                    page_bytes,
                    ..Default::default()
                };
                while let Ok(request) = rx.recv() {
                    let start = Instant::now();
                    let mode = match request {
                        Request::Copy => "PRAGMA wal_checkpoint(PASSIVE)",
                        Request::Reuse(_) => "PRAGMA wal_checkpoint(RESTART)",
                    };
                    let (busy, log, done): (u64, i64, i64) = other
                        .query_row(mode, [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .map_err(|e| e.to_string())?;
                    total.calls += 1;
                    total.work_ms += start.elapsed().as_secs_f64() * 1000.;
                    total.busy += busy;
                    total.peak_log_pages = total.peak_log_pages.max(log);
                    total.peak_remaining_pages = total.peak_remaining_pages.max(log - done);
                    let n = log.max(0) as u64;
                    if let Request::Reuse(ack) = request {
                        total.barriers += 1;
                        let reusable = busy == 0 && log == done;
                        if reusable {
                            active.store(0, Ordering::Release);
                        } else if n > 0 {
                            active.store(n, Ordering::Release);
                        }
                        // 读者长期占用旧快照时限制积压并保留已提交进度，不能强制清除日志。
                        let _ = ack.send(reusable || active.load(Ordering::Acquire) < 2 * target);
                    } else if n > 0 {
                        active.store(n, Ordering::Release);
                    }
                }
                Ok(total)
            })?;
        db.execute_batch("PRAGMA wal_autocheckpoint=0;")?;
        Ok(Self {
            db,
            thread: Some(worker),
            notify: Some(tx),
            deferred: 0,
            log,
            target,
            barrier_ms: 0.,
            every: if disk_mb < 256 { 1 } else { every.clamp(1, 8) },
            ticks: 0,
        })
    }
    pub fn submitted(&mut self) -> Result<bool> {
        let notify = self.notify.as_ref().expect("活动回写线程");
        if self.log.load(Ordering::Acquire) >= self.target {
            self.ticks = 0;
            let _span = profile::span("checkpoint_barrier");
            // 当前事务已提交。预留一次没有活动写事务的窗口，让下批从 WAL 首部重用空间。
            let start = Instant::now();
            let (tx, rx) = mpsc::channel();
            notify
                .send(Request::Reuse(tx))
                .map_err(|_| "不能请求数据库日志回收")?;
            let proceed = rx.recv().map_err(|_| "回写线程未返回日志状态")?;
            self.barrier_ms += start.elapsed().as_secs_f64() * 1000.;
            return Ok(proceed);
        }
        self.ticks += 1;
        if self.ticks < self.every {
            return Ok(true);
        }
        self.ticks = 0;
        match notify.try_send(Request::Copy) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => {
                self.deferred += 1;
                Ok(true)
            }
            Err(TrySendError::Disconnected(_)) => {
                Err("后台回写线程中断，已提交事务仍保存在 WAL".into())
            }
        }
    }
    fn close(&mut self) -> Result<Checkpoints> {
        self.notify.take();
        let task = self.thread.take().expect("回写线程已收回");
        let outcome = profile::timed("checkpoint_join", || task.join());
        self.db.execute_batch("PRAGMA wal_autocheckpoint=1024;")?;
        let mut result = outcome.map_err(|_| "回写线程意外结束")??;
        result.deferred = self.deferred;
        result.barrier_ms = self.barrier_ms;
        Ok(result)
    }
    pub fn finish(mut self) -> Result<Checkpoints> {
        self.close()
    }
}
impl Drop for Writer<'_> {
    fn drop(&mut self) {
        if self.thread.is_some() {
            let _ = self.close();
        }
    }
}
