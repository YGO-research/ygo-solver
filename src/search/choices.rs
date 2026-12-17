//! 离线分析已提交记录。提示的宽度按父节点计，回答按出边计。
//! 可见场面相同、同名候选、共用后继是三个不同信号，都不参与搜索判等。
use super::{
    Result,
    profile::{self, Durations},
    rules, store,
};
use crate::{Answer, Entity, Frame};
use rusqlite::{Connection, Rows, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeMap};
use ygo_core::constants::*;

pub(super) fn action_name(a: &Answer) -> &'static str {
    use Answer::*;
    match a {
        Command { command, .. } => rules::filter::command_name(*command),
        Chain { .. } => "chain",
        Pass => "pass",
        YesNo(true) => "yes",
        YesNo(false) => "no",
        Option { .. } => "option",
        Cards { cards, .. } => match cards.len() {
            0 => "pick-none",
            1 => "pick-one",
            _ => "pick-many",
        },
        Codes { codes, .. } => {
            if codes.len() == 1 {
                "code-one"
            } else {
                "code-set"
            }
        }
        Toggle { remove: false, .. } => "select",
        Toggle { remove: true, .. } => "unselect",
        CancelOrFinish => "cancel-or-finish",
        Places(z) => match z.as_slice() {
            [p] if u32::from(p.location) == LOCATION_MZONE && p.sequence >= 5 => {
                "extra-monster-zone"
            }
            [p] if u32::from(p.location) == LOCATION_MZONE => "monster-zone",
            [p] if u32::from(p.location) == LOCATION_SZONE && p.sequence < 5 => "spell-trap-zone",
            [_] => "other-zone",
            _ => "zone-set",
        },
        Position(POS_FACEUP_ATTACK) => "faceup-attack",
        Position(POS_FACEUP_DEFENSE) => "faceup-defense",
        Position(POS_FACEDOWN_DEFENSE) => "facedown-defense",
        Position(POS_FACEDOWN_ATTACK) => "facedown-attack",
        Position(_) => "position",
        Counters(_) => "counters",
        Sort(_) => "sort",
        CancelSort => "cancel-sort",
        Race(_) => "race",
        Attribute(_) => "attribute",
        DeclareCard(_) => "declare-card",
        Hand(_) => "hand-sign",
    }
}

