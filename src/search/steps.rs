//! 步数按父菜单所在的深度加一计算。按原始边顺序读取计时块，避免把
//! 访问同一终场的多条路线重复计入成本。未测量的历史区域不填零。
use super::{
    Reader, Result,
    choices::{self, Cost, Timings},
    focus,
    profile::Durations,
    store,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

#[derive(Default)]
struct Totals {
    closed: u64,
    choices: u64,
    singles: u64,
    widths: BTreeMap<u64, u64>,
    pending: u64,
    partial: u64,
    blocked: u64,
    cuts: u64,
    answers: u64,
    forced: u64,
    extra: u64,
    links: u64,
    terminals: u64,
    sim_ns: u64,
    write_ns: u64,
    cost: Durations,
}

impl Totals {
    fn menu(&mut self, width: Option<u64>, emitted: Option<u64>, blocked: bool, cut: bool) {
        if let Some(w) = width {
            self.closed += 1;
            self.choices += w;
            self.singles += u64::from(w == 1);
            *self.widths.entry(w).or_default() += 1;
        } else if cut {
            self.cuts += 1;
        } else if let Some(done) = emitted {
            self.pending += u64::from(!blocked);
            self.blocked += u64::from(blocked);
            self.partial += u64::from(done != 0);
        }
    }
    fn answer(&mut self, forced: bool, extra: bool, kind: &str, cost: Option<Cost>) {
        self.answers += 1;
        self.forced += u64::from(forced);
        self.extra += u64::from(extra);
        self.links += u64::from(kind == "link");
        self.terminals += u64::from(matches!(kind, "end" | "win"));
        if let Some(t) = cost {
            self.sim_ns += t.simulate;
            self.write_ns += t.publish;
            self.cost.add(t.simulate + t.publish);
        }
    }
    fn width_at(&self, p: u64) -> Option<u64> {
        let mut n = (self.closed * p).div_ceil(100);
        for (&w, &count) in &self.widths {
            if count >= n {
                return Some(w);
            }
            n -= count;
        }
        None
    }
    fn report(&self) -> Value {
        let measured = self.cost.count;
        let avg = |v: u64| (measured > 0).then(|| v as f64 / measured as f64 / 1000.);
        let forks = self.closed - self.singles;
        json!({
            "closed":self.closed,"single":self.singles,"forks":forks,"choices":self.choices,
            "mean_choices":(self.closed>0).then(||self.choices as f64/self.closed as f64),
            "mean_fork_choices":(forks>0).then(||(self.choices-self.singles) as f64/forks as f64),
            "p50_choices":self.width_at(50),"p95_choices":self.width_at(95),
            "max_choices":self.widths.keys().next_back(),"widths":self.widths,
            "pending":self.pending,"partial":self.partial,"blocked":self.blocked,"cut":self.cuts,
            "executed":self.answers,"forced":self.forced,"extra":self.extra,"links":self.links,
            "terminals":self.terminals,"measured":measured,"missing":self.answers-measured,
            "simulate_ms":(measured>0).then(||self.sim_ns as f64/1e6),
            "publish_ms":(measured>0).then(||self.write_ns as f64/1e6),
            "work_ms":(measured>0).then(||self.cost.ns as f64/1e6),
            "simulate_mean_us":avg(self.sim_ns),"publish_mean_us":avg(self.write_ns),
            "mean_us":avg(self.cost.ns),
            "p50_us_upper":(measured>0).then(||self.cost.percentile(50)),
            "p95_us_upper":(measured>0).then(||self.cost.percentile(95)),
            "max_us":(measured>0).then(||self.cost.max_ns as f64/1000.)
        })
    }
}
type Groups<K> = BTreeMap<K, Totals>;

#[derive(Default)]
struct Breakdown {
    total: Totals,
    raw: Groups<u64>,
    decision: Groups<u64>,
    per_actor: Groups<(u64, u8)>,
    by_actor: Groups<u8>,
    prompts: Groups<(u8, String)>,
    actions: Groups<(u8, &'static str)>,
}
impl Breakdown {
    fn record(
        &mut self,
        step: u64,
        seat: u8,
        prompt: String,
        branch: Option<u64>,
        mut f: impl FnMut(&mut Totals),
    ) {
        f(&mut self.total);
        f(self.raw.entry(step).or_default());
        f(self.per_actor.entry((step, seat)).or_default());
        f(self.by_actor.entry(seat).or_default());
        f(self.prompts.entry((seat, prompt)).or_default());
        if let Some(k) = branch {
            f(self.decision.entry(k).or_default());
        }
    }
}

pub struct StepStats {
    actor: Option<u8>,
    prompt: Option<String>,
    cases: Vec<Value>,
    out: Breakdown,
    csv: Option<BufWriter<File>>,
}
fn timed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='profile_steps')",
        [],
        |r| r.get(0),
    )?)
}
fn groups<K>(g: &Groups<K>, key: impl Fn(&K) -> Value) -> Vec<Value> {
    g.iter()
        .map(|(k, t)| {
            let mut v = t.report();
            if let (Some(out), Value::Object(labels)) = (v.as_object_mut(), key(k)) {
                out.extend(labels);
            }
            v
        })
        .collect()
}
impl StepStats {
    pub fn new(actor: Option<u8>, prompt: Option<&str>, csv: Option<&Path>) -> Result<Self> {
        let mut csv = csv.map(File::create_new).transpose()?.map(BufWriter::new);
        if let Some(out) = &mut csv {
            writeln!(
                out,
                "case_id,node,parent,slot,step,decision_depth_before,actor,prompt,action,choices,forced,kind,simulate_ns,publish_ns"
            )?;
        }
        Ok(Self {
            actor,
            prompt: prompt.map(str::to_owned),
            cases: Vec::new(),
            out: Breakdown::default(),
            csv,
        })
    }

