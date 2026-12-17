use super::{GraphStats, Reason};
use crate::{Answer, Command, State};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use ygo_core::{constants::*, duel::Duel, units::Unit};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RandomPolicy {
    #[default]
    Ignore,
    Keep,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZonePolicy {
    Auto,
    All,
    #[default]
    Compact,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OrderPolicy {
    #[default]
    Auto,
    KeepHand,
    KeepExtra,
    KeepPiles,
    All,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PileSensitivity {
    pub hand: BTreeSet<u32>,
    pub extra: BTreeSet<u32>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Sortable {
    pub hand: bool,
    pub extra: [bool; 2],
    pub grave: bool,
    pub removed: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphOptions {
    pub rng: RandomPolicy,
    pub zones: ZonePolicy,
    pub order: OrderPolicy,
}
impl GraphOptions {
    pub const EXACT: Self = Self {
        rng: RandomPolicy::Keep,
        zones: ZonePolicy::All,
        order: OrderPolicy::All,
    };
}

/// 两席全卡池的保留信号。记录实际命中编号，供查询解释保留原因。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sensitivity {
    pub unordered: u32,
    pub links: BTreeSet<u32>,
    pub pendulums: BTreeSet<u32>,
    pub columns: BTreeSet<u32>,
    pub regions: BTreeSet<u32>,
    pub monster_zones: BTreeSet<u32>,
    pub count_only: BTreeSet<u32>,
    pub piles: PileSensitivity,
    pub dynamic: BTreeSet<u32>,
    pub tribute_restart: bool,
    pub original_cards: usize,
    activate_set_turn: bool,
}
fn script_hints() -> &'static HashMap<u32, u8> {
    static HINTS: OnceLock<HashMap<u32, u8>> = OnceLock::new();
    HINTS.get_or_init(|| {
        let rows: &[(u32, u8)] = include!(concat!(env!("OUT_DIR"), "/zone_hints.rs"));
        rows.iter().copied().collect()
    })
}

impl Sensitivity {
    pub fn inspect(root: &State) -> Self {
        let hints = script_hints();
        static PILES: OnceLock<HashMap<u32, u8>> = OnceLock::new();
        let piles = PILES.get_or_init(|| {
            let rows: &[(u32, u8)] = include!(concat!(env!("OUT_DIR"), "/pile_hints.rs"));
            rows.iter().copied().collect()
        });
        const COUNTS: &[u32] = include!(concat!(env!("OUT_DIR"), "/count_only.rs"));
        const SET_TURN: &[u32] = include!(concat!(env!("OUT_DIR"), "/set_turn_traps.rs"));
        let d = root.engine();
        let mut out = Self {
            original_cards: d.cards.len(),
            ..Self::default()
        };
        for card in &d.cards {
            let cd = &card.data;
            if cd.code == 0 {
                continue;
            }
            if cd.type_ & TYPE_LINK != 0 {
                out.links.insert(cd.code);
            }
            if cd.type_ & TYPE_PENDULUM != 0 {
                out.pendulums.insert(cd.code);
            }
            let script = if card.script_code != 0 {
                card.script_code
            } else {
                cd.code
            };
            out.tribute_restart |= script == 55521751;
            out.activate_set_turn |= SET_TURN.contains(&script);
            let ordinary =
                cd.type_ & TYPE_MONSTER != 0 && cd.type_ & (TYPE_EFFECT | TYPE_PENDULUM) == 0;
            let bits = hints
                .get(&script)
                .copied()
                .unwrap_or(if ordinary { 0 } else { 7 });
            if bits & 1 != 0 {
                out.columns.insert(cd.code);
            }
            let location = piles.get(&script).copied().unwrap_or_default();
            if location & 1 != 0 {
                out.piles.hand.insert(cd.code);
            }
            if location & 2 != 0 {
                out.piles.extra.insert(cd.code);
            }
            if bits & 4 != 0 {
                out.dynamic.insert(cd.code);
            }
            if bits & 8 != 0 {
                out.regions.insert(cd.code);
            }
            if bits & 16 != 0 {
                out.links.insert(cd.code);
            }
            if bits & 32 != 0 {
                out.monster_zones.insert(cd.code);
                if COUNTS.contains(&script) {
                    out.count_only.insert(cd.code);
                }
            }
        }
        out
    }
    /// 内核只在末尾追加实体。新建的无独立脚本通常衍生物不会带来新的读格、读牌序脚本。
    /// 只检查开局以后追加的条目，普通分支仍只读一次长度。
    #[inline]
    pub(in crate::search) fn known_cards(&self, d: &Duel) -> bool {
        let len = d.cards.len();
        len == self.original_cards
            || (len > self.original_cards
                && (self.original_cards..len).all(|i| {
                    let c = &d.cards[i];
                    let t = c.data.type_;
                    t & (TYPE_TOKEN | TYPE_NORMAL | TYPE_MONSTER)
                        == TYPE_TOKEN | TYPE_NORMAL | TYPE_MONSTER
                        && t & (TYPE_EFFECT | TYPE_LINK | TYPE_PENDULUM) == 0
                        && !script_hints().contains_key(&c.script_code)
                }))
    }
    pub(super) fn sortable(&self, d: &Duel, order: OrderPolicy) -> Sortable {
        let mut result = self.auto_sort(d, order);
        if d.scope.is_none() {
            result.hand |= self.unordered & LOCATION_HAND != 0;
            result.grave = self.unordered & LOCATION_GRAVE != 0;
            result.removed = self.unordered & LOCATION_REMOVED != 0;
            if self.unordered & LOCATION_EXTRA != 0 {
                for (i, p) in d.player.iter().enumerate() {
                    result.extra[i] = p.extra_p_count == 0
                        && p.list_extra
                            .iter()
                            .all(|&id| d.card(id).current.position & POS_FACEUP == 0);
                }
            }
        }
        result
    }
    fn auto_sort(&self, d: &Duel, order: OrderPolicy) -> Sortable {
        if matches!(order, OrderPolicy::All | OrderPolicy::KeepPiles)
            || !self.known_cards(d)
            || d.scope.is_some()
        {
            return Sortable::default();
        }
        let piles = &self.piles;
        if !self.dynamic.is_empty()
            && d.cards.iter().any(|c| {
                self.dynamic.contains(&c.data.code)
                    && (c.data.code != 41209827
                        || c.current.location as u32 != LOCATION_EXTRA
                        || c.previous.location as u32 & LOCATION_ONFIELD != 0)
            })
        {
            return Sortable::default();
        }
        let extra = order != OrderPolicy::KeepExtra && piles.extra.is_empty();
        Sortable {
            hand: order != OrderPolicy::KeepHand && piles.hand.is_empty(),
            grave: false,
            removed: false,
            extra: std::array::from_fn(|i| {
                let p = &d.player[i];
                extra
                    && p.extra_p_count == 0
                    && p.list_extra
                        .iter()
                        .all(|&c| d.card(c).current.position & POS_FACEUP == 0)
            }),
        }
    }

    /// 泡影脚本的列号访问仅影响场上区域。已盖放、已发动的列封锁及
    /// 允许盖放当回合发动的效果仍需区分。主牌组顺序从不经过此处。
    pub(in crate::search) fn ordinary_sets(&self, d: &Duel) -> bool {
        !self.spatial_risk(d)
            && self.columns.iter().all(|&id| id == 10045474)
            && !d.effects.iter().flatten().any(|e| {
                !e.deleted
                    && matches!(
                        e.code,
                        EFFECT_TRAP_ACT_IN_SET_TURN
                            | EFFECT_QP_ACT_IN_SET_TURN
                            | EFFECT_USE_EXTRA_SZONE
                            | EFFECT_SSET_COST
                            | EFFECT_CANNOT_SSET
                            | EVENT_SSET
                    )
            })
    }
    fn may_activate_fresh_trap(&self, d: &Duel) -> bool {
        self.activate_set_turn
            || d.effects
                .iter()
                .flatten()
                .any(|e| !e.deleted && e.code == EFFECT_TRAP_ACT_IN_SET_TURN)
    }
    pub(in crate::search) fn spatial_risk(&self, d: &Duel) -> bool {
        if !self.pendulums.is_empty()
            || !self.known_cards(d)
            || d.player.iter().any(|p| p.disabled_location != 0)
        {
            return true;
        }
        if self.columns.is_empty() && self.dynamic.is_empty() {
            return false;
        }
        // 无限泡影只有从盖放状态发动时才会产生同列封锁。保留已离场的封锁和
        // 已登场复制效果的风险。其他读列脚本无论当前在哪个区域都保留。
        if self.columns.iter().any(|&id| id != 10045474) {
            return true;
        }
        d.cards.iter().any(|c| {
            let on_field =
                (c.current.location | c.previous.location) as u32 & LOCATION_ONFIELD != 0;
            let dynamic = self.dynamic.contains(&c.data.code);
            // 从手牌发动只产生单体无效。盖放的泡影及离场后的同列封锁仍然保护。
            let column = c.data.code == 10045474
                && c.current.location as u32 & LOCATION_SZONE != 0
                && c.status & STATUS_ACT_FROM_HAND == 0
                && (c.status & STATUS_SET_TURN == 0 || self.may_activate_fresh_trap(d));
            column
                || (dynamic
                    && (c.data.code != 41209827
                        || c.current.location as u32 != LOCATION_EXTRA
                        || on_field))
        }) || d.effects.iter().flatten().any(|e| {
            !e.deleted
                && e.owner.is_some_and(|id| d.card(id).data.code == 10045474)
                && matches!(e.code, EFFECT_DISABLE | EVENT_CHAIN_SOLVING)
                && e.type_ as u32 & EFFECT_TYPE_FIELD != 0
        })
    }
}

impl GraphStats {
    /// 只读说明当前提示允许哪些归并。位置信息仍需实际落地后再确认。
    pub(in crate::search) fn explain(&self, state: &State) -> super::Result<serde_json::Value> {
        use serde_json::json;
        let d = state.engine();
        let sort = self.sensitivity.sortable(d, self.options.order);
        let mut places = Vec::new();
        if matches!(d.core.units.front(), Some(Unit::SelectPlace(q)) if !q.disable_field && q.count == 1)
        {
            // 单格至多 32 个候选，避免在其他类型的宽提示上枚举组合。
            for (i, a) in state.actions()?.enumerate() {
                if let Some((_, Reason::Zone)) = choice_class(state, a.answer(), self) {
                    places.push(i);
                }
            }
        }
        Ok(json!({
            "policy":self.options,
            "protected_scripts":self.sensitivity,
            "keep_order":{
                "main":true,"grave":!sort.grave,"removed":!sort.removed,"hand":!sort.hand,
                "extra":[!sort.extra[0], !sort.extra[1]]
            },
            "position_guard":self.sensitivity.spatial_risk(d),
            "possible_zone_actions":places,
            "inside_effect":d.scope.is_some(),
            "effect_answers":d.scope.as_ref().map(|s|s.log.len()),
            "next_units":d.core.units.iter().take(5).map(|u| (u.name(), u.step())).collect::<Vec<_>>()
        }))
    }
}

/// 不把正在使用的、额外怪兽区、场地区或灵摆端点与普通格位折叠。
/// auto 仅约简从手牌发动的单次魔陷，仍保存每个位置的实际操作。
pub(super) fn choice_class(s: &State, a: &Answer, g: &GraphStats) -> Option<(Vec<u8>, Reason)> {
    classify(s, a, &g.sensitivity, g.options)
}
pub(in crate::search) fn early_place(
    s: &State,
    a: &Answer,
    sensitivity: &Sensitivity,
    policy: ZonePolicy,
) -> bool {
    let d = s.engine();
    let Some(Unit::MoveToField(m)) = d.core.units.get(1) else {
        return false;
    };
    if m.pzone || m.ret != 0 || d.scope.is_some() {
        return false;
    }
    let Some(source) = s.latest().and_then(|f| match &f.answer {
        Answer::Command {
            command: Command::Activate | Command::SetSpell | Command::Summon | Command::SetMonster,
            source: Some(c),
            ..
        }
        | Answer::Chain { source: c, .. } => Some(c),
        _ => None,
    }) else {
        return false;
    };
    if source.id != m.target.0 || source.location as u32 != LOCATION_HAND {
        return false;
    }
    let ty = d.card(m.target).data.type_;
    if ty & (TYPE_FIELD | TYPE_EQUIP | TYPE_PENDULUM | TYPE_LINK) != 0 {
        return false;
    }
    if matches!(
        s.latest().map(|f| &f.answer),
        Some(Answer::Command {
            command: Command::SetSpell,
            ..
        })
    ) && (source.code == 10045474 || !sensitivity.columns.is_empty())
    {
        return false;
    }
    matches!(
        classify(
            s,
            a,
            sensitivity,
            GraphOptions {
                zones: policy,
                ..GraphOptions::default()
            }
        ),
        Some((_, Reason::Zone))
    )
}
/// 全局极限召唤规则也会登记 FORCE_MZONE，普通怪兽从不命中它的目标条件。
/// 其他卡片产生的强制选格效果继续单独保护。
fn restricts_monster_zones(
    d: &Duel,
    target: ygo_core::types::CardId,
    e: &ygo_core::effect::Effect,
) -> bool {
    !e.deleted
        && match e.code {
            EFFECT_USE_EXTRA_MZONE => true,
            EFFECT_MUST_USE_MZONE
                if e.owner == Some(d.temp_card)
                    && e.s_range == 0xff
                    && e.o_range == 0xff
                    && e.target.is_some()
                    && e.value_fn.is_some() =>
            {
                ygo_cards::lua::card::is_maximum_mode(d, target)
            }
            EFFECT_MUST_USE_MZONE => true,
            _ => false,
        }
}

/// 同一行的空格必须全部可选。新会话在这里一次性算好可约简的位掩码。
/// 主怪兽区和额外怪兽区分别取代表，不能用一个主格替代额外区的容量。
pub(in crate::search) fn extended_places(
    s: &State,
    guard: &Sensitivity,
    policy: ZonePolicy,
) -> Option<(u8, u8, u32)> {
    if policy != ZonePolicy::Compact {
        return None;
    }
    let d = s.engine();
    let (Some(Unit::SelectPlace(q)), Some(Unit::MoveToField(m))) =
        (d.core.units.front(), d.core.units.get(1))
    else {
        return None;
    };
    if q.count != 1 || q.disable_field || m.pzone || m.ret != 0 || guard.spatial_risk(d) {
        return None;
    }
    let c = d.card(m.target);
    if c.current.controler != q.playerid
        || (c.to_field_param >> 16) as u8 != q.playerid
        || c.data.type_ & (TYPE_PENDULUM | TYPE_FIELD | TYPE_EQUIP | TYPE_LINK) != 0
    {
        return None;
    }
    let player = &d.player[q.playerid as usize];
    let (location, shift) = if c.data.type_ & TYPE_MONSTER != 0 {
        // 结算期间只放宽内核生成的特召落点。脚本自行发出的选格询问不走这里。
        let summoning = m.location_reason == ygo_core::units::LocationReason::SpSummon
            && matches!(d.core.units.get(2),Some(Unit::SpSummonStep(step)) if step.target==m.target);
        let ordinary = c.current.location as u32
            & (LOCATION_HAND | LOCATION_EXTRA | LOCATION_GRAVE | LOCATION_REMOVED)
            != 0;
        let generated = c.current.location == 0 && c.data.type_ & TYPE_TOKEN != 0;
        let from_deck = c.current.location as u32 == LOCATION_DECK;
        if !guard.links.is_empty()
            || !guard.monster_zones.is_subset(&guard.count_only)
            || (d.scope.is_some() && !summoning)
            || !(ordinary || (summoning && (generated || from_deck)))
            || (c.to_field_param >> 8) as u8 != LOCATION_MZONE as u8
            || m.zone & 31 != 31
            || d.effects
                .iter()
                .flatten()
                .any(|e| restricts_monster_zones(d, m.target, e))
        {
            return None;
        }
        (LOCATION_MZONE, 0)
    } else {
        if d.scope.is_some() || (c.to_field_param >> 8) as u8 != LOCATION_SZONE as u8 {
            return None;
        }
        let a = match &s.latest()?.answer {
            Answer::Command {
                command: Command::SetSpell,
                source: Some(a),
                ..
            } if (a.code != 10045474 || !guard.may_activate_fresh_trap(d))
                && guard.ordinary_sets(d) =>
            {
                a
            }
            Answer::Command {
                command: Command::Activate,
                source: Some(a),
                ..
            }
            | Answer::Chain { source: a, .. } => a,
            _ => return None,
        };
        if a.id != m.target.0 || a.location as u32 != LOCATION_HAND {
            return None;
        }
        (LOCATION_SZONE, 8)
    };
    let free = (!player.used_location >> shift) & 31;
    if (!q.flag >> shift) & 31 != free {
        return None;
    }
    let extra = location == LOCATION_MZONE
        && c.current.location as u32 == LOCATION_EXTRA
        && !q.flag & 0x60 == 0x60;
    if free.count_ones() < 2 && !extra {
        return None;
    }
    Some((
        q.playerid,
        location as u8,
        free | if extra { 0x60 } else { 0 },
    ))
}

/// 解释实际移动窗口，便于区分列限制、目标归属、效果内选格和无可互换格。
pub(in crate::search) fn layout_details(s: &State, r: &super::Rules) -> serde_json::Value {
    use serde_json::json;
    let Some(guard) = r.sensitivity.as_deref() else {
        return serde_json::Value::Null;
    };
    let d = s.engine();
    let policy = r.placement.unwrap_or(ZonePolicy::All);
    let mut info = json!({
        "known_cards":guard.known_cards(d),
        "extra_entities":d.cards.len().saturating_sub(guard.original_cards),
        "spatial_risk":guard.spatial_risk(d),
        "inside_effect":d.scope.is_some(),
    });
    if let Some(Unit::MoveToField(m)) = d.core.units.get(1) {
        let c = d.card(m.target);
        info["moving"] = json!({"code":c.data.code,"type":c.data.type_,
            "from":c.current.location,"seat":c.current.controler,"requested_zones":m.zone,
            "returning":m.ret,"pendulum":m.pzone});
        info["monster_zone_restrictions"] = json!(
            d.effects
                .iter()
                .flatten()
                .filter(|e| restricts_monster_zones(d, m.target, e))
                .map(|e| e.code)
                .collect::<Vec<_>>()
        );
    }
    match d.core.units.front() {
        Some(Unit::SelectPlace(q)) => {
            info["legal_mask"] = json!(!q.flag);
            info["free_main_mask"] = json!((!d.player[q.playerid as usize].used_location) & 31);
            if r.early_zones || r.canonical_zones {
                info["row"] = json!(extended_places(s, guard, policy));
            }
        }
        Some(Unit::SelectPosition(_)) => {
            let (keep, skip) = super::super::rules::filter::position_masks(d, r);
            info["position_preference"] = json!(keep);
            info["skipped_positions"] = json!(skip);
        }
        _ => {}
    }
    info
}

fn classify(
    s: &State,
    a: &Answer,
    profile: &Sensitivity,
    options: GraphOptions,
) -> Option<(Vec<u8>, Reason)> {
    let Answer::Places(zones) = a else {
        return None;
    };
    let d = s.engine();
    let Some(Unit::SelectPlace(q)) = d.core.units.front() else {
        return None;
    };
    if q.disable_field {
        if options.order == OrderPolicy::All || q.count < 2 {
            return None;
        }
        let mut mask = 0u32;
        for z in zones {
            let i = (z.seat ^ q.playerid) * 16
                + if z.location as u32 == LOCATION_SZONE {
                    8
                } else {
                    0
                }
                + z.sequence;
            mask |= 1u32 << i;
        }
        let mut key = vec![0];
        key.extend(mask.to_le_bytes());
        return Some((key, Reason::Mask));
    }
    let [z] = zones.as_slice() else { return None };
    if options.zones == ZonePolicy::All
        || z.sequence >= 5
        || z.seat != q.playerid
        || profile.spatial_risk(d)
    {
        return None;
    }
    let spell = z.location as u32 == LOCATION_SZONE;
    if !spell
        && (!profile.links.is_empty()
            || !profile.monster_zones.is_empty()
            || z.location as u32 != LOCATION_MZONE)
    {
        return None;
    }
    let allowed = if spell {
        (!q.flag >> 8) & 31
    } else {
        !q.flag & 31
    };
    let occupied = d.player[z.seat as usize].used_location;
    let free = if spell {
        (!occupied >> 8) & 31
    } else {
        !occupied & 31
    };
    if free != allowed || free.count_ones() < 2 {
        return None;
    }
    if options.zones == ZonePolicy::Auto {
        if !spell {
            return None;
        }
        let card = match &s.latest()?.answer {
            Answer::Command {
                command: Command::Activate,
                source: Some(c),
                ..
            }
            | Answer::Chain { source: c, .. } => c,
            _ => return None,
        };
        let ty = d.read_card(card.code).type_;
        if card.location as u32 != LOCATION_HAND
            || ty & (TYPE_SPELL | TYPE_TRAP) == 0
            || ty & (TYPE_FIELD | TYPE_EQUIP | TYPE_CONTINUOUS | TYPE_PENDULUM) != 0
        {
            return None;
        }
    }
    Some((vec![1, z.seat, z.location], Reason::Zone))
}

/// 同一个父提示下，只有所选普通格位可以不同。使用原始实体顺序构造见证。
pub(in crate::search) fn append_landing(class: &mut Vec<u8>, state: &State) -> super::Result<()> {
    let d = state.engine();
    let place = match &state.latest().ok_or("落点缺少回答")?.answer {
        Answer::Places(z) if z.len() == 1 && class[0] == 1 => Some(z[0]),
        _ => None,
    };
    let moved =
        place.and_then(|z| d.get_field_card(z.seat.into(), z.location.into(), z.sequence.into()));
    class.extend_from_slice(&moved.map_or(u32::MAX, |id| id.0).to_le_bytes());
    for n in d.random_state() {
        class.extend_from_slice(&n.to_le_bytes());
    }
    for player in &d.player {
        class.extend_from_slice(&player.lp.to_le_bytes());
        class.extend_from_slice(&player.disabled_location.to_le_bytes());
    }
    for (i, c) in d.cards.iter().enumerate() {
        let seq = if moved.is_some_and(|id| id.0 as usize == i) {
            u32::MAX
        } else {
            c.current.sequence
        };
        class.extend([c.current.controler, c.current.location]);
        class.extend_from_slice(&seq.to_le_bytes());
        class.extend_from_slice(&c.current.position.to_le_bytes());
        class.extend_from_slice(&c.status.to_le_bytes());
    }
    class.extend(serde_json::to_vec(state.prompt().ok_or("合流缺少提示")?)?);
    Ok(())
}
