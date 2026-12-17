//! 固定张数的标准融合。探查只走到最后一次点选前，支付和之后的效果由正式路径执行。
use super::{Materials, Rules, material};
use crate::search::memory::{
    Memory,
    secondary::{Blob, parent},
};
use crate::{
    Answer, State,
    search::{self, NodeId, profile},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use ygo_cards::constants::HINTMSG_FMATERIAL;
use ygo_core::units::Unit;

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::search) struct Route {
    pub entities: Vec<u32>,
    pub slots: Vec<usize>,
    pub orders: u64,
}
pub(in crate::search) struct Probe {
    pub answer: Answer,
    pub child: Box<State>,
    pub transition: search::store::Transition,
}
fn empty_count(n: &u64) -> bool {
    *n == 0
}
#[derive(Serialize, Deserialize)]
pub(in crate::search) struct Plan {
    target: u32,
    prefix: Vec<u32>,
    routes: Vec<Route>,
    pub probes: u64,
    #[serde(default, skip_serializing_if = "empty_count")]
    pub skipped: u64,
    #[serde(skip)]
    pub ready: Vec<Probe>,
}
impl Plan {
    /// 标准固定融合中，仅把刚选入、未支付的那一张的立即退选指回上个真实菜单。
    pub fn reversible(&self, s: &State) -> Option<u32> {
        let current = s.engine();
        let last = s.latest()?;
        let Answer::Toggle {
            remove: false,
            card,
            ..
        } = &last.answer
        else {
            return None;
        };
        if !last.prompt.in_effect
            || last.prompt.kind != "SelectUnselectCard"
            || !current.core.must_select_cards.is_empty()
            || current.scope.as_ref().is_none_or(|sc| !sc.ops.is_empty())
            || current.fine_steps
            || self.prefix.last() != Some(&card.id)
            || self.routes.is_empty()
            || current.core.select_cards.is_empty()
            || !current.core.unselect_cards.iter().any(|c| c.0 == card.id)
            || !matches!(current.core.units.front(),Some(Unit::SelectUnselectCard(q)) if !q.cancelable&&!q.finishable)
        {
            return None;
        }
        Some(card.id)
    }
    pub fn omitted(&self, a: &Answer) -> bool {
        matches!(a,Answer::Toggle{remove:false,card,..} if !self.routes.iter().any(|r|r.entities.get(self.prefix.len())==Some(&card.id)))
    }
    pub fn summary(&self) -> serde_json::Value {
        let mut info = serde_json::json!({"target":self.target,"prefix":self.prefix,"routes":self.routes,"probes":self.probes});
        if self.skipped > 0 {
            info["covered_prefixes"] = serde_json::json!(self.skipped);
        }
        info
    }
    pub fn savings(&self) -> (u64, u64, u64) {
        if self.prefix.is_empty() {
            (
                self.routes.len() as u64,
                self.routes.iter().map(|r| r.orders - 1).sum(),
                self.probes,
            )
        } else {
            (0, 0, 0)
        }
    }
}
struct Explore<'a> {
    root: &'a State,
    width: usize,
    target: u32,
    actor: u8,
    probes: u64,
    paths: u64,
    skipped: u64,
    pool: Vec<u32>,
    distinct: BTreeMap<Vec<u32>, Route>,
    view: search::Scene,
    ready: Vec<Probe>,
}
fn menu(s: &State) -> Option<(u32, usize, u8)> {
    let d = s.engine();
    let (Some(Unit::SelectUnselectCard(q)), Some(Unit::SelectFusion(f))) =
        (d.core.units.front(), d.core.units.get(1))
    else {
        return None;
    };
    if !d.scope_waiting()
        || f.step != 2
        || f.forced_materials.is_some()
        || q.finishable
        || q.playerid != f.playerid
        || q.min != q.max
        || !(2..=4).contains(&q.min)
        || material::material_hint(s) != Some(HINTMSG_FMATERIAL)
    {
        return None;
    }
    let target = f.pcard?;
    let code = d.card(target).data.code;
    const FIXED: &[u32] = include!(concat!(env!("OUT_DIR"), "/fixed_mixes.rs"));
    if !FIXED.contains(&code)
        || d.card(target).script_code != 0 && d.card(target).script_code != code
    {
        return None;
    }
    let pool = d.group_opt(f.fusion_materials)?;
    if !d
        .core
        .select_cards
        .iter()
        .chain(&d.core.unselect_cards)
        .all(|id| pool.contains(*id))
    {
        return None;
    }
    Some((target.0, q.min as usize, q.playerid))
}
fn selected(s: &State) -> Vec<u32> {
    let mut ids: Vec<_> = s.engine().core.unselect_cards.iter().map(|c| c.0).collect();
    ids.sort_unstable();
    ids
}
impl Explore<'_> {
    /// 以原始实体池给未点击的剩余选项取上界。只有覆盖全部可能的补全
    /// 才略过新排列的前缀，未实际探查的排列不计入已验证的支付顺序。
    fn covered(&self, ids: &[u32]) -> bool {
        if self.pool.len() < self.width || !ids.iter().all(|id| self.pool.binary_search(id).is_ok())
        {
            return false;
        }
        let need = self.width - ids.len();
        let mut ways = 1usize;
        for i in 0..need {
            ways = ways.saturating_mul(self.pool.len() - ids.len() - i) / (i + 1);
            if ways > self.distinct.len() {
                return false;
            }
        }
        self.distinct
            .keys()
            .filter(|set| {
                ids.iter().all(|id| set.contains(id))
                    && set.iter().all(|id| self.pool.binary_search(id).is_ok())
            })
            .count()
            == ways
    }
    fn visit(&mut self, s: &State, ids: &mut Vec<u32>, slots: &mut Vec<usize>) -> Option<()> {
        let base = self.root.engine();
        let d = s.engine();
        if !ids.is_empty() {
            let mut expected = ids.clone();
            expected.sort_unstable();
            let p = s.prompt()?;
            let events = &s.latest()?.events;
            if menu(s)? != (self.target, self.width, self.actor)
                || selected(s) != expected
                || !Arc::ptr_eq(&base.scope.as_ref()?.snapshot, &d.scope.as_ref()?.snapshot)
                || base.infos != d.infos
                || base.random_state() != d.random_state()
                || base.player != d.player
                || base.core.current_chain != d.core.current_chain
                || base.field_effects != d.field_effects
                || d.cards.len() != base.cards.len()
                || events.len() != 19 + p.request.len()
                || events[19..] != p.request
                || !matches!(d.core.units.front(),Some(Unit::SelectUnselectCard(q)) if !q.cancelable)
            {
                return None;
            }
        }
        let mut adds = 0;
        for (i, a) in s.answers().ok()?.enumerate() {
            let Answer::Toggle {
                remove: false,
                card,
                ..
            } = &a
            else {
                continue;
            };
            if ids.contains(&card.id) {
                return None;
            }
            ids.push(card.id);
            slots.push(i);
            adds += 1;
            if ids.len() == self.width {
                self.paths += 1;
                if self.paths > 512 {
                    return None;
                }
                let mut key = ids.clone();
                key.sort_unstable();
                let route = self.distinct.entry(key).or_insert_with(|| Route {
                    entities: ids.clone(),
                    slots: slots.clone(),
                    orders: 0,
                });
                route.orders += 1;
            } else if !self.pool.is_empty() && self.covered(ids) {
                self.skipped += 1;
            } else {
                // 超过探查配额时丢弃整个计划，按原菜单展开，绝不截掉剩余组合。
                if self.probes >= 96 {
                    return None;
                }
                self.probes += 1;
                let answer = a;
                let (next, transition) =
                    search::store::fork(s, answer.clone(), &self.view, "fusion_probe").ok()?;
                self.visit(&next, ids, slots)?;
                if ids.len() == 1 && self.ready.len() < 16 {
                    self.ready.push(Probe {
                        answer,
                        child: next,
                        transition,
                    });
                }
            }
            ids.pop();
            slots.pop();
        }
        (adds > 0 && adds == d.core.select_cards.len()).then_some(())
    }
}

