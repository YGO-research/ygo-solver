//! Repository tasks. Normal builds and searches do not run any Python code.
mod setup;

use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn build_solver(root: &Path) -> Result<PathBuf> {
    // Ask Cargo for the actual location, including target triples and custom target dirs.
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args([
            "build",
            "--release",
            "--locked",
            "--bin",
            "ygo-solver",
            "--message-format=json-render-diagnostics",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut exe = None;
    for line in BufReader::new(cargo.stdout.take().unwrap()).lines() {
        let msg: serde_json::Value = serde_json::from_str(&line?)?;
        if msg["reason"] == "compiler-artifact" && msg["target"]["name"] == "ygo-solver" {
            exe = msg["executable"].as_str().map(PathBuf::from);
        }
    }
    if !cargo.wait()?.success() {
        return Err("Solver build failed. Run cargo setup first.".into());
    }
    exe.ok_or_else(|| "Cargo did not report the solver executable".into())
}

fn python_task(root: &Path, script: &str, args: &[OsString], needs_solver: bool) -> Result<()> {
    let mut candidates = if cfg!(windows) {
        vec!["python", "python3"]
    } else {
        vec!["python3", "python"]
    };
    let minor = if script == "five_hands.py" {
        candidates.insert(0, "python3.14");
        14
    } else {
        10
    };
    let candidates: Vec<OsString> = match env::var_os("PYTHON") {
        Some(path) => vec![path],
        None => candidates.into_iter().map(OsString::from).collect(),
    };
    let check = format!("import sys; sys.exit(sys.version_info < (3, {minor}))");
    let python = candidates
        .iter()
        .find(|name| {
            Command::new(name)
                .args(["-c", &check])
                .status()
                .is_ok_and(|s| s.success())
        })
        .ok_or_else(|| {
            format!("This task needs Python 3.{minor} or newer. Set PYTHON to its executable.")
        })?;
    let mut cmd = Command::new(python);
    cmd.current_dir(root)
        .args(["-X", "utf8", "-B"])
        .arg(root.join("tools").join(script));
    if needs_solver
        && !args.iter().any(|a| {
            a == "--exe" || a == "--help" || a == "-h" || a.to_string_lossy().starts_with("--exe=")
        })
    {
        cmd.arg("--exe").arg(build_solver(root)?);
    }
    if !cmd.args(args).status()?.success() {
        return Err(format!("{script} failed").into());
    }
    Ok(())
}

fn run() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.first().and_then(|arg| arg.to_str()) {
        Some("setup") if args.len() == 1 => setup::prepare(root),
        Some("deck-check") => python_task(root, "check_decks.py", &args[1..], true),
        Some("hands") => python_task(root, "search_hands.py", &args[1..], true),
        Some("replay-example") => python_task(root, "replay_example.py", &args[1..], true),
        Some("extract-hands") => python_task(root, "five_hands.py", &args[1..], false),
        Some("plot-benchmarks") => python_task(root, "plot_benchmarks.py", &args[1..], false),
        _ => Err("Usage: cargo setup | deck-check | hands | replay-example | extract-hands | plot-benchmarks".into()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
