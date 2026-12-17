//! 内存中的路径、判重和待办。每批只把新增记录移交给持久化线程。
//! 所有逻辑编号与直接写入模式一致。已提交的老前缀仍可从原数据库冷恢复。
mod negative;
pub(super) use negative::Evidence;
use negative::{Callback, Representative};
pub(super) mod secondary;
mod topology;
pub(super) use topology::Topology;
mod writer;
use super::{
    Limits, NodeId, Progress, Result, Scene, Stats, codec,
    page::Page,
    profile,
    store::{self, Edge, Job},
};
use crate::Frame;
use rusqlite::{Connection, OptionalExtension};
use rustc_hash::FxHashMap as Map;
use serde::{Deserialize, Serialize};
use std::{
    cell::{OnceCell, RefCell},
    collections::VecDeque,
    sync::Arc,
};
pub(super) use writer::{Writer, flush_last};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Storage {
    #[default]
    Auto,
    Memory,
    Sqlite,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct Pipeline {
    pub active: bool,
    pub reason: Option<String>,
    pub nodes: u64,
    pub batches: u64,
    pub in_memory_reads: u64,
    pub field_rejections: u64,
    pub callback_rejections: u64,
    pub selection_rejections: u64,
    pub strict_rejections: u64,
    pub parent_window: usize,
    pub window_changes: u64,
    pub compact_batches: u64,
    pub pressure_reliefs: u64,
    pub topology_released: bool,
    pub history_rotations: u64,
    pub probes_requested: u64,
    pub probes_ready: u64,
    pub probe_steps: u64,
    pub memory_high_water: u64,
    pub in_memory_audit: bool,
    pub write_ms: f64,
    pub commit_ms: f64,
    pub writer_wait_ms: f64,
    pub bytes: u64,
    pub tt_rotations: u64,
    pub tt_peak: u64,
    pub recovery_requests: u64,
    pub recovery_batches: u64,
    pub recovery_window: usize,
    pub recovery_disk_reads: u64,
    pub shared_disk_reads: u64,
    pub shared_recovery_steps: u64,
    pub recovered_jobs: u64,
    pub recovered_answers: u64,
    pub recovery_wait_ms: f64,
    pub segments: u64,
}

pub(super) fn eligibility(p: &Progress, cfg: Limits) -> Option<&'static str> {
    let s = &p.total;
    if cfg.storage == Storage::Sqlite {
        return Some("sqlite");
    }
    if !cfg.async_checkpoint {
        return Some("inline_checkpoint");
    }
    if cfg.memory_mb < 128 || cfg.disk_mb < 128 {
        return Some("small_budget");
    }
    if cfg.retry || cfg.tt_mb == 0 || cfg.view_cache_mb == 0 {
        return Some("direct_index");
    }
    if s.available() > cfg.memory_mb.saturating_mul(512) {
        return Some("large_frontier");
    }
    None
}

