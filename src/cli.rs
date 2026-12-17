use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};
use ygo_solver::{
    Checkpoint, Environment, Mode, Result, State, World, fixtures, search::profile, trial,
};

const HELP: &str = r#"YGO Solver · 游戏王单回合求解器，席位与动作下标从 0 起
  ygo-solver search data/examples/mo-ye.json runs/mo-ye --summary
  ygo-solver find runs/mo-ye "69248256+0:8:14821890" --terminal --summary
  --summary 在 search、resume、branch、extend、status、scenes、find、trace、inspect、step 中显示简表，默认输出 JSON
  ygo-solver demo [新目录]               搜索灰流丽响应和手限弃牌的回合末路径
  ygo-solver inspect <样例或文件> [选项]  查看状态和下一页动作
  ygo-solver step <样例或文件> <序号> <新文件> [--single]
  ygo-solver prefix <记录> <原始回答数> <新文件>
  ygo-solver verify <记录>               从起局独立重放并校验
  ygo-solver bench [每批次数]            单线程基准，输出 JSON
  ygo-solver atom <目录> <节点> [--action N] [--samples N] 实局单步、分支、回收和菜单耗时
  ygo-solver serve                      常驻本地进程，每行传一个 JSON 参数数组，返回一行结果
  ygo-solver probe <多起局文件> <新目录> 搜索前三层分叉并导出可继续的快照
  可加 --profile 分开查看环境启动、快照恢复、动作推进和输出准备的耗时
样例  ash 为灰流丽响应，opponent 为灰流丽与神之宣告同时可用的窗口，opening 为增援起局，discard 为手限，gunkan 为对手选卡名，flames 为对手选和，fusion 为固定素材的融合落点
      gear 为允许首回合战斗、对手盖放 Transmission Gear 的起局
文件  可使用起局 World JSON 或本程序保存的 Checkpoint JSON
选项  --single 每处真实询问都停，--offset N 跳过前 N 项，--limit N 每页显示的项数
记录  包含双方私有信息，离线研究用。输出路径须未被使用。"#;

fn number(s: &str) -> Result<usize> {
    s.parse::<usize>()
        .map_err(|_| format!("需要非负整数，收到 {s}"))
}
fn flag(args: &[String], key: &str, default: usize) -> Result<usize> {
    match args.iter().position(|x| x == key) {
        Some(i) => number(args.get(i + 1).ok_or_else(|| format!("{key} 缺少数值"))?),
        None => Ok(default),
    }
}
fn read(path: &str) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| format!("无法读取 {path}，{e}"))
}
fn record(path: &str) -> Result<Checkpoint> {
    serde_json::from_slice(&read(path)?).map_err(|e| format!("记录格式错误 {e}"))
}
fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut out =
        fs::File::create_new(path).map_err(|e| format!("无法新建 {}，{e}", path.display()))?;
    out.write_all(bytes)
        .and_then(|_| out.flush())
        .map_err(|e| e.to_string())
}
pub(crate) fn save_json(path: &Path, data: &impl serde::Serialize) -> Result<()> {
    let _span = profile::span("json_write");
    save(path, &serde_json::to_vec(data).map_err(|e| e.to_string())?)
}

