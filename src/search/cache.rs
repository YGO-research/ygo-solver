//! 以真实节点为键。前缀命中时延长保留时间，权重来自最近一次恢复成本和复用次数。
use super::{Limits, NodeId, State, Stats, profile};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct KeyframeStats {
    pub retained: u64,
    pub skipped_closed: u64,
    pub skipped_probes: u64,
    pub loads: u64,
    pub direct_hits: u64,
    pub prefix_hits: u64,
    pub comparison_hits: u64,
    pub recovered_steps: u64,
    pub avoided_prefix_steps: u64,
    pub hit_after_eviction: u64,
    pub peak_live: usize,
    pub live_limit: usize,
    pub resizes: u64,
    pub expansions: u64,
    pub contractions: u64,
    pub pressure_drops: u64,
    pub pressure_limit: usize,
    pub pressure_relaxations: u64,
    pub growth_deferred: u64,
    pub budget_limited: u64,
    pub released_on_workers: u64,
    pub early_sources: u64,
    pub early_hits: u64,
    pub peak_limit: usize,
    pub load_misses: u64,
    pub inline_steps: u64,
    pub inline_runs: u64,
    pub longest_run: usize,
}

/// 只记最近被淘汰的节点号，不留对局。编号覆盖只影响缓存决策。
/// 首次遇到的判重目标通常只比较一次，第二次需要它才值得保留副本。
pub(super) struct Admission {
    adaptive: bool,
    capacity: usize,
    ceiling: usize,
    recent: Vec<NodeId>,
    probes: Vec<NodeId>,
    requests: u32,
    misses: u32,
    hits: u32,
    recent_closed: bool,
    previous_comparisons: u64,
    last_replay: u64,
    private: u64,
    budget: u64,
    quiet: u8,
    cooldown: u8,
    pressure_cap: usize,
    next_drop: u64,
    relief: u8,
}
impl Admission {
    pub fn new(limits: Limits, last_replay: u64, previous_comparisons: u64) -> Self {
        let ceiling = limits.cache_nodes;
        let adaptive = limits.adaptive_cache && ceiling > 0;
        let size = if adaptive {
            ceiling.clamp(512, 16384).next_power_of_two() * 4
        } else {
            0
        };
        Self {
            adaptive,
            ceiling,
            capacity: if adaptive { ceiling.min(512) } else { ceiling },
            recent: vec![-1; size],
            probes: vec![-1; size],
            requests: 0,
            misses: 0,
            hits: 0,
            recent_closed: true,
            previous_comparisons,
            last_replay,
            private: 0,
            budget: limits.memory_mb.saturating_mul(super::MIB),
            quiet: 0,
            cooldown: 0,
            pressure_cap: ceiling,
            next_drop: 0,
            relief: 0,
        }
    }
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn reserve_limit(&self) -> usize {
        if self.adaptive {
            self.capacity / 6
        } else {
            self.capacity / 8
        }
    }
    pub fn keep_closed(&self) -> bool {
        !self.adaptive || self.recent_closed
    }
    pub fn prefix_limit(&self, cap: usize) -> usize {
        if self.adaptive {
            (cap / 4).min(1024)
        } else {
            (cap / 8).min(512)
        }
    }
    pub fn evicted(&mut self, id: NodeId) {
        if self.adaptive {
            let i = (id as usize) & (self.recent.len() - 1);
            self.recent[i] = id;
        }
    }
    pub fn admit_probe(&mut self, id: NodeId) -> bool {
        if !self.adaptive {
            return true;
        }
        let i = (id as usize) & (self.probes.len() - 1);
        std::mem::replace(&mut self.probes[i], id) == id
    }
    fn resize(&mut self, n: usize, stats: &mut KeyframeStats) {
        let target = n.min(self.ceiling);
        if self.capacity != target {
            stats.resizes += 1;
            stats.expansions += u64::from(self.capacity < target);
            stats.contractions += u64::from(self.capacity > target);
            self.capacity = target;
        }
        stats.peak_limit = stats.peak_limit.max(self.capacity);
    }

