//! 构建和运行时使用同一份卡库路径约定。
use std::path::{Path, PathBuf};

pub fn card_dir() -> PathBuf {
    let root = std::env::var_os("YGO_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("ygopro-core-rust/data")
        });
    root.join("external/BabelCDB")
}
