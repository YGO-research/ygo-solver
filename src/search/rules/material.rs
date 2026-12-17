//! 选材时保留实体。显式要求限宽时，从不同张数两端交替取组合。
use super::*;
use crate::{
    Answer, Entity,
    cursor::{Picks, SumPicks, sum_ok},
};
use std::collections::VecDeque;
use ygo_cards::constants::{
    HINTMSG_DISCARD, HINTMSG_FMATERIAL, HINTMSG_LMATERIAL, HINTMSG_RELEASE, HINTMSG_REMOVE,
    HINTMSG_SMATERIAL, HINTMSG_TOGRAVE, HINTMSG_XMATERIAL,
};
use ygo_core::units::Unit;

fn choose(n: usize, k: usize) -> Option<usize> {
    if n < k {
        return Some(0);
    }
    let mut v = 1u128;
    for j in 1..=k.min(n - k) {
        v = v.checked_mul((n + 1 - j) as u128)? / j as u128;
        if v > usize::MAX as u128 {
            return None;
        }
    }
    Some(v as usize)
}

/// 对应交互动作表的原始下标。超过本机可表示的序号时保留响应字节。
fn rank(n: usize, min: usize, cancel: bool, pick: &[usize]) -> Option<usize> {
    let mut index = usize::from(cancel);
    for k in min..pick.len() {
        index = index.checked_add(choose(n, k)?)?;
    }
    let mut first = 0;
    for (i, &v) in pick.iter().enumerate() {
        for j in first..v {
            index = index.checked_add(choose(n - j - 1, pick.len() - i - 1)?)?;
        }
        first = v + 1;
    }
    Some(index)
}

type Options = VecDeque<(Option<usize>, Answer)>;
fn push(out: &mut Options, d: &Duel, mut pick: Vec<usize>, index: Option<usize>) {
    pick.sort_unstable();
    let indices: Vec<u32> = pick.iter().map(|&i| i as u32).collect();
    if out
        .iter()
        .any(|(_, a)| matches!(a,Answer::Cards{indices:v,..} if *v==indices))
    {
        return;
    }
    let cards = pick
        .iter()
        .map(|&i| Entity::read(d, d.core.select_cards[i]))
        .collect();
    out.push_back((index, Answer::Cards { indices, cards }));
}

pub(super) fn preferred(d: &Duel, r: &Rules) -> Options {
    let mut out = Options::new();
    if r.assign.is_empty() && r.max_subsets.is_none() {
        return out;
    }
    let ids = &d.core.select_cards;
    let n = ids.len();
    let budget = r.max_subsets.unwrap_or(8).min(128);
    let useful = |i: usize| r.assign.contains(&canon(d, d.card(ids[i]).data.code));
    match d.core.units.front() {
        Some(Unit::SelectCard(q)) => {
            let min = q.min as usize;
            let max = (q.max as usize).min(n);
            let cancel = q.cancelable || min == 0;
            if cancel {
                out.push_back((Some(0), Answer::CancelOrFinish));
            }
            let mut lo = min;
            let mut hi = max;
            let mut groups = VecDeque::new();
            while lo <= hi && out.len() < budget + usize::from(cancel) {
                for k in [lo, hi] {
                    if !r.assign.is_empty() {
                        for prefer in [true, false] {
                            let mut indices: Vec<_> = (0..n).collect();
                            indices.sort_by_key(|&i| useful(i) != prefer);
                            indices.truncate(k);
                            indices.sort_unstable();
                            let slot = rank(n, min, cancel, &indices);
                            push(&mut out, d, indices, slot);
                        }
                    }
                    if r.max_subsets.is_some() {
                        let mut group = Picks::new(n, k, k, false);
                        if let Some(indices) = group.next() {
                            let slot = rank(n, min, cancel, &indices);
                            push(&mut out, d, indices, slot);
                            groups.push_back(group);
                        }
                    }
                    if lo == hi {
                        break;
                    }
                }
                if hi == 0 || r.max_subsets.is_none() {
                    break;
                }
                lo += 1;
                hi -= 1;
            }
            // 大小两端轮转。到预取边界后继续使用可持久化的完整游标补足，
            // 因此优先项被其他条件过滤时仍能拿到后面的合法选项。
            while out.len() < budget + usize::from(cancel) {
                let Some(mut group) = groups.pop_front() else {
                    break;
                };
                if let Some(indices) = group.next() {
                    let slot = rank(n, min, cancel, &indices);
                    push(&mut out, d, indices, slot);
                    groups.push_back(group);
                }
            }
        }
        Some(Unit::SelectSum(q)) if q.min >= 0 && q.max >= 0 => {
            let at_least = q.max == 0;
            let fixed: Vec<_> = d
                .core
                .must_select_cards
                .iter()
                .map(|&id| d.card(id).sum_param as i32)
                .collect();
            let min = if at_least { 0 } else { q.min as usize };
            let max = if at_least { n } else { (q.max as usize).min(n) };
            let mut fuel = 2048usize;
            for prefer in [true, false] {
                let mut order: Vec<_> = (0..n).collect();
                order.sort_by_key(|&i| useful(i) != prefer);
                let values: Vec<_> = order
                    .iter()
                    .map(|&i| d.card(ids[i]).sum_param as i32)
                    .collect();
                for k in [min, max] {
                    let mut picks = SumPicks::new(&fixed, values.clone(), q.acc, k, k, at_least);
                    while let Some(v) = picks.limited(&mut fuel) {
                        let real: Vec<_> = v.iter().map(|&i| order[i]).collect();
                        let mut chosen: Vec<_> = real.iter().map(|&i| ids[i]).collect();
                        chosen.sort_unstable();
                        let mut terms = fixed.clone();
                        terms.extend(chosen.iter().map(|&i| d.card(i).sum_param as i32));
                        if sum_ok(&terms, q.acc, at_least) {
                            push(&mut out, d, real, None);
                            break;
                        }
                    }
                }
            }
        }
        _ => (),
    }
    out
}

