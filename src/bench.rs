//! 单线程、固定根。时间窗口中不做文件 IO、日志打印和批量结果的析构。
use serde_json::{Value, json};
use std::{hint::black_box, time::Instant};
use ygo_solver::{Action, Answer, Environment, Result, State, fixtures, trial};

#[cfg(feature = "allocation-meter")]
mod memory {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    struct Meter;
    #[global_allocator]
    static MEASURE: Meter = Meter;
    // SAFETY: 原样转发给同一分配器。计数器只使用无分配的原子操作。
    unsafe impl GlobalAlloc for Meter {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let p = unsafe { System.alloc(layout) };
            if !p.is_null() {
                LIVE.fetch_add(layout.size(), Relaxed);
            }
            p
        }
        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            LIVE.fetch_sub(layout.size(), Relaxed);
            unsafe { System.dealloc(p, layout) }
        }
    }
    pub fn live() -> usize {
        LIVE.load(Relaxed)
    }
}

fn measure<F>(count: usize, mut batch: F) -> Result<Value>
where
    F: FnMut(usize) -> Result<(u128, usize)>,
{
    let _ = batch(count.min(16))?;
    let mut raw = Vec::new();
    let mut work = Vec::new();
    for _ in 0..21 {
        let (nanos, steps) = batch(count)?;
        raw.push(nanos as u64);
        work.push(steps);
    }
    let mut sorted = raw.clone();
    sorted.sort_unstable();
    let median = sorted[10] as f64;
    Ok(json!({"n":count,"total_ns":raw,"answers_per_batch":work,
        "median_us_per_op":median/1000./count as f64,
        "p95_batch_mean_us_per_op":sorted[19] as f64/1000./count as f64,
        "median_ops_per_sec":count as f64*1e9/median,
        "median_answers_per_sec":work[0] as f64*1e9/median}))
}

fn retained<T>(count: usize, mut item: impl FnMut() -> Result<T>) -> Result<(u128, usize)> {
    let mut output = Vec::with_capacity(count);
    let t = Instant::now();
    for _ in 0..count {
        output.push(black_box(item()?));
    }
    let ns = t.elapsed().as_nanos();
    black_box(&output);
    Ok((ns, 0))
}

fn step_batch(
    n: usize,
    prepare: impl Fn() -> Result<(State, Action)>,
    auto: bool,
) -> Result<(u128, usize)> {
    let mut input: Vec<_> = (0..n).map(|_| prepare()).collect::<Result<_>>()?;
    let depth: usize = input.iter().map(|(s, _)| s.depth()).sum();
    let t = Instant::now();
    for (s, a) in &mut input {
        if auto {
            s.step(a)?;
        } else {
            s.step_one(a)?;
        }
    }
    let ns = t.elapsed().as_nanos();
    let after: usize = black_box(&input).iter().map(|(s, _)| s.depth()).sum();
    Ok((ns, after - depth))
}

fn snapshot_bytes<T>(item: impl Fn() -> Result<T>) -> Result<Value> {
    #[cfg(feature = "allocation-meter")]
    {
        const N: usize = 128;
        let mut all = Vec::with_capacity(N);
        let before = memory::live();
        for _ in 0..N {
            all.push(black_box(item()?));
        }
        let delta = memory::live() - before;
        black_box(&all);
        let inline = std::mem::size_of::<T>();
        let heap = delta as f64 / N as f64;
        Ok(
            json!({"held":N,"inline":inline,"heap_per_copy":heap,"marginal_bytes":heap+inline as f64}),
        )
    }
    #[cfg(not(feature = "allocation-meter"))]
    {
        let _ = item;
        Ok(Value::Null)
    }
}

