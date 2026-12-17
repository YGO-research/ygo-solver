//! 分层索引借鉴上游 Combo Solver 的区域、提示、处理进度三部分。
//! 这里只产生候选。实际复用还需要恢复代表节点并检查内核结构。
use super::{
    GraphOptions, GraphStats, NodeId, OrderPolicy, RandomPolicy, Reason,
    policy::{Sensitivity, Sortable},
};
use crate::State;
use sha2::{Digest, Sha256};
use ygo_core::{constants::*, duel::Duel, types::CardId, units::Unit};

/// 取进入此提示时尚未结算的主体。相同选格掩码并不表示同一张牌在移动。
fn subject(unit: &Unit) -> u32 {
    match unit {
        Unit::MoveToField(v) => v.target.0,
        Unit::SummonRule(v) => v.target.0,
        Unit::SpSummonRule(v) => v.target.0,
        Unit::MonsterSet(v) => v.target.0,
        Unit::SpellSet(v) => v.target.0,
        Unit::SpSummonStep(v) => v.target.0,
        Unit::FlipSummon(v) => v.target.0,
        Unit::SelectFusion(v) => v.pcard.map_or(u32::MAX, |c| c.0),
        Unit::ExecuteCost(v) => v.triggering_effect.0,
        Unit::ExecuteTarget(v) => v.triggering_effect.0,
        Unit::ExecuteOperation(v) => v.triggering_effect.0,
        _ => u32::MAX,
    }
}

