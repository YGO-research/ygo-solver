use super::{Environment, NodeId, Progress, Result, Scene, State, os, store};
use crate::{Checkpoint, Frame};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as Param};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Filter {
    pub kind: String,
    pub parent: Option<NodeId>,
    pub scene: Option<i64>,
    pub actor: Option<u8>,
    pub seat: Option<u8>,
    pub depth: Option<u64>,
    pub after: i64,
    pub limit: usize,
}
impl Default for Filter {
    fn default() -> Self {
        Self {
            kind: "all".into(),
            parent: None,
            scene: None,
            actor: None,
            seat: None,
            depth: None,
            after: -1,
            limit: 20,
        }
    }
}
pub struct Reader {
    dir: PathBuf,
    db: Connection,
    graph_enabled: bool,
}

fn cursor(items: &[Value], more: bool) -> Value {
    if more {
        items.last().map(|r| r["id"].clone()).unwrap_or(Value::Null)
    } else {
        Value::Null
    }
}

impl Reader {
    // 与 nodes_scene_block 的表达式保持相同。每个区间只定位同一场面，
    // 仍由外层查询按实际节点号排序、分页和限定在线入口。
    fn scene_blocks(&self, id: &str, after: &str) -> String {
        format!(
            " AND ({id} >> 13) IN (
            WITH RECURSIVE blocks(b) AS (
                SELECT max(0,{after}) >> 13
                UNION ALL SELECT b+1 FROM blocks WHERE b < (SELECT max(id) >> 13 FROM main.nodes)
            ) SELECT b FROM blocks)"
        )
    }
    pub(super) fn connection(&self) -> &Connection {
        &self.db
    }
    fn scoped_statement(&self, sql: &str) -> Result<rusqlite::Statement<'_>> {
        Ok(self.db.prepare(&super::focus::sql(&self.db, sql)?)?)
    }
    /// 两次扫描使用同一只读快照。可以在另一个进程仍在搜索时查看。
    pub fn count_choices(&self, stats: &mut super::ChoiceStats) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let case = self.dir.file_name().unwrap_or_default().to_string_lossy();
        stats.read(&tx, &case, self.graph_enabled)?;
        tx.commit()?;
        Ok(())
    }

    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let db = store::open(dir, false, true)?;
        let graph_enabled = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='redirects')",
            [],
            |r| r.get(0),
        )?;
        Ok(Self {
            dir: dir.into(),
            db,
            graph_enabled,
        })
    }

    /// 查询仅看到完整事务。上一个进程中途退出时，不把上一批的 running 当作仍在运行。
    pub fn progress(&self) -> Result<Progress> {
        let mut p = store::progress(&self.db)?;
        if p.run.status == "running" && !os::busy(&self.dir)? {
            p.run.status = "interrupted".into();
            p.run.reason = "last_committed_batch".into();
        }
        Ok(p)
    }
    pub fn status(&self, details: bool) -> Result<Value> {
        let tx = self.db.unchecked_transaction()?;
        let p = self.progress()?;
        let mut result = serde_json::to_value(&p)?;
        result["current"] = super::focus::summary(&tx, &p)?;
        super::endings::counts(&tx, &p, &mut result["current"], details)?;
        let s = &p.total;
        result["db_bytes"] = json!(store::bytes(&tx)?);
        result["wal_bytes"] =
            json!(fs::metadata(self.dir.join("search.sqlite3-wal")).map_or(0, |m| m.len()));
        result["repeated_views"] = json!(s.nodes + s.midpoints - s.scenes);
        result["repeated_end_views"] = json!(s.turns + s.wins - s.end_scenes);
        let k = &s.keyframes;
        result["keyframe_hit_pct"] =
            json!((k.loads != 0).then(|| 100.0 * k.direct_hits as f64 / k.loads as f64));
        result["format"] = json!(super::FORMAT);
        result["scoped"] = result["current"]["scoped"].clone();
        if details {
            let mut q=self.scoped_statement("SELECT seat,width,count(*) FROM nodes WHERE width>1 GROUP BY seat,width ORDER BY seat,width")?;
            let mut it = q.query([])?;
            let mut hist = Vec::new();
            while let Some(r) = it.next()? {
                hist.push(json!({"seat":r.get::<_,u8>(0)?,"width":r.get::<_,u64>(1)?,"count":r.get::<_,u64>(2)?}));
            }
            result["closed_fork_widths"] = json!(hist);
            let mut q=self.scoped_statement(
              "SELECT n.prompt, n.seat, count(*), count(distinct n.scene), min(n.id), max(j.emitted)
               FROM jobs j JOIN nodes n ON n.id=j.node WHERE j.error IS NULL
               GROUP BY n.prompt,n.seat ORDER BY count(*) DESC, n.prompt,n.seat")?;
            let mut it = q.query([])?;
            let mut pending = Vec::new();
            while let Some(row) = it.next()? {
                pending.push(json!({
                    "prompt":row.get::<_,String>(0)?, "seat":row.get::<_,u8>(1)?,
                    "nodes":row.get::<_,u64>(2)?, "distinct_views":row.get::<_,u64>(3)?,
                    "example":row.get::<_,i64>(4)?, "largest_cursor":row.get::<_,u64>(5)?
                }));
            }
            result["pending_by_prompt"] = json!(pending);
            let mut q=self.scoped_statement(
                "SELECT decision_depth,count(*),sum(kind='link'),sum(kind='cut'),sum(kind IN ('end','win')),
                 sum(kind='wait' AND width IS NULL),count(distinct scene)
                 FROM nodes GROUP BY decision_depth ORDER BY decision_depth")?;
            let mut it = q.query([])?;
            let mut growth = Vec::new();
            while let Some(r) = it.next()? {
                growth.push(
                    json!({"depth":r.get::<_,u64>(0)?,"arrivals":r.get::<_,u64>(1)?,
                    "links":r.get::<_,u64>(2)?,"cut":r.get::<_,u64>(3)?,"ends":r.get::<_,u64>(4)?,
                    "unresolved":r.get::<_,u64>(5)?,"views":r.get::<_,u64>(6)?}),
                );
            }
            result["growth"] = json!(growth);
            let mut q = self.scoped_statement(
                "SELECT n.prompt,count(*),min(o.parent) FROM omitted o
                    JOIN nodes n ON n.id=o.parent GROUP BY n.prompt ORDER BY count(*) DESC",
            )?;
            let mut it = q.query([])?;
            let mut filtered = Vec::new();
            while let Some(r) = it.next()? {
                filtered.push(json!({"prompt":r.get::<_,String>(0)?,"nodes":r.get::<_,u64>(1)?,"example":r.get::<_,i64>(2)?}));
            }
            result["filtered_by_prompt"] = json!(filtered);

            let mut q=self.scoped_statement("SELECT node,emitted,error FROM jobs WHERE error IS NOT NULL ORDER BY node LIMIT 12")?;
            let mut it = q.query([])?;
            let mut issues = Vec::new();
            while let Some(r) = it.next()? {
                issues.push(json!({"id":r.get::<_,i64>(0)?,"next_index":r.get::<_,usize>(1)?,"reason":r.get::<_,String>(2)?}));
            }
            result["issues"] = json!(issues);
        }
        tx.commit()?;
        Ok(result)
    }
    pub fn state(&self, env: &Environment, id: NodeId) -> Result<State> {
        super::focus::check(&self.db, &store::progress(&self.db)?.total, id)?;
        let origin = store::root(&self.db, env)?;
        Ok(store::reconstruct(&self.db, &origin, id, &mut ())?.0)
    }
    /// 代表后缀可能比真实入口更早到达。沿命中的每条原始入边执行，不能把代表的父链
    /// 拼到当前快照里。仅接受已封闭、无环且没有策略裁剪的图。
    pub fn longest_state(&self, env: &Environment) -> Result<State> {
        let tx = self.db.unchecked_transaction()?;
        let p = store::progress(&tx)?;
        let s = &p.total;
        let g = s.graph.as_ref().ok_or("最长路线需要搜索图")?;
        if g.options != super::GraphOptions::EXACT || s.scoped() || s.available() + s.stalled() != 0
        {
            return Err("最长路线导出需要已完成的严格搜索图".into());
        }
        let shape = match &s.focus {
            Some(f) => super::graph::report::analyze_from(&tx, f.root, 0)?,
            None => super::graph::report::analyze(&tx, s.nodes, g.links, 0)?,
        };
        let Some(depth) = shape.max_expanded_depth else {
            return Err("有环、尚未完成或带交换捷径的图不能导出最长路线".into());
        };
        let origin = store::root(&tx, env)?;
        let mut at = shape.root;
        let mut state = store::reconstruct(&tx, &origin, at, &mut ())?.0;
        let start = state.depth();
        let mut read = None;
        let mut link = tx.prepare("SELECT target,reason FROM redirects WHERE node=?1")?;
        for step in shape.longest {
            let (parent, _, frame) = store::read_disk_hop(&tx, step, &mut read)?;
            if parent != at || state.prompt() != Some(&frame.prompt) {
                return Err(format!("最长路线在入边 {step} 的提示不一致").into());
            }
            state.commit(frame.answer.clone())?;
            if state.latest() != Some(&*frame) {
                return Err(format!("最长路线在入边 {step} 的响应或事件不一致").into());
            }
            store::verify_view(&tx, step, &state, None)?;
            let target = link
                .query_row([step], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?;
            at = match target {
                None => step,
                Some((target, why))
                    if matches!(
                        why.as_str(),
                        "verified"
                            | "exact"
                            | "xyz_return"
                            | "fusion_return"
                            | "synchro_return"
                            | "link_return"
                    ) =>
                {
                    target
                }
                _ => return Err("该合流类型不支持直接导出最长路线".into()),
            };
        }
        if state.depth() - start != depth as usize
            || !matches!(
                state.stop(),
                crate::Stop::Win { .. } | crate::Stop::TurnEnd { .. }
            )
        {
            return Err("最长路线没有到达预期终止点".into());
        }
        Ok(state)
    }
    pub fn explain(&self, state: &State) -> Result<Value> {
        let p = store::progress(&self.db)?;
        match p.total.graph {
            Some(g) => g.explain(state),
            None => Ok(json!({"mode":"tree"})),
        }
    }
    fn raw_slot(&self, id: i64, slot: Option<i64>) -> Result<Option<i64>> {
        if slot.is_none() {
            return Ok(slot);
        }
        Ok(self
            .db
            .prepare_cached("SELECT raw_slot FROM choice_map WHERE node=?1")?
            .query_row([id], |r| r.get(0))
            .optional()?
            .unwrap_or(slot))
    }
    fn reason(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .prepare_cached("SELECT reason FROM cuts WHERE node=?1")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }
    pub fn explain_node(&self, id: i64, state: &State, limit: usize) -> Result<Value> {
        let mut result = self.explain(state)?;
        let p = store::progress(&self.db)?;
        if p.total.rules.local_choices
            && state
                .prompt()
                .is_some_and(|q| matches!(q.kind.as_str(), "SelectPlace" | "SelectPosition"))
        {
            result["layout"] = super::graph::policy::layout_details(state, &p.total.rules);
        }
        let detail: Option<Vec<u8>> = self
            .db
            .query_row("SELECT detail FROM omitted WHERE parent=?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(bytes) = detail {
            result["recorded_filter"] = serde_json::from_slice(&bytes)?;
        }
        if p.total.rules.tracks() {
            result["line"] = serde_json::to_value(super::rules::line::Line::read(&self.db, id)?)?;
        }
        result["cut"] = json!(self.reason(id)?);
        if state.prompt().is_some() {
            let mut page = super::page::Page::default();
            page.fill(state, limit.max(2) + 1, &p.total.rules, &self.db, id)?;
            result["preview"] = page.report();
            let choices=page.raw_slots().zip(page.answers()).take(limit).enumerate()
                .map(|(slot,(raw,a))|json!({"search_index":slot,"index":raw,"answer":a,"response":a.encode()})).collect::<Vec<_>>();
            result["kept"] = json!(choices);
            result["more_or_scanning"] = json!(page.minimum_width() > limit || !page.drained());
        }
        result["rules"] = json!(p.total.rules);
        Ok(result)
    }
    /// 以搜索保留的候选序号选边。宽菜单不要求从头分配完整动作表。
    pub fn choose(&self, id: i64, state: &mut State, index: usize) -> Result<()> {
        let p = store::progress(&self.db)?;
        if self.reason(id)?.is_some() {
            return Err("该节点已按限制停止，可用 --action 从原始选项另开搜索".into());
        }
        if state.prompt().is_none() {
            return Err("终止节点没有后续选择".into());
        }
        let mut page = super::page::Page::default();
        loop {
            page.fill(state, 32, &p.total.rules, &self.db, id)?;
            while let Some(answer) = page.first() {
                if page.emitted == index {
                    state.commit(answer.clone())?;
                    return Ok(());
                }
                page.accept();
            }
            if page.complete() {
                return Err(format!("筛选后的动作中没有 {index} 号选项").into());
            }
        }
    }
    pub fn best(&self, limit: usize) -> Result<Value> {
        if !(1..=100).contains(&limit) {
            return Err("路线数量需为 1 到 100".into());
        }
        let tx = self.db.unchecked_transaction()?;
        let p = self.progress()?;
        if !p.total.rules.optimize {
            return Err("该搜索未启用 --optimize".into());
        }
        let mut hits = vec![];
        {
            let mut q=self.scoped_statement("SELECT node,burned,actions,decisions FROM ranked ORDER BY burned,actions,decisions,node LIMIT ?1")?;
            let mut rows = q.query([limit])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                hits.push(
                    json!({"node":id,"burned":row.get::<_,u32>(1)?,"actions":row.get::<_,u32>(2)?,
                    "decisions":row.get::<_,u64>(3)?,"route":self.trace_display(id,false,true)?}),
                );
            }
        }
        let scoped = super::focus::limited(&tx, &p.total)?;
        tx.commit()?;
        Ok(json!({"status":p.run.status,"scoped":scoped,"recorded_only":true,"matches":hits}))
    }
    pub fn graph(&self, samples: usize) -> Result<Value> {
        if samples > 1000 {
            return Err("分量样本不能超过 1000 个".into());
        }
        let tx = self.db.unchecked_transaction()?;
        let p = store::progress(&tx)?;
        let g = p
            .total
            .graph
            .as_ref()
            .ok_or("该目录使用逐路径树模式，没有合流图")?;
        let shape = match &p.total.focus {
            Some(f) => super::graph::report::analyze_from(&tx, f.root, samples)?,
            None => super::graph::report::analyze(&tx, p.total.nodes, g.links, samples)?,
        };
        let current = super::focus::summary(&tx, &p)?;
        let mut v = json!({"status":p.run.status,"policy":g.options,"joins":current["links"],
            "scoped":current["scoped"],"rules":p.total.rules,"current":current,
            "terminals":current["turns"].as_u64().unwrap_or(0)+current["wins"].as_u64().unwrap_or(0),"graph":shape});
        if p.total.focus.is_none() {
            v["reductions"] = json!(p.total.reductions);
        }
        tx.commit()?;
        Ok(v)
    }
    pub fn link(&self, id: NodeId) -> Result<Value> {
        if !self.graph_enabled {
            return Ok(Value::Null);
        }
        let row: Option<(i64, String)> = self
            .db
            .prepare_cached("SELECT target,reason FROM redirects WHERE node=?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(match row {
            Some((target, reason)) => json!({"target":target,"reason":reason}),
            None => Value::Null,
        })
    }
    pub fn list(&self, filter: &Filter) -> Result<Value> {
        if !(1..=1000).contains(&filter.limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let expanded_parent = if let Some(id) = filter.parent {
            Some(self.link(id)?["target"].as_i64().unwrap_or(id))
        } else {
            None
        };
        let mut sql=String::from(
            "SELECT n.id,n.parent,n.slot,n.raw_depth,n.decision_depth,n.actor,n.forced,n.kind,n.seat,n.prompt,n.scene,n.width,n.frame,j.emitted,j.error
             FROM nodes n LEFT JOIN jobs j ON j.node=n.id WHERE n.id>?");
        let special = match filter.kind.as_str() {
            "all" => "1",
            "end" => "n.kind='end'",
            "win" => "n.kind='win'",
            "terminal" => "n.kind IN ('end','win')",
            "link" => "n.kind='link'",
            "cut" => "n.kind='cut'",
            "wait" => "n.kind='wait'",
            "pending" => "j.node IS NOT NULL AND j.error IS NULL",
            "blocked" => "j.error IS NOT NULL",
            "fork" => "n.width>1",
            "forced" => "n.forced=1",
            "decision" => "n.parent IS NOT NULL AND n.forced=0",
            _ => return Err(
                "kind 取 all、end、win、terminal、wait、pending、blocked、cut、link、fork、forced 或 decision"
                    .into(),
            ),
        };
        sql.push_str(" AND ");
        sql.push_str(special);
        let mut binds = vec![Param::Integer(filter.after)];
        for (field, value) in [
            ("n.parent", expanded_parent),
            ("n.scene", filter.scene),
            ("n.seat", filter.seat.map(i64::from)),
            ("n.actor", filter.actor.map(i64::from)),
            (
                "n.decision_depth",
                filter.depth.map(i64::try_from).transpose()?,
            ),
        ] {
            if let Some(v) = value {
                sql.push_str(&format!(" AND {field}=?"));
                binds.push(Param::Integer(v));
            }
        }
        if filter.scene.is_some() && expanded_parent.is_none() {
            sql.push_str(&self.scene_blocks("n.id", "?1"));
        }
        sql.push_str(" ORDER BY n.id LIMIT ?");
        binds.push(Param::Integer(filter.limit as i64 + 1));
        let mut stmt = self.scoped_statement(&sql)?;
        let mut rows = stmt.query(params_from_iter(binds))?;
        let mut nodes = Vec::new();
        while let Some(r) = rows.next()? {
            let frame: Option<Frame> = r
                .get::<_, Option<Vec<u8>>>(12)?
                .map(|v| store::decode_frame(&self.db, r.get(0)?, v))
                .transpose()?;
            let link = if r.get::<_, String>(7)? == "link" {
                self.link(r.get(0)?)?
            } else {
                Value::Null
            };
            nodes.push(json!({
                "link":link,
                "id":r.get::<_,i64>(0)?,"parent":r.get::<_,Option<i64>>(1)?,
                "index":self.raw_slot(r.get(0)?,r.get(2)?)?,"search_index":r.get::<_,Option<i64>>(2)?.filter(|i|*i<super::focus::EXTRA),
                "cut":if r.get::<_,String>(7)?=="cut"{self.reason(r.get(0)?)?}else{None},
                "raw_depth":r.get::<_,u64>(3)?,"decision_depth":r.get::<_,u64>(4)?,
                "actor":r.get::<_,Option<u8>>(5)?,"forced":r.get::<_,bool>(6)?,"kind":r.get::<_,String>(7)?,
                "seat":r.get::<_,Option<u8>>(8)?,"prompt":r.get::<_,Option<String>>(9)?,"scene":r.get::<_,i64>(10)?,
                "width":r.get::<_,Option<u64>>(11)?,"answer":frame.map(|f|f.answer),
                "next_index":r.get::<_,Option<usize>>(13)?,"error":r.get::<_,Option<String>>(14)?
            }));
        }
        let more = nodes.len() > filter.limit;
        nodes.truncate(filter.limit);
        Ok(
            json!({"nodes":nodes,"next_after":cursor(&nodes,more),"requested_parent":filter.parent,
            "expanded_parent":expanded_parent}),
        )
    }

    /// 一个图顶点的入边。返回的是到达记录，仍可用它们各自的编号独立重放。
    pub fn incoming(&self, id: NodeId, after: NodeId, limit: usize) -> Result<Value> {
        super::focus::check(&self.db, &store::progress(&self.db)?.total, id)?;
        if !(1..=1000).contains(&limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let tx = self.db.unchecked_transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(format!("找不到节点 {id}").into());
        }
        let target = self.link(id)?["target"].as_i64().unwrap_or(id);
        let mut rows = Vec::new();
        {
            let sources = if self.graph_enabled {
                "SELECT ?1 AS src, 'original' AS rule UNION ALL SELECT node,reason FROM redirects WHERE target=?1"
            } else {
                "SELECT ?1 AS src, 'original' AS rule"
            };
            let sql = format!(
                "SELECT n.id,n.parent,n.slot,n.actor,n.scene,a.rule,n.frame
                FROM ({sources}) a JOIN nodes n ON n.id=a.src
                WHERE n.id>?2 ORDER BY n.id LIMIT ?3"
            );
            let mut q = self.scoped_statement(&sql)?;
            let mut it = q.query(params![target, after, limit + 1])?;
            while let Some(r) = it.next()? {
                let entry = r
                    .get::<_, Option<Vec<u8>>>(6)?
                    .map(|buf| store::decode_frame(&tx, r.get(0)?, buf))
                    .transpose()?;
                rows.push(json!({"id":r.get::<_,i64>(0)?,"parent":r.get::<_,Option<i64>>(1)?,
                    "index":self.raw_slot(r.get(0)?,r.get(2)?)?,"search_index":r.get::<_,Option<usize>>(2)?.filter(|i|*i<super::focus::EXTRA as usize),"actor":r.get::<_,Option<u8>>(3)?,
                    "scene":r.get::<_,i64>(4)?,"rule":r.get::<_,String>(5)?,"answer":entry.map(|f|f.answer)}));
            }
        }
        tx.commit()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok(json!({"target":target,"sources":rows,"next_after":cursor(&rows,more)}))
    }

    /// 新建的非严格搜索默认按资源列出终场，途中场面仍按存储记录列出。
    pub fn scenes(
        &self,
        after: i64,
        limit: usize,
        terminal: bool,
        card: Option<u32>,
        seat: Option<u32>,
        zone: Option<u32>,
    ) -> Result<Value> {
        if terminal {
            return self.endings(after, limit, card, seat, zone, None);
        }
        self.stored_scenes(after, limit, false, card, seat, zone)
    }
    /// 保留真实场面号、格位和表示，供回放和严格检查使用。
    pub(super) fn stored_scenes(
        &self,
        after: i64,
        limit: usize,
        terminal: bool,
        card: Option<u32>,
        seat: Option<u32>,
        zone: Option<u32>,
    ) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let mut stmt = self.scoped_statement(
            "SELECT id,body,visits,ends,first_node,first_at,first_end FROM views
            WHERE id>?1 AND (?2=0 OR ends>0) ORDER BY id",
        )?;
        let mut rows = stmt.query(params![after, terminal])?;
        let mut views = Vec::new();
        while let Some(r) = rows.next()? {
            let scene: Scene = serde_json::from_slice(&r.get::<_, Vec<u8>>(1)?)?;
            if (card.is_some() || seat.is_some() || zone.is_some())
                && !scene.cards.iter().any(|c| {
                    card.is_none_or(|v| v == c[4])
                        && seat.is_none_or(|v| v == c[0])
                        && zone.is_none_or(|v| v == c[1])
                })
            {
                continue;
            }
            let node = if terminal {
                r.get::<_, i64>(6)?
            } else {
                r.get::<_, i64>(4)?
            };
            let at: Option<usize> = if terminal { None } else { r.get(5)? };
            views.push(json!({"id":r.get::<_,i64>(0)?,"total_hits":r.get::<_,u64>(2)?,"terminal_hits":r.get::<_,u64>(3)?,
                "node":node,"event_offset":at,"board":scene}));
            if views.len() > limit {
                break;
            }
        }
        let more = views.len() > limit;
        views.truncate(limit);
        Ok(json!({"scenes":views,"next_after":cursor(&views,more)}))
    }

    pub fn find(
        &self,
        goal: &super::Goal,
        terminal: bool,
        after: i64,
        limit: usize,
    ) -> Result<Value> {
        if !(1..=100).contains(&limit) {
            return Err("组合查询每页可返回 1 至 100 条路线".into());
        }
        let tx = self.db.unchecked_transaction()?;
        let p = self.progress()?;
        let mut hits = Vec::new();
        {
            let mut q = self.scoped_statement(
                "SELECT id,body,first_node,first_at,first_end FROM views
                WHERE id>?1 AND (?2=0 OR ends>0) ORDER BY id",
            )?;
            let mut rows = q.query(params![after, terminal])?;
            while let Some(r) = rows.next()? {
                let scene: Scene = serde_json::from_slice(&r.get::<_, Vec<u8>>(1)?)?;
                if !goal.matches(&scene) {
                    continue;
                }
                let id: i64 = r.get(0)?;
                let mut node: i64 = r.get(if terminal { 4 } else { 2 })?;
                let mut offset: Option<usize> = if terminal { None } else { r.get(3)? };
                if !terminal && p.total.reductions.cut_nodes > 0 && self.reason(node)?.is_some() {
                    let valid=self.scoped_statement(&format!("SELECT id,at FROM (
                        SELECT id,NULL AS at FROM nodes WHERE scene=?1 AND kind!='cut' {}
                        UNION ALL SELECT n.id,m.at FROM moments m JOIN nodes n ON n.id=m.node WHERE m.scene=?1 AND n.kind!='cut')
                        ORDER BY id,at LIMIT 1",self.scene_blocks("id","0")))?.query_row([id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                    let Some((n, t)) = valid else { continue };
                    node = n;
                    offset = t;
                }
                hits.push(
                    json!({"id":id,"node":node,"event_offset":offset,"board":scene,
                    "route":self.trace(node,false)?}),
                );
                if hits.len() > limit {
                    break;
                }
            }
        }
        let scoped = super::focus::limited(&tx, &p.total)?;
        tx.commit()?;
        let more = hits.len() > limit;
        hits.truncate(limit);
        Ok(
            json!({"goal":goal,"terminal_only":terminal,"status":p.run.status,
            "recorded_only":true,"scoped":scoped,"rules":p.total.rules,
            "pending":p.total.available(),"blocked":p.total.stalled(),"search_policy":p.total.graph.map(|g|g.options),
            "matches":hits,"next_after":cursor(&hits,more)}),
        )
    }

    /// 一个场面可能只在回答内部出现。返回所有到达它的边及消息偏移，不局限于停点。
    pub fn paths(&self, scene: i64, after: i64, limit: usize, terminal: bool) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let tx = self.db.unchecked_transaction()?;
        let (body, visits, ends): (Vec<u8>, u64, u64) = tx
            .query_row(
                &super::focus::sql(&tx, "SELECT body,visits,ends FROM views WHERE id=?1")?,
                [scene],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| format!("找不到场面 {scene}"))?;
        let board: Scene = serde_json::from_slice(&body)?;
        let mut routes = Vec::new();
        {
            let mut q=self.scoped_statement(&format!(
                "WITH hits(id) AS (
                    SELECT id FROM nodes WHERE scene=?1 AND id>?2 AND (?4=0 OR kind IN ('end','win')) {}
                    UNION
                    SELECT node FROM moments WHERE scene=?1 AND node>?2 AND ?4=0
                    ORDER BY 1 LIMIT ?3
                 ) SELECT n.id,n.parent,n.slot,n.actor,n.scene,n.kind,n.raw_depth,n.decision_depth
                   FROM hits JOIN nodes n ON hits.id=n.id ORDER BY n.id",self.scene_blocks("id","?2")))?;
            let mut offsets = self.scoped_statement(
                "SELECT at FROM moments WHERE node=?1 AND scene=?2 ORDER BY at",
            )?;
            let mut rows = q.query(params![scene, after, limit + 1, terminal])?;
            while let Some(row) = rows.next()? {
                let id = row.get::<_, i64>(0)?;
                let times = if terminal {
                    Vec::new()
                } else {
                    offsets
                        .query_map(params![id, scene], |r| r.get::<_, usize>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                routes.push(json!({
                   "id":id, "parent":row.get::<_,Option<i64>>(1)?, "index":self.raw_slot(id,row.get(2)?)?,
                   "search_index":row.get::<_,Option<i64>>(2)?.filter(|i|*i<super::focus::EXTRA),
                   "actor":row.get::<_,Option<u8>>(3)?, "at_node":row.get::<_,i64>(4)?==scene,
                   "kind":row.get::<_,String>(5)?,"raw_depth":row.get::<_,u64>(6)?,
                   "decision_depth":row.get::<_,u64>(7)?,"event_offsets":times
                }));
            }
        }
        tx.commit()?;
        let more = routes.len() > limit;
        routes.truncate(limit);
        Ok(
            json!({"scene":scene,"board":board,"total_hits":visits,"terminal_hits":ends,
            "paths":routes,"next_after":cursor(&routes,more)}),
        )
    }

    /// 从冻结起局到搜索根的记录和从根到叶子的父链分开输出。自动回答占一行。
    pub fn trace(&self, id: NodeId, events: bool) -> Result<Value> {
        self.trace_display(id, events, false)
    }
    pub fn trace_display(&self, id: NodeId, events: bool, decisions: bool) -> Result<Value> {
        self.trace_with_timing(id, events, decisions, false)
    }
    pub fn trace_with_timing(
        &self,
        mut id: NodeId,
        events: bool,
        decisions: bool,
        timing: bool,
    ) -> Result<Value> {
        let snapshot = if timing {
            Some(self.db.unchecked_transaction()?)
        } else {
            None
        };
        let p = store::progress(&self.db)?;
        super::focus::check(&self.db, &p.total, id)?;
        let current = p.total.focus.map_or(0, |f| f.root);
        let mut q = self
            .db
            .prepare("SELECT parent,slot,forced,scene,frame FROM nodes WHERE id=?1")?;
        let mut rows = Vec::new();
        let leaf = id;
        while id != 0 {
            let (parent, slot, forced, scene, buf) = q
                .query_row([id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, bool>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get(4)?,
                    ))
                })
                .optional()?
                .ok_or_else(|| format!("找不到节点 {id}"))?;
            let f = store::read_frame(&self.db, id, parent, slot, buf)?;
            let mut item = json!({"node":id,"parent":parent,"index":self.raw_slot(id,Some(slot))?,"search_index":(slot<super::focus::EXTRA).then_some(slot),"actor":f.prompt.seat,"prompt":f.prompt.kind,
                "answer":f.answer,"forced":forced,"scene":scene});
            if events {
                item["events"] = json!(f.events);
                item["response"] = json!(f.response);
                item["request"] = json!(f.prompt.request);
                item["midpoints"] = self.midpoints(id)?;
            }
            rows.push(item);
            id = parent;
        }
        rows.reverse();
        if timing {
            super::steps::trace_costs(&self.db, &mut rows)?;
        }
        if let Some(tx) = snapshot {
            tx.commit()?;
        }
        let raw_count = rows.len();
        let mut omitted = 0;
        if decisions {
            let mut pending = 0;
            rows.retain_mut(|x| {
                if x["forced"] == true {
                    pending += 1;
                    omitted += 1;
                    false
                } else {
                    x["forced_before"] = json!(pending);
                    pending = 0;
                    true
                }
            });
        }
        let buf: Vec<u8> = self
            .db
            .query_row("SELECT root FROM session WHERE id=1", [], |r| r.get(0))?;
        let origin: Checkpoint = serde_json::from_slice(&buf)?;
        let prefix: Vec<_> = origin
            .frames
            .iter()
            .map(|f| {
                if events {
                    json!(f)
                } else {
                    json!({"actor":f.prompt.seat,"prompt":f.prompt.kind,"answer":f.answer})
                }
            })
            .collect();
        Ok(
            json!({"node":leaf,"current_root":current,"root_prefix":prefix,"steps":rows,
                "raw_count":raw_count,"omitted_forced":omitted,"cut":self.reason(leaf)?,"link":self.link(leaf)?}),
        )
    }
    pub fn midpoints(&self, id: NodeId) -> Result<Value> {
        let mut q=self.db.prepare("SELECT m.at,m.scene,v.body FROM moments m JOIN views v ON v.id=m.scene WHERE node=?1 ORDER BY m.at")?;
        let mut rows = q.query([id])?;
        let mut items = Vec::new();
        while let Some(r) = rows.next()? {
            let scene: Scene = serde_json::from_slice(&r.get::<_, Vec<u8>>(2)?)?;
            items.push(json!({"event_offset":r.get::<_,usize>(0)?,"scene":r.get::<_,i64>(1)?,"board":scene}));
        }
        Ok(json!(items))
    }
}

pub fn request_pause(dir: impl AsRef<Path>) -> Result<Value> {
    let r = Reader::open(dir)?;
    let p = r.progress()?;
    if p.run.status != "running" {
        return Ok(json!({"requested":false,"status":p.run.status,"reason":p.run.reason}));
    }
    let f = r.dir.join(format!("pause-{}.request", p.run.number));
    if let Err(e) = fs::File::create_new(f)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    Ok(json!({"requested":true,"run":p.run.number,"status":"pause_requested"}))
}
