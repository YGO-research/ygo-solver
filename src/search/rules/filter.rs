use super::*;
use crate::{Answer, Command, Entity, Zone};
use std::collections::VecDeque;
use ygo_cards::constants::{CATEGORY_DISABLE, CATEGORY_NEGATE};
use ygo_core::{types::CardId, units::Unit};

#[derive(Default, Serialize, Deserialize)]
pub(in crate::search) struct Filter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub combos: Option<Box<super::combos::Plan>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Box<super::equivalence::Groups>>,
    pub scanned: usize,
    pub initialized: bool,
    pub removed: BTreeMap<String, u64>,
    pub truncated: Option<String>,
    pub offered: BTreeSet<u32>,
    pub actor: u8,
    pub field: Option<Vec<Zone>>,
    pub summons_spent: bool,
    pub actions_spent: bool,
    pub fired: bool,
    pub windows: u32,
    pub at_root: bool,
    seen: BTreeSet<Vec<u64>>,
    subsets: usize,
    width: usize,
    preferred: VecDeque<(Option<usize>, Answer)>,
    picked: Vec<Answer>,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::search) enum Verdict {
    Keep,
    Remove(&'static str),
    Truncate(&'static str),
}

pub(in crate::search) fn command_name(command: Command) -> &'static str {
    match command {
        Command::Summon => "summon",
        Command::SpecialSummon => "special",
        Command::ChangePosition => "reposition",
        Command::SetMonster => "set-monster",
        Command::SetSpell => "set-spell",
        Command::Activate => "activate",
        Command::Attack => "attack",
        Command::Battle => "battle",
        Command::Main2 => "main2",
        Command::End => "end",
    }
}
fn response_code(d: &Duel, i: usize) -> Option<u32> {
    let e = d.core.select_chains.get(i)?.triggering_effect?;
    Some(canon(d, d.card(e.get_handler(d)).data.code))
}

fn optional_chain(d: &Duel) -> bool {
    matches!(d.core.units.front(),Some(Unit::SelectChain(q)) if !q.forced)
}
pub(super) fn force_response(d: &Duel, r: &Rules, actor: u8) -> bool {
    actor != r.player
        && optional_chain(d)
        && (!r.fire_open || d.core.current_chain.is_empty())
        && (0..d.core.select_chains.len()).any(|i| {
            response_code(d, i).is_some_and(|id| {
                !r.no_chain[actor as usize].contains(&id)
                    && (r.opponent == Opponent::Respond || r.fire.contains(&id))
            })
        })
}

/// 不过滤强制连锁，主阶段限制保留最后的阶段出口。
fn restricted(d: &Duel, actor: u8, a: &Answer, r: &Rules, f: &Filter) -> Option<&'static str> {
    match a {
        Answer::YesNo(true)
            if actor != r.player
                && r.opponent == Opponent::Pass
                && matches!(d.core.units.front(), Some(Unit::SelectEffectYesNo(_))) =>
        {
            return Some("opponent_pass");
        }
        Answer::YesNo(false)
            if actor != r.player
                && r.opponent == Opponent::Respond
                && matches!(d.core.units.front(), Some(Unit::SelectEffectYesNo(_))) =>
        {
            return Some("opponent_respond");
        }
        Answer::Command {
            command, source, ..
        } if actor == r.player => {
            if matches!(command, Command::Battle | Command::Main2) && !d.core.to_ep {
                return None;
            }
            if r.mp1_only && matches!(command, Command::Battle | Command::Main2) {
                return Some("mp1_only");
            }
            if r.no_commands.contains(command_name(*command)) {
                return Some("no_command");
            }
            if *command == Command::Activate {
                let c = source.as_ref()?;
                let code = canon(d, c.code);
                if r.no_activate[actor as usize]
                    .get(&code)
                    .is_some_and(|m| m & c.location as u32 != 0)
                {
                    return Some("no_activate");
                }
                if matches!(d.core.units.front(), Some(Unit::SelectIdleCmd(_)))
                    && r.guard_keep.contains(&code)
                    && !r.guard_holds(d, 0, Some(code))
                {
                    return Some("guard_keep");
                }
            }
        }
        Answer::Command {
            command: Command::Activate,
            source: Some(c),
            ..
        } if r.no_activate[actor as usize]
            .get(&canon(d, c.code))
            .is_some_and(|m| m & c.location as u32 != 0) =>
        {
            return Some("no_activate");
        }
        Answer::Chain { index, source } if optional_chain(d) => {
            let code = canon(d, source.code);
            if f.fired && actor == r.player && r.fire_no_chain.contains(&code) {
                return Some("fire_no_chain");
            }
            if r.no_chain[actor as usize].contains(&code) {
                return Some("no_chain");
            }
            if actor != r.player {
                if r.opponent == Opponent::Pass {
                    return Some("opponent_pass");
                }
                if !r.fire.is_empty() && !f.fired {
                    if !r.fire.contains(&code) || (r.fire_open && !d.core.current_chain.is_empty())
                    {
                        return Some("fire_other");
                    }
                    if r.fire_at.is_some_and(|k| k > 0 && f.windows != k) {
                        return Some("fire_wait");
                    }
                }
            } else if r.no_self_negate
                && d.core
                    .current_chain
                    .last()
                    .is_some_and(|l| l.triggering_player == actor)
            {
                let id = d
                    .core
                    .select_chains
                    .get(*index as usize)?
                    .triggering_effect?;
                let e = d.effect(id);
                if r.negates.contains(&(code, None))
                    || r.negates.contains(&(code, Some(e.description)))
                    || (e.code == EVENT_CHAINING
                        && e.category & (CATEGORY_NEGATE | CATEGORY_DISABLE) != 0)
                {
                    return Some("no_self_negate");
                }
            }
        }
        Answer::Pass
            if !f.fired
                && force_response(d, r, actor)
                && r.fire_at.is_none_or(|n| n > 0 && f.windows == n) =>
        {
            return Some("forced_response");
        }
        _ => (),
    }
    None
}

