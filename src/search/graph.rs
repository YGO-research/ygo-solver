//! 每次提交保留独立节点作为路径见证。置换表只决定是否共享后继。
mod key;
mod navigation;
pub(super) mod policy;
pub(super) mod report;

use super::memory::secondary::Key;
use super::memory::{Evidence, Memory};
use super::{
    Materials, NodeId, Result, Rules, State, Stats,
    rules::{canonical, line::Line, material},
    store,
};
use crate::Answer;
pub use policy::{GraphOptions, OrderPolicy, RandomPolicy, ZonePolicy};
use rusqlite::{Connection, params};
use rustc_hash::FxHashMap as HashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

/// 完整规范键的有界 FIFO。摘要相同仍比较字节，未命中继续恢复原始节点。
#[derive(Clone, Debug, Default)]
struct ProofCache {
    entries: HashMap<[u8; 32], (NodeId, Box<[u8]>)>,
    order: VecDeque<[u8; 32]>,
    used: usize,
    limit: usize,
}
impl ProofCache {
    fn get(&self, key: &[u8; 32], bytes: &[u8]) -> Option<NodeId> {
        let (node, value) = self.entries.get(key)?;
        (bytes == value.as_ref()).then_some(*node)
    }
    fn remember(&mut self, key: [u8; 32], at: NodeId, bytes: Vec<u8>) {
        let cost = bytes.len() + 160;
        if cost > self.limit {
            return;
        }
        if let Some((id, old)) = self.entries.get_mut(&key) {
            self.used -= old.len() + 160;
            *id = at;
            *old = bytes.into_boxed_slice();
        } else {
            self.order.push_back(key);
            self.entries.insert(key, (at, bytes.into_boxed_slice()));
        }
        self.used += cost;
        while self.used > self.limit {
            let oldest = self.order.pop_front().expect("缓存中的规范键");
            if let Some((_, old)) = self.entries.remove(&oldest) {
                self.used -= old.len() + 160;
            }
        }
    }
}

const SCHEMA: &str = "
CREATE TABLE tt(node INTEGER PRIMARY KEY REFERENCES nodes(id), digest BLOB NOT NULL);
CREATE INDEX tt_by_block ON tt(node >> 13, substr(digest,1,6));
CREATE TABLE redirects(node INTEGER PRIMARY KEY REFERENCES nodes(id), target INTEGER NOT NULL REFERENCES nodes(id),
  reason TEXT NOT NULL, CHECK(target<node));
CREATE INDEX redirects_target ON redirects(target,node);
CREATE TABLE dialogs(node INTEGER PRIMARY KEY REFERENCES nodes(id),entry INTEGER NOT NULL REFERENCES nodes(id));
CREATE TABLE equivalent_choices(parent INTEGER NOT NULL, class BLOB NOT NULL, target INTEGER NOT NULL,
  PRIMARY KEY(parent,class)) WITHOUT ROWID;
";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphStats {
    #[serde(skip)]
    pub(super) focused: bool,
    pub material_index: bool,
    pub xyz_returns: u64,
    pub synchro_returns: u64,
    pub link_returns: u64,
    pub fusion_returns: u64,
    pub cached_proofs: u64,
    #[serde(skip)]
    proofs: ProofCache,
    pub lookup_skips: u64,
    pub normalized: u64,
    pub material_sets: u64,
    pub inline_skips: u64,
    pub budget_reopens: u64,
    #[serde(skip)]
    filter: Vec<u64>,
    pub options: GraphOptions,
    pub sensitivity: policy::Sensitivity,
    pub indexed: u64,
    pub candidates: u64,
    pub rejected: u64,
    pub cold_checks: u64,
    pub proof_steps: u64,
    pub menu_rechecks: u64,
    pub menu_recovered: u64,
    pub shared_rechecks: u64,
    pub shared_recovered: u64,
    pub shared_steps: u64,
    pub shared_prefix_saved: u64,
    pub links: u64,
    pub exact: u64,
    pub verified: u64,
    pub random: u64,
    pub pile: u64,
    pub menu: u64,
    pub rematch: u64,
    pub zone: u64,
    pub mask: u64,
    pub completion: Option<report::Summary>,
}

