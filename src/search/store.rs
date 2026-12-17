use super::memory::{Arrival as Record, Memory};
use super::view::Changes;
use super::{APPLICATION_ID, FORMAT, NodeId, Progress, Result, Scene, Stats, page::Page, profile};
use crate::{Answer, Checkpoint, Environment, Frame, State, Stop, state::guarded};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;
use std::{path::Path, time::Duration};

pub(super) fn open(dir: &Path, create: bool, read_only: bool) -> Result<Connection> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else if create {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let c = Connection::open_with_flags(dir.join("search.sqlite3"), flags)?;
    c.busy_timeout(Duration::from_secs(4))?;
    // 节点、队列、置换表和菜单在同一轮交替使用，避免挤出仍在使用的语句。
    c.set_prepared_statement_cache_capacity(64);
    if !create {
        let id: i64 = c.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if id != APPLICATION_ID || v != FORMAT {
            return Err("目录中的搜索库格式不匹配，请新建搜索".into());
        }
    }
    if !read_only {
        // WAL 启用前配置页大小。
        if create {
            c.execute_batch("PRAGMA page_size=16384;")?;
        }
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            PRAGMA foreign_keys=ON; PRAGMA wal_autocheckpoint=1024; PRAGMA cache_size=-16384;",
        )?;
    } else {
        c.execute_batch("PRAGMA query_only=ON; PRAGMA cache_size=-4096;")?;
    }
    Ok(c)
}

const SCHEMA:&str="
CREATE TABLE session(id INTEGER PRIMARY KEY CHECK(id=1),root BLOB NOT NULL,progress TEXT NOT NULL);
CREATE TABLE views(id INTEGER PRIMARY KEY, body BLOB UNIQUE NOT NULL, first_node INTEGER NOT NULL, first_at INTEGER, visits INTEGER NOT NULL, ends INTEGER NOT NULL, first_end INTEGER);
CREATE INDEX views_end ON views(first_end) WHERE first_end IS NOT NULL;
CREATE TABLE nodes(
 id INTEGER PRIMARY KEY,parent INTEGER REFERENCES nodes(id),slot INTEGER,
 raw_depth INTEGER NOT NULL, decision_depth INTEGER NOT NULL,
 actor INTEGER, forced INTEGER NOT NULL, kind TEXT NOT NULL, seat INTEGER, prompt TEXT,
 scene INTEGER NOT NULL REFERENCES views(id), frame BLOB, width INTEGER,
 UNIQUE(parent,slot), CHECK(parent<id OR (id=0 AND parent IS NULL)),
 CHECK(slot>=0 OR id=0), CHECK(width IS NULL OR width>0)
);
CREATE INDEX nodes_scene_block ON nodes(id >> 13,scene);
CREATE INDEX nodes_end ON nodes(id) WHERE kind!='wait';
CREATE TABLE moments(node INTEGER NOT NULL REFERENCES nodes(id),at INTEGER NOT NULL,
 scene INTEGER NOT NULL REFERENCES views(id),PRIMARY KEY(node,at)) WITHOUT ROWID;
CREATE INDEX moments_scene ON moments(scene,node,at);
CREATE TABLE jobs(node INTEGER PRIMARY KEY REFERENCES nodes(id),ticket INTEGER NOT NULL,
 emitted INTEGER NOT NULL, cursor BLOB, error TEXT);
CREATE UNIQUE INDEX schedule ON jobs(ticket) WHERE error IS NULL;
CREATE INDEX blocked ON jobs(node) WHERE error IS NOT NULL;
";