    /// 按进程私有内存施加反压，预留在途对局、图索引扩容和提交批次的空间。
    pub fn sample(&mut self, private: u64, stats: &mut KeyframeStats) -> bool {
        self.private = private;
        if private < self.budget / 10 * 6 {
            self.next_drop = 0;
        }
        stats.pressure_limit = self.pressure_cap;
        stats.peak_limit = stats.peak_limit.max(self.capacity);
        if !self.adaptive
            || private == 0
            || private < (self.budget / 20 * 13).max(self.next_drop)
            || self.capacity <= self.ceiling.min(128)
            || self.cooldown > 0
        {
            return false;
        }
        self.resize((self.capacity * 2 / 3).max(128), stats);
        stats.pressure_drops += 1;
        // 已释放的对局内存可能仍保留在分配器里。一个平稳的高水位只缩一次，
        // 再增长约 4% 才继续收缩。超过八成预算时交回持续反压路径。
        self.next_drop = private
            .saturating_add(self.budget / 24)
            .min(self.budget / 5 * 4);
        // 即使短时释放了一批对象，也不立刻恢复到刚刚触发压力的容量。
        self.pressure_cap = self.capacity;
        stats.pressure_limit = self.pressure_cap;
        self.cooldown = 4;
        self.relief = 0;
        self.quiet = 0;
        true
    }

    pub fn observe(
        &mut self,
        id: NodeId,
        hit: bool,
        p: &mut super::Progress,
        start: std::time::Instant,
    ) {
        let pending = p.total.available();
        let replayed = p
            .total
            .replayed_edges
            .saturating_add(p.total.graph.as_ref().map_or(0, |g| g.proof_steps));
        let stats = &mut p.total.keyframes;
        stats.load_misses += u64::from(!hit);
        if !self.adaptive {
            return;
        }
        self.requests += 1;
        self.hits += u32::from(hit);
        let i = (id as usize) & (self.recent.len() - 1);
        if !hit && self.recent[i] == id {
            self.recent[i] = -1;
            self.misses += 1;
            stats.hit_after_eviction += 1;
        }
        if self.requests < 1024 {
            return;
        }
        let old = self.capacity;
        let limits = p.run.limits;
        // 按已经消耗的回答/时间推算剩余待办。新帧至少要有足够的后续访问机会。
        let spent = p.total.edges.saturating_sub(p.run.start_edges);
        let recovered = replayed.saturating_sub(self.last_replay);
        self.last_replay = replayed;
        // 一次未命中可能恢复多步，判重还要同源重演。每额外 8 步增加一次
        // 冷访问的权重，最高翻倍，防止一个极深的分支主导整轮扩容。
        let misses = u64::from(self.requests - self.hits);
        let demand = misses + (recovered.saturating_sub(misses) / 8).min(misses);
        let estimate = |used: u64, budget: u64| {
            let future = budget
                .saturating_sub(used)
                .saturating_mul(p.run.parent_claims.max(1))
                / used.max(1);
            let cold = future.saturating_mul(demand) / self.requests as u64;
            (cold / 2)
                .max(512)
                .checked_next_power_of_two()
                .unwrap_or(u64::MAX) as usize
        };
        let mut horizon = self.ceiling;
        if let Some(n) = limits.edges {
            horizon = horizon.min(estimate(spent, n));
        }
        if let Some(ms) = limits.ms {
            horizon = horizon.min(estimate(start.elapsed().as_millis() as u64, ms));
        }
        self.recent_closed = stats
            .comparison_hits
            .saturating_sub(self.previous_comparisons)
            >= 48
            || (stats.loads / 1024).is_multiple_of(16);
        self.previous_comparisons = stats.comparison_hits;
        // 以待办命中、被淘汰后再次读取和实际恢复步数共同判断。低命中也可能是一次性探测。
        let crowded = pending >= old as u64 / 2;
        let expensive = (self.misses >= 16 || self.hits < 900 && recovered >= 512) && crowded;
        self.cooldown = self.cooldown.saturating_sub(1);
        if self.pressure_cap < self.ceiling
            && self.private > 0
            && self.private <= self.budget / 20 * 11
        {
            self.relief += 1;
            if self.relief >= 4 {
                self.pressure_cap = self
                    .pressure_cap
                    .saturating_add((self.pressure_cap / 4).max(128))
                    .min(self.ceiling);
                stats.pressure_limit = self.pressure_cap;
                stats.pressure_relaxations += 1;
                self.relief = 0;
            }
        } else {
            self.relief = 0;
        }
        if expensive {
            self.quiet = 0;
            if old < self.ceiling {
                // 每次最多翻一倍，增长前按 48 KiB/帧预留空间。12 ms 的实际采样会修正估算。
                let room = (self.budget / 10 * 6).saturating_sub(self.private);
                if old >= horizon {
                    stats.budget_limited += 1;
                }
                let add = old
                    .min(horizon.saturating_sub(old))
                    .min((room / (48 * 1024)) as usize)
                    .min(self.pressure_cap.saturating_sub(old));
                if self.cooldown == 0 && add >= old.min(128) {
                    self.resize(old + add, stats);
                } else {
                    stats.growth_deferred += 1;
                }
            }
        } else if !crowded && self.hits >= 995 && self.misses <= 2 && recovered < 160 {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet >= 3 {
                self.resize((old * 3 / 4).max(128), stats);
                self.quiet = 0;
            }
        } else {
            self.quiet = 0;
        }
        self.requests = 0;
        self.misses = 0;
        self.hits = 0;
    }
}