fn entity(a: &Answer) -> Option<&Entity> {
    match a {
        Answer::Command { source, .. } => source.as_ref(),
        Answer::Chain { source, .. } | Answer::Toggle { card: source, .. } => Some(source),
        Answer::Cards { cards, .. } if cards.len() == 1 => cards.first(),
        _ => None,
    }
}
fn hint_name(hint: Option<u32>) -> String {
    use ygo_cards::constants::*;
    match hint {
        Some(HINTMSG_FMATERIAL) => "fusion-material",
        Some(HINTMSG_LMATERIAL) => "link-material",
        Some(HINTMSG_SMATERIAL) => "synchro-material",
        Some(HINTMSG_XMATERIAL) => "xyz-material",
        Some(HINTMSG_REMOVE) => "banish",
        Some(HINTMSG_RELEASE) => "tribute",
        Some(HINTMSG_TOGRAVE) => "send-to-grave",
        Some(HINTMSG_DISCARD) => "discard",
        Some(HINTMSG_ATOHAND) => "add-to-hand",
        Some(HINTMSG_TODECK) => "return-to-deck",
        Some(HINTMSG_SPSUMMON) => "special-summon",
        Some(HINTMSG_DESTROY) => "destroy",
        Some(HINTMSG_TARGET) => "target",
        Some(HINTMSG_SELECT) => "select",
        Some(HINTMSG_SET) => "set",
        Some(HINTMSG_FACEUP) => "faceup",
        Some(HINTMSG_REMOVEXYZ) => "detach-xyz",
        Some(HINTMSG_CONFIRM) => "confirm",
        Some(HINTMSG_NEGATE) => "negate",
        Some(HINTMSG_ATKDEF) => "attack-defense",
        Some(n) => return format!("hint-{n}"),
        None => "unknown",
    }
    .into()
}
type Counts = BTreeMap<String, u64>;
fn count(out: &mut Counts, key: &str, n: u64) {
    let v = out.entry(key.into()).or_default();
    *v = v.saturating_add(n);
}
fn add_counts(out: &mut Counts, from: &Counts) {
    for (k, n) in from {
        count(out, k, *n);
    }
}
fn sum(m: &Counts) -> u64 {
    m.values().copied().fold(0, u64::saturating_add)
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct Omitted {
    excluded: Counts,
    excluded_by_action: BTreeMap<String, Counts>,
    truncated: Option<String>,
}

#[derive(Default, Serialize)]
struct Menus {
    closed: u64,
    single: u64,
    reduced_to_single: u64,
    forks: u64,
    closed_answers: u64,
    extra_answers: u64,
    widths: Counts,
    max_closed_width: u64,
    widest: Value,
    pending: u64,
    blocked: u64,
    partially_expanded: u64,
    partial_answers: u64,
    buffered_answers: u64,
    max_open_lower_bound: u64,
    open_example: Value,
    cut: u64,
    excluded: Counts,
    excluded_without_action: u64,
    truncated_menus: Counts,
}
impl Menus {
    fn record(
        &mut self,
        case: &str,
        row: &rusqlite::Row<'_>,
        o: &Omitted,
        page: Option<&super::page::Page>,
    ) -> Result<()> {
        let id: i64 = row.get(0)?;
        let width: Option<u64> = row.get(3)?;
        let emitted: Option<u64> = row.get(4)?;
        if let Some(w) = width {
            self.closed += 1;
            self.closed_answers += w;
            self.extra_answers += w - 1;
            if w == 1 {
                self.single += 1;
                self.reduced_to_single +=
                    u64::from(o.excluded.values().any(|&n| n > 0) || o.truncated.is_some());
            } else {
                self.forks += 1;
            }
            count(
                &mut self.widths,
                match w {
                    1 => "1",
                    2 => "2",
                    3..=4 => "3-4",
                    5..=8 => "5-8",
                    9..=16 => "9-16",
                    17..=32 => "17-32",
                    _ => "33+",
                },
                1,
            );
            if w > self.max_closed_width {
                self.max_closed_width = w;
                self.widest = json!({"case":case,"parent":id});
            }
        } else if let Some(n) = emitted {
            if row.get::<_, bool>(5)? {
                self.blocked += 1;
            } else {
                self.pending += 1;
            }
            self.partially_expanded += u64::from(n > 0);
            self.partial_answers += n;
            let buffered = page.map_or(0, |p| p.answers().count() as u64);
            self.buffered_answers += buffered;
            let lower = n + buffered;
            if self.open_example.is_null() || lower > self.max_open_lower_bound {
                self.max_open_lower_bound = lower;
                self.open_example = json!({"case":case,"parent":id,"emitted":n,"buffered":buffered,
                    "width_lower_bound":lower,"enumeration_ended":page.is_some_and(|p|p.drained())});
            }
        } else if row.get::<_, bool>(6)? {
            self.cut += 1;
        }
        add_counts(&mut self.excluded, &o.excluded);
        let known = o
            .excluded_by_action
            .values()
            .map(sum)
            .fold(0, u64::saturating_add);
        self.excluded_without_action = self
            .excluded_without_action
            .saturating_add(sum(&o.excluded).saturating_sub(known));
        if let Some(t) = &o.truncated {
            count(&mut self.truncated_menus, t, 1);
        }
        Ok(())
    }
}

// 与节点号同步顺序读，只驻留一个已提交批次。中途关闭计时的轮次保留空洞。
#[derive(Default)]
pub(super) struct Timings {
    first: i64,
    run: u64,
    data: Vec<u8>,
    exhausted: bool,
    samples: BTreeMap<u64, u64>,
}
#[derive(Clone, Copy)]
pub(super) struct Cost {
    pub simulate: u64,
    pub publish: u64,
}
impl Timings {
    pub fn get(&mut self, rows: &mut Rows<'_>, id: i64) -> Result<Option<Cost>> {
        while !self.exhausted && id >= self.first + (self.data.len() / 16) as i64 {
            let Some(row) = rows.next()? else {
                self.exhausted = true;
                return Ok(None);
            };
            let start = row.get(0)?;
            if start < self.first + (self.data.len() / 16) as i64 {
                return Err("计时区间重叠".into());
            }
            self.first = start;
            self.run = row.get(1)?;
            self.data = row.get(2)?;
            if self.data.is_empty() || !self.data.len().is_multiple_of(16) {
                return Err("计时记录长度错误".into());
            }
        }
        if self.exhausted || id < self.first {
            return Ok(None);
        }
        let i = (id - self.first) as usize * 16;
        *self.samples.entry(self.run).or_default() += 1;
        Ok(Some(Cost {
            simulate: u64::from_le_bytes(self.data[i..i + 8].try_into()?),
            publish: u64::from_le_bytes(self.data[i + 8..i + 16].try_into()?),
        }))
    }
}

struct AnswerRow<'a> {
    case: &'a str,
    id: i64,
    parent: i64,
    forced: bool,
    same_view: bool,
    kind: &'a str,
    reason: Option<&'a str>,
    target: Option<i64>,
    sibling: bool,
    hint: Option<&'a str>,
    same_code: Option<(i64, bool)>,
    cost: Option<Cost>,
}
impl AnswerRow<'_> {
    fn sample(&self) -> Value {
        json!({"case":self.case,"parent":self.parent,"node":self.id})
    }
}
#[derive(Default, Serialize)]
struct CountsByAction {
    executed: u64,
    forced: u64,
    decisions: u64,
    links: u64,
    sibling_links: u64,
    sibling_example: Value,
    link_reasons: Counts,
    link_example: Value,
    same_code_extras: u64,
    same_code_other_zone: u64,
    same_code_example: Value,
    unchanged_view: u64,
    cut: u64,
    terminal: u64,
    hints: Counts,
    excluded: Counts,
    example: Value,
}
#[derive(Default)]
struct Times {
    simulate: Durations,
    publish: Durations,
    linked: u64,
    sibling: u64,
    forced: u64,
    slowest: u64,
    slow_example: Value,
}
#[derive(Default)]
struct Answers {
    n: CountsByAction,
    times: Option<Box<Times>>,
}
impl Answers {
    fn record(&mut self, e: &AnswerRow<'_>) {
        let n = &mut self.n;
        n.executed += 1;
        if n.executed == 1 {
            n.example = e.sample();
        }
        n.forced += u64::from(e.forced);
        n.decisions += u64::from(!e.forced);
        n.unchanged_view += u64::from(e.same_view);
        n.cut += u64::from(e.kind == "cut");
        n.terminal += u64::from(matches!(e.kind, "win" | "end"));
        if let Some(reason) = e.reason {
            n.links += 1;
            count(&mut n.link_reasons, reason, 1);
            n.sibling_links += u64::from(e.sibling);
            if n.links == 1 || (e.sibling && n.sibling_links == 1) {
                let mut sample = e.sample();
                sample["target"] = json!(e.target);
                sample["reason"] = json!(reason);
                if n.links == 1 {
                    n.link_example = sample.clone();
                }
                if e.sibling {
                    n.sibling_example = sample;
                }
            }
        }
        if let Some((first, different_zone)) = e.same_code {
            n.same_code_extras += 1;
            n.same_code_other_zone += u64::from(different_zone);
            if n.same_code_extras == 1 || (different_zone && n.same_code_other_zone == 1) {
                let mut sample = e.sample();
                sample["other"] = json!(first);
                n.same_code_example = sample;
            }
        }
        if let Some(hint) = e.hint {
            count(&mut n.hints, hint, 1);
        }
        if let Some(t) = e.cost {
            let time = self.times.get_or_insert_with(Box::default);
            time.simulate.add(t.simulate);
            time.publish.add(t.publish);
            let ns = t.simulate + t.publish;
            if e.reason.is_some() {
                time.linked += ns;
            }
            if e.sibling {
                time.sibling += ns;
            }
            if e.forced {
                time.forced += ns;
            }
            if ns > time.slowest {
                time.slowest = ns;
                time.slow_example = e.sample();
                time.slow_example["simulate_us"] = json!(t.simulate as f64 / 1000.);
                time.slow_example["publish_us"] = json!(t.publish as f64 / 1000.);
            }
        }
    }
    fn value(&self) -> Result<Value> {
        let mut v = serde_json::to_value(&self.n)?;
        v["timing"] = match &self.times {
            Some(t) => {
                json!({"measured":t.simulate.count,"simulate":t.simulate.summary(),"publish":t.publish.summary(),
                "work_ms":(t.simulate.ns+t.publish.ns) as f64/1e6,
                "link_work_ms": t.linked as f64/1e6,"sibling_work_ms":t.sibling as f64/1e6,
                "forced_work_ms":t.forced as f64/1e6,"slowest":t.slow_example})
            }
            None => Value::Null,
        };
        Ok(v)
    }
}
#[derive(Default, Serialize)]
struct Card {
    executed: u64,
    decisions: u64,
    links: u64,
    same_code_extras: u64,
    measured: u64,
    work_ms: f64,
    example: Value,
}
#[derive(Default)]
struct Group {
    menus: Menus,
    answers: Answers,
    actions: BTreeMap<String, Answers>,
}
type CardKey = (u8, String, String, u32, u8);