pub(super) fn initialize(
    c: &Connection,
    root: &State,
    importing: bool,
    graph: Option<super::GraphOptions>,
    rules: super::Rules,
) -> Result<()> {
    let mut p = Progress::new(root);
    p.total.rules = rules;
    p.total.rules.sensitivity = None;
    if let Some(g) = graph {
        p.total.rules.placement = Some(g.zones);
    } else if p.total.rules.local_choices {
        p.total.rules.placement.get_or_insert_with(Default::default);
        p.total.tree_sensitivity = Some(super::graph::policy::Sensitivity::inspect(root));
    }
    p.total.rules.keep_order = graph.map(|g| g.order);
    p.total.rules.inspect(root);
    let tx = c.unchecked_transaction()?;
    tx.execute_batch(&format!(
        "PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version={FORMAT};"
    ))?;
    tx.execute_batch(SCHEMA)?;
    tx.execute_batch(super::rules::SCHEMA)?;
    let origin = serde_json::to_vec(&root.checkpoint())?;
    tx.execute(
        "INSERT INTO session(id, root, progress) VALUES(1, ?1, '')",
        [origin],
    )?;
    let view = Scene::read(root.engine());
    let arrival = super::rules::line::evaluate(&tx, &mut p.total, root, None, None)?;
    insert_node(
        &tx,
        &mut p.total,
        root,
        &view,
        None,
        None,
        arrival.cut.is_some(),
    )?;
    let root_cut = arrival.cut.is_some();
    super::rules::line::record(&tx, &mut p.total, root, 0, arrival, None)?;
    if let Some(options) = graph {
        p.total.graph = Some(super::graph::initialize(
            &tx,
            root,
            options,
            &p.total.rules,
        )?);
    }
    if root_cut {
        p.run.status = "scope_complete".into();
        p.run.reason = "root_constraint".into();
    } else if root.prompt().is_some() {
        enqueue(&tx, &mut p.total, 0, None, None)?;
    } else {
        p.run.status = if p.total.scoped() {
            "scope_complete"
        } else {
            "complete"
        }
        .into();
        p.run.reason = "root_boundary".into();
    }
    if importing {
        p.run.status = "importing".into();
        p.run.reason = "awaiting_prefixes".into();
    }
    save_progress(&tx, &p)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn root(c: &Connection, env: &Environment) -> Result<State> {
    let buf: Vec<u8> = c.query_row("SELECT root FROM session WHERE id=1", [], |r| r.get(0))?;
    let cp: Checkpoint = serde_json::from_slice(&buf)?;
    Ok(env.restore(&cp)?)
}
pub(super) fn progress(c: &Connection) -> Result<Progress> {
    let s: String = c.query_row("SELECT progress FROM session WHERE id=1", [], |r| r.get(0))?;
    let mut p: Progress = serde_json::from_str(&s)?;
    if p.total.rules.local_choices {
        let sensitivity = p
            .total
            .graph
            .as_ref()
            .map(|g| &g.sensitivity)
            .or(p.total.tree_sensitivity.as_ref());
        p.total.rules.sensitivity = sensitivity.cloned().map(std::sync::Arc::new);
    }
    Ok(p)
}
pub(super) fn save_progress(c: &Connection, p: &Progress) -> Result<()> {
    let _span = profile::span("progress_write");
    let changed = c.execute(
        "UPDATE session SET progress=?1 WHERE id=1",
        [serde_json::to_string(p)?],
    )?;
    if changed != 1 {
        return Err("进度记录不存在".into());
    }
    Ok(())
}
pub(super) fn bytes(c: &Connection) -> Result<u64> {
    let size: u64 = c.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let pages: u64 = c.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    Ok(size * pages)
}

fn scene(
    c: &Connection,
    s: &mut Stats,
    id: NodeId,
    at: Option<usize>,
    view: &Scene,
    end: bool,
    mut cache: Option<&mut WriteCache>,
) -> Result<i64> {
    let _span = profile::span("scene_store");
    if let Some(batch) = cache.as_deref_mut()
        && batch.view_limit != 0
        && let Some((key, known_end)) = batch.views.get_mut(view)
    {
        s.scene_cache_hits += 1;
        let pending = batch.visits.entry(*key).or_default();
        if pending.visits != 0 {
            s.scene_updates_saved += 1;
        }
        pending.visits += 1;
        if end {
            pending.ends += 1;
            if !*known_end {
                pending.first = Some(id);
                *known_end = true;
                s.end_scenes += 1;
            }
        }
        return Ok(*key);
    }
    if let Some(batch) = cache.as_deref_mut()
        && let Some(ram) = batch.memory
    {
        let (key, existing) = ram.find_view(c, s, view, id, at)?;
        let v = batch.visits.entry(key).or_default();
        v.visits += 1;
        if end {
            v.ends += 1;
            if !existing {
                s.end_scenes += 1;
                v.first = Some(id);
            }
        }
        batch.remember_view(view, key, existing || end);
        return Ok(key);
    }
    let data = serde_json::to_vec(view)?;
    let (key,hits,ends):(i64,u64,u64)=c.prepare_cached(
        "INSERT INTO views(body,first_node,first_at,visits,ends,first_end) VALUES(?1,?2,?3,1,?4,?5)
        ON CONFLICT(body) DO UPDATE SET visits=visits+1,ends=ends+excluded.ends,
          first_end=COALESCE(first_end,excluded.first_end)
        RETURNING id,visits,ends")?.query_row(params![data,id,at,end,end.then_some(id)],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if hits == 1 {
        s.scenes += 1;
    }
    if end && ends == 1 {
        s.end_scenes += 1;
    }
    if let Some(batch) = cache
        && batch.view_limit != 0
        && batch.view_bytes < batch.view_limit
    {
        batch.remember_view(view, key, ends != 0);
    }
    Ok(key)
}

pub(super) fn moments(
    c: &Connection,
    s: &mut Stats,
    id: NodeId,
    moments: Vec<(usize, Scene)>,
    mut cache: Option<&mut WriteCache>,
) -> Result<()> {
    let _span = (!moments.is_empty()).then(|| profile::span("moment_store"));
    for (at, view) in moments {
        let key = scene(c, s, id, Some(at), &view, false, cache.as_deref_mut())?;
        if let Some(ram) = cache.as_ref().and_then(|b| b.memory) {
            ram.moment(id, at, key);
        } else {
            c.prepare_cached("INSERT INTO moments VALUES(?1,?2,?3)")?
                .execute(params![id, at, key])?;
        }
        s.midpoints += 1;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Visits {
    pub visits: u64,
    pub ends: u64,
    pub first: Option<i64>,
}
const INSERT_NODE:&str="INSERT INTO nodes(id,parent,slot,raw_depth,decision_depth,actor,forced,kind,seat,prompt,scene,frame)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)";
const INSERT_PASS:&str="INSERT INTO nodes(id,parent,slot,raw_depth,decision_depth,actor,forced,kind,seat,prompt,scene,frame,width)
        VALUES(?1,?2,0,?3,?4,?5,1,'wait',?6,'SelectChain',?7,?8,1)";
const CLOSE_MENU: &str = "UPDATE nodes SET width=?2 WHERE id=?1 AND width IS NULL AND kind='wait'";

pub(super) struct WriteCache<'db> {
    pub memory: Option<&'db Memory>,
    insert: rusqlite::Statement<'db>,
    pass: rusqlite::Statement<'db>,
    close: rusqlite::Statement<'db>,
    ids: HashMap<Vec<u8>, NodeId>,
    used: usize,
    limit: usize,
    scenes: HashMap<NodeId, i64>,
    visits: HashMap<i64, Visits>,
    views: HashMap<Scene, (i64, bool)>,
    view_limit: usize,
    view_bytes: usize,
}

impl<'db> WriteCache<'db> {
    pub fn remember_view(&mut self, view: &Scene, key: i64, end: bool) {
        self.view_bytes += std::mem::size_of::<Scene>()
            + 64
            + std::mem::size_of_val(&view.cards[..])
            + std::mem::size_of_val(&view.chain[..])
            + std::mem::size_of_val(&view.overlay[..])
            + std::mem::size_of_val(&view.counters[..]);
        self.views.insert(view.clone(), (key, end));
    }
    pub fn bytes(&self) -> usize {
        self.view_bytes + self.used
    }
    pub fn open(c: &'db Connection, memory_mb: u64) -> Result<Self> {
        Ok(Self {
            memory: None,
            insert: c.prepare(INSERT_NODE)?,
            pass: c.prepare(INSERT_PASS)?,
            close: c.prepare(CLOSE_MENU)?,
            ids: HashMap::default(),
            scenes: HashMap::default(),
            visits: HashMap::default(),
            views: HashMap::default(),
            view_limit: 0,
            view_bytes: 0,
            used: 0,
            limit: (memory_mb.min(512) as usize) * 16384,
        })
    }

    pub fn remember(&mut self, id: NodeId, scene: i64) {
        self.scenes.insert(id, scene);
    }
    pub fn scene(&self, id: NodeId) -> Result<i64> {
        self.scenes
            .get(&id)
            .copied()
            .ok_or_else(|| "本批待办缺少场面引用".into())
    }
    pub fn enable_views(&mut self, mb: u64) {
        self.view_limit = mb.min(128) as usize * 1048576;
    }

    /// 同一小批内连续放行时，按实际场面汇总访问次数。所有路径节点仍逐条落库。
    pub fn flush(&mut self, c: &Connection) -> Result<()> {
        if let Some(ram) = self.memory {
            ram.visits(std::mem::take(&mut self.visits));
            self.scenes.clear();
            return Ok(());
        }
        let mut q = c.prepare_cached("UPDATE views SET visits=visits+?2 WHERE id=?1")?;
        let mut ends=c.prepare_cached("UPDATE views SET visits=visits+?2,ends=ends+?3,first_end=coalesce(first_end,?4) WHERE id=?1")?;
        for (scene, count) in self.visits.drain() {
            let changed = if count.ends == 0 {
                q.execute(params![scene, count.visits])?
            } else {
                ends.execute(params![scene, count.visits, count.ends, count.first])?
            };
            if changed != 1 {
                return Err(format!("找不到计数对应的场面 {scene}").into());
            }
        }
        self.scenes.clear();
        // 批内不可清空，避免在更新 first_end 之前再次从数据库读取旧值。
        if self.view_limit != 0 && self.view_bytes >= self.view_limit {
            self.views.clear();
            self.view_bytes = 0;
        }
        Ok(())
    }

    // 相同的二进制帧只引用首次写入的原文，避免多级引用。
    fn pack(&mut self, id: NodeId, mut bytes: Vec<u8>, stats: &mut Stats) -> Vec<u8> {
        if let Some(&source) = self.ids.get(&bytes) {
            stats.frame_refs += 1;
            stats.frame_bytes_saved += (bytes.len() - 9) as u64;
            bytes.truncate(9);
            bytes[0] = 0;
            bytes[1..].copy_from_slice(&source.to_le_bytes());
            return bytes;
        }
        let size = bytes.len() + 64;
        if size <= self.limit {
            if self.used + size > self.limit {
                self.ids.clear();
                self.used = 0;
            }
            self.ids.insert(bytes.clone(), id);
            self.used += size;
        }
        bytes
    }
}

fn frame_bytes(c: &Connection, id: NodeId, buf: Vec<u8>) -> Result<Vec<u8>> {
    if super::codec::inline(&buf) {
        return Ok(buf);
    }
    if buf.len() == 9 && buf[0] == 0 {
        let source = NodeId::from_le_bytes(buf[1..].try_into()?);
        if source > 0 && source < id {
            let data: Vec<u8> = c
                .prepare_cached("SELECT frame FROM nodes WHERE id=?1")?
                .query_row([source], |r| r.get(0))?;
            if super::codec::inline(&data) {
                return Ok(data);
            }
        }
    }
    Err(format!("节点 {id} 的回答引用无效").into())
}

pub(super) fn decode_frame(c: &Connection, id: NodeId, buf: Vec<u8>) -> Result<Frame> {
    super::codec::decode(&frame_bytes(c, id, buf)?)
}

pub(super) fn read_frame(
    c: &Connection,
    id: NodeId,
    parent: NodeId,
    slot: i64,
    raw: Vec<u8>,
) -> Result<Frame> {
    if parent < 0 || parent >= id || slot < 0 {
        return Err(format!("节点 {id} 的父节点或动作下标无效").into());
    }
    decode_frame(c, id, raw)
}

#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub parent: NodeId,
    pub slot: usize,
    pub raw_slot: Option<usize>,
    pub forced: bool,
    pub depth: u64,
    pub decisions: u64,
}
fn insert_node(
    c: &Connection,
    s: &mut Stats,
    state: &State,
    view: &Scene,
    origin: Option<(Edge, &Scene, Option<Vec<u8>>)>,
    mut cache: Option<&mut WriteCache>,
    cut: bool,
) -> Result<NodeId> {
    let _span = profile::span("node_store");
    let (origin, encoded) =
        origin.map_or((None, None), |(e, scene, data)| (Some((e, scene)), data));
    let id = i64::try_from(s.nodes)?;
    let kind = if cut {
        "cut"
    } else {
        match state.stop() {
            Stop::TurnEnd { .. } => {
                s.turns += 1;
                "end"
            }
            Stop::Win { .. } => {
                s.wins += 1;
                "win"
            }
            Stop::Waiting | Stop::Paused if state.prompt().is_some() => "wait",
            _ => return Err("不能提交执行失败或没有待答提示的局面".into()),
        }
    };
    if can_shuffle(state) {
        s.excluded_hand_shuffles += 1;
    }
    // 空连锁和菜单点击经常完全不动牌面。相等时直接复用父节点的场面行，
    // 仍写本次回答、动作序号和消息。终止点另行维护 first_end 与 ends。
    let scene_id = match (origin, cache.as_deref_mut()) {
        (Some((edge, parent)), Some(batch)) if kind == "wait" && parent == view => {
            let key = *batch
                .scenes
                .get(&edge.parent)
                .ok_or("缺少当前父节点的场面")?;
            batch.visits.entry(key).or_default().visits += 1;
            key
        }
        (_, batch) => scene(c, s, id, None, view, matches!(kind, "end" | "win"), batch)?,
    };
    let (parent, slot, actor, forced, depth, decisions, frame) = if let Some((e, _)) = origin {
        let _encode = profile::span("frame_encode");
        let f = state.latest().ok_or("后继缺少内核回答")?;
        let actor = f.prompt.seat;
        let bytes = match encoded {
            Some(bytes) => bytes,
            None => super::codec::encode(f)?,
        };
        let bytes = match cache.as_deref_mut() {
            Some(dict) => {
                dict.remember(id, scene_id);
                dict.pack(id, bytes, s)
            }
            None => bytes,
        };
        s.edges += 1;
        s.by_seat[actor as usize] += 1;
        if e.forced && matches!(f.answer, Answer::Pass) {
            s.empty_chain_passes += 1;
        }
        if e.forced {
            s.forced += 1;
        } else {
            s.decision_edges += 1;
            s.decision_by_seat[actor as usize] += 1;
        }
        (
            Some(e.parent),
            Some(e.slot),
            Some(actor),
            e.forced,
            e.depth,
            e.decisions,
            Some(bytes),
        )
    } else {
        (None, None, None, false, 0, 0, None)
    };
    s.max_raw_depth = s.max_raw_depth.max(depth);
    s.max_decision_depth = s.max_decision_depth.max(decisions);
    if let Some(ram) = cache.as_ref().and_then(|c| c.memory)
        && let Some((edge, _)) = origin
    {
        let prompt = prompt_name(state);
        let alt = edge
            .raw_slot
            .is_none()
            .then(|| state.latest().unwrap().response.clone());
        ram.record(
            id,
            Record {
                edge,
                actor: actor.unwrap(),
                seat: state.prompt().map(|p| p.seat),
                prompt,
                kind,
                scene: scene_id,
                width: None,
            },
            frame.unwrap(),
            alt,
        )?;
        s.nodes += 1;
        return Ok(id);
    }
    let bind = params![
        id,
        parent,
        slot,
        depth,
        decisions,
        actor,
        forced,
        kind,
        state.prompt().map(|p| p.seat),
        state.prompt().map(|p| p.kind.as_str()),
        scene_id,
        frame,
    ];
    match cache {
        Some(batch) => batch.insert.execute(bind)?,
        None => c.prepare_cached(INSERT_NODE)?.execute(bind)?,
    };
    s.nodes += 1;
    if s.focus.is_some() {
        c.prepare_cached("INSERT INTO active_nodes VALUES(?1)")?
            .execute([id])?;
    }
    if let Some((e, _)) = origin
        && e.raw_slot != Some(e.slot)
    {
        let response = e
            .raw_slot
            .is_none()
            .then(|| &state.latest().expect("已写入回答").response);
        c.prepare_cached("INSERT INTO choice_map VALUES(?1,?2,?3)")?
            .execute(params![id, e.raw_slot, response])?;
    }
    Ok(id)
}

pub(super) fn closed(
    c: &Connection,
    s: &mut Stats,
    id: NodeId,
    width: usize,
    seat: u8,
    cache: Option<&mut WriteCache>,
) -> Result<()> {
    let _span = profile::span("menu_close");
    if width == 0 {
        return Err("待答节点无合法回答，不能标记为完成".into());
    }
    let changed = match cache {
        Some(batch) if batch.memory.is_some() => {
            batch.memory.unwrap().close(id, width)?;
            1
        }
        Some(batch) => batch.close.execute(params![id, width])?,
        None => c.prepare_cached(CLOSE_MENU)?.execute(params![id, width])?,
    };
    if changed != 1 {
        return Err(format!("节点 {id} 已关闭或不存在").into());
    }
    s.closed += 1;
    s.max_width = s.max_width.max(width as u64);
    s.width_lower_bound = s.width_lower_bound.max(s.max_width);
    if width > 1 {
        s.forks += 1;
        s.forks_by_seat[seat as usize] += 1;
    }
    Ok(())
}

pub(super) fn enqueue(
    c: &Connection,
    s: &mut Stats,
    id: NodeId,
    page: Option<&Page>,
    error: Option<&str>,
) -> Result<()> {
    let _span = profile::span("queue_write");
    s.ticket = s.ticket.checked_add(1).ok_or("调度序号溢出")?;
    let offset = page.map_or(0, |p| p.emitted);
    let buf = page.map(serde_json::to_vec).transpose()?;
    c.prepare_cached("INSERT INTO jobs(node,ticket,emitted,cursor,error) VALUES(?1,?2,?3,?4,?5)")?
        .execute(params![id, s.ticket, offset, buf, error])?;
    if let Some(f) = &mut s.focus {
        c.prepare_cached("INSERT INTO active_jobs VALUES(?1,?2,?3)")?
            .execute(params![id, s.ticket, error])?;
        if error.is_some() {
            f.blocked += 1;
        } else {
            f.pending += 1;
        }
    }
    if error.is_some() {
        s.blocked += 1;
    } else {
        s.pending += 1;
    }
    Ok(())
}
pub(super) struct Job {
    pub id: NodeId,
    pub scene: i64,
    pub depth: u64,
    pub decisions: u64,
    pub page: Page,
}

fn dequeue(c: &Connection, s: &mut Stats, prefer_root: bool, force_oldest: bool) -> Result<Job> {
    let _span = profile::span("queue_read");
    // 至少每四次从队首取一次。短距离优先刚创建的子树，避免整层快照同时驻留。
    let oldest:(i64,u64,u64,i64)=c.prepare_cached(if s.focus.is_some(){
        "SELECT j.node,n.raw_depth,n.decision_depth,n.scene FROM active_jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket LIMIT 1"
    }else{
        "SELECT j.node,n.raw_depth,n.decision_depth,n.scene FROM jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket LIMIT 1"})?
        .query_row([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let mut job = oldest;
    if prefer_root && let Some(f)=&s.focus && let Some(root)=c.prepare_cached(
        "SELECT n.id,n.raw_depth,n.decision_depth,n.scene FROM active_jobs j JOIN nodes n ON n.id=j.node WHERE j.node=?1 AND j.error IS NULL")?
        .query_row([f.root],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?{
        job=root;
    } else if !force_oldest && s.available() > 1 && !s.dispatches.is_multiple_of(4) {
        let new:(i64,u64,u64,i64)=c.prepare_cached(if s.focus.is_some(){
            "SELECT j.node,n.raw_depth,n.decision_depth,n.scene FROM active_jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket DESC LIMIT 1"
        }else{
            "SELECT j.node,n.raw_depth,n.decision_depth,n.scene FROM jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket DESC LIMIT 1"})?
            .query_row([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        if new.2 <= oldest.2.saturating_add(6) {
            job = new;
        }
    }
    let (id, depth, decisions, scene) = job;
    if let Some(f) = &mut s.focus {
        if c.prepare_cached("DELETE FROM active_jobs WHERE node=?1")?
            .execute([id])?
            != 1
        {
            return Err("当前入口待办丢失".into());
        }
        f.pending -= 1;
    }
    let (offset, bytes): (usize, Option<Vec<u8>>) = c
        .prepare_cached("DELETE FROM jobs WHERE node=?1 RETURNING emitted,cursor")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let page = Page::from_cursor(bytes.as_deref(), offset)?;
    s.pending -= 1;
    s.dispatches += 1;
    Ok(Job {
        id,
        scene,
        depth,
        decisions,
        page,
    })
}

struct Queued {
    id: NodeId,
    ticket: u64,
    depth: u64,
    decisions: u64,
    scene: i64,
    page: Option<Box<Page>>,
}

/// 当前事务中新产生、尚未点过的待办。所有票号均晚于磁盘队列。
/// 同批即被领取的任务不再经历 SQL 插入、读取和删除，提交前只写剩余项。
#[derive(Default)]
pub(super) struct Frontier {
    tail: std::collections::VecDeque<Queued>,
    oldest_decisions: Option<u64>,
}
impl Frontier {
    pub fn push(
        &mut self,
        s: &mut Stats,
        id: NodeId,
        depth: u64,
        decisions: u64,
        scene: i64,
        page: Option<Box<Page>>,
    ) -> Result<()> {
        let _span = profile::span("queue_stage");
        s.ticket = s.ticket.checked_add(1).ok_or("调度序号溢出")?;
        self.tail.push_back(Queued {
            id,
            ticket: s.ticket,
            depth,
            decisions,
            scene,
            page,
        });
        s.pending += 1;
        Ok(())
    }
    pub fn take(&mut self, c: &Connection, s: &mut Stats, prefer_root: bool) -> Result<Job> {
        let Some(newest) = self.tail.back() else {
            self.oldest_decisions = None;
            return dequeue(c, s, prefer_root, false);
        };
        let _span = profile::span("queue_choose");
        let on_disk = s.pending > self.tail.len() as u64;
        let mut recent = s.pending > 1 && !s.dispatches.is_multiple_of(4);
        if recent {
            let oldest = if on_disk {
                match self.oldest_decisions {
                    Some(n) => n,
                    None => {
                        let n=c.prepare_cached("SELECT n.decision_depth FROM jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL ORDER BY j.ticket LIMIT 1")?.query_row([],|r|r.get(0))?;
                        self.oldest_decisions = Some(n);
                        n
                    }
                }
            } else {
                self.tail.front().unwrap().decisions
            };
            recent = newest.decisions <= oldest.saturating_add(6);
        }
        if !recent && on_disk {
            self.oldest_decisions = None;
            return dequeue(c, s, false, true);
        }
        let q = if recent {
            self.tail.pop_back()
        } else {
            self.tail.pop_front()
        }
        .expect("本批队列非空");
        s.pending -= 1;
        s.dispatches += 1;
        s.local_jobs += 1;
        Ok(Job {
            id: q.id,
            scene: q.scene,
            depth: q.depth,
            decisions: q.decisions,
            page: q.page.map_or_else(Page::default, |page| *page),
        })
    }
    pub fn flush(&mut self, c: &Connection) -> Result<()> {
        self.oldest_decisions = None;
        if self.tail.is_empty() {
            return Ok(());
        }
        let _span = profile::span("queue_flush");
        let mut q =
            c.prepare_cached("INSERT INTO jobs(node,ticket,emitted,cursor) VALUES(?1,?2,0,?3)")?;
        for job in self.tail.drain(..) {
            let bytes = job.page.as_deref().map(serde_json::to_vec).transpose()?;
            q.execute(params![job.id, job.ticket, bytes])?;
        }
        Ok(())
    }
}

pub(super) fn retry(c: &Connection, s: &mut Stats) -> Result<()> {
    if let Some(f) = &mut s.focus {
        let n=c.execute("UPDATE jobs SET error=NULL WHERE node IN (SELECT node FROM active_jobs WHERE error IS NOT NULL)",[])?;
        if n as u64 != f.blocked
            || c.execute(
                "UPDATE active_jobs SET error=NULL WHERE error IS NOT NULL",
                [],
            )? != n
        {
            return Err("当前入口阻塞计数错误".into());
        }
        s.pending += f.blocked;
        s.blocked -= f.blocked;
        f.pending += f.blocked;
        f.blocked = 0;
        return Ok(());
    }
    let n = c.execute("UPDATE jobs SET error=NULL WHERE error IS NOT NULL", [])?;
    if n as u64 != s.blocked {
        return Err("阻塞任务计数与记录不符".into());
    }
    s.pending += s.blocked;
    s.blocked = 0;
    Ok(())
}

/// 共享前缀只按同一棵树的节点编号命中，不按场面内容合并路径。
pub(super) trait Anchors {
    fn memory_graph(&self) -> Option<&Memory> {
        None
    }
    fn get_anchor(&mut self, _id: NodeId) -> Option<State> {
        None
    }
    fn keep_anchor(&mut self, _id: NodeId, _s: &State, _cost: u64) {}
    fn measure_anchors(&self) -> bool {
        false
    }
}
impl Anchors for () {}

/// 从已提交的前缀读取一个父节点和对应的回答。
pub(super) fn read_disk_hop<'db>(
    c: &'db Connection,
    id: NodeId,
    stmt: &mut Option<rusqlite::CachedStatement<'db>>,
) -> Result<(NodeId, bool, Arc<Frame>)> {
    if stmt.is_none() {
        *stmt = Some(c.prepare_cached("SELECT parent,slot,frame,forced FROM nodes WHERE id=?1")?);
    }
    let (parent, slot, bytes, forced) = stmt
        .as_mut()
        .unwrap()
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?
        .ok_or_else(|| format!("找不到节点 {id}"))?;
    Ok((
        parent,
        forced,
        Arc::new(read_frame(c, id, parent, slot, bytes)?),
    ))
}

/// 动作是本会话已提交的完整回答。直接重放避免在宽菜单上从 0 枚举到第 k 项。
pub(super) fn reconstruct(
    c: &Connection,
    root: &State,
    mut id: NodeId,
    anchors: &mut impl Anchors,
) -> Result<(State, usize)> {
    if id < 0 {
        return Err("节点编号须非负".into());
    }
    let _span = profile::span("replay_read_check");
    let start = anchors.measure_anchors().then(std::time::Instant::now);
    let goal = id;
    let mut path: Vec<(i64, i64, bool, Arc<Frame>)> = Vec::new();
    let mut stmt = None;
    let mut target_in_memory = false;
    let mut state = loop {
        if id == 0 {
            break profile::timed("replay_snapshot", || root.snapshot());
        }
        if let Some(s) = anchors.get_anchor(id) {
            break s;
        }
        if let Some(ram) = anchors.memory_graph()
            && let Some((parent, forced, f)) = ram.hop(id)?
        {
            target_in_memory |= id == goal;
            path.push((id, parent, forced, f));
            id = parent;
            continue;
        }
        let (parent, forced, frame) = read_disk_hop(c, id, &mut stmt)?;
        path.push((id, parent, forced, frame));
        id = parent;
    };
    let n = path.len();
    for (step, parent, forced, frame) in path.into_iter().rev() {
        if state.prompt() != Some(&frame.prompt) {
            return Err(format!("恢复节点 {step} 时提示或回答字节不一致").into());
        }
        if !forced && parent != 0 {
            anchors.keep_anchor(
                parent,
                &state,
                start.map_or(0, |t| t.elapsed().as_nanos() as u64),
            );
        }
        profile::timed("replay_rules", || state.commit(frame.answer.clone()))?;
        if state.latest() != Some(&frame) {
            return Err(format!("恢复节点 {step} 时效果事件不一致").into());
        }
    }
    if target_in_memory || (n == 0 && anchors.memory_graph().is_some()) {
        return Ok((state, n));
    }
    verify_landing(c, root, goal, &state)?;
    Ok((state, n))
}

pub(super) fn verify_landing(
    c: &Connection,
    root: &State,
    goal: NodeId,
    state: &State,
) -> Result<()> {
    verify_view(c, goal, state, Some(root.depth()))
}
/// 跟随合流重放时只核对本次落点，实际路径长度由原始回答累计。
pub(super) fn verify_view(
    c: &Connection,
    goal: NodeId,
    state: &State,
    base: Option<usize>,
) -> Result<()> {
    let (raw,tag,seat,kind,shape):(usize,Option<String>,Option<u8>,String,Vec<u8>)=c.prepare_cached(
        "SELECT raw_depth,prompt,seat,kind,body FROM nodes n JOIN views v ON v.id=n.scene WHERE n.id=?1")?
        .query_row([goal],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let landed = match state.stop() {
        Stop::TurnEnd { .. } => "end",
        Stop::Win { .. } => "win",
        Stop::Waiting | Stop::Paused => "wait",
        Stop::Failed(_) => "error",
    };
    if base.is_some_and(|b| state.depth() != b + raw)
        || state.prompt().map(|p| p.kind.as_str()) != tag.as_deref()
        || state.prompt().map(|p| p.seat) != seat
        || (kind != landed && kind != "cut" && !(kind == "link" && landed == "wait"))
        || serde_json::to_vec(&Scene::read(state.engine()))? != shape
    {
        return Err(format!("节点 {goal} 到达状态与已保存结果不符").into());
    }
    Ok(())
}

pub(super) fn audit(c: &Connection, s: &Stats, final_check: bool) -> Result<()> {
    audit_inner(c, s, final_check, false)
}
pub(super) fn audit_inner(
    c: &Connection,
    s: &Stats,
    final_check: bool,
    widths_in_graph: bool,
) -> Result<()> {
    if s.nodes != s.edges + 1
        || s.forced + s.decision_edges != s.edges
        || s.nodes
            != s.closed
                + s.pending
                + s.blocked
                + s.turns
                + s.wins
                + s.reductions.cut_nodes
                + s.graph.as_ref().map_or(0, |g| g.links)
    {
        return Err("节点、回答和队列的计数不一致".into());
    }
    let (nodes, ready, faults): (u64, u64, u64) = c.query_row(
        "SELECT (SELECT COUNT(*) FROM nodes),(SELECT COUNT(*) FROM jobs WHERE error IS NULL),
         (SELECT COUNT(*) FROM jobs WHERE error IS NOT NULL)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if (nodes, ready, faults) != (s.nodes, s.pending, s.blocked) {
        return Err("持久化节点和队列与已提交统计不符".into());
    }
    if let Some(f) = &s.focus {
        let (ok, blocked): (u64, u64) = c.query_row(
            "SELECT count(*)-count(error),count(error) FROM active_jobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if (ok, blocked) != (f.pending, f.blocked) {
            return Err("当前入口的持久待办与计数不符".into());
        }
    }
    // 续搜只查元数据和队列。逐父节点的全量审计只在将要宣告完成时执行。
    if !final_check {
        return Ok(());
    }
    let (hits, ends): (u64, u64) = c.query_row(
        "SELECT COALESCE(sum(visits),0), COALESCE(sum(ends),0) FROM views",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if hits != s.nodes + s.midpoints || ends != s.turns + s.wins {
        return Err("场面访问次数或终止次数与已提交路径不一致".into());
    }
    // 以动作序号的唯一约束和段首段尾检查连续性。运行中游标也要与已写子节点数相符。
    if !widths_in_graph {
        let inconsistent:Option<i64>=c.query_row(
      "SELECT n.id FROM nodes n LEFT JOIN jobs j ON j.node=n.id WHERE
         (n.kind='wait' AND ((n.width IS NULL)<>(j.node IS NOT NULL))) OR
         (n.kind!='wait' AND (j.node IS NOT NULL OR n.width IS NOT NULL)) OR
         COALESCE(n.width,j.emitted,0)<>(SELECT count(*) FROM nodes child WHERE child.parent=n.id AND child.slot<1152921504606846976) OR
         COALESCE(n.width,j.emitted,0)<>COALESCE((SELECT max(slot)+1 FROM nodes child WHERE child.parent=n.id AND child.slot<1152921504606846976),0)
         LIMIT 1",[],|r|r.get(0)).optional()?;
        if let Some(id) = inconsistent {
            return Err(format!("节点 {id} 的子分支或游标有缺口").into());
        }
    }
    super::graph::audit(c, s)?;
    if ready != 0
        || faults != 0
        || (s.turns + s.wins + s.reductions.cut_nodes == 0
            && !s.graph.as_ref().is_some_and(|g| g.links > 0))
    {
        return Err("仍有待办或无可达终止点，不能报告完成".into());
    }
    Ok(())
}
/// Err 外层为存储失败，让整批事务回滚。内层为规则或回答失败，可隔离为待处理节点。
pub(super) fn apply(
    c: &Connection,
    total: &mut Stats,
    child: &mut State,
    edge: Edge,
    answer: Answer,
    parent_view: &Scene,
    cache: Option<&mut WriteCache>,
) -> Result<crate::Result<(NodeId, Scene, bool)>> {
    let transition = match simulate(child, answer, parent_view) {
        Ok(t) => t,
        Err(e) => return Ok(Err(e)),
    };
    Ok(Ok(record(
        c,
        total,
        child,
        edge,
        (parent_view, transition),
        cache,
    )?))
}

pub(super) fn prompt_name(state: &State) -> Option<&'static str> {
    state.prompt().map(|p| match p.kind.as_str() {
        "SelectDisfield" => "SelectDisfield",
        "SortChain" => "SortChain",
        _ => state
            .engine()
            .core
            .units
            .front()
            .expect("待答处理单元")
            .name(),
    })
}
pub(super) fn can_shuffle(state: &State) -> bool {
    state.prompt().is_some_and(|p| {
        p.kind == "SelectIdleCmd"
            && state.engine().infos.can_shuffle
            && state.engine().player[p.seat as usize].list_hand.len() > 1
    })
}

pub(super) fn subtree_node(
    c: &Connection,
    stats: &mut Stats,
    cache: &mut WriteCache,
    edge: Edge,
    node: &mut super::subtree::Node,
) -> Result<NodeId> {
    use super::subtree::Landing;
    let id = i64::try_from(stats.nodes)?;
    profile::publishing(node.service_ns);
    let (kind, seat, prompt) = match node.landing {
        Landing::End(..) => {
            stats.turns += 1;
            ("end", None, None)
        }
        Landing::Win(..) => {
            stats.wins += 1;
            ("win", None, None)
        }
        Landing::Wait(seat, name, shuffle) => {
            stats.excluded_hand_shuffles += u64::from(shuffle);
            ("wait", Some(seat), Some(name))
        }
    };
    let scene_id = scene(c, stats, id, None, &node.view, seat.is_none(), Some(cache))?;
    let data = cache.pack(id, std::mem::take(&mut node.frame), stats);
    let actor = node.actor;
    cache.memory.ok_or("批量子树需要内存图")?.record(
        id,
        Record {
            edge,
            actor,
            seat,
            prompt,
            kind,
            scene: scene_id,
            width: None,
        },
        data,
        None,
    )?;
    moments(c, stats, id, std::mem::take(&mut node.moments), Some(cache))?;
    if node.open.is_some() {
        cache.remember(id, scene_id);
    }
    stats.nodes += 1;
    stats.edges += 1;
    stats.by_seat[actor as usize] += 1;
    if edge.forced {
        stats.forced += 1;
        stats.empty_chain_passes += u64::from(node.pass);
    } else {
        stats.decision_edges += 1;
        stats.decision_by_seat[actor as usize] += 1;
    }
    stats.max_raw_depth = stats.max_raw_depth.max(edge.depth);
    stats.max_decision_depth = stats.max_decision_depth.max(edge.decisions);
    profile::parallel(node.work_ns);
    Ok(id)
}

pub(super) struct Transition {
    pub view: Scene,
    pub changes: Changes,
    pub service_ns: u64,
    pub prepared: super::graph::Prepared,
    pub encoded: Option<Vec<u8>>,
}

/// 到达空连锁的动作只携带回答、必要的可见场面与事件。组尾保留真实到达状态。
pub(super) struct Pass {
    actor: u8,
    seat: u8,
    frame: Vec<u8>,
    service_ns: u64,
    work_ns: u64,
    is_pass: bool,
    pub changed: Option<Box<(Scene, Changes)>>,
}

impl Transition {
    /// 缓存已执行动作的最小记录。下一次真实提示是无候选连锁时，
    /// 即使当前动作改变了场面，也只带上变化，不再保留一整个对局。
    pub fn prefix(&mut self, state: &State, parent: &Scene, work_ns: u64) -> Option<Pass> {
        let (f, p) = (state.latest()?, state.prompt()?);
        if p.in_effect || p.kind != "SelectChain" {
            return None;
        }
        let frame = self
            .encoded
            .take()
            .or_else(|| super::codec::encode(f).ok())?;
        let changed = (self.view != *parent || !self.changes.entries.is_empty()).then(|| {
            Box::new((
                self.view.clone(),
                std::mem::replace(&mut self.changes, Changes::new()),
            ))
        });
        Some(Pass {
            actor: f.prompt.seat,
            seat: p.seat,
            frame,
            service_ns: self.service_ns,
            work_ns,
            is_pass: matches!(f.answer, Answer::Pass),
            changed,
        })
    }
    pub fn pass(&mut self, state: &State, parent: &Scene, work_ns: u64) -> Option<Pass> {
        if !self.changes.entries.is_empty() || self.view != *parent {
            return None;
        }
        let f = state.latest()?;
        let p = state.prompt()?;
        if !matches!(f.answer, Answer::Pass) || f.prompt.in_effect || p.in_effect {
            return None;
        }
        let frame = self
            .encoded
            .take()
            .or_else(|| super::codec::encode(f).ok())?;
        Some(Pass {
            actor: f.prompt.seat,
            seat: p.seat,
            frame,
            service_ns: self.service_ns,
            is_pass: true,
            changed: None,
            work_ns,
        })
    }
}
/// 每次回答都保留编号和动作帧，让中途接管可以准确落在任一窗口。
/// 调用方已确认整组都在预算内，且每个中间窗口只有一次放行，宽度可一次写入。
pub(super) fn pass_log(
    db: &Connection,
    stats: &mut Stats,
    cache: &mut WriteCache,
    edge: &mut Edge,
    group: Vec<Pass>,
) -> Result<Option<Scene>> {
    let _span = profile::span("pass_log");
    let mut scene_id = *cache.scenes.get(&edge.parent).ok_or("放行缺少父场面")?;
    let mut board = None;
    let mut forced = 0;
    let n = group.len() as u64;

    for p in group {
        let id = i64::try_from(stats.nodes)?;
        profile::publishing(p.service_ns);
        let mut during = None;
        if let Some(change) = p.changed {
            let (v, observations) = *change;
            scene_id = scene(db, stats, id, None, &v, false, Some(cache))?;
            board = Some(v);
            during = Some(observations.entries);
        } else {
            cache.visits.entry(scene_id).or_default().visits += 1;
        }
        let frame = cache.pack(id, p.frame, stats);
        if let Some(ram) = cache.memory {
            ram.record(
                id,
                Record {
                    edge: *edge,
                    actor: p.actor,
                    seat: Some(p.seat),
                    prompt: Some("SelectChain"),
                    kind: "wait",
                    scene: scene_id,
                    width: Some(1),
                },
                frame,
                None,
            )?;
        } else {
            cache.pass.execute(params![
                id,
                edge.parent,
                edge.depth,
                edge.decisions,
                p.actor,
                p.seat,
                scene_id,
                frame,
            ])?;
        }
        if stats.focus.is_some() && cache.memory.is_none() {
            db.prepare_cached("INSERT INTO active_nodes VALUES(?1)")?
                .execute([id])?;
        }
        if let Some(entries) = during {
            moments(db, stats, id, entries, Some(cache))?;
        }
        if edge.forced {
            forced += 1;
            stats.empty_chain_passes += u64::from(p.is_pass);
        } else {
            stats.decision_edges += 1;
            stats.decision_by_seat[p.actor as usize] += 1;
        }
        stats.nodes += 1;
        stats.by_seat[p.actor as usize] += 1;
        edge.slot = 0;
        edge.raw_slot = Some(0);
        edge.forced = true;
        edge.parent = id;
        edge.depth += 1;
        profile::parallel(p.work_ns);
        profile::edge(id, false);
    }
    cache.remember(edge.parent, scene_id);
    stats.keyframes.inline_runs += 1;
    stats.keyframes.inline_steps += n;
    stats.keyframes.longest_run = stats.keyframes.longest_run.max(n as usize + 1);
    stats.edges += n;
    stats.forced += forced;
    stats.closed += n;
    if stats.rules.elide_forced {
        stats.reductions.elided += forced;
        if let Some(g) = &mut stats.graph {
            g.inline_skips += n;
        }
    }
    Ok(board)
}

pub(super) fn fork(
    base: &State,
    answer: Answer,
    parent_view: &Scene,
    stage: &'static str,
) -> crate::Result<(Box<State>, Transition)> {
    if !base.can_fork_effect() {
        let mut child = profile::timed("snapshot", || Box::new(base.snapshot()));
        let transition = simulate_as(&mut child, answer, parent_view, stage)?;
        return Ok((child, transition));
    }
    let clock = profile::span(if stage == "rule_step" {
        "effect_fork"
    } else {
        stage
    });
    let mut changes = Changes::new();
    let child = guarded(|| {
        base.fork_effect(
            answer,
            Some(&mut |d, at| {
                profile::timed("scene_changes", || changes.record(d, at, parent_view))
            }),
        )
    })?;
    let view = profile::timed("scene_read", || Scene::read(child.engine()));
    changes.finish(&view);
    let service_ns = clock.finish();
    profile::executed(&child, service_ns);
    Ok((
        Box::new(child),
        Transition {
            view,
            changes,
            service_ns,
            prepared: Default::default(),
            encoded: None,
        },
    ))
}

pub(super) fn simulate(
    child: &mut State,
    answer: Answer,
    parent_view: &Scene,
) -> crate::Result<Transition> {
    simulate_as(child, answer, parent_view, "rule_step")
}

pub(super) fn simulate_as(
    child: &mut State,
    answer: Answer,
    parent_view: &Scene,
    stage: &'static str,
) -> crate::Result<Transition> {
    let clock = profile::span(stage);
    let mut changes = Changes::new();
    child.commit_traced(
        answer,
        Some(&mut |d, at| profile::timed("scene_changes", || changes.record(d, at, parent_view))),
    )?;
    let view = profile::timed("scene_read", || Scene::read(child.engine()));
    changes.finish(&view);
    let service_ns = clock.finish();
    profile::executed(child, service_ns);
    Ok(Transition {
        view,
        changes,
        service_ns,
        prepared: Default::default(),
        encoded: None,
    })
}

pub(super) fn record(
    c: &Connection,
    total: &mut Stats,
    child: &State,
    edge: Edge,
    data: (&Scene, Transition),
    mut cache: Option<&mut WriteCache>,
) -> Result<(NodeId, Scene, bool)> {
    let _span = profile::span("edge_record");
    let (
        parent_view,
        Transition {
            view,
            changes,
            service_ns,
            prepared: _,
            encoded,
        },
    ) = data;
    profile::publishing(service_ns);
    let ram = cache.as_ref().and_then(|c| c.memory);
    let arrival = if total.rules.tracks()
        || total.rules.burn_limit.is_some()
        || (child.prompt().is_none()
            && (total.rules.target_exact || !total.rules.target.is_empty()))
    {
        Some(profile::timed("constraints_evaluate", || {
            super::rules::line::evaluate(c, total, child, Some((edge.parent, edge.decisions)), ram)
        })?)
    } else {
        None
    };
    let cut = arrival.as_ref().is_some_and(|a| a.cut.is_some());
    let id = insert_node(
        c,
        total,
        child,
        &view,
        Some((edge, parent_view, encoded)),
        cache.as_deref_mut(),
        cut,
    )?;
    if let Some(arrival) = arrival {
        profile::timed("constraints_store", || {
            super::rules::line::record(c, total, child, id, arrival, ram)
        })?;
    }
    moments(c, total, id, changes.entries, cache)?;
    Ok((id, view, cut))
}

pub(super) fn cut_wait(db: &Connection, stats: &mut Stats, id: NodeId, reason: &str) -> Result<()> {
    if db
        .prepare_cached(
            "UPDATE nodes SET kind='cut' WHERE id=?1 AND kind='wait' AND width IS NULL",
        )?
        .execute([id])?
        != 1
    {
        return Err(format!("不能裁剪已展开节点 {id}").into());
    }
    super::rules::line::mark_cut(db, stats, id, reason, None)
}