pub(crate) fn open(env: &Environment, which: &str, mode: Mode) -> Result<State> {
    match which {
        "ash" => trial::ash_window(env),
        "opponent" => {
            let mut s = env.create(&fixtures::opponent())?;
            trial::activate(&mut s, fixtures::ROTA)?;
            Ok(s)
        }
        "opening" => env.create_with(&fixtures::ash(), mode),
        "gear" => env.create_with(&fixtures::gear(), mode),
        "discard" => env.create_with(&fixtures::discard(), mode),
        "gunkan" => {
            let mut s = env.create(&fixtures::gunkan())?;
            trial::activate(&mut s, fixtures::GUNKAN)?;
            trial::activate(&mut s, fixtures::GUNKAN)?;
            Ok(s)
        }
        "fusion" => {
            let mut s = env.create(&fixtures::fusion())?;
            trial::activate(&mut s, 24094653)?;
            Ok(s)
        }
        "flames" => {
            let mut s = env.create(&fixtures::flames(4000))?;
            trial::activate(&mut s, fixtures::FLAMES)?;
            Ok(s)
        }
        _ => {
            let b = read(which)?;
            let parsed: Value = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
            if parsed.get("world").is_some() {
                let r: Checkpoint = serde_json::from_value(parsed).map_err(|e| e.to_string())?;
                env.restore(&r)
            } else {
                let w: World = serde_json::from_value(parsed).map_err(|e| e.to_string())?;
                env.create_with(&w, mode)
            }
        }
    }
}

pub(crate) fn show(s: &State, offset: usize, limit: usize) -> Result<Value> {
    let _span = profile::span("show_node");
    let mut choices = s.actions()?.enumerate().skip(offset);
    let page: Vec<_> = choices
        .by_ref()
        .take(limit)
        .map(|(index, a)| {
            json!({
                "index":index,"answer":a.answer(),"response":a.response()
            })
        })
        .collect();
    Ok(
        json!({"raw_depth":s.depth(),"stop":s.stop(),"prompt":s.prompt(),
        "board":s.board(),"actions":page,"has_more":choices.next().is_some()}),
    )
}

fn demo(env: &Environment, dir: Option<&String>) -> Result<Value> {
    let root = trial::ash_window(env)?;
    let tree = trial::small_tree(&root, Mode::default(), 10000)?;
    let seven = env.create_with(&fixtures::discard(), Mode::Single)?;
    let hand = trial::small_tree(&seven, Mode::default(), 1000)?;
    // 从同一次遍历中选出三个示例，无需再走一轮。
    let mut routes = Vec::new();
    for (label, target) in [
        ("ash", None),
        ("target-a", Some(fixtures::TARGETS[0])),
        ("target-b", Some(fixtures::TARGETS[1])),
    ] {
        let leaf = tree
            .leaves
            .iter()
            .find(|cp| match target {
                None => cp
                    .board
                    .codes(1, ygo_core::constants::LOCATION_GRAVE)
                    .contains(&fixtures::ASH),
                Some(code) => cp
                    .board
                    .codes(0, ygo_core::constants::LOCATION_HAND)
                    .contains(&code),
            })
            .ok_or_else(|| format!("未找到演示路径 {label}"))?;
        routes.push((label, leaf));
    }
    let mut out = json!({
        "cards":env.card_count(),"scripts":env.script_count(),
        "window":root.prompt(),"branches":routes.iter().map(|(label,cp)|json!({
            "path":label, "raw_depth":cp.frames.len(),"stop":cp.stop,
            "hand":cp.board.codes(0,2),"opponent_grave":cp.board.codes(1,16)
        })).collect::<Vec<_>>(),
        "ash_turn":{"paths":tree.leaves.len(),"forks":tree.branches,
            "raw_edges":tree.raw_edges,"explicit_edges":tree.explicit_edges},
        "discard":{"paths":hand.leaves.len(),"raw_edges":hand.raw_edges,"explicit_edges":hand.explicit_edges},
        "mode":"auto",
    });
    if let Some(folder) = dir {
        let p = PathBuf::from(folder);
        fs::create_dir(&p).map_err(|e| format!("需要一个未被占用的新目录 {folder}，{e}"))?;
        save_json(
            &p.join("extra-worlds.json"),
            &json!({
                "opponent":fixtures::opponent(), "counter":fixtures::counter_ash(),
                "fusion":fixtures::fusion(), "gunkan":fixtures::gunkan(),
                "life-change":fixtures::life_change(),
            }),
        )?;
        save_json(&p.join("world.json"), &fixtures::ash())?;
        save_json(&p.join("window.json"), &root.checkpoint())?;
        for (label, route) in &routes {
            save_json(&p.join(format!("{label}.json")), route)?;
        }
        let mut manifest = Vec::new();
        for (kind, t) in [("ash", &tree), ("discard", &hand)] {
            for (index, leaf) in t.leaves.iter().enumerate() {
                let id = format!("{kind}-{index:04}");
                save_json(&p.join(format!("{id}.json")), leaf)?;
                manifest.push(json!({"case":id,"answers":leaf.frames.len(),"stop":leaf.stop}));
            }
        }
        save_json(&p.join("manifest.json"), &manifest)?;
        save_json(&p.join("summary.json"), &out)?;
        out["saved"] = json!(folder);
    }
    Ok(out)
}

