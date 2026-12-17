//! 仅在本次提示内比较。保存被省略的原始回答及其代表，供在线接管时重新执行。
use super::{Positions, Rules, filter};
use crate::{
    Answer, Entity, State,
    search::{OrderPolicy, ZonePolicy, graph::policy},
};
use serde::{Deserialize, Serialize};
use ygo_core::{constants::*, duel::Duel, types::CardId, units::Unit};

#[derive(Serialize, Deserialize)]
pub(in crate::search) struct Alias {
    pub index: Option<usize>,
    pub answer: Answer,
    pub reason: String,
    pub representative: Option<usize>,
    pub target: Option<i64>,
}
#[derive(Serialize, Deserialize)]
struct Representative {
    key: Vec<u64>,
    raw: Option<usize>,
}
fn is_false(v: &bool) -> bool {
    !*v
}
#[derive(Default, Serialize, Deserialize)]
pub(in crate::search) struct Groups {
    classes: Vec<Representative>,
    pub aliases: Vec<Alias>,
    places: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    extra_row: Option<(u8, u8, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo: Option<(u32, i64)>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub toggle_copies: bool,
    position: Option<usize>,
    omitted_positions: Option<u32>,
    ordered: u32,
    pub paired: Vec<super::independent::Reuse>,
}

pub(in crate::search) fn position_risk(d: &Duel, r: &Rules, code: u32) -> bool {
    let Some(Unit::SelectPosition(q)) = d.core.units.front() else {
        return true;
    };
    let guarded = r.sensitivity.as_deref();
    if guarded.is_some() {
        // 只约简入场时的表示选择。脚本直接询问攻守时，答案本身可以决定后续效果。
        let Some(Unit::MoveToField(m)) = d.core.units.get(1) else {
            return true;
        };
        let target = d.card(m.target);
        if target.data.code != code
            || (target.to_field_param >> 16) as u8 != q.playerid
            || m.ret != 0
            || target.data.type_ & TYPE_MONSTER == 0
        {
            return true;
        }
    } else if q.playerid != r.player {
        return true;
    }
    if guarded.is_some_and(|p| !p.known_cards(d))
        || r.protect_positions.contains(&code)
        || d.read_card(code).type_ & TYPE_LINK != 0
    {
        return true;
    }
    // 活动效果、当前要进场的实体及仍能参与本回合的读表示脚本均保留。
    (!r.protect_positions.is_empty()
        && d.cards.iter().any(|c| {
            r.protect_positions.contains(&c.data.code)
                && (c.current.location != 0 || c.previous.location as u32 & LOCATION_ONFIELD != 0)
        }))
        || d.effects.iter().flatten().any(|e| {
            !e.deleted
                && (matches!(
                    e.code,
                    EFFECT_DEFENSE_ATTACK | EFFECT_CANNOT_CHANGE_POSITION
                ) || (guarded.is_some()
                    && matches!(e.code, EFFECT_SET_POSITION | EFFECT_MUST_ATTACK)))
        })
}

pub(super) fn distinct(d: &Duel, id: CardId) -> bool {
    let c = d.card(id);
    c.current.location as u32 & (LOCATION_ONFIELD | LOCATION_OVERLAY | LOCATION_DECK) != 0
        || c.current.reason_card.is_some()
        || c.current.reason_effect.is_some()
        || c.previous.location as u32 & LOCATION_ONFIELD != 0
        || c.current.pzone
        || c.unique_code != 0
        || c.turn_counter != 0
        || c.turnid != 0
        || !c.counters.is_empty()
        || !c.xyz_materials.is_empty()
        || !c.material_cards.is_empty()
        || !c.equiping_cards.is_empty()
        || !c.effect_target_owner.is_empty()
        || !c.relations.is_empty()
        || !c.relate_effect.is_empty()
        || !c.assume.is_empty()
        || !c.immune_effect.is_empty()
        || c.spsummon_counter != [0, 0]
        || c.indexer.iter().any(|&(i, _)| {
            let e = d.effect(i);
            e.deleted
                || e.count_limit != e.count_limit_max
                || e.owner.is_some_and(|owner| owner != id)
        })
}
fn key(d: &Duel, c: &Entity, ordered: u32) -> Vec<u64> {
    let id = CardId(c.id);
    let card = d.card(id);
    if distinct(d, id) || ordered & c.location as u32 != 0 {
        return vec![1, c.id as u64];
    }
    let mut k = vec![
        0,
        c.code as u64,
        card.script_code as u64,
        card.owner as u64,
        c.controller as u64,
        c.location as u64,
        c.position as u64,
        card.current.reason as u64,
        card.previous.location as u64,
        card.previous.controler as u64,
        card.previous.position as u64,
        card.status as u64,
        card.sum_param as u64,
        card.release_param as u64,
        card.position_param as u64,
        card.spsummon_param as u64,
        card.indexer.len() as u64,
    ];
    for &(i, tag) in &card.indexer {
        let e = d.effect(i);
        k.extend([
            tag as u64,
            e.code as u64,
            e.type_ as u64,
            e.description,
            e.category,
            e.value as u32 as u64,
            e.count_limit as u64,
            e.count_limit_max as u64,
        ]);
    }
    k
}
impl Groups {
    pub fn new(s: &State, r: &Rules) -> Option<Self> {
        let d = s.engine();
        let p = s.prompt()?;
        let mut g = Self::default();
        match d.core.units.front()? {
            Unit::SelectPlace(q)
                if !q.disable_field && q.count == 1 && (r.early_zones || r.canonical_zones) =>
            {
                let policy = r.placement.unwrap_or(ZonePolicy::All);
                if policy == ZonePolicy::All {
                    return None;
                }
                let sensitivity = r.sensitivity.as_deref()?;
                if policy == ZonePolicy::Compact {
                    g.extra_row = policy::extended_places(s, sensitivity, policy);
                    return g.extra_row.map(|_| g);
                }
                for a in s.answers().ok()? {
                    if let Answer::Places(z) = &a
                        && policy::early_place(s, &a, sensitivity, policy)
                    {
                        g.places.push(z[0].sequence);
                    }
                }
                if g.places.len() < 2 {
                    return None;
                }
            }
            Unit::SelectPosition(_) if r.positions != Positions::All => {
                let (target, omit) = filter::position_masks(d, r);
                g.omitted_positions = Some(omit);
                g.position = s
                    .answers()
                    .ok()?
                    .position(|a| matches!(a,Answer::Position(pos) if pos==target));
            }
            Unit::SelectIdleCmd(_)
            | Unit::SelectBattleCmd(_)
            | Unit::SelectChain(_)
            | Unit::SelectCard(_)
            | Unit::SelectUnselectCard(_)
                if r.dedup_by_code && r.max_width.is_none() && r.max_subsets.is_none() =>
            {
                if matches!(d.core.units.front(), Some(Unit::SelectUnselectCard(_))) {
                    if !r.extended_equivalence
                        || r.tracks()
                        || r.material_order != super::Materials::Combinations
                        || super::material::material_hint(s).is_none()
                        || !d.core.must_select_cards.is_empty()
                    {
                        return None;
                    }
                    g.toggle_copies = true;
                }
                let order = r.keep_order.unwrap_or(OrderPolicy::All);
                g.ordered = !(r.unordered | LOCATION_HAND | LOCATION_EXTRA);
                if matches!(
                    order,
                    OrderPolicy::All | OrderPolicy::KeepPiles | OrderPolicy::KeepHand
                ) {
                    g.ordered |= LOCATION_HAND;
                }
                if matches!(
                    order,
                    OrderPolicy::All | OrderPolicy::KeepPiles | OrderPolicy::KeepExtra
                ) {
                    g.ordered |= LOCATION_EXTRA;
                }
                if p.in_effect && !d.core.must_select_cards.is_empty() {
                    return None;
                }
                let guard = r.sensitivity.as_ref()?;
                if !guard.known_cards(d) {
                    return None;
                }
                let piles = &guard.piles;
                let reads = |code: &u32| !r.extended_equivalence || *code != 10045474;
                if piles.hand.iter().any(reads) {
                    g.ordered |= LOCATION_HAND
                }
                if piles.extra.iter().any(reads) {
                    g.ordered |= LOCATION_EXTRA
                }
            }
            _ => return None,
        }
        Some(g)
    }
    fn alias(
        &mut self,
        a: &Answer,
        raw: Option<usize>,
        reason: &'static str,
        representative: Option<usize>,
        target: Option<i64>,
    ) -> Option<&'static str> {
        self.aliases.push(Alias {
            index: raw,
            answer: a.clone(),
            reason: reason.into(),
            representative,
            target,
        });
        Some(reason)
    }
    pub fn check(
        &mut self,
        s: &State,
        a: &Answer,
        raw: Option<usize>,
        r: &Rules,
    ) -> Option<&'static str> {
        let d = s.engine();
        // 宽菜单达到记录上限后保留其余候选，不让别名表跟随组合数无限增长。
        if self.aliases.len() >= 512 {
            return None;
        }
        if let Answer::Command {
            command: crate::Command::SetSpell,
            source: Some(c),
            ..
        } = a
            && let Some(hit) = self.paired.iter().find(|hit| hit.card == c.id)
        {
            return self.alias(a, raw, "independent_set", None, Some(hit.target));
        }
        if let Some((id, target)) = self.undo
            && matches!(a,Answer::Toggle{remove:true,card,..} if card.id==id)
        {
            return self.alias(a, raw, "material_return", None, Some(target));
        }
        let (key, reason) = match a {
            Answer::Position(p)
                if self
                    .omitted_positions
                    .unwrap_or_else(|| filter::position_masks(d, r).1)
                    & p
                    != 0 =>
            {
                return self.alias(a, raw, "position", self.position, None);
            }
            Answer::Places(z)
                if z.len() == 1
                    && self.extra_row.is_some_and(|(seat, location, mask)| {
                        z[0].seat == seat
                            && z[0].location == location
                            && z[0].sequence < 7
                            && mask & (1u32 << z[0].sequence) != 0
                    }) =>
            {
                (
                    vec![
                        u64::from(z[0].sequence >= 5),
                        z[0].seat as u64,
                        z[0].location as u64,
                    ],
                    if self.places.contains(&z[0].sequence) {
                        "equivalent_zone"
                    } else {
                        "ordinary_row"
                    },
                )
            }
            Answer::Places(z) if z.len() == 1 && self.places.contains(&z[0].sequence) => (
                vec![0, z[0].seat as u64, z[0].location as u64],
                "equivalent_zone",
            ),
            Answer::Command {
                source: Some(c), ..
            }
            | Answer::Chain { source: c, .. }
                if r.dedup_by_code =>
            {
                let mut k = filter::choice(d, a)?;
                k.extend(key(d, c, self.ordered));
                (k, "same_code")
            }
            Answer::Toggle {
                remove: false,
                card,
                ..
            } if self.toggle_copies
                && card.location as u32 & (LOCATION_HAND | LOCATION_EXTRA) != 0
                && self.ordered & card.location as u32 == 0
                && d.core.unselect_cards.is_empty()
                && !distinct(d, CardId(card.id))
                && {
                    // 正常起手从主牌组移动到手牌，仍排除效果抽取、检索和回收的实体。
                    let c = d.card(CardId(card.id));
                    c.previous.location == 0
                        || (card.location as u32 == LOCATION_HAND
                            && c.previous.location as u32 == LOCATION_DECK
                            && c.current.reason == REASON_RULE | REASON_DRAW
                            && c.current.reason_player == PLAYER_NONE as u8)
                } =>
            {
                (key(d, card, self.ordered), "material_copy")
            }
            Answer::Cards { cards, .. }
                if r.dedup_by_code
                    && !cards.is_empty()
                    && cards.len() <= 16
                    && matches!(d.core.units.front(), Some(Unit::SelectCard(_))) =>
            {
                let mut items: Vec<_> = cards.iter().map(|c| key(d, c, self.ordered)).collect();
                items.sort_unstable();
                let mut k = vec![cards.len() as u64];
                for part in items {
                    k.push(part.len() as u64);
                    k.extend(part);
                }
                (k, "same_subset")
            }
            _ => return None,
        };
        if let Some(other) = self.classes.iter().find(|k| k.key == key) {
            return self.alias(a, raw, reason, other.raw, None);
        }
        if self.classes.len() < 256 {
            self.classes.push(Representative { key, raw });
        }
        None
    }
}