fn use_material_index(options: GraphOptions, rules: &Rules) -> bool {
    options == GraphOptions::EXACT
        && !rules.filters()
        && !rules.reduces()
        && !rules.tracks()
        && !rules.constrained()
}

impl GraphStats {
    pub(super) fn scoped(&self) -> bool {
        self.random + self.pile + self.menu + self.zone + self.normalized + self.material_sets > 0
    }

    /// 只排除确定未出现的摘要。恢复时从同一事务的磁盘表重建，不以位图判等。
    pub(super) fn warm(&mut self, db: &Connection, mb: u64, rules: &Rules) -> Result<()> {
        if mb == 0 {
            return Ok(());
        }
        let bytes = usize::try_from(mb)? * 1048576;
        let mask =
            if rules.commute || rules.sort_field || rules.unordered != 0 || rules.dedup_by_code {
                (bytes / 8).clamp(131072, 4 * 1048576)
            } else {
                bytes.min(4 * 1048576)
            };
        self.proofs.limit = bytes - mask;
        self.filter = vec![0; mask / 8];
        let mut q = db.prepare("SELECT node,digest FROM tt")?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            let key: [u8; 32] = row.get(1)?;
            self.mark(row.get(0)?, &key);
        }
        Ok(())
    }
    // 同一摘要在三个独立的字中各占一位。位号编码所在节点块，超过 64 块时
    // 使用相同位号的旧块也会再查。按摘要旋转位号，避免第一块只使用 1/64 容量。
    fn positions(&self, k: &[u8; 32]) -> [(usize, u32); 3] {
        std::array::from_fn(|i| {
            let x = u64::from_le_bytes(k[8 * i..8 * i + 8].try_into().unwrap());
            ((x >> 6) as usize % self.filter.len(), x as u32 & 63)
        })
    }
    fn mark(&mut self, id: NodeId, k: &[u8; 32]) {
        if !self.filter.is_empty() {
            let bit = 1u64 << ((id >> 13) & 63);
            for (n, rot) in self.positions(k) {
                self.filter[n] |= bit.rotate_left(rot);
            }
        }
    }
    fn blocks(&self, k: &[u8; 32]) -> u64 {
        if self.filter.is_empty() {
            return u64::MAX;
        }
        let mut mask = u64::MAX;
        for (n, rot) in self.positions(k) {
            mask &= self.filter[n].rotate_right(rot);
            if mask == 0 {
                break;
            }
        }
        mask
    }

    /// 只在可能命中的块中查完整摘要。保持原先最近八个候选的全局顺序，
    /// 初筛只定位候选，后续仍须逐项核对状态。
    fn candidates(
        &mut self,
        db: &Connection,
        id: NodeId,
        key: &[u8; 32],
        ram: Option<&Memory>,
        evidence: Option<&Evidence>,
    ) -> Result<impl Iterator<Item = NodeId> + use<>> {
        let mask = self.blocks(key);
        let mut hits = [None; 8];
        let (mut count, floor) = if mask != 0
            && let Some(mem) = ram
        {
            mem.candidates(key, &mut hits, evidence)
        } else {
            (0, id)
        };
        if count == hits.len() || floor == 0 {
            return Ok(hits.into_iter().flatten());
        }
        if mask == 0 {
            self.lookup_skips += 1;
        } else {
            let mut q=db.prepare_cached("SELECT node FROM tt WHERE (node >> 13)=?1 AND substr(digest,1,6)=?2 AND digest=?3 AND node<?4 ORDER BY node DESC LIMIT 8")?;
            for block in (0..=(floor >> 13)).rev() {
                if mask & (1 << (block & 63)) == 0 {
                    continue;
                }
                let mut rows = q.query(params![block, &key[..6], &key[..], floor])?;
                while let Some(row) = rows.next()? {
                    hits[count] = Some(row.get(0)?);
                    count += 1;
                    if count == hits.len() {
                        break;
                    }
                }
                if count == hits.len() {
                    break;
                }
            }
        }
        Ok(hits.into_iter().flatten())
    }

    fn checked(&mut self, (reason, steps): CheckResult) -> Option<Reason> {
        self.candidates += 1;
        if let Some(n) = steps {
            self.cold_checks += 1;
            self.proof_steps += n as u64;
        }
        if reason.is_none() {
            self.rejected += 1;
        }
        reason
    }
}