/// 只计算普通排序的组合规模，不读连锁排序，不据此判断实体等价。
/// 次数按已提交回答统计。两种排列数均为单个原始菜单的理论值，不包含取消。
#[derive(Serialize)]
struct SortGroup {
    actor: u8,
    copies: Vec<u32>,
    entity_orders_per_menu: Option<u64>,
    code_orders_per_menu: Option<u64>,
    menus_seen: u64,
    executed_orders: u64,
    cancels: u64,
    example: Value,
}
impl SortGroup {
    fn new(actor: u8, copies: Vec<u32>, case: &str, parent: i64) -> Self {
        let mut entity_orders = Some(1u64);
        let mut code_orders = Some(1u64);
        let mut total = 0u64;
        for &n in &copies {
            for k in 1..=n {
                total += 1;
                entity_orders = entity_orders.and_then(|v| v.checked_mul(total));
                code_orders = code_orders.and_then(|v| {
                    u64::try_from(u128::from(v) * u128::from(total) / u128::from(k)).ok()
                });
            }
        }
        Self {
            actor,
            copies,
            entity_orders_per_menu: entity_orders,
            code_orders_per_menu: code_orders,
            menus_seen: 0,
            executed_orders: 0,
            cancels: 0,
            example: json!({"case":case,"parent":parent}),
        }
    }
}
fn sort_copies(request: &[u8]) -> Option<Vec<u32>> {
    // ygo-core 的 MSG_SORT_CARD 在卡号后写控制者、区域和序号。
    if request.first().copied() != Some(MSG_SORT_CARD as u8) {
        return None;
    }
    let n = u32::from_le_bytes(request.get(2..6)?.try_into().ok()?) as usize;
    if !(1..=128).contains(&n) || request.len() != 6 + 13 * n {
        return None;
    }
    let mut counts = BTreeMap::new();
    for card in request[6..].as_chunks::<13>().0 {
        let code = u32::from_le_bytes(card[..4].try_into().ok()?);
        *counts.entry(code).or_insert(0u32) += 1;
    }
    let mut copies = counts.into_values().collect::<Vec<_>>();
    copies.sort_unstable_by(|a, b| b.cmp(a));
    Some(copies)
}