/// 每条分支执行一次。只在终止或达到第三层真实分叉后保存快照。
fn probe(env: &Environment, input: &str, output: &str) -> Result<Value> {
    use std::collections::BTreeMap;
    use ygo_solver::{Answer, Stop};
    let worlds: BTreeMap<String, World> =
        serde_json::from_slice(&read(input)?).map_err(|e| e.to_string())?;
    let out = PathBuf::from(output);
    fs::create_dir(&out).map_err(|e| e.to_string())?;
    let mut report = BTreeMap::new();
    let mut manifest = Vec::new();
    for (name, w) in worlds {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("样例名只允许字母、数字、横线与下划线".into());
        }
        let root = env.create(&w)?;
        for seat in 0..2 {
            if root.board().codes(seat as u8, 2)
                != w.players[seat].main[..w.players[seat].opening as usize]
            {
                return Err(format!("{name} 第 {seat} 席起手不一致"));
            }
        }
        let mut todo = vec![(root, 0)];
        let (mut raw, mut branches, mut windows, mut ash, mut steps, mut front, mut terminal) =
            (0, 0, 0, 0, 0, 0, 0);
        while let Some((state, depth)) = todo.pop() {
            let Some(p) = state.prompt() else {
                return Err("待展开节点没有提示".into());
            };
            let opponent = p.seat == 1;
            windows += usize::from(opponent);
            branches += 1;
            for action in state.actions()? {
                steps += 1;
                if steps > 25000 {
                    return Err(format!("{name} 超过三层搜索的动作预算"));
                }
                ash += usize::from(
                    opponent
                        && matches!(action.answer(),Answer::Chain{source,..} if source.code==fixtures::ASH),
                );
                let mut child = state.clone();
                child.step(&action)?;
                raw += child.depth() - state.depth();
                let endpoint = match child.stop() {
                    Stop::Waiting if depth < 2 => false,
                    Stop::Waiting => {
                        front += 1;
                        true
                    }
                    Stop::Win { .. } | Stop::TurnEnd { .. } => {
                        terminal += 1;
                        true
                    }
                    other => return Err(format!("遇到未完成的状态 {other:?}")),
                };
                if endpoint {
                    let cp = child.checkpoint();
                    let id = format!("{name}-{steps:05}");
                    save_json(&out.join(format!("{id}.json")), &cp)?;
                    manifest.push(json!({"case":id,"answers":cp.frames.len(),"stop":cp.stop}));
                } else {
                    todo.push((child, depth + 1));
                }
            }
        }
        report.insert(
            name,
            json!({"forks":branches,"opponent_forks":windows,"ash_responses":ash,
            "explicit_edges":steps,"raw_edges":raw,"frontier":front,"terminal":terminal}),
        );
    }
    let result = json!({"branch_depth":3,"cases":report,"snapshots":manifest.len()});
    save_json(&out.join("manifest.json"), &manifest)?;
    save_json(&out.join("summary.json"), &result)?;
    Ok(result)
}