#[derive(Clone, Copy)]
pub(super) struct Arrival {
    pub edge: Edge,
    pub actor: u8,
    pub seat: Option<u8>,
    pub prompt: Option<&'static str>,
    pub kind: &'static str,
    pub scene: i64,
    pub width: Option<usize>,
}
struct Row {
    node: Arrival,
    data: Vec<u8>,
    alt: Option<Vec<u8>>,
}
#[derive(Default)]
struct Batch {
    focused: bool,
    first: NodeId,
    rows: Vec<Row>,
    closed: Vec<(NodeId, usize)>,
    views: Vec<(i64, Scene, NodeId, Option<usize>)>,
    visits: Map<i64, store::Visits>,
    moments: Vec<(NodeId, usize, i64)>,
    tt: Vec<(NodeId, [u8; 32])>,
    redirects: Vec<(NodeId, NodeId, &'static str)>,
    remove: Vec<NodeId>,
    queued: Vec<Ticket>,
    blocked: Vec<(Ticket, String)>,
    timing: Option<(NodeId, u64, Vec<u8>)>,
    ops: Vec<secondary::Op>,
    progress: String,
}

#[derive(Clone)]
struct Ticket {
    node: NodeId,
    ticket: u64,
    depth: u64,
    decisions: u64,
    scene: i64,
    emitted: usize,
    cursor: Option<Arc<Vec<u8>>>,
}
impl Ticket {
    fn bytes(&self) -> Option<&[u8]> {
        self.cursor.as_deref().map(Vec::as_slice)
    }
    fn page(&self) -> Result<Page> {
        Page::from_cursor(self.bytes(), self.emitted)
    }
}

/// 只存与父节点的距离以及动作字典下标。最高一位记录该步是否强制。
struct Hop {
    back: u32,
    code: u32,
}
impl Hop {
    fn forced(&self) -> bool {
        self.code & 0x8000_0000 != 0
    }
    fn frame(&self) -> usize {
        (self.code & 0x7fff_ffff) as usize
    }
    fn parent(&self, id: i64, m: &Inner) -> i64 {
        if self.back != 0 {
            id - i64::from(self.back)
        } else {
            m.far_parents[&id]
        }
    }
}
struct Raw {
    encoded: Vec<u8>,
    decoded: OnceCell<Arc<Frame>>,
}
impl Raw {
    fn frame(&self) -> Result<Arc<Frame>> {
        if let Some(f) = self.decoded.get() {
            return Ok(Arc::clone(f));
        }
        let f = Arc::new(codec::decode(&self.encoded)?);
        let _ = self.decoded.set(Arc::clone(&f));
        Ok(f)
    }
}

/// 父链与拓扑按固定页扩展。跨过整页只新增一页，不搬移已保存的数百万条记录。
const PAGE_SHIFT: usize = 14;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
struct Pages<T> {
    pages: Vec<Vec<T>>,
    len: usize,
}
impl<T> Default for Pages<T> {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            len: 0,
        }
    }
}
impl<T> Pages<T> {
    fn len(&self) -> usize {
        self.len
    }
    fn capacity(&self) -> usize {
        self.pages.len() * PAGE_SIZE
    }
    fn push(&mut self, item: T) {
        if self.len.is_multiple_of(PAGE_SIZE) {
            self.pages.push(Vec::with_capacity(PAGE_SIZE));
        }
        self.pages.last_mut().unwrap().push(item);
        self.len += 1;
    }
    fn get(&self, i: usize) -> Option<&T> {
        self.pages.get(i >> PAGE_SHIFT)?.get(i & (PAGE_SIZE - 1))
    }
    fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.pages
            .get_mut(i >> PAGE_SHIFT)?
            .get_mut(i & (PAGE_SIZE - 1))
    }
    fn into_values(self) -> impl Iterator<Item = T> {
        self.pages.into_iter().flatten()
    }
}

#[derive(Default)]
struct Inner {
    first: NodeId,
    aux: secondary::Lookup,
    picked: rustc_hash::FxHashSet<(i64, usize)>,
    alternatives: bool,
    // 已经交给写入线程的票号边界。尚未交出的待办若在同批被领取，不会落库。
    issued: u64,
    jobs: VecDeque<Ticket>,
    claimed: Map<NodeId, (u64, u64, i64)>,
    history: Pages<Hop>,
    marks: Option<Pages<topology::Mark>>,
    far_parents: Map<i64, i64>,
    frames: Vec<Raw>,
    frame_bytes: usize,
    cursor_bytes: usize,
    batch: Batch,
    tt: Map<[u8; 32], Representative>,
    previous: Map<NodeId, Representative>,
    callbacks: Vec<Callback>,
    rejects: [u64; 4],
    floor: NodeId,
    reads: u64,
}