pub fn atom(state: &State, index: usize, n: usize) -> Result<Value> {
    if !(1..=1024).contains(&n) {
        return Err("--samples 取 1 至 1024".into());
    }
    let action = state.action(index)?;
    let copy = measure(n, |count| retained(count, || Ok(state.snapshot())))?;
    let release = measure(n, |count| {
        let states: Vec<_> = (0..count).map(|_| state.snapshot()).collect();
        let start = Instant::now();
        drop(black_box(states));
        Ok((start.elapsed().as_nanos(), 0))
    })?;
    let first = measure(n, |count| {
        let start = Instant::now();
        for _ in 0..count {
            black_box(state.action(0)?);
        }
        Ok((start.elapsed().as_nanos(), count))
    })?;
    let step = measure(n, |count| {
        step_batch(count, || Ok((state.snapshot(), action.clone())), false)
    })?;
    let fork = measure(n, |count| {
        let (ns, _) = retained(count, || state.fork_one(&action))?;
        Ok((ns, count))
    })?;
    let cycle = measure(n, |count| {
        let start = Instant::now();
        for _ in 0..count {
            drop(black_box(state.fork_one(&action)?));
        }
        Ok((start.elapsed().as_nanos(), count))
    })?;
    Ok(
        json!({"index":index,"answer":action.answer(),"prompt":state.prompt().map(|p|&p.kind),
        "engine_options":ygo_solver::engine_options(),"copy":copy,"drop":release,"first_action":first,
        "step":step,"fork":fork,"fork_and_drop":cycle}),
    )
}
pub fn run(env: &Environment, n: usize) -> Result<Value> {
    if !(1..=2048).contains(&n) {
        return Err("每批次数须在 1 至 2048 之间".into());
    }
    let w = fixtures::ash();
    let root = trial::ash_window(env)?;
    let pass = trial::choose(&root, |x| matches!(x, Answer::Pass))?;
    let fire = trial::choose(&root, |x| matches!(x, Answer::Chain { .. }))?;
    let mut selection = root.clone();
    selection.step(&pass)?;
    let pick = selection.action(0)?;
    let prepared = || -> Result<(State, Action)> {
        let s = trial::ash_window(env)?;
        let a = trial::choose(&s, |x| matches!(x, Answer::Chain { .. }))?;
        Ok((s, a))
    };
    let mut result = json!({"scripts":env.script_count(), "cards":env.card_count(),
        "threads":1,"allocation_meter":cfg!(feature="allocation-meter"),"root_depth":root.depth(),
        "memory":{"duel":snapshot_bytes(||Ok(root.core_snapshot()))?,"state":snapshot_bytes(||Ok(root.snapshot()))?,
          "in_effect":snapshot_bytes(||Ok(selection.snapshot()))?,
          "after_fire_one":snapshot_bytes(||{let mut s=root.snapshot();s.step_one(&fire)?;Ok(s)})?,
          "after_fire_auto":snapshot_bytes(||{let mut s=root.snapshot();s.step(&fire)?;Ok(s)})?,
          "after_pick_one":snapshot_bytes(||{let mut s=selection.snapshot();s.step_one(&pick)?;Ok(s)})?}});
    if cfg!(feature = "allocation-meter") {
        return Ok(result);
    }
    result["create"] = measure(n, |k| retained(k, || env.create(&w)))?;
    result["duel_clone"] = measure(n, |k| retained(k, || Ok(root.core_snapshot())))?;
    result["state_clone"] = measure(n, |k| retained(k, || Ok(root.snapshot())))?;
    result["step_standalone"] = measure(n, |k| step_batch(k, prepared, false))?;
    result["step_shared"] = measure(n, |k| {
        step_batch(k, || Ok((root.snapshot(), fire.clone())), false)
    })?;
    result["step_effect"] = measure(n, |k| {
        step_batch(k, || Ok((selection.snapshot(), pick.clone())), false)
    })?;
    result["fork_effect"] = measure(n, |k| {
        let (ns, _) = retained(k, || selection.fork_one(&pick))?;
        Ok((ns, k))
    })?;
    result["engine_options"] = json!(ygo_solver::engine_options());
    result["menu_enumeration"] = measure(n, |k| {
        let start = Instant::now();
        let mut answers = 0;
        for _ in 0..k {
            for item in root.actions()? {
                black_box(item);
                answers += 1;
            }
        }
        Ok((start.elapsed().as_nanos(), answers))
    })?;
    result["clone_then_step"] = measure(n, |k| {
        let (ns, _) = retained(k, || {
            let mut s = root.snapshot();
            s.step_one(&fire)?;
            Ok(s)
        })?;
        Ok((ns, k))
    })?;
    result["auto_fire"] = measure(n, |k| {
        step_batch(k, || Ok((root.snapshot(), fire.clone())), true)
    })?;
    result["auto_pass"] = measure(n, |k| {
        step_batch(k, || Ok((root.snapshot(), pass.clone())), true)
    })?;
    result["fork_and_resolve"] = measure(n, |k| {
        let mut raw = 0;
        let t = Instant::now();
        for i in 0..k {
            let mut s = root.snapshot();
            s.step(if i % 2 == 0 { &fire } else { &pass })?;
            raw += s.depth() - root.depth();
            black_box(s);
        }
        Ok((t.elapsed().as_nanos(), raw))
    })?;
    let trees = n.div_ceil(96).max(1);
    let mut stats = (0, 0, 0);
    let spans = measure(trees, |count| {
        let t = Instant::now();
        let mut work = 0;
        for _ in 0..count {
            let tree = trial::small_tree(&root, ygo_solver::Mode::default(), 1000)?;
            stats = (tree.raw_edges, tree.explicit_edges, tree.leaves.len());
            work += tree.raw_edges;
            black_box(tree);
        }
        Ok((t.elapsed().as_nanos(), work))
    })?;
    result["tree"] = json!({"mode":"auto","trees_per_batch":trees,"raw_edges":stats.0,
        "scheduled_edges":stats.1,"paths":stats.2,"timing":spans});
    Ok(result)
}
