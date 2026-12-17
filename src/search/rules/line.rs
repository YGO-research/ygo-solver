//! 单条路线上的计数。只观察已提交的内核消息，恢复和比较候选不会再加一次。
use super::*;
use crate::search::{
    NodeId, Stats,
    memory::{Memory, secondary::Op},
};
use rusqlite::{Connection, params};
use std::sync::Arc;
use ygo_core::units::Unit;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(in crate::search) struct Line {
    pub windows: u32,
    pub fired_at: Option<u32>,
    pub summons: u32,
    pub actions: u32,
    pub decisions: u64,
    pub achieved: Vec<u32>,
    pub stale: u32,
    material: u32,
    chain: BTreeMap<u32, (u32, u32, bool, u8)>,
}

/// 多个相同需求必须使用不同实体。区域掩码允许一个条件有多个可用位置。
pub(super) fn matched(d: &Duel, player: u8, needs: &[CardAt]) -> usize {
    fn assign(
        d: &Duel,
        seat: u8,
        needs: &[CardAt],
        i: usize,
        used: &mut [Option<usize>],
        seen: &mut [bool],
    ) -> bool {
        let c = needs[i];
        for (j, x) in d.cards.iter().enumerate() {
            if seen[j]
                || x.current.controler != seat
                || c.zones & x.current.location as u32 == 0
                || canon(d, x.data.code) != c.code
                || (c.position != 0 && c.position & x.current.position == 0)
            {
                continue;
            }
            seen[j] = true;
            if used[j].is_none_or(|k| assign(d, seat, needs, k, used, seen)) {
                used[j] = Some(i);
                return true;
            }
        }
        false
    }
    if needs.is_empty() {
        return 0;
    }
    let mut used = vec![None; d.cards.len()];
    let mut seen = vec![false; d.cards.len()];
    (0..needs.len())
        .filter(|&i| {
            seen.fill(false);
            assign(d, player, needs, i, &mut used, &mut seen)
        })
        .count()
}
fn present(d: &Duel, player: u8, needs: &[CardAt]) -> bool {
    matched(d, player, needs) == needs.len()
}

impl Rules {
    pub(in crate::search) fn guard_holds(&self, d: &Duel, n: u32, spending: Option<u32>) -> bool {
        let opponent = &d.player[(1 - self.player) as usize];
        if self
            .guard_off
            .is_some_and(|limit| opponent.list_hand.len() <= limit)
        {
            return true;
        }
        self.guard
            .iter()
            .filter(|g| n >= g.start || spending.is_some())
            .all(|g| {
                g.any.iter().any(|clause| {
                    let mut needs = Vec::new();
                    for atom in clause {
                        match *atom {
                            Atom::Card(c) if spending == Some(c.code) => return false,
                            Atom::Card(c) => needs.push(c),
                            Atom::OppBanished(count) if opponent.list_remove.len() < count => {
                                return false;
                            }
                            Atom::OppBanished(_) => (),
                        }
                    }
                    present(d, self.player, &needs)
                })
            })
    }
    pub(in crate::search) fn burned(&self, d: &Duel) -> u32 {
        let p = &d.player[self.player as usize];
        (p.list_grave.len() + p.list_remove.len()) as u32
    }
}

fn number(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        data.get(at..at + 4).ok_or("事件缺少整数")?.try_into()?,
    ))
}

