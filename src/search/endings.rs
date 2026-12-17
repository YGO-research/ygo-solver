//! 查询用终场投影。保留可直接回放的代表节点，不让展示口径参与内核判重。
use super::{GraphOptions, Progress, Reader, Result, Scene, focus, store};
use rusqlite::Connection;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::collections::hash_map::Entry;
use ygo_core::constants::{LOCATION_ONFIELD, POS_FACEDOWN, POS_FACEUP};

#[derive(Hash, PartialEq, Eq)]
struct Resources {
    turn: i16,
    player: u8,
    phase: u16,
    lp: [i32; 2],
    deck: [usize; 2],
    extra: [usize; 2],
    chain: Vec<(u8, u32)>,
}

#[derive(Hash, PartialEq, Eq)]
struct Key {
    resources: Option<Resources>,
    cards: Vec<[u32; 5]>,
    overlay: Vec<[u32; 3]>,
    counters: Vec<[u32; 3]>,
}

impl Key {
    fn new(mut scene: Scene, field: Option<u32>) -> Result<Self> {
        let selected =
            |c: &[u32; 5]| field.is_none_or(|p| c[0] == p && c[1] & LOCATION_ONFIELD != 0);
        for c in &mut scene.cards {
            c[2] = 0;
            if c[1] & LOCATION_ONFIELD != 0 {
                c[3] = if c[3] & POS_FACEUP != 0 {
                    POS_FACEUP
                } else {
                    POS_FACEDOWN
                };
            }
        }
        if scene.overlay.is_empty() && scene.counters.is_empty() {
            scene.cards.retain(selected);
            scene.cards.sort_unstable();
        } else {
            // 同名怪兽也可能有不同的素材和指示物。先连同宿主排序，再重建下标。
            let mut attached = scene
                .cards
                .drain(..)
                .map(|c| (c, Vec::new(), Vec::new()))
                .collect::<Vec<_>>();
            for [owner, _, code] in scene.overlay.drain(..) {
                attached
                    .get_mut(owner as usize)
                    .ok_or("超量素材缺少宿主")?
                    .1
                    .push(code);
            }
            for [owner, kind, count] in scene.counters.drain(..) {
                attached
                    .get_mut(owner as usize)
                    .ok_or("指示物缺少宿主")?
                    .2
                    .push([kind, count]);
            }
            for (_, stack, counters) in &mut attached {
                stack.sort_unstable();
                counters.sort_unstable();
            }
            attached.sort_unstable();
            for (c, stack, counters) in attached {
                if !selected(&c) {
                    continue;
                }
                let owner = scene.cards.len() as u32;
                scene.cards.push(c);
                scene.overlay.extend(
                    stack
                        .into_iter()
                        .enumerate()
                        .map(|(slot, code)| [owner, slot as u32, code]),
                );
                scene.counters.extend(
                    counters
                        .into_iter()
                        .map(|[kind, count]| [owner, kind, count]),
                );
            }
        }
        Ok(Self {
            resources: field.is_none().then_some(Resources {
                turn: scene.turn,
                player: scene.player,
                phase: scene.phase,
                lp: scene.lp,
                deck: scene.deck,
                extra: scene.extra,
                chain: scene.chain,
            }),
            cards: scene.cards,
            overlay: scene.overlay,
            counters: scene.counters,
        })
    }
}

fn grouped_by_default(p: &Progress) -> bool {
    let s = &p.total;
    s.rules.sensitivity.is_some()
        && (s.rules.reduces()
            || s.graph
                .as_ref()
                .is_none_or(|g| g.options != GraphOptions::EXACT))
}

struct Representative {
    id: i64,
    node: i64,
    body: Vec<u8>,
    visits: u64,
    hits: u64,
    variants: u64,
}

