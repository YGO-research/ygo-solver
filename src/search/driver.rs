use super::{
    Limits, MIB, NodeId, Progress, Result, Run, Scene, Session, State, graph, os,
    page::Page,
    profile,
    store::{self, Edge, Job},
    subtree, unix_ms,
};

use super::pool::{Output, Ready, Replies, Task};
use rusqlite::Connection;
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

const PAGE: usize = 16;
const AUTO_SLICE: u64 = 32;
const TRANSACTION_EDGES: u64 = 1024;

struct Claimed {
    id: NodeId,
    depth: u64,
    decisions: u64,
    seat: u8,
    page: Page,
    state: Arc<State>,
    view: Arc<Scene>,
    prefetched: VecDeque<Option<usize>>,
    cross: bool,
}

/// 只用已发布批次的计算量调节窗口，不根据墙钟或线程完成次序改换分支。
/// 短树且未完入口密集时，缩短等到下一次比较的距离。连续收尾则优先填满规则线程。
#[derive(Default)]
struct ParentWindow {
    evaluated: u64,
    batches: u64,
    open: u64,
    compact: bool,
}
impl ParentWindow {
    fn size(&mut self, run: &mut Run) -> usize {
        let s = &run.subtree;
        let steps = s.evaluated - self.evaluated;
        if steps >= 8192 {
            let open = s.open - self.open;
            let batches = s.batches - self.batches;
            let compact = if self.compact {
                steps <= batches * 48 && open * 32 >= steps
            } else {
                steps <= batches * 32 && open * 16 >= steps
            };
            run.pipeline.window_changes += u64::from(self.compact != compact);
            self.compact = compact;
            self.evaluated = s.evaluated;
            self.batches = s.batches;
            self.open = s.open;
        }
        let max = if run.limits.memory_mb < 384 {
            16
        } else if self.compact {
            24
        } else {
            128
        };
        let width = (run.limits.threads * 8).min(max);
        run.pipeline.parent_window = width;
        run.pipeline.compact_batches += u64::from(self.compact);
        width
    }
}

/// 只保留有限的对局副本。持久化待办中没有进程地址。
struct Worker<'a> {
    root: &'a State,
    ram: Option<&'a super::memory::Memory>,
    rules: Arc<super::Rules>,
    pool: super::pool::Pool,
    subtree: usize,
    window: ParentWindow,
    progress: Progress,
    writes: Option<store::WriteCache<'a>>,
    frontier: store::Frontier,
    hot: BTreeMap<NodeId, Box<State>>,
    // 队首待办和判重候选分开限流。后者通常更密集，且可能在验证前过期。
    ahead: BTreeMap<NodeId, super::recovery::Pending>,
    comparisons: BTreeMap<NodeId, super::recovery::Pending>,
    prefixes: super::cache::Prefixes,
    admission: super::cache::Admission,
    reserved: BTreeMap<NodeId, Box<State>>,
    start: Instant,
    previous_ms: u64,
    last_check: Instant,
    last_rate: (Instant, u64),
    pause: PathBuf,
    halt: Option<&'static str>,
}