impl Line {
    fn window(&mut self, r: &Rules, s: &State) {
        if !r.fire.is_empty()
            && self.fired_at.is_none()
            && s.depth() >= r.fire_origin.unwrap_or(0)
            && let Some(p) = s.prompt()
            && super::filter::force_response(s.engine(), r, p.seat)
        {
            self.windows = self.windows.saturating_add(1);
        }
    }
    fn add(&mut self, r: &Rules, code: u32, loc: u32, summon: bool) {
        for (i, need) in r.counts.iter().enumerate() {
            if need.summon == summon && code == need.card.code && loc & need.card.zones != 0 {
                self.achieved[i] = (self.achieved[i] + 1).min(need.min);
            }
        }
    }
    fn events(
        &mut self,
        r: &Rules,
        d: &Duel,
        mut data: &[u8],
        mut stats: Option<&mut Reductions>,
        live: bool,
    ) -> Result<Option<&'static str>> {
        let mut violation = None;
        while !data.is_empty() {
            let n = number(data, 0)? as usize;
            let block = data.get(4..4 + n).ok_or("事件长度无效")?;
            let (&msg, b) = block.split_first().ok_or("事件缺少类型")?;
            data = &data[4 + n..];
            match u32::from(msg) {
                MSG_MOVE if !r.materials.is_empty() && b.len() >= 28 => {
                    if number(b, 24)? & REASON_MATERIAL != 0 {
                        self.material |= d.read_card(number(b, 0)?).attribute;
                    }
                }
                MSG_SUMMONING | MSG_SPSUMMONING => {
                    let owner = *b.get(4).ok_or("召唤事件缺少席位")?;
                    let raw = number(b, 0)?;
                    let live_card = if live {
                        d.get_field_card(owner.into(), u32::from(b[5]), number(b, 6)?)
                    } else {
                        None
                    };
                    let id = if raw == 0 {
                        live_card.map_or(0, |x| d.card(x).data.code)
                    } else {
                        raw
                    };
                    let code = canon(d, id);
                    if owner == r.player {
                        self.summons += 1;
                        self.actions += 1;
                        self.add(r, code, LOCATION_MZONE, true);
                        if r.summons
                            .get(&self.summons)
                            .is_some_and(|set| !set.contains(&code))
                        {
                            violation = Some("summon");
                        }
                        if r.max_summons.is_some_and(|limit| self.summons > limit) {
                            violation = Some("max_summons");
                        }
                        if !r.materials.is_empty() {
                            let mut attr = self.material;
                            if let Some(c) =
                                live_card.filter(|&c| canon(d, d.card(c).data.code) == code)
                            {
                                let mats = &d.card(c).material_cards;
                                if !mats.is_empty() {
                                    attr =
                                        mats.iter().fold(0, |m, id| m | d.card(id).data.attribute);
                                }
                            }
                            if r.materials
                                .iter()
                                .any(|&(target, mask)| target == code && attr & mask == 0)
                            {
                                violation = Some("material");
                            }
                        }
                    }
                    if owner < 2
                        && r.watch.contains(&code)
                        && let Some(s) = stats.as_deref_mut()
                    {
                        s.by_seat[owner as usize].entry(code).or_default().summoned += 1;
                    }
                    self.material = 0;
                }
                MSG_FLIPSUMMONING if b.get(4) == Some(&r.player) => self.actions += 1,
                MSG_CHAINING => {
                    if b.len() < 32 {
                        return Err("连锁事件字段不完整".into());
                    }
                    let idx = number(b, 28)?;
                    let code = canon(d, number(b, 0)?);
                    if live
                        && b[14] != r.player
                        && r.fire.contains(&code)
                        && self.windows > 0
                        && self.fired_at.is_none()
                        && r.fire_at.is_none_or(|n| n == 0 || n == self.windows)
                    {
                        self.fired_at = Some(self.windows);
                    }
                    if b[14] == r.player {
                        self.actions += 1;
                    }
                    if b[14] < 2
                        && r.watch.contains(&code)
                        && let Some(s) = stats.as_deref_mut()
                    {
                        s.by_seat[b[14] as usize].entry(code).or_default().activated += 1;
                    }
                    if r.watch.contains(&code)
                        || (b[14] == r.player && r.counts.iter().any(|c| !c.summon))
                    {
                        self.chain.insert(idx, (code, b[15] as u32, false, b[14]));
                    }
                }
                MSG_CHAIN_DISABLED | MSG_CHAIN_NEGATED => {
                    if let Some(x) = b.first().and_then(|i| self.chain.get_mut(&u32::from(*i))) {
                        if !x.2
                            && x.3 < 2
                            && r.watch.contains(&x.0)
                            && let Some(s) = stats.as_deref_mut()
                        {
                            s.by_seat[x.3 as usize].entry(x.0).or_default().negated += 1;
                        }
                        x.2 = true;
                    }
                }
                MSG_CHAIN_SOLVED => {
                    if let Some((code, loc, false, seat)) =
                        b.first().and_then(|i| self.chain.remove(&u32::from(*i)))
                    {
                        if seat == r.player {
                            self.add(r, code, loc, false);
                        }
                        if seat < 2
                            && r.watch.contains(&code)
                            && let Some(s) = stats.as_deref_mut()
                        {
                            s.by_seat[seat as usize].entry(code).or_default().resolved += 1;
                        }
                    }
                }
                MSG_CHAIN_END => {
                    self.chain.clear();
                    self.material = 0;
                }
                _ => (),
            }
        }
        if r.max_actions.is_some_and(|n| self.actions > n) {
            violation = Some("max_actions");
        }
        Ok(violation)
    }
    fn check(&self, r: &Rules, s: &State) -> Option<&'static str> {
        let d = s.engine();
        if !r.guard.is_empty()
            && matches!(d.core.units.front(),Some(Unit::SelectChain(q))
            if q.playerid!=r.player && !d.core.select_chains.is_empty())
            && !r.guard_holds(d, self.summons, None)
        {
            return Some("guard");
        }
        if s.prompt().is_some() {
            return None;
        }
        if !r.fire.is_empty() && self.fired_at.is_none() {
            return Some("fire_missing");
        }
        if r.summons
            .last_key_value()
            .is_some_and(|(i, _)| *i > self.summons)
        {
            return Some("summon_missing");
        }
        for (i, need) in r.counts.iter().enumerate() {
            if self.achieved[i] < need.min {
                return Some(if need.summon { "summon_min" } else { "resolve" });
            }
        }
        let required: Vec<_> = r
            .target
            .iter()
            .filter(|c| self.fired_at.is_none() || !r.fire_spare.contains(&c.code))
            .copied()
            .collect();
        if !present(d, r.player, &required) {
            return Some("target");
        }
        if r.target_exact {
            let p = &d.player[r.player as usize];
            let total = p
                .list_mzone
                .iter()
                .chain(p.list_szone.iter())
                .flatten()
                .count();
            // 允许牺牲某个目标不代表能拿另一目标的重复副本来顶替它。
            let allowed: Vec<_> = r
                .target
                .iter()
                .filter(|c| c.zones & LOCATION_ONFIELD != 0)
                .map(|c| CardAt {
                    zones: c.zones & LOCATION_ONFIELD,
                    ..*c
                })
                .collect();
            if matched(d, r.player, &allowed) != total {
                return Some("target_exact");
            }
        }
        None
    }
    // 只让影响后续判定的历史进入判等键。观察统计不改变去重。
    pub(in crate::search) fn key(&self, r: &Rules) -> Result<Vec<u8>> {
        let mut x = self.clone();
        if r.max_summons.is_none() {
            let last = r
                .summons
                .keys()
                .copied()
                .chain(r.guard.iter().map(|g| g.start))
                .max()
                .unwrap_or(0);
            x.summons = x.summons.min(last);
        }
        if r.dominance || (r.max_actions.is_none() && !r.optimize) {
            x.actions = 0
        }
        if r.dominance || (r.max_decisions.is_none() && !r.optimize && r.novelty.is_none()) {
            x.decisions = 0
        }
        x.chain.retain(|_, (code, loc, _, seat)| {
            *seat == r.player
                && r.counts
                    .iter()
                    .any(|c| !c.summon && c.card.code == *code && c.card.zones & *loc != 0)
        });
        Ok(serde_json::to_vec(&x)?)
    }
    /// 较长路径不能覆盖一条预算更充足的路径。互有优劣时两条都展开。
    pub(in crate::search) fn covers(&self, new: &Self, r: &Rules) -> bool {
        !r.dominance
            || ((r.max_actions.is_none() && !r.optimize || self.actions <= new.actions)
                && (r.max_decisions.is_none() && !r.optimize && r.novelty.is_none()
                    || self.decisions <= new.decisions))
    }
    pub(in crate::search) fn size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.achieved.capacity() * 4
            + self.chain.len().div_ceil(6) * 208
    }
    pub(in crate::search) fn read_at(
        db: &Connection,
        id: NodeId,
        ram: Option<&Memory>,
    ) -> Result<Arc<Self>> {
        if let Some(line) = ram.and_then(|m| m.history(id)) {
            return Ok(line);
        }
        Ok(Arc::new(Self::read(db, id)?))
    }
    pub(in crate::search) fn read(db: &Connection, id: NodeId) -> Result<Self> {
        let bytes: Vec<u8> = db
            .prepare_cached("SELECT body FROM line_state WHERE node=?1")?
            .query_row([id], |r| r.get(0))?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    pub(in crate::search) fn write(&self, db: &Connection, id: NodeId) -> Result<()> {
        db.prepare_cached("INSERT INTO line_state VALUES(?1,?2)")?
            .execute(params![id, serde_json::to_vec(self)?])?;
        Ok(())
    }
}