fn build(s: &State, target: u32, width: usize, actor: u8, extended: bool) -> Option<Plan> {
    let mut pool = Vec::new();
    if extended
        && let Some(Unit::SelectFusion(f)) = s.engine().core.units.get(1)
        && let Some(cards) = s.engine().group_opt(f.fusion_materials)
        && cards.len() <= 32
    {
        pool.extend(cards.iter().map(|id| id.0));
        pool.sort_unstable();
    }
    let mut explore = Explore {
        root: s,
        width,
        target,
        actor,
        probes: 0,
        paths: 0,
        skipped: 0,
        pool,
        distinct: BTreeMap::new(),
        view: search::Scene::read(s.engine()),
        ready: vec![],
    };
    explore.visit(s, &mut vec![], &mut vec![])?;
    if explore.distinct.len() as u64 == explore.paths && explore.skipped == 0 {
        return None;
    }
    let mut routes: Vec<_> = explore.distinct.into_values().collect();
    routes.sort_by(|a, b| a.slots.cmp(&b.slots));
    explore.ready.retain(|p|matches!(&p.answer,Answer::Toggle{card,..} if routes.iter().any(|r|r.entities[0]==card.id)));
    Some(Plan {
        target,
        prefix: vec![],
        routes,
        probes: explore.probes,
        skipped: explore.skipped,
        ready: explore.ready,
    })
}