pub(super) fn initialize(
    db: &Connection,
    root: &State,
    options: GraphOptions,
    rules: &Rules,
) -> Result<GraphStats> {
    db.execute_batch(SCHEMA)?;
    let mut stats = GraphStats {
        focused: false,
        material_index: use_material_index(options, rules),
        xyz_returns: 0,
        synchro_returns: 0,
        link_returns: 0,
        fusion_returns: 0,
        cached_proofs: 0,
        proofs: ProofCache::default(),
        filter: Vec::new(),
        lookup_skips: 0,
        normalized: 0,
        material_sets: 0,
        inline_skips: 0,
        budget_reopens: 0,
        options,
        sensitivity: policy::Sensitivity::inspect(root),
        indexed: 0,
        candidates: 0,
        rejected: 0,
        cold_checks: 0,
        proof_steps: 0,
        menu_rechecks: 0,
        menu_recovered: 0,
        shared_rechecks: 0,
        shared_recovered: 0,
        shared_steps: 0,
        shared_prefix_saved: 0,
        links: 0,
        exact: 0,
        verified: 0,
        random: 0,
        pile: 0,
        menu: 0,
        rematch: 0,
        zone: 0,
        mask: 0,
        completion: None,
    };
    stats.sensitivity.unordered = rules.unordered;
    if root.prompt().is_some() {
        let island = if navigation::is_dialog(root) && options.order != OrderPolicy::All {
            Some(0)
        } else {
            None
        };
        let mut digest = key::digest(
            root,
            &stats.options,
            &stats.sensitivity,
            island,
            (options == GraphOptions::EXACT).then(|| Evidence::strict(root)),
            stats.material_index,
        );
        let history = if rules.tracks() {
            Line::read(db, 0)?.key(rules)?
        } else {
            vec![]
        };
        if !history.is_empty() {
            digest = with_history(&digest, &history);
        }
        if let Some(bytes) = canonical::bytes(root, rules, options.rng) {
            let hash = with_history(&bytes, &history);
            db.prepare_cached("INSERT INTO folded VALUES(?1,0)")?
                .execute([&hash[..]])?;
        }
        index(db, &mut stats, 0, &digest, None, None)?;
    }
    Ok(stats)
}

fn with_history(bytes: &[u8], history: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.update(history);
    h.finalize().into()
}

#[derive(Clone, Copy)]
pub(super) enum Reason {
    Exact,
    Verified,
    XyzReturn,
    SynchroReturn,
    LinkReturn,
    FusionReturn,
    Random,
    Pile,
    Menu,
    Rematch,
    Zone,
    Mask,
    Normalized,
    MaterialSet,
}

// 比较函数在命中缓存时只借用活状态，不另复制一次 Duel。
type StateCheck<'a> = dyn Fn(&State) -> Option<Reason> + 'a;
type CheckResult = (Option<Reason>, Option<usize>);

pub(super) fn redirect(
    db: &Connection,
    g: &mut GraphStats,
    id: NodeId,
    target: NodeId,
    reason: Reason,
    ram: Option<&Memory>,
) -> Result<()> {
    let (label, count) = match reason {
        Reason::Exact => ("exact", &mut g.exact),
        Reason::Verified => ("verified", &mut g.verified),
        Reason::XyzReturn => ("xyz_return", &mut g.xyz_returns),
        Reason::SynchroReturn => ("synchro_return", &mut g.synchro_returns),
        Reason::LinkReturn => ("link_return", &mut g.link_returns),
        Reason::FusionReturn => ("fusion_return", &mut g.fusion_returns),
        Reason::Random => ("random", &mut g.random),
        Reason::Pile => ("pile", &mut g.pile),
        Reason::Menu => ("menu", &mut g.menu),
        Reason::Rematch => ("rematch", &mut g.rematch),
        Reason::Zone => ("zone", &mut g.zone),
        Reason::Mask => ("mask", &mut g.mask),
        Reason::Normalized => ("normalized", &mut g.normalized),
        Reason::MaterialSet => ("material_set", &mut g.material_sets),
    };
    if let Some(mem) = ram {
        mem.link(id, target, label)?;
    } else {
        if db
            .prepare_cached(
                "UPDATE nodes SET kind='link' WHERE id=?1 AND kind='wait' AND width IS NULL",
            )?
            .execute([id])?
            != 1
        {
            return Err(format!("不能将节点 {id} 关联到 {target}").into());
        }
        db.prepare_cached("INSERT INTO redirects(node,target,reason) VALUES(?1,?2,?3)")?
            .execute(params![id, target, label])?;
    }
    *count += 1;
    g.links += 1;
    Ok(())
}

