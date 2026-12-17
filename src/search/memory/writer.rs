//! 单写入者，最多一批在途。只有提交完成的快照会对外可见。
use super::{Batch, Memory, Pipeline, Progress, Result, profile, store};
use rusqlite::{Connection, params};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::Instant,
};

struct Receipt {
    write: f64,
    commit: f64,
    bytes: u64,
    at: Instant,
}
fn apply(c: &Connection, mut b: Batch) -> Result<()> {
    {
        let mut view=c.prepare_cached("INSERT INTO views(id,body,first_node,first_at,visits,ends,first_end) VALUES(?1,?2,?3,?4,?5,?6,?7)")?;
        for (id, board, node, at) in b.views {
            let v = b.visits.remove(&id).ok_or("缺少新场面的计数")?;
            view.execute(params![
                id,
                serde_json::to_vec(&board)?,
                node,
                at,
                v.visits,
                v.ends,
                v.first
            ])?;
        }
        let mut add = c.prepare_cached("UPDATE views SET visits=visits+?2 WHERE id=?1")?;
        let mut ends=c.prepare_cached("UPDATE views SET visits=visits+?2,ends=ends+?3,first_end=coalesce(first_end,?4) WHERE id=?1")?;
        for (id, v) in b.visits {
            let n = if v.ends == 0 {
                add.execute(params![id, v.visits])?
            } else {
                ends.execute(params![id, v.visits, v.ends, v.first])?
            };
            if n != 1 {
                return Err("场面引用失效".into());
            }
        }
        let mut insert=c.prepare_cached("INSERT INTO nodes(id,parent,slot,raw_depth,decision_depth,actor,forced,kind,seat,prompt,scene,frame,width)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)")?;
        let mut choice = c.prepare_cached("INSERT INTO choice_map VALUES(?1,?2,?3)")?;
        // 已经封口、下标为零的单选连锁和回合终止占大多数。固定列由语句本身提供。
        let mut pass=c.prepare_cached(
            "INSERT INTO nodes(id,parent,slot,raw_depth,decision_depth,actor,forced,kind,seat,prompt,scene,frame,width)
            VALUES(?1,?2,0,?3,?4,?5,1,'wait',?6,'SelectChain',?7,?8,1)")?;
        let mut end=c.prepare_cached(
            "INSERT INTO nodes(id,parent,slot,raw_depth,decision_depth,actor,forced,kind,seat,prompt,scene,frame,width)
            VALUES(?1,?2,0,?3,?4,?5,1,'end',NULL,NULL,?6,?7,NULL)")?;
        let mut active = if b.focused {
            Some(c.prepare_cached("INSERT INTO active_nodes VALUES(?1)")?)
        } else {
            None
        };
        for (offset, row) in b.rows.into_iter().enumerate() {
            let id = b.first + offset as i64;
            let n = row.node;
            let e = n.edge;
            if e.slot == 0
                && e.forced
                && n.kind == "wait"
                && n.prompt == Some("SelectChain")
                && n.width == Some(1)
            {
                pass.execute(params![
                    id,
                    e.parent,
                    e.depth,
                    e.decisions,
                    n.actor,
                    n.seat,
                    n.scene,
                    row.data,
                ])?;
            } else if e.slot == 0
                && e.forced
                && n.kind == "end"
                && n.prompt.is_none()
                && n.seat.is_none()
                && n.width.is_none()
            {
                end.execute(params![
                    id,
                    e.parent,
                    e.depth,
                    e.decisions,
                    n.actor,
                    n.scene,
                    row.data,
                ])?;
            } else {
                insert.execute(params![
                    id,
                    e.parent,
                    e.slot,
                    e.depth,
                    e.decisions,
                    n.actor,
                    e.forced,
                    n.kind,
                    n.seat,
                    n.prompt,
                    n.scene,
                    row.data,
                    n.width
                ])?;
            }
            if let Some(q) = &mut active {
                q.execute([id])?;
            }
            if e.raw_slot != Some(e.slot) {
                choice.execute(params![id, e.raw_slot, row.alt])?;
            }
        }
        let mut closed = c.prepare_cached(
            "UPDATE nodes SET width=?2 WHERE id=?1 AND width IS NULL AND kind='wait'",
        )?;
        for (id, w) in b.closed {
            if closed.execute(params![id, w])? != 1 {
                return Err(format!("节点 {id} 无法封口").into());
            }
        }
        let mut moments = c.prepare_cached("INSERT INTO moments VALUES(?1,?2,?3)")?;
        for (id, at, scene) in b.moments {
            moments.execute(params![id, at, scene])?;
        }
        if !b.tt.is_empty() {
            let mut q = c.prepare_cached("INSERT INTO tt(node,digest) VALUES(?1,?2)")?;
            for (id, key) in b.tt {
                q.execute(params![id, key])?;
            }
        }
        if !b.redirects.is_empty() {
            let mut q = c.prepare_cached("INSERT INTO redirects VALUES(?1,?2,?3)")?;
            for (id, target, reason) in b.redirects {
                q.execute(params![id, target, reason])?;
            }
        }
        for op in b.ops {
            op.apply(c)?;
        }
        let mut remove = c.prepare_cached("DELETE FROM jobs WHERE node=?1 AND error IS NULL")?;
        for id in b.remove {
            if b.focused
                && c.prepare_cached("DELETE FROM active_jobs WHERE node=?1")?
                    .execute([id])?
                    != 1
            {
                return Err("活动待办丢失".into());
            }
            if remove.execute([id])? != 1 {
                return Err(format!("待办 {id} 丢失").into());
            }
        }
        let mut push = c.prepare_cached(
            "INSERT INTO jobs(node,ticket,emitted,cursor,error) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for (t, err) in b
            .queued
            .into_iter()
            .rev()
            .map(|j| (j, None))
            .chain(b.blocked.into_iter().map(|(j, e)| (j, Some(e))))
        {
            let data = t.bytes();
            push.execute(params![t.node, t.ticket, t.emitted, data, err])?;
            if b.focused {
                c.prepare_cached("INSERT INTO active_jobs VALUES(?1,?2,?3)")?
                    .execute(params![t.node, t.ticket, err])?;
            }
        }
        if let Some((id, n, data)) = b.timing {
            c.prepare_cached("INSERT INTO profile_steps VALUES(?1,?2,?3)")?
                .execute(params![id, n, data])?;
        }
        if c.prepare_cached("UPDATE session SET progress=?1 WHERE id=1")?
            .execute([b.progress])?
            != 1
        {
            return Err("进度写入失败".into());
        }
    }
    Ok(())
}
pub(in crate::search) fn flush_last(
    c: &Connection,
    memory: &Memory,
    p: &mut Progress,
) -> Result<()> {
    let t = Instant::now();
    p.run.pipeline.batches += 1;
    p.run.pipeline.nodes += memory.0.borrow().batch.rows.len() as u64;
    let b = memory.batch(p)?;
    apply(c, b)?;
    p.run.pipeline.bytes = store::bytes(c)?;
    p.run.pipeline.write_ms += t.elapsed().as_secs_f64() * 1000.;
    Ok(())
}
fn persist(c: &Connection, b: Batch) -> Result<Receipt> {
    let start = Instant::now();
    let tx = c.unchecked_transaction()?;
    apply(&tx, b)?;
    let bytes = store::bytes(&tx)?;
    let about = Instant::now();
    tx.commit()?;
    Ok(Receipt {
        write: about.duration_since(start).as_secs_f64() * 1000.,
        commit: about.elapsed().as_secs_f64() * 1000.,
        bytes,
        at: Instant::now(),
    })
}
pub(in crate::search) struct Writer {
    tx: Option<SyncSender<Batch>>,
    ack: Receiver<std::result::Result<Receipt, String>>,
    worker: Option<JoinHandle<()>>,
    waiting: bool,
    terminal: bool,
}
impl Writer {
    pub fn new(dir: &Path) -> Result<Self> {
        let db = store::open(dir, false, false)?;
        db.execute_batch("PRAGMA wal_autocheckpoint=0;")?;
        let (tx, rx) = mpsc::sync_channel::<Batch>(1);
        let (reply, ack) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("search-writer".into())
            .spawn(move || {
                while let Ok(batch) = rx.recv() {
                    let status = persist(&db, batch).map_err(|e| e.to_string());
                    let failed = status.is_err();
                    if reply.send(status).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            ack,
            worker: Some(worker),
            waiting: false,
            terminal: false,
        })
    }
    pub fn send(&mut self, memory: &Memory, p: &mut Progress, terminal: bool) -> Result<()> {
        let _span = profile::span("writer_send");
        if self.waiting {
            return Err("写入任务仍未确认".into());
        }
        let rows = memory.0.borrow().batch.rows.len();
        let report = &mut p.run.pipeline;
        report.batches += 1;
        report.nodes += rows as u64;
        let batch = memory.batch(p)?;
        self.tx
            .as_ref()
            .ok_or("写入者已关闭")?
            .send(batch)
            .map_err(|_| "写入线程已退出")?;
        self.waiting = true;
        self.terminal = terminal;
        Ok(())
    }
    pub fn wait(&mut self, stats: &mut Pipeline) -> Result<bool> {
        if !self.waiting {
            return Ok(false);
        }
        let _span = profile::span("writer_wait");
        let start = Instant::now();
        let r = self.ack.recv().map_err(|_| "写入线程未完成提交")??;
        stats.writer_wait_ms += start.elapsed().as_secs_f64() * 1000.;
        self.waiting = false;
        stats.write_ms += r.write;
        stats.commit_ms += r.commit;
        stats.bytes = r.bytes;
        profile::visible_at(r.at, self.terminal);
        Ok(true)
    }
    pub fn finish(mut self, stats: &mut Pipeline) -> Result<()> {
        self.wait(stats)?;
        self.tx.take();
        self.worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| "写入线程发生异常")?;
        Ok(())
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}
