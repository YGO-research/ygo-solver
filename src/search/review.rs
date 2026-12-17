//! 离线核对快速约简的真实入口。逐个执行被省略的回答，核查落地与菜单，
//! 保留差异样本。这个命令只读，不能给未展开的未来效果提供判等证明。
use super::{
    Environment, Reader, Result, Scene, focus, graph,
    rules::{combos, equivalence::Alias},
    store,
};
use crate::{Answer, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default, Deserialize)]
struct Detail {
    #[serde(default)]
    aliases: Vec<Alias>,
    fusion: Option<Value>,
}

#[derive(Default, serde::Serialize)]
struct Counts {
    checked: u64,
    different: u64,
    unverified: u64,
}

#[derive(Default)]
pub struct Review {
    link_nodes: u64,
    link_answers: u64,
    groups: BTreeMap<String, Counts>,
    excluded: BTreeMap<String, u64>,
    cases: Vec<Value>,
    samples: Vec<Value>,
    checked: u64,
    different: u64,
    unverified: u64,
}

fn compare_places(a: &State, b: &State) -> Result<bool> {
    if a.stop() != b.stop() || a.prompt() != b.prompt() {
        return Ok(false);
    }
    let projection = |s: &State| -> Result<Vec<u8>> {
        let Some(Answer::Places(z)) = s.latest().map(|f| &f.answer) else {
            return Err("缺少格位响应".into());
        };
        let [at] = z.as_slice() else {
            return Err("格位数量不匹配".into());
        };
        let mut key = vec![1, at.seat, at.location];
        if s.prompt().is_some() {
            graph::policy::append_landing(&mut key, s)?;
        } else {
            let mut v = Scene::read(s.engine());
            for c in &mut v.cards {
                if c[0] == at.seat as u32
                    && c[1] == at.location as u32
                    && c[2] == at.sequence as u32
                {
                    c[2] = u32::MAX;
                }
            }
            key.extend(serde_json::to_vec(&v)?);
        }
        Ok(key)
    };
    Ok(projection(a)? == projection(b)?)
}
/// 反向执行第二次盖放，逐个走过放行窗口，核对两条路线的实体、资源和可选动作。
fn independent(mut state: State, other: &State, actor: u8) -> Result<bool> {
    use ygo_core::constants::LOCATION_SZONE;
    let spot = state.answers()?.find(|a| {
        matches!(a,Answer::Places(z) if z.len()==1 && z[0].seat==actor
        && z[0].location as u32==LOCATION_SZONE && z[0].sequence<5)
    });
    let Some(spot) = spot else { return Ok(false) };
    state.commit(spot)?;
    let mut passes = Vec::new();
    for _ in 0..6 {
        if !super::pool::empty_chain(&state) {
            break;
        }
        passes.push(state.prompt().ok_or("盖放缺少连锁窗口")?.seat);
        state.commit(Answer::Pass)?;
    }
    let mut prior = other
        .recent()
        .take_while(|f| matches!(f.answer, Answer::Pass))
        .map(|f| f.prompt.seat)
        .collect::<Vec<_>>();
    prior.reverse();
    if passes != prior
        || !state
            .prompt()
            .is_some_and(|q| q.kind == "SelectIdleCmd" && q.seat == actor)
        || !other
            .prompt()
            .is_some_and(|q| q.kind == "SelectIdleCmd" && q.seat == actor)
    {
        return Ok(false);
    }
    let snapshot = |s: &State| -> Result<_> {
        let d = s.engine();
        let mut board = Scene::read(d);
        for c in &mut board.cards {
            if c[0] == actor as u32 && c[1] == LOCATION_SZONE && c[2] < 5 {
                c[2] = 0;
            }
        }
        board.cards.sort_unstable();
        let mut slots = d.player[actor as usize]
            .list_szone
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        slots.sort_unstable();
        let mut menu = vec![];
        for mut a in s.answers()? {
            if let Answer::Command {
                source: Some(c), ..
            } = &mut a
                && c.controller == actor
                && c.location as u32 == LOCATION_SZONE
                && c.sequence < 5
            {
                c.sequence = 0;
            }
            menu.push(serde_json::to_vec(&a)?);
        }
        menu.sort_unstable();
        Ok((board, slots, menu))
    };
    let (a, b) = (state.engine(), other.engine());
    Ok(a.random_state() == b.random_state()
        && a.core.summon_count == b.core.summon_count
        && a.core.effect_count_code == b.core.effect_count_code
        && a.core.effect_count_code_duel == b.core.effect_count_code_duel
        && a.core.effect_count_code_chain == b.core.effect_count_code_chain
        && a.player.iter().zip(&b.player).all(|(x, y)| {
            x.list_main == y.list_main
                && x.list_extra == y.list_extra
                && x.list_hand == y.list_hand
                && x.list_grave == y.list_grave
                && x.list_remove == y.list_remove
                && x.list_mzone == y.list_mzone
                && x.disabled_location == y.disabled_location
        })
        && snapshot(&state)? == snapshot(other)?)
}
/// 攻守约简只允许进入场地的这张怪兽改变正面表示。其他卡、随机流、牌库和
/// 下一步能提交的实际选项仍须相同。只用于离线核对。
fn compare_position(parent: &State, a: &State, b: &State) -> Result<Option<bool>> {
    use ygo_core::{
        constants::{LOCATION_MZONE, POS_FACEUP},
        units::Unit,
    };
    let Some(Unit::MoveToField(m)) = parent.engine().core.units.get(1) else {
        return Ok(None);
    };
    let menu = |s: &State| {
        s.prompt()
            .map(|p| (p.kind.clone(), p.seat, p.in_effect, p.sum_target))
    };
    if a.stop() != b.stop()
        || menu(a) != menu(b)
        || a.engine().random_state() != b.engine().random_state()
        || a.engine()
            .player
            .iter()
            .zip(&b.engine().player)
            .any(|(x, y)| x.list_main != y.list_main || x.list_extra != y.list_extra)
    {
        return Ok(Some(false));
    }
    let board = |s: &State| {
        let moving = &s.engine().card(m.target).current;
        let mut view = Scene::read(s.engine());
        if moving.location as u32 == LOCATION_MZONE
            && moving.position & POS_FACEUP != 0
            && let Some(card) = view.cards.iter_mut().find(|c| {
                c[0] == moving.controler as u32 && c[1] == LOCATION_MZONE && c[2] == moving.sequence
            })
        {
            card[3] = POS_FACEUP;
        }
        view
    };
    if board(a) != board(b) {
        return Ok(Some(false));
    }
    if a.prompt() == b.prompt() {
        return Ok(Some(true));
    }
    let normalize = |mut answer: Answer| {
        let adjust = |e: &mut crate::Entity| {
            if e.id == m.target.0
                && e.location as u32 == LOCATION_MZONE
                && e.position & POS_FACEUP != 0
            {
                e.position = POS_FACEUP;
            }
        };
        match &mut answer {
            Answer::Command {
                source: Some(c), ..
            }
            | Answer::Chain { source: c, .. }
            | Answer::Toggle { card: c, .. } => adjust(c),
            Answer::Cards { cards, .. } => cards.iter_mut().for_each(adjust),
            _ => {}
        }
        answer
    };
    Ok(Some(
        a.answers()?.map(normalize).eq(b.answers()?.map(normalize)),
    ))
}
fn check(db: &rusqlite::Connection, root: &State, s: &State, a: &Alias) -> Result<Option<bool>> {
    let Some(raw) = a.index else {
        return Ok(None);
    };
    let action = s.action(raw)?;
    if action.answer() != &a.answer {
        return Ok(Some(false));
    }
    let next = s.fork_one(&action)?;
    if a.reason == "independent_set" {
        let reference =
            store::reconstruct(db, root, a.target.ok_or("交换盖放缺少目标")?, &mut ())?.0;
        return Ok(Some(independent(
            next,
            &reference,
            s.prompt().ok_or("盖放缺少上一步提示")?.seat,
        )?));
    }
    if a.reason == "material_return" {
        let expected = store::reconstruct(db, root, a.target.ok_or("退选缺少入口")?, &mut ())?.0;
        return Ok(Some(
            next.prompt() == expected.prompt()
                && next.answers()?.eq(expected.answers()?)
                && (next.engine().same_selection_body(expected.engine())
                    || graph::selection_matches(&next, &expected)),
        ));
    }
    let Some(index) = a.representative else {
        return Ok(None);
    };
    let other = s.fork_one(&s.action(index)?)?;
    if a.reason == "position" {
        return compare_position(s, &next, &other);
    }
    if matches!(a.reason.as_str(), "ordinary_row" | "equivalent_zone") {
        return Ok(Some(compare_places(&next, &other)?));
    }
    let same = next.prompt().map(|p| (&p.kind, p.seat))
        == other.prompt().map(|p| (&p.kind, p.seat))
        && next.stop() == other.stop()
        && next.engine().random_state() == other.engine().random_state()
        && next
            .engine()
            .player
            .iter()
            .zip(&other.engine().player)
            .all(|(x, y)| x.list_main == y.list_main);
    let board = |s: &State| {
        let mut v = Scene::read(s.engine());
        for c in &mut v.cards {
            if c[1] == ygo_core::constants::LOCATION_HAND {
                c[2] = 0;
            }
        }
        v.cards.sort_unstable();
        v
    };
    Ok(Some(same && board(&next) == board(&other)))
}
impl Review {
    fn record(
        &mut self,
        key: &str,
        outcome: Option<bool>,
        case: &str,
        parent: i64,
        raw: Option<usize>,
    ) {
        let c = self.groups.entry(key.to_owned()).or_default();
        if let Some(ok) = outcome {
            self.checked += 1;
            c.checked += 1;
            if ok {
                return;
            }
            self.different += 1;
            c.different += 1;
        } else {
            self.unverified += 1;
            c.unverified += 1;
        }
        if self.samples.len() < 24 {
            self.samples.push(
                json!({"case":case,"parent":parent,"index":raw,"reason":key,"matched":outcome}),
            );
        }
    }
    /// 从每个真实入口独立重建两份局面，检查整个下一步菜单。已证后续仅要求
    /// 本回合观察结果相同。选材回返还要核对脚本位置、循环前缀和实体状态。
    fn compare_link(
        &mut self,
        case: &str,
        reason: &str,
        id: i64,
        source: &State,
        target: &State,
    ) -> Result<()> {
        self.link_nodes += 1;
        let typed = reason != "verified";
        let a = source.engine();
        let b = target.engine();
        let view = Scene::read(a);
        let marker_ok = if typed {
            use ygo_core::scope::MaterialProgress;
            a.material_wait().is_some_and(|(wait, prefix)| {
                let label = match wait.progress {
                    MaterialProgress::Xyz { .. } => "xyz_return",
                    MaterialProgress::Link { .. } => "link_return",
                    MaterialProgress::Synchro { .. } => "synchro_return",
                    MaterialProgress::Fusion { .. } => "fusion_return",
                };
                reason == label && b.material_wait() == Some((wait, prefix))
            }) && source.board() == target.board()
        } else {
            true
        };
        if !marker_ok
            || source.prompt() != target.prompt()
            || a.random_state() != b.random_state()
            || view != Scene::read(b)
            || !source.answers()?.eq(target.answers()?)
        {
            self.record(reason, Some(false), case, id, None);
            return Ok(());
        }
        let mut compared = 0;
        for (slot, answer) in source.answers()?.enumerate() {
            let mut left = source.snapshot();
            let mut right = target.snapshot();
            let l = store::simulate(&mut left, answer.clone(), &view)?;
            let r = store::simulate(&mut right, answer, &view)?;
            let same = left.latest() == right.latest()
                && left.stop() == right.stop()
                && left.prompt() == right.prompt()
                && l.view == r.view
                && l.changes.entries == r.changes.entries
                && left.engine().random_state() == right.engine().random_state()
                && (!typed || left.board() == right.board());
            self.record(reason, Some(same), case, id, Some(slot));
            compared += 1;
        }
        if compared == 0 {
            self.record(reason, Some(false), case, id, None);
        }
        self.link_answers += compared;
        Ok(())
    }

