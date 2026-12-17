//! 有界的真实规则展开。一个未展开的叶子就足以阻止其全部祖先签发后续等价证明。
//! 证明只覆盖本回合已完整执行的回答树，不声称两个内核的隐藏字段相同。
use super::{GraphOptions, Limits, NodeId, Scene, State, Stats, codec, profile, store};
use crate::{
    Answer, Stop,
    actions::wide::{Draw, Wide},
    state::guarded,
};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Counts {
    pub batches: u64,
    pub evaluated: u64,
    pub stored: u64,
    pub open: u64,
    pub classes: u64,
    pub reused: u64,
    pub resets: u64,
    pub deferred: u64,
    pub retries: u64,
    pub recovered: u64,
    pub eager_steps: u64,
}

pub(super) fn enabled(s: &Stats, limits: Limits) -> bool {
    let r = &s.rules;
    limits.subtree > 1
        && limits.threads > 1
        && limits.memory_mb >= 256
        && s.graph
            .as_ref()
            .is_some_and(|g| g.options == GraphOptions::EXACT)
        && !r.filters()
        && !r.reduces()
        && !r.tracks()
        && !r.constrained()
        && !r.target_exact
        && !r.elide_forced
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Landing {
    End(i16, u8),
    Win(u8, u8),
    Wait(u8, &'static str, bool),
}
pub(super) struct Node {
    pub landing: Landing,
    pub actor: u8,
    pub pass: bool,
    pub frame: Vec<u8>,
    pub view: Scene,
    pub moments: Vec<(usize, Scene)>,
    pub service_ns: u64,
    pub work_ns: u64,
    pub children: Vec<Node>,
    pub open: Option<Box<(Box<State>, super::graph::Prepared)>>,
    rng: [u64; 4],
    class: Option<Arc<Class>>,
}
pub(super) struct Batch {
    pub root: Node,
    pub count: usize,
    pub added: Counts,
    pub work_ns: u64,
}

// 仅沿不需要撤回、同组重选或特殊游标的提示批量执行。宽菜单仍交由正式游标分页。
fn answers(s: &State, cap: usize) -> crate::Result<Option<(Vec<Answer>, Answer)>> {
    use ygo_core::units::Unit;
    if cap == 0 {
        return Ok(None);
    }
    let d = s.engine();
    match d.core.units.front() {
        Some(Unit::SelectChain(q))
            if q.step != 0 && !q.forced && d.core.select_chains.is_empty() =>
        {
            return Ok(Some((vec![], Answer::Pass)));
        }
        Some(
            Unit::SelectChain(_)
            | Unit::SelectIdleCmd(_)
            | Unit::SelectPosition(_)
            | Unit::SelectOption(_)
            | Unit::SelectPlace(_)
            | Unit::SelectCard(_),
        ) => (),
        _ => return Ok(None),
    }
    guarded(|| {
        let mut out = Vec::new();
        if let Some(mut it) = Wide::new(d)? {
            let mut work = 2048;
            while out.len() <= cap {
                match it.pull(d, &mut work) {
                    Draw::Answer(a) => out.push(a),
                    Draw::Exhausted => break,
                    Draw::Pending => return Ok(None),
                }
            }
        } else {
            out.extend(s.answers()?.take(cap + 1));
        }
        if out.len() > cap {
            out.clear()
        }
        Ok(out.pop().map(|last| (out, last)))
    })
}

struct Builder<'a> {
    proofs: &'a Proofs,
    prepare: Option<&'a super::graph::Prepare>,
    rules: &'a super::Rules,
    counts: Counts,
    remaining: usize,
    leaves: usize,
    timed: bool,
    defer: bool,
    ns: u64,
}
impl Builder<'_> {
    fn close(&mut self, mut node: Node, single: Option<Node>) -> Node {
        // 唯一子节点先在栈内核对。已发布的后续不再为单选构造一项的堆数组。
        let children = if let Some(ref only) = single {
            std::slice::from_ref(only)
        } else {
            &node.children
        };
        node.class = self.proofs.classify(&node, children, &mut self.counts);
        if node
            .class
            .as_ref()
            .is_some_and(|c| c.target.load(Ordering::Acquire) != 0)
        {
            // 所有分支已经执行过，这次只需传回指向已发布代表的入边。
            node.children = Vec::new();
        } else if let Some(child) = single {
            node.children = vec![child];
        }
        node
    }
    fn advance(&mut self, s: &State, a: Answer, view: &Scene, depth: u8) -> crate::Result<Node> {
        let start = self.timed.then(Instant::now);
        let (next, t) = if self.defer && !s.can_fork_effect() {
            match ygo_core::search_fast::trial(|| store::fork(s, a.clone(), view, "rule_step")) {
                Some((result, n)) => {
                    self.counts.deferred += n;
                    result?
                }
                None => {
                    self.counts.retries += 1;
                    store::fork(s, a, view, "rule_step")?
                }
            }
        } else {
            store::fork(s, a, view, "rule_step")?
        };
        self.visit(s, next, t, depth, start)
    }
    fn visit(
        &mut self,
        origin: &State,
        mut state: Box<State>,
        t: store::Transition,
        depth: u8,
        start: Option<Instant>,
    ) -> crate::Result<Node> {
        self.remaining -= 1;
        let f = state.latest().ok_or("子树缺少回答")?;
        let d = state.engine();
        let landing = match state.stop() {
            Stop::TurnEnd { turn, player } => Landing::End(*turn, *player),
            Stop::Win { player, reason } => Landing::Win(*player, *reason),
            Stop::Waiting | Stop::Paused => {
                let p = state.prompt().ok_or("子树缺少待答提示")?;
                let name = store::prompt_name(&state).ok_or("子树缺少待答单元")?;
                Landing::Wait(p.seat, name, store::can_shuffle(&state))
            }
            _ => return Err("子树推进失败".into()),
        };
        let mut node = Node {
            landing,
            actor: f.prompt.seat,
            pass: matches!(f.answer, Answer::Pass),
            frame: codec::encode(f).map_err(|e| e.to_string())?,
            view: t.view,
            moments: t.changes.entries,
            service_ns: t.service_ns,
            work_ns: 0,
            children: Vec::new(),
            open: None,
            rng: d.random_state(),
            class: None,
        };
        let wait = matches!(landing, Landing::Wait(..));
        let options = if wait && depth < 40 {
            answers(&state, self.leaves.min(self.remaining).min(16))?
        } else {
            None
        };
        node.work_ns = start.map_or(0, |at| at.elapsed().as_nanos() as u64);
        self.ns += node.work_ns;
        profile::parallel(node.work_ns);
        self.counts.evaluated += 1;
        if !wait {
            return Ok(self.close(node, None));
        }
        let Some((it, last)) = options else {
            self.leaves -= 1;
            let keys = self
                .prepare
                .map(|p| p.keys(&state, self.rules))
                .unwrap_or_default();
            node.open = Some(Box::new((state, keys)));
            return Ok(node);
        };
        if !it.is_empty() {
            node.children.reserve_exact(it.len() + 1);
        }
        // 为每个尚未执行的兄弟预留一条回答和一个真实局面。末支独占父局面，可原地推进。
        self.remaining -= it.len();
        self.leaves -= it.len();
        for action in it {
            let child = self.advance(&state, action, &node.view, depth + 1)?;
            node.children.push(child);
            self.remaining += 1;
            self.leaves += 1;
        }
        let start = self.timed.then(Instant::now);
        let t = if self.defer && !state.can_fork_effect() {
            match ygo_core::search_fast::trial(|| {
                store::simulate_as(&mut state, last.clone(), &node.view, "rule_step")
            }) {
                Some((result, n)) => {
                    self.counts.deferred += n;
                    result?
                }
                None => {
                    // 末支已原地改写，提问没有写入历史。只从最近的只读分叉重走已确认的前缀。
                    self.counts.retries += 1;
                    let restored = profile::timed("scope_rebuild", || {
                        let n = state
                            .depth()
                            .checked_sub(origin.depth())
                            .ok_or("脚本重建深度错误")?;
                        let prefix = state.recent().take(n).collect::<Vec<_>>();
                        if prefix.len() != n {
                            return Err("脚本重建前缀不足".to_owned());
                        }
                        let mut restored = Box::new(origin.snapshot());
                        for f in prefix.into_iter().rev() {
                            restored.commit(f.answer.clone())?;
                            if restored.latest() != Some(f) {
                                return Err("脚本提问前的重放不一致".to_owned());
                            }
                        }
                        self.counts.recovered += n as u64;
                        Ok(restored)
                    })?;
                    state = restored;
                    store::simulate_as(&mut state, last, &node.view, "rule_step")?
                }
            }
        } else {
            store::simulate_as(&mut state, last, &node.view, "rule_step")?
        };
        let child = self.visit(origin, state, t, depth + 1, start)?;
        if node.children.is_empty() {
            Ok(self.close(node, Some(child)))
        } else {
            node.children.push(child);
            Ok(self.close(node, None))
        }
    }
}

