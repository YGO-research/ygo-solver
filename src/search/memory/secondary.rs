//! 同一批里可见的菜单、等价类、选材方案和独立动作见证。
use super::{Map, Memory, Result};
use crate::search::rules::line::Line;
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Clone, PartialEq, Eq, Hash)]
pub(in crate::search) enum Key {
    Dialog(i64),
    Class(i64, Vec<u8>),
    Material(Vec<u8>),
    Folded([u8; 32]),
}
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::search) enum Blob {
    Plan(i64),
    Path(i64),
    Options(i64),
}

#[derive(Default)]
pub(super) struct Lookup {
    lines: Map<i64, Arc<Line>>,
    facts: Map<Vec<u8>, u64>,
    keys: Map<Key, i64>,
    blobs: Map<Blob, Vec<u8>>,
    pairs: BTreeMap<(i64, u32, u32), (i64, Vec<u8>)>,
    pub(super) bytes: usize,
}
impl Lookup {
    pub(super) fn warm(&mut self, db: &Connection) -> Result<()> {
        let mut q = db.prepare("SELECT digest,target FROM folded")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            self.keys.insert(Key::Folded(row.get(0)?), row.get(1)?);
        }
        Ok(())
    }
}
impl Memory {
    pub fn history(&self, id: i64) -> Option<Arc<Line>> {
        self.0.borrow().aux.lines.get(&id).cloned()
    }
    pub fn remember_line(&self, id: i64, line: Line) {
        let mut m = self.0.borrow_mut();
        m.aux.bytes += line.size() + 64;
        let line = Arc::new(line);
        m.aux.lines.insert(id, Arc::clone(&line));
        m.batch.ops.push(Op::History(id, line));
    }
    // 历史可能从根、另一批或已提交的旧图段开始，每个不同的事实只回查一次。
    pub fn observe(&self, db: &Connection, atom: &[u8], depth: u64) -> Result<bool> {
        let mut m = self.0.borrow_mut();
        if let Some(v) = m.aux.facts.get_mut(atom) {
            if *v <= depth {
                return Ok(false);
            }
            *v = depth;
        } else {
            let old: Option<u64> = db
                .prepare_cached("SELECT depth FROM iw WHERE atom=?1")?
                .query_row([atom], |r| r.get(0))
                .optional()?;
            m.aux.bytes += 56 + atom.len();
            m.aux
                .facts
                .insert(atom.to_vec(), old.map_or(depth, |d| d.min(depth)));
            if old.is_some_and(|d| d <= depth) {
                return Ok(false);
            }
        }
        m.batch.ops.push(Op::Fact(atom.to_vec(), depth));
        Ok(true)
    }
}
impl Key {
    pub fn get(&self, db: &Connection, ram: Option<&Memory>) -> Result<Option<i64>> {
        if let Some(mem) = ram {
            let m = mem.0.borrow();
            if let Some(&target) = m.aux.keys.get(self) {
                return Ok(Some(target));
            }
            if m.first == 1 {
                return Ok(None);
            }
        }
        Ok(match self {
            Self::Dialog(n) => db
                .prepare_cached("SELECT entry FROM dialogs WHERE node=?1")?
                .query_row(params![n], |r| r.get(0))
                .optional()?,
            Self::Class(n, k) => db
                .prepare_cached(
                    "SELECT target FROM equivalent_choices WHERE parent=?1 AND class=?2",
                )?
                .query_row(params![n, k], |r| r.get(0))
                .optional()?,
            Self::Material(n) => db
                .prepare_cached("SELECT target FROM material_choices WHERE digest=?1")?
                .query_row(params![n], |r| r.get(0))
                .optional()?,
            Self::Folded(n) => db
                .prepare_cached("SELECT target FROM folded WHERE digest=?1")?
                .query_row(params![n], |r| r.get(0))
                .optional()?,
        })
    }
    pub fn set(self, db: &Connection, ram: Option<&Memory>, to: i64) -> Result<()> {
        if let Some(mem) = ram {
            let mut m = mem.0.borrow_mut();
            m.aux.bytes += 80
                + match &self {
                    Self::Material(k) | Self::Class(_, k) => k.len(),
                    _ => 0,
                };
            m.aux.keys.insert(self.clone(), to);
            m.batch.ops.push(Op::Map(self, to));
            Ok(())
        } else {
            Op::Map(self, to).apply(db)
        }
    }
}
impl Blob {
    pub fn read(&self, db: &Connection, ram: Option<&Memory>) -> Result<Option<Vec<u8>>> {
        let (id, query) = match *self {
            Self::Plan(n) => (n, "SELECT body FROM plans WHERE node=?1"),
            Self::Path(n) => (n, "SELECT body FROM set_paths WHERE node=?1"),
            Self::Options(n) => (n, "SELECT body FROM set_options WHERE node=?1"),
        };
        if let Some(mem) = ram {
            let m = mem.0.borrow();
            if let Some(v) = m.aux.blobs.get(self) {
                return Ok(Some(v.clone()));
            }
            if id >= m.first {
                return Ok(None);
            }
        }
        Ok(db
            .prepare_cached(query)?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }
    pub fn write(
        self,
        db: &Connection,
        ram: Option<&Memory>,
        body: Vec<u8>,
        parent: i64,
        card: u32,
    ) -> Result<()> {
        if let Some(mem) = ram {
            let mut m = mem.0.borrow_mut();
            m.aux.bytes += body.len() + 64;
            m.aux.blobs.insert(self, body.clone());
            m.batch.ops.push(Op::Put(self, body, parent, card));
            Ok(())
        } else {
            Op::Put(self, body, parent, card).apply(db)
        }
    }
}
pub(in crate::search) enum Op {
    Map(Key, i64),
    Put(Blob, Vec<u8>, i64, u32),
    Omit(i64, Vec<u8>),
    Link(i64, usize, i64, u32),
    Pair(i64, u32, u32, i64, Vec<u8>),
    Cut(i64, String),
    Consume(i64, usize),
    Excluded(i64, String),
    History(i64, Arc<Line>),
    Rank(i64, u32, u32, u64),
    Fact(Vec<u8>, u64),
}
impl Op {
    pub(super) fn apply(self, db: &Connection) -> Result<()> {
        match self {
            Self::Map(key, to) => match key {
                Key::Dialog(k) => db
                    .prepare_cached("INSERT INTO dialogs VALUES(?1,?2)")?
                    .execute(params![k, to])?,
                Key::Class(p, k) => db
                    .prepare_cached("INSERT OR REPLACE INTO equivalent_choices VALUES(?1,?2,?3)")?
                    .execute(params![p, k, to])?,
                Key::Material(k) => db
                    .prepare_cached("INSERT OR REPLACE INTO material_choices VALUES(?1,?2)")?
                    .execute(params![k, to])?,
                Key::Folded(k) => db
                    .prepare_cached("INSERT OR REPLACE INTO folded VALUES(?1,?2)")?
                    .execute(params![k, to])?,
            },
            Self::Put(key, body, origin, card) => match key {
                Blob::Plan(id) => db
                    .prepare_cached("INSERT INTO plans VALUES(?1,?2)")?
                    .execute(params![id, body])?,
                Blob::Path(id) => db
                    .prepare_cached("INSERT INTO set_paths VALUES(?1,?2,?3,?4)")?
                    .execute(params![id, origin, card, body])?,
                Blob::Options(id) => db
                    .prepare_cached("INSERT INTO set_options VALUES(?1,?2)")?
                    .execute(params![id, body])?,
            },
            Self::Omit(id, body) => db
                .prepare_cached("INSERT INTO omitted VALUES(?1,?2)")?
                .execute(params![id, body])?,
            Self::Link(p, raw, target, n) => db
                .prepare_cached("INSERT INTO shortcuts VALUES(?1,?2,?3,?4)")?
                .execute(params![p, raw, target, n])?,
            Self::Pair(o, a, b, t, body) => db
                .prepare_cached("INSERT OR IGNORE INTO set_pairs VALUES(?1,?2,?3,?4,?5)")?
                .execute(params![o, a, b, t, body])?,
            Self::History(id, line) => return line.write(db, id),
            Self::Fact(atom, depth) => db
                .prepare_cached(crate::search::rules::novelty::UPSERT_FACT)?
                .execute(params![atom, depth])?,
            Self::Rank(id, burned, actions, decisions) => db
                .prepare_cached("INSERT INTO ranked VALUES(?1,?2,?3,?4)")?
                .execute(params![id, burned, actions, decisions])?,
            Self::Excluded(id, reason) => db
                .prepare_cached("INSERT INTO cuts VALUES(?1,?2)")?
                .execute(params![id, reason])?,
            Self::Consume(parent, slot) => {
                let n = db
                    .prepare_cached("DELETE FROM picked WHERE parent=?1 AND slot=?2")?
                    .execute(params![parent, slot])?;
                if n != 1 {
                    return Err("已执行的接管动作不在原菜单".into());
                }
                n
            }
            Self::Cut(id, reason) => {
                if db
                    .prepare_cached(
                        "UPDATE nodes SET kind='cut' WHERE id=?1 AND kind='wait' AND width IS NULL",
                    )?
                    .execute([id])?
                    != 1
                {
                    return Err(format!("节点 {id} 不能裁剪").into());
                }
                db.prepare_cached("INSERT INTO cuts VALUES(?1,?2)")?
                    .execute(params![id, reason])?
            }
        };
        Ok(())
    }
    pub fn submit(self, db: &Connection, ram: Option<&Memory>) -> Result<()> {
        if let Some(mem) = ram {
            let mut m = mem.0.borrow_mut();
            if let Self::Pair(o, a, b, t, data) = &self {
                if m.aux.pairs.contains_key(&(*o, *b, *a)) {
                    return Ok(());
                }
                if *o < m.first && db.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM set_pairs WHERE origin=?1 AND first=?2 AND second=?3)",
                )?.query_row(params![o,a,b],|r|r.get::<_,bool>(0))? {
                    return Ok(());
                }
                m.aux.bytes += data.len() + 72;
                m.aux.pairs.insert((*o, *b, *a), (*t, data.clone()));
            }
            m.batch.ops.push(self);
            Ok(())
        } else {
            self.apply(db)
        }
    }
}
pub(in crate::search) fn pairs(
    db: &Connection,
    ram: Option<&Memory>,
    origin: i64,
    second: u32,
) -> Result<Vec<(i64, Vec<u8>)>> {
    let mut found = BTreeMap::new();
    if ram.is_none_or(|m| origin < m.0.borrow().first) {
        let mut q = db.prepare_cached(
            "SELECT first,target,body FROM set_pairs WHERE origin=?1 AND second=?2
             AND (NOT EXISTS(SELECT 1 FROM active_nodes) OR target IN (SELECT node FROM active_nodes))
             ORDER BY first",
        )?;
        let mut rows = q.query(params![origin, second])?;
        while let Some(r) = rows.next()? {
            found.insert(r.get::<_, u32>(0)?, (r.get(1)?, r.get(2)?));
        }
    }
    if let Some(mem) = ram {
        let m = mem.0.borrow();
        for (&(_, _, a), v) in m
            .aux
            .pairs
            .range((origin, second, 0)..=(origin, second, u32::MAX))
        {
            found.insert(a, v.clone());
        }
    }
    Ok(found.into_values().collect())
}
pub(in crate::search) fn parent(
    db: &Connection,
    ram: Option<&Memory>,
    id: i64,
) -> Result<(i64, bool)> {
    if let Some(m) = ram
        && let Some((p, f)) = m.parent(id)
    {
        return Ok((p, f));
    }
    Ok(db
        .prepare_cached("SELECT parent,forced FROM nodes WHERE id=?1")?
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))?)
}
