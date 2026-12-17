//! 在已提交的搜索图中接管一条具体前缀。范围、待办和前进历史同事务切换。
//! 节点编号不变。未轮到的选项单独记账，原游标随后越过它，不二次执行。
use super::{NodeId, Progress, Reader, Result, Session, State, Stats, page::Page, profile, store};
use crate::Answer;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod rebind;
pub(super) const EXTRA: i64 = 1 << 60;
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Focus {
    pub root: NodeId,
    pub back: Vec<NodeId>,
    pub pending: u64,
    pub blocked: u64,
    pub reopened: u64,
    pub best: Option<(u32, u32, u64, i64)>,
}
pub enum MoveTo {
    Home,
    Back,
    Node {
        base: Option<NodeId>,
        action: Option<usize>,
        choice: Option<usize>,
    },
}
const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS active_nodes(node INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS active_jobs(node INTEGER PRIMARY KEY,ticket INTEGER NOT NULL,error TEXT);
CREATE UNIQUE INDEX IF NOT EXISTS active_order ON active_jobs(ticket) WHERE error IS NULL;
CREATE TABLE IF NOT EXISTS picked(node INTEGER PRIMARY KEY REFERENCES nodes(id),parent INTEGER NOT NULL,slot INTEGER NOT NULL,UNIQUE(parent,slot));
CREATE TABLE IF NOT EXISTS expanded_links(node INTEGER PRIMARY KEY,source INTEGER NOT NULL,reason TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS choice_map(node INTEGER PRIMARY KEY,raw_slot INTEGER,response BLOB);
CREATE TABLE IF NOT EXISTS shortcuts(parent INTEGER NOT NULL,raw INTEGER NOT NULL,target INTEGER NOT NULL,steps INTEGER NOT NULL,PRIMARY KEY(parent,raw)) WITHOUT ROWID;
";
pub(super) fn contains(db: &Connection, id: i64) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM active_nodes WHERE node=?1)")?
        .query_row([id], |r| r.get(0))?)
}
pub(super) fn check(db: &Connection, stats: &Stats, id: i64) -> Result<()> {
    if stats.focus.is_some() && !contains(db, id)? {
        return Err(format!("节点 {id} 不属于当前前缀，请先用 focus 切换入口").into());
    }
    Ok(())
}