pub(in crate::search) fn material_hint(s: &State) -> Option<u32> {
    let p = s.prompt()?;
    if p.kind != "SelectUnselectCard" || !p.in_effect {
        return None;
    }
    let hint = selection_hint(p, &s.latest()?.events)?;
    match hint {
        HINTMSG_FMATERIAL | HINTMSG_LMATERIAL | HINTMSG_SMATERIAL | HINTMSG_XMATERIAL => Some(hint),
        HINTMSG_REMOVE | HINTMSG_RELEASE | HINTMSG_TOGRAVE | HINTMSG_DISCARD
            if matches!(s.engine().core.units.get(1), Some(Unit::SpSummonRule(_))) =>
        {
            Some(hint)
        }
        _ => None,
    }
}

pub(in crate::search) fn selection_hint(p: &crate::Prompt, data: &[u8]) -> Option<u32> {
    let i = data.len().checked_sub(19 + p.request.len())?;
    if data[i..i + 4] != 11u32.to_le_bytes()
        || data[i + 4..i + 7] != [MSG_HINT as u8, HINT_SELECTMSG as u8, p.seat]
    {
        return None;
    }
    u32::try_from(u64::from_le_bytes(data[i + 7..i + 15].try_into().ok()?)).ok()
}
pub(super) fn filter(s: &State, a: &Answer, r: &Rules) -> Option<&'static str> {
    if matches!(r.material_order, Materials::Menu | Materials::Combinations) {
        return None;
    }
    let Answer::Toggle { remove, card, .. } = a else {
        return None;
    };
    material_hint(s)?;
    let d = s.engine();
    let Some(Unit::SelectUnselectCard(q)) = d.core.units.front() else {
        return None;
    };
    if !matches!(
        d.core.units.get(1),
        Some(Unit::SelectFusion(_) | Unit::SpSummonRule(_))
    ) {
        return None;
    }
    if *remove && (q.finishable || q.cancelable || !d.core.select_cards.is_empty()) {
        if r.material_order == Materials::Ordered {
            return Some("material_undo");
        }
        // 上一步按下的同一实体可原样回退。其余退选留给集合表复核。
        if matches!(&s.latest()?.answer,Answer::Toggle{remove:false,card:prior,..} if prior.id==card.id)
        {
            return Some("material_back");
        }
    }
    if !*remove
        && r.material_order == Materials::Ordered
        && let Some(last) = d.core.unselect_cards.iter().map(|id| id.0).max()
        && card.id < last
        && d.core.select_cards.iter().any(|id| id.0 > last)
    {
        return Some("material_order");
    }
    None
}

/// 在实际执行前记下选材集合，落地时还要比较同一菜单入口和后继提示。
pub(in crate::search) fn intent(s: &State, a: &Answer) -> Option<Vec<u32>> {
    let hint = material_hint(s)?;
    let d = s.engine();
    let target = match d.core.units.get(1)? {
        Unit::SelectFusion(f) => f.pcard?.0,
        Unit::SpSummonRule(q) => q.target.0,
        _ => return None,
    };
    let mut ids: Vec<u32> = d.core.unselect_cards.iter().map(|c| c.0).collect();
    let done = match a {
        Answer::Toggle { card, remove, .. } => {
            if *remove {
                ids.retain(|&i| i != card.id);
            } else {
                ids.push(card.id)
            }
            0
        }
        Answer::CancelOrFinish if !ids.is_empty() => 1,
        _ => return None,
    };
    ids.sort_unstable();
    let mut result = vec![target, hint, done];
    result.extend(ids);
    Some(result)
}
