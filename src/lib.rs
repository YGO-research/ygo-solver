//! 可分叉的单回合环境。工作线程间只传独立写时复制的对局，跨进程使用逐步记录。
mod actions;
#[path = "../catalog.rs"]
mod catalog;
mod cursor;
pub mod fixtures;
pub mod search;
mod state;
pub mod trial;
mod world;

pub use actions::{Action, Answer, Command, Entity, Prompt, Zone};
pub use state::{Board, Checkpoint, Frame, Mode, State, Stop};
pub use world::{Environment, Player, SetupCard, World};
pub type Result<T> = std::result::Result<T, String>;

/// 只切换内存表示和计算复用，所有分支使用同一份对局规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct EngineOptions {
    pub rule_cache: bool,
    pub deck_plan: bool,
    pub burst: bool,
    pub defer_scope: bool,
    pub packed_cards: bool,
    pub shared_tables: bool,
    pub effect_cache: bool,
    pub material_cache: bool,
    pub direct_fork: bool,
    pub parallel_keys: bool,
    pub parallel_fusion: bool,
}
impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            rule_cache: true,
            deck_plan: true,
            burst: true,
            defer_scope: true,
            packed_cards: true,
            shared_tables: true,
            effect_cache: true,
            material_cache: true,
            direct_fork: true,
            parallel_keys: true,
            parallel_fusion: true,
        }
    }
}
static ENGINE: std::sync::OnceLock<EngineOptions> = std::sync::OnceLock::new();
pub fn configure_engine(mut options: EngineOptions) -> Result<()> {
    options.deck_plan &= options.shared_tables && options.rule_cache;
    let selected = ENGINE.get_or_init(|| {
        ygo_core::search_fast::configure(options.rule_cache);
        ygo_core::scope::enable_prefix_cache(options.effect_cache);
        ygo_core::scope::enable_material_cache(options.effect_cache && options.material_cache);
        options
    });
    if selected != &options {
        return Err("同一进程的引擎选项必须保持一致".into());
    }
    Ok(())
}
pub fn engine_options() -> EngineOptions {
    *ENGINE.get_or_init(|| {
        let options = EngineOptions::default();
        ygo_core::search_fast::configure(options.rule_cache);
        ygo_core::scope::enable_prefix_cache(options.effect_cache);
        ygo_core::scope::enable_material_cache(options.effect_cache && options.material_cache);
        options
    })
}
#[cfg(test)]
mod checks;
#[cfg(test)]
mod protocol_tests;
