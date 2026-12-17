use super::memory::{Memory, secondary::Op};
use super::rules::{
    Reductions, Rules,
    filter::{Filter, Verdict},
};
use crate::{
    Answer,
    actions::wide::{Draw, Wide},
    state::guarded,
};
use crate::{Result, State};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// 游标和已预取答案一起入库。停在第一个答案时，不能丢掉它或把它判成唯一答案。
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Page {
    pub emitted: usize,
    wide: Option<Wide>,
    exhausted: bool,
    buffer: VecDeque<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filter: Option<Box<Filter>>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    indices: VecDeque<Option<usize>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    excluded_by_action: BTreeMap<String, BTreeMap<String, u64>>,
}
impl Page {
    pub(super) fn from_cursor(bytes: Option<&[u8]>, emitted: usize) -> super::Result<Self> {
        let page = match bytes {
            Some(data) => serde_json::from_slice::<Self>(data)?,
            None => Self::default(),
        };
        if page.emitted != emitted || page.complete() {
            return Err("待办游标和已展开的分支数不匹配".into());
        }
        Ok(page)
    }

    pub fn drained(&self) -> bool {
        self.exhausted
    }
    pub fn expensive(&self) -> bool {
        self.wide.is_some() || self.filter.as_ref().is_some_and(|f| f.combos.is_some())
    }
    pub fn complete(&self) -> bool {
        self.exhausted && self.buffer.is_empty()
    }
    pub fn ready(&self) -> bool {
        self.buffer.len() > 1 || self.exhausted && !self.buffer.is_empty()
    }
    pub fn first(&self) -> Option<&Answer> {
        self.buffer.front()
    }
    pub fn unique(&self) -> bool {
        self.exhausted && self.emitted == 0 && self.buffer.len() == 1
    }
    pub fn charges_decision(&self, r: &Rules) -> bool {
        !self.unique()
            || (r.original_depth
                && self.filter.as_ref().is_some_and(|f| {
                    f.scanned > 1 || f.truncated.is_some() || f.removed.contains_key("zone_set")
                }))
    }
    pub fn minimum_width(&self) -> usize {
        self.emitted + self.buffer.len()
    }
    pub fn accept(&mut self) {
        self.buffer.pop_front().expect("先执行再推进游标");
        self.indices.pop_front();
        self.emitted += 1;
    }
    pub fn raw_slot(&self) -> Option<usize> {
        self.indices.front().copied().unwrap_or(Some(self.emitted))
    }
    pub fn raw_slots(&self) -> impl Iterator<Item = Option<usize>> + '_ {
        (0..self.buffer.len()).map(|i| {
            self.indices
                .get(i)
                .copied()
                .unwrap_or(Some(self.emitted + i))
        })
    }
    pub fn answers(&self) -> impl Iterator<Item = &Answer> {
        self.buffer.iter()
    }
    pub fn has_probe(&self, a: &Answer) -> bool {
        self.filter
            .as_ref()
            .and_then(|f| f.combos.as_ref())
            .is_some_and(|plan| plan.ready.iter().any(|p| p.answer == *a))
    }
    pub fn take_probe(&mut self, a: &Answer) -> Option<super::rules::combos::Probe> {
        let probes = &mut self.filter.as_mut()?.combos.as_mut()?.ready;
        let index = probes.iter().position(|p| p.answer == *a)?;
        Some(probes.swap_remove(index))
    }
    pub fn representative(&self, raw: usize) -> Option<usize> {
        self.filter
            .as_ref()?
            .groups
            .as_ref()?
            .aliases
            .iter()
            .find(|a| a.index == Some(raw))?
            .representative
    }
    pub fn alternative(&self, raw: usize, answer: &Answer) -> bool {
        self.filter.as_ref().is_some_and(|f| {
            f.combos.as_ref().is_some_and(|p| p.omitted(answer))
                || f.groups.as_ref().is_some_and(|g| {
                    g.aliases
                        .iter()
                        .any(|a| a.index == Some(raw) && a.answer == *answer)
                })
        })
    }
    pub fn report(&self) -> serde_json::Value {
        self.filter.as_ref().map_or(serde_json::Value::Null, |f| {
            let mut detail = serde_json::json!({
                "scanned":f.scanned,"excluded":f.removed,"truncated":f.truncated,"offered":f.offered
            });
            if !self.excluded_by_action.is_empty() {
                detail["excluded_by_action"] = serde_json::json!(&self.excluded_by_action);
            }
            if let Some(plan) = &f.combos {
                detail["fusion"] = plan.summary();
            }
            if let Some(g) = &f.groups
                && !g.aliases.is_empty()
            {
                detail["aliases"] = serde_json::json!(g.aliases);
            }
            detail
        })
    }
    pub fn account(&self, db: &Connection, parent: i64, out: &mut Reductions) -> super::Result<()> {
        self.account_at(db, parent, out, None)
    }
    pub fn account_at(
        &self,
        db: &Connection,
        parent: i64,
        out: &mut Reductions,
        ram: Option<&Memory>,
    ) -> super::Result<()> {
        let Some(f) = &self.filter else { return Ok(()) };
        let _span = super::profile::span("menu_account");
        if let Some(plan) = &f.combos {
            let (combinations, reorders, probes) = plan.savings();
            out.fusion_combinations += combinations;
            out.fusion_reorders += reorders;
            out.fusion_prefix_probes += probes;
            out.covered_prefixes += plan.skipped;
        }
        if let Some(groups) = &f.groups {
            for alias in &groups.aliases {
                if let (Some(raw), Some(target)) = (alias.index, alias.target)
                    && let Some(steps) = if alias.reason == "material_return" {
                        Some(1)
                    } else {
                        groups
                            .paired
                            .iter()
                            .find(|v| v.target == target)
                            .map(|v| v.steps)
                    }
                {
                    let inserted = if let Some(mem) = ram {
                        if mem.expanded(db, parent, raw)? {
                            continue;
                        }
                        Op::Link(parent, raw, target, steps).submit(db, ram)?;
                        1
                    } else {
                        db.prepare_cached(
                            "INSERT INTO shortcuts SELECT ?1,?2,?3,?4
                        WHERE NOT EXISTS(SELECT 1 FROM nodes WHERE parent=?1 AND slot=?5)",
                        )?
                        .execute(params![
                            parent,
                            raw,
                            target,
                            steps,
                            super::focus::EXTRA + raw as i64
                        ])?
                    };
                    if inserted != 0 {
                        if alias.reason == "material_return" {
                            out.material_returns += 1;
                        } else {
                            out.independent_steps += u64::from(steps);
                        }
                    }
                }
            }
        }
        for (k, n) in &f.removed {
            if k != "prefetched" {
                let total = out.filters.entry(k.clone()).or_default();
                *total = total.saturating_add(*n);
            }
        }
        for &code in &f.offered {
            out.by_seat[f.actor as usize]
                .entry(code)
                .or_default()
                .offered += 1;
        }
        if let Some(reason) = &f.truncated {
            *out.truncated.entry(reason.clone()).or_default() += 1;
        }
        if !f.removed.is_empty() || f.truncated.is_some() {
            Op::Omit(parent, serde_json::to_vec(&self.report())?).submit(db, ram)?;
        }
        Ok(())
    }
    pub fn fill(
        &mut self,
        s: &State,
        limit: usize,
        rules: &Rules,
        db: &Connection,
        id: i64,
    ) -> Result<()> {
        self.fill_at(s, limit, rules, db, id, (None, None))
    }
    pub fn fill_at(
        &mut self,
        s: &State,
        limit: usize,
        rules: &Rules,
        db: &Connection,
        id: i64,
        (ram, preview): (Option<&Memory>, Option<super::pool::Preview>),
    ) -> Result<()> {
        if self.exhausted || self.buffer.len() >= limit {
            return Ok(());
        }
        let _span = super::profile::span("generate_actions");
        if rules.filters() {
            if self.filter.is_none() && rules.local_choices {
                let combos = guarded(|| {
                    super::rules::combos::prepare(s, rules, db, id, ram, preview)
                        .map_err(|e| e.to_string())
                })?;
                let mut groups = super::rules::equivalence::Groups::new(s, rules);
                if let Some(plan) = &combos
                    && rules.extended_equivalence
                    && !rules.tracks()
                    && rules.burn_limit.is_none()
                    && id != 0
                {
                    if let Some(g) = &mut groups {
                        g.toggle_copies = false;
                    }
                    if let Some(card) = plan.reversible(s) {
                        let prev = super::memory::secondary::parent(db, ram, id)
                            .map_err(|e| e.to_string())?
                            .0;
                        // 如果从退选窗口本身接管，外部祖先不在当前子图。
                        // 已有捷径由切根逻辑还原，尚未封口的菜单直接执行原退选。
                        let inside=ram.is_some_and(|m|m.contains(prev)) || db.prepare_cached(
                            "SELECT NOT EXISTS(SELECT 1 FROM active_nodes) OR EXISTS(SELECT 1 FROM active_nodes WHERE node=?1) OR EXISTS(SELECT 1 FROM shortcuts WHERE parent=?2)"
                        ).and_then(|mut q|q.query_row(params![prev,id],|r|r.get::<_,bool>(0))).map_err(|e|e.to_string())?;
                        if inside {
                            groups.get_or_insert_with(Default::default).undo = Some((card, prev));
                        }
                    }
                }
                let paired = super::rules::independent::options(s, rules, db, id, limit > 2, ram)
                    .map_err(|e| e.to_string())?;
                if !paired.is_empty() {
                    groups.get_or_insert_with(Default::default).paired = paired;
                }
                if combos.is_some() || groups.is_some() {
                    let f = self.filter.get_or_insert_with(Box::default);
                    f.combos = combos.map(Box::new);
                    f.groups = groups.map(Box::new);
                }
            }
            if self.filter.as_ref().is_none_or(|f| !f.active())
                && (rules.max_summons.is_some()
                    || rules.max_actions.is_some()
                    || !rules.fire.is_empty())
                && s.prompt().is_some_and(|p| {
                    matches!(
                        p.kind.as_str(),
                        "SelectIdleCmd" | "SelectBattleCmd" | "SelectChain"
                    )
                })
            {
                let line =
                    super::rules::line::Line::read_at(db, id, ram).map_err(|e| e.to_string())?;
                let f = self.filter.get_or_insert_with(Box::default);
                f.summons_spent = rules.max_summons.is_some_and(|limit| line.summons >= limit);
                f.actions_spent = rules.max_actions.is_some_and(|limit| line.actions >= limit);
                f.fired = line.fired_at.is_some();
                f.windows = line.windows;
            }
            if id == 0 {
                self.filter.get_or_insert_with(Box::default).at_root = true;
            }
            return guarded(|| self.filtered(s, limit, rules));
        }
        guarded(|| {
            if self.wide.is_none() && self.emitted == 0 && self.buffer.is_empty() {
                self.wide = Wide::new(s.engine())?;
            }
            if let Some(g) = &mut self.wide {
                // 枚举和排除不可行前缀也有配额。即使一条边也没有产生，仍可主动让出。
                let mut work = 2048;
                while self.buffer.len() < limit {
                    match g.pull(s.engine(), &mut work) {
                        Draw::Answer(a) => self.buffer.push_back(a),
                        Draw::Exhausted => {
                            self.exhausted = true;
                            break;
                        }
                        Draw::Pending => break,
                    }
                }
            } else {
                let mut it = s.answers()?.skip(self.minimum_width());
                while self.buffer.len() < limit {
                    match it.next() {
                        Some(a) => self.buffer.push_back(a),
                        None => {
                            self.exhausted = true;
                            break;
                        }
                    }
                }
            }
            if self.exhausted && self.minimum_width() == 0 {
                return Err("内核正在等待，但该提示没有有效回答".into());
            }
            Ok(())
        })
    }

    fn filtered(&mut self, s: &State, limit: usize, r: &Rules) -> Result<()> {
        let f = self.filter.get_or_insert_with(Box::default);
        let mut count_exclusion = |answer: &Answer, reason: &str, n: u64| {
            if super::profile::enabled() && reason != "prefetched" && n != 0 {
                let kind = super::choices::action_name(answer);
                let count = self
                    .excluded_by_action
                    .entry(kind.into())
                    .or_default()
                    .entry(reason.into())
                    .or_default();
                *count = count.saturating_add(n);
            }
        };
        if !f.active() {
            self.wide = Wide::new(s.engine())?;
            f.prepare(s, r);
            if r.canonical_zones
                && let Some(wide) = self.wide.as_mut()
            {
                f.field = wide.place_sets(s.engine());
            }
        }
        let mut small = if self.wide.is_none() {
            Some(s.answers()?.skip(f.scanned))
        } else {
            None
        };
        let mut fuel = 2048usize;
        while self.buffer.len() < limit && fuel > 0 {
            let (raw, a, early) = if let Some((raw, a)) = f.preferred() {
                fuel -= 1;
                (raw, a, true)
            } else {
                let item = if let Some(wide) = &mut self.wide {
                    wide.pull(s.engine(), &mut fuel)
                } else {
                    fuel -= 1;
                    small
                        .as_mut()
                        .and_then(Iterator::next)
                        .map_or(Draw::Exhausted, Draw::Answer)
                };
                match item {
                    Draw::Exhausted => {
                        self.exhausted = true;
                        break;
                    }
                    Draw::Pending => break,
                    Draw::Answer(a) => {
                        let k = f.scanned;
                        f.scanned += 1;
                        (f.original_slot(k, &a), a, false)
                    }
                }
            };
            match f.assess(s, &a, r, early, raw) {
                Verdict::Keep => {
                    if f.field.is_some()
                        && let Answer::Places(z) = &a
                    {
                        let omitted = (1..=z.len() as u64)
                            .fold(1u64, u64::saturating_mul)
                            .saturating_sub(1);
                        let n = f.removed.entry("zone_set".to_owned()).or_default();
                        *n = n.saturating_add(omitted);
                        count_exclusion(&a, "zone_set", omitted);
                    }
                    self.buffer.push_back(a);
                    self.indices
                        .push_back(raw.filter(|&n| i64::try_from(n).is_ok()));
                }
                Verdict::Remove(reason) => {
                    *f.removed.entry(reason.to_string()).or_default() += 1;
                    count_exclusion(&a, reason, 1);
                }
                Verdict::Truncate(reason) => {
                    f.truncated = Some(reason.to_string());
                    self.exhausted = true;
                    break;
                }
            }
        }
        if self.exhausted
            && self.emitted == 0
            && self.buffer.is_empty()
            && f.removed.is_empty()
            && f.truncated.is_none()
        {
            return Err("内核正在等待，但该提示没有有效回答".into());
        }
        Ok(())
    }
}