    pub fn read(&mut self, reader: &Reader, name: &str) -> Result<()> {
        let db = reader.connection();
        let tx = db.unchecked_transaction()?;
        let p = store::progress(&tx)?;
        let root = p.total.focus.as_ref().map_or(0, |s| s.root);
        let (depth, decisions): (u64, u64) = tx.query_row(
            "SELECT raw_depth,decision_depth FROM nodes WHERE id=?1",
            [root],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let before = self.out.total.answers;
        let case_id = self.cases.len() + 1;
        {
            let mut q=tx.prepare(&focus::sql(&tx,"SELECT n.raw_depth,n.decision_depth,n.seat,n.prompt,n.width,j.emitted,j.error IS NOT NULL,n.kind='cut'
                FROM nodes n LEFT JOIN jobs j ON j.node=n.id WHERE n.kind IN ('wait','cut') AND n.prompt IS NOT NULL
                AND (?1 IS NULL OR n.seat=?1) AND (?2 IS NULL OR n.prompt=?2)")?)?;
            let mut rows = q.query(params![self.actor, self.prompt])?;
            while let Some(r) = rows.next()? {
                let step = r
                    .get::<_, u64>(0)?
                    .checked_sub(depth)
                    .ok_or("菜单层数早于当前入口")?
                    + 1;
                let choice = r
                    .get::<_, u64>(1)?
                    .checked_sub(decisions)
                    .ok_or("菜单决策数早于当前入口")?
                    + 1;
                let w: Option<u64> = r.get(4)?;
                let (emitted, blocked, cut) = (r.get(5)?, r.get(6)?, r.get(7)?);
                self.out.record(
                    step,
                    r.get(2)?,
                    r.get(3)?,
                    w.filter(|n| *n > 1).map(|_| choice),
                    |v| v.menu(w, emitted, blocked, cut),
                );
            }
        }
        let mut timing = Timings::default();
        {
            let mut batches = tx.prepare(if timed(&tx)? {
                "SELECT first_node,run,durations FROM profile_steps ORDER BY first_node"
            } else {
                "SELECT NULL,NULL,NULL WHERE 0"
            })?;
            let mut times = batches.query([])?;
            let mut q=tx.prepare(&focus::sql(&tx,"SELECT n.id,n.parent,n.slot,n.raw_depth,p.decision_depth,n.actor,p.prompt,n.forced,n.kind,p.width,n.frame
                FROM nodes n JOIN nodes p ON p.id=n.parent WHERE n.id<>?3
                AND (?1 IS NULL OR n.actor=?1) AND (?2 IS NULL OR p.prompt=?2) ORDER BY n.id")?)?;
            let mut rows = q.query(params![self.actor, self.prompt, root])?;
            while let Some(r) = rows.next()? {
                let (id, parent, slot) = (
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                );
                let step = r
                    .get::<_, u64>(3)?
                    .checked_sub(depth)
                    .ok_or("回答层数早于当前入口")?;
                let prior = r
                    .get::<_, u64>(4)?
                    .checked_sub(decisions)
                    .ok_or("回答决策数早于当前入口")?;
                let (actor, prompt, forced, kind, width): (u8, String, bool, String, Option<u64>) =
                    (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?);
                let f = store::decode_frame(&tx, id, r.get(10)?)?;
                let action = choices::action_name(&f.answer);
                let cost = timing.get(&mut times, id)?;
                let extra = slot >= focus::EXTRA;
                if let Some(out) = &mut self.csv {
                    write!(
                        out,
                        "{case_id},{id},{parent},{slot},{step},{prior},{actor},{prompt},{action},"
                    )?;
                    if let Some(n) = width {
                        write!(out, "{n}")?;
                    }
                    write!(out, ",{},{kind},", u8::from(forced))?;
                    if let Some(t) = cost {
                        writeln!(out, "{},{}", t.simulate, t.publish)?;
                    } else {
                        writeln!(out, ",")?;
                    }
                }
                let branch = width.filter(|n| *n > 1 && !extra).map(|_| prior + 1);
                self.out.record(step, actor, prompt, branch, |v| {
                    v.answer(forced, extra, &kind, cost)
                });
                self.out
                    .actions
                    .entry((actor, action))
                    .or_default()
                    .answer(forced, extra, &kind, cost);
            }
        }
        self.cases.push(
            json!({"id":case_id,"case":name,"root":root,"status":p.run.status,
            "reason":p.run.reason,"scoped":p.total.scoped(),"matched":self.out.total.answers-before,
            "keyframes":p.total.keyframes,"local_jobs":p.total.local_jobs}),
        );
        tx.commit()?;
        Ok(())
    }
    pub fn finish(mut self) -> Result<Value> {
        if let Some(out) = &mut self.csv {
            out.flush()?;
        }
        let s = self.out;
        Ok(
            json!({"version":1,"actor":self.actor,"prompt":self.prompt,"cases":self.cases,
                "total":s.total.report(),
                "steps":groups(&s.raw,|step|json!({"step":step})),
                "actors":groups(&s.by_actor,|actor|json!({"actor":actor})),
                "by_actor":groups(&s.per_actor,|(step,actor)|json!({"step":step,"actor":actor})),
                "branch_steps":groups(&s.decision,|step|json!({"step":step})),
                "prompts":groups(&s.prompts,|(actor,prompt)|json!({"actor":actor,"prompt":prompt})),
                "actions":groups(&s.actions,|(actor,action)|json!({"actor":actor,"action":action}))
            }),
        )
    }
}

/// 单条路线只查覆盖对应节点的计时块。跨未开启计时的轮次时，用空值标示缺口。
pub(super) fn trace_costs(db: &Connection, steps: &mut [Value]) -> Result<()> {
    let mut width = db.prepare("SELECT width FROM nodes WHERE id=?1")?;
    let mut time = if timed(db)? {
        Some(db.prepare(
            "SELECT run,substr(durations,1+16*(?1-first_node),16)
        FROM profile_steps WHERE first_node<=?1 ORDER BY first_node DESC LIMIT 1",
        )?)
    } else {
        None
    };
    for (i, step) in steps.iter_mut().enumerate() {
        let id = step["node"].as_i64().ok_or("路径编号错误")?;
        let parent = step["parent"].as_i64().ok_or("父节点编号错误")?;
        let n: Option<u64> = width.query_row([parent], |r| r.get(0))?;
        step["step"] = json!(i + 1);
        step["choices"] = json!(n);
        step["timing"] = Value::Null;
        if let Some(ref mut q) = time
            && let Some((run, b)) = q
                .query_row([id], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, Vec<u8>>(1)?)))
                .optional()?
            && !b.is_empty()
        {
            if b.len() != 16 {
                return Err("计时记录长度错误".into());
            }
            let a = u64::from_le_bytes(b[..8].try_into()?);
            let v = u64::from_le_bytes(b[8..].try_into()?);
            step["timing"] = json!({"run":run,"simulate_us":a as f64/1000.,"publish_us":v as f64/1000.,"work_us":(a+v) as f64/1000.});
        }
    }
    Ok(())
}