pub(in crate::search) struct Arrival {
    pub line: Line,
    pub cut: Option<&'static str>,
}

pub(in crate::search) fn evaluate(
    db: &Connection,
    stats: &mut Stats,
    s: &State,
    origin: Option<(NodeId, u64)>,
    ram: Option<&Memory>,
) -> Result<Arrival> {
    let r = &stats.rules;
    let d = s.engine();
    let mut current = Line::default();
    let mut cut = None;
    if r.tracks() {
        if let Some((parent, decisions)) = origin {
            current = Arc::unwrap_or_clone(Line::read_at(db, parent, ram)?);
            current.decisions = decisions;
            cut = current.events(
                r,
                d,
                &s.latest().ok_or("缺少回答事件")?.events,
                Some(&mut stats.reductions),
                true,
            )?;
        } else {
            current.achieved = vec![0; r.counts.len()];
            let cp = s.checkpoint();
            cut = cut.or(current.events(r, d, &cp.opening, None, false)?);
            let detailed = !cp.frames.is_empty()
                && (!r.materials.is_empty()
                    || !r.summons.is_empty()
                    || r.counts.iter().any(|c| c.summon)
                    || r.fire_origin.is_some_and(|n| n < s.depth()));
            if detailed {
                // 换根时，召唤当时的素材和合法响应窗口只能从那个时点读取。
                let env = crate::Environment {
                    db: d.db.clone(),
                    scripts: d.scripts.clone(),
                };
                let mut prefix = env.create_with(&cp.world, crate::Mode::Single)?;
                for f in &cp.frames {
                    current.window(r, &prefix);
                    prefix.commit(f.answer.clone())?;
                    if prefix.latest() != Some(f) {
                        return Err("恢复路线约束时的内核消息不一致".into());
                    }
                    cut = cut.or(current.events(r, prefix.engine(), &f.events, None, true)?);
                }
            } else {
                for f in &cp.frames {
                    cut = cut.or(current.events(r, d, &f.events, None, false)?);
                }
            }
        }
    }
    current.window(r, s);
    cut = cut.or_else(|| current.check(r, s));
    if cut.is_none()
        && r.burn_slack < 255
        && let Some(limit) = r
            .burn_limit
            .into_iter()
            .chain(
                stats
                    .focus
                    .as_ref()
                    .map_or(stats.reductions.best, |f| f.best)
                    .filter(|_| r.optimize)
                    .map(|v| v.0),
            )
            .min()
        && r.burned(d) > limit.saturating_add(r.burn_slack)
    {
        cut = Some("burn");
    }
    if cut.is_none()
        && let Some(patience) = r.novelty
    {
        cut = super::novelty::assess(
            db,
            r,
            s,
            &mut current,
            &mut stats.reductions,
            patience,
            (stats.focus.as_ref().map(|f| f.root), ram),
        )?;
    }
    Ok(Arrival { line: current, cut })
}