/// 取消和至少一个素材都可选时已知存在分叉，把探查留给实际领取它的任务。
pub(in crate::search) fn defer(s: &State, r: &Rules) -> bool {
    r.material_order == Materials::Combinations
        && r.max_decisions.is_none()
        && r.max_width.is_none()
        && s.engine().core.unselect_cards.is_empty()
        && matches!(s.engine().core.units.front(),Some(Unit::SelectUnselectCard(q)) if q.cancelable)
        && menu(s).is_some()
        && s.answers().is_ok_and(|mut a| a.nth(1).is_some())
}

/// 一次准备一个完整菜单，线程只处理真实对局和不可变规则，不读写数据库。
pub(in crate::search) fn preview(s: &State, r: &Rules) -> crate::Result<Option<Plan>> {
    let Some((target, width, actor)) = menu(s) else {
        return Ok(None);
    };
    crate::state::guarded(|| Ok(build(s, target, width, actor, r.extended_equivalence)))
}
pub(in crate::search) fn prepare(
    s: &State,
    r: &Rules,
    db: &Connection,
    id: NodeId,
    ram: Option<&Memory>,
    pending: Option<search::pool::Preview>,
) -> search::Result<Option<Plan>> {
    if r.material_order != Materials::Combinations
        || !s.prompt().is_some_and(|p| p.kind == "SelectUnselectCard")
        || r.max_width.is_some()
        || r.novelty.is_some()
        || r.max_decisions.is_some()
        || r.optimize
    {
        return Ok(None);
    }
    let Some((target, width, actor)) = menu(s) else {
        return Ok(None);
    };
    let _span = profile::span("fusion_plan");
    let saved = Blob::Plan(id).read(db, ram)?;
    if let Some(body) = saved {
        return Ok(Some(serde_json::from_slice(&body)?));
    }
    let plan = if s.engine().core.unselect_cards.is_empty() {
        if let Some(v) = pending
            && v.matches(s)
        {
            v.receive()?
        } else {
            build(s, target, width, actor, r.extended_equivalence)
        }
    } else {
        let Some(Answer::Toggle {
            remove: false,
            card,
            ..
        }) = s.latest().map(|f| &f.answer)
        else {
            return Ok(None);
        };
        let body = if id == 0 {
            None
        } else {
            Blob::Plan(parent(db, ram, id)?.0).read(db, ram)?
        };
        let Some(body) = body else { return Ok(None) };
        let mut plan: Plan = serde_json::from_slice(&body)?;
        plan.prefix.push(card.id);
        let mut expected = plan.prefix.clone();
        expected.sort_unstable();
        if selected(s) != expected || plan.target != target {
            return Ok(None);
        }
        plan.routes
            .retain(|route| route.entities.starts_with(&plan.prefix));
        if plan.routes.is_empty()
            || plan.routes.iter().any(|route| {
                route.entities.len() != width
                    || !s
                        .engine()
                        .core
                        .select_cards
                        .iter()
                        .any(|t| Some(&t.0) == route.entities.get(plan.prefix.len()))
            })
        {
            return Ok(None);
        }
        plan.probes = 0;
        plan.skipped = 0;
        Some(plan)
    };
    if let Some(p) = &plan
        && !db.query_row("PRAGMA query_only", [], |row| row.get::<_, bool>(0))?
    {
        Blob::Plan(id).write(db, ram, serde_json::to_vec(p)?, 0, 0)?;
    }
    Ok(plan)
}
pub(in crate::search) fn verify_covered(state: &State, saved: &serde_json::Value) -> Option<bool> {
    let (target, width, actor) = menu(state)?;
    let mut all = Explore {
        root: state,
        width,
        target,
        actor,
        probes: 0,
        paths: 0,
        skipped: 0,
        pool: Vec::new(),
        distinct: BTreeMap::new(),
        view: search::Scene::read(state.engine()),
        ready: vec![],
    };
    all.visit(state, &mut vec![], &mut vec![])?;
    let mut sets = serde_json::from_value::<Vec<Route>>(saved["routes"].clone())
        .ok()?
        .into_iter()
        .map(|r| {
            let mut cards = r.entities;
            cards.sort_unstable();
            cards
        })
        .collect::<Vec<_>>();
    sets.sort_unstable();
    Some(all.distinct.keys().eq(sets.iter()))
}