/// 只覆盖面向当前入口的查询。重放父链、二进制帧引用和历史恢复始终读原表。
pub(super) fn sql(db: &Connection, query: &str) -> Result<String> {
    let Some(f) = store::progress(db)?.total.focus else {
        return Ok(query.to_owned());
    };
    let mut prefix=format!("WITH
       nodes AS (SELECT n.* FROM active_nodes a CROSS JOIN main.nodes n ON n.id=a.node),
       jobs AS (SELECT j.* FROM active_jobs a CROSS JOIN main.jobs j ON j.node=a.node),
       moments AS (SELECT m.* FROM active_nodes a CROSS JOIN main.moments m ON a.node=m.node WHERE m.node!={}),
       ranked AS (SELECT r.* FROM main.ranked r JOIN active_nodes a ON a.node=r.node),
       hits_in_scope AS (
           SELECT id,scene,kind IN ('end','win') AS terminal FROM nodes
           UNION ALL SELECT node,scene,0 FROM moments),
       totals_in_scope AS (
           SELECT scene,count(*) AS visits,sum(terminal) AS ends,min(id) AS first_node,
              min(CASE WHEN terminal THEN id END) AS first_end FROM hits_in_scope GROUP BY scene),
       views AS (
           SELECT t.scene AS id,v.body,t.visits,t.ends,t.first_node,t.first_end,
             CASE WHEN n.scene<>t.scene THEN (SELECT min(at) FROM main.moments WHERE node=t.first_node AND scene=t.scene) END AS first_at
           FROM totals_in_scope t JOIN main.views v ON v.id=t.scene JOIN main.nodes n ON n.id=t.first_node) ",f.root);
    if let Some(rest) = query.trim_start().strip_prefix("WITH ") {
        prefix.push(',');
        prefix.push_str(rest)
    } else {
        prefix.push_str(query)
    }
    Ok(prefix)
}
pub(super) fn existing(
    db: &Connection,
    parent: i64,
    action: Option<usize>,
    choice: Option<usize>,
) -> Result<Option<i64>> {
    let (sql,index)=match (action,choice){
        (Some(i),None)=>("SELECT n.id FROM nodes n LEFT JOIN choice_map m ON m.node=n.id
           WHERE n.parent=?1 AND CASE WHEN m.node IS NULL THEN n.slot ELSE m.raw_slot END=?2 ORDER BY n.id LIMIT 1",i),
        (None,Some(i)) if i<EXTRA as usize=>("SELECT id FROM nodes WHERE parent=?1 AND slot=?2",i),
        _=>return Err("请选择一个有效的 --action 或 --choice 下标".into())
    };
    Ok(db
        .prepare_cached(sql)?
        .query_row(params![parent, index], |r| r.get(0))
        .optional()?)
}
struct Pick {
    edge: store::Edge,
    answer: Answer,
    alternative: bool,
    reference: Option<i64>,
}

/// 反向完成同一素材集合时，以入口保存的合法具体下标定位已支付的代表路线。
/// 选择到中间步骤或原路径尚未走完时，仍从真实提交的状态继续。
fn payment(
    db: &Connection,
    mut node: i64,
    answer: &Answer,
    r: &super::Rules,
) -> Result<Option<i64>> {
    if r.material_order != super::Materials::Combinations {
        return Ok(None);
    }
    let Answer::Toggle {
        remove: false,
        card,
        ..
    } = answer
    else {
        return Ok(None);
    };
    #[derive(Deserialize)]
    struct Saved {
        target: u32,
        prefix: Vec<u32>,
        routes: Vec<super::rules::combos::Route>,
    }
    let read = |node: i64| -> Result<Option<Saved>> {
        let bytes: Option<Vec<u8>> = db
            .prepare_cached("SELECT body FROM plans WHERE node=?1")?
            .query_row([node], |r| r.get(0))
            .optional()?;
        bytes.map(|b| Ok(serde_json::from_slice(&b)?)).transpose()
    };
    let Some(current) = read(node)? else {
        return Ok(None);
    };
    for _ in &current.prefix {
        let Some(parent) = db
            .prepare_cached("SELECT parent FROM nodes WHERE id=?1")?
            .query_row([node], |r| r.get::<_, Option<i64>>(0))?
        else {
            return Ok(None);
        };
        node = parent;
    }
    let Some(entry) = read(node)? else {
        return Ok(None);
    };
    if current.target != entry.target {
        return Ok(None);
    }
    let mut selected = current.prefix;
    selected.push(card.id);
    selected.sort_unstable();
    let Some(route) = entry.routes.into_iter().find(|p| {
        let mut ids = p.entities.clone();
        ids.sort_unstable();
        ids == selected
    }) else {
        return Ok(None);
    };
    for slot in route.slots {
        let Some(to) = existing(db, node, Some(slot), None)? else {
            return Ok(None);
        };
        node = to;
    }
    Ok(Some(node))
}
fn select(
    db: &Connection,
    parent: i64,
    state: &State,
    stats: &Stats,
    action: Option<usize>,
    choice: Option<usize>,
) -> Result<Pick> {
    let (depth, decisions, kind): (u64, u64, String) = db.query_row(
        "SELECT raw_depth,decision_depth,kind FROM nodes WHERE id=?1",
        [parent],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if kind != "wait" {
        return Err("请选择未结束且未被限制截断的提示".into());
    }
    let r = &stats.rules;
    let mut page = Page::default();
    let mut initial = None;
    let raw_answer = action
        .map(|index| state.action(index).map(|a| a.answer().clone()))
        .transpose()?;
    loop {
        if super::os::cancelled() {
            return Err("选择已中断".into());
        }
        page.fill(state, 32, r, db, parent)?;
        if !page.ready() && !page.complete() {
            continue;
        }
        let (forced, charge) = *initial.get_or_insert((page.unique(), page.charges_decision(r)));
        if charge && r.max_decisions.is_some_and(|max| decisions >= max) {
            return Err("当前前缀已达到决策上限".into());
        }
        while let Some(a) = page.first() {
            if choice == Some(page.emitted) || raw_answer.as_ref() == Some(a) {
                return Ok(Pick {
                    edge: store::Edge {
                        parent,
                        slot: page.emitted,
                        raw_slot: page.raw_slot(),
                        forced,
                        depth: depth + 1,
                        decisions: decisions + u64::from(charge),
                    },
                    answer: a.clone(),
                    alternative: false,
                    reference: None,
                });
            }
            page.accept();
        }
        if let (Some(raw), Some(answer)) = (action, &raw_answer)
            && page.alternative(raw, answer)
        {
            if raw >= EXTRA as usize {
                return Err("备选下标超出存储范围".into());
            }
            return Ok(Pick {
                edge: store::Edge {
                    parent,
                    slot: EXTRA as usize + raw,
                    raw_slot: Some(raw),
                    forced: false,
                    depth: depth + 1,
                    decisions: decisions + u64::from(charge),
                },
                answer: answer.clone(),
                alternative: true,
                reference: match page.representative(raw) {
                    Some(k) => existing(db, parent, Some(k), None)?,
                    None => payment(db, parent, answer, r)?,
                },
            });
        }
        if page.complete() {
            return Err("当前约束中无此选项。改变约束可用 branch --reset-rules 另开搜索".into());
        }
    }
}

fn publish(db: &Connection, stats: &mut Stats, mut state: State, pick: Pick) -> Result<i64> {
    let Pick {
        edge,
        answer,
        alternative,
        reference,
    } = pick;
    let view = super::Scene::read(state.engine());
    let mut cache = store::WriteCache::open(db, 64)?;
    cache.remember(
        edge.parent,
        db.query_row("SELECT scene FROM nodes WHERE id=?1", [edge.parent], |r| {
            r.get(0)
        })?,
    );
    let (id, _, stopped) =
        store::apply(db, stats, &mut state, edge, answer, &view, Some(&mut cache))??;
    cache.flush(db)?;
    if !stopped && state.prompt().is_some() {
        store::enqueue(db, stats, id, None, None)?;
    }
    if alternative {
        stats.expanded_alternatives += 1;
        db.prepare_cached("DELETE FROM shortcuts WHERE parent=?1 AND raw=?2")?
            .execute(params![edge.parent, edge.raw_slot])?;
        if let Some(source) = reference {
            db.prepare_cached("INSERT INTO expanded_links VALUES(?1,?2,'alternative')")?
                .execute(params![id, source])?;
        }
    } else {
        db.prepare_cached("INSERT INTO picked VALUES(?1,?2,?3)")?
            .execute(params![id, edge.parent, edge.slot])?;
        stats.ahead += 1;
    }
    if let Some(g) = &mut stats.graph {
        g.completion = None;
    }
    Ok(id)
}
pub(super) fn consume_picked(
    db: &Connection,
    stats: &mut Stats,
    parent: i64,
    slot: usize,
    ram: Option<&super::memory::Memory>,
) -> Result<bool> {
    if stats.ahead == 0 {
        return Ok(false);
    }
    let taken = if let Some(mem) = ram {
        mem.consume(parent, slot)
    } else {
        db.prepare_cached("DELETE FROM picked WHERE parent=?1 AND slot=?2")?
            .execute(params![parent, slot])?
            == 1
    };
    if taken {
        stats.ahead -= 1;
        return Ok(true);
    }
    Ok(false)
}

/// 与代表入口分离后，旧入边的回答、消息、真实格位、约束历史和节点编号保持不变。
fn reopen(db: &Connection, s: &mut Stats, id: i64) -> Result<bool> {
    let Some(g) = &mut s.graph else {
        return Ok(false);
    };
    let previous: Option<(i64, String)> = db
        .prepare_cached("SELECT target,reason FROM redirects WHERE node=?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((target, reason)) = previous else {
        return Ok(false);
    };
    let count = match reason.as_str() {
        "exact" => &mut g.exact,
        "verified" => &mut g.verified,
        "xyz_return" => &mut g.xyz_returns,
        "synchro_return" => &mut g.synchro_returns,
        "link_return" => &mut g.link_returns,
        "fusion_return" => &mut g.fusion_returns,
        "random" => &mut g.random,
        "pile" => &mut g.pile,
        "menu" => &mut g.menu,
        "rematch" => &mut g.rematch,
        "zone" => &mut g.zone,
        "mask" => &mut g.mask,
        "normalized" => &mut g.normalized,
        "material_set" => &mut g.material_sets,
        _ => return Err("未知合并类型".into()),
    };
    *count = count.checked_sub(1).ok_or("合流计数不足")?;
    g.links -= 1;
    g.completion = None;
    s.reductions.material_hits = g.material_sets;
    s.reductions.state_hits = g.normalized;
    db.prepare_cached("INSERT INTO expanded_links VALUES(?1,?2,?3)")?
        .execute(params![id, target, reason])?;
    db.prepare_cached("DELETE FROM redirects WHERE node=?1")?
        .execute([id])?;
    if db
        .prepare_cached("UPDATE nodes SET kind='wait' WHERE id=?1 AND kind='link'")?
        .execute([id])?
        != 1
    {
        return Err("合并入口与图不一致".into());
    }
    store::enqueue(db, s, id, None, None)?;
    s.expanded_links += 1;
    Ok(true)
}

fn activate(
    db: &Connection,
    s: &mut Stats,
    root: i64,
    back: Vec<i64>,
    origin: &State,
) -> Result<()> {
    let _span = profile::span("focus_reachable");
    db.execute_batch("DELETE FROM active_jobs;DELETE FROM active_nodes;")?;
    if root == 0 {
        s.focus = None;
        return Ok(());
    }
    db.execute("WITH RECURSIVE scope(id) AS (SELECT id FROM nodes WHERE id=?1 UNION ALL
      SELECT n.id FROM nodes n JOIN scope p ON n.parent=p.id) INSERT INTO active_nodes SELECT id FROM scope",[root])?;
    if !contains(db, root)? {
        return Err(format!("找不到节点 {root}").into());
    }
    // 某条交换捷径的另一顺序不再从新根出发，补回真实的第二步，避免丢失该出口。
    if s.reductions.independent_steps > 0 || s.reductions.material_returns > 0 {
        let mut q = db.prepare(
            "SELECT x.parent,x.raw FROM shortcuts x JOIN active_nodes a ON x.parent=a.node
             LEFT JOIN active_nodes t ON t.node=x.target WHERE t.node IS NULL",
        )?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, usize>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (parent, raw) in rows {
            if existing(db, parent, Some(raw), None)?.is_none() {
                let actual = store::reconstruct(db, origin, parent, &mut ())?.0;
                let pick = select(db, parent, &actual, s, Some(raw), None)?;
                let child = publish(db, s, actual, pick)?;
                db.execute("INSERT INTO active_nodes VALUES(?1)", [child])?;
            }
            db.execute(
                "DELETE FROM shortcuts WHERE parent=?1 AND raw=?2",
                params![parent, raw],
            )?;
        }
    }
    let mut reopened = 0;
    if s.graph.is_some() {
        let mut q = db.prepare(
            "SELECT a.node FROM active_nodes a CROSS JOIN redirects r ON r.node=a.node
             LEFT JOIN active_nodes t ON t.node=r.target WHERE t.node IS NULL",
        )?;
        let ids = q
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        for id in ids {
            reopened += u64::from(reopen(db, s, id)?);
        }
    }
    db.execute_batch("INSERT INTO active_jobs SELECT j.node,j.ticket,j.error FROM active_nodes a CROSS JOIN jobs j ON a.node=j.node;")?;
    let (pending, blocked) = db.query_row(
        "SELECT count(*)-count(error),count(error) FROM active_jobs",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let best = if s.rules.optimize {
        db.query_row("SELECT r.burned,r.actions,r.decisions,r.node FROM ranked r JOIN active_nodes a ON r.node=a.node
            ORDER BY r.burned,r.actions,r.decisions,r.node LIMIT 1",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?))).optional()?
    } else {
        None
    };
    s.focus = Some(Focus {
        root,
        back,
        pending,
        blocked,
        reopened,
        best,
    });
    Ok(())
}

pub(super) fn limited(db: &Connection, s: &Stats) -> Result<bool> {
    if s.focus.is_none() {
        return Ok(s.scoped());
    }
    if s.rules.constrained() {
        return Ok(true);
    }
    if s.reductions.cut_nodes>0 && db.query_row("SELECT EXISTS(SELECT 1 FROM active_nodes a JOIN nodes n ON a.node=n.id WHERE n.kind='cut')",[],|r|r.get::<_,bool>(0))?{
        return Ok(true)
    }
    if (!s.reductions.filters.is_empty() || !s.reductions.truncated.is_empty())
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM omitted o JOIN active_nodes a ON a.node=o.parent)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(true);
    }
    if s.graph.is_some() {
        return Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM active_nodes a JOIN redirects r ON r.node=a.node WHERE r.reason NOT IN ('exact','rematch','mask','verified','xyz_return','synchro_return','link_return','fusion_return'))",[],|r|r.get(0))?);
    }
    Ok(false)
}
pub(super) fn mark(db: &Connection, p: &mut Progress) -> Result<()> {
    let s = &p.total;
    let (status, reason) = if s.available() != 0 {
        ("paused", "selected_prefix")
    } else if s.stalled() != 0 {
        ("blocked", "unresolved_prompts")
    } else if s.focus.is_some() {
        if limited(db, s)? {
            ("scope_complete", "prefix_restricted")
        } else {
            ("complete", "prefix_complete")
        }
    } else if s.scoped() {
        ("scope_complete", "restricted_search")
    } else {
        ("complete", "all_responses")
    };
    p.run.status = status.into();
    p.run.reason = reason.into();
    Ok(())
}

pub(super) fn summary(db: &Connection, p: &Progress) -> Result<Value> {
    let s = &p.total;
    let Some(f) = &s.focus else {
        return Ok(
            json!({"root":0,"nodes":s.nodes,"answers":s.edges,"pending":s.pending,"blocked":s.blocked,
            "turns":s.turns,"wins":s.wins,"end_scenes":s.end_scenes,"cuts":s.reductions.cut_nodes,
            "complete":s.pending+s.blocked==0,"scoped":s.scoped(),"links":s.graph.as_ref().map_or(0,|g|g.links),"back":[]}),
        );
    };
    let (n,turns,wins,ends,cuts,links):(u64,u64,u64,u64,u64,u64)=db.query_row(
        "SELECT count(*),sum(n.kind='end'),sum(n.kind='win'),count(DISTINCT CASE WHEN n.kind IN ('end','win') THEN n.scene END),
            sum(n.kind='cut'),sum(n.kind='link') FROM active_nodes a CROSS JOIN nodes n ON a.node=n.id",[],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
    let (base_depth, charged): (u64, u64) = db.query_row(
        "SELECT raw_depth,decision_depth FROM nodes WHERE id=?1",
        [f.root],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (max_steps, max_depth): (u64, u64) = db.query_row(
        "SELECT max(n.raw_depth),max(n.decision_depth)
        FROM active_nodes a CROSS JOIN nodes n ON n.id=a.node",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(
        json!({"root":f.root,"nodes":n,"answers":n-1,"pending":f.pending,"blocked":f.blocked,
        "turns":turns,"wins":wins,"end_scenes":ends,"cuts":cuts,"links":links,"reopened":f.reopened,
        "depth":max_steps-base_depth,"decision_depth":max_depth-charged,"decisions_used":charged,
        "decisions_left":s.rules.max_decisions.map(|limit|limit.saturating_sub(charged)),"best":f.best,
        "complete":f.pending+f.blocked==0,"scoped":limited(db,s)?,"back":f.back}),
    )
}

impl Session {
    pub fn take_over(env: &super::Environment, dir: &str) -> Result<Self> {
        let path = std::path::Path::new(dir);
        let start = std::time::Instant::now();
        let mut requested = false;
        while super::os::busy(path)? {
            if !requested {
                requested = super::request_pause(path)?["requested"] == true;
            }
            if start.elapsed().as_secs() > 15 {
                return Err("原写入进程尚未到达可暂停边界，入口保持不变".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        Self::resume(env, path)
    }
    pub fn focus(&self, move_to: MoveTo, rebind_limit: usize) -> Result<Value> {
        let db = self.db.unchecked_transaction()?;
        let mut p = store::progress(&db)?;
        db.execute_batch(SCHEMA)?;
        let previous = p.total.focus.take();
        let prior = previous.as_ref().map_or(0, |f| f.root);
        let mut back = previous.map_or_else(Vec::new, |f| f.back);
        let mut operation = "select";
        let next = match move_to {
            MoveTo::Home => {
                back.clear();
                0
            }
            MoveTo::Back => back.pop().unwrap_or(0),
            MoveTo::Node {
                base,
                action,
                choice,
            } => {
                let start = base.unwrap_or(prior);
                if start != prior {
                    back.push(prior);
                }
                if action.is_none() && choice.is_none() {
                    start
                } else {
                    back.push(start);
                    if let Some(id) = existing(&db, start, action, choice)? {
                        operation = "reused";
                        id
                    } else {
                        reopen(&db, &mut p.total, start)?;
                        let state = store::reconstruct(&db, &self.root, start, &mut ())?.0;
                        let pick = select(&db, start, &state, &p.total, action, choice)?;
                        operation = if pick.alternative {
                            "alternative"
                        } else {
                            "published"
                        };
                        // 新点击的约束历史沿用真实父节点。局部的最优消耗与新颖性另起分区。
                        p.total.focus = Some(Focus {
                            root: p.total.nodes.try_into()?,
                            back: vec![],
                            pending: 0,
                            blocked: 0,
                            reopened: 0,
                            best: None,
                        });
                        let child = publish(&db, &mut p.total, state, pick)?;
                        p.total.focus = None;
                        child
                    }
                }
            }
        };
        activate(&db, &mut p.total, next, back, &self.root)?;
        let rebound = rebind::carry(&db, &self.root, &mut p.total, rebind_limit)?;
        mark(&db, &mut p)?;
        let current = summary(&db, &p)?;
        store::save_progress(&db, &p)?;
        db.commit()?;
        Ok(
            json!({"previous":prior,"node":next,"operation":operation,"replayed_suffix":rebound,"current":current,"status":p.run.status}),
        )
    }
}

impl Reader {
    pub fn current(&self, env: &super::Environment, limit: usize) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let db = self.connection();
        let tx = db.unchecked_transaction()?;
        let p = self.progress()?;
        let root = p.total.focus.as_ref().map_or(0, |f| f.root);
        let s = self.state(env, root)?;
        let mut explain = self.explain_node(root, &s, limit)?;
        if let Some(choices) = explain["kept"].as_array_mut() {
            let mut q = tx.prepare_cached("SELECT id FROM nodes WHERE parent=?1 AND slot=?2")?;
            for (slot, row) in choices.iter_mut().enumerate() {
                let child: Option<i64> =
                    q.query_row(params![root, slot], |r| r.get(0)).optional()?;
                row["node"] = json!(child);
            }
        }
        let cursor: Option<(u64, Option<String>)> = tx
            .query_row(
                "SELECT emitted,error FROM jobs WHERE node=?1",
                [root],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let expanded: u64 =
            tx.query_row("SELECT count(*) FROM nodes WHERE parent=?1", [root], |r| {
                r.get(0)
            })?;
        let current = summary(&tx, &p)?;
        let mut alternatives = vec![];
        if p.total.expanded_alternatives > 0 {
            let mut q=tx.prepare("SELECT id,slot,frame FROM nodes WHERE parent=?1 AND slot>=?2 ORDER BY slot LIMIT ?3")?;
            let mut rows = q.query(params![root, EXTRA, limit])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let raw = row.get::<_, i64>(1)? - EXTRA;
                let frame = store::decode_frame(&tx, id, row.get(2)?)?;
                alternatives.push(json!({"index":raw,"node":id,"answer":frame.answer}));
            }
        }
        let result = json!({"node":root,"status":p.run.status,"current":current,"stop":s.stop(),"prompt":s.prompt(),
            "board":s.board(),"raw_depth":s.depth(),"expanded":expanded,"next_index":cursor.as_ref().map(|v|v.0),
            "blocked":cursor.and_then(|v|v.1),"scope_bounds":{"all_pending":p.total.pending,"all_blocked":p.total.blocked},
            "choices":explain["kept"].take(),"alternatives":alternatives,"details":explain});
        tx.commit()?;
        Ok(result)
    }
}
