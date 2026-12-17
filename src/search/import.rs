//! 将 probe 的叶子合成前缀树。一次读取每份文件，一次执行每条共享的边。
//! 从未恢复成功的目录导入时，绝不能漏掉同一提示下缺失的回答。
use super::{
    Result, Scene, Session,
    store::{self, Edge},
};
use crate::{Checkpoint, Environment, Frame, Mode, Stop};
use serde::Deserialize;
use std::{fs, path::Path};

#[derive(Deserialize)]
struct Entry {
    case: String,
    answers: usize,
    stop: Stop,
}

#[derive(Default)]
struct Stem {
    leaf: Option<usize>,
    children: Vec<(Frame, usize)>,
}

fn collect(dir: &Path, name: &str) -> Result<Vec<Checkpoint>> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("牌组标识无效".into());
    }
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
    let mut rows = Vec::new();
    for e in entries {
        let Some((prefix, n)) = e.case.rsplit_once('-') else {
            continue;
        };
        if prefix != name {
            continue;
        }
        if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
            return Err("路径编号无效".into());
        }
        let cp: Checkpoint =
            serde_json::from_slice(&fs::read(dir.join(format!("{}.json", e.case)))?)?;
        if cp.stop != e.stop || cp.frames.len() != e.answers {
            return Err(format!("快照 {} 与清单不一致", e.case).into());
        }
        rows.push(cp);
    }
    if rows.is_empty() {
        return Err(format!("清单中没有 {name} 的路径").into());
    }
    Ok(rows)
}

fn prefix_tree(records: &[Checkpoint], origin: &Checkpoint) -> Result<Vec<Stem>> {
    let mut tree = vec![Stem::default()];
    for (i, cp) in records.iter().enumerate() {
        if cp.world != origin.world || cp.opening != origin.opening {
            return Err(format!("第 {i} 份记录的起局或初始消息不同").into());
        }
        let mut at = 0;
        for f in &cp.frames {
            if tree[at].leaf.is_some() {
                return Err("清单在同一位置同时标记为叶子和内部节点".into());
            }
            if let Some((seen, idx)) = tree[at]
                .children
                .iter()
                .find(|(g, _)| g.response == f.response)
            {
                if seen != f {
                    return Err(format!("第 {i} 份记录在相同前缀上发生分歧").into());
                }
                at = *idx;
            } else {
                let next = tree.len();
                tree.push(Stem::default());
                tree[at].children.push((f.clone(), next));
                at = next;
            }
        }
        if tree[at].leaf.is_some() || !tree[at].children.is_empty() {
            return Err("重复或重叠的叶子".into());
        }
        tree[at].leaf = Some(i);
    }
    Ok(tree)
}