impl Reader {
    /// 先按原始场面筛选，再分组、分页。游标是每组最早的真实场面号。
    pub fn endings(
        &self,
        after: i64,
        limit: usize,
        card: Option<u32>,
        seat: Option<u32>,
        zone: Option<u32>,
        group: Option<&str>,
    ) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err("每页范围为 1 至 1000 项".into());
        }
        let tx = self.connection().unchecked_transaction()?;
        let p = store::progress(&tx)?;
        let group = group.unwrap_or(if grouped_by_default(&p) {
            "resources"
        } else {
            "exact"
        });
        let field = match group {
            "exact" => return self.stored_scenes(after, limit, true, card, seat, zone),
            "resources" => None,
            "field" => Some(seat.unwrap_or(u32::from(p.total.rules.player))),
            _ => return Err("--group 取 exact、resources 或 field".into()),
        };
        let sql = focus::sql(
            &tx,
            "SELECT id,body,visits,ends,first_end FROM views WHERE first_end IS NOT NULL ORDER BY id",
        )?;
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut seen = FxHashMap::<Key, Option<usize>>::default();
        let mut page = Vec::<Representative>::new();
        let mut more = false;
        let mut count = 0_u64;
        while let Some(row) = rows.next()? {
            let body: Vec<u8> = row.get(1)?;
            let scene: Scene = serde_json::from_slice(&body)?;
            if (card.is_some() || zone.is_some() || (seat.is_some() && field.is_none()))
                && !scene.cards.iter().any(|c| {
                    card.is_none_or(|v| v == c[4])
                        && seat.is_none_or(|v| v == c[0])
                        && zone.is_none_or(|v| v == c[1])
                        && field.is_none_or(|v| v == c[0] && c[1] & LOCATION_ONFIELD != 0)
                })
            {
                continue;
            }
            count += 1;
            let entry = seen.entry(Key::new(scene, field)?);
            let index = match entry {
                Entry::Occupied(e) => *e.get(),
                Entry::Vacant(e) => {
                    let id: i64 = row.get(0)?;
                    let idx = if id <= after {
                        None
                    } else if page.len() == limit {
                        more = true;
                        None
                    } else {
                        page.push(Representative {
                            id,
                            node: row.get(4)?,
                            body,
                            visits: 0,
                            hits: 0,
                            variants: 0,
                        });
                        Some(page.len() - 1)
                    };
                    e.insert(idx);
                    idx
                }
            };
            if let Some(i) = index {
                page[i].visits += row.get::<_, u64>(2)?;
                page[i].hits += row.get::<_, u64>(3)?;
                page[i].variants += 1;
            }
        }
        let cursor = if more {
            page.last().map(|row| row.id)
        } else {
            None
        };
        let mut scenes = Vec::with_capacity(page.len());
        for r in page {
            let board: Scene = serde_json::from_slice(&r.body)?;
            scenes.push(
                json!({"id":r.id,"node":r.node,"board":board,"event_offset":null,
                "total_hits":r.visits,"terminal_hits":r.hits,"variants":r.variants}),
            );
        }
        Ok(
            json!({"scenes":scenes,"next_after":cursor,"group_by":group,"group_count":seen.len(),
            "matched_scenes":count,"field_seat":field}),
        )
    }
}

/// 只在新模式的完成报告和主动请求详细报告时统计，避免在调度和进度轮询里扫描终场。
pub(super) fn counts(
    db: &Connection,
    p: &Progress,
    summary: &mut Value,
    details: bool,
) -> Result<()> {
    if !details && (!grouped_by_default(p) || summary["complete"] != true) {
        return Ok(());
    }
    let sql = focus::sql(db, "SELECT body FROM views WHERE first_end IS NOT NULL")?;
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut resources = FxHashSet::default();
    let mut fields = FxHashSet::default();
    let seat = u32::from(p.total.rules.player);
    while let Some(row) = rows.next()? {
        let scene: Scene = serde_json::from_slice(&row.get::<_, Vec<u8>>(0)?)?;
        if resources.insert(Key::new(scene.clone(), None)?) {
            fields.insert(Key::new(scene, Some(seat))?);
        }
    }
    summary["resource_groups"] = json!(resources.len());
    summary["field_groups"] = json!(fields.len());
    summary["field_seat"] = json!(seat);
    Ok(())
}