pub(super) fn digest(
    s: &State,
    policy: &GraphOptions,
    profile: &Sensitivity,
    dialog: Option<NodeId>,
    strict: Option<u32>,
    material_index: bool,
) -> [u8; 32] {
    let d = s.engine();
    let mut h = Sha256::new();
    let mut buf = Vec::with_capacity(2048);
    let sort = profile.sortable(d, policy.order);
    for (seat, p) in d.player.iter().enumerate() {
        for v in [
            p.lp as u32,
            p.disabled_location,
            p.used_location,
            p.extra_p_count,
        ] {
            buf.extend(v.to_le_bytes());
        }
        for row in [&p.list_mzone, &p.list_szone] {
            for slot in row {
                buf.extend(slot.map_or(u32::MAX, |c| c.0).to_le_bytes());
                if let Some(c) = slot {
                    let c = d.card(*c);
                    buf.extend(c.current.position.to_le_bytes());
                    buf.extend(c.status.to_le_bytes());
                    buf.extend(c.fieldid.to_le_bytes());
                }
            }
        }
        for (pile, unordered) in [
            (&p.list_main, false),
            (&p.list_hand, sort.hand),
            (&p.list_extra, sort.extra[seat]),
            (&p.list_grave, sort.grave),
            (&p.list_remove, sort.removed),
        ] {
            buf.extend((pile.len() as u64).to_le_bytes());
            if unordered && !pile.is_sorted() {
                let mut ids = pile.clone();
                ids.sort_unstable();
                for id in ids {
                    buf.extend(id.0.to_le_bytes());
                }
            } else {
                for id in pile {
                    buf.extend(id.0.to_le_bytes());
                }
            }
        }
    }
    for v in [
        d.infos.field_id,
        d.infos.card_id,
        d.infos.event_id,
        d.infos.phase as u32,
        d.infos.turn_id as u32,
        d.infos.turn_player as u32,
        d.cards.len() as u32,
        d.effects.len() as u32,
    ] {
        buf.extend(v.to_le_bytes());
    }
    if policy.rng == RandomPolicy::Keep {
        for v in d.random_state() {
            buf.extend(v.to_le_bytes());
        }
    }
    for q in [&d.core.units, &d.core.subunits] {
        for u in q.iter() {
            buf.extend(u.name().as_bytes());
            buf.extend(u.step().to_le_bytes());
            buf.extend(subject(u).to_le_bytes());
            if let Unit::MoveToField(m) = u {
                let c = d.card(m.target);
                buf.extend(c.temp.sequence.to_le_bytes());
                buf.extend(c.to_field_param.to_le_bytes());
                buf.extend(m.zone.to_le_bytes());
            }
            if let ygo_core::units::Unit::RockPaperScissors(p) = u
                && p.step == 2
            {
                buf.push(p.hand0);
            }
        }
        buf.push(0);
    }
    if dialog.is_none() {
        // 卡片离场后上一个区域仍可能被脚本读取。次数信息也必须参加粗筛。
        for c in &d.cards {
            if c.previous.location != 0 || c.status != 0 || c.turn_counter != 0 {
                buf.extend(c.cardid.to_le_bytes());
                buf.extend([c.previous.location, c.previous.controler]);
                buf.extend(c.previous.sequence.to_le_bytes());
                buf.extend(c.status.to_le_bytes());
                buf.extend(c.turn_counter.to_le_bytes());
            }
        }
        for group in [
            &d.core.effect_count_code,
            &d.core.effect_count_code_chain,
            &d.core.effect_count_code_duel,
        ] {
            buf.extend((group.len() as u64).to_le_bytes());
            for (code, used) in group {
                buf.extend(code.to_le_bytes());
                buf.extend(used.to_le_bytes());
            }
        }
        for e in d
            .effects
            .iter()
            .flatten()
            .filter(|e| e.count_limit_max != 0 || e.deleted)
        {
            buf.extend(e.id.to_le_bytes());
            buf.extend([e.count_limit, e.deleted as u8]);
        }
        buf.extend([d.core.phase_action as u8, d.core.summon_cancelable]);
        buf.extend(d.core.reason_effect.map_or(u32::MAX, |e| e.0).to_le_bytes());
        buf.extend(d.core.summon_count[0].to_le_bytes());
        buf.extend(d.core.summon_count[1].to_le_bytes());
        buf.extend(d.core.pre_field[0].to_le_bytes());
        buf.extend(d.core.pre_field[1].to_le_bytes());
    }
    for item in &d.core.current_chain {
        buf.extend(item.chain_id.to_le_bytes());
        buf.push(item.triggering_player);
        buf.extend(
            item.triggering_effect
                .map_or(u32::MAX, |e| e.0)
                .to_le_bytes(),
        );
    }
    for id in d
        .core
        .select_cards
        .iter()
        .chain(&d.core.unselect_cards)
        .chain(&d.core.must_select_cards)
    {
        buf.extend(id.0.to_le_bytes());
    }
    buf.extend(dialog.unwrap_or(-1).to_le_bytes());
    if let Some(ygo_core::units::Unit::SelectFusion(f)) = d.core.units.get(1) {
        buf.extend(f.pcard.map_or(u32::MAX, |id| id.0).to_le_bytes());
        buf.extend(f.chkf.to_le_bytes());
    }
    h.update(buf);
    if let Some(tag) = strict {
        h.update(tag.to_le_bytes());
    }
    if let Some(q) = s.prompt() {
        h.update(q.kind.as_bytes());
        h.update([q.seat, q.in_effect as u8]);
        h.update(q.sum_target.unwrap_or_default().to_le_bytes());
        h.update(&q.request);
    }
    if material_index && let Some((menu, prefix)) = d.material_wait() {
        use ygo_core::scope::MaterialProgress;
        // 只在内核提供了循环位置时省略循环内的点击日志。局部量在命中候选后逐项比较。
        match &menu.progress {
            MaterialProgress::Xyz { .. } => h.update(b"xyz-menu"),
            MaterialProgress::Synchro { changed, tune, .. } => {
                h.update(b"synchro-menu");
                h.update([*changed as u8, *tune as u8]);
            }
            MaterialProgress::Fusion { repeated, .. } => {
                h.update(b"fusion-menu");
                h.update([*repeated as u8]);
            }
            MaterialProgress::Link { .. } => h.update(b"link-menu"),
        }
        h.update(menu.entry.monster.0.to_le_bytes());
        h.update(menu.entry.effect.0.to_le_bytes());
        if let MaterialProgress::Xyz {
            extra, materials, ..
        } = &menu.progress
        {
            h.update((*extra as u64).to_le_bytes());
            for id in materials.iter() {
                h.update(id.0.to_le_bytes());
            }
        }
        for a in prefix {
            h.update((a.len() as u64).to_le_bytes());
            h.update(a);
        }
    } else if dialog.is_none()
        && let Some(scope) = &d.scope
    {
        for a in &scope.log {
            h.update((a.len() as u64).to_le_bytes());
            h.update(a);
        }
    }
    h.finalize().into()
}

fn sorted_copy(d: &Duel, sort: Sortable) -> Option<Duel> {
    let mut n = d.clone();
    for seat in [0, 1] {
        let p = &d.player[seat as usize];
        for (loc, allowed, pile) in [
            (LOCATION_HAND, sort.hand, &p.list_hand),
            (LOCATION_EXTRA, sort.extra[seat as usize], &p.list_extra),
            (LOCATION_GRAVE, sort.grave, &p.list_grave),
            (LOCATION_REMOVED, sort.removed, &p.list_remove),
        ] {
            if !allowed || pile.is_sorted() {
                continue;
            }
            let mut ids: Vec<CardId> = pile.clone();
            ids.sort_unstable();
            let codes: Vec<_> = ids.iter().map(|&c| d.card(c).cardid).collect();
            if !n.ext_set_location_order_by_id(seat, loc, &codes) {
                return None;
            }
        }
    }
    Some(n)
}

