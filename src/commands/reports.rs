//! 批量读取已提交轮次的报告。按累计时间加权，不平均各局的百分比或分位数。
use super::{Reader, SearchResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) fn sessions(dir: &str, batch: bool) -> SearchResult<Vec<PathBuf>> {
    if !batch {
        return Ok(vec![dir.into()]);
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.join("search.sqlite3").is_file() {
            dirs.push(path);
        }
    }
    if dirs.is_empty() {
        return Err("子目录中没有搜索记录".into());
    }
    dirs.sort();
    Ok(dirs)
}

#[derive(Default, Deserialize)]
struct Time {
    stage: String,
    calls: u64,
    ms: f64,
    max_us: f64,
}
#[derive(Default, Serialize, Deserialize)]
struct Parallel {
    computed: u64,
    computed_ms: f64,
    published: u64,
    published_ms: f64,
    unused: u64,
    unused_ms: f64,
}
#[derive(Deserialize)]
struct Scheduling {
    pipeline: Option<ygo_solver::search::Pipeline>,
}
#[derive(Deserialize)]
struct Report {
    scheduling: Scheduling,
    version: u32,
    command: String,
    run: u64,
    new_answers: u64,
    wall_ms: f64,
    first_answer_ms: Option<f64>,
    first_commit_ms: Option<f64>,
    first_terminal_ms: Option<f64>,
    first_visible_terminal_ms: Option<f64>,
    main: Vec<Time>,
    worker_lifetime_ms: f64,
    worker_phases: Vec<Time>,
    parallel: Option<Parallel>,
}
type Stages = BTreeMap<String, Time>;
fn merge(to: &mut Stages, source: Vec<Time>) {
    for t in source {
        let row = to.entry(t.stage).or_default();
        row.calls += t.calls;
        row.ms += t.ms;
        row.max_us = row.max_us.max(t.max_us);
    }
}
fn rows(stages: Stages, wall: f64) -> Vec<Value> {
    let mut items = stages.into_iter().collect::<Vec<_>>();
    items.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
    items
        .into_iter()
        .map(|(stage, t)| {
            json!({"stage":stage,"calls":t.calls,"ms":t.ms,
           "mean_us":1000.*t.ms/t.calls.max(1) as f64,"max_us":t.max_us,
           "pct":100.*t.ms/wall.max(f64::EPSILON)})
        })
        .collect()
}
fn read_run(dir: &Path, run: Option<u64>) -> SearchResult<(u64, PathBuf)> {
    let n = match run {
        Some(n) => n,
        None => Reader::open(dir)?.progress()?.run.number,
    };
    Ok((n, dir.join(format!("profile-{n:06}.json"))))
}

pub(super) fn profile(dir: &str, run: Option<u64>, batch: bool) -> SearchResult<Value> {
    if !batch {
        let (n, path) = read_run(Path::new(dir), run)?;
        let data = fs::read(path).map_err(|e| {
            format!("无法读取第 {n} 轮报告，需在该轮开启 --profile 并正常结束。{e}")
        })?;
        return Ok(serde_json::from_slice(&data)?);
    }
    let mut main = Stages::new();
    let mut workers = Stages::new();
    let mut parallel = Parallel::default();
    let mut covered = 0;
    let mut pipeline = ygo_solver::search::Pipeline::default();
    let mut recorded = 0;
    let mut memory_runs = 0;
    let mut memory_audits = 0;
    let mut cases = Vec::new();
    let mut missing = Vec::new();
    let mut wall = 0.;
    let mut lifetime = 0.;
    let mut edges = 0;
    for session in sessions(dir, true)? {
        let (n, path) = read_run(&session, run)?;
        let case = session.file_name().unwrap_or_default().to_string_lossy();
        if !path.try_exists()? {
            missing.push(json!({"case":case,"run":n}));
            continue;
        }
        let report: Report = serde_json::from_slice(&fs::read(&path)?)?;
        if report.version != 1 || report.run != n {
            return Err(format!("报告版本或轮次不匹配 {}", path.display()).into());
        }
        edges += report.new_answers;
        wall += report.wall_ms;
        lifetime += report.worker_lifetime_ms;
        if let Some(p) = report.parallel {
            covered += 1;
            parallel.computed += p.computed;
            parallel.computed_ms += p.computed_ms;
            parallel.published += p.published;
            parallel.published_ms += p.published_ms;
            parallel.unused += p.unused;
            parallel.unused_ms += p.unused_ms;
        }
        if let Some(p) = &report.scheduling.pipeline {
            recorded += 1;
            memory_runs += usize::from(p.active);
            pipeline.active |= p.active;
            pipeline.in_memory_audit |= p.in_memory_audit;
            memory_audits += usize::from(p.in_memory_audit);
            pipeline.nodes += p.nodes;
            pipeline.batches += p.batches;
            pipeline.bytes += p.bytes;
            pipeline.in_memory_reads += p.in_memory_reads;
            pipeline.field_rejections += p.field_rejections;
            pipeline.callback_rejections += p.callback_rejections;
            pipeline.selection_rejections += p.selection_rejections;
            pipeline.write_ms += p.write_ms;
            pipeline.commit_ms += p.commit_ms;
            pipeline.writer_wait_ms += p.writer_wait_ms;
            pipeline.tt_rotations += p.tt_rotations;
            pipeline.recovery_requests += p.recovery_requests;
            pipeline.recovery_batches += p.recovery_batches;
            pipeline.recovery_window = pipeline.recovery_window.max(p.recovery_window);
            pipeline.recovery_disk_reads += p.recovery_disk_reads;
            pipeline.shared_disk_reads += p.shared_disk_reads;
            pipeline.shared_recovery_steps += p.shared_recovery_steps;
            pipeline.recovered_jobs += p.recovered_jobs;
            pipeline.recovered_answers += p.recovered_answers;
            pipeline.recovery_wait_ms += p.recovery_wait_ms;
            pipeline.segments += p.segments;
            pipeline.tt_peak = pipeline.tt_peak.max(p.tt_peak);
            pipeline.memory_high_water = pipeline.memory_high_water.max(p.memory_high_water);
        }
        cases.push(json!({"case":case,"run":n,"command":report.command,"new_answers":report.new_answers,
            "pipeline":report.scheduling.pipeline,
            "wall_ms":report.wall_ms,"first_answer_ms":report.first_answer_ms,"first_commit_ms":report.first_commit_ms,
            "first_terminal_ms":report.first_terminal_ms,"first_visible_terminal_ms":report.first_visible_terminal_ms,
            "top_main":report.main.iter().take(5).map(|t|json!({"stage":t.stage,"ms":t.ms})).collect::<Vec<_>>() }));
        merge(&mut main, report.main);
        merge(&mut workers, report.worker_phases);
    }
    let unattributed = (wall - main.values().map(|m| m.ms).sum::<f64>()).max(0.);
    Ok(
        json!({"version":1,"sessions":cases,"missing":missing,"new_answers":edges,"wall_ms":wall,
        "unattributed_ms":unattributed,"main":rows(main,wall),"parallel":parallel,"parallel_sessions":covered,
        "pipeline":pipeline,"pipeline_sessions":recorded,"memory_sessions":memory_runs,"memory_audits":memory_audits,
        "worker_lifetime_ms":lifetime,"worker_phases":rows(workers,lifetime)}),
    )
}
