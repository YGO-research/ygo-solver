//! 工作线程从共享队列认领不同父节点及其子边。只有调度线程能发布节点和认领置换表项。
//! 预计算结果按原始动作顺序收取，预算中途耗尽时未提交的答案留在原游标中。
use super::recovery;
use super::{Result, Rules, Scene, State, profile, store};
use crate::Answer;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, Sender},
};
use std::thread::{self, JoinHandle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Task {
    pub run: u64,
    pub root: i64,
    pub parent: i64,
    pub slot: usize,
}
pub(super) struct Ready {
    pub task: Task,
    pub worker: usize,
    pub lead: Vec<store::Pass>,
    pub result: crate::Result<(Box<State>, store::Transition)>,
    pub work_ns: u64,
    pub tail: VecDeque<Follow>,
}
pub(super) struct Follow {
    pub worker: usize,
    pub passes: Vec<store::Pass>,
    pub answer: Answer,
    pub child: Box<State>,
    pub transition: store::Transition,
    pub work_ns: u64,
}
pub(super) fn empty_chain(s: &State) -> bool {
    let d = s.engine();
    d.core.select_chains.is_empty()
        && matches!(d.core.units.front(),Some(ygo_core::units::Unit::SelectChain(q)) if !q.forced && q.step!=0)
}
// 只试算便宜且可以直接确认的单选。发布时仍由原菜单判断唯一性、裁剪和计费。
fn automatic(s: &State, r: &Rules) -> Option<Answer> {
    use ygo_core::units::Unit;
    let d = s.engine();
    match d.core.units.front()? {
        Unit::SelectChain(q) if !q.forced && q.step != 0 && d.core.select_chains.is_empty() => {
            Some(Answer::Pass)
        }
        Unit::SelectPosition(_)
        | Unit::SelectOption(_)
        | Unit::SelectPlace(_)
        | Unit::SelectIdleCmd(_)
        | Unit::SelectBattleCmd(_)
        | Unit::SelectChain(_) => {
            let omit = super::rules::filter::position_masks(d, r).1;
            let mut choices = s
                .answers()
                .ok()?
                .filter(|a| !matches!(a,Answer::Position(pos) if *pos&omit!=0));
            let first = choices.next()?;
            choices.next().is_none().then_some(first)
        }
        Unit::SelectCard(_) if d.core.select_cards.len() == 1 => {
            let mut choices = s.answers().ok()?;
            let first = choices.next()?;
            choices.next().is_none().then_some(first)
        }
        _ => None,
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Packing {
    Off,
    Pass,
    Prefix,
}

fn extend(
    answer: &crate::Result<(Box<State>, store::Transition)>,
    r: &Rules,
    cap: usize,
    worker: usize,
    measure: bool,
    prepare: Option<&super::graph::Prepare>,
    packing: Packing,
) -> VecDeque<Follow> {
    let mut chain: VecDeque<Follow> = VecDeque::new();
    let Ok((base, first)) = answer else {
        return chain;
    };
    let mut remaining = cap;
    'outer: while remaining > 0 {
        let (parent, view) = chain
            .back()
            .map_or((base, &first.view), |f| (&f.child, &f.transition.view));
        if parent.prompt().is_none() {
            break;
        }
        let Some(a) = automatic(parent, r) else { break };
        let start = measure.then(std::time::Instant::now);
        let Ok((mut child, mut transition)) = store::fork(parent, a.clone(), view, "forced_ahead")
        else {
            break;
        };
        stage(prepare, r, &child, &mut transition);
        remaining -= 1;
        let mut ns = start.map_or(0, |s| s.elapsed().as_nanos() as u64);
        profile::parallel(ns);
        let mut passes = Vec::new();
        if packing == Packing::Prefix
            || (packing == Packing::Pass && matches!(a, Answer::Pass) && empty_chain(parent))
        {
            // 运行中仅保留组尾。在下一次推进失败时丢弃本组，由调度端从原入口重走。
            while remaining > 0 && empty_chain(&child) {
                let pass = if packing == Packing::Prefix {
                    // 连锁入口可能来自结束阶段、唯一选卡或表示形式。调度者复核原菜单后才发布。
                    let previous = passes
                        .iter()
                        .rev()
                        .find_map(|p: &store::Pass| p.changed.as_ref().map(|v| &v.0))
                        .unwrap_or(view);
                    transition.prefix(&child, previous, ns)
                } else {
                    transition.pass(&child, view, ns)
                };
                let Some(pass) = pass else {
                    break;
                };
                let start = measure.then(std::time::Instant::now);
                let Ok(t) =
                    store::simulate_as(&mut child, Answer::Pass, &transition.view, "forced_ahead")
                else {
                    break 'outer;
                };
                transition = t;
                stage(prepare, r, &child, &mut transition);
                passes.push(pass);
                ns = start.map_or(0, |s| s.elapsed().as_nanos() as u64);
                profile::parallel(ns);
                remaining -= 1;
            }
        }
        chain.push_back(Follow {
            worker,
            passes,
            answer: a,
            child,
            transition,
            work_ns: ns,
        });
    }
    chain
}
fn stage(plan: Option<&super::graph::Prepare>, r: &Rules, s: &State, t: &mut store::Transition) {
    if let Some(plan) = plan {
        t.prepared = plan.keys(s, r);
        if let Some(f) = s.latest() {
            t.encoded = profile::timed("frame_encode", || super::codec::encode(f).ok());
        }
    }
}
/// 每批共享一个接收队列。已完成的动作可以乱序到达，按原菜单的票号发布。
/// 在开始等待前释放调度者自己的发送端，工作线程异常不会让收取永久阻塞。
pub(super) enum Output {
    Single(Ready),
    Subtree {
        task: Task,
        worker: usize,
        tree: super::subtree::Batch,
    },
}
pub(super) struct Replies {
    sender: Option<Sender<(usize, Output)>>,
    receiver: Receiver<(usize, Output)>,
    pending: Vec<Option<Output>>,
    pub predictions: Vec<i64>,
}
impl Replies {
    pub fn new(cap: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            sender: Some(tx),
            receiver: rx,
            pending: Vec::with_capacity(cap),
            predictions: Vec::new(),
        }
    }
    fn register(&mut self) -> (usize, Sender<(usize, Output)>) {
        let id = self.pending.len();
        self.pending.push(None);
        (id, self.sender.as_ref().expect("批次仍在提交").clone())
    }
    pub fn seal(&mut self) {
        self.sender.take();
    }
    pub fn probe(&mut self, mem: &super::memory::Memory, ids: &mut Vec<i64>) {
        fn collect(n: &super::subtree::Node, mem: &super::memory::Memory, out: &mut Vec<i64>) {
            if let Some(item) = &n.open {
                if let Some(id) = item.1.likely(mem) {
                    out.push(id)
                }
            } else {
                for child in &n.children {
                    collect(child, mem, out)
                }
            }
        }
        let start = self.predictions.len();
        for (index, ready) in self.receiver.try_iter() {
            if let Output::Subtree { tree, .. } = &ready {
                collect(&tree.root, mem, &mut self.predictions);
            }
            self.pending[index] = Some(ready);
        }
        ids.extend_from_slice(&self.predictions[start..]);
    }
    pub fn receive(&mut self, id: usize) -> Result<Output> {
        if let Some(r) = self.pending[id].take() {
            return Ok(r);
        }
        loop {
            let (other, output) = self.receiver.recv().map_err(|_| "并行对局线程未交回回答")?;
            if other == id {
                return Ok(output);
            }
            self.pending[other] = Some(output);
        }
    }
}

struct Work {
    task: Task,
    pack: bool,
    subtree: usize,
    base: Arc<State>,
    parent: Arc<Scene>,
    answer: Answer,
    out: Sender<(usize, Output)>,
    serial: usize,
    retire: [Option<Box<State>>; 3],
}

type PlanResult = crate::Result<Option<super::rules::combos::Plan>>;
pub(super) struct Preview {
    source: Arc<ygo_core::duel::Duel>,
    rx: Receiver<PlanResult>,
}
impl Preview {
    pub fn matches(&self, state: &State) -> bool {
        state
            .engine()
            .scope
            .as_ref()
            .is_some_and(|scope| Arc::ptr_eq(&scope.snapshot, &self.source))
    }
    pub fn receive(self) -> Result<Option<super::rules::combos::Plan>> {
        Ok(profile::timed("fusion_plan_wait", || self.rx.recv())
            .map_err(|_| "融合探查线程未返回")??)
    }
}
enum Request {
    Release(VecDeque<Box<State>>),
    Preview(Box<State>, Sender<PlanResult>),
    Simulate(Work),
    Recover(recovery::Request),
}
struct WorkerResult {
    completed: u64,
    log: Option<profile::ThreadLog>,
}
pub(super) struct Pool {
    workers: Vec<JoinHandle<WorkerResult>>,
    queue: Option<Sender<Request>>,
    retired: VecDeque<Box<State>>,
    proofs: std::sync::Weak<super::subtree::Proofs>,
}
impl Pool {
    pub fn start(
        limits: super::Limits,
        rules: &Rules,
        graph: Option<&super::graph::GraphStats>,
        compress: bool,
    ) -> Result<Self> {
        let threads = limits.threads;
        let cap = limits.prefetch_forced;
        let proofs = Arc::new(super::subtree::Proofs::new(limits.memory_mb / 5));
        if !(1..=128).contains(&threads) {
            return Err("--threads 需在 1 到 128 之间".into());
        }
        let (tx, rx) = mpsc::channel::<Request>();
        let rx = Arc::new(Mutex::new(rx));
        let mut pool = Self {
            workers: vec![],
            queue: Some(tx),
            retired: VecDeque::new(),
            proofs: Arc::downgrade(&proofs),
        };
        let measure = profile::enabled();
        let detail = profile::detailed();
        let compress = compress && !rules.tracks() && rules.burn_limit.is_none();
        let rules = Arc::new(rules.clone());
        let prepare = graph
            .filter(|_| threads > 1 && crate::engine_options().parallel_keys)
            .map(|g| Arc::new(super::graph::Prepare::new(g)));
        for i in 1..threads {
            let proofs = proofs.clone();
            let prepare = prepare.clone();
            let rules = Arc::clone(&rules);
            let rx = Arc::clone(&rx);
            let thread = thread::Builder::new()
                .name(format!("duel-{i}"))
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    if detail {
                        profile::begin_detailed();
                    } else if measure {
                        profile::begin();
                    }
                    let mut completed = 0;
                    let mut trials = super::subtree::Trials::default();
                    while let Ok(request) = profile::timed("worker_idle", || {
                        let queue = rx.lock().unwrap_or_else(|err| err.into_inner());
                        queue.recv()
                    }) {
                        let work = match request {
                            Request::Simulate(w) => w,
                            Request::Release(states) => {
                                profile::timed("cache_drop", || drop(states));
                                continue;
                            }
                            Request::Preview(parent, reply) => {
                                let result = profile::timed("fusion_plan_parallel", || {
                                    super::rules::combos::preview(&parent, &rules)
                                });
                                let _ = reply.send(result);
                                continue;
                            }
                            Request::Recover(plan) => {
                                profile::timed("replay_ahead", || plan.run());
                                continue;
                            }
                        };
                        if work.subtree > 1
                            && let Ok(tree) = super::subtree::expand(
                                (&proofs, prepare.as_deref(), &rules),
                                &mut trials,
                                &mut completed,
                                &work.base,
                                work.answer.clone(),
                                &work.parent,
                                work.subtree,
                            )
                        {
                            drop(work.base);
                            let _ = work.out.send((
                                work.serial,
                                Output::Subtree {
                                    task: work.task,
                                    worker: i,
                                    tree,
                                },
                            ));
                            continue;
                        }
                        let start = measure.then(std::time::Instant::now);
                        let mut result =
                            store::fork(&work.base, work.answer, &work.parent, "rule_step");
                        drop(work.base);
                        if let Ok((s, t)) = &mut result {
                            stage(prepare.as_deref(), &rules, s, t);
                        }
                        let mut work_ns = start.map_or(0, |s| s.elapsed().as_nanos() as u64);
                        profile::parallel(work_ns);
                        let mut lead: Vec<store::Pass> = Vec::new();
                        let mut failed = false;
                        if work.pack
                            && compress
                            && let Ok((state, t)) = &mut result
                        {
                            while lead.len() < cap && empty_chain(state) {
                                let previous = lead
                                    .iter()
                                    .rev()
                                    .find_map(|p| p.changed.as_ref().map(|v| &v.0))
                                    .unwrap_or(&work.parent);
                                let Some(p) = t.prefix(state, previous, work_ns) else {
                                    break;
                                };
                                lead.push(p);
                                let start = measure.then(std::time::Instant::now);
                                let Ok(next) = store::simulate_as(
                                    state,
                                    Answer::Pass,
                                    &t.view,
                                    "forced_ahead",
                                ) else {
                                    // 未发布，调度者可以从本次原局面重走。
                                    failed = true;
                                    break;
                                };
                                *t = next;
                                stage(prepare.as_deref(), &rules, state, t);
                                work_ns = start.map_or(0, |s| s.elapsed().as_nanos() as u64);
                                profile::parallel(work_ns);
                            }
                        }
                        if failed {
                            result = Err("连续放行中断".into());
                        }
                        let tail = extend(
                            &result,
                            &rules,
                            cap - lead.len(),
                            i,
                            measure,
                            prepare.as_deref(),
                            if !compress {
                                Packing::Off
                            } else if work.pack {
                                Packing::Prefix
                            } else {
                                Packing::Pass
                            },
                        );
                        completed += 1
                            + lead.len() as u64
                            + tail.iter().map(|f| 1 + f.passes.len() as u64).sum::<u64>();
                        profile::timed("worker_send", || {
                            let _ = work.out.send((
                                work.serial,
                                Output::Single(Ready {
                                    task: work.task,
                                    worker: i,
                                    lead,
                                    tail,
                                    result,
                                    work_ns,
                                }),
                            ));
                        });
                        if work.retire[0].is_some() {
                            profile::timed("cache_drop", || drop(work.retire));
                        }
                    }
                    WorkerResult {
                        completed,
                        log: profile::worker_done(),
                    }
                })?;
            pool.workers.push(thread);
        }
        Ok(pool)
    }
    pub fn size(&self) -> usize {
        self.workers.len()
    }
    // 已淘汰的副本不再参与查询。把释放工作附在下一次领取的任务上，
    // 先返回模拟结果再释放。没有任务时也不会无界堆积。
    pub fn retire(&mut self, state: Box<State>) {
        if self.retired.len() < self.workers.len().saturating_mul(32).min(192) {
            self.retired.push_back(state);
        }
    }
    pub fn release(&mut self, states: impl Iterator<Item = Box<State>>) -> usize {
        let Some(queue) = self.queue.as_ref() else {
            return 0;
        };
        let mut total = 0;
        let mut releases = self.retired.drain(..).chain(states);
        loop {
            let chunk = releases.by_ref().take(32).collect::<VecDeque<_>>();
            let n = chunk.len();
            if n == 0 || queue.send(Request::Release(chunk)).is_err() {
                break;
            }
            total += n;
        }
        total
    }
    pub fn release_proofs(&self) {
        if let Some(p) = self.proofs.upgrade() {
            p.release();
        }
    }
    pub fn reclaim(&mut self) {
        self.retired.clear();
    }
    pub fn finish(&mut self) -> Result<Vec<u64>> {
        self.queue.take();
        self.reclaim();
        let mut done = vec![0];
        let mut failed = false;
        for thread in self.workers.drain(..) {
            match thread.join() {
                Ok(result) => {
                    if let Some(log) = result.log {
                        profile::merge_worker(log)
                    }
                    done.push(result.completed);
                }
                Err(_) => failed = true,
            }
        }
        if failed {
            return Err("对局线程退出异常，当前事务已停止".into());
        }
        Ok(done)
    }
    pub fn recover(&self, plan: recovery::Request) -> Result<()> {
        self.queue
            .as_ref()
            .ok_or("恢复队列已关闭")?
            .send(Request::Recover(plan))
            .map_err(|_| "恢复工作线程已退出")?;
        Ok(())
    }
    pub fn preview(&self, base: &State) -> Option<Preview> {
        let source = Arc::clone(&base.engine().scope.as_ref()?.snapshot);
        let (tx, rx) = mpsc::channel();
        self.queue
            .as_ref()?
            .send(Request::Preview(Box::new(base.snapshot()), tx))
            .ok()?;
        Some(Preview { source, rx })
    }
    pub fn submit(
        &mut self,
        task: Task,
        parent: &Arc<State>,
        view: Arc<Scene>,
        answer: Answer,
        (pack, subtree): (bool, usize),
        replies: &mut Replies,
    ) -> Result<usize> {
        let _span = profile::span("worker_submit");
        let (serial, tx) = replies.register();
        let work = Work {
            task,
            pack,
            subtree,
            base: Arc::clone(parent),
            parent: view,
            answer,
            out: tx,
            serial,
            retire: std::array::from_fn(|_| self.retired.pop_front()),
        };
        self.queue
            .as_ref()
            .ok_or("调度队列已经关闭")?
            .send(Request::Simulate(work))
            .map_err(|_| "对局工作线程意外结束")?;
        Ok(serial)
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        if self.queue.is_some() {
            let _ = self.finish();
        }
    }
}