    pub fn read(&mut self, env: &Environment, reader: &Reader, case: &str) -> Result<()> {
        let db = reader.connection();
        let tx = db.unchecked_transaction()?;
        let p = store::progress(&tx)?;
        let root = store::root(&tx, env)?;
        let start = (self.checked, self.different, self.unverified);
        {
            let mut q=tx.prepare(&focus::sql(&tx,"SELECT o.parent,o.detail FROM omitted o JOIN nodes n ON n.id=o.parent ORDER BY o.parent")?)?;
            let mut rows = q.query([])?;
            while let Some(row) = rows.next()? {
                let id = row.get(0)?;
                let info: Detail = serde_json::from_slice(&row.get::<_, Vec<u8>>(1)?)?;
                let mut state = None;
                if let Some(plan) = info.fusion.as_ref()
                    && plan["covered_prefixes"].as_u64().unwrap_or(0) > 0
                {
                    let s = store::reconstruct(&tx, &root, id, &mut ())?.0;
                    self.record(
                        "covered_prefixes",
                        combos::verify_covered(&s, plan),
                        case,
                        id,
                        None,
                    );
                    state = Some(s);
                }
                for a in &info.aliases {
                    let auto_position =
                        a.reason == "position" && p.total.rules.positions == super::Positions::Auto;
                    if !auto_position
                        && !matches!(
                            a.reason.as_str(),
                            "material_return"
                                | "ordinary_row"
                                | "equivalent_zone"
                                | "independent_set"
                                | "material_copy"
                                | "same_code"
                                | "same_subset"
                        )
                    {
                        *self.excluded.entry(a.reason.clone()).or_default() += 1;
                        continue;
                    }
                    if state.is_none() {
                        state = Some(store::reconstruct(&tx, &root, id, &mut ())?.0);
                    }
                    let outcome = check(&tx, &root, state.as_ref().unwrap(), a)?;
                    self.record(&a.reason, outcome, case, id, a.index);
                }
            }
        }
        if p.total.graph.as_ref().is_some_and(|g| {
            g.verified + g.xyz_returns + g.link_returns + g.synchro_returns + g.fusion_returns > 0
        }) {
            let mut stmt=tx.prepare(&focus::sql(&tx,
                "SELECT r.node,r.target,r.reason FROM redirects r JOIN nodes n ON n.id=r.node
                WHERE r.reason IN ('verified','xyz_return','synchro_return','link_return','fusion_return') ORDER BY r.node")?)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if super::os::cancelled() {
                    return Err("合流核对已中断".into());
                }
                let id = row.get(0)?;
                let target = row.get(1)?;
                let reason = row.get::<_, String>(2)?;
                let a = store::reconstruct(&tx, &root, id, &mut ())?.0;
                let b = store::reconstruct(&tx, &root, target, &mut ())?.0;
                self.compare_link(case, &reason, id, &a, &b)?;
            }
        }
        tx.commit()?;
        self.cases.push(json!({"case":case,"checked":self.checked-start.0,"different":self.different-start.1,"unverified":self.unverified-start.2}));
        Ok(())
    }
    pub fn report(self) -> Value {
        json!({"link_nodes":self.link_nodes,"link_answers":self.link_answers,"checked":self.checked,"different":self.different,"unverified":self.unverified,"groups":self.groups,"excluded":self.excluded,"cases":self.cases,"samples":self.samples})
    }
}
