//! 可选的 IW(1/2) 剪枝。用发生次数区分同名副本，以更浅的深度重新打开事实。
use super::*;
use crate::search::memory::Memory;
pub(in crate::search) const UPSERT_FACT: &str = "INSERT INTO iw(atom,depth) VALUES(?1,?2)
            ON CONFLICT(atom) DO UPDATE SET depth=excluded.depth WHERE excluded.depth<iw.depth";
use rusqlite::{Connection, params};

fn facts(r: &Rules, d: &Duel) -> Vec<[u32; 4]> {
    let mut atoms = Vec::new();
    let mut counts = BTreeMap::new();
    for c in &d.cards {
        let zone = c.current.location as u32;
        let seat = c.current.controler as u32;
        if zone == 0 || seat > 1 || zone & (LOCATION_DECK | LOCATION_OVERLAY) != 0 {
            continue;
        }
        let id = canon(d, c.data.code);
        let tag = seat << 16 | zone;
        let count = counts.entry((tag, id)).or_insert(0);
        *count += 1;
        atoms.push([tag, id, *count, 0]);
        if zone & LOCATION_ONFIELD != 0 {
            atoms.push([tag | 0x8000, id, c.current.sequence, c.current.position]);
        }
    }
    for (i, p) in d.player.iter().enumerate() {
        atoms.push([0x10000000, i as u32, p.list_main.len() as u32, p.lp as u32]);
    }
    atoms.push([
        0x20000000,
        r.player as u32,
        d.infos.phase as u32,
        d.core.current_chain.len() as u32,
    ]);
    atoms.sort_unstable();
    atoms
}

pub(super) fn assess(
    db: &Connection,
    r: &Rules,
    s: &State,
    line: &mut line::Line,
    stats: &mut Reductions,
    patience: u32,
    (root, ram): (Option<i64>, Option<&Memory>),
) -> Result<Option<&'static str>> {
    let d = s.engine();
    // 不在强制链、材料对话或终止节点中途截断。
    if !s.prompt().is_some_and(|p| {
        p.seat == r.player && matches!(p.kind.as_str(), "SelectIdleCmd" | "SelectBattleCmd")
    }) {
        return Ok(None);
    }
    let atoms = facts(r, d);
    let partition = line::matched(d, r.player, &r.target) as u32;
    let mut bytes = Vec::with_capacity(48);
    if let Some(root) = root {
        bytes.extend(u32::MAX.to_le_bytes());
        bytes.extend(root.to_le_bytes());
    }
    bytes.extend(partition.to_le_bytes());
    for n in &line.achieved {
        bytes.extend(n.to_le_bytes());
    }
    let prefix = bytes.len();
    let mut query = ram
        .is_none()
        .then(|| db.prepare_cached(UPSERT_FACT))
        .transpose()?;
    let depth = line.decisions;
    let mut observe = |bytes: &[u8]| -> Result<bool> {
        if let Some(m) = ram {
            m.observe(db, bytes, depth)
        } else {
            Ok(query
                .as_mut()
                .expect("直接写入")
                .execute(params![bytes, depth])?
                > 0)
        }
    };
    let mut fresh = false;
    for (i, atom) in atoms.iter().enumerate() {
        bytes.truncate(prefix);
        for n in atom {
            bytes.extend(n.to_le_bytes());
        }
        fresh |= observe(&bytes)?;
        if r.novelty_width == 2 {
            for prev in &atoms[..i] {
                bytes.truncate(prefix + 16);
                for n in prev {
                    bytes.extend(n.to_le_bytes());
                }
                fresh |= observe(&bytes)?;
            }
        }
    }
    if fresh {
        line.stale = 0;
        stats.novelty_new += 1;
    } else {
        line.stale = line.stale.saturating_add(1);
    }
    Ok((line.stale > patience).then_some("novelty"))
}