pub(super) struct Memory(RefCell<Inner>);
fn prefer_recent(tick: u64, length: usize, first: u64, last: u64) -> bool {
    length > 1 && !tick.is_multiple_of(4) && last <= first.saturating_add(6)
}
impl Memory {
    pub fn new(db: &Connection, s: &Stats) -> Result<Self> {
        let first = NodeId::try_from(s.nodes)?;
        let mut m = Inner {
            first,
            issued: s.ticket,
            floor: first,
            batch: Batch {
                first,
                ..Default::default()
            },
            ..Default::default()
        };
        m.alternatives = s.expanded_alternatives > 0;
        if s.ahead > 0 {
            let mut q = db.prepare("SELECT parent,slot FROM picked")?;
            let mut rows = q.query([])?;
            while let Some(row) = rows.next()? {
                m.picked.insert((row.get(0)?, row.get(1)?));
            }
            if m.picked.len() as u64 != s.ahead {
                return Err("接管动作记录与计数不符".into());
            }
        }
        let pending = if s.focus.is_some() {
            "SELECT j.node,j.ticket,n.raw_depth,n.decision_depth,n.scene,j.emitted,j.cursor
             FROM active_jobs a JOIN jobs j ON a.node=j.node JOIN nodes n ON n.id=j.node
             WHERE a.error IS NULL ORDER BY a.ticket"
        } else {
            "SELECT j.node,j.ticket,n.raw_depth,n.decision_depth,n.scene,j.emitted,j.cursor
             FROM jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket"
        };
        let mut q = db.prepare(pending)?;
        let mut it = q.query([])?;
        while let Some(row) = it.next()? {
            let id = row.get(0)?;
            let bytes: Option<Vec<u8>> = row.get(6)?;
            let emitted: usize = row.get(5)?;
            m.cursor_bytes += bytes.as_ref().map_or(0, Vec::len);
            m.jobs.push_back(Ticket {
                node: id,
                ticket: row.get(1)?,
                depth: row.get(2)?,
                decisions: row.get(3)?,
                scene: row.get(4)?,
                emitted,
                cursor: bytes.map(Arc::new),
            });
        }
        if m.jobs.len() as u64 != s.available() {
            return Err("内存待办和提交计数不一致".into());
        }
        if first == 1 && s.graph.is_some() {
            if s.focus.is_none() && s.pending == 1 {
                m.marks = Some(topology::root())
            }
            let mut init = db.prepare("SELECT node,digest FROM tt")?;
            let mut rows = init.query([])?;
            while let Some(row) = rows.next()? {
                let root = Representative::new(row.get(0)?, None, &mut m.callbacks);
                m.tt.insert(row.get(1)?, root);
            }
            m.floor = 0;
            m.aux.warm(db)?;
        }
        Ok(Self(RefCell::new(m)))
    }
    pub fn seed(
        &self,
        db: &Connection,
        cache: &mut store::WriteCache<'_>,
        s: &Stats,
    ) -> Result<()> {
        let max: i64 = db.query_row("SELECT coalesce(max(id),0) FROM views", [], |r| r.get(0))?;
        if max as u64 != s.scenes {
            return Err("场面编号不连续".into());
        }
        if s.scenes <= 2048 {
            let mut q = db.prepare("SELECT id,body,ends FROM views")?;
            let mut rows = q.query([])?;
            while let Some(row) = rows.next()? {
                let v: Scene = serde_json::from_slice(&row.get::<_, Vec<u8>>(1)?)?;
                cache.remember_view(&v, row.get(0)?, row.get::<_, u64>(2)? != 0);
            }
        }
        Ok(())
    }
    pub fn find_view(
        &self,
        db: &Connection,
        s: &mut Stats,
        v: &Scene,
        id: i64,
        at: Option<usize>,
    ) -> Result<(i64, bool)> {
        let mut m = self.0.borrow_mut();
        if m.first > 1
            && let Some((key, end)) = db
                .prepare_cached("SELECT id,ends!=0 FROM views WHERE body=?1")?
                .query_row([serde_json::to_vec(v)?], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?
        {
            return Ok((key, end));
        }
        s.scenes += 1;
        let key = i64::try_from(s.scenes)?;
        m.batch.views.push((key, v.clone(), id, at));
        Ok((key, false))
    }
    pub fn record(
        &self,
        id: NodeId,
        node: Arrival,
        data: Vec<u8>,
        alt: Option<Vec<u8>>,
    ) -> Result<()> {
        let mut m = self.0.borrow_mut();
        if id != m.first + m.history.len() as i64 || node.edge.parent >= id {
            return Err("写入节点次序错误".into());
        }
        let frame = if data.first() == Some(&0) && data.len() == 9 {
            let source = i64::from_le_bytes(data[1..].try_into()?);
            let i = usize::try_from(source - m.first)?;
            m.history.get(i).ok_or("帧引用越界")?.frame() as u32
        } else {
            let pos = u32::try_from(m.frames.len())?;
            m.frame_bytes += data.len();
            m.frames.push(Raw {
                encoded: data.clone(),
                decoded: OnceCell::new(),
            });
            pos
        };
        let back = u32::try_from(id - node.edge.parent).unwrap_or(0);
        if back == 0 {
            m.far_parents.insert(id, node.edge.parent);
        }
        if frame > 0x7fff_ffff {
            return Err("本段回答字典过大".into());
        }
        m.history.push(Hop {
            back,
            code: frame | (u32::from(node.edge.forced) << 31),
        });
        m.batch.rows.push(Row { node, data, alt });
        Ok(())
    }
    pub fn contains(&self, id: i64) -> bool {
        let m = self.0.borrow();
        id >= m.first && id - m.first < m.history.len() as i64
    }
    /// 只预览领取顺序，不推进票号或取走游标。真正领取时仍核对节点与作用域。
    pub fn next_menus(&self, n: usize, tick: u64, mut see: impl FnMut(NodeId)) {
        let m = self.0.borrow();
        let mut front = 0;
        let mut back = m.jobs.len();
        for offset in 0..n.min(back) {
            let fresh = prefer_recent(
                tick + offset as u64,
                back - front,
                m.jobs[front].decisions,
                m.jobs[back - 1].decisions,
            );
            let slot = if fresh {
                back -= 1;
                back
            } else {
                front += 1;
                front - 1
            };
            let ticket = &m.jobs[slot];
            if ticket.cursor.is_none() && ticket.emitted == 0 {
                see(ticket.node);
            }
        }
    }
    pub fn oldest(&self, n: usize) -> Vec<NodeId> {
        let m = self.0.borrow();
        m.jobs.iter().take(n).map(|j| j.node).collect()
    }
    pub fn parent(&self, id: i64) -> Option<(NodeId, bool)> {
        let m = self.0.borrow();
        m.history
            .get(usize::try_from(id - m.first).ok()?)
            .map(|h| (h.parent(id, &m), h.forced()))
    }
    pub fn hop(&self, id: i64) -> Result<Option<(i64, bool, Arc<Frame>)>> {
        let mut m = self.0.borrow_mut();
        if id < m.first {
            return Ok(None);
        }
        m.reads += 1;
        let h = m
            .history
            .get((id - m.first) as usize)
            .ok_or("找不到内存节点")?;
        Ok(Some((
            h.parent(id, &m),
            h.forced(),
            m.frames[h.frame()].frame()?,
        )))
    }
    pub fn picked(&self, parent: i64, slot: usize) -> bool {
        self.0.borrow().picked.contains(&(parent, slot))
    }
    pub fn consume(&self, parent: i64, slot: usize) -> bool {
        let mut m = self.0.borrow_mut();
        if !m.picked.remove(&(parent, slot)) {
            return false;
        }
        m.batch.ops.push(secondary::Op::Consume(parent, slot));
        true
    }
    pub fn expanded(&self, db: &Connection, parent: i64, raw: usize) -> Result<bool> {
        let m = self.0.borrow();
        if !m.alternatives || parent >= m.first {
            return Ok(false);
        }
        Ok(db
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM nodes WHERE parent=?1 AND slot=?2)")?
            .query_row([parent, super::focus::EXTRA + raw as i64], |r| r.get(0))?)
    }
    pub fn close(&self, id: i64, width: usize) -> Result<()> {
        let mut m = self.0.borrow_mut();
        let b = &mut m.batch;
        if id >= b.first {
            let node = &mut b.rows[(id - b.first) as usize].node;
            if node.kind != "wait" || node.width.replace(width).is_some() {
                return Err(format!("节点 {id} 被重复封口").into());
            }
        } else {
            b.closed.push((id, width));
        }
        Ok(())
    }
    pub fn moment(&self, id: i64, at: usize, scene: i64) {
        self.0.borrow_mut().batch.moments.push((id, at, scene));
    }
    pub fn link(&self, id: i64, target: i64, why: &'static str) -> Result<()> {
        let mut m = self.0.borrow_mut();
        let b = &mut m.batch;
        let next = b.first + b.rows.len() as i64 - 1;
        let node = b.rows.last_mut().ok_or("缺少合流节点")?;
        if id != next || target >= id || node.node.width.is_some() || node.node.kind != "wait" {
            return Err("合流入口不合法".into());
        }
        node.node.kind = "link";
        b.redirects.push((id, target, why));
        Ok(())
    }
    pub fn index(&self, id: i64, k: &[u8; 32], evidence: Option<Evidence>) {
        let mut m = self.0.borrow_mut();
        let item = Representative::new(id, evidence, &mut m.callbacks);
        if let Some(old) = m.tt.insert(*k, item) {
            m.previous.insert(id, old);
        }
        m.batch.tt.push((id, *k));
    }
    pub fn likely(&self, k: &[u8; 32], strict: u32, selection: u32) -> Option<NodeId> {
        let m = self.0.borrow();
        let mut hit = m.tt.get(k)?;
        for _ in 0..8 {
            if hit.matches_strict(strict, selection) {
                return Some(hit.node);
            }
            hit = m.previous.get(&hit.node)?;
        }
        None
    }
    pub fn candidates(
        &self,
        k: &[u8; 32],
        out: &mut [Option<i64>; 8],
        e: Option<&Evidence>,
    ) -> (usize, i64) {
        let mut m = self.0.borrow_mut();
        let mut cursor = m.tt.get(k).copied();
        let mut count = 0;
        while let Some(hit) = cursor {
            if let Some(why) = hit.reject(e, &m.callbacks) {
                m.rejects[why] += 1;
            } else {
                out[count] = Some(hit.node);
            }
            count += 1;
            if count == out.len() {
                break;
            }
            cursor = m.previous.get(&hit.node).copied();
        }
        (count, m.floor)
    }
    pub fn enqueue(
        &self,
        s: &mut Stats,
        id: i64,
        page: Option<&Page>,
        err: Option<&str>,
    ) -> Result<()> {
        let _span = profile::span("queue_stage");
        let mut m = self.0.borrow_mut();
        s.ticket = s.ticket.checked_add(1).ok_or("票号溢出")?;
        let (depth, decisions, scene) = if id >= m.batch.first {
            let r = &m.batch.rows[(id - m.batch.first) as usize];
            (r.node.edge.depth, r.node.edge.decisions, r.node.scene)
        } else {
            *m.claimed.get(&id).ok_or("缺少原始菜单记录")?
        };
        let job = Ticket {
            node: id,
            ticket: s.ticket,
            depth,
            decisions,
            scene,
            emitted: page.map_or(0, |p| p.emitted),
            cursor: page.map(serde_json::to_vec).transpose()?.map(Arc::new),
        };
        if let Some(msg) = err {
            m.batch.blocked.push((job, msg.to_owned()));
            s.blocked += 1;
            if let Some(f) = &mut s.focus {
                f.blocked += 1;
            }
        } else {
            m.cursor_bytes += job.bytes().map_or(0, <[u8]>::len);
            m.jobs.push_back(job);
            s.pending += 1;
            if let Some(f) = &mut s.focus {
                f.pending += 1;
            }
        }
        Ok(())
    }
    pub fn take(&self, s: &mut Stats) -> Result<Job> {
        let _span = profile::span("queue_choose");
        let mut m = self.0.borrow_mut();
        let fresh = m.jobs.len() > 1
            && prefer_recent(
                s.dispatches,
                m.jobs.len(),
                m.jobs.front().unwrap().decisions,
                m.jobs.back().unwrap().decisions,
            );
        let item = if fresh {
            m.jobs.pop_back()
        } else {
            m.jobs.pop_front()
        }
        .ok_or("内存队列缺少任务")?;
        if item.ticket <= m.issued {
            m.batch.remove.push(item.node);
        } else {
            s.local_jobs += 1;
        }
        m.cursor_bytes -= item.bytes().map_or(0, <[u8]>::len);
        if item.node < m.batch.first {
            m.claimed
                .insert(item.node, (item.depth, item.decisions, item.scene));
        }
        s.dispatches += 1;
        s.pending -= 1;
        if let Some(f) = &mut s.focus {
            f.pending -= 1;
        }
        Ok(Job {
            id: item.node,
            depth: item.depth,
            decisions: item.decisions,
            scene: item.scene,
            page: item.page()?,
        })
    }
    pub fn visits(&self, counts: Map<i64, store::Visits>) {
        self.0.borrow_mut().batch.visits = counts;
    }
    fn batch(&self, p: &Progress) -> Result<Batch> {
        let mut m = self.0.borrow_mut();
        if m.jobs.len() as u64 != p.total.available()
            || m.first + m.history.len() as i64 != p.total.nodes as i64
        {
            return Err("内存图与队列计数不一致".into());
        }
        let mut b = std::mem::replace(
            &mut m.batch,
            Batch {
                first: p.total.nodes as i64,
                ..Default::default()
            },
        );
        b.focused = p.total.focus.is_some();
        b.queued = m
            .jobs
            .iter()
            .rev()
            .take_while(|j| j.ticket > m.issued)
            .cloned()
            .collect();
        m.issued = p.total.ticket;
        m.claimed.clear();
        if let Some(marks) = &mut m.marks
            && topology::append(marks, &b).is_none()
        {
            m.marks = None;
        }
        b.timing = profile::take_batch(p)?;
        b.progress = serde_json::to_string(p)?;
        Ok(b)
    }
    pub fn size(&self, extra: usize) -> u64 {
        let m = self.0.borrow();
        (extra
            + m.aux.bytes
            + m.picked.capacity() * 20
            + m.history.capacity() * std::mem::size_of::<Hop>()
            + m.marks
                .as_ref()
                .map_or(0, |v| v.capacity() * std::mem::size_of::<topology::Mark>())
            + m.frames.capacity() * std::mem::size_of::<Raw>()
            + m.frame_bytes
            + m.jobs.capacity() * std::mem::size_of::<Ticket>()
            + m.cursor_bytes
            + m.tt.capacity() * 64
            + m.previous.capacity() * 40
            + m.callbacks.capacity() * std::mem::size_of::<Callback>()) as u64
    }
    pub fn rejections(&self) -> [u64; 4] {
        self.0.borrow().rejects
    }
    pub fn reads(&self) -> u64 {
        self.0.borrow().reads
    }
    pub fn index_bytes(&self) -> u64 {
        let m = self.0.borrow();
        (m.tt.len() * 64
            + m.previous.len() * 40
            + m.callbacks.len() * std::mem::size_of::<Callback>()) as u64
    }
    pub fn rotate_index(&self) {
        let mut m = self.0.borrow_mut();
        m.floor = m.first + m.history.len() as i64;
        m.tt.clear();
        m.previous.clear();
        m.callbacks.clear();
    }
    pub fn rotate(&self, keep_index: bool) {
        let mut m = self.0.borrow_mut();
        let first = m.batch.first;
        let mut next = Inner {
            first,
            floor: first,
            issued: m.issued,
            reads: m.reads,
            rejects: m.rejects,
            cursor_bytes: m.cursor_bytes,
            jobs: std::mem::take(&mut m.jobs),
            picked: std::mem::take(&mut m.picked),
            alternatives: m.alternatives,
            batch: Batch {
                first,
                ..Default::default()
            },
            ..Default::default()
        };
        if keep_index {
            next.floor = m.floor;
            next.tt = std::mem::take(&mut m.tt);
            next.previous = std::mem::take(&mut m.previous);
            next.callbacks = std::mem::take(&mut m.callbacks);
        }
        *m = next;
    }
    pub fn release_topology(&self) -> bool {
        self.0.borrow_mut().marks.take().is_some()
    }
    pub fn clear(&self) {
        *self.0.borrow_mut() = Inner::default();
    }
}