/// 脚本可以在公共前缀内新建闭包。两次冷恢复会得到不同的地址，此时从同一
/// 真实前缀分别重演后缀，并再次用原比较器核对。绝不按脚本编号或名称合流。
pub(super) fn shared_suffixes(
    a: &State,
    b: &State,
    root: &State,
) -> Option<(Vec<crate::Frame>, Vec<crate::Frame>, usize)> {
    let (d, e) = (a.engine(), b.engine());
    // 真正的菜单、已选择实体及公开状态差异不能靠重新创建脚本对象消除。
    if d.core.select_effects != e.core.select_effects
        || d.core.select_options != e.core.select_options
        || d.return_cards != e.return_cards
        || d.return_card_codes != e.return_card_codes
        || d.infos != e.infos
        || d.field_effects != e.field_effects
    {
        return None;
    }
    if a.prompt() != b.prompt() || d.effects.len() != e.effects.len() {
        return None;
    }
    let mut slot = None;
    for (i, (x, y)) in d.effects.iter().zip(&e.effects).enumerate() {
        let (x, y) = match (x, y) {
            (None, None) => continue,
            (Some(x), Some(y)) => (x, y),
            _ => return None,
        };
        if std::sync::Arc::ptr_eq(x, y) {
            continue;
        }
        // 重新执行公共前缀仅能解决函数对象身份不同。其他效果槽的
        // 编号、计数和作用对象若不同，先排除，不能只检查首个不同槽。
        if x.id != y.id
            || x.code != y.code
            || x.status != y.status
            || x.active_handler != y.active_handler
            || x.active_location != y.active_location
            || x.active_sequence != y.active_sequence
            || x.owner != y.owner
            || x.handler != y.handler
            || x.deleted != y.deleted
            || x.count_limit != y.count_limit
            || x.reset_count != y.reset_count
            || x.value != y.value
            || x.label != y.label
            || x.type_ != y.type_
            || x.flag != y.flag
        {
            return None;
        }
        if slot.is_none()
            && (x.condition() != y.condition()
                || x.cost != y.cost
                || x.target != y.target
                || x.value_fn != y.value_fn
                || x.operation != y.operation)
        {
            slot = Some(i);
        }
    }
    let n = a.common_effect_prefix(b, root, slot?)?;
    let suffix = |s: &State| {
        let mut v = s
            .recent()
            .take(s.depth() - root.depth() - n)
            .cloned()
            .collect::<Vec<_>>();
        v.reverse();
        v
    };
    Some((suffix(a), suffix(b), n))
}
pub(super) fn same(a: &State, b: &State, g: &GraphStats, dialog: bool) -> Option<Reason> {
    if a.prompt() != b.prompt() {
        return None;
    }
    if a.prompt()?.kind == "SelectUnselectCard" {
        // 单一素材捷径还读取最近的选材前缀，内核相等也须保留可用动作差异。
        if !a.answers().ok()?.eq(b.answers().ok()?) {
            return None;
        }
    }
    let (d, e) = (a.engine(), b.engine());
    let rng = g.options.rng == RandomPolicy::Keep;
    if d.same_waiting_state(e, true) {
        return Some(Reason::Exact);
    }
    if g.material_index
        && let Some(left) = d.material_wait()
        && e.material_wait() == Some(left)
        && d.same_selection_body(e)
    {
        use ygo_core::scope::MaterialProgress;
        return Some(match &left.0.progress {
            MaterialProgress::Xyz { .. } => Reason::XyzReturn,
            MaterialProgress::Synchro { .. } => Reason::SynchroReturn,
            MaterialProgress::Link { .. } => Reason::LinkReturn,
            MaterialProgress::Fusion { .. } => Reason::FusionReturn,
        });
    }
    if !rng
        && (d.random_state() != e.random_state() || d.scope.is_some())
        && d.same_waiting_state(e, false)
    {
        return Some(Reason::Random);
    }
    if dialog
        && g.options.order != OrderPolicy::All
        && (d.same_selection_body(e) || super::navigation::equivalent(a, b))
    {
        return Some(Reason::Menu);
    }
    // 只调整临时副本。保留原对局的实例编号、顺序、全部应答和消息。
    let sort = g.sensitivity.sortable(d, g.options.order);
    if sort != Sortable::default()
        && sort == g.sensitivity.sortable(e, g.options.order)
        && d.player
            .iter()
            .zip(&e.player)
            .enumerate()
            .any(|(i, (x, y))| {
                (sort.hand && x.list_hand != y.list_hand)
                    || (sort.extra[i] && x.list_extra != y.list_extra)
                    || (sort.grave && x.list_grave != y.list_grave)
                    || (sort.removed && x.list_remove != y.list_remove)
            })
        && sorted_copy(d, sort)?.same_waiting_state(&sorted_copy(e, sort)?, rng)
    {
        return Some(Reason::Pile);
    }
    None
}