impl store::Anchors for Worker<'_> {
    fn memory_graph(&self) -> Option<&super::memory::Memory> {
        self.ram
    }
    fn get_anchor(&mut self, id: NodeId) -> Option<State> {
        let found = self
            .hot
            .get(&id)
            .or_else(|| self.reserved.get(&id))
            .map(Box::as_ref)
            .or_else(|| {
                self.prefixes.get(
                    id,
                    self.progress.run.limits.cost_cache,
                    &mut self.progress.total,
                )
            })?;
        self.progress.total.prefix_hits += 1;
        self.progress.total.keyframes.prefix_hits += 1;
        self.progress.total.keyframes.avoided_prefix_steps +=
            found.depth().saturating_sub(self.root.depth()) as u64;
        Some(profile::timed("replay_snapshot", || found.snapshot()))
    }
    fn measure_anchors(&self) -> bool {
        self.progress.run.limits.cost_cache
    }
    fn keep_anchor(&mut self, id: NodeId, s: &State, cost: u64) {
        let cap = self.admission.capacity();
        let prefix_limit = self.admission.prefix_limit(cap);
        if prefix_limit == 0 || self.hot.contains_key(&id) || self.reserved.contains_key(&id) {
            return;
        }
        self.prefixes.retain(
            id,
            || Box::new(s.snapshot()),
            prefix_limit,
            cost,
            self.progress.run.limits.cost_cache,
            &mut self.progress.total,
        );
        self.trim(cap);
    }
}
impl Worker<'_> {
    fn held(&self) -> usize {
        self.hot.len() + self.reserved.len() + self.prefixes.len()
    }
    fn trim(&mut self, limit: usize) {
        let current = self.held();
        if current <= limit && self.prefixes.len() <= self.admission.prefix_limit(limit) {
            self.progress.total.keyframes.peak_live =
                self.progress.total.keyframes.peak_live.max(current);
            return;
        }
        let _span = profile::span("cache_trim");
        self.prefixes.trim(
            self.admission.prefix_limit(limit),
            &mut self.progress.total,
            |id, state| {
                self.admission.evicted(id);
                if limit >= 128 {
                    self.pool.retire(state);
                }
            },
        );
        while self.held() > limit {
            let removed = self.hot.pop_first().or_else(|| self.reserved.pop_first());
            if let Some((id, state)) = removed {
                self.admission.evicted(id);
                if limit >= 128 {
                    self.pool.retire(state);
                }
            }
            self.progress.total.evictions += 1;
        }
        self.progress.total.keyframes.peak_live =
            self.progress.total.keyframes.peak_live.max(self.held());
    }
    fn keep(&mut self, id: NodeId, s: Box<State>, pending: bool) {
        let cap = self.admission.capacity();
        if !pending
            && id != 0
            && self.progress.run.limits.adaptive_cache
            && s.depth() <= self.root.depth() + 2
            && (s.depth() == self.root.depth() + 1
                || s.engine().effects.len() > self.root.engine().effects.len())
            && self
                .prefixes
                .room_for_source(self.admission.prefix_limit(cap))
            && !self.prefixes.contains(id)
        {
            self.prefixes.source(id, s, &mut self.progress.total);
            self.trim(cap);
            return;
        }
        if !pending && !self.admission.keep_closed() {
            self.progress.total.keyframes.skipped_closed += 1;
            self.pool.retire(s);
            return;
        }
        if cap != 0 && id != 0 && !self.prefixes.contains(id) {
            self.progress.total.keyframes.retained += 1;
            // 给队首任务留一部分空间，其余位置优先保留即将继续的近期分支。
            if pending
                && self.progress.run.limits.cost_cache
                && self.reserved.len() < self.admission.reserve_limit()
            {
                self.reserved.insert(id, s);
            } else {
                self.hot.insert(id, s);
            }
            self.trim(cap);
        }
    }
    fn prepare_recovery(&mut self, db: &Connection, parents: usize) -> Result<()> {
        let Some(mem) = self.ram else {
            return Ok(());
        };
        let cfg = self.progress.run.limits;
        // 保留短调用的小窗口。长严格图出现持续缺帧且有空闲预算时，额外
        // 提前准备至多一个线程组的队首任务。判重预测有独立的配额。
        let keys = &self.progress.total.keyframes;
        let crowded = self.subtree > 1
            && cfg.memory_mb >= 384
            && cfg.threads >= 8
            && keys.loads >= 1024
            && keys.load_misses >= keys.loads.div_ceil(4)
            && self.progress.run.private < cfg.memory_mb.saturating_mul(MIB) / 5 * 3;
        let window = if cfg.auto_replay {
            if crowded && !cfg.short() && cfg.replay_ahead > 0 {
                cfg.threads.min(parents).min(16)
            } else {
                cfg.replay_ahead
                    .min(parents.div_ceil(4))
                    .min(if cfg.short() { 3 } else { 8 })
            }
        } else {
            cfg.replay_ahead
        };
        let limit = window.min(self.admission.capacity() / 8).min(64);
        if self.pool.size() < 2
            || limit == 0
            || self.ahead.len() >= limit
            || self.progress.total.available() < 2 * limit as u64
            || self.room() < 32
        {
            return Ok(());
        }
        self.prepare_ids(db, mem.oldest(limit), limit, false)
    }
    fn prepare_ids(
        &mut self,
        db: &Connection,
        ids: Vec<NodeId>,
        limit: usize,
        probe: bool,
    ) -> Result<()> {
        let Some(mem) = self.ram else { return Ok(()) };
        let cfg = self.progress.run.limits;
        let _span = profile::span(if probe { "probe_plan" } else { "replay_plan" });
        self.progress.run.pipeline.recovery_window =
            self.progress.run.pipeline.recovery_window.max(limit);
        let mut groups: Vec<super::recovery::Request> = Vec::new();
        let mut disk = None;
        let mut verified =
            rustc_hash::FxHashMap::<NodeId, (NodeId, bool, Arc<crate::Frame>)>::default();
        let (queue, other) = if probe {
            (&mut self.comparisons, &mut self.ahead)
        } else {
            (&mut self.ahead, &mut self.comparisons)
        };
        for id in ids {
            if queue.len() >= limit {
                break;
            }
            if id == 0
                || self.hot.contains_key(&id)
                || self.reserved.contains_key(&id)
                || self.prefixes.contains(id)
                || queue.contains_key(&id)
            {
                continue;
            }
            if probe {
                if other.contains_key(&id) {
                    continue;
                }
            } else if let Some(pending) = other.remove(&id) {
                // 同一节点有现成的恢复任务时，移交队首使用，避免重复回放。
                queue.insert(id, pending);
                continue;
            }
            let mut at = id;
            let mut path = Vec::new();
            let base = loop {
                if at == 0 {
                    break Some(self.root);
                }
                if let Some(s) = self
                    .hot
                    .get(&at)
                    .or_else(|| self.reserved.get(&at))
                    .map(Box::as_ref)
                    .or_else(|| {
                        self.prefixes
                            .get(at, cfg.cost_cache, &mut self.progress.total)
                    })
                {
                    break Some(s);
                }
                if path.len() >= 64 {
                    break None;
                }
                let (parent, forced, frame) = if let Some(hop) = mem.hop(at)? {
                    hop
                } else {
                    match verified.entry(at) {
                        std::collections::hash_map::Entry::Occupied(v) => {
                            self.progress.run.pipeline.shared_disk_reads += 1;
                            v.get().clone()
                        }
                        std::collections::hash_map::Entry::Vacant(v) => {
                            let hop = store::read_disk_hop(db, at, &mut disk)?;
                            self.progress.run.pipeline.recovery_disk_reads += 1;
                            v.insert(hop.clone());
                            hop
                        }
                    }
                };
                path.push((at, parent, forced, frame));
                at = parent;
            };
            let Some(base) = base else {
                continue;
            };
            let index = if let Some(i) = groups.iter().position(|g| g.accepts(at, &path)) {
                i
            } else {
                groups.push(super::recovery::Request::new(at, base));
                groups.len() - 1
            };
            queue.insert(id, groups[index].add(id, path));
            self.progress.run.pipeline.recovery_requests += 1;
            if probe {
                self.progress.run.pipeline.probes_requested += 1;
            }
        }
        for request in groups {
            self.pool.recover(request)?;
            self.progress.run.pipeline.recovery_batches += 1;
        }
        Ok(())
    }

    fn accept_restore(
        &mut self,
        c: &Connection,
        id: NodeId,
        r: super::recovery::Restored,
        probe: bool,
    ) -> Result<Box<State>> {
        if r.id != id {
            return Err("提前恢复与当前待办不符".into());
        }
        if self.ram.is_none_or(|m| !m.contains(id)) {
            store::verify_landing(c, self.root, id, &r.state)?;
        }
        let totals = &mut self.progress.total;
        let report = &mut self.progress.run.pipeline;
        if probe {
            report.probes_ready += 1;
            report.probe_steps += r.steps as u64;
        } else {
            report.recovered_jobs += 1;
            report.recovered_answers += r.steps as u64;
            totals.replays += 1;
            totals.replayed_edges += r.steps as u64;
        }
        report.shared_recovery_steps += r.shared as u64;
        totals.cold_replay_ns += r.elapsed_ns;
        totals.keyframes.recovered_steps += r.steps as u64;
        if r.anchor != 0 {
            totals.prefix_hits += 1;
            totals.keyframes.prefix_hits += 1;
            totals.keyframes.avoided_prefix_steps +=
                r.state.depth().saturating_sub(self.root.depth() + r.steps) as u64;
        }
        let cap = self.admission.capacity();
        for (parent, state, cost) in r.prefixes {
            if self.hot.contains_key(&parent) || self.reserved.contains_key(&parent) {
                continue;
            }
            self.prefixes.retain(
                parent,
                || state,
                self.admission.prefix_limit(cap),
                cost,
                self.progress.run.limits.cost_cache,
                totals,
            );
        }
        self.trim(cap);
        Ok(r.state)
    }

    fn load(&mut self, c: &Connection, id: NodeId) -> Result<State> {
        let _span = profile::span("job_load");
        if id == 0 {
            return Ok(profile::timed("snapshot", || self.root.snapshot()));
        }
        let recovered = self.ahead.remove(&id);
        let held = self.hot.remove(&id).or_else(|| self.reserved.remove(&id));
        let report = &mut self.progress.total.keyframes;
        report.loads += 1;
        report.direct_hits += u64::from(held.is_some());
        self.admission
            .observe(id, held.is_some(), &mut self.progress, self.start);
        if self.held() > self.admission.capacity() {
            self.trim(self.admission.capacity());
        }
        if let Some(s) = held {
            self.progress.total.hot_hits += 1;
            return Ok(*s);
        }
        if let Some(rx) = recovered {
            let start = Instant::now();
            let r = profile::timed("recovery_wait", || rx.recv())
                .map_err(|_| "队首恢复线程未返回")??;
            let wait_ms = start.elapsed().as_secs_f64() * 1000.;
            self.progress.run.pipeline.recovery_wait_ms += wait_ms;
            return Ok(*self.accept_restore(c, id, r, false)?);
        }
        let root = self.root;
        let started = Instant::now();
        let (s, n) = store::reconstruct(c, root, id, self)?;
        self.progress.total.cold_replay_ns += started.elapsed().as_nanos() as u64;
        self.progress.total.replays += 1;
        self.progress.total.replayed_edges += n as u64;
        self.progress.total.keyframes.recovered_steps += n as u64;
        Ok(s)
    }

    fn release_frames(&mut self) {
        if self.pool.size() == 0 || self.held() == 0 {
            return;
        }
        // 待办已携带真实游标，最终提交不再访问这些加速副本。
        self.ahead.clear();
        self.comparisons.clear();
        let states = std::mem::take(&mut self.hot)
            .into_values()
            .chain(std::mem::take(&mut self.reserved).into_values())
            .chain(std::mem::take(&mut self.prefixes).into_states());
        self.progress.total.keyframes.released_on_workers += self.pool.release(states) as u64;
    }

    fn memory(&mut self) {
        let m = profile::timed("memory_sample", os::usage);
        let p = &mut self.progress;
        p.run.private = m.private;
        p.run.resident = m.resident;
        p.total.peak_private = p.total.peak_private.max(m.private);
        p.total.peak_resident = p.total.peak_resident.max(m.peak_resident);
        if self.admission.sample(m.private, &mut p.total.keyframes) {
            self.trim(self.admission.capacity());
        }
    }

    /// 只在可恢复的边界停止。长组合有自己的枚举配额，未交出的候选保存在 Page 中。
    fn stop_now(&mut self) -> bool {
        if self.halt.is_some() {
            return true;
        }
        let cfg = self.progress.run.limits;
        let spent = self.progress.total.edges - self.progress.run.start_edges;
        if cfg.edges.is_some_and(|n| spent >= n) {
            self.halt = Some("edge_budget");
        } else if os::cancelled() {
            self.halt = Some("interrupt");
        } else if cfg
            .ms
            .is_some_and(|t| self.start.elapsed() >= Duration::from_millis(t))
        {
            self.halt = Some("time_budget");
        } else if self.last_check.elapsed() >= Duration::from_millis(12) {
            self.last_check = Instant::now();
            if self.pause.exists() {
                self.halt = Some("pause_requested");
            }
            self.memory();
            let cap = cfg.memory_mb.saturating_mul(MIB);
            if self.progress.run.private > cap.saturating_mul(4) / 5 && self.held() > 0 {
                self.trim(self.held() / 2);
                self.ahead.clear();
                self.comparisons.clear();
                self.pool.reclaim();
                self.memory();
            }
            if self.progress.run.private > cap {
                self.trim(0);
                self.pool.reclaim();
                if self.subtree != 0 {
                    self.pool.release_proofs();
                    self.subtree = 0;
                }
                self.memory();
                if self.progress.run.private > cap {
                    self.halt = Some("memory_budget");
                }
            }
        }
        self.halt.is_some()
    }

    fn fail(&mut self, c: &Connection, id: NodeId, page: &Page, reason: String) -> Result<()> {
        self.progress.run.last_error = Some(format!("节点 {id}，回答 {}，{reason}", page.emitted));
        if let Some(mem) = self.ram {
            return mem.enqueue(&mut self.progress.total, id, Some(page), Some(&reason));
        }
        store::enqueue(c, &mut self.progress.total, id, Some(page), Some(&reason))
    }

    fn save_job(
        &mut self,
        c: &Connection,
        id: NodeId,
        state: Box<State>,
        page: Option<&Page>,
    ) -> Result<()> {
        if let Some(mem) = self.ram {
            mem.enqueue(&mut self.progress.total, id, page, None)?;
        } else {
            self.frontier.flush(c)?;
            store::enqueue(c, &mut self.progress.total, id, page, None)?;
        }
        self.keep(id, state, true);
        Ok(())
    }

    fn unopened(
        &mut self,
        c: &Connection,
        id: NodeId,
        state: Box<State>,
        decisions: u64,
        page: Option<Box<Page>>,
    ) -> Result<()> {
        if self.ram.is_some() {
            return self.save_job(c, id, state, page.as_deref());
        }
        if let Some(writes) = &self.writes
            && self.progress.total.focus.is_none()
            && self.progress.run.limits.disk_mb >= 256
            && self.progress.run.limits.memory_mb >= 128
        {
            let depth = (state.depth() - self.root.depth()) as u64;
            self.frontier.push(
                &mut self.progress.total,
                id,
                depth,
                decisions,
                writes.scene(id)?,
                page,
            )?;
            self.keep(id, state, true);
            Ok(())
        } else {
            self.save_job(c, id, state, page.as_deref())
        }
    }

    fn advance(
        &mut self,
        db: &Connection,
        state: &mut State,
        edge: Edge,
        answer: crate::Answer,
        view: &Scene,
    ) -> Result<crate::Result<(NodeId, Scene, bool)>> {
        let before = self
            .progress
            .total
            .graph
            .as_ref()
            .map(|g| graph::Step::capture(g, state, &answer, &self.rules));
        let landing = match store::apply(
            db,
            &mut self.progress.total,
            state,
            edge,
            answer,
            view,
            self.writes.as_mut(),
        )? {
            Ok(value) => value,
            Err(e) => return Ok(Err(e)),
        };
        Ok(Ok(self.publish(db, state, edge, before, landing)?))
    }
    fn publish(
        &mut self,
        db: &Connection,
        state: &State,
        edge: Edge,
        before: Option<graph::Step>,
        landing: (NodeId, Scene, bool),
    ) -> Result<(NodeId, Scene, bool)> {
        let (next, scene, mut linked) = landing;
        if edge.forced && self.rules.elide_forced {
            self.progress.total.reductions.elided += 1;
        }
        if let Some(step) = before
            && !linked
            && state.prompt().is_some()
        {
            let mut g = self.progress.total.graph.take().expect("已配置置换表");
            let root = self.root;
            let rules = Arc::clone(&self.rules);
            let result = step.arrive(
                db,
                &mut g,
                (edge, next, state, &rules, root),
                self.ram,
                |id, check| {
                    if id == 0 {
                        return Ok((profile::timed("state_compare", || check(root)), None));
                    }
                    if let Some(stored) = self
                        .hot
                        .get(&id)
                        .or_else(|| self.reserved.get(&id))
                        .map(Box::as_ref)
                        .or_else(|| {
                            self.prefixes.get(
                                id,
                                self.progress.run.limits.cost_cache,
                                &mut self.progress.total,
                            )
                        })
                    {
                        self.progress.total.keyframes.comparison_hits += 1;
                        return Ok((profile::timed("state_compare", || check(stored)), None));
                    }
                    let (restored, n, cost) = if self.subtree > 1
                        && let Some(Ok(r)) = self
                            .comparisons
                            .remove(&id)
                            .and_then(|rx| rx.try_recv().ok())
                    {
                        let (n, cost) = (r.steps, r.elapsed_ns);
                        (*self.accept_restore(db, id, r, true)?, n, cost)
                    } else {
                        let started = Instant::now();
                        let (restored, n) = store::reconstruct(db, root, id, self)?;
                        let cost = started.elapsed().as_nanos() as u64;
                        self.progress.total.cold_replay_ns += cost;
                        self.progress.total.keyframes.recovered_steps += n as u64;
                        (restored, n, cost)
                    };
                    let verdict = profile::timed("state_compare", || check(&restored));
                    if verdict.is_none() && profile::detailed() {
                        profile::cold_difference(state, &restored);
                    }
                    if self.admission.admit_probe(id) {
                        store::Anchors::keep_anchor(self, id, &restored, cost);
                    } else {
                        self.progress.total.keyframes.skipped_probes += 1;
                    }
                    Ok((verdict, Some(n)))
                },
            );
            self.progress.total.reductions.material_hits = g.material_sets;
            self.progress.total.reductions.state_hits = g.normalized;
            self.progress.total.reductions.dedup_checks = g.candidates;
            self.progress.total.graph = Some(g);
            linked = result?;
        }
        if !linked && self.rules.local_choices && self.rules.commute {
            super::rules::independent::arrive(db, next, state, &self.rules, self.ram)?;
        }
        profile::edge(next, !linked && state.prompt().is_none());
        Ok((next, scene, linked))
    }

    fn cut(&mut self, c: &Connection, id: NodeId, page: &Page, decisions: u64) -> Result<bool> {
        if page.emitted > 0 {
            return Ok(false);
        }
        let reason = if page.complete() {
            Some("all_filtered")
        } else if page.ready()
            && page.charges_decision(&self.rules)
            && self.rules.max_decisions.is_some_and(|n| decisions >= n)
        {
            Some("max_decisions")
        } else {
            None
        };
        if let Some(why) = reason {
            page.account_at(c, id, &mut self.progress.total.reductions, self.ram)?;
            if let Some(ram) = self.ram {
                super::memory::secondary::Op::Cut(id, why.into()).submit(c, Some(ram))?;
                let r = &mut self.progress.total.reductions;
                *r.cuts.entry(why.into()).or_default() += 1;
                r.cut_nodes += 1;
            } else {
                store::cut_wait(c, &mut self.progress.total, id, why)?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn follow_unique(
        &mut self,
        c: &Connection,
        mut id: NodeId,
        mut state: Box<State>,
        mut view: Scene,
        initial: Edge,
        mut tail: VecDeque<super::pool::Follow>,
    ) -> Result<()> {
        let mut depth = initial.depth;
        let mut decisions = initial.decisions;
        let mut remaining = AUTO_SLICE;
        while remaining > 0 {
            remaining -= 1;
            let Some(p) = state.prompt() else {
                self.pool.retire(state);
                return Ok(());
            };
            let seat = p.seat;
            if self.stop_now() {
                return self.unopened(c, id, state, decisions, None);
            }
            if super::rules::combos::defer(&state, &self.rules) {
                self.progress.total.width_lower_bound =
                    self.progress.total.width_lower_bound.max(2);
                return self.unopened(c, id, state, decisions, None);
            }
            let mut page = Page::default();
            // 零候选且允许放行的连锁只需提交 Pass。仍逐次进内核、计预算和存路径。
            let empty_chain = super::pool::empty_chain(&state);
            if !empty_chain
                && let Err(e) = page.fill_at(&state, 2, &self.rules, c, id, (self.ram, None))
            {
                return self.fail(c, id, &Page::default(), e.to_string());
            }
            if !empty_chain && self.cut(c, id, &page, decisions)? {
                return Ok(());
            }
            if !empty_chain && !page.unique() {
                self.progress.total.width_lower_bound = self
                    .progress
                    .total
                    .width_lower_bound
                    .max(page.minimum_width() as u64);
                if !page.ready() {
                    self.progress.total.probe_yields += 1;
                    return self.save_job(c, id, state, Some(&page));
                }
                // 选格与普通选卡的游标只含值。同批取回时直接沿用，避免一次序列化和解析。
                // 融合探查可能附带对局副本，仍经原持久化路径隔离它们。
                return if !page.expensive() {
                    self.unopened(c, id, state, decisions, None)
                } else if matches!(
                    p.kind.as_str(),
                    "SelectPlace" | "SelectCard" | "SelectDisableField"
                ) {
                    self.unopened(c, id, state, decisions, Some(Box::new(page)))
                } else {
                    self.save_job(c, id, state, Some(&page))
                };
            }
            let answer = if empty_chain {
                crate::Answer::Pass
            } else {
                page.first().expect("唯一回答").clone()
            };
            if !empty_chain && page.charges_decision(&self.rules) {
                decisions += 1;
            }
            let mut e = Edge {
                parent: id,
                slot: 0,
                raw_slot: page.raw_slot(),
                forced: true,
                depth: depth + 1,
                decisions,
            };
            if let Some(pred) = tail.front() {
                let n = pred.passes.len() as u64;
                // 步数正好落在组内时，从手头的实局逐个回答，绝不越过预算。
                if n != 0
                    && (n >= self.room()
                        || n > remaining
                        || e.raw_slot.is_none()
                        || (!empty_chain
                            && (self.ram.is_none()
                                || self.progress.total.graph.as_ref().is_some_and(|g| {
                                    !graph::Step::capture(g, &state, &answer, &self.rules).plain()
                                }))))
                {
                    tail.clear();
                }
            }
            let applied = if tail.front().is_some_and(|pred| pred.answer == answer) {
                let mut predicted = tail.pop_front().unwrap();
                let n = predicted.passes.len() as u64;
                let projected = if n > 0 {
                    remaining -= n;
                    depth += n;
                    store::pass_log(
                        c,
                        &mut self.progress.total,
                        self.writes.as_mut().expect("压缩回答要求二进制写入缓存"),
                        &mut e,
                        predicted.passes,
                    )?
                } else {
                    None
                };
                let mut before = self
                    .progress
                    .total
                    .graph
                    .as_ref()
                    .map(|g| graph::Step::capture(g, &state, &answer, &self.rules));
                if let Some(step) = &mut before {
                    step.prepared = std::mem::take(&mut predicted.transition.prepared);
                }
                self.pool.retire(state);
                state = predicted.child;
                let landing = store::record(
                    c,
                    &mut self.progress.total,
                    &state,
                    e,
                    (projected.as_ref().unwrap_or(&view), predicted.transition),
                    self.writes.as_mut(),
                )?;
                let published = self.publish(c, &state, e, before, landing)?;
                self.progress.run.published_by_worker[predicted.worker] += n + 1;
                self.progress.total.parallel_steps += n + 1;
                self.progress.run.prefetched_forced += n + 1;
                profile::parallel(predicted.work_ns);
                Ok(published)
            } else {
                tail.clear();
                self.advance(c, &mut state, e, answer, &view)?
            };
            match applied {
                Ok((next, projection, back)) => {
                    page.account_at(c, id, &mut self.progress.total.reductions, self.ram)?;
                    store::closed(
                        c,
                        &mut self.progress.total,
                        id,
                        1,
                        seat,
                        self.writes.as_mut(),
                    )?;
                    if back {
                        return Ok(());
                    }
                    depth += 1;
                    id = next;
                    view = projection;
                }
                Err(why) => return self.fail(c, id, &page, why),
            }
        }
        if state.prompt().is_some() {
            self.unopened(c, id, state, decisions, None)?;
        }
        Ok(())
    }

    fn preview_menus(&self, parents: usize) -> BTreeMap<i64, super::pool::Preview> {
        let mut jobs = BTreeMap::new();
        if let Some(m) = self.ram
            && self.pool.size() > 0
            && self.rules.local_choices
            && self.rules.material_order == super::Materials::Combinations
            && self.rules.novelty.is_none()
            && !self.rules.optimize
            && crate::engine_options().parallel_fusion
            && self.room() > 16
        {
            m.next_menus(parents, self.progress.total.dispatches, |id| {
                if jobs.len() < self.pool.size().min(6)
                    && let Some(state) = self.hot.get(&id).or_else(|| self.reserved.get(&id))
                    && super::rules::combos::defer(state, &self.rules)
                    && let Some(v) = self.pool.preview(state)
                {
                    jobs.insert(id, v);
                }
            });
        }
        jobs
    }

    fn claim(
        &mut self,
        c: &Connection,
        previews: &mut BTreeMap<i64, super::pool::Preview>,
    ) -> Result<Option<Claimed>> {
        let Job {
            id,
            scene,
            depth,
            decisions,
            mut page,
        } = if let Some(m) = self.ram {
            m.take(&mut self.progress.total)?
        } else {
            self.frontier.take(
                c,
                &mut self.progress.total,
                self.progress.run.parent_claims == 0,
            )?
        };
        if let Some(cache) = &mut self.writes {
            cache.remember(id, scene);
        }
        let state = self.load(c, id)?;
        let seat = state.prompt().ok_or("待办指向终止节点")?.seat;
        let view = profile::timed("parent_scene", || Scene::read(state.engine()));
        // 一次多预取一项，明确下一页确实存在。暂停时保留尚未提交的答案。
        let before = serde_if_wide(&page)?;
        if let Err(e) = page.fill_at(
            &state,
            PAGE + 1,
            &self.rules,
            c,
            id,
            (self.ram, previews.remove(&id)),
        ) {
            let prior = match before {
                Some(b) => serde_json::from_slice(&b)?,
                None => Page::default(),
            };
            self.fail(c, id, &prior, e.to_string())?;
            return Ok(None);
        }
        if self.cut(c, id, &page, decisions)? {
            return Ok(None);
        }
        self.progress.total.width_lower_bound = self
            .progress
            .total
            .width_lower_bound
            .max(page.minimum_width() as u64);
        if !page.ready() && !page.complete() {
            self.progress.total.probe_yields += 1;
            self.save_job(c, id, Box::new(state), Some(&page))?;
            return Ok(None);
        }
        let state = Arc::new(state);
        self.progress.run.parent_claims += 1;
        Ok(Some(Claimed {
            id,
            depth,
            decisions,
            seat,
            page,
            state,
            view: Arc::new(view),
            prefetched: VecDeque::new(),
            cross: false,
        }))
    }
    fn task(&self, parent: i64, slot: usize) -> Task {
        Task {
            parent,
            slot,
            run: self.progress.run.number,
            root: self.progress.total.focus.as_ref().map_or(0, |f| f.root),
        }
    }
    fn room(&self) -> u64 {
        self.progress
            .run
            .limits
            .edges
            .unwrap_or(u64::MAX)
            .saturating_sub(self.progress.total.edges - self.progress.run.start_edges)
    }
    fn subtree_budget(&self) -> usize {
        if self.ram.is_none() || self.subtree < 2 {
            return 0;
        }
        let cfg = self.progress.run.limits;
        let mut n = self.subtree;
        // 同时在途至多 256 张票，加上最后一页的 15 项。预留普通跟进的完整配额。
        if cfg.edges.is_some() {
            let left = self.room() / 272;
            if left < AUTO_SLICE + 1 {
                return 0;
            }
            n = n.min(left as usize);
        }
        if self.progress.total.turns + self.progress.total.wins == 0 {
            n = n.min(96);
        }
        if cfg.memory_mb < 384
            || self.progress.run.private > cfg.memory_mb.saturating_mul(MIB * 3 / 4)
        {
            n = n.min(192);
        }
        n
    }
    fn schedule(
        &mut self,
        c: &Connection,
        parent: &mut Claimed,
        capacity: usize,
        replies: &mut Replies,
    ) -> Result<usize> {
        let count = parent.page.answers().take(PAGE.min(capacity)).count();
        if self.pool.size() == 0 {
            return Ok(count);
        }
        for (offset, answer) in parent.page.answers().take(count).enumerate() {
            let slot = parent.page.emitted + offset;
            // 多父节点时把第一项尽早交给工作线程，与其余父节点的恢复重叠。
            if (!parent.cross
                && offset == 0
                && (self.pool.size() == 1 || self.progress.run.limits.parents == 1))
                || parent.page.has_probe(answer)
                || (self.progress.total.ahead != 0
                    && if let Some(m) = self.ram {
                        m.picked(parent.id, slot)
                    } else {
                        c.prepare_cached(
                            "SELECT EXISTS(SELECT 1 FROM picked WHERE parent=?1 AND slot=?2)",
                        )?
                        .query_row(rusqlite::params![parent.id, slot], |r| r.get::<_, bool>(0))?
                    })
            {
                parent.prefetched.push_back(None);
                continue;
            }
            let task = self.task(parent.id, slot);
            let plain = self.ram.is_some()
                && self.progress.total.graph.as_ref().is_none_or(|g| {
                    graph::Step::capture(g, &parent.state, answer, &self.rules).plain()
                });
            // 为整批所有在途票号预留最坏预算，靠近限额就恢复原先的逐条提交。
            let budget = if plain
                && parent.depth >= 3
                && !super::pool::empty_chain(&parent.state)
                && parent.page.raw_slots().nth(offset) == Some(Some(slot))
            {
                self.subtree_budget()
            } else {
                0
            };
            parent.prefetched.push_back(Some(self.pool.submit(
                task,
                &parent.state,
                Arc::clone(&parent.view),
                answer.clone(),
                (plain, budget),
                replies,
            )?));
        }
        Ok(count)
    }
    // 一批父菜单的尾部经常只剩一棵大子树。保持有限的在途窗口，按领取顺序发布，
    // 每归还一个父菜单就补充任务。每个接收端独立封口，异常退出不会挂起其它菜单。
    fn stream(&mut self, c: &Connection, parents: usize) -> Result<usize> {
        let cfg = self.progress.run.limits;
        let mut flying = VecDeque::new();
        let mut published_jobs = 0usize;
        let mut tickets = 0;
        let mut taken = 0;
        let mut previews = BTreeMap::new();
        // 按已完成的规则量收批。用墙钟排空窗口会使同一限步搜索随线程速度改换分支。
        // 外层仍按时间提交，暂停、内存和时间上限由 stop_now 单独处理。
        let initial = self.progress.run.subtree.evaluated;
        let limit = cfg.commit_ms.min(200) * 64 * (cfg.threads.saturating_sub(1).max(1) as u64);
        let seek_first = self.progress.total.wins + self.progress.total.turns == 0;
        let base = self.progress.total.edges;
        let mut drain = false;
        let capacity = if seek_first {
            cfg.threads.saturating_mul(2).min(32)
        } else if cfg.memory_mb < 384 {
            32
        } else {
            parents.saturating_mul(4).min(256)
        };
        loop {
            drain |= self.stop_now()
                || self.progress.run.subtree.evaluated - initial >= limit
                || taken >= 2048
                || self.progress.total.edges - base >= 16384
                || (seek_first && self.progress.total.wins + self.progress.total.turns > 0);
            while !drain
                && flying.len() < parents
                && tickets < capacity
                && self.progress.total.available() > 0
            {
                taken += 1;
                if let Some(mut job) = self.claim(c, &mut previews)? {
                    let mut replies = Replies::new(job.page.minimum_width().min(PAGE));
                    job.cross = !flying.is_empty();
                    let n = self.schedule(c, &mut job, PAGE, &mut replies)?;
                    replies.seal();
                    tickets += n;
                    flying.push_back((job, replies, n));
                }
                if self.stop_now() || taken >= 2048 {
                    drain = true
                }
            }
            self.progress.run.max_active_parents =
                self.progress.run.max_active_parents.max(flying.len());
            // 仅为已由工作线程求出摘要的后续准备候选。预测并不认领置换表，
            // 正式落图时仍按候选次序核对，未就绪时无需等待。
            if published_jobs.is_multiple_of(4)
                && cfg.replay_ahead != 0
                && cfg.threads >= 4
                && self.progress.total.graph.as_ref().is_some_and(|g| {
                    g.cold_checks >= 24 && g.cold_checks * 64 >= self.progress.total.edges
                })
                && let Some(mem) = self.ram
            {
                let limit = (cfg.replay_ahead * 6)
                    .min(96)
                    .min(self.admission.capacity() / 8);
                if self.comparisons.len() < limit {
                    let mut ids = Vec::new();
                    for (_, batch, _) in flying.iter_mut().take(cfg.replay_ahead.min(32) + 4) {
                        batch.probe(mem, &mut ids);
                    }
                    if !ids.is_empty() {
                        self.prepare_ids(c, ids, limit, true)?;
                    }
                }
            }
            if !drain
                && published_jobs.is_multiple_of(4)
                && self.progress.total.keyframes.load_misses > 0
            {
                self.prepare_recovery(c, parents)?;
            }
            let Some((job, mut replies, n)) = flying.pop_front() else {
                break;
            };
            tickets -= n;
            published_jobs += 1;
            let predictions = std::mem::take(&mut replies.predictions);
            if self.stop_now() {
                self.progress.run.parents_returned += 1;
                drop(replies);
                self.save_job(
                    c,
                    job.id,
                    Box::new(Arc::unwrap_or_clone(job.state)),
                    Some(&job.page),
                )?;
            } else {
                self.execute(c, job, &mut replies)?;
            }
            for id in predictions {
                self.comparisons.remove(&id);
            }
        }
        Ok(taken.max(1))
    }
    // 任务领取、归还与最终入图在同一个 SQLite 事务内。工作线程没有发布权。
    fn dispatch(&mut self, c: &Connection) -> Result<usize> {
        let cfg = self.progress.run.limits;
        let batching = self.subtree_budget() > 1;
        let parents = if cfg.threads <= 1 {
            1
        } else if cfg.parents == 0 {
            // 材料规划和独立动作需要前面菜单的结果，保留较短的在途队列。
            // 无此依赖时同时调度更多父节点，让规则计算跟上主线程。
            if batching {
                self.window.size(&mut self.progress.run)
            } else if cfg.memory_mb < 256 {
                cfg.threads.min(4)
            } else if cfg.memory_mb < 384
                || self.rules.commute
                || self.rules.tracks()
                || self.rules.material_order == super::Materials::Combinations
            {
                (cfg.threads * 3).min(12)
            } else {
                (cfg.threads * 6).min(32)
            }
        } else {
            cfg.parents
        };
        if batching && parents > 1 {
            return self.stream(c, parents);
        }
        let mut batch = VecDeque::new();
        let mut capacity =
            self.room()
                .min((parents.saturating_mul(4).clamp(PAGE, 128)) as u64) as usize;
        let mut replies = Replies::new(if cfg.threads > 1 { capacity } else { 0 });
        let mut previews = self.preview_menus(parents);
        let mut taken = 0;
        for _ in 0..parents {
            if capacity == 0 || self.progress.total.available() == 0 || self.stop_now() {
                break;
            }
            taken += 1;
            if let Some(mut job) = self.claim(c, &mut previews)? {
                job.cross = !batch.is_empty();
                capacity =
                    capacity.saturating_sub(self.schedule(c, &mut job, capacity, &mut replies)?);
                // 先发布已知的连续盖放，才能在反向前缀上消费交换见证。
                let creates_pair = self.rules.local_choices
                    && self.rules.commute
                    && self.rules.early_zones
                    && job
                        .state
                        .prompt()
                        .is_some_and(|p| p.kind == "SelectIdleCmd")
                    && job.page.answers().any(|a| {
                        matches!(
                            a,
                            crate::Answer::Command {
                                command: crate::Command::SetSpell,
                                ..
                            }
                        )
                    })
                    && super::memory::secondary::Blob::Path(job.id)
                        .read(c, self.ram)?
                        .is_some();
                batch.push_back(job);
                if creates_pair {
                    break;
                }
            }
        }
        self.progress.run.max_active_parents =
            self.progress.run.max_active_parents.max(batch.len());
        replies.seal();
        self.prepare_recovery(c, parents)?;
        while let Some(job) = batch.pop_front() {
            if self.stop_now() {
                self.progress.total.speculative_steps +=
                    job.prefetched.iter().flatten().count() as u64;
                self.progress.run.parents_returned += 1;
                drop(job.prefetched);
                self.save_job(
                    c,
                    job.id,
                    Box::new(Arc::unwrap_or_clone(job.state)),
                    Some(&job.page),
                )?;
            } else {
                self.execute(c, job, &mut replies)?;
            }
        }
        Ok(taken.max(1))
    }
    fn publish_subtree(&mut self, c: &Connection, e: Edge, mut node: subtree::Node) -> Result<()> {
        let id = i64::try_from(self.progress.total.nodes)?;
        let target = node.representative(id);
        let writes = self.writes.as_mut().ok_or("批量展开缺少写入队列")?;
        store::subtree_node(c, &mut self.progress.total, writes, e, &mut node)?;
        if let Some(target) = target {
            let g = self.progress.total.graph.as_mut().ok_or("缺少搜索图")?;
            graph::redirect(c, g, id, target, graph::Reason::Verified, self.ram)?;
            self.progress.run.subtree.reused += 1;
            profile::edge(id, false);
            return Ok(());
        }
        if let Some(open) = node.open {
            let (child, keys) = *open;
            self.progress.run.subtree.open += 1;
            let (_, _, linked) = self.publish(
                c,
                &child,
                e,
                Some(graph::Step::prepared(keys)),
                (id, node.view, false),
            )?;
            if !linked {
                self.unopened(c, id, child, e.decisions, None)?;
            }
            return Ok(());
        }
        let subtree::Landing::Wait(seat, ..) = node.landing else {
            profile::edge(id, true);
            return Ok(());
        };
        profile::edge(id, false);
        let width = node.children.len();
        store::closed(c, &mut self.progress.total, id, width, seat, Some(writes))?;
        let forced = width == 1;
        for (slot, child) in node.children.into_iter().enumerate() {
            let next = Edge {
                parent: id,
                slot,
                raw_slot: Some(slot),
                forced,
                depth: e.depth + 1,
                decisions: e.decisions + u64::from(!forced),
            };
            self.publish_subtree(c, next, child)?;
        }
        Ok(())
    }

    fn accept_subtree(
        &mut self,
        c: &Connection,
        e: Edge,
        tree: subtree::Batch,
        worker: usize,
        cross: bool,
    ) -> Result<()> {
        if tree.count as u64 > self.room() {
            return Err("批量回答超出本次边预算".into());
        }
        let before = self.progress.total.edges;
        let run = &mut self.progress.run;
        run.subtree.classes += tree.added.classes;
        run.subtree.resets += tree.added.resets;
        run.subtree.deferred += tree.added.deferred;
        run.subtree.retries += tree.added.retries;
        run.subtree.recovered += tree.added.recovered;
        run.subtree.eager_steps += tree.added.eager_steps;
        run.subtree.batches += 1;
        run.subtree.evaluated += tree.count as u64;
        let prior = profile::parallel_time();
        self.publish_subtree(c, e, tree.root)?;
        let count = self.progress.total.edges - before;
        profile::proof_steps(tree.count as u64 - count, tree.work_ns, prior);
        self.progress.total.parallel_steps += count;
        let run = &mut self.progress.run;
        run.published_by_worker[worker] += count;
        run.cross_parent_steps += u64::from(cross);
        run.subtree.stored += count;
        Ok(())
    }

    fn execute(&mut self, c: &Connection, job: Claimed, replies: &mut Replies) -> Result<()> {
        let Claimed {
            id,
            depth,
            decisions,
            seat,
            mut page,
            state,
            view,
            mut prefetched,
            cross,
        } = job;
        let mut source = Some(state);
        let mut sent = 0;
        while sent < PAGE && page.ready() && !self.stop_now() {
            if super::focus::consume_picked(
                c,
                &mut self.progress.total,
                id,
                page.emitted,
                self.ram,
            )? {
                prefetched.pop_front();
                page.accept();
                sent += 1;
                continue;
            }
            let forced = page.unique();
            let action = page.first().expect("已预取的回答").clone();
            let mut e = Edge {
                parent: id,
                slot: page.emitted,
                raw_slot: page.raw_slot(),
                forced,
                depth: depth + 1,
                decisions: decisions + u64::from(page.charges_decision(&self.rules)),
            };
            let mut child;
            let mut tail = VecDeque::new();
            let ready = if let Some(Some(serial)) = prefetched.pop_front() {
                match profile::timed("worker_wait", || replies.receive(serial))? {
                    Output::Single(r) => Some(r),
                    Output::Subtree { task, worker, tree } => {
                        if task != self.task(id, page.emitted) {
                            return Err("批量回答票号不一致".into());
                        }
                        // 领取后前面的任务可能已经消耗预算。票号仍有效，入口未改写，
                        // 重新走本次单边即可精确停在指定回答数。
                        if tree.count as u64 > self.room() {
                            None
                        } else {
                            self.accept_subtree(c, e, tree, worker, cross)?;
                            page.accept();
                            sent += 1;
                            continue;
                        }
                    }
                }
            } else {
                let base = source.as_ref().unwrap();
                let result = if let Some(probe) = page.take_probe(&action) {
                    self.progress.total.reductions.fusion_prefix_reuses += 1;
                    Some(Ok((probe.child, probe.transition)))
                } else if !forced && base.can_fork_effect() {
                    Some(store::fork(base, action.clone(), &view, "rule_step"))
                } else {
                    None
                };
                result.map(|result| Ready {
                    task: self.task(id, page.emitted),
                    worker: 0,
                    lead: vec![],
                    work_ns: 0,
                    result,
                    tail: VecDeque::new(),
                })
            };
            let ready = ready.filter(|r| {
                r.lead.is_empty()
                    || (r.result.is_ok()
                        && e.raw_slot.is_some()
                        && self.room() > r.lead.len() as u64)
            });
            let result = if let Some(ready) = ready {
                if ready.task != self.task(id, page.emitted) {
                    return Err("并行任务的轮次、入口或动作下标不一致".into());
                }
                tail = ready.tail;
                let parent = source.as_ref().expect("分叉原局面");
                let mut step = self
                    .progress
                    .total
                    .graph
                    .as_ref()
                    .map(|g| graph::Step::capture(g, parent, &action, &self.rules));
                match ready.result {
                    Ok((next, mut t)) => {
                        let extra = ready.lead.len() as u64;
                        let projected = if extra > 0 {
                            store::pass_log(
                                c,
                                &mut self.progress.total,
                                self.writes.as_mut().expect("连续放行需要写入缓存"),
                                &mut e,
                                ready.lead,
                            )?
                        } else {
                            None
                        };
                        if let Some(s) = &mut step {
                            s.prepared = std::mem::take(&mut t.prepared);
                        }
                        child = next;
                        let landing = store::record(
                            c,
                            &mut self.progress.total,
                            &child,
                            e,
                            (projected.as_ref().unwrap_or(&view), t),
                            self.writes.as_mut(),
                        )?;
                        let published = self.publish(c, &child, e, step, landing)?;
                        if ready.worker != 0 {
                            self.progress.total.parallel_steps += 1 + extra;
                            self.progress.run.prefetched_forced += extra;
                            profile::parallel(ready.work_ns);
                            self.progress.run.published_by_worker[ready.worker] += 1 + extra;
                            self.progress.run.cross_parent_steps += u64::from(cross);
                        }
                        Ok(published)
                    }
                    Err(err) => return self.fail(c, id, &page, err),
                }
            } else {
                child = Box::new(if forced {
                    Arc::into_inner(source.take().unwrap()).expect("唯一动作无其他工作线程引用")
                } else {
                    profile::timed("snapshot", || source.as_ref().unwrap().snapshot())
                });
                self.advance(c, &mut child, e, action, &view)?
            };
            let (next, projection, back) = match result {
                Err(why) => {
                    self.progress.total.speculative_steps +=
                        prefetched.iter().flatten().count() as u64;
                    return self.fail(c, id, &page, why);
                }
                Ok(x) => x,
            };
            page.accept();
            sent += 1;
            if !back {
                self.follow_unique(c, next, child, projection, e, tail)?;
            }
        }
        self.progress.total.speculative_steps += prefetched.iter().flatten().count() as u64;
        if page.complete() {
            page.account_at(c, id, &mut self.progress.total.reductions, self.ram)?;
            store::closed(
                c,
                &mut self.progress.total,
                id,
                page.emitted,
                seat,
                self.writes.as_mut(),
            )?;
            if let Some(parent) = source.and_then(Arc::into_inner) {
                self.keep(id, Box::new(parent), false);
            }
        } else {
            self.save_job(
                c,
                id,
                Box::new(Arc::unwrap_or_clone(
                    source.ok_or("唯一回答未完成且原局面已释放")?,
                )),
                Some(&page),
            )?;
        }
        Ok(())
    }
}

fn serde_if_wide(page: &Page) -> Result<Option<Vec<u8>>> {
    Ok(if page.emitted > 0 || (!page.ready() && page.expensive()) {
        Some(serde_json::to_vec(page)?)
    } else {
        None
    })
}

impl Worker<'_> {
    fn mark(&mut self, finishing: bool) {
        self.memory();
        let elapsed = self.start.elapsed();
        let held = self.held();
        let p = &mut self.progress;
        p.run.hot_nodes = held;
        p.total.keyframes.live_limit = self.admission.capacity();
        let background = p.run.published_by_worker.iter().skip(1).sum::<u64>();
        p.run.published_by_worker[0] =
            (p.total.edges - p.run.start_edges).saturating_sub(background);
        p.run.elapsed_ms = elapsed.as_millis() as u64;
        p.run.updated_unix_ms = unix_ms();
        p.total.elapsed_ms = self.previous_ms + p.run.elapsed_ms;
        p.run.rate =
            (p.total.edges - p.run.start_edges) as f64 / elapsed.as_secs_f64().max(0.000001);
        if self.last_rate.0.elapsed() >= Duration::from_millis(250) || finishing {
            let d = self.last_rate.0.elapsed().as_secs_f64();
            if d > 0.01 || p.run.interval_rate == 0. {
                p.run.interval_rate = (p.total.edges - self.last_rate.1) as f64 / d.max(0.000001);
            }
            self.last_rate = (Instant::now(), p.total.edges);
        }
    }
}

pub(super) fn run(
    session: &Session,
    mut limits: Limits,
    mut output: impl FnMut(&Progress),
) -> Result<Progress> {
    if limits.memory_mb == 0 || limits.disk_mb == 0 {
        return Err("内存和磁盘预算至少为 1 MiB".into());
    }
    if !(1..=500).contains(&limits.commit_ms) {
        return Err("事务间隔需在 1 到 500 毫秒之间".into());
    }
    let c = &session.db;
    let mut p = store::progress(c)?;
    profile::timed("entry_audit", || {
        store::audit(c, &p.total, p.total.pending + p.total.blocked == 0)
    })?;
    if p.total.available() == 0 && (!limits.retry || p.total.stalled() == 0) {
        return Ok(p);
    }
    let start = Instant::now();
    let now = unix_ms();
    let number = p.run.number + 1;
    let reason = super::memory::eligibility(&p, limits);
    let can_batch = reason.is_none() && subtree::enabled(&p.total, limits);
    if can_batch && limits.auto_threads && limits.memory_mb >= 384 {
        limits.threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(16));
    }
    let previous_ms = p.total.elapsed_ms;
    let baseline = p.total.edges;
    let before_speculative = p.total.speculative_steps;
    p.run = Run {
        number,
        started_unix_ms: now,
        updated_unix_ms: now,
        status: "running".into(),
        reason: "active".into(),
        pid: std::process::id(),
        limits,
        start_edges: baseline,
        published_by_worker: vec![0; limits.threads],
        ..Run::default()
    };
    let pause = session.dir.join(format!("pause-{number}.request"));
    let mut checkpoint = if limits.async_checkpoint {
        Some(super::checkpoint::Writer::start(
            c,
            &session.dir,
            limits.disk_mb,
            limits.wal_batches,
        )?)
    } else {
        None
    };
    if let Some(g) = &mut p.total.graph {
        g.focused = p.total.focus.is_some();
        let _span = profile::span("index_warmup");
        g.warm(
            c,
            limits.tt_mb.min(limits.memory_mb / 4).min(1024),
            &p.total.rules,
        )?;
    }
    p.run.pipeline.reason = reason.map(str::to_owned);
    let memory = if reason.is_none() {
        Some(super::memory::Memory::new(c, &p.total)?)
    } else {
        None
    };
    let mut writer = if memory.is_some() {
        Some(super::memory::Writer::new(&session.dir)?)
    } else {
        None
    };
    p.run.pipeline.active = writer.is_some();
    p.run.pipeline.bytes = store::bytes(c)?;
    let mut writes = store::WriteCache::open(c, limits.memory_mb)?;
    if let Some(ram) = &memory {
        writes.memory = Some(ram);
        ram.seed(c, &mut writes, &p.total)?;
    }
    let admission = super::cache::Admission::new(
        limits,
        p.total
            .replayed_edges
            .saturating_add(p.total.graph.as_ref().map_or(0, |g| g.proof_steps)),
        p.total.keyframes.comparison_hits,
    );
    let mut worker = Worker {
        root: &session.root,
        ram: memory.as_ref(),
        rules: Arc::new(p.total.rules.clone()),
        window: ParentWindow::default(),
        subtree: if can_batch {
            limits
                .subtree
                .min(if limits.ms.is_some() { 192 } else { 2048 })
        } else {
            0
        },
        pool: profile::timed("worker_start", || {
            super::pool::Pool::start(
                limits,
                &p.total.rules,
                p.total.graph.as_ref(),
                limits.adaptive_cache,
            )
        })?,
        progress: p,
        writes: Some(writes),
        frontier: store::Frontier::default(),
        hot: BTreeMap::new(),
        ahead: BTreeMap::new(),
        comparisons: BTreeMap::new(),
        prefixes: super::cache::Prefixes::default(),
        admission,
        reserved: BTreeMap::new(),
        start,
        previous_ms,
        last_check: start - Duration::from_secs(1),
        last_rate: (start, baseline),
        pause,
        halt: None,
    };
    if let Some(cache) = &mut worker.writes {
        cache.enable_views(limits.view_cache_mb.min(limits.memory_mb / 16));
    }
    let tx = c.unchecked_transaction()?;
    profile::start_run(&tx, &worker.progress)?;
    if limits.retry {
        store::retry(&tx, &mut worker.progress.total)?;
    }
    worker.mark(false);
    store::save_progress(&tx, &worker.progress)?;
    profile::timed("transaction_commit", || tx.commit())?;
    let mut last_output = start;
    // 让快速搜索也以时间窗口为主。低内存和小磁盘预算仍按小批提交。
    let scale = if worker.ram.is_some()
        && !limits.short()
        && limits.memory_mb >= 384
        && limits.disk_mb >= 512
    {
        8
    } else if limits.memory_mb >= 256 && limits.disk_mb >= 256 {
        4
    } else {
        1
    };
    let max_edges = (TRANSACTION_EDGES * scale * limits.commit_ms / 80).clamp(16, 4096 * scale);
    let max_jobs = (256 * scale * limits.commit_ms / 80).clamp(4, 1024 * scale) as usize;
    let graph_budget = limits.memory_mb.saturating_mul(MIB) / 4;
    let graph_budget = if limits.graph_mb == 0 {
        graph_budget
    } else {
        graph_budget.min(limits.graph_mb.saturating_mul(MIB))
    };
    let initial_terminals = worker.progress.total.turns + worker.progress.total.wins;
    let mut visible = false;
    let mut pressure = 0u32;
    let mut last_rotation = worker.progress.total.nodes;
    let mut released = false;
    loop {
        let t = Instant::now();
        let mut topology = None;
        let mut tx = if worker.ram.is_none() {
            Some(c.unchecked_transaction()?)
        } else {
            None
        };
        let before = worker.progress.total.edges;
        let mut jobs = 0;
        let mut next_disk_check = 0;
        while worker.progress.total.available() > 0 && !worker.stop_now() {
            if worker.ram.is_none() && jobs >= next_disk_check {
                next_disk_check = jobs + 16;
                if store::bytes(c)? >= limits.disk_mb.saturating_mul(MIB) {
                    worker.halt = Some("disk_budget");
                    break;
                }
            }
            jobs += profile::timed("dispatch", || worker.dispatch(c))?;
            // 首个终止点尽快可读。后续进度按批落库，暂停请求、预算与错误仍走原来的事务边界。
            if (!visible
                && worker.progress.total.turns + worker.progress.total.wins > initial_terminals)
                || worker.progress.total.edges - before >= max_edges
                || jobs >= max_jobs
                || t.elapsed()
                    >= Duration::from_millis(if before == baseline {
                        limits.commit_ms.min(24)
                    } else {
                        limits.commit_ms
                    })
            {
                break;
            }
        }
        worker.frontier.flush(c)?;
        if worker.halt.is_some() || worker.progress.total.available() == 0 {
            profile::timed("cache_release", || worker.release_frames());
        }
        if let Some(cache) = &mut worker.writes {
            profile::timed("scene_flush", || cache.flush(c))?;
        }
        if let Some(ram) = worker.ram {
            let w = writer.as_mut().expect("活动写入者");
            if w.wait(&mut worker.progress.run.pipeline)?
                && let Some(check) = checkpoint.as_mut()
                && !check.submitted()?
            {
                worker.halt = Some("wal_backlog");
            }
            if worker.progress.run.pipeline.bytes >= limits.disk_mb.saturating_mul(MIB) {
                worker.halt = Some("disk_budget");
            }
            let terminal =
                worker.progress.total.turns + worker.progress.total.wins > initial_terminals;
            let bytes = ram.size(worker.writes.as_ref().map_or(0, store::WriteCache::bytes));
            let info = &mut worker.progress.run.pipeline;
            info.memory_high_water = info.memory_high_water.max(bytes);
            let index_bytes = ram.index_bytes();
            info.tt_peak = info.tt_peak.max(index_bytes);
            info.in_memory_reads = ram.reads();
            [
                info.field_rejections,
                info.callback_rejections,
                info.selection_rejections,
                info.strict_rejections,
            ] = ram.rejections();
            worker.mark(false);
            let mut finish = worker.halt.is_some() || worker.progress.total.available() == 0;
            let budget = limits.memory_mb.saturating_mul(MIB);
            // 一次短峰值不应让整次搜索永久退回逐条写库。先回收可重建数据，
            // 再只轮换历史页。持续逼近预算或磁盘不足时，仍保留直接写库路径。
            if !finish && worker.progress.run.private > budget / 10 * 7 {
                pressure = pressure.saturating_add(1);
                if pressure == 1 {
                    worker.ahead.clear();
                    worker.comparisons.clear();
                    worker.trim(worker.held() * 3 / 4);
                    worker.pool.reclaim();
                    if ram.release_topology() {
                        worker.progress.run.pipeline.topology_released = true;
                    }
                    worker.progress.run.pipeline.pressure_reliefs += 1;
                    worker.memory();
                }
                if pressure >= 2 && worker.progress.run.private > budget / 10 * 8 && !released {
                    worker.pool.release_proofs();
                    worker.progress.run.pipeline.pressure_reliefs += 1;
                    released = true;
                    worker.memory();
                }
            } else if worker.progress.run.private < budget / 20 * 13 {
                pressure = 0;
                released = false;
            }
            let high = pressure >= 2
                && worker.progress.run.private > budget / 20 * 17
                && worker.progress.total.nodes.saturating_sub(last_rotation) >= 65_536;
            let segment = bytes > graph_budget || high;
            let spill = (pressure >= 4 && worker.progress.run.private > budget / 10 * 9)
                || worker.progress.run.pipeline.bytes.saturating_add(24 * MIB)
                    > limits.disk_mb.saturating_mul(MIB);
            let rotate = index_bytes >= limits.tt_mb.min(limits.memory_mb / 4).saturating_mul(MIB);
            if finish {
                // 最后一批和终局审计在同一事务内提交，崩溃时不会留下零待办的 running 状态。
                writer
                    .take()
                    .unwrap()
                    .finish(&mut worker.progress.run.pipeline)?;
                tx = Some(c.unchecked_transaction()?);
                profile::timed("writer_finish", || {
                    super::memory::flush_last(c, ram, &mut worker.progress)
                })?;
                if worker.progress.total.pending + worker.progress.total.blocked == 0 {
                    topology = ram.take_topology();
                    worker.progress.run.pipeline.in_memory_audit = topology.is_some();
                }
            } else {
                w.send(ram, &mut worker.progress, terminal)?;
                if spill || rotate || segment || !visible {
                    w.wait(&mut worker.progress.run.pipeline)?;
                    if let Some(check) = checkpoint.as_mut()
                        && !check.submitted()?
                    {
                        worker.halt = Some("wal_backlog");
                        finish = true;
                    }
                    if rotate && !segment {
                        ram.rotate_index();
                        worker.progress.run.pipeline.tt_rotations += 1;
                    }
                }
            }
            visible |= terminal;
            if spill || finish || segment {
                worker.ahead.clear();
                worker.comparisons.clear();
                if (spill || finish)
                    && let Some(w) = writer.take()
                {
                    w.finish(&mut worker.progress.run.pipeline)?;
                }
                if spill || finish {
                    ram.clear();
                    worker.ram = None;
                    if !finish {
                        worker.subtree = 0;
                        worker.pool.release_proofs();
                        worker.progress.run.pipeline.reason = Some("spill".into());
                    }
                } else {
                    let keep_index = !rotate && !high && index_bytes < graph_budget / 3;
                    ram.rotate(keep_index);
                    if keep_index {
                        worker.progress.run.pipeline.history_rotations += 1;
                    }
                    last_rotation = worker.progress.total.nodes;
                    worker.progress.run.pipeline.segments += 1;
                }
                worker.writes = if finish {
                    None
                } else {
                    let mut w = store::WriteCache::open(c, limits.memory_mb)?;
                    w.memory = worker.ram;
                    w.enable_views(limits.view_cache_mb.min(limits.memory_mb / 16));
                    Some(w)
                };
            }
            if !finish {
                profile::committed(&worker.progress, false);
                if limits.progress_ms > 0
                    && last_output.elapsed() >= Duration::from_millis(limits.progress_ms)
                {
                    profile::timed("progress_output", || output(&worker.progress));
                    last_output = Instant::now();
                }
                continue;
            }
        }
        let tx = match tx {
            Some(t) => t,
            None => c.unchecked_transaction()?,
        };
        let finish = worker.halt.is_some() || worker.progress.total.available() == 0;
        if finish {
            let mut done = profile::timed("worker_join", || worker.pool.finish())?;
            let published = worker
                .progress
                .run
                .published_by_worker
                .iter()
                .skip(1)
                .sum::<u64>();
            done[0] = worker.progress.total.edges - baseline - published;
            let folded = worker.progress.run.subtree.evaluated - worker.progress.run.subtree.stored;
            worker.progress.total.speculative_steps =
                before_speculative + done.iter().skip(1).sum::<u64>() - published - folded;
            worker.progress.run.computed_by_worker = done;
            if let Some(writer) = checkpoint.take() {
                worker.progress.run.checkpoints = Some(writer.finish()?);
            }
            if worker.progress.total.pending + worker.progress.total.blocked == 0 {
                worker.memory();
                profile::timed("cache_release", || {
                    worker.hot.clear();
                    worker.reserved.clear();
                    worker.prefixes = super::cache::Prefixes::default();
                    worker.writes = None;
                });
            }
            let p = &mut worker.progress;
            if p.total.pending + p.total.blocked == 0 {
                profile::timed("final_audit", || {
                    store::audit_inner(&tx, &p.total, true, p.total.graph.is_some())
                })?;
                if let Some(g) = &mut p.total.graph {
                    let summary = profile::timed("components", || {
                        graph::report::finish_graph(&tx, p.total.nodes, g.links, 8, topology)
                    })?;
                    if !summary.complete {
                        return Err("图仍有可达的未展开点".into());
                    }
                    g.completion = Some(summary);
                }
                if p.total.rules.constrained() || p.total.reductions.scoped() {
                    p.run.status = "scope_complete".into();
                    p.run.reason = "restricted_search".into();
                } else if p.total.graph.as_ref().is_some_and(|g| g.scoped()) {
                    p.run.status = "scope_complete".into();
                    p.run.reason = "graph_policy".into();
                } else {
                    p.run.status = "complete".into();
                    p.run.reason = "all_responses".into();
                }
            } else if p.total.pending == 0 {
                p.run.status = "blocked".into();
                p.run.reason = "unresolved_prompts".into();
            } else {
                p.run.status = "paused".into();
                p.run.reason = worker.halt.unwrap_or("pause_requested").into();
            }
            if p.total.focus.is_some() && p.total.available() == 0 {
                super::focus::mark(&tx, p)?;
            }
        }
        worker.mark(finish);
        worker.progress.run.pipeline.bytes = store::bytes(&tx)?;
        store::save_progress(&tx, &worker.progress)?;
        profile::timed("profile_flush", || profile::flush(&tx, &worker.progress))?;
        profile::timed("transaction_commit", || tx.commit())?;
        profile::committed(&worker.progress, finish);
        if let Some(writer) = &mut checkpoint
            && !writer.submitted()?
        {
            worker.halt = Some("wal_backlog");
        }
        visible |= worker.progress.total.turns + worker.progress.total.wins > initial_terminals;
        if limits.progress_ms > 0
            && last_output.elapsed() >= Duration::from_millis(limits.progress_ms)
        {
            profile::timed("progress_output", || output(&worker.progress));
            last_output = Instant::now();
        }
        if finish {
            break;
        }
    }
    let progress = worker.progress;
    profile::timed("worker_shutdown", || {
        drop((
            worker.pool,
            worker.hot,
            worker.reserved,
            worker.prefixes,
            worker.writes,
        ))
    });
    Ok(progress)
}