fn entity(d: &Duel, c: &Entity) -> Vec<u64> {
    let x = d.card(CardId(c.id));
    let mut k = vec![
        canon(d, c.code) as u64,
        c.controller as u64,
        c.location as u64,
        c.position as u64,
        x.status as u64,
        x.turn_counter as u64,
    ];
    if c.location as u32 & LOCATION_ONFIELD != 0
        || !x.xyz_materials.is_empty()
        || !x.counters.is_empty()
    {
        k.push(c.id as u64);
    }
    k
}

pub(super) fn choice(d: &Duel, a: &Answer) -> Option<Vec<u64>> {
    let (c, op, activation) = match a {
        Answer::Command {
            command,
            source: Some(c),
            index,
            ..
        } => (
            c,
            *command as u64,
            (*command == Command::Activate).then_some(*index as usize),
        ),
        Answer::Chain { source, index } if optional_chain(d) => (source, 32, Some(*index as usize)),
        // 保留实体所在的真实序号，避免一次撤回选中另一张同名素材。
        Answer::Toggle { card, remove, .. } => {
            let mut k = entity(d, card);
            k.extend([50 + u64::from(*remove), card.sequence as u64]);
            return Some(k);
        }
        _ => return None,
    };
    let mut key = entity(d, c);
    key.push(op);
    if let Some(i) = activation {
        let id = d.core.select_chains.get(i)?.triggering_effect?;
        let e = d.effect(id);
        key.extend([
            e.description,
            e.code as u64,
            e.category,
            e.count_limit as u64,
        ]);
        let handler = id.get_handler(d);
        // 同一实体的两个效果即使没有说明文字也不能混在一起。
        let ordinal = d
            .core
            .select_chains
            .iter()
            .take(i)
            .filter_map(|ch| ch.triggering_effect)
            .filter(|&other| {
                other.get_handler(d) == handler && d.effect(other).description == e.description
            })
            .count();
        key.push(ordinal as u64);
    }
    Some(key)
}