/// 连续遇到脚本提问的牌组，反复重做可能比入口副本更贵。只调整是否提前复制，
/// 不改变答案、任务边界和图的先后次序。各线程在短窗口后重新采样。
#[derive(Default)]
pub(super) struct Trials {
    seen: u64,
    saved: u64,
    retried: u64,
    cooldown: u64,
}
impl Trials {
    fn sample(&mut self, steps: &Counts) {
        if self.cooldown > 0 {
            self.cooldown = self.cooldown.saturating_sub(steps.evaluated);
            return;
        }
        self.seen += steps.evaluated;
        self.saved += steps.deferred;
        self.retried += steps.retries + steps.recovered;
        if self.seen >= 512 {
            let costly = self.retried >= 4 && self.saved < 4 * self.retried;
            *self = Self {
                cooldown: if costly { 4096 } else { 0 },
                ..Self::default()
            };
        }
    }
}

pub(super) fn expand(
    (proofs, prepare, rules): (&Proofs, Option<&super::graph::Prepare>, &super::Rules),
    trials: &mut Trials,
    completed: &mut u64,
    s: &State,
    a: Answer,
    view: &Scene,
    budget: usize,
) -> crate::Result<Batch> {
    let options = crate::engine_options();
    let adaptive = options.burst && options.defer_scope && !profile::detailed();
    let defer = adaptive && trials.cooldown == 0;
    let mut b = Builder {
        defer,
        proofs,
        prepare,
        rules,
        counts: Counts::default(),
        remaining: budget,
        leaves: proofs.leaves,
        timed: profile::enabled(),
        ns: 0,
    };
    let root = b.advance(s, a, view, 0);
    *completed += b.counts.evaluated;
    let root = root?;
    if adaptive {
        if !defer {
            b.counts.eager_steps = b.counts.evaluated
        }
        trials.sample(&b.counts);
    }
    Ok(Batch {
        root,
        added: b.counts,
        count: budget - b.remaining,
        work_ns: b.ns,
    })
}

