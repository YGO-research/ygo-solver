//! 按命令启用的计时。每个线程单独累积，嵌套区间扣除子区间。
//! 在提交批次里保存对应边的推进与入图时间，未采用的并行预计算不写入动作统计。
use super::{Progress, Result};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    marker::PhantomData,
    rc::Rc,
    time::Instant,
};

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static SCRIPT_STEPS:Cell<u64>=const{Cell::new(0)};
    static DETAIL:Cell<bool>=const{Cell::new(false)};
    static LOCAL: RefCell<Option<Box<Log>>> = const { RefCell::new(None) };
}

#[inline]
pub fn enabled() -> bool {
    ENABLED.with(Cell::get)
}
#[inline]
pub(crate) fn detailed() -> bool {
    DETAIL.with(Cell::get)
}
pub fn begin_detailed() {
    begin();
    DETAIL.with(|v| v.set(true));
    ygo_core::search_fast::set_meter(Some(|name, ns, n| {
        with(|l| {
            let v = l.kernel.entry(name).or_default();
            v.0.add(ns);
            v.1 += n;
        });
    }));
}

// 此表细分规则推进，不再向主线程或工作线程总量计费。
#[inline]
pub(crate) fn unit<T>(name: &'static str, operation: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let output = operation();
    let duration = nanos(start);
    with(|log| log.units.entry(name).or_default().add(duration));
    output
}
pub(crate) fn unit_step<T>(name: &'static str, step: u16, operation: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let output = operation();
    let duration = nanos(start);
    with(|log| {
        log.units.entry(name).or_default().add(duration);
        log.unit_steps
            .entry((name, step))
            .or_default()
            .add(duration);
    });
    output
}

/// 只在详细计时下记录冷重放未通过时可直接观察的差异。
/// 同一候选可能命中多项。这里只诊断，不参与任何合流判定。
pub(super) fn cold_difference(a: &super::State, b: &super::State) {
    let (d, e) = (a.engine(), b.engine());
    with(|log| {
        let mut note = |name| *log.cold_differences.entry(name).or_default() += 1;
        note("comparisons");
        macro_rules! compare {
            ($left:expr, $right:expr, $group:literal, $($key:ident),+) => {
                $(if $left.$key != $right.$key { note(concat!($group,stringify!($key))); })+
            }
        }
        compare!(
            d,
            e,
            "",
            infos,
            player,
            core,
            field_effects,
            groups,
            stat_temp,
            return_cards,
            return_card_codes,
            params
        );
        compare!(d.infos, e.infos, "infos.", can_shuffle, priorities, copy_id);
        compare!(
            d.core,
            e.core,
            "core.",
            units,
            subunits,
            select_effects,
            select_options,
            point_event,
            instant_event,
            queue_event,
            full_event,
            operated_set,
            just_sent_cards,
            hint_timing,
            current_player,
            conti_player,
            reason_player,
            win_player,
            select_chains,
            delayed_quick,
            reseted_effects,
            extra_summon,
            ssetable_cards,
            msetable_cards,
            summonable_cards,
            spsummonable_cards,
            repositionable_cards,
            release_cards,
            chain_counter,
            select_cards,
            unselect_cards,
            current_chain,
            delayed_activate_event
        );
        if let (Some(x), Some(y)) = (&d.scope, &e.scope) {
            if x.log != y.log {
                note("scope.log");
            }
            if !x.snapshot.same_waiting_state(&y.snapshot, true) {
                note("scope.body");
                compare!(
                    x.snapshot,
                    y.snapshot,
                    "scope.",
                    core,
                    player,
                    cards,
                    effects,
                    return_cards
                );
                compare!(
                    x.snapshot.core,
                    y.snapshot.core,
                    "scope.core.",
                    select_cards,
                    release_cards
                );
            }
        }
        for (x, y) in d.cards.iter().zip(&e.cards) {
            if x != y {
                note("cards");
                compare!(
                    x,
                    y,
                    "card.",
                    current,
                    previous,
                    temp,
                    sendto_param,
                    to_field_param,
                    fieldid_r,
                    turnid
                );
                break;
            }
        }
        for (a, b) in d.effects.iter().zip(&e.effects) {
            if a == b {
                continue;
            }
            note("effects");
            if let (Some(x), Some(y)) = (a, b) {
                compare!(
                    x,
                    y,
                    "effect.",
                    id,
                    code,
                    initial_id,
                    copy_id,
                    active_location,
                    active_sequence,
                    active_type,
                    active_handler,
                    status,
                    label,
                    label_object,
                    flag,
                    handler,
                    owner,
                    effect_owner,
                    script_data,
                    reset_count,
                    reset_flag,
                    value,
                    value_fn,
                    cost,
                    target,
                    operation,
                    description
                );
                if x.condition() != y.condition() {
                    note("effect.condition");
                }
            }
            break;
        }
    });
}

