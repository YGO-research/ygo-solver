//! 连续盖放的交换见证。必须已经看见 A、B 各自的落地，以及一条走完的 A→B。
//! 只接受直接盖放、普通落点及空连锁。显式选取另一顺序时仍可逐步执行。
use super::Rules;
use crate::search::memory::{
    Memory,
    secondary::{Blob, Op, pairs, parent as lookup_parent},
};
use crate::{
    Answer, Command, State,
    search::{NodeId, Result, ZonePolicy, profile},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use ygo_core::{constants::*, types::CardId};

#[derive(Serialize, Deserialize)]
pub(in crate::search) struct Reuse {
    pub card: u32,
    pub target: NodeId,
    pub steps: u32,
}
#[derive(Serialize, Deserialize)]
struct Move {
    origin: NodeId,
    card: u32,
    hand: Vec<u32>,
    set: Vec<u32>,
    available: Vec<u32>,
    stable: Vec<u8>,
    passes: Vec<u8>,
    steps: u32,
}
fn applicable(s: &State, r: &Rules) -> bool {
    r.local_choices
        && r.commute
        && r.early_zones
        && r.placement == Some(ZonePolicy::Compact)
        && !r.tracks()
        && r.burn_limit.is_none()
        && r.max_width.is_none()
        && r.opponent == super::Opponent::All
        && r.no_chain.iter().all(|v| v.is_empty())
        && !r.no_self_negate
        && s.prompt()
            .is_some_and(|p| p.kind == "SelectIdleCmd" && !p.in_effect && p.seat == r.player)
}
fn eligible(s: &State, id: CardId) -> bool {
    let c = s.engine().card(id);
    let ty = c.data.type_;
    ty & (TYPE_SPELL | TYPE_TRAP) != 0
        && ty & (TYPE_FIELD | TYPE_EQUIP | TYPE_PENDULUM | TYPE_MONSTER) == 0
        && c.data.code != 10045474
        && c.unique_code == 0
        && c.relations.is_empty()
        && c.relate_effect.is_empty()
        && c.counters.is_empty()
        && c.effect_target_owner.is_empty()
}
fn plain_events(mut data: &[u8]) -> bool {
    while !data.is_empty() {
        if data.len() < 5 {
            return false;
        }
        let len = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        if len == 0
            || len + 4 > data.len()
            || !matches!(
                data[4] as u32,
                MSG_SELECT_PLACE
                    | MSG_SELECT_IDLECMD
                    | MSG_SELECT_CHAIN
                    | MSG_HINT
                    | MSG_MOVE
                    | MSG_SET
            )
        {
            return false;
        }
        data = &data[len + 4..];
    }
    true
}
fn read(db: &Connection, id: i64, ram: Option<&Memory>) -> Result<Option<Move>> {
    let row = Blob::Path(id).read(db, ram)?;
    row.map(|b| Ok(serde_json::from_slice(&b)?)).transpose()
}
fn shape(s: &State, r: &Rules) -> Option<(u32, Vec<u8>, u32)> {
    let mut passes = vec![];
    let mut placed = false;
    for (i, f) in s.recent().take(7).enumerate() {
        if !plain_events(&f.events) || f.prompt.in_effect {
            return None;
        }
        match &f.answer {
            Answer::Pass if !placed && f.prompt.kind == "SelectChain" => passes.push(f.prompt.seat),
            Answer::Places(z)
                if !placed
                    && z.len() == 1
                    && z[0].seat == r.player
                    && z[0].sequence < 5
                    && z[0].location as u32 == LOCATION_SZONE =>
            {
                placed = true
            }
            Answer::Command {
                command: Command::SetSpell,
                source: Some(c),
                ..
            } if placed && c.location as u32 == LOCATION_HAND && c.controller == r.player => {
                return Some((c.id, passes, (i + 1) as u32));
            }
            _ => return None,
        }
    }
    None
}
fn compatible(left: &Move, right: &Move) -> bool {
    left.stable == right.stable && left.passes == right.passes && left.steps == right.steps
}
fn adds(start: &Move, end: &Move, card: u32) -> bool {
    if !compatible(start, end) || !start.available.contains(&card) || !start.hand.contains(&card) {
        return false;
    }
    let mut set = start.set.clone();
    set.push(card);
    set.sort_unstable();
    start.hand.iter().filter(|&&id| id != card).eq(&end.hand)
        && end.set == set
        && start
            .available
            .iter()
            .filter(|&&id| id != card)
            .eq(&end.available)
}
pub(in crate::search) fn arrive(
    db: &Connection,
    id: i64,
    s: &State,
    r: &Rules,
    ram: Option<&Memory>,
) -> Result<()> {
    if !applicable(s, r) {
        return Ok(());
    }
    let Some((card, passes, steps)) = shape(s, r) else {
        return Ok(());
    };
    let _span = profile::span("independent_record");
    let d = s.engine();
    let player = &d.player[r.player as usize];
    let other = &d.player[1 - r.player as usize];
    let Some(guard) = r.sensitivity.as_deref() else {
        return Ok(());
    };
    if !eligible(s, CardId(card))
        || guard.spatial_risk(d)
        || (!guard.columns.is_empty() && !(r.extended_equivalence && guard.ordinary_sets(d)))
        || !d.core.current_chain.is_empty()
        || d.scope.is_some()
        || d.effects.iter().flatten().any(|e| {
            !e.deleted
                && matches!(
                    e.code,
                    EVENT_SSET | EFFECT_SSET_COST | EFFECT_CANNOT_SSET | EVENT_MOVE
                )
        })
        || guard
            .piles
            .hand
            .iter()
            .any(|&c| !r.extended_equivalence || c != 10045474)
    {
        return Ok(());
    }
    let mut origin = id;
    for index in 0..steps {
        if origin == 0 {
            return Ok(());
        }
        let (parent, forced) = lookup_parent(db, ram, origin)?;
        if index + 1 < steps && !forced {
            return Ok(());
        }
        origin = parent;
    }
    let mut set = vec![];
    for c in player.list_szone.iter().flatten() {
        let x = d.card(*c);
        if !eligible(s, *c) || x.current.position & POS_FACEDOWN == 0 || x.current.sequence >= 5 {
            return Ok(());
        }
        set.push(c.0);
    }
    if !set.contains(&card) {
        return Ok(());
    }
    set.sort_unstable();
    let available = s
        .answers()?
        .filter_map(|a| match a {
            Answer::Command {
                command: Command::SetSpell,
                source: Some(c),
                ..
            } if eligible(s, CardId(c.id)) => Some(c.id),
            _ => None,
        })
        .collect();
    let mut stable = Vec::new();
    for p in &d.player {
        stable.extend(p.lp.to_le_bytes());
        stable.extend(p.disabled_location.to_le_bytes());
        for pile in [&p.list_main, &p.list_extra, &p.list_grave, &p.list_remove] {
            stable.extend((pile.len() as u32).to_le_bytes());
            for c in pile {
                stable.extend(c.0.to_le_bytes());
            }
        }
        for c in &p.list_mzone {
            stable.extend(c.map_or(u32::MAX, |id| id.0).to_le_bytes());
        }
    }
    for c in &other.list_szone {
        stable.extend(c.map_or(u32::MAX, |id| id.0).to_le_bytes());
    }
    for c in &other.list_hand {
        stable.extend(c.0.to_le_bytes());
    }
    stable.extend(serde_json::to_vec(&(
        d.random_state(),
        d.infos.turn_id,
        d.infos.phase,
        d.core.summon_count,
        &d.core.effect_count_code,
        &d.core.effect_count_code_chain,
        &d.core.effect_count_code_duel,
    ))?);
    let m = Move {
        origin,
        card,
        hand: player.list_hand.iter().map(|id| id.0).collect(),
        set,
        available,
        stable,
        passes,
        steps,
    };
    if let Some(first) = read(db, origin, ram)?
        && adds(&first, &m, card)
    {
        Op::Pair(
            first.origin,
            first.card,
            card,
            id,
            serde_json::to_vec(&first)?,
        )
        .submit(db, ram)?;
    }
    Blob::Path(id).write(db, ram, serde_json::to_vec(&m)?, origin, card)?;
    Ok(())
}

pub(in crate::search) fn options(
    s: &State,
    r: &Rules,
    db: &Connection,
    id: i64,
    commit: bool,
    ram: Option<&Memory>,
) -> Result<Vec<Reuse>> {
    if !applicable(s, r) || id == 0 {
        return Ok(vec![]);
    }
    let Some(current) = read(db, id, ram)? else {
        return Ok(vec![]);
    };
    let fixed = Blob::Options(id).read(db, ram)?;
    if let Some(saved) = fixed {
        return Ok(serde_json::from_slice(&saved)?);
    }
    let mut opts = vec![];
    for (target, body) in pairs(db, ram, current.origin, current.card)? {
        let a: Move = serde_json::from_slice(&body)?;
        if let Some(both) = read(db, target, ram)?
            && adds(&current, &both, a.card)
            && compatible(&current, &a)
        {
            opts.push(Reuse {
                card: a.card,
                target,
                steps: both.steps,
            });
        }
    }
    if commit && !db.query_row("PRAGMA query_only", [], |r| r.get::<_, bool>(0))? {
        Blob::Options(id).write(db, ram, serde_json::to_vec(&opts)?, 0, 0)?;
    }
    Ok(opts)
}