fn duplicate_pick(d: &Duel, indices: &[u32]) -> bool {
    let ids = &d.core.select_cards;
    for &index in indices {
        let i = index as usize;
        let c = d.card(ids[i]);
        if c.current.location as u32 & LOCATION_ONFIELD != 0
            || !c.xyz_materials.is_empty()
            || !c.counters.is_empty()
        {
            continue;
        }
        if ids[..i].iter().enumerate().any(|(j, &prior)| {
            let prev = d.card(prior);
            !indices.contains(&(j as u32))
                && c.current.location == prev.current.location
                && c.current.controler == prev.current.controler
                && c.current.position == prev.current.position
                && c.release_param == prev.release_param
                && c.sum_param == prev.sum_param
                && c.status == prev.status
                && c.turn_counter == prev.turn_counter
                && prev.xyz_materials.is_empty()
                && prev.counters.is_empty()
                && canon(d, c.data.code) == canon(d, prev.data.code)
        }) {
            return true;
        }
    }
    false
}
fn zone_key(z: &Zone) -> Vec<u64> {
    let group = match (z.location as u32, z.sequence) {
        (LOCATION_MZONE, 5 | 6) => 5,
        (LOCATION_SZONE, n) if n >= 5 => n,
        _ => 0,
    };
    vec![z.seat as u64, z.location as u64, group as u64]
}

pub(in crate::search) fn position_masks(d: &Duel, r: &Rules) -> (u32, u32) {
    let Some(Unit::SelectPosition(q)) = d.core.units.front() else {
        return (0, 0);
    };
    let available = u32::from(q.positions);
    let target = match r.positions {
        Positions::All => return (0, 0),
        Positions::First => 1u32 << available.trailing_zeros().min(31),
        Positions::Auto => {
            // 只有本回合不能战斗，且没有额外的里侧选项，才应用自动偏好。
            if !(r.mp1_only || (d.infos.turn_id == 1 && !d.is_flag(DUEL_ATTACK_FIRST_TURN)))
                || available & POS_FACEDOWN != 0
                || if r.local_choices {
                    super::equivalence::position_risk(d, r, q.code)
                } else {
                    !r.protect_positions.is_empty()
                }
                || r.target.iter().any(|t| t.position != 0)
                || (r.sensitivity.is_some()
                    && r.guard.iter().any(|g| {
                        g.any
                            .iter()
                            .flatten()
                            .any(|atom| matches!(atom, Atom::Card(c) if c.position != 0))
                    }))
            {
                return (0, 0);
            }
            POS_FACEUP_ATTACK
        }
        Positions::Atk => POS_FACEUP_ATTACK,
        Positions::Def => POS_FACEUP_DEFENSE,
    };
    if available & target == 0 {
        return (0, 0);
    }
    let removable = if r.positions == Positions::First {
        available
    } else {
        available & POS_FACEUP
    };
    (target, removable & !target)
}

