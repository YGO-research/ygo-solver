//! 用户约定与启发式约简各自持久化，不改变 State::actions 的原始动作下标。
pub(super) mod canonical;
pub(super) mod combos;
pub(super) mod equivalence;
pub(super) mod filter;
pub(super) mod independent;
pub(super) mod line;
pub(super) mod material;
pub(super) mod novelty;
mod parse;

use super::{Result, State};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use ygo_core::{constants::*, duel::Duel};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Positions {
    #[default]
    All,
    Auto,
    Atk,
    Def,
    First,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Materials {
    #[default]
    Menu,
    Sets,
    Combinations,
    Ordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Opponent {
    #[default]
    All,
    Pass,
    Respond,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAt {
    pub code: u32,
    pub zones: u32,
    pub position: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Atom {
    Card(CardAt),
    OppBanished(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guard {
    pub start: u32,
    pub any: Vec<Vec<Atom>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Count {
    pub card: CardAt,
    pub min: u32,
    pub summon: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    pub player: u8,
    pub opponent: Opponent,
    pub no_activate: [BTreeMap<u32, u32>; 2],
    pub no_chain: [BTreeSet<u32>; 2],
    pub no_self_negate: bool,
    pub negates: BTreeSet<(u32, Option<u64>)>,
    pub fire: BTreeSet<u32>,
    pub fire_open: bool,
    pub fire_origin: Option<usize>,
    pub fire_at: Option<u32>,
    pub fire_no_chain: BTreeSet<u32>,
    pub fire_spare: BTreeSet<u32>,
    pub mp1_only: bool,
    pub no_commands: BTreeSet<String>,
    pub summons: BTreeMap<u32, BTreeSet<u32>>,
    pub materials: Vec<(u32, u32)>,
    pub counts: Vec<Count>,
    pub guard: Vec<Guard>,
    pub guard_keep: BTreeSet<u32>,
    pub guard_off: Option<usize>,
    pub max_summons: Option<u32>,
    pub max_actions: Option<u32>,
    pub max_decisions: Option<u64>,
    pub original_depth: bool,
    pub max_subsets: Option<usize>,
    pub max_width: Option<usize>,
    pub dedup_by_code: bool,
    pub local_choices: bool,
    pub extended_equivalence: bool,
    #[serde(skip)]
    pub(super) sensitivity: Option<std::sync::Arc<super::graph::policy::Sensitivity>>,
    pub early_zones: bool,
    pub placement: Option<super::ZonePolicy>,
    pub(crate) keep_order: Option<super::OrderPolicy>,
    pub canonical_zones: bool,
    pub sort_field: bool,
    pub unordered: u32,
    pub commute: bool,
    pub dominance: bool,
    pub positions: Positions,
    pub protect_positions: BTreeSet<u32>,
    pub material_order: Materials,
    pub elide_forced: bool,
    pub compact_sort: bool,
    pub novelty: Option<u32>,
    pub novelty_width: u8,
    pub burn_limit: Option<u32>,
    pub burn_slack: u32,
    pub assign: BTreeSet<u32>,
    pub watch: BTreeSet<u32>,
    pub target: Vec<CardAt>,
    pub target_exact: bool,
    pub optimize: bool,
}

impl Rules {
    /// 非严格搜索的默认动作约定。
    pub fn smart() -> Self {
        Self {
            local_choices: true,
            early_zones: true,
            positions: Positions::Auto,
            ..Self::default()
        }
    }
    pub(super) fn for_graph(graph: Option<super::GraphOptions>) -> Self {
        if graph == Some(super::GraphOptions::EXACT) {
            Self::default()
        } else {
            Self::smart()
        }
    }
    pub(super) fn inspect(&mut self, root: &State) {
        if !self.fire.is_empty() {
            self.fire_origin.get_or_insert(root.depth());
        }
        self.protect_positions.clear();
        if self.positions != Positions::Auto {
            return;
        }
        static READERS: std::sync::OnceLock<BTreeSet<u32>> = std::sync::OnceLock::new();
        let readers = READERS.get_or_init(|| {
            let codes: &[u32] = include!(concat!(env!("OUT_DIR"), "/position_hints.rs"));
            codes.iter().copied().collect()
        });
        for c in &root.engine().cards {
            let script = if c.script_code != 0 {
                c.script_code
            } else {
                c.data.code
            };
            if readers.contains(&script) {
                self.protect_positions.insert(c.data.code);
            }
        }
    }
    pub fn fast() -> Self {
        Self {
            dedup_by_code: true,
            extended_equivalence: true,
            material_order: Materials::Combinations,
            commute: true,
            dominance: true,
            elide_forced: true,
            unordered: LOCATION_HAND | LOCATION_EXTRA | LOCATION_GRAVE | LOCATION_REMOVED,
            ..Self::smart()
        }
    }
    pub fn reduces(&self) -> bool {
        self.extended_equivalence
            || self.dedup_by_code
            || self.early_zones
            || self.canonical_zones
            || self.sort_field
            || self.unordered != 0
            || self.commute
            || self.material_order != Materials::Menu
            || self.positions != Positions::All
            || self.compact_sort
            || self.max_subsets.is_some()
            || self.max_width.is_some()
            || self.novelty.is_some()
            || self.burn_limit.is_some()
            || self.dominance
    }
    pub(super) fn tracks(&self) -> bool {
        !self.fire.is_empty()
            || !self.summons.is_empty()
            || !self.materials.is_empty()
            || !self.counts.is_empty()
            || !self.guard.is_empty()
            || self.max_summons.is_some()
            || self.max_actions.is_some()
            || self.max_decisions.is_some()
            || self.novelty.is_some()
            || self.optimize
            || !self.watch.is_empty()
    }
    pub(super) fn filters(&self) -> bool {
        self.dedup_by_code
            || self.early_zones
            || (self.local_choices && self.commute)
            || self.max_summons.is_some()
            || self.max_actions.is_some()
            || self.canonical_zones
            || self.positions != Positions::All
            || self.opponent != Opponent::All
            || !self.fire.is_empty()
            || self.no_activate.iter().any(|m| !m.is_empty())
            || self.no_chain.iter().any(|m| !m.is_empty())
            || self.no_self_negate
            || self.mp1_only
            || !self.no_commands.is_empty()
            || !self.guard_keep.is_empty()
            || self.compact_sort
            || self.max_subsets.is_some()
            || self.max_width.is_some()
            || !self.assign.is_empty()
            || self.material_order != Materials::Menu
            || !self.watch.is_empty()
    }
    pub fn constrained(&self) -> bool {
        self.no_activate.iter().any(|m| !m.is_empty())
            || self.no_chain.iter().any(|m| !m.is_empty())
            || self.no_self_negate
            || !self.no_commands.is_empty()
            || self.mp1_only
            || self.opponent != Opponent::All
            || !self.fire.is_empty()
            || !self.summons.is_empty()
            || !self.counts.is_empty()
            || !self.guard.is_empty()
            || !self.materials.is_empty()
            || self.max_actions.is_some()
            || self.max_decisions.is_some()
            || self.max_summons.is_some()
            || !self.target.is_empty()
            || self.burn_limit.is_some()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WatchCount {
    pub offered: u64,
    pub summoned: u64,
    pub activated: u64,
    pub negated: u64,
    pub resolved: u64,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Reductions {
    pub fusion_combinations: u64,
    pub fusion_reorders: u64,
    pub fusion_prefix_probes: u64,
    pub fusion_prefix_reuses: u64,
    pub independent_steps: u64,
    pub material_returns: u64,
    pub covered_prefixes: u64,
    pub filters: BTreeMap<String, u64>,
    pub truncated: BTreeMap<String, u64>,
    pub cuts: BTreeMap<String, u64>,
    pub cut_nodes: u64,
    pub elided: u64,
    pub material_hits: u64,
    pub state_hits: u64,
    pub dedup_checks: u64,
    pub novelty_new: u64,
    pub by_seat: [BTreeMap<u32, WatchCount>; 2],
    pub best: Option<(u32, u32, u64, i64)>,
}
impl Reductions {
    pub fn scoped(&self) -> bool {
        self.cut_nodes > 0
            || self.state_hits > 0
            || self.material_hits > 0
            || !self.truncated.is_empty()
            || !self.filters.is_empty()
    }
}

pub(super) fn canon(d: &Duel, code: u32) -> u32 {
    d.db.cards
        .get(&code)
        .map_or(code, |c| if c.alias == 0 { code } else { c.alias })
}

pub(super) const SCHEMA: &str = "
CREATE TABLE line_state(node INTEGER PRIMARY KEY REFERENCES nodes(id), body BLOB NOT NULL);
CREATE TABLE cuts(node INTEGER PRIMARY KEY REFERENCES nodes(id), reason TEXT NOT NULL);
CREATE TABLE choice_map(node INTEGER PRIMARY KEY REFERENCES nodes(id), raw_slot INTEGER, response BLOB);
CREATE TABLE omitted(parent INTEGER PRIMARY KEY REFERENCES nodes(id), detail BLOB NOT NULL);
CREATE TABLE folded(digest BLOB PRIMARY KEY, target INTEGER NOT NULL REFERENCES nodes(id)) WITHOUT ROWID;
CREATE TABLE material_choices(digest BLOB PRIMARY KEY, target INTEGER NOT NULL REFERENCES nodes(id)) WITHOUT ROWID;
CREATE TABLE iw(atom BLOB PRIMARY KEY, depth INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE ranked(node INTEGER PRIMARY KEY REFERENCES nodes(id), burned INTEGER NOT NULL, actions INTEGER NOT NULL, decisions INTEGER NOT NULL);
CREATE INDEX best_rank ON ranked(burned,actions,decisions,node);
CREATE TABLE plans(node INTEGER PRIMARY KEY REFERENCES nodes(id), body BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS active_nodes(node INTEGER PRIMARY KEY);
CREATE TABLE set_paths(node INTEGER PRIMARY KEY REFERENCES nodes(id), origin INTEGER NOT NULL, card INTEGER NOT NULL, body BLOB NOT NULL);
CREATE INDEX set_first ON set_paths(origin,card,node);
CREATE TABLE set_options(node INTEGER PRIMARY KEY REFERENCES nodes(id), body BLOB NOT NULL);
CREATE TABLE shortcuts(parent INTEGER NOT NULL REFERENCES nodes(id),raw INTEGER NOT NULL,target INTEGER NOT NULL REFERENCES nodes(id),
  steps INTEGER NOT NULL,PRIMARY KEY(parent,raw)) WITHOUT ROWID;
CREATE TABLE set_pairs(origin INTEGER NOT NULL, first INTEGER NOT NULL, second INTEGER NOT NULL,
  target INTEGER NOT NULL REFERENCES nodes(id), body BLOB NOT NULL, PRIMARY KEY(origin,first,second)) WITHOUT ROWID;
";