impl Session {
    pub fn extend(
        env: &Environment,
        source: impl AsRef<Path>,
        name: &str,
        out: impl AsRef<Path>,
    ) -> Result<Self> {
        Self::extend_with(env, source, name, out, Some(super::GraphOptions::default()))
    }
    pub fn extend_with(
        env: &Environment,
        source: impl AsRef<Path>,
        name: &str,
        out: impl AsRef<Path>,
        graph: Option<super::GraphOptions>,
    ) -> Result<Self> {
        Self::extend_filtered(env, source, name, out, graph, |_| {
            Ok(super::Rules::for_graph(graph))
        })
    }
    pub fn extend_filtered(
        env: &Environment,
        source: impl AsRef<Path>,
        name: &str,
        out: impl AsRef<Path>,
        graph: Option<super::GraphOptions>,
        restrictions: impl FnOnce(&crate::State) -> Result<super::Rules>,
    ) -> Result<Self> {
        let records = collect(source.as_ref(), name)?;
        let root = env.create_with(&records[0].world, Mode::Single)?;
        let rules = restrictions(&root)?;
        rules.validate()?;
        let mut trie = prefix_tree(&records, &root.checkpoint())?;
        let session = Self::prepare(out, root, true, graph, rules)?;
        {
            let c = session.db.unchecked_transaction()?;
            let mut p = store::progress(&c)?;
            c.execute("DELETE FROM jobs WHERE node=0", [])?;
            p.total.pending = 0;
            let mut stack = vec![(session.root.snapshot(), 0usize, 0i64, 0u64, 0u64)];
            if p.total.reductions.cut_nodes > 0 {
                stack.clear();
            }
            let mut leaves = 0;
            while let Some((state, idx, id, depth, decisions)) = stack.pop() {
                let stem = std::mem::take(&mut trie[idx]);
                if let Some(i) = stem.leaf {
                    leaves += 1;
                    let cp = &records[i];
                    if state.prompt() != cp.prompt.as_ref()
                        || state.stop() != &cp.stop
                        || state.board() != cp.board
                    {
                        return Err(format!("恢复到第 {i} 条路径时，局面或提示不一致").into());
                    }
                    if state.prompt().is_some() {
                        store::enqueue(&c, &mut p.total, id, None, None)?;
                    }
                    continue;
                }
                let seat = state.prompt().ok_or("清单路径越过回合末")?.seat;
                let view = Scene::read(state.engine());
                let mut children = stem.children;
                let mut page = super::page::Page::default();
                let cap = children.len() + 1;
                loop {
                    page.fill(&state, cap, &p.total.rules, &c, id)?;
                    if page.minimum_width() >= cap {
                        return Err(format!("导入节点 {id} 缺少必要动作").into());
                    }
                    if page.drained() {
                        break;
                    }
                }
                page.account(&c, id, &mut p.total.reductions)?;
                let width = page.minimum_width();
                if width == 0
                    || (page.charges_decision(&p.total.rules)
                        && p.total.rules.max_decisions.is_some_and(|n| decisions >= n))
                {
                    store::cut_wait(
                        &c,
                        &mut p.total,
                        id,
                        if width == 0 {
                            "all_filtered"
                        } else {
                            "max_decisions"
                        },
                    )?;
                    continue;
                }
                for (slot, (raw, a)) in page.raw_slots().zip(page.answers()).enumerate() {
                    let k = children
                        .iter()
                        .position(|(f, _)| &f.answer == a)
                        .ok_or_else(|| {
                            format!(
                                "已保存的三层树缺少节点 {id} 下的动作 {slot}，不能据此跳过该分支"
                            )
                        })?;
                    let (frame, next) = children.swap_remove(k);
                    let mut child = state.snapshot();
                    let edge = Edge {
                        parent: id,
                        slot,
                        raw_slot: raw,
                        forced: width == 1,
                        depth: depth + 1,
                        decisions: decisions + u64::from(page.charges_decision(&p.total.rules)),
                    };
                    let (target, _, cut) =
                        store::apply(&c, &mut p.total, &mut child, edge, a.clone(), &view, None)??;
                    if child.latest() != Some(&frame) {
                        return Err(format!("恢复节点 {target} 的事件不符").into());
                    }
                    if !cut {
                        stack.push((child, next, target, edge.depth, edge.decisions));
                    }
                }
                if !children.is_empty() && !p.total.rules.filters() {
                    return Err(format!("节点 {id} 下存在额外动作").into());
                }
                store::closed(&c, &mut p.total, id, width, seat, None)?;
            }
            let done = p.total.pending == 0;
            store::audit(&c, &p.total, done)?;
            p.imported_edges = p.total.edges;
            p.imported_leaves = leaves;
            p.imported_pending = p.total.pending;
            p.run.status = if !done {
                "paused"
            } else if p.total.scoped() {
                "scope_complete"
            } else {
                "complete"
            }
            .into();
            p.run.reason = "imported".into();
            store::save_progress(&c, &p)?;
            c.commit()?;
        }
        Ok(session)
    }
}
