//! 置换表的负向筛选。仅保存当前内存段代表状态实际观察到的少量不等证据。
//! 严格图可在建根时把额外必要条件加入持久摘要。所有命中仍需执行完整比较。
use super::NodeId;
use crate::State;
use std::hash::{Hash, Hasher};
use ygo_core::types::LuaFn;

pub(super) struct Callback {
    birth: u64,
    slot: usize,
    condition: LuaFn,
}

pub(in crate::search) struct Evidence {
    field: u32,
    selection: u32,
    strict: u32,
    callback: Option<Callback>,
}
impl Evidence {
    /// 只排除严格相等必然要求一致的值，不比较回放时可能重新分配的闭包地址。
    pub fn strict(s: &State) -> u32 {
        let d = s.engine();
        let mut h = rustc_hash::FxHasher::default();
        d.core.operated_set.as_slice().hash(&mut h);
        d.core.spsummonable_cards.hash(&mut h);
        d.core.reseted_effects.hash(&mut h);
        for card in &d.cards {
            if card.previous.location == 0
                && card.current.location as u32 == ygo_core::constants::LOCATION_DECK
            {
                continue;
            }
            h.write_u32(card.cardid);
            h.write_u32(card.fieldid_r);
            h.write_u32(card.to_field_param);
            for c in [&card.previous, &card.current] {
                h.write_u32(c.position);
                h.write_u32(c.sequence);
                h.write_u32(c.reason);
                h.write_u32(
                    u32::from(c.location)
                        | (u32::from(c.controler) << 8)
                        | (u32::from(c.reason_player) << 16),
                );
                c.reason_card.hash(&mut h);
                c.reason_effect.hash(&mut h);
            }
        }
        for e in d.effects.iter().flatten() {
            h.write_u32(e.id);
            h.write_u32(e.code);
            h.write_i32(e.value);
            e.handler.hash(&mut h);
            e.owner.hash(&mut h);
            h.write_u32(u32::from(e.active_location) | (u32::from(e.active_sequence) << 16));
        }
        h.finish() as u32
    }

    pub fn from_state(s: &State, root: &State, strict: u32, selection: u32) -> Self {
        let d = s.engine();
        let mut field = 0u32;
        for p in &d.player {
            for &id in p
                .list_mzone
                .iter()
                .chain(&p.list_szone)
                .flatten()
                .chain(&p.list_grave)
                .chain(&p.list_remove)
            {
                let c = d.card(id);
                field ^= c.fieldid_r.wrapping_mul(0x9e3779b1).rotate_left(id.0 & 31);
            }
        }
        // 从新增的效果槽中取首个有条件函数的槽。初始效果和对话中的闭包不作推断。
        let first = root.engine().effects.len();
        let last = d.effects.len().min(first.saturating_add(16));
        let callback = (first..last).find_map(|slot| {
            let f = d.effects[slot].as_ref()?.condition().as_ref()?;
            Some(Callback {
                slot,
                birth: s.effect_prefix(root, slot),
                condition: f.clone(),
            })
        });
        Self {
            field,
            strict,
            selection,
            callback,
        }
    }

    /// 只用于内存中的候选排除，不改变已落库的严格摘要。效果重入和素材菜单
    /// 合流都要求解放候选、连锁计数以及调用入口的对应集合相同。回调地址不入键。
    pub fn selection(s: &State) -> u32 {
        let d = s.engine();
        let mut h = rustc_hash::FxHasher::default();
        d.core.release_cards.as_slice().hash(&mut h);
        for (key, counter) in &d.core.chain_counter {
            h.write_u32(*key);
            counter.player_amount.hash(&mut h);
        }
        if let Some(scope) = &d.scope {
            let before = &scope.snapshot;
            before.core.release_cards.as_slice().hash(&mut h);
            before.return_cards.canceled.hash(&mut h);
            before.return_cards.list.hash(&mut h);
            before.return_card_codes.canceled.hash(&mut h);
            before.return_card_codes.list.hash(&mut h);
        }
        d.core.select_effects.hash(&mut h);
        d.core.select_options.hash(&mut h);
        d.return_cards.canceled.hash(&mut h);
        d.return_cards.list.hash(&mut h);
        d.return_card_codes.canceled.hash(&mut h);
        d.return_card_codes.list.hash(&mut h);
        h.finish() as u32
    }
}

#[derive(Copy, Clone)]
pub(super) struct Representative {
    pub node: NodeId,
    field: u32,
    selection: u32,
    strict: u32,
    callback: u32,
}
impl Representative {
    const NONE: u32 = u32::MAX;
    pub fn new(node: NodeId, e: Option<Evidence>, table: &mut Vec<Callback>) -> Self {
        let Some(e) = e else {
            return Self {
                node,
                field: 0,
                strict: 0,
                selection: 0,
                callback: Self::NONE,
            };
        };
        let callback = if let Some(f) = e.callback
            && table.len() < (Self::NONE - 1) as usize
        {
            table.push(f);
            table.len() as u32
        } else {
            0
        };
        Self {
            node,
            field: e.field,
            strict: e.strict,
            selection: e.selection,
            callback,
        }
    }
    pub fn matches_strict(&self, strict: u32, selection: u32) -> bool {
        self.callback != Self::NONE && self.strict == strict && self.selection == selection
    }
    pub fn reject(&self, e: Option<&Evidence>, table: &[Callback]) -> Option<usize> {
        let e = e?;
        if self.callback == Self::NONE {
            return None;
        }
        if e.field != self.field {
            return Some(0);
        }
        if e.selection != self.selection {
            return Some(2);
        }
        if e.strict != self.strict {
            return Some(3);
        }
        if self.callback > 0
            && let Some(f) = &e.callback
        {
            let prior = &table[self.callback as usize - 1];
            // 同一前缀冷恢复会得到不同的函数对象，必须交给共享前缀重放。
            // 两边已实测函数不等，且该槽在分叉之后才产生时，不能借共用入口合流。
            if f.slot == prior.slot && f.birth != prior.birth && f.condition != prior.condition {
                return Some(1);
            }
        }
        None
    }
}