fn index(
    db: &Connection,
    g: &mut GraphStats,
    id: NodeId,
    key: &[u8; 32],
    ram: Option<&Memory>,
    evidence: Option<Evidence>,
) -> Result<()> {
    if let Some(mem) = ram {
        mem.index(id, key, evidence);
    } else {
        db.prepare_cached("INSERT INTO tt(node,digest) VALUES(?1,?2)")?
            .execute(params![id, &key[..]])?;
    }
    g.indexed += 1;
    g.mark(id, key);
    Ok(())
}

/// 工作线程只读冻结的策略，不能读写置换表或替主线程发布后继。
pub(super) struct Prepare {
    options: GraphOptions,
    sensitivity: policy::Sensitivity,
    material_index: bool,
}
#[derive(Default)]
pub(super) struct Prepared {
    canonical: Option<Vec<u8>>,
    digest: Option<[u8; 32]>,
    strict: Option<u32>,
    selection: Option<u32>,
}
impl Prepared {
    pub fn likely(&self, mem: &Memory) -> Option<NodeId> {
        mem.likely(self.digest.as_ref()?, self.strict?, self.selection?)
    }
}
impl Prepare {
    pub fn new(g: &GraphStats) -> Self {
        Self {
            options: g.options,
            sensitivity: g.sensitivity.clone(),
            material_index: g.material_index,
        }
    }
    pub fn keys(&self, s: &State, r: &Rules) -> Prepared {
        let Some(p) = s.prompt() else {
            return Prepared::default();
        };
        let d = s.engine();
        if p.kind == "SelectChain" && d.core.select_chains.is_empty() {
            return Prepared::default();
        }
        let canonical = if matches!(p.kind.as_str(), "SelectIdleCmd" | "SelectBattleCmd") {
            super::profile::timed("canonical_key", || canonical::bytes(s, r, self.options.rng))
        } else {
            None
        };
        let strict = (self.options == GraphOptions::EXACT).then(|| Evidence::strict(s));
        let digest = if self.options.order == OrderPolicy::All || !navigation::is_dialog(s) {
            Some(super::profile::timed("state_key", || {
                key::digest(
                    s,
                    &self.options,
                    &self.sensitivity,
                    None,
                    strict,
                    self.material_index,
                )
            }))
        } else {
            None
        };
        Prepared {
            canonical,
            digest,
            strict,
            selection: strict.map(|_| Evidence::selection(s)),
        }
    }
}
/// 到达前的资料只在此步有效，不向磁盘写入对象地址。
#[derive(Default)]
pub(super) struct Step {
    pub prepared: Prepared,
    navigation: Option<navigation::Before>,
    class: Option<(Vec<u8>, Reason)>,
    materials: Option<Vec<u32>>,
}

impl Step {
    pub fn prepared(prepared: Prepared) -> Self {
        Self {
            prepared,
            ..Self::default()
        }
    }
    pub fn plain(&self) -> bool {
        self.navigation.is_none() && self.class.is_none() && self.materials.is_none()
    }
    pub fn capture(g: &GraphStats, s: &State, a: &Answer, r: &Rules) -> Self {
        let _span = super::profile::span("choice_key");
        Self {
            prepared: Prepared::default(),
            materials: if r.material_order != Materials::Menu {
                material::intent(s, a)
            } else {
                None
            },
            navigation: navigation::Before::capture(
                s,
                a,
                g.options.order,
                g.sensitivity.tribute_restart,
                r.material_order != Materials::Menu,
            ),
            class: policy::choice_class(s, a, g),
        }
    }

