//! 从未分段的新搜索直接复用父链。每个节点额外保留两个字节用于统计终场走法。
//! 菜单过宽、手动接管或跨段恢复时改用数据库遍历。
use super::{Batch, Hop, Memory, Pages, Result, secondary::Op};
use crate::search::graph::report::Entry;
use rusqlite::Connection;

const WAIT: u8 = 255;
const END: u8 = 254;
const LINK: u8 = 253;
const CUT: u8 = 252;
#[derive(Clone, Copy)]
pub(super) struct Mark {
    slot: u8,
    status: u8,
}

pub(super) fn root() -> Pages<Mark> {
    let mut marks = Pages::default();
    marks.push(Mark {
        slot: 0,
        status: WAIT,
    });
    marks
}

pub(super) fn append(marks: &mut Pages<Mark>, batch: &Batch) -> Option<()> {
    if batch.focused || marks.len() != batch.first as usize {
        return None;
    }
    let width = |n: usize| u8::try_from(n).ok().filter(|w| *w < CUT);
    for row in &batch.rows {
        let node = &row.node;
        let status = match (node.kind, node.width) {
            ("end" | "win", None) => END,
            ("cut", None) => CUT,
            ("link", None) => LINK,
            ("wait", None) => WAIT,
            ("wait", Some(n)) => width(n)?,
            _ => return None,
        };
        marks.push(Mark {
            slot: u8::try_from(node.edge.slot).ok()?,
            status,
        });
    }
    for &(id, n) in &batch.closed {
        let entry = marks.get_mut(id as usize)?;
        if entry.status != WAIT {
            return None;
        }
        entry.status = width(n)?;
    }
    for op in &batch.ops {
        if let Op::Cut(id, _) = op {
            let entry = marks.get_mut(*id as usize)?;
            if entry.status != WAIT {
                return None;
            }
            entry.status = CUT;
        }
    }
    Some(())
}

pub(in crate::search) struct Topology {
    marks: Pages<Mark>,
    history: Pages<Hop>,
}
impl Memory {
    pub fn take_topology(&self) -> Option<Topology> {
        let mut m = self.0.borrow_mut();
        let marks = m.marks.take()?;
        if m.first != 1 || !m.far_parents.is_empty() || marks.len() != m.history.len() + 1 {
            return None;
        }
        Some(Topology {
            marks,
            history: std::mem::take(&mut m.history),
        })
    }
}
impl Topology {
    // 所有节点插入、菜单封口和合流都在同一组批事务中校验过写入行数。
    // 合流目标和快捷边仍按实际持久化的关系读取，不为少量稀疏边再建索引。
    pub fn read(self, db: &Connection, mut push: impl FnMut(Entry) -> Result<()>) -> Result<()> {
        let mut q = db.prepare("SELECT node,target FROM redirects ORDER BY node")?;
        let mut links = q.query([])?;
        let mut hops = self.history.into_values();
        for (at, m) in self.marks.into_values().enumerate() {
            let id = at as i64;
            let target = if m.status == LINK {
                let r = links.next()?.ok_or("缺少合流记录")?;
                if r.get::<_, i64>(0)? != id {
                    return Err("合流记录与入边不一致".into());
                }
                Some(r.get(1)?)
            } else {
                None
            };
            push(Entry {
                actual: id,
                parent: if at == 0 {
                    None
                } else {
                    Some(id - i64::from(hops.next().ok_or("拓扑父链过短")?.back))
                },
                slot: i64::from(m.slot),
                width: (m.status < CUT).then_some(u32::from(m.status)),
                link: m.status == LINK,
                terminal: m.status == END,
                open: m.status == WAIT,
                wait: m.status == WAIT || m.status < CUT,
                target,
            })?;
        }
        if links.next()?.is_some() {
            return Err("存在没有入边的合流记录".into());
        }
        Ok(())
    }
}
