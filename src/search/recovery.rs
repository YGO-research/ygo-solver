//! 队首恢复按已验证的祖先与实际父链归组。组内只重放一次公共路径，
//! 在分叉处复制，不改变领取次序、动作预算或合流关系。
use super::{NodeId, State, profile};
use crate::Frame;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, Sender},
};

type Path = Vec<(NodeId, NodeId, bool, Arc<Frame>)>;
struct Target {
    id: NodeId,
    path: Path,
    reply: Sender<crate::Result<Restored>>,
}
pub(super) struct Request {
    anchor: NodeId,
    base: Box<State>,
    jobs: Vec<Target>,
}
pub(super) struct Restored {
    pub id: NodeId,
    pub state: Box<State>,
    pub anchor: NodeId,
    pub steps: usize,
    pub shared: usize,
    pub elapsed_ns: u64,
    pub prefixes: Vec<(NodeId, Box<State>, u64)>,
}
pub(super) type Pending = Receiver<crate::Result<Restored>>;

impl Request {
    pub fn new(anchor: NodeId, base: &State) -> Self {
        Self {
            anchor,
            base: Box::new(base.snapshot()),
            jobs: Vec::new(),
        }
    }
    pub fn accepts(&self, anchor: NodeId, path: &Path) -> bool {
        self.anchor == anchor
            && self.jobs.len() < 6
            && self
                .jobs
                .first()
                .is_some_and(|job| job.path.last().map(|v| v.0) == path.last().map(|v| v.0))
    }
    pub fn add(&mut self, id: NodeId, path: Path) -> Pending {
        let (reply, rx) = mpsc::channel();
        self.jobs.push(Target { id, path, reply });
        rx
    }

    pub fn run(self) {
        let mut root = Some(self.base);
        let mut splits = Vec::<(NodeId, Box<State>)>::new();
        let mut jobs = self.jobs.into_iter();
        while let Some(mut job) = jobs.next() {
            let mut anchor = self.anchor;
            let mut skipped = 0;
            let mut branch = None;
            if !splits.is_empty() {
                // 倒序父链上的第一个命中就是离目标最近的公共祖先。
                for (pos, step) in job.path.iter().enumerate() {
                    if let Some(i) = splits.iter().position(|(id, _)| *id == step.0) {
                        let id = step.0;
                        anchor = id;
                        branch = Some(
                            if jobs
                                .as_slice()
                                .iter()
                                .any(|j| j.path.iter().any(|v| v.0 == id))
                            {
                                Box::new(splits[i].1.snapshot())
                            } else {
                                splits.swap_remove(i).1
                            },
                        );
                        skipped = job.path.len() - pos;
                        job.path.truncate(pos);
                        break;
                    }
                }
            }
            let state = branch.unwrap_or_else(|| {
                if jobs.len() == 0 {
                    root.take().unwrap()
                } else {
                    Box::new(root.as_ref().unwrap().snapshot())
                }
            });
            let v = restore(&job, state, anchor, skipped, jobs.as_slice(), &mut splits);
            let _ = job.reply.send(v);
        }
    }
}
fn restore(
    job: &Target,
    mut state: Box<State>,
    anchor: NodeId,
    shared: usize,
    other: &[Target],
    splits: &mut Vec<(NodeId, Box<State>)>,
) -> crate::Result<Restored> {
    let start = std::time::Instant::now();
    let last_decision = job.path.iter().find(|v| !v.2).map(|v| v.1);
    let mut prefixes = Vec::new();
    let steps = job.path.len();
    let mut last = anchor;
    for (pos, (id, parent, forced, frame)) in job.path.iter().rev().enumerate() {
        if last != *parent || state.prompt() != Some(&frame.prompt) {
            return Err(format!("提前恢复节点 {id} 时前缀不符"));
        }
        if !*forced
            && *parent != anchor
            && (prefixes.is_empty()
                || Some(*parent) == last_decision
                || (prefixes.len() == 1 && pos >= steps / 2 && pos + 2 < steps))
        {
            prefixes.push((
                *parent,
                Box::new(state.snapshot()),
                start.elapsed().as_nanos() as u64,
            ));
        }
        profile::timed("replay_rules", || state.commit(frame.answer.clone()))?;
        if state.latest() != Some(frame) {
            return Err(format!("提前恢复节点 {id} 时事件不一致"));
        }
        last = *id;
        // 仅在还有另一个任务从这里拐向不同子边时保存中间态。
        if !other.is_empty()
            && other.iter().any(|j| {
                let Some(p) = j.path.iter().position(|v| v.0 == last) else {
                    return false;
                };
                p == 0 || pos + 1 == steps || j.path[p - 1].0 != job.path[steps - pos - 2].0
            })
            && !splits.iter().any(|(at, _)| *at == last)
        {
            splits.push((last, Box::new(state.snapshot())));
        }
    }
    if last != job.id {
        return Err("队首恢复任务的目标不一致".into());
    }
    Ok(Restored {
        id: job.id,
        state,
        anchor,
        steps,
        shared,
        elapsed_ns: start.elapsed().as_nanos() as u64,
        prefixes,
    })
}