// 每个线程在回溯时比较完整的后续，分片只用于定位。所有散列碰撞都逐项复核。
// 勿把这些编号当快照使用。它们只表示到本回合结束，按原下标展开所得的全部行为相同。
use rustc_hash::FxHasher;
use std::hash::{Hash, Hasher};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};

struct Class {
    number: u64,
    target: AtomicI64,
}
struct Key {
    landing: Landing,
    view: Scene,
    rng: [u64; 4],
    outgoing: Vec<ArcKey>,
    class: Arc<Class>,
}
struct ArcKey {
    frame: Vec<u8>,
    moments: Vec<(usize, Scene)>,
    child: u64,
}
impl Key {
    fn matches(&self, node: &Node, children: &[Node]) -> bool {
        self.landing == node.landing
            && self.rng == node.rng
            && self.view == node.view
            && self.outgoing.len() == children.len()
            && self.outgoing.iter().zip(children).all(|(edge, c)| {
                edge.child == c.class.as_ref().unwrap().number
                    && edge.frame == c.frame
                    && edge.moments == c.moments
            })
    }
}
const SHARDS: usize = 256;
#[derive(Default)]
struct Shard {
    entries: FxHashMap<u64, Vec<Key>>,
    issued: u64,
    bytes: usize,
}
pub(super) struct Proofs {
    limit: usize,
    leaves: usize,
    shards: Vec<Mutex<Shard>>,
}
fn scene_bytes(v: &Scene) -> usize {
    208 + v.cards.len() * 20 + v.counters.len() * 12 + v.overlay.len() * 12 + v.chain.len() * 8
}
impl Proofs {
    pub fn new(mb: u64) -> Self {
        Self {
            leaves: (mb as usize / 5).clamp(4, 16),
            limit: mb.clamp(1, 192) as usize * 1048576 / SHARDS,
            shards: (0..SHARDS).map(|_| Mutex::new(Shard::default())).collect(),
        }
    }
    pub fn release(&self) {
        for cell in &self.shards {
            let mut shard = cell.lock().unwrap_or_else(|e| e.into_inner());
            shard.entries = FxHashMap::default();
            shard.bytes = 0;
        }
    }
    fn classify(&self, node: &Node, children: &[Node], counts: &mut Counts) -> Option<Arc<Class>> {
        let _span = profile::span("subtree_proof");
        let mut h = FxHasher::default();
        node.landing.hash(&mut h);
        node.view.hash(&mut h);
        node.rng.hash(&mut h);
        for child in children {
            child.class.as_ref()?.number.hash(&mut h);
            child.frame.hash(&mut h);
            child.moments.hash(&mut h);
        }
        let hash = h.finish();
        let index = hash as usize % SHARDS;
        let mut table = self.shards[index].lock().expect("子树索引写入异常");
        if let Some(entries) = table.entries.get(&hash)
            && let Some(key) = entries.iter().find(|k| k.matches(node, children))
        {
            return Some(key.class.clone());
        }
        let size = 288
            + scene_bytes(&node.view)
            + children
                .iter()
                .map(|c| {
                    64 + c.frame.len()
                        + c.moments
                            .iter()
                            .map(|(_, v)| 8 + scene_bytes(v))
                            .sum::<usize>()
                })
                .sum::<usize>();
        if size > self.limit {
            return None;
        }
        if table.bytes + size > self.limit {
            table.entries.clear();
            table.bytes = 0;
            counts.resets += 1;
        }
        // 旧记录的子类编号永久不重用，即使父类尚在其他分片内也不能误命中。
        let number = table
            .issued
            .checked_mul(SHARDS as u64)?
            .checked_add(index as u64)?;
        table.issued += 1;
        counts.classes += 1;
        table.bytes += size;
        let class = Arc::new(Class {
            number,
            target: AtomicI64::new(0),
        });
        table
            .entries
            .entry(hash)
            .or_insert_with(|| Vec::with_capacity(1))
            .push(Key {
                landing: node.landing,
                view: node.view.clone(),
                rng: node.rng,
                class: class.clone(),
                outgoing: children
                    .iter()
                    .map(|c| ArcKey {
                        child: c.class.as_ref().unwrap().number,
                        frame: c.frame.clone(),
                        moments: c.moments.clone(),
                    })
                    .collect(),
            });
        Some(class)
    }
}

impl Node {
    // 只有调度端会写 target。严格子树的高度递减，先序发布不可能指回祖先。
    pub fn representative(&self, id: NodeId) -> Option<NodeId> {
        if !matches!(self.landing, Landing::Wait(..)) {
            return None;
        }
        let v = &self.class.as_ref()?.target;
        let prev = v.load(Ordering::Acquire);
        if prev != 0 {
            return Some(prev);
        }
        v.store(id, Ordering::Release);
        None
    }
}