#[derive(Default)]
pub(super) struct Prefixes {
    clock: u64,
    early: usize,
    entries: FxHashMap<NodeId, Entry>,
    priority: BTreeSet<(u64, NodeId)>,
}
struct Entry {
    state: Box<State>,
    rank: u64,
    credit: u64,
    hits: u64,
}
impl Prefixes {
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn into_states(self) -> impl Iterator<Item = Box<State>> {
        self.entries.into_values().map(|v| v.state)
    }
    pub fn contains(&self, id: i64) -> bool {
        self.entries.contains_key(&id)
    }
    /// 给开局少数公共入口保留原始对象，减少脚本函数在不同恢复路径下重新创建。
    /// 这些入口仍计入总容量，并随内存压力一起回收。
    pub fn room_for_source(&self, limit: usize) -> bool {
        self.early < (limit / 16).min(8)
    }
    pub fn source(&mut self, id: NodeId, state: Box<State>, stats: &mut Stats) {
        self.priority.insert((u64::MAX, id));
        self.entries.insert(
            id,
            Entry {
                state,
                rank: u64::MAX,
                credit: 0,
                hits: 0,
            },
        );
        self.early += 1;
        stats.prefix_stores += 1;
        stats.keyframes.early_sources += 1;
        stats.keyframes.retained += 1;
    }
    pub fn get(&mut self, id: i64, adaptive: bool, stats: &mut Stats) -> Option<&State> {
        let e = self.entries.get_mut(&id)?;
        if e.rank == u64::MAX {
            stats.keyframes.early_hits += 1;
        } else if adaptive {
            self.priority.remove(&(e.rank, id));
            self.clock += 1;
            e.hits = e.hits.saturating_add(1).min(16);
            e.rank = self.clock + e.credit * (1 + e.hits);
            self.priority.insert((e.rank, id));
            stats.anchor_refreshes += 1;
        }
        Some(&e.state)
    }
    pub fn retain(
        &mut self,
        id: i64,
        snapshot: impl FnOnce() -> Box<State>,
        limit: usize,
        cost_ns: u64,
        adaptive: bool,
        stats: &mut Stats,
    ) {
        if limit == 0 || self.contains(id) {
            return;
        }
        self.clock += 1;
        let credit = if adaptive {
            // 每 20 微秒计一档。持续插入使旧权重自然过期。
            (cost_ns / 20_000).clamp(1, limit as u64)
        } else {
            0
        };
        let rank = self.clock + credit;
        if self.len() >= limit && self.priority.first().is_some_and(|&(v, _)| v > rank) {
            return;
        }
        self.priority.insert((rank, id));
        self.entries.insert(
            id,
            Entry {
                rank,
                credit,
                hits: 0,
                state: profile::timed("replay_snapshot", snapshot),
            },
        );
        stats.prefix_stores += 1;
    }
    pub fn trim(
        &mut self,
        limit: usize,
        stats: &mut Stats,
        mut evict: impl FnMut(NodeId, Box<State>),
    ) {
        while self.entries.len() > limit {
            let (_, id) = self.priority.pop_first().expect("前缀索引");
            let old = self.entries.remove(&id).expect("前缀记录");
            if old.rank == u64::MAX {
                self.early -= 1;
            }
            evict(id, old.state);
            stats.evictions += 1;
            stats.anchor_evictions += 1;
        }
    }
}