pub(crate) fn environment_once() -> Result<Environment> {
    static ENV: std::sync::OnceLock<Environment> = std::sync::OnceLock::new();
    if let Some(env) = ENV.get() {
        return Ok(env.clone());
    }
    let env = Environment::load()?;
    Ok(ENV.get_or_init(|| env).clone())
}
fn serve() -> Result<()> {
    use std::io::BufRead;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let started = std::time::Instant::now();
        let result = serde_json::from_str::<Vec<String>>(&line)
            .map_err(|e| e.to_string())
            .and_then(|args| {
                if args.is_empty() || args[0] == "serve" {
                    return Err("需要一条本地查询或搜索命令".into());
                }
                crate::commands::run(&args).map_err(|e| e.to_string())
            });
        let ms = started.elapsed().as_secs_f64() * 1000.;
        let response = match result {
            Ok(v) => json!({"ok":true,"elapsed_ms":ms,"result":v}),
            Err(e) => json!({"ok":false,"elapsed_ms":ms,"error":e}),
        };
        serde_json::to_writer(&mut out, &response).map_err(|e| e.to_string())?;
        out.write_all(b"\n")
            .and_then(|_| out.flush())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub fn run() -> Result<()> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    let brief = args.iter().any(|a| a == "--summary");
    if brief {
        args.retain(|a| a != "--summary");
    }
    let Some(cmd) = args.first().map(String::as_str) else {
        println!("{HELP}\n\n{}", crate::commands::HELP);
        return Ok(());
    };
    if ["help", "-h", "--help"].contains(&cmd) {
        println!("{HELP}\n\n{}", crate::commands::HELP);
        return Ok(());
    }
    if brief && !crate::summary::supports(cmd) {
        return Err(format!("{cmd} 不支持 --summary"));
    }
    if cmd == "serve" && args.len() == 1 {
        return serve();
    }
    let output = crate::commands::run(&args).map_err(|e| e.to_string())?;
    if brief {
        crate::summary::print(cmd, &output);
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

pub(crate) fn environment(args: &[String]) -> Result<Value> {
    let cmd = args[0].as_str();
    let env = environment_once()?;
    let mode = if args.iter().any(|x| x == "--single") {
        Mode::Single
    } else {
        Mode::default()
    };
    let get = |i: usize| {
        args.get(i)
            .map(String::as_str)
            .ok_or_else(|| HELP.to_owned())
    };
    let output = match cmd {
        "demo" if args.len() <= 2 => demo(&env, args.get(1))?,
        "probe" if args.len() == 3 => probe(&env, get(1)?, get(2)?)?,
        "inspect" => {
            let state = profile::timed("input_root", || open(&env, get(1)?, mode))?;
            show(
                &state,
                flag(args, "--offset", 0)?,
                flag(args, "--limit", 32)?,
            )?
        }
        "step" => {
            let mut s = profile::timed("input_root", || open(&env, get(1)?, mode))?;
            let action = profile::timed("generate_actions", || s.action(number(get(2)?)?))?;
            profile::timed("manual_step", || s.step_with(&action, mode))?;
            save_json(Path::new(get(3)?), &s.checkpoint())?;
            show(&s, 0, 32)?
        }
        "prefix" if args.len() == 4 => {
            let cp = profile::timed("read_snapshot", || record(get(1)?))?;
            let s = profile::timed("restore_snapshot", || {
                env.restore_prefix(&cp, number(get(2)?)?)
            })?;
            save_json(Path::new(get(3)?), &s.checkpoint())?;
            show(&s, 0, 32)?
        }
        "verify" if args.len() == 2 => {
            let cp = profile::timed("read_snapshot", || record(get(1)?))?;
            let state = profile::timed("restore_snapshot", || env.restore(&cp))?;
            json!({"verified":true,"stop":state.stop(),"depth":state.depth()})
        }
        "bench" if args.len() <= 2 => crate::bench::run(
            &env,
            args.get(1).map(|s| number(s)).transpose()?.unwrap_or(256),
        )?,
        _ => return Err(HELP.to_owned()),
    };
    Ok(output)
}
