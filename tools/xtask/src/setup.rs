use super::Result;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{NamedTempFile, tempdir, tempdir_in};

#[derive(Deserialize)]
struct Source {
    repository: String,
    revision: String,
}

#[derive(Deserialize)]
struct Cards {
    #[serde(flatten)]
    source: Source,
    sha256: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Pins {
    engine: Source,
    cards: Cards,
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|err| format!("Cannot run Git in {}: {err}", dir.display()))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn fetch(dir: &Path, pin: &Source) -> Result<()> {
    eprintln!("Fetching {} @ {}", pin.repository, pin.revision);
    let url = format!("https://github.com/{}.git", pin.repository);
    git(dir, &["init", "--quiet"])?;
    git(dir, &["config", "core.autocrlf", "false"])?;
    git(dir, &["remote", "add", "origin", &url])?;
    git(
        dir,
        &[
            "fetch",
            "--quiet",
            "--depth=1",
            "--no-tags",
            "origin",
            &pin.revision,
        ],
    )?;
    Ok(())
}

fn engine(dir: &Path, pin: &Source) -> Result<()> {
    if !dir.try_exists()? {
        // Keep a failed download out of the user's checkout.
        let stage = tempdir_in(dir.parent().unwrap())?;
        let checkout = stage.path().join("engine");
        fs::create_dir(&checkout)?;
        fetch(&checkout, pin)?;
        git(
            &checkout,
            &["checkout", "--quiet", "--detach", &pin.revision],
        )?;
        fs::rename(checkout, dir)?;
    }
    if !dir.join(".git").try_exists()? {
        return Err(format!(
            "Expected a Git checkout at {}. Existing files were left untouched.",
            dir.display()
        )
        .into());
    }
    let head = String::from_utf8(git(dir, &["rev-parse", "--verify", "HEAD"])?)?;
    if head.trim() != pin.revision {
        return Err(format!(
            "Expected {} at {}, found {}. Existing files were left untouched.",
            pin.revision,
            dir.display(),
            head.trim()
        )
        .into());
    }
    Ok(())
}

fn verify(name: &str, bytes: &[u8], expected: &str) -> Result<()> {
    if format!("{:x}", Sha256::digest(bytes)) != expected {
        return Err(
            format!("Card database checksum mismatch: {name}. No files were replaced.").into(),
        );
    }
    Ok(())
}

fn card_data(dir: &Path, cards: &Cards) -> Result<()> {
    if dir.try_exists()? {
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".cdb") && !cards.sha256.contains_key(name.as_ref()) {
                return Err(format!(
                    "Unexpected database {name} in {}. Use a separate YGO_ROOT.",
                    dir.display()
                )
                .into());
            }
        }
    }
    let mut missing = Vec::new();
    for (name, checksum) in &cards.sha256 {
        if Path::new(name).file_name() != Some(name.as_ref()) || !name.ends_with(".cdb") {
            return Err(format!("Invalid database name: {name}").into());
        }
        let path = dir.join(name);
        if path.try_exists()? {
            verify(name, &fs::read(path)?, checksum)?;
        } else {
            missing.push((name, checksum));
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    // Read Git blobs without checkout filters. Validate the entire set before installing.
    let stage = tempdir()?;
    fetch(stage.path(), &cards.source)?;
    fs::create_dir_all(dir)?;
    let mut verified = Vec::new();
    for (name, checksum) in missing {
        let object = format!("{}:{name}", cards.source.revision);
        let bytes = git(stage.path(), &["cat-file", "blob", &object])?;
        verify(name, &bytes, checksum)?;
        let mut tmp = NamedTempFile::new_in(dir)?;
        tmp.write_all(&bytes)?;
        verified.push((tmp, dir.join(name)));
    }
    for (tmp, dest) in verified {
        tmp.persist_noclobber(dest)?;
    }
    Ok(())
}

pub(super) fn prepare(root: &Path) -> Result<()> {
    let pins: Pins = serde_json::from_str(include_str!("../../sources.json"))?;
    let checkout = root
        .parent()
        .ok_or("The engine needs a sibling directory")?
        .join("ygopro-core-rust");
    engine(&checkout, &pins.engine)?;
    let data = env::var_os("YGO_ROOT")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| checkout.join("data"));
    card_data(&data.join("external/BabelCDB"), &pins.cards)?;
    println!(
        "Engine {} and {} card databases ready.",
        pins.engine.revision,
        pins.cards.sha256.len()
    );
    Ok(())
}