/// 可跨多个独立目录汇总。不同范围的统计由调用者分开计算。
#[derive(Default)]
pub struct ChoiceStats {
    actor: Option<u8>,
    prompt: Option<String>,
    action: Option<String>,
    cases: Vec<Value>,
    menus: Menus,
    answers: Answers,
    prompts: BTreeMap<(u8, String), Group>,
    purposes: BTreeMap<(u8, String), Answers>,
    cards: BTreeMap<CardKey, Card>,
    sorts: BTreeMap<(u8, Vec<u32>), SortGroup>,
}
impl ChoiceStats {
    pub fn new(actor: Option<u8>, prompt: Option<&str>, action: Option<&str>) -> Self {
        Self {
            actor,
            prompt: prompt.map(str::to_owned),
            action: action.map(str::to_owned),
            ..Self::default()
        }
    }
    fn menus(&mut self, db: &Connection, case: &str) -> Result<()> {
        let _span = profile::span("choices_menus");
        let mut q=db.prepare(&super::focus::sql(db,
            "SELECT n.id,n.seat,n.prompt,n.width,j.emitted,j.error IS NOT NULL,n.kind='cut',o.detail,j.cursor
            FROM nodes n LEFT JOIN jobs j ON j.node=n.id LEFT JOIN omitted o ON o.parent=n.id
            WHERE n.prompt IS NOT NULL AND n.kind IN ('wait','cut')
            AND (?1 IS NULL OR n.seat=?1) AND (?2 IS NULL OR n.prompt=?2) ORDER BY n.id")?)?;
        let mut rows = q.query(params![self.actor, self.prompt])?;
        while let Some(row) = rows.next()? {
            let mut o = match row.get::<_, Option<Vec<u8>>>(7)? {
                Some(data) => serde_json::from_slice::<Omitted>(&data)?,
                None => Omitted::default(),
            };
            // 优先给出的选项在原始枚举中再遇到，不是删去的候选。
            o.excluded.remove("prefetched");
            let page = row
                .get::<_, Option<Vec<u8>>>(8)?
                .as_deref()
                .map(serde_json::from_slice::<super::page::Page>)
                .transpose()?;
            let group = self.prompts.entry((row.get(1)?, row.get(2)?)).or_default();
            group.menus.record(case, row, &o, page.as_ref())?;
            self.menus.record(case, row, &o, page.as_ref())?;
            for (kind, reasons) in o.excluded_by_action {
                if self.action.as_ref().is_some_and(|x| x != &kind) {
                    continue;
                }
                add_counts(
                    &mut group.actions.entry(kind).or_default().n.excluded,
                    &reasons,
                );
                add_counts(&mut group.answers.n.excluded, &reasons);
                add_counts(&mut self.answers.n.excluded, &reasons);
            }
        }
        Ok(())
    }
    pub(super) fn read(&mut self, db: &Connection, case: &str, graph: bool) -> Result<()> {
        self.menus(db, case)?;
        let _span = profile::span("choices_answers");
        let p = store::progress(db)?;
        let measured:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='profile_steps')",[],|r|r.get(0))?;
        let mut durations = db.prepare(if measured {
            "SELECT first_node,run,durations FROM profile_steps ORDER BY first_node"
        } else {
            "SELECT NULL,NULL,NULL WHERE 0"
        })?;
        let mut times = durations.query([])?;
        let mut timing = Timings::default();
        let (link, join) = if graph {
            (
                "r.reason,r.target,t.parent IS n.parent",
                "LEFT JOIN redirects r ON r.node=n.id LEFT JOIN nodes t ON t.id=r.target",
            )
        } else {
            ("NULL,NULL,0", "")
        };
        let mut q=db.prepare(&super::focus::sql(db,&format!("SELECT n.id,n.parent,n.slot,n.forced,n.kind,n.frame,n.scene=p.scene,p.width,{link}
            FROM nodes n JOIN nodes p ON p.id=n.parent {join}
            WHERE n.id>0 AND (?1 IS NULL OR n.actor=?1) AND (?2 IS NULL OR p.prompt=?2) ORDER BY n.id"))?)?;
        let mut rows = q.query(params![self.actor, self.prompt])?;
        let mut active = BTreeMap::<i64, SeenMenu>::new();
        let before = self.answers.n.executed;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let parent: i64 = row.get(1)?;
            let frame = store::decode_frame(db, id, row.get(5)?)?;
            let name = action_name(&frame.answer);
            let last = row.get::<_, Option<u64>>(7)? == Some(row.get::<_, u64>(2)? + 1);
            if self.action.as_deref().is_some_and(|a| a != name) {
                if last {
                    active.remove(&parent);
                }
                continue;
            }
            let actor = frame.prompt.seat;
            let key = (actor, frame.prompt.kind.clone());
            let group = self.prompts.entry(key).or_default();
            let card = entity(&frame.answer);
            let needs_hint = matches!(
                frame.answer,
                Answer::Toggle { .. } | Answer::Cards { .. } | Answer::CancelOrFinish
            );
            let mut same_code = None;
            let mut hint = None;
            if frame.prompt.kind == "SortCard"
                && let Some(copies) = sort_copies(&frame.prompt.request)
            {
                let seen = active.entry(parent).or_default();
                let group = self
                    .sorts
                    .entry((actor, copies.clone()))
                    .or_insert_with(|| SortGroup::new(actor, copies, case, parent));
                if !seen.sorted {
                    group.menus_seen += 1;
                    seen.sorted = true;
                }
                match frame.answer {
                    Answer::CancelSort => group.cancels += 1,
                    Answer::Sort(_) => group.executed_orders += 1,
                    _ => {}
                }
            }
            if card.is_some() || needs_hint {
                let seen = active.entry(parent).or_default();
                if needs_hint {
                    hint = Some(seen.hint(db, parent, &frame)?);
                }
                if let Some(c) = card {
                    same_code = seen.check(name, c, id);
                }
            }
            if last {
                active.remove(&parent);
            }
            let kind: String = row.get(4)?;
            let reason: Option<String> = row.get(8)?;
            let e = AnswerRow {
                case,
                id,
                parent,
                forced: row.get(3)?,
                same_view: row.get(6)?,
                kind: &kind,
                reason: reason.as_deref(),
                target: row.get(9)?,
                sibling: row.get(10)?,
                hint: hint.as_deref(),
                same_code,
                cost: timing.get(&mut times, id)?,
            };
            self.answers.record(&e);
            if let Some(hint) = &hint {
                self.purposes
                    .entry((actor, hint.clone()))
                    .or_default()
                    .record(&e);
            }
            group.answers.record(&e);
            group.actions.entry(name.into()).or_default().record(&e);
            if let Some(c) = card {
                let item = self
                    .cards
                    .entry((actor, frame.prompt.kind, name.into(), c.code, c.location))
                    .or_default();
                item.executed += 1;
                item.decisions += u64::from(!e.forced);
                item.links += u64::from(e.reason.is_some());
                item.same_code_extras += u64::from(same_code.is_some());
                if item.executed == 1 {
                    item.example = e.sample();
                }
                if let Some(t) = e.cost {
                    item.measured += 1;
                    item.work_ms += (t.simulate + t.publish) as f64 / 1e6;
                }
            }
        }
        self.cases.push(json!({"case":case,"session_edges":p.total.edges,"matched":self.answers.n.executed-before,
            "measured_by_run":timing.samples,"status":p.run.status,"scoped":p.total.scoped(),
            "session_excluded_hand_shuffles":p.total.excluded_hand_shuffles}));
        Ok(())
    }

    pub fn report(&self, limit: usize) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err("--limit 取 1 到 1000".into());
        }
        if self.cases.is_empty() {
            return Err("没有找到搜索记录".into());
        }
        let mut prompts = Vec::new();
        let mut actions = Vec::new();
        let mut purposes = Vec::new();
        for ((actor, hint), stats) in &self.purposes {
            let mut row = stats.value()?;
            row["actor"] = json!(actor);
            row["hint"] = json!(hint);
            purposes.push(row);
        }
        for ((actor, prompt), group) in &self.prompts {
            if self.action.is_some() && group.actions.is_empty() {
                continue;
            }
            let mut summary = group.answers.value()?;
            summary["actor"] = json!(actor);
            summary["prompt"] = json!(prompt);
            summary["menus"] = json!(group.menus);
            prompts.push(summary);
            for (action, stats) in &group.actions {
                let mut row = stats.value()?;
                row["actor"] = json!(actor);
                row["prompt"] = json!(prompt);
                row["action"] = json!(action);
                actions.push(row);
            }
        }
        let order = |row: &Value| Reverse((row["decisions"].as_u64(), row["executed"].as_u64()));
        actions.sort_by_key(order);
        prompts.sort_by_key(order);
        purposes.sort_by_key(order);
        let mut cards = self.cards.iter().collect::<Vec<_>>();
        cards.sort_by_key(|(_, v)| Reverse((v.decisions, v.executed)));
        let cards = cards
            .into_iter()
            .take(limit)
            .map(|((actor, prompt, action, code, location), v)| {
                let mut row = json!(v);
                row["actor"] = json!(actor);
                row["prompt"] = json!(prompt);
                row["action"] = json!(action);
                row["code"] = json!(code);
                row["location"] = json!(location);
                if v.measured == 0 {
                    row["work_ms"] = Value::Null;
                }
                row
            })
            .collect::<Vec<_>>();
        let rank = |field: &str| {
            let mut ranking = actions
                .iter()
                .filter(|v| v[field].as_u64().unwrap_or(0) > 0)
                .collect::<Vec<_>>();
            ranking.sort_by_key(|v| Reverse(v[field].as_u64()));
            ranking.into_iter().take(limit).map(|r|json!({"actor":r["actor"],"prompt":r["prompt"],"action":r["action"],
                "count":r[field],"executed":r["executed"],"decisions":r["decisions"],
                "example":r[match field{"sibling_links"=>"sibling_example","same_code_extras"=>"same_code_example",
                    "links"=>"link_example",_=>"example"}]})).collect::<Vec<_>>()
        };
        let time_rank = |field: &str| {
            let mut ranking = actions
                .iter()
                .filter(|r| r["timing"][field].as_f64().is_some_and(|t| t > 0.))
                .collect::<Vec<_>>();
            ranking.sort_by(|a, b| {
                b["timing"][field]
                    .as_f64()
                    .unwrap()
                    .total_cmp(&a["timing"][field].as_f64().unwrap())
            });
            ranking.into_iter().take(limit).map(|r|json!({"actor":r["actor"],"prompt":r["prompt"],
                "action":r["action"],"ms":r["timing"][field],"measured":r["timing"]["measured"],
                "executed":r["executed"],"example":if field=="sibling_work_ms"{&r["sibling_example"]}else{&r["timing"]["slowest"]}})).collect::<Vec<_>>()
        };
        Ok(
            json!({"version":1,"filters":{"actor":self.actor,"prompt":self.prompt,"action":self.action},
            "sessions":self.cases,"menus":self.menus,"answers":self.answers.value()?,
            "top":{"sibling_links":rank("sibling_links"),"same_code_extras":rank("same_code_extras"),
            "links":rank("links"),"decisions":rank("decisions"),"cards":cards,
            "work_ms":time_rank("work_ms"),"sibling_work_ms":time_rank("sibling_work_ms")},
            "prompts":prompts,"actions":actions,"purposes":purposes,"sort_groups":self.sorts.values().collect::<Vec<_>>()}),
        )
    }
}

// 一个提示中同一实体可有多个效果。只将同一动作下首次出现的额外实体计入同名候选。
type Entities = BTreeMap<u32, (i64, u8, u8)>;
#[derive(Default)]
struct SeenMenu {
    by_code: BTreeMap<(&'static str, u32), Entities>,
    hint: Option<String>,
    sorted: bool,
}
impl SeenMenu {
    fn check(&mut self, action: &'static str, c: &Entity, id: i64) -> Option<(i64, bool)> {
        let cards = self.by_code.entry((action, c.code)).or_default();
        if cards.contains_key(&c.id) {
            return None;
        }
        let first = cards.values().min_by_key(|v| v.0).copied();
        cards.insert(c.id, (id, c.controller, c.location));
        first.map(|(other, seat, zone)| (other, seat != c.controller || zone != c.location))
    }
    fn hint(&mut self, db: &Connection, parent: i64, frame: &Frame) -> Result<String> {
        if let Some(hint) = &self.hint {
            return Ok(hint.clone());
        }
        let hint = if parent > 0 {
            let raw = db
                .prepare_cached("SELECT frame FROM nodes WHERE id=?1")?
                .query_row([parent], |r| r.get(0))?;
            let prior = store::decode_frame(db, parent, raw)?;
            rules::material::selection_hint(&frame.prompt, &prior.events)
        } else {
            None
        };
        let name = hint_name(hint);
        self.hint = Some(name.clone());
        Ok(name)
    }
}
