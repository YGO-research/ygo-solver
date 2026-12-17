//! 固定世界的持久化搜索。规则推进可并行，入图、判等和事务提交有唯一顺序。
//! 不根据场面投影删边，不把未展开节点或运行异常标为“已穷尽”。
mod cache;
mod checkpoint;
mod choices;
mod codec;
mod driver;
mod endings;
mod focus;
mod goal;
mod graph;
mod import;
mod memory;
mod os;
mod page;
mod pool;
pub mod profile;
mod query;
mod recovery;
mod review;
mod rules;
mod steps;
mod store;
mod subtree;
mod view;

use crate::{Environment, State};
pub use choices::ChoiceStats;
pub use focus::{Focus, MoveTo};
pub use goal::{Goal, Need};
pub use graph::{GraphOptions, OrderPolicy, RandomPolicy, ZonePolicy};
pub use memory::{Pipeline, Storage};
pub use os::ConsoleGuard;
pub use query::{Filter, Reader, request_pause};
pub use review::Review;
pub use rules::{Materials, Opponent, Positions, Reductions, Rules};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub use steps::StepStats;
pub use view::Scene;

pub type SearchResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Result<T> = SearchResult<T>;
pub type NodeId = i64;
const MIB: u64 = 1024 * 1024;
const FORMAT: i64 = 4;
const APPLICATION_ID: i64 = 0x59474f32;

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 每次调用的增量预算，0 条边表示只建根或只读取当前进度。不限深度。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Limits {
    pub storage: Storage,
    pub edges: Option<u64>,
    pub ms: Option<u64>,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub graph_mb: u64,
    pub cache_nodes: usize,
    pub cost_cache: bool,
    pub adaptive_cache: bool,
    pub view_cache_mb: u64,
    pub commit_ms: u64,
    pub async_checkpoint: bool,
    pub wal_batches: u32,
    pub prefetch_forced: usize,
    pub subtree: usize,
    pub replay_ahead: usize,
    pub auto_replay: bool,
    pub progress_ms: u64,
    pub retry: bool,
    pub threads: usize,
    pub auto_threads: bool,
    pub parents: usize,
    pub tt_mb: u64,
}
impl Limits {
    /// 短调用无法长期摊薄预取和大事务的启动与收尾开销。
    pub fn short(self) -> bool {
        self.edges.is_some_and(|n| n <= 65_536) || self.ms.is_some_and(|t| t <= 1000)
    }
}
impl Default for Limits {
    fn default() -> Self {
        static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        Self {
            storage: Storage::Auto,
            edges: None,
            ms: None,
            memory_mb: 512,
            disk_mb: 2048,
            graph_mb: 0,
            cache_nodes: 4096,
            cost_cache: true,
            adaptive_cache: true,
            view_cache_mb: 4,
            commit_ms: 160,
            async_checkpoint: true,
            wal_batches: 2,
            prefetch_forced: 8,
            subtree: 1536,
            replay_ahead: 8,
            auto_replay: true,
            progress_ms: 1000,
            retry: false,
            auto_threads: false,
            threads: *THREADS
                .get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(6))),
            parents: 0,
            tt_mb: 32,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Stats {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<Focus>,
    pub ahead: u64,
    pub expanded_alternatives: u64,
    pub expanded_links: u64,
    pub scene_cache_hits: u64,
    pub scene_updates_saved: u64,
    pub anchor_refreshes: u64,
    pub anchor_evictions: u64,
    pub keyframes: cache::KeyframeStats,
    pub cold_replay_ns: u64,
    pub rules: Rules,
    pub reductions: Reductions,
    pub parallel_steps: u64,
    pub speculative_steps: u64,
    pub nodes: u64,
    pub edges: u64,
    pub frame_refs: u64,
    pub frame_bytes_saved: u64,
    pub forced: u64,
    pub decision_edges: u64,
    pub by_seat: [u64; 2],
    pub decision_by_seat: [u64; 2],
    pub turns: u64,
    pub wins: u64,
    pub pending: u64,
    pub blocked: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<graph::GraphStats>,
    /// 树模式没有置换表，只保存判断局部选格和表示形式需要的起局信息。
    #[serde(skip_serializing_if = "Option::is_none")]
    tree_sensitivity: Option<graph::policy::Sensitivity>,
    pub closed: u64,
    pub forks: u64,
    pub forks_by_seat: [u64; 2],
    pub max_width: u64,
    pub width_lower_bound: u64,
    pub empty_chain_passes: u64,
    pub excluded_hand_shuffles: u64,
    pub max_raw_depth: u64,
    pub max_decision_depth: u64,
    pub midpoints: u64,
    pub scenes: u64,
    pub end_scenes: u64,
    pub probe_yields: u64,
    pub dispatches: u64,
    pub local_jobs: u64,
    pub replays: u64,
    pub replayed_edges: u64,
    pub hot_hits: u64,
    pub evictions: u64,
    pub prefix_hits: u64,
    pub prefix_stores: u64,
    pub ticket: u64,
    pub elapsed_ms: u64,
    pub peak_private: u64,
    pub peak_resident: u64,
}
impl Stats {
    pub fn available(&self) -> u64 {
        self.focus.as_ref().map_or(self.pending, |f| f.pending)
    }
    pub fn stalled(&self) -> u64 {
        self.focus.as_ref().map_or(self.blocked, |f| f.blocked)
    }
    pub fn scoped(&self) -> bool {
        self.rules.constrained()
            || self.reductions.scoped()
            || self.graph.as_ref().is_some_and(|g| g.scoped())
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Run {
    pub subtree: subtree::Counts,
    pub pipeline: Pipeline,
    pub checkpoints: Option<checkpoint::Checkpoints>,
    pub prefetched_forced: u64,
    pub parent_claims: u64,
    pub parents_returned: u64,
    pub max_active_parents: usize,
    pub cross_parent_steps: u64,
    pub published_by_worker: Vec<u64>,
    pub computed_by_worker: Vec<u64>,
    pub number: u64,
    pub started_unix_ms: u64,
    pub updated_unix_ms: u64,
    pub status: String,
    pub reason: String,
    pub pid: u32,
    pub limits: Limits,
    pub start_edges: u64,
    pub elapsed_ms: u64,
    pub rate: f64,
    pub interval_rate: f64,
    pub resident: u64,
    pub private: u64,
    pub hot_nodes: usize,
    pub last_error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub origin_depth: usize,
    pub imported_edges: u64,
    pub imported_leaves: u64,
    pub imported_pending: u64,
    pub run: Run,
    pub total: Stats,
}
impl Progress {
    fn new(root: &State) -> Self {
        let mut p = Self {
            origin_depth: root.depth(),
            imported_edges: 0,
            imported_leaves: 0,
            imported_pending: 0,
            run: Run::default(),
            total: Stats::default(),
        };
        p.run.status = "paused".into();
        p.run.reason = "created".into();
        p
    }
}

pub struct Session {
    dir: PathBuf,
    db: Connection,
    root: State,
    _writer: File,
}
impl Session {
    pub fn create(dir: impl AsRef<Path>, root: State) -> Result<Self> {
        Self::create_with(dir, root, Some(GraphOptions::default()))
    }
    pub fn create_with(
        dir: impl AsRef<Path>,
        root: State,
        graph: Option<GraphOptions>,
    ) -> Result<Self> {
        Self::with_rules(dir, root, graph, Rules::for_graph(graph))
    }
    pub fn with_rules(
        dir: impl AsRef<Path>,
        root: State,
        graph: Option<GraphOptions>,
        rules: Rules,
    ) -> Result<Self> {
        rules.validate()?;
        Self::prepare(dir, root, false, graph, rules)
    }
    fn prepare(
        dir: impl AsRef<Path>,
        root: State,
        importing: bool,
        graph: Option<GraphOptions>,
        rules: Rules,
    ) -> Result<Self> {
        let dir = dir.as_ref();
        if matches!(root.stop(), crate::Stop::Failed(_)) {
            return Err("不能从执行失败的对象创建搜索".into());
        }
        if let Some(p) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(p)?;
        }
        fs::create_dir(dir).map_err(|e| format!("搜索目录需要是新路径 {}。{e}", dir.display()))?;
        let writer = os::writer(dir, true)?;
        let db = store::open(dir, true, false)?;
        store::initialize(&db, &root, importing, graph, rules)?;
        Ok(Self {
            dir: dir.into(),
            db,
            root,
            _writer: writer,
        })
    }
    pub fn resume(env: &Environment, dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let writer = os::writer(dir, false)?;
        let db = store::open(dir, false, false)?;
        let progress = store::progress(&db)?;
        if progress.run.status == "importing" {
            return Err("上次导入没有完成。请保留原快照，换新目录重新 extend。".into());
        }
        let root = store::root(&db, env)?;
        Ok(Self {
            dir: dir.into(),
            db,
            root,
            _writer: writer,
        })
    }
    pub fn run(&self, limits: Limits, progress: impl FnMut(&Progress)) -> Result<Progress> {
        driver::run(self, limits, progress)
    }
    pub fn current_summary(&self, p: &Progress) -> Result<serde_json::Value> {
        let mut summary = focus::summary(&self.db, p)?;
        endings::counts(&self.db, p, &mut summary, false)?;
        Ok(summary)
    }
}