    /// 先执行真实操作再记录合流，入边的格位、消息、消耗与快照仍可单独读取。
    pub fn arrive(
        self,
        db: &Connection,
        g: &mut GraphStats,
        visit: (store::Edge, NodeId, &State, &Rules, &State),
        ram: Option<&Memory>,
        mut check: impl FnMut(NodeId, &StateCheck<'_>) -> Result<CheckResult>,
    ) -> Result<bool> {
        let (edge, id, s, rules, root) = visit;
        let _span = super::profile::span("dedup");
        let Some(prompt) = s.prompt() else {
            return Ok(false);
        };
        // 无候选的连锁本就不进入置换表。没有选材、位置或菜单见证时也无须读取历史键。
        if self.class.is_none()
            && self.navigation.is_none()
            && self.materials.is_none()
            && prompt.kind == "SelectChain"
            && s.engine().core.select_chains.is_empty()
        {
            g.inline_skips += u64::from(rules.elide_forced && !prompt.in_effect);
            return Ok(false);
        }
        let path = rules
            .tracks()
            .then(|| Line::read_at(db, id, ram))
            .transpose()?;
        let history = path
            .as_ref()
            .map(|v| v.key(rules))
            .transpose()?
            .unwrap_or_default();
        let compatible = |other: i64, g: &mut GraphStats| -> Result<bool> {
            if g.focused
                && !ram.is_some_and(|m| m.contains(other))
                && !super::focus::contains(db, other)?
            {
                return Ok(false);
            }
            let Some(path) = &path else { return Ok(true) };
            let prior = Line::read_at(db, other, ram)?;
            if prior.key(rules)? != history {
                return Ok(false);
            }
            if !prior.covers(path, rules) {
                g.budget_reopens += 1;
                return Ok(false);
            }
            Ok(true)
        };
        let mut island = None;
        if let Some(nav) = self.navigation {
            let _span = super::profile::span("navigation");
            match nav.arrive(db, edge.parent, id, s, ram)? {
                navigation::Arrival::Rematch(target) if compatible(target, g)? => {
                    redirect(db, g, id, target, Reason::Rematch, ram)?;
                    return Ok(true);
                }
                navigation::Arrival::Menu(first) => island = Some(first),
                navigation::Arrival::RetryTribute(target) if compatible(target, g)? => {
                    let result = check(target, &|other| {
                        navigation::same_tribute_prompt(s, other).then_some(Reason::Menu)
                    })?;
                    if let Some(reason) = g.checked(result) {
                        redirect(db, g, id, target, reason, ram)?;
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }
        if let Some((mut class, reason)) = self.class {
            let _span = super::profile::span("choice_lookup");
            // 选择同类格位后若下一次询问或实际卡片去向不同，不能压成一个动作。
            policy::append_landing(&mut class, s)?;
            class.extend(&history);
            // 同一次待答，只把明确允许的格位组、无序掩码映到已存在的走法。
            let alias = Key::Class(edge.parent, class);
            let prior = alias.get(db, ram)?;
            if let Some(target) = prior
                && compatible(target, g)?
            {
                redirect(db, g, id, target, reason, ram)?;
                return Ok(true);
            }
            alias.set(db, ram, id)?;
            return Ok(false);
        }
        // 集合键只在同一入口内共享。末次点击可能直接跳到放置提示，此时也比较实际落点。
        let mut subset = None;
        if let Some(mats) = self.materials {
            let _span = super::profile::span("material_lookup");
            let entry = Key::Dialog(edge.parent)
                .get(db, ram)?
                .unwrap_or(edge.parent);
            let d = s.engine();
            let mut available: Vec<_> = d.core.select_cards.iter().map(|c| c.0).collect();
            let mut selected: Vec<_> = d.core.unselect_cards.iter().map(|c| c.0).collect();
            // 完成选材进入 MoveToField 后，选卡数组仍保留最后一次点击前的值。
            // 此时素材从已支付的实体集合读取，另检查待移动的实例及其落地信息。
            let moved = match (d.core.units.front(), d.core.units.get(1)) {
                (
                    Some(ygo_core::units::Unit::SelectPlace(_)),
                    Some(ygo_core::units::Unit::MoveToField(m)),
                ) if mats.first() == Some(&m.target.0) => {
                    available.clear();
                    selected.clear();
                    Some((
                        m.target.0,
                        m.zone,
                        m.enable,
                        m.pzone,
                        m.confirm,
                        d.card(m.target)
                            .material_cards
                            .iter()
                            .map(|c| c.0)
                            .collect::<Vec<_>>(),
                    ))
                }
                _ => None,
            };
            available.sort_unstable();
            selected.sort_unstable();
            let units: Vec<_> = d.core.units.iter().map(|u| (u.name(), u.step())).collect();
            let key = serde_json::to_vec(&(
                entry,
                mats,
                available,
                selected,
                moved,
                units,
                prompt,
                &history,
                super::Scene::read(d),
                (g.options.rng == RandomPolicy::Keep).then(|| d.random_state()),
            ))?;
            if let Some(target) = Key::Material(key.clone()).get(db, ram)?
                && compatible(target, g)?
            {
                redirect(db, g, id, target, Reason::MaterialSet, ram)?;
                return Ok(true);
            }
            subset = Some(key);
        }
        let mut normalized = None;
        if let Some(bytes) = self.prepared.canonical.or_else(|| {
            super::profile::timed("canonical_key", || {
                canonical::bytes(s, rules, g.options.rng)
            })
        }) {
            let key = with_history(&bytes, &history);
            // 缓存记录与 folded 行同时发布。旧路线预算不足时只记一次重新展开。
            if let Some(target) = g.proofs.get(&key, &bytes) {
                if compatible(target, g)? {
                    g.cached_proofs += 1;
                    g.candidates += 1;
                    redirect(db, g, id, target, Reason::Normalized, ram)?;
                    return Ok(true);
                }
            } else if let Some(target) = Key::Folded(key).get(db, ram)?
                && compatible(target, g)?
            {
                let result = check(target, &|other| {
                    let equal =
                        canonical::bytes(other, rules, g.options.rng).is_some_and(|b| b == bytes);
                    equal.then_some(Reason::Normalized)
                })?;
                if let Some(reason) = g.checked(result) {
                    g.proofs.remember(key, target, bytes);
                    redirect(db, g, id, target, reason, ram)?;
                    return Ok(true);
                }
            }
            normalized = Some((key, bytes));
        }
        // 空连锁放行已经原地连走，通常没有必要为它占用置换表。
        let empty = prompt.kind == "SelectChain" && s.engine().core.select_chains.is_empty();
        let ignored = if prompt.kind == "SelectPosition" && rules.elide_forced && !prompt.in_effect
        {
            super::rules::filter::position_masks(s.engine(), rules).1
        } else {
            0
        };
        let inline = rules.elide_forced
            && !prompt.in_effect
            && matches!(
                prompt.kind.as_str(),
                "SelectPlace"
                    | "SelectCard"
                    | "SelectPosition"
                    | "SelectOption"
                    | "SelectChain"
                    | "SelectBattleCmd"
                    | "SelectIdleCmd"
            )
            && (empty
                || s.answers()?
                    .filter(|a| !matches!(a,Answer::Position(pos) if *pos&ignored!=0))
                    .take(2)
                    .count()
                    == 1);
        if empty || inline {
            if inline {
                g.inline_skips += 1;
            }
            if let Some(key) = subset {
                Key::Material(key).set(db, ram, id)?;
            }
            return Ok(false);
        }
        if island.is_none() && navigation::is_dialog(s) && g.options.order != OrderPolicy::All {
            island = Some(id);
        }
        let strict = if g.options == GraphOptions::EXACT {
            self.prepared.strict.unwrap_or_else(|| Evidence::strict(s))
        } else {
            0
        };
        let mut digest = self
            .prepared
            .digest
            .filter(|_| island.is_none())
            .unwrap_or_else(|| {
                super::profile::timed("state_key", || {
                    key::digest(
                        s,
                        &g.options,
                        &g.sensitivity,
                        island,
                        (g.options == GraphOptions::EXACT).then_some(strict),
                        g.material_index,
                    )
                })
            });
        if !history.is_empty() {
            digest = with_history(&digest, &history);
        }
        let evidence = (ram.is_some() && island.is_none()).then(|| {
            let selection = self
                .prepared
                .selection
                .unwrap_or_else(|| Evidence::selection(s));
            Evidence::from_state(s, root, strict, selection)
        });
        for target in g.candidates(db, id, &digest, ram, evidence.as_ref())? {
            if !compatible(target, g)? {
                continue;
            }
            if let Some(anchor) = island {
                let stored = Key::Dialog(target).get(db, ram)?.unwrap_or(target);
                if stored != anchor {
                    continue;
                }
            }
            let suffixes = std::cell::Cell::new(None);
            let mut result = check(target, &|other| {
                let verdict = key::same(s, other, g, island.is_some());
                if verdict.is_none() && island.is_none() {
                    suffixes.set(key::shared_suffixes(s, other, root));
                }
                verdict
            })?;
            if let Some((left, right, common)) = suffixes.into_inner() {
                let _span = super::profile::span("shared_replay");
                // 用当前真实入边定位公共父节点，复用已有关键帧。只有两段后缀
                // 都与原始提示、动作、事件相同，且原有比较器通过时才共享。
                let mut entry = id;
                for _ in 0..left.len() {
                    entry = super::memory::secondary::parent(db, ram, entry)?.0;
                }
                let compare = |base: &State| {
                    if base.depth() != root.depth() + common {
                        return None;
                    }
                    let x = navigation::replay(base, &left)?;
                    let y = navigation::replay(base, &right)?;
                    key::same(&x, &y, g, false)
                };
                let (verdict, steps) = if left.is_empty() {
                    (compare(s), None)
                } else {
                    check(entry, &compare)?
                };
                let n = steps.unwrap_or(0);
                let extra = (n + left.len() + right.len()) as u64;
                g.shared_rechecks += 1;
                g.shared_steps += extra;
                g.shared_prefix_saved += common.saturating_sub(n) as u64;
                g.shared_recovered += u64::from(verdict.is_some());
                g.proof_steps += extra;
                result.0 = verdict;
            }
            // 冷恢复后，同一脚本闭包可能已经不是同一个对象。用同一份对话入口
            // 分别重放两个短后缀，再调用完全相同的比较器，不能放松闭包判等。
            if result.0.is_none()
                && let Some(entry) = island
                && let Some(left) = navigation::suffix(db, entry, id, ram)?
                && let Some(right) = navigation::suffix(db, entry, target, ram)?
            {
                let _span = super::profile::span("menu_recheck");
                let (verdict, n) = check(entry, &|base| {
                    let x = navigation::replay(base, &left)?;
                    let y = navigation::replay(base, &right)?;
                    key::same(&x, &y, g, true)
                })?;
                g.menu_rechecks += 1;
                g.menu_recovered += u64::from(verdict.is_some());
                g.proof_steps += (left.len() + right.len() + n.unwrap_or(0)) as u64;
                result.0 = verdict;
            }
            if let Some(reason) = g.checked(result) {
                redirect(db, g, id, target, reason, ram)?;
                return Ok(true);
            }
        }
        if let Some(key) = subset {
            Key::Material(key).set(db, ram, id)?;
        }
        if let Some((key, bytes)) = normalized {
            Key::Folded(key).set(db, ram, id)?;
            g.proofs.remember(key, id, bytes);
        }
        // 桶满或碰撞只会减少共享机会，永远不会因此丢掉当前分支。
        index(db, g, id, &digest, ram, evidence)?;
        Ok(false)
    }
}

pub(super) fn audit(db: &Connection, stats: &Stats) -> Result<()> {
    let Some(g) = &stats.graph else { return Ok(()) };
    let (n, bad): (u64, u64) = db.query_row(
        "SELECT count(*),coalesce(sum(a.kind!='link' OR b.kind NOT IN ('wait','cut') OR (b.kind='wait' AND b.width IS NULL)
          OR r.node<=r.target OR a.seat!=b.seat OR a.prompt!=b.prompt),0)
         FROM redirects r JOIN nodes a ON a.id=r.node JOIN nodes b ON b.id=r.target",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if n != g.links || bad != 0 {
        return Err("合流目标未展开完毕或合流记录损坏".into());
    }
    Ok(())
}
pub(super) fn selection_matches(left: &State, right: &State) -> bool {
    navigation::equivalent(left, right)
}