#[derive(Clone)]
pub(super) struct Durations {
    pub count: u64,
    pub ns: u64,
    pub max_ns: u64,
    // 每翻倍拆成 8 档，记录上界；固定内存，不保存全部耗时样本。
    hist: [u64; 512],
}
impl Default for Durations {
    fn default() -> Self {
        Self {
            count: 0,
            ns: 0,
            max_ns: 0,
            hist: [0; 512],
        }
    }
}
impl Durations {
    pub fn add(&mut self, ns: u64) {
        self.count += 1;
        self.ns += ns;
        self.max_ns = self.max_ns.max(ns);
        let shift = ns.max(1).ilog2().saturating_sub(3) as usize;
        self.hist[(shift << 3) + (ns >> shift) as usize] += 1;
    }
    fn merge(&mut self, other: &Self) {
        self.count += other.count;
        self.ns += other.ns;
        self.max_ns = self.max_ns.max(other.max_ns);
        for (a, b) in self.hist.iter_mut().zip(&other.hist) {
            *a += b;
        }
    }
    pub fn percentile(&self, percent: u64) -> f64 {
        let rank = (self.count * percent).div_ceil(100);
        let mut seen = 0;
        for (i, n) in self.hist.iter().enumerate() {
            seen += n;
            if seen >= rank {
                let upper = if i < 16 {
                    i as u64
                } else {
                    (((i % 8 + 9) as u64) << ((i / 8) - 1)).saturating_sub(1)
                };
                return upper.min(self.max_ns) as f64 / 1000.;
            }
        }
        0.
    }
    pub fn summary(&self) -> Value {
        json!({"calls":self.count,"ms":ms(self.ns),"mean_us":self.ns as f64/1000./self.count.max(1) as f64,
            "p50_us_upper":self.percentile(50),"p95_us_upper":self.percentile(95),
            "p99_us_upper":self.percentile(99),"max_us":self.max_ns as f64/1000.})
    }
}