pub(in crate::search) fn record(
    db: &Connection,
    stats: &mut Stats,
    s: &State,
    id: NodeId,
    arrival: Arrival,
    ram: Option<&Memory>,
) -> Result<()> {
    let actions = arrival.line.actions;
    let decisions = arrival.line.decisions;
    if stats.rules.tracks() {
        if let Some(m) = ram {
            m.remember_line(id, arrival.line);
        } else {
            arrival.line.write(db, id)?;
        }
    }
    if let Some(why) = arrival.cut {
        mark_cut(db, stats, id, why, ram)?;
    } else if s.prompt().is_none() && stats.rules.optimize {
        let cost = (stats.rules.burned(s.engine()), actions, decisions, id);
        Op::Rank(id, cost.0, cost.1, cost.2).submit(db, ram)?;
        if stats.reductions.best.is_none_or(|b| cost < b) {
            stats.reductions.best = Some(cost);
        }
        if let Some(f) = &mut stats.focus
            && f.best.is_none_or(|b| cost < b)
        {
            f.best = Some(cost);
        }
    }
    Ok(())
}

pub(in crate::search) fn mark_cut(
    db: &Connection,
    stats: &mut Stats,
    id: NodeId,
    why: &str,
    ram: Option<&Memory>,
) -> Result<()> {
    Op::Excluded(id, why.to_owned()).submit(db, ram)?;
    *stats.reductions.cuts.entry(why.to_owned()).or_default() += 1;
    stats.reductions.cut_nodes += 1;
    Ok(())
}
