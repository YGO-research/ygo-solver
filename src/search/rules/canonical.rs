//! 可选的等价约定。仅在自由命令边界消去操作先后、非关键牌堆或列号。
//! 候选哈希命中后再比较完整规范字节，不以散列本身作合流证据。
use super::*;
use crate::{Answer, search::RandomPolicy};
use ygo_core::types::CardId;

fn token(d: &Duel, id: CardId, r: &Rules) -> u64 {
    let c = d.card(id);
    let identity = if r.dedup_by_code
        && (!r.local_choices
            || (!super::equivalence::distinct(d, id)
                && r.unordered & c.current.location as u32 != 0))
        && c.current.location as u32 & LOCATION_ONFIELD == 0
        && c.counters.is_empty()
        && c.xyz_materials.is_empty()
        && c.equiping_cards.is_empty()
        && c.relations.is_empty()
        && c.relate_effect.is_empty()
        && c.effect_target_owner.is_empty()
    {
        0
    } else {
        id.0 as u64 + 1
    };
    (identity << 32)
        | if r.local_choices {
            c.data.code
        } else {
            canon(d, c.data.code)
        } as u64
}

fn card_key(d: &Duel, id: CardId, r: &Rules) -> Vec<u64> {
    let c = d.card(id);
    let mut k = Vec::with_capacity(24);
    k.extend([
        token(d, id, r),
        c.owner as u64,
        c.current.controler as u64,
        c.current.location as u64,
        c.current.position as u64,
        c.status as u64,
        c.turn_counter as u64,
        c.attack_announce_count as u64,
        c.announce_count as u64,
        c.attacked_count as u64,
        c.turnid as u64,
        c.current.reason as u64,
        c.previous.location as u64,
        c.previous.controler as u64,
        c.previous.position as u64,
        c.counters.len() as u64,
    ]);
    if !r.commute {
        k.extend([c.fieldid as u64, c.fieldid_r as u64]);
    }
    if r.unordered & c.previous.location as u32 == 0
        && !(r.sort_field
            && c.previous.location as u32 & LOCATION_ONFIELD != 0
            && c.previous.sequence < 5)
    {
        k.push(c.previous.sequence as u64);
    }
    for (ty, pair) in &c.counters {
        k.extend([*ty as u64, pair[0] as u64, pair[1] as u64]);
    }
    k.push(c.xyz_materials.len() as u64);
    k.extend(c.xyz_materials.iter().map(|&m| token(d, m, r)));
    for set in [&c.equiping_cards, &c.material_cards, &c.effect_target_owner] {
        k.push(set.len() as u64);
        k.extend(set.iter().map(|m| token(d, m, r)));
    }
    k
}

pub(in crate::search) fn bytes(s: &State, r: &Rules, rng: RandomPolicy) -> Option<Vec<u8>> {
    if !(r.commute || r.sort_field || r.unordered != 0 || r.dedup_by_code) {
        return None;
    }
    let p = s.prompt()?;
    let d = s.engine();
    if !matches!(p.kind.as_str(), "SelectIdleCmd" | "SelectBattleCmd")
        || d.scope.is_some()
        || !d.core.current_chain.is_empty()
    {
        return None;
    }
    let mut data = Vec::with_capacity(4096);
    // 完整可逆的前缀编码，适合牌面数据中大量的小整数、零状态和稀疏标志。
    let mut put = |n: u64| {
        if n < 253 {
            data.push(n as u8)
        } else if n <= u16::MAX as u64 {
            data.push(253);
            data.extend((n as u16).to_le_bytes());
        } else if n <= u32::MAX as u64 {
            data.push(254);
            data.extend((n as u32).to_le_bytes());
        } else {
            data.push(255);
            data.extend(n.to_le_bytes());
        }
    };
    put(d.infos.turn_id as u64);
    put(d.infos.phase as u64);
    put(d.infos.turn_player as u64);
    put(p.seat as u64);
    put(d.core.phase_action as u64);
    if rng == RandomPolicy::Keep {
        for n in d.random_state() {
            put(n);
        }
    }
    for (i, player) in d.player.iter().enumerate() {
        put(player.lp as u64);
        put(player.disabled_location as u64);
        put(d.core.summon_count[i] as u64);
        put(player.extra_p_count as u64);
        for row in [&player.list_mzone, &player.list_szone] {
            let mut keys: Vec<_> = row
                .iter()
                .map(|c| c.map_or_else(Vec::new, |id| card_key(d, id, r)))
                .collect();
            if r.sort_field && keys.len() >= 5 {
                keys[..5].sort_unstable();
            }
            put(keys.len() as u64);
            for k in keys {
                put(k.len() as u64);
                for x in k {
                    put(x)
                }
            }
        }
        // 主牌组始终保序。即使选择按卡号折叠也保留牌顶和牌底的实际实例。
        put(player.list_main.len() as u64);
        for &id in &player.list_main {
            put(id.0 as u64);
            put(d.card(id).data.code as u64);
        }
        for (zone, pile) in [
            (LOCATION_HAND, &player.list_hand),
            (LOCATION_GRAVE, &player.list_grave),
            (LOCATION_REMOVED, &player.list_remove),
            (LOCATION_EXTRA, &player.list_extra),
        ] {
            let mut keys: Vec<_> = pile.iter().map(|&c| card_key(d, c, r)).collect();
            if r.unordered & zone != 0 {
                keys.sort_unstable()
            }
            put(keys.len() as u64);
            for k in keys {
                put(k.len() as u64);
                for x in k {
                    put(x)
                }
            }
        }
    }
    for counts in [
        &d.core.effect_count_code,
        &d.core.effect_count_code_chain,
        &d.core.effect_count_code_duel,
    ] {
        put(counts.len() as u64);
        for (id, n) in counts {
            put(*id);
            put(*n as u64);
        }
    }
    let mut effect_keys = Vec::with_capacity(d.effects.len());
    for e in d.effects.iter().flatten().filter(|e| !e.deleted) {
        let owner = e.owner.map_or(u64::MAX, |id| token(d, id, r));
        effect_keys.push((
            owner,
            e.code,
            e.type_,
            e.description,
            e.count_limit,
            e.count_limit_max,
            e.value,
            e.category,
        ));
    }
    effect_keys.sort_unstable();
    let mut actions = Vec::new();
    for a in s.answers().ok()? {
        let Answer::Command {
            command,
            index,
            source,
            battle,
        } = a
        else {
            return None;
        };
        let desc = if command == crate::Command::Activate {
            d.effect(
                d.core
                    .select_chains
                    .get(index as usize)?
                    .triggering_effect?,
            )
            .description
        } else {
            0
        };
        actions.push((
            command as u8,
            battle,
            source.map(|c| token(d, CardId(c.id), r)),
            desc,
        ));
    }
    actions.sort_unstable();
    let units: Vec<_> = d.core.units.iter().map(|u| (u.name(), u.step())).collect();
    put(effect_keys.len() as u64);
    for (owner, code, ty, desc, count, max, value, category) in effect_keys {
        put(owner);
        put(code as u64);
        put(ty as u64);
        put(desc);
        put(count as u64);
        put(max as u64);
        put(value as u32 as u64);
        put(category);
    }
    put(actions.len() as u64);
    for (op, battle, source, desc) in actions {
        put(op as u64);
        put(u64::from(battle));
        put(source.unwrap_or(u64::MAX));
        put(desc);
    }
    data.extend(serde_json::to_vec(&(p.kind.as_str(), units)).ok()?);
    Some(data)
}