type Map = BTreeMap<&'static str, Durations>;
type Kernel = BTreeMap<&'static str, (Durations, u64)>;
type UnitSteps = BTreeMap<(&'static str, u16), Durations>;
#[derive(Default)]
struct Work {
    count: u64,
    ns: u64,
}
#[derive(Default)]
struct AtDepth {
    by_seat: [u64; 2],
    ns: [u64; 2],
    max_ns: u64,
    passes: u64,
    scripts: u64,
}
impl AtDepth {
    fn merge(&mut self, other: &Self) {
        for seat in 0..2 {
            self.by_seat[seat] += other.by_seat[seat];
            self.ns[seat] += other.ns[seat];
        }
        self.max_ns = self.max_ns.max(other.max_ns);
        self.passes += other.passes;
        self.scripts += other.scripts;
    }
    fn report(self, depth: usize, detail: bool) -> Value {
        let count = self.by_seat[0] + self.by_seat[1];
        let total = self.ns[0] + self.ns[1];
        let mut result = json!({"depth":depth,"calls":count,"by_seat":self.by_seat,"passes":self.passes,
            "ms":ms(total),"ms_by_seat":self.ns.map(ms),
            "mean_us":total as f64/count.max(1) as f64/1000.,"max_us":self.max_ns as f64/1000.});
        if detail {
            result["script_steps"] = json!(self.scripts);
        }
        result
    }
}
type Depths = BTreeMap<usize, AtDepth>;

struct Log {
    start: Instant,
    billed: u64,
    phases: Map,
    units: Map,
    unit_steps: UnitSteps,
    kernel: Kernel,
    actions: Kernel,
    depths: Depths,
    cold_differences: BTreeMap<&'static str, u64>,
    workers: Vec<ThreadLog>,
    parallel: Work,
    verified: Work,
    previous: BTreeMap<&'static str, u64>,
    run: Option<u64>,
    start_edges: u64,
    first_edge: Option<u64>,
    first_end: Option<u64>,
    first_commit: Option<u64>,
    first_visible_end: Option<u64>,
    first_node: i64,
    publishing: Option<(Instant, u64)>,
    batch: Vec<u8>,
    series: Vec<Value>,
    last_ns: u64,
    last_edges: u64,
}
fn nanos(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}
fn ms(ns: u64) -> f64 {
    ns as f64 / 1_000_000.
}
fn with<T>(f: impl FnOnce(&mut Log) -> T) -> T {
    LOCAL.with(|slot| f(slot.borrow_mut().as_mut().expect("当前线程计时已启动")))
}

pub fn begin() {
    let mut log = Box::new(Log {
        start: Instant::now(),
        billed: 0,
        phases: Map::new(),
        units: Map::new(),
        unit_steps: UnitSteps::new(),
        kernel: Kernel::new(),
        actions: Kernel::new(),
        depths: Depths::new(),
        cold_differences: BTreeMap::new(),
        workers: vec![],
        parallel: Work::default(),
        verified: Work::default(),
        previous: BTreeMap::new(),
        run: None,
        start_edges: 0,
        first_edge: None,
        first_end: None,
        first_commit: None,
        first_visible_end: None,
        first_node: 0,
        publishing: None,
        batch: vec![],
        series: vec![],
        last_ns: 0,
        last_edges: 0,
    });
    log.start = Instant::now();
    LOCAL.with(|c| c.replace(Some(log)));
    ENABLED.with(|v| v.set(true));
}
pub struct Span {
    entry: Option<(Instant, u64, &'static str)>,
    _local: PhantomData<Rc<()>>,
}
#[inline]
pub fn span(name: &'static str) -> Span {
    Span {
        entry: enabled().then(|| with(|l| (Instant::now(), l.billed, name))),
        _local: PhantomData,
    }
}
impl Span {
    #[inline]
    pub(super) fn finish(mut self) -> u64 {
        self.charge()
    }
    #[inline]
    fn charge(&mut self) -> u64 {
        if let Some((start, before, name)) = self.entry.take() {
            let elapsed = nanos(start);
            with(|l| {
                let exclusive = elapsed.saturating_sub(l.billed - before);
                l.billed += exclusive;
                l.phases.entry(name).or_default().add(exclusive);
            });
            elapsed
        } else {
            0
        }
    }
}
impl Drop for Span {
    #[inline]
    fn drop(&mut self) {
        self.charge();
    }
}
#[inline]
pub fn timed<T>(name: &'static str, op: impl FnOnce() -> T) -> T {
    let _span = span(name);
    op()
}

fn take() -> Box<Log> {
    ENABLED.with(|v| v.set(false));
    DETAIL.with(|v| v.set(false));
    ygo_core::search_fast::set_meter(None);
    LOCAL.with(|c| c.take().expect("计时记录存在"))
}
pub(crate) fn script_steps(count: u64) {
    SCRIPT_STEPS.with(|n| n.set(count));
}
pub(super) fn executed(child: &crate::State, service_ns: u64) {
    if !enabled() {
        return;
    }
    if let Some(f) = child.latest() {
        let key = super::choices::action_name(&f.answer);
        let scripts = if detailed() {
            SCRIPT_STEPS.with(Cell::get)
        } else {
            0
        };
        with(|log| {
            let v = log.actions.entry(key).or_default();
            v.0.add(service_ns);
            v.1 += scripts;
            let depth = log.depths.entry(child.depth()).or_default();
            let seat = f.prompt.seat as usize;
            depth.by_seat[seat] += 1;
            depth.ns[seat] += service_ns;
            depth.max_ns = depth.max_ns.max(service_ns);
            depth.passes += u64::from(matches!(f.answer, crate::Answer::Pass));
            depth.scripts += scripts;
        });
    }
}

pub(super) struct ThreadLog {
    lifetime: u64,
    phases: Map,
    work: Work,
    units: Map,
    steps: UnitSteps,
    kernel: Kernel,
    actions: Kernel,
    depths: Depths,
}
pub(super) fn worker_done() -> Option<ThreadLog> {
    if !enabled() {
        return None;
    }
    let log = take();
    Some(ThreadLog {
        lifetime: nanos(log.start),
        phases: log.phases,
        work: log.parallel,
        units: log.units,
        steps: log.unit_steps,
        kernel: log.kernel,
        actions: log.actions,
        depths: log.depths,
    })
}
pub(super) fn merge_worker(log: ThreadLog) {
    if enabled() {
        with(|m| m.workers.push(log));
    }
}

// 工作线程记所有执行完成的预计算，主线程只记成功入图的部分。收回时可能已经超预算。
pub(super) fn parallel(ns: u64) {
    if enabled() {
        with(|m| {
            m.parallel.count += 1;
            m.parallel.ns += ns;
        });
    }
}

pub(super) fn parallel_time() -> u64 {
    if enabled() {
        with(|m| m.parallel.ns)
    } else {
        0
    }
}
pub(super) fn proof_steps(n: u64, ns: u64, before: u64) {
    if enabled() {
        with(|m| {
            m.verified.count += n;
            m.verified.ns += ns - (m.parallel.ns - before);
        });
    }
}
pub(super) fn start_run(db: &Connection, p: &Progress) -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS profile_steps(
        first_node INTEGER PRIMARY KEY,run INTEGER NOT NULL, durations BLOB NOT NULL
        CHECK(length(durations)>0 AND length(durations)%16=0))",
    )?;
    with(|log| {
        log.run = Some(p.run.number);
        log.start_edges = p.run.start_edges;
        log.last_edges = p.run.start_edges;
        log.previous = log.phases.iter().map(|(&name, d)| (name, d.ns)).collect();
        log.last_ns = nanos(log.start);
    });
    Ok(())
}
pub(super) fn publishing(service_ns: u64) {
    if enabled() {
        with(|log| {
            if log.run.is_some() {
                log.publishing = Some((Instant::now(), service_ns));
            }
        });
    }
}
pub(super) fn edge(id: i64, terminal: bool) {
    if !enabled() {
        return;
    }
    with(|log| {
        let Some((started, service_ns)) = log.publishing.take() else {
            return;
        };
        let publish_ns = nanos(started);
        if log.batch.is_empty() {
            log.first_node = id;
        }
        if log.first_edge.is_none() {
            log.first_edge = Some(nanos(log.start));
        }
        if terminal && log.first_end.is_none() {
            log.first_end = Some(nanos(log.start));
        }
        log.batch.extend(service_ns.to_le_bytes());
        log.batch.extend(publish_ns.to_le_bytes());
    });
}
pub(super) fn visible_at(at: Instant, terminal: bool) {
    if enabled() {
        with(|log| {
            let elapsed = at.duration_since(log.start).as_nanos() as u64;
            if log.first_edge.is_some() {
                log.first_commit.get_or_insert(elapsed);
            }
            if terminal {
                log.first_visible_end.get_or_insert(elapsed);
            }
        });
    }
}
pub(super) fn take_batch(p: &Progress) -> Result<Option<(i64, u64, Vec<u8>)>> {
    if !enabled() {
        return Ok(None);
    }
    with(|log| {
        if log.batch.is_empty() {
            return Ok(None);
        }
        if log.first_node as u64 + log.batch.len() as u64 / 16 != p.total.nodes {
            return Err("计时样本与节点区间不一致".into());
        }
        Ok(Some((
            log.first_node,
            p.run.number,
            std::mem::take(&mut log.batch),
        )))
    })
}
pub(super) fn flush(db: &Connection, p: &Progress) -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    with(|log| -> Result<()> {
        if log.batch.is_empty() {
            return Ok(());
        }
        if log.first_node as u64 + log.batch.len() as u64 / 16 != p.total.nodes {
            return Err("计时样本与提交节点区间不一致".into());
        }
        db.prepare_cached("INSERT INTO profile_steps VALUES(?1,?2,?3)")?
            .execute(params![log.first_node, p.run.number, &log.batch])?;
        log.batch.clear();
        Ok(())
    })
}
pub(super) fn committed(p: &Progress, finish: bool) {
    if !enabled() {
        return;
    }
    with(|log| {
        let now = nanos(log.start);
        if log.first_edge.is_some() {
            log.first_commit.get_or_insert(now);
        }
        if log.first_end.is_some() {
            log.first_visible_end.get_or_insert(now);
        }
        if finish || now - log.last_ns >= 1_000_000_000 {
            let mut deltas = Vec::new();
            for (&name, d) in &log.phases {
                let baseline = log.previous.insert(name, d.ns).unwrap_or(0);
                if d.ns > baseline {
                    deltas.push((d.ns - baseline, name));
                }
            }
            deltas.sort_unstable_by_key(|v| std::cmp::Reverse(v.0));
            let slow = deltas
                .into_iter()
                .take(5)
                .map(|(ns, stage)| json!({"stage":stage,"ms":ms(ns)}))
                .collect::<Vec<_>>();
            log.series.push(json!({"at_ms":ms(now),"interval_ms":ms(now-log.last_ns),
                "new_answers":p.total.edges-log.last_edges,"pending":p.total.available(),"blocked":p.total.stalled(),
                "private_bytes":p.run.private,"replayed_edges":p.total.replayed_edges,
                "keyframe_limit":p.total.keyframes.live_limit,"cached":p.run.hot_nodes,
                "keyframe_loads":p.total.keyframes.loads,"keyframe_hits":p.total.keyframes.direct_hits,
                "inline_steps":p.total.keyframes.inline_steps,"local_jobs":p.total.local_jobs,
                "proof_steps":p.total.graph.as_ref().map_or(0,|g|g.proof_steps),"top_main":slow,
                "all_answers":p.total.edges,"terminal_records":p.total.turns+p.total.wins}));
            log.last_ns = now;
            log.last_edges = p.total.edges;
        }
    })
}