impl Filter {
    /// 原顺序中每一格的贡献是其在剩余格位中的排名乘以后续排列数。
    pub fn original_slot(&self, index: usize, answer: &Answer) -> Option<usize> {
        let Some(zones) = &self.field else {
            return Some(index);
        };
        let Answer::Places(chosen) = answer else {
            return Some(index);
        };
        let mut remaining = zones.clone();
        let mut rank = 0usize;
        for zone in chosen {
            let digit = remaining.iter().position(|v| v == zone)?;
            rank = rank.checked_mul(remaining.len())?.checked_add(digit)?;
            remaining.remove(digit);
        }
        Some(rank)
    }
    pub fn active(&self) -> bool {
        self.initialized
    }
    pub fn prepare(&mut self, s: &State, r: &Rules) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        let d = s.engine();
        self.actor = s.prompt().expect("有效提示").seat;
        if !r.watch.is_empty() {
            if matches!(
                d.core.units.front(),
                Some(Unit::SelectChain(_) | Unit::SelectBattleCmd(_) | Unit::SelectIdleCmd(_))
            ) {
                for i in 0..d.core.select_chains.len() {
                    if let Some(code) = response_code(d, i)
                        && r.watch.contains(&code)
                    {
                        self.offered.insert(code);
                    }
                }
            }
            if matches!(
                d.core.units.front(),
                Some(
                    Unit::SelectCard(_)
                        | Unit::SelectUnselectCard(_)
                        | Unit::SelectSum(_)
                        | Unit::SelectTributeP(_)
                        | Unit::SelectCounter(_)
                )
            ) {
                for &id in
                    d.core
                        .select_cards
                        .iter()
                        .chain(d.core.unselect_cards.iter().filter(|_| {
                            matches!(d.core.units.front(), Some(Unit::SelectUnselectCard(_)))
                        }))
                {
                    let code = canon(d, d.card(id).data.code);
                    if r.watch.contains(&code) {
                        self.offered.insert(code);
                    }
                }
            }
        }
        self.preferred = super::material::preferred(d, r);
    }
    pub fn preferred(&mut self) -> Option<(Option<usize>, Answer)> {
        self.preferred.pop_front()
    }
    pub fn assess(
        &mut self,
        s: &State,
        a: &Answer,
        r: &Rules,
        early: bool,
        raw: Option<usize>,
    ) -> Verdict {
        let d = s.engine();
        let seat = s.prompt().expect("有效提示").seat;
        if !r.watch.is_empty() {
            let c = match a {
                Answer::Command { source, .. } => source.as_ref(),
                Answer::Chain { source, .. } => Some(source),
                Answer::Toggle { card, .. } => Some(card),
                _ => None,
            };
            if let Some(c) = c {
                let code = canon(d, c.code);
                if r.watch.contains(&code) {
                    self.offered.insert(code);
                }
            }
        }
        if !early && self.picked.contains(a) {
            return Verdict::Remove("prefetched");
        }
        if let Some(why) = restricted(d, seat, a, r, self) {
            return Verdict::Remove(why);
        }
        if seat == r.player {
            if (self.summons_spent || self.actions_spent)
                && matches!(
                    a,
                    Answer::Command {
                        command: Command::Summon | Command::SpecialSummon,
                        ..
                    }
                )
            {
                return Verdict::Remove(if self.summons_spent {
                    "summon_limit"
                } else {
                    "action_limit"
                });
            }
            if self.actions_spent
                && (matches!(
                    a,
                    Answer::Command {
                        command: Command::Activate,
                        ..
                    }
                ) || (matches!(a, Answer::Chain { .. }) && optional_chain(d)))
            {
                return Verdict::Remove("action_limit");
            }
        }
        if self.combos.as_ref().is_some_and(|plan| plan.omitted(a)) {
            return Verdict::Remove("fusion_permutation");
        }
        if let Some(g) = &mut self.groups
            && let Some(reason) = g.check(s, a, raw, r)
        {
            return Verdict::Remove(reason);
        }
        if r.dedup_by_code && !r.local_choices {
            if let Some(key) = choice(d, a)
                && !self.seen.insert(key)
            {
                return Verdict::Remove("same_code");
            }
            if let Answer::Cards { indices, .. } = a
                && duplicate_pick(d, indices)
            {
                return Verdict::Remove("same_subset");
            }
        }
        if r.canonical_zones
            && let Answer::Places(z) = a
        {
            if !r.local_choices
                && let [zone] = z.as_slice()
                && !self.seen.insert(zone_key(zone))
            {
                return Verdict::Remove("representative_zone");
            }
            if self.field.is_none()
                && z.len() > 1
                && matches!(d.core.units.front(),Some(Unit::SelectPlace(q)) if q.disable_field)
                && !z.windows(2).all(|w| {
                    (w[0].seat ^ seat, w[0].location, w[0].sequence)
                        < (w[1].seat ^ seat, w[1].location, w[1].sequence)
                })
            {
                return Verdict::Remove("zone_set");
            }
        }
        if let Answer::Position(p) = a
            && self.groups.is_none()
            && position_masks(d, r).1 & p != 0
        {
            return Verdict::Remove("position");
        }
        if !self.at_root
            && let Some(why) = super::material::filter(s, a, r)
        {
            return Verdict::Remove(why);
        }
        if r.compact_sort
            && let Answer::Sort(order) = a
            && order.iter().enumerate().any(|(i, &n)| i != n as usize)
        {
            return Verdict::Truncate("sort");
        }
        let subset = matches!(a, Answer::Cards { .. } | Answer::Codes { .. });
        if subset && r.max_subsets.is_some_and(|n| self.subsets >= n) {
            return Verdict::Truncate("subsets");
        }
        if !matches!(
            a,
            Answer::Pass
                | Answer::CancelOrFinish
                | Answer::CancelSort
                | Answer::Command {
                    command: Command::End,
                    ..
                }
        ) {
            if r.max_width.is_some_and(|n| self.width >= n) {
                if matches!(a, Answer::Command { .. }) {
                    return Verdict::Remove("width");
                }
                return Verdict::Truncate("width");
            }
            self.width += 1;
        }
        self.subsets += usize::from(subset);
        if early {
            self.picked.push(a.clone());
        }
        Verdict::Keep
    }
}
