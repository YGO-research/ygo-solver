//! 局部会话只沿真实父链传播。跨过另一项效果、动作或随机调用就从新入口开始。
use super::{NodeId, OrderPolicy, Result};
use crate::search::Scene;
use crate::search::memory::{
    Memory,
    secondary::{Key, parent as lookup_parent},
};
use crate::{Answer, Prompt, State};
use rusqlite::Connection;
use std::sync::Arc as Rc;
use ygo_cards::constants::{
    HINTMSG_FMATERIAL, HINTMSG_LMATERIAL, HINTMSG_SMATERIAL, HINTMSG_SPSUMMON, HINTMSG_TOGRAVE,
    HINTMSG_XMATERIAL,
};
use ygo_core::{constants::*, duel::Duel, units::Unit};

pub(super) enum Arrival {
    Other,
    Menu(NodeId),
    RetryTribute(NodeId),
    Rematch(NodeId),
}
pub(super) struct Before {
    scope: Rc<Duel>,
    rng: [u64; 4],
    tie: Option<u8>,
    seat: u8,
    source: Source,
    infos: ygo_core::duel::FieldInfo,
}

enum Source {
    Hand,
    Material,
    Group(u32),
    Choose(u32),
    Back,
    RemoveTribute,
}

pub(super) fn suffix(
    db: &Connection,
    entry: i64,
    mut node: i64,
    ram: Option<&Memory>,
) -> Result<Option<Vec<crate::Frame>>> {
    let mut path = vec![];
    let mut q = db.prepare_cached("SELECT parent,slot,frame FROM nodes WHERE id=?1")?;
    while node != entry {
        if node < entry || path.len() >= 32 {
            return Ok(None);
        }
        if let Some(m) = ram
            && let Some((p, _, frame)) = m.hop(node)?
        {
            path.push((*frame).clone());
            node = p;
            continue;
        }
        let (parent, slot, raw) = q.query_row([node], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        path.push(super::store::read_frame(db, node, parent, slot, raw)?);
        node = parent;
    }
    path.reverse();
    Ok(Some(path))
}
pub(super) fn replay(base: &State, path: &[crate::Frame]) -> Option<State> {
    let mut state = base.snapshot();
    for f in path {
        if state.prompt() != Some(&f.prompt) || f.answer.encode() != f.response {
            return None;
        }
        state.commit(f.answer.clone()).ok()?;
        if state.latest() != Some(f) {
            return None;
        }
    }
    Some(state)
}

fn selection_hint(data: &[u8], prompt: &Prompt) -> Option<u32> {
    if data.len() < 20
        || data[..4] != 11u32.to_le_bytes()
        || data[4..7] != [MSG_HINT as u8, HINT_SELECTMSG as u8, prompt.seat]
        || data[15..19] != (prompt.request.len() as u32).to_le_bytes()
        || data[19..] != prompt.request[..]
    {
        return None;
    }
    u32::try_from(u64::from_le_bytes(data[7..15].try_into().ok()?)).ok()
}

// 55521751 的 sumtg 在退选己方怪兽后回到两组均未改动的循环头。
// 真正选中对方卡时才将两张卡写入效果，不能折叠该出口或取消召唤。
fn tribute_target(d: &Duel) -> bool {
    // 执行中的 ExecuteTarget 已出队，效果入口保存在重放快照中。
    let Some(Unit::ExecuteTarget(t)) = d.scope.as_ref().and_then(|s| s.snapshot.core.units.front())
    else {
        return false;
    };
    let e = d.effect(t.triggering_effect);
    matches!(e.code, EFFECT_SUMMON_PROC | EFFECT_SET_PROC)
        && e.owner.is_some_and(|id| d.card(id).data.code == 55521751)
        && match d.core.units.get(1) {
            Some(Unit::SummonRule(q)) => q.summon_procedure_effect == Some(t.triggering_effect),
            Some(Unit::MonsterSet(q)) => q.summon_procedure_effect == Some(t.triggering_effect),
            _ => false,
        }
}

pub(super) fn same_tribute_prompt(a: &State, b: &State) -> bool {
    let (x, y) = (a.engine(), b.engine());
    let (Some(s), Some(t)) = (x.scope.as_deref(), y.scope.as_deref()) else {
        return false;
    };
    a.prompt() == b.prompt()
        && tribute_target(x)
        && tribute_target(y)
        && s.log.len() == t.log.len() + 2
        && s.log.starts_with(&t.log)
        && x.core.units == y.core.units
        && x.core.select_cards == y.core.select_cards
        && x.core.current_chain == y.core.current_chain
        && x.random_state() == y.random_state()
        && x.infos == y.infos
        && x.player == y.player
        && x.field_effects == y.field_effects
        && Scene::read(x) == Scene::read(y)
}

pub(super) fn is_dialog(s: &State) -> bool {
    let d = s.engine();
    s.prompt().is_some_and(|p| {
        p.in_effect
            && (p.kind == "SelectUnselectCard"
                || (p.kind == "SelectCard"
                    && !d.core.select_cards.is_empty()
                    && d.core.select_cards.iter().all(|&id| {
                        d.card(id).current.location as u32 == LOCATION_EXTRA
                            && d.card(id).data.type_ & TYPE_FUSION != 0
                    })))
    })
}

impl Before {
    pub fn capture(
        s: &State,
        a: &Answer,
        order: OrderPolicy,
        tribute_restart: bool,
        fold_groups: bool,
    ) -> Option<Self> {
        let d = s.engine();
        let p = s.prompt()?;
        let sc = d.scope.as_deref()?;
        if sc.running || !sc.ops.is_empty() || d.fine_steps {
            return None;
        }
        let (tie, source) = match (a, d.core.units.front()?) {
            (Answer::Hand(v), Unit::RockPaperScissors(q))
                if p.seat == 1
                    && q.step == 2
                    && q.repeat
                    && q.hand0 == *v
                    && s.latest().is_some_and(|f| {
                        f.prompt.seat == 0
                            && f.prompt.kind == "RockPaperScissors"
                            && f.answer == Answer::Hand(*v)
                    }) =>
            {
                (Some(*v), Source::Hand)
            }
            (Answer::Toggle { remove: true, card, .. }, Unit::SelectUnselectCard(q))
                if tribute_restart && order != OrderPolicy::All
                    && !q.cancelable && !q.finishable && q.min == 2 && q.max == 2
                    && card.controller == p.seat && card.location as u32 == LOCATION_MZONE
                    && d.core.unselect_cards.len() == 1 && tribute_target(d)
                    && s.latest().is_some_and(|f| {
                        f.prompt.in_effect && f.prompt.kind == "SelectCard" && f.prompt.seat == p.seat
                            && matches!(&f.answer, Answer::Cards { cards, .. } if cards.as_slice() == std::slice::from_ref(card))
                            && selection_hint(&f.events, p) == Some(HINTMSG_TOGRAVE)
                    }) => (None, Source::RemoveTribute),
            (Answer::Toggle { .. }, Unit::SelectUnselectCard(_))
                if order != OrderPolicy::All && is_dialog(s) =>
            {
                let same_group=fold_groups.then(||super::material::material_hint(s)).flatten();
                (None, same_group.map_or(Source::Material,Source::Group))
            }
            (Answer::CancelOrFinish, Unit::SelectUnselectCard(q))
                if order != OrderPolicy::All
                    && q.cancelable
                    && !q.finishable
                    && d.core.unselect_cards.is_empty()
                    && matches!(d.core.units.get(1), Some(Unit::SelectFusion(_))) =>
            {
                (None, Source::Back)
            }
            (Answer::Cards { cards, .. }, Unit::SelectCard(q))
                if order != OrderPolicy::All
                    && q.min == 1
                    && q.max == 1
                    && !q.cancelable
                    && cards.len() == 1
                    && cards[0].location as u32 == LOCATION_EXTRA =>
            {
                (None, Source::Choose(cards[0].id))
            }
            _ => return None,
        };
        Some(Self {
            scope: sc.snapshot.clone(),
            rng: d.random_state(),
            seat: p.seat,
            tie,
            source,
            infos: d.infos.clone(),
        })
    }

    pub fn arrive(
        self,
        db: &Connection,
        parent: NodeId,
        id: NodeId,
        s: &State,
        ram: Option<&super::Memory>,
    ) -> Result<Arrival> {
        let d = s.engine();
        let Some(sc) = d.scope.as_deref() else {
            return Ok(Arrival::Other);
        };
        if sc.running
            || !Rc::ptr_eq(&self.scope, &sc.snapshot)
            || !sc.ops.is_empty()
            || self.rng != d.random_state()
            || self.infos != d.infos
        {
            return Ok(Arrival::Other);
        }
        let p = s.prompt().expect("到达待答点");
        let data = &s.latest().expect("非根响应").events;
        if let Some(v) = self.tie {
            // 只接受同一轮 0→1→平局→0。下一轮第一个回答会覆盖 hand0。
            if parent != 0
                && p.seat == 0
                && p.kind == "RockPaperScissors"
                && matches!(d.core.units.front(),Some(Unit::RockPaperScissors(q)) if q.step==1 && q.repeat)
                && data.as_slice()
                    == [
                        2,
                        0,
                        0,
                        0,
                        MSG_HAND_RES as u8,
                        v | (v << 2),
                        2,
                        0,
                        0,
                        0,
                        MSG_ROCK_PAPER_SCISSORS as u8,
                        0,
                    ]
            {
                let first: i64 = lookup_parent(db, ram, parent)?.0;
                return Ok(Arrival::Rematch(first));
            }
            return Ok(Arrival::Other);
        }
        if self.seat != p.seat {
            return Ok(Arrival::Other);
        }
        let Some(hint) = selection_hint(data, p) else {
            return Ok(Arrival::Other);
        };
        if matches!(self.source, Source::RemoveTribute)
            && parent != 0
            && hint == HINTMSG_TOGRAVE
            && tribute_target(d)
            && matches!(d.core.units.front(), Some(Unit::SelectCard(q)) if q.min == 1 && q.max == 1 && q.cancelable)
        {
            let entry = lookup_parent(db, ram, parent)?.0;
            return Ok(Arrival::RetryTribute(entry));
        }
        if !is_dialog(s) {
            return Ok(Arrival::Other);
        }
        match (&self.source, hint, d.core.units.front()) {
            (Source::Group(previous), present, Some(Unit::SelectUnselectCard(_)))
                if *previous == present && super::material::material_hint(s) == Some(present) => {}
            (
                Source::Material | Source::Group(_),
                HINTMSG_FMATERIAL | HINTMSG_LMATERIAL | HINTMSG_SMATERIAL | HINTMSG_XMATERIAL,
                Some(Unit::SelectUnselectCard(_)),
            ) => {}
            (Source::Choose(id), HINTMSG_FMATERIAL, Some(Unit::SelectUnselectCard(_))) if matches!(d.core.units.get(1),Some(Unit::SelectFusion(f)) if f.pcard.is_some_and(|c|c.0==*id)) =>
                {}
            (Source::Back, HINTMSG_SPSUMMON, Some(Unit::SelectCard(q)))
                if q.min == 1
                    && q.max == 1
                    && !q.cancelable
                    && !d.core.select_cards.is_empty()
                    && d.core.select_cards.iter().all(|&id| {
                        d.card(id).current.location as u32 == LOCATION_EXTRA
                            && d.card(id).data.type_ & TYPE_FUSION != 0
                    }) => {}
            _ => return Ok(Arrival::Other),
        }
        let entry = Key::Dialog(parent).get(db, ram)?.unwrap_or(parent);
        Key::Dialog(id).set(db, ram, entry)?;
        Ok(Arrival::Menu(entry))
    }
}

/// 只在同一对话入口内调用。固定融合与连接程序使用按实体编号排序的集合。
/// 退出素材窗口时的临时组句柄、已经消费的点击日志不用于区分菜单。
pub(super) fn equivalent(a: &State, b: &State) -> bool {
    let (x, y) = (a.engine(), b.engine());
    if x.infos != y.infos
        || x.random_state() != y.random_state()
        || x.player != y.player
        || x.core.current_chain != y.core.current_chain
        || x.core.select_cards != y.core.select_cards
        || x.core.unselect_cards != y.core.unselect_cards
        || x.core.must_select_cards != y.core.must_select_cards
        || x.core.reason_effect != y.core.reason_effect
        || x.core.reason_player != y.core.reason_player
        || x.cards.len() != y.cards.len()
        || x.effects.len() != y.effects.len()
        || x.field_effects != y.field_effects
        || Scene::read(x) != Scene::read(y)
    {
        return false;
    }
    match (x.core.units.get(1), y.core.units.get(1)) {
        (Some(Unit::SelectFusion(f)), Some(Unit::SelectFusion(g))) => {
            f.pcard == g.pcard
                && f.step == g.step
                && f.chkf == g.chkf
                && f.playerid == g.playerid
                && x.group_opt(f.fusion_materials) == y.group_opt(g.fusion_materials)
                && x.group_opt(f.forced_materials) == y.group_opt(g.forced_materials)
        }
        (Some(Unit::SpSummonRule(f)), Some(Unit::SpSummonRule(g))) if f == g => {
            x.card(f.target).data.type_ & TYPE_LINK != 0
        }
        (Some(Unit::SolveChain(f)), Some(Unit::SolveChain(g))) if f == g => {
            a.prompt().is_some_and(|q| q.kind == "SelectCard")
                && !x.core.select_cards.is_empty()
                && x.core.select_cards.iter().all(|&id| {
                    x.card(id).current.location as u32 == LOCATION_EXTRA
                        && x.card(id).data.type_ & TYPE_FUSION != 0
                })
        }
        _ => false,
    }
}