fn phases(map: &Map, wall: u64) -> Vec<Value> {
    let mut rows = map
        .iter()
        .map(|(name, v)| {
            let mut row = v.summary();
            row["stage"] = json!(name);
            row["pct"] = json!(100. * v.ns as f64 / wall.max(1) as f64);
            (v.ns, row)
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    rows.into_iter().map(|(_, v)| v).collect()
}
pub fn finish(command: &str) -> Value {
    let detail = detailed();
    let log = take();
    let wall = nanos(log.start);
    let mut all = Map::new();
    let mut thread_ms = 0;
    let mut workers = Vec::new();
    let mut completed = Work::default();
    let mut units = log.units;
    let mut steps = log.unit_steps;
    let mut kernel = log.kernel;
    let mut actions = log.actions;
    let mut depths = log.depths;
    for (
        i,
        ThreadLog {
            lifetime: duration,
            phases: values,
            work: tasks,
            units: details,
            steps: per_step,
            kernel: parts,
            actions: operations,
            depths: by_depth,
        },
    ) in log.workers.iter().enumerate()
    {
        for (&level, v) in by_depth {
            depths.entry(level).or_default().merge(v);
        }
        for (key, (d, n)) in operations {
            let v = actions.entry(*key).or_default();
            v.0.merge(d);
            v.1 += n;
        }
        for (key, (d, n)) in parts {
            let v = kernel.entry(*key).or_default();
            v.0.merge(d);
            v.1 += *n;
        }
        for (key, t) in per_step {
            steps.entry(*key).or_default().merge(t);
        }
        for (name, t) in details {
            units.entry(name).or_default().merge(t);
        }
        thread_ms += *duration;
        completed.count += tasks.count;
        completed.ns += tasks.ns;
        for (name, t) in values {
            all.entry(name).or_default().merge(t);
        }
        let idle = values.get("worker_idle").map_or(0, |m| m.ns);
        workers.push(
            json!({"thread":i+1,"lifetime_ms":ms(*duration),"idle_ms":ms(idle),
            "tasks":tasks.count,"task_ms":ms(tasks.ns),
            "unattributed_ms":ms(duration.saturating_sub(values.values().map(|t|t.ns).sum::<u64>())),
            "phases":phases(values,*duration)}),
        );
    }
    let main = phases(&log.phases, wall);
    let mut steps: Vec<_> = steps
        .into_iter()
        .map(|((unit, step), d)| {
            let mut value = d.summary();
            value["unit"] = json!(unit);
            value["step"] = json!(step);
            value
        })
        .collect();
    steps.sort_by(|a, b| {
        b["ms"]
            .as_f64()
            .unwrap_or_default()
            .total_cmp(&a["ms"].as_f64().unwrap_or_default())
    });
    let unit_ns = units.values().map(|d| d.ns).sum();
    json!({"version":1,"command":command,"run":log.run,"wall_ms":ms(wall),
        "unit_work_ms":ms(unit_ns),"units":phases(&units,unit_ns),
        "unit_steps":steps,
        "evaluated_depths":depths.into_iter().map(|(depth,v)| v.report(depth,detail)).collect::<Vec<_>>(),
        "evaluated_actions":actions.into_iter().map(|(name,(d,n))|{
            let mut v=d.summary();
            if detail {v["script_steps"]=json!(n);}
            (name,v)
        }).collect::<BTreeMap<_,_>>(),
        "engine_parts":kernel.into_iter().map(|(name,(d,n))|{let mut v=d.summary();v["items"]=json!(n);(name,v)}).collect::<BTreeMap<_,_>>(),
        "cold_differences":log.cold_differences,
        "new_answers":log.last_edges-log.start_edges,
        "first_answer_ms":log.first_edge.map(ms),"first_commit_ms":log.first_commit.map(ms),
        "first_terminal_ms":log.first_end.map(ms),"first_visible_terminal_ms":log.first_visible_end.map(ms),
        "unattributed_ms":ms(wall.saturating_sub(log.billed)),"main":main,
        "worker_lifetime_ms":ms(thread_ms),"worker_phases":phases(&all,thread_ms),
        "parallel":{"computed":completed.count,"computed_ms":ms(completed.ns),
            "published":log.parallel.count,"published_ms":ms(log.parallel.ns),
            "verified": log.verified.count, "verified_ms": ms(log.verified.ns),
            "unused":completed.count.saturating_sub(log.parallel.count+log.verified.count),
            "unused_ms":ms(completed.ns.saturating_sub(log.parallel.ns+log.verified.ns))},
        "workers":workers,"intervals":log.series})
}
