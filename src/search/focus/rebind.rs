//! 从原代表的已封口菜单移植一段后缀。真实前缀下的所有候选都要能一一对应。
//! 只采用重新执行后的消息和场面，任一菜单不能对应就保留真实待办。
use super::*;
use crate::{Command, Entity, Frame, Zone, search::graph};
use std::collections::VecDeque;

#[derive(Default, Clone)]
struct Map {
    zones: Option<(Zone, Zone)>,
    entities: Vec<(u32, u32)>,
}
fn entities(a: &Answer) -> Vec<&Entity> {
    match a {
        Answer::Command { source, .. } => source.iter().collect(),
        Answer::Chain { source, .. } | Answer::Toggle { card: source, .. } => vec![source],
        Answer::Cards { cards, .. } => cards.iter().collect(),
        _ => vec![],
    }
}
impl Map {
    fn new(actual: &Answer, original: &Answer) -> Self {
        let mut m = Self::default();
        if let (Answer::Places(a), Answer::Places(b)) = (actual, original)
            && a.len() == 1
            && b.len() == 1
            && a[0].seat == b[0].seat
            && a[0].location == b[0].location
        {
            m.zones = Some((a[0], b[0]));
        }
        let a = entities(actual);
        let b = entities(original);
        if a.len() == b.len() {
            for (x, y) in a.iter().zip(b) {
                if x.code == y.code
                    && x.controller == y.controller
                    && x.location == y.location
                    && x.id != y.id
                {
                    m.entities.push((x.id, y.id));
                }
            }
        }
        m
    }
    fn zone(&self, z: &Zone) -> Zone {
        if let Some((a, b)) = self.zones {
            if *z == a {
                return b;
            }
            if *z == b {
                return a;
            }
        }
        *z
    }
    fn card(&self, a: &Entity, b: &Entity) -> bool {
        let id = self
            .entities
            .iter()
            .find_map(|&(x, y)| {
                if x == b.id {
                    Some(y)
                } else if y == b.id {
                    Some(x)
                } else {
                    None
                }
            })
            .unwrap_or(b.id);
        a.id == id && a.code == b.code && a.controller == b.controller && a.location == b.location
    }
    fn matches(&self, actual: &Answer, source: &Answer) -> bool {
        match (actual, source) {
            (Answer::Places(a), Answer::Places(b)) => {
                a.iter().copied().eq(b.iter().map(|z| self.zone(z)))
            }
            (
                Answer::Toggle {
                    card: a, remove: x, ..
                },
                Answer::Toggle {
                    card: b, remove: y, ..
                },
            ) => x == y && self.card(a, b),
            (Answer::Cards { cards: a, .. }, Answer::Cards { cards: b, .. }) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|c| b.iter().filter(|o| self.card(c, o)).count() == 1)
            }
            (
                Answer::Command {
                    command: x,
                    source: Some(a),
                    index: i,
                    battle: p,
                },
                Answer::Command {
                    command: y,
                    source: Some(b),
                    index: j,
                    battle: q,
                },
            ) => p == q && x == y && (*x != Command::Activate || i == j) && self.card(a, b),
            (
                Answer::Chain {
                    source: a,
                    index: x,
                },
                Answer::Chain {
                    source: b,
                    index: y,
                },
            ) => x == y && self.card(a, b),
            _ => actual == source,
        }
    }
}
fn frame(db: &Connection, id: i64) -> Result<Frame> {
    let (parent, slot, raw) = db
        .prepare_cached("SELECT parent,slot,frame FROM nodes WHERE id=?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    store::read_frame(db, id, parent, slot, raw)
}
struct Item {
    node: i64,
    source: i64,
    state: Box<State>,
    map: Map,
}

fn menu(
    db: &Connection,
    stats: &Stats,
    work: &Item,
    left: usize,
) -> Result<Option<(Page, Vec<i64>)>> {
    let Some(p) = work.state.prompt() else {
        return Ok(None);
    };
    let width: Option<usize> = db
        .prepare_cached(
            "SELECT width FROM nodes WHERE id=?1 AND kind='wait' AND prompt=?2 AND seat=?3",
        )?
        .query_row(params![work.source, p.kind, p.seat], |r| r.get(0))
        .optional()?
        .flatten();
    let Some(n) = width.filter(|w| *w > 0 && *w <= left.min(64)) else {
        return Ok(None);
    };
    let mut page = Page::default();
    page.fill(&work.state, n + 1, &stats.rules, db, work.node)?;
    if !page.drained() || page.minimum_width() != n {
        return Ok(None);
    }
    let mut q = db.prepare_cached(
        "SELECT n.id,coalesce(r.target,n.id) FROM nodes n LEFT JOIN redirects r ON n.id=r.node
        WHERE n.parent=?1 AND n.slot<?2 ORDER BY n.slot",
    )?;
    let mut rows = q.query(params![work.source, n])?;
    let mut options = Vec::new();
    while let Some(row) = rows.next()? {
        let f = frame(db, row.get(0)?)?;
        options.push((f.answer, row.get::<_, i64>(1)?));
    }
    let mut mapped = Vec::with_capacity(n);
    for answer in page.answers() {
        let mut found = options
            .iter()
            .enumerate()
            .filter(|(_, v)| work.map.matches(answer, &v.0));
        let Some((i, _)) = found.next() else {
            return Ok(None);
        };
        if found.next().is_some() {
            return Ok(None);
        }
        mapped.push(options.swap_remove(i).1);
    }
    Ok(Some((page, mapped)))
}

pub(super) fn carry(
    db: &Connection,
    origin: &State,
    stats: &mut Stats,
    limit: usize,
) -> Result<usize> {
    if limit == 0
        || stats.focus.is_none()
        || stats.graph.is_none()
        || stats.rules.novelty.is_some()
        || stats.rules.optimize
        || stats.rules.max_decisions.is_some()
    {
        return Ok(0);
    }
    let _span = profile::span("focus_rebind");
    let mut q = db.prepare(
        "SELECT r.node,r.source FROM expanded_links r JOIN active_jobs a ON a.node=r.node
       JOIN jobs j ON j.node=a.node JOIN nodes t ON t.id=r.source
       WHERE j.emitted=0 AND j.cursor IS NULL AND a.error IS NULL AND t.width IS NOT NULL
       AND NOT EXISTS(SELECT 1 FROM nodes x WHERE x.parent=r.node)
       ORDER BY r.node LIMIT 32",
    )?;
    let seeds = q
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut queue = VecDeque::new();
    for (node, source) in seeds {
        let state = Box::new(store::reconstruct(db, origin, node, &mut ())?.0);
        let map = if source > 0 {
            Map::new(&frame(db, node)?.answer, &frame(db, source)?.answer)
        } else {
            Map::default()
        };
        queue.push_back(Item {
            node,
            source,
            state,
            map,
        });
    }
    let mut done = 0;
    let mut cache = store::WriteCache::open(db, 64)?;
    while let Some(w) = queue.pop_front() {
        if done >= limit || crate::search::os::cancelled() {
            break;
        }
        let Some((mut page, mapped)) = menu(db, stats, &w, limit - done)? else {
            continue;
        };
        let (depth, decisions, scene): (u64, u64, i64) = db
            .prepare_cached("SELECT raw_depth,decision_depth,scene FROM nodes WHERE id=?1")?
            .query_row([w.node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        if db
            .prepare_cached("DELETE FROM active_jobs WHERE node=?1")?
            .execute([w.node])?
            != 1
            || db
                .prepare_cached("DELETE FROM jobs WHERE node=?1")?
                .execute([w.node])?
                != 1
        {
            return Err("移植后缀时找不到待办".into());
        }
        stats.pending -= 1;
        stats.focus.as_mut().unwrap().pending -= 1;
        cache.remember(w.node, scene);
        let view = super::super::Scene::read(w.state.engine());
        let seat = w.state.prompt().unwrap().seat;
        for source in mapped {
            let a = page.first().unwrap().clone();
            let edge = store::Edge {
                parent: w.node,
                slot: page.emitted,
                raw_slot: page.raw_slot(),
                forced: page.unique(),
                depth: depth + 1,
                decisions: decisions + u64::from(page.charges_decision(&stats.rules)),
            };
            let mut child = Box::new(w.state.snapshot());
            let step =
                graph::Step::capture(stats.graph.as_ref().unwrap(), &child, &a, &stats.rules);
            let (id, _, cut) =
                match store::apply(db, stats, &mut child, edge, a, &view, Some(&mut cache))? {
                    Ok(landing) => landing,
                    Err(_) => {
                        store::enqueue(db, stats, w.node, Some(&page), None)?;
                        break;
                    }
                };
            done += 1;
            page.accept();
            if cut || child.prompt().is_none() {
                continue;
            }
            let g = stats.graph.as_mut().unwrap();
            g.focused = true;
            let linked = step.arrive(
                db,
                g,
                (edge, id, &child, &stats.rules, origin),
                None,
                |target, compare| {
                    let (other, n) = store::reconstruct(db, origin, target, &mut ())?;
                    Ok((compare(&other), Some(n)))
                },
            )?;
            stats.reductions.material_hits = g.material_sets;
            stats.reductions.state_hits = g.normalized;
            stats.reductions.dedup_checks = g.candidates;
            if !linked {
                store::enqueue(db, stats, id, None, None)?;
                if queue.len() < 128 {
                    queue.push_back(Item {
                        node: id,
                        source,
                        state: child,
                        map: w.map.clone(),
                    });
                }
            }
        }
        if page.complete() {
            page.account(db, w.node, &mut stats.reductions)?;
            store::closed(db, stats, w.node, page.emitted, seat, Some(&mut cache))?;
        }
    }
    cache.flush(db)?;
    Ok(done)
}
