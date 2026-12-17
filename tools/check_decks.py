"""整副牌的双边搜索等价检查。直接调用本机发行版，不需要额外服务。

默认跑两份完整严格图、五个中途节点的完整后续、五副牌的三种起局和五场双方完整牌组对局。
--all 加入特殊素材等起局。
--layouts 单独比较各模式的终场资源与约简回答。有限路线的完整起局也检查树模式。
--baseline 可指定上轮可执行文件。默认对照组只关掉本轮的卡组预计算。
"""
import argparse
from array import array
from contextlib import closing
import json
import os
from pathlib import Path
import signal
import sqlite3
from statistics import median
import subprocess
import sysconfig
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "target" / "release" / ("ygo-solver" + (sysconfig.get_config_var("EXE") or ""))
CASES = ROOT / "data" / "deck_cases.json"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def connect(folder):
    uri = (folder / "search.sqlite3").resolve().as_uri() + "?mode=ro"
    return sqlite3.connect(uri, uri=True)


def root_state(db):
    return json.loads(db.execute("SELECT root FROM session").fetchone()[0])


def responses(db):
    # 同一帧可能直接保存，也可能指向更早的节点。只比较实际的回答内容。
    frames = [None]
    for node, body in db.execute("SELECT id, frame FROM nodes WHERE id > 0 ORDER BY id"):
        require(node == len(frames), f"回答序号不连续 {node}")
        if len(body) == 9 and body[0] == 0:
            source = int.from_bytes(body[1:], "little")
            require(0 < source < node, f"无效回答引用 {node}")
            body = frames[source]
        frames.append(body)
        yield body


def same_tables(left, right):
    # 限步时保留同样的领取顺序和队列游标。
    with closing(connect(left)) as db:
        uri = (right / "search.sqlite3").resolve().as_uri() + "?mode=ro"
        db.execute("ATTACH DATABASE ? AS other", (uri,))
        cols = ("parent", "slot", "actor", "forced", "scene", "prompt",
                "width", "kind", "seat", "raw_depth", "decision_depth")
        mismatch = " OR ".join(f"a.{k} IS NOT b.{k}" for k in cols)
        row = db.execute("SELECT a.id,a.parent,a.slot,a.prompt,b.prompt "
                         "FROM nodes a LEFT JOIN other.nodes b ON a.id=b.id "
                         f"WHERE b.id IS NULL OR {mismatch} ORDER BY a.id LIMIT 1").fetchone()
        require(row is None, f"回答记录不同，节点、父节点、下标、两侧提示为 {row}")
        require(db.execute("SELECT (SELECT count(*) FROM nodes) = "
                           "(SELECT count(*) FROM other.nodes)").fetchone()[0], "节点总数不同")
        for table in ("views", "moments", "redirects", "choice_map", "shortcuts",
                      "omitted", "cuts", "jobs", "folded", "material_choices", "dialogs",
                      "equivalent_choices", "set_paths", "set_options", "set_pairs", "line_state"):
            for a, b in (("main", "other"), ("other", "main")):
                found = db.execute(f"SELECT * FROM {a}.{table} EXCEPT "
                                   f"SELECT * FROM {b}.{table} LIMIT 1").fetchone()
                require(found is None, f"{table} 存在单侧记录，首列为 {found and found[0]}")


def same_scenes(left, right):
    # 直接比较有序场面和终场标志，不要求节点编号或访问次数相同。
    query = "SELECT body, ends > 0 FROM views ORDER BY body"
    for index, (a, b) in enumerate(zip(left.execute(query), right.execute(query), strict=True)):
        require(a == b, f"第 {index + 1} 个场面或终场标记不同")


def number(pool, value):
    # 字典比较整个内容。两张图共用编号表，不能分别给不同内容分配相同编号。
    return pool.setdefault(value, len(pool) + 1)


class Graph:
    """只存图的邻接关系与完整行为的字典编号，允许两侧合流位置不同。"""

    def __init__(self, db, kinds, frames, views, changes):
        n = db.execute("SELECT count(*) FROM nodes").fetchone()[0]
        self.head = array("i", [-1]) * n
        self.prev = array("i", [-1]) * n
        self.to = array("I", range(n))
        self.menu = array("I", [0]) * n
        self.frame = array("I", [0]) * n
        self.scene = array("I", [0]) * n
        self.during = array("I", [0]) * n
        self.actor = bytearray(n)
        self.slots = array("i", [-1]) * n
        widths = array("i", [0]) * n
        for table in ("choice_map", "shortcuts"):
            require(not db.execute(f"SELECT 1 FROM {table} LIMIT 1").fetchone(),
                    f"严格图意外包含 {table}")
        refs = {i: number(views, raw) for i, raw in db.execute("SELECT id,body FROM views")}
        read = ("SELECT id,parent,slot,actor,forced,kind,seat,prompt,scene,frame,width "
                "FROM nodes ORDER BY id")
        for j, parent, slot, actor, forced, kind, seat, prompt, sc, body, width in db.execute(read):
            require(kind in ("wait", "end", "win", "link") and
                    (kind == "wait") == (width is not None), f"未封闭或非法节点 {j}")
            self.scene[j] = refs[sc]
            if kind != "link":
                self.menu[j] = number(kinds, (kind, seat, prompt, width, refs[sc]))
            widths[j] = width or 0
            if not j:
                continue
            require(0 <= parent < j, f"父链损坏 {j}")
            if len(body) == 9 and body[0] == 0:
                source = int.from_bytes(body[1:], "little")
                require(0 < source < j and self.frame[source], f"无效回答引用 {j}")
                self.frame[j] = self.frame[source]
            else:
                self.frame[j] = number(frames, body)
            prev = self.head[parent]
            require(slot == (self.slots[prev] + 1 if prev != -1 else 0), f"菜单下标跳号 {parent}")
            self.prev[j], self.head[parent] = prev, j
            self.slots[j], self.actor[j] = slot, 2 * actor + forced
        for j, t in db.execute("SELECT node,target FROM redirects"):
            require(0 <= t < j and not self.menu[j] and self.menu[t]
                    and self.scene[j] == self.scene[t], f"合流入口损坏 {j}")
            self.to[j] = t
        for j, last in enumerate(self.head):
            count = self.slots[last] + 1 if last != -1 else 0
            require(self.menu[self.to[j]] and count == widths[j], f"合流或菜单宽度错误 {j}")
        for j, at, sc in db.execute("SELECT node,at,scene FROM moments ORDER BY node,at"):
            self.during[j] = number(changes, (self.during[j], at, refs[sc]))

    def response(self, i):
        return self.slots[i], self.actor[i], self.frame[i], self.scene[i], self.during[i]


def compare_graphs(a, b):
    tables = ({}, {}, {}, {})
    x, y = Graph(a, *tables), Graph(b, *tables)
    seen, pending = set(), [(0, 0)]
    checked = 0
    while pending:
        u, v = pending.pop()
        key = u * len(y.head) + v
        if key in seen:
            continue
        seen.add(key)
        require(x.menu[u] == y.menu[v], f"待答菜单或终场不同 {u} / {v}")
        i, j = x.head[u], y.head[v]
        while i != -1 and j != -1:
            require(x.response(i) == y.response(j),
                    f"入边 {i} / {j} 不同，父节点 {u} / {v}，下标 {x.slots[i]}")
            pending.append((x.to[i], y.to[j]))
            checked += 1
            i, j = x.prev[i], y.prev[j]
        require(i == j, f"可用动作数不同 {u} / {v}")
    return {"state_pairs": len(seen), "answer_pairs": checked}


def compare(a, b, full):
    with closing(connect(a)) as left, closing(connect(b)) as right:
        require(root_state(left) == root_state(right), "两侧起局、初始事件或输入前缀不同")
        if full:
            same_scenes(left, right)
            return compare_graphs(left, right)
        for node, (x, y) in enumerate(zip(responses(left), responses(right), strict=True), 1):
            require(x == y, f"节点 {node} 的回答帧不同")
    same_tables(a, b)
    return {"equal_prefix": True}


def checkpoint(exe, world, slots, folder, extra):
    # 每侧用自己的规则程序，从同一份原始起局逐次回答真实提示。
    if not slots:
        return world
    rows = []
    for i, slot in enumerate(slots, 1):
        dest = str(folder.with_name(f"{folder.name}-step-{i}.json"))
        rows.append(json.dumps(["step", world, str(slot), dest, "--single", *extra]))
        world = dest
    result = subprocess.check_output([exe, "serve"], input=("\n".join(rows) + "\n").encode(),
                                     cwd=ROOT).splitlines()
    require(len(result) == len(slots), f"前缀回放数量不同 {folder}")
    for i, line in enumerate(result, 1):
        reply = json.loads(line)
        require(reply["ok"], f"第 {i} 步回放失败 {folder} {reply.get('error')}")
    return world


def prepare_resume(exe, world, folder, extra, opt, full, slots):
    world = checkpoint(exe, world, slots, folder, extra)
    args = [exe, "search", world, str(folder), "--mode", "exact" if full else opt.mode,
            "--progress-ms", "0", "--threads", "6", "--parents", "12",
            "--edges", str(opt.resume_at), *extra]
    if opt.detail:
        args.append("--hotspots")
    seed = json.loads(subprocess.check_output(args, cwd=ROOT))
    if full and seed["current"]["complete"]:
        print(f"{folder.parent.name} 在断点前已搜完，另从起局复核完整图。", flush=True)
        return None
    require(seed["run"]["reason"] == "edge_budget" and seed["current"]["pending"]
            and not seed["current"]["blocked"] and seed["total"]["edges"] == opt.resume_at,
            f"起局在指定断点之前已完成或阻塞，请降低 --resume-at，当前 {seed['run']['reason']}")
    return folder


def run(exe, world, folder, extra, opt, full, slots, seed):
    if seed:
        # 两边继承同一份已提交的历史、菜单游标及待办。禁止在种子库内直接续搜。
        folder.mkdir()
        (folder / "worker.lock").touch(exist_ok=False)  # resume 用既有锁文件取得独立写锁。
        with closing(connect(seed)) as src, closing(sqlite3.connect(folder / "search.sqlite3")) as db:
            src.backup(db)
        args = [exe, "resume", str(folder)]
    else:
        world = checkpoint(exe, world, slots, folder, extra)
        args = [exe, "search", world, str(folder), "--mode", "exact" if full else opt.mode]
    args += ["--progress-ms", "0", "--profile"]
    if full:
        # 只限制跑偏时的资源消耗。达到上限仍有待办的图会判为失败。
        args += ["--edges", "2000000"]
    else:
        args += ["--edges", str(opt.edges - opt.resume_at), "--threads", "6", "--parents", "12"]
    if opt.detail:
        args.append("--hotspots")
    result = json.loads(subprocess.check_output([*args, *extra], cwd=ROOT))
    current, run_info = result["current"], result["run"]
    stats, profile = result["total"], result["profile"]
    require(not current["blocked"] and not run_info["last_error"],
            f"有阻塞或规则错误 {folder} {run_info['last_error']}")
    require(run_info["start_edges"] == (opt.resume_at if seed else 0), "没有从指定的回答条数接续")
    if full:
        require(current["complete"] and not current["scoped"] and not current["cuts"],
                f"完整严格搜索未完成 {folder}")
    else:
        require(current["complete"] or
                (run_info["reason"] == "edge_budget" and stats["edges"] == opt.edges),
                f"没有达到约定的回答预算 {folder}")
    completion = (stats.get("graph") or {}).get("completion") or {}
    actions = profile.get("evaluated_actions", {})
    calls = sum(x["calls"] for x in actions.values())
    rule_ms = sum(x["ms"] for x in actions.values())
    depth_cost = [[d[k] for k in ("depth", "by_seat", "calls", "passes", "script_steps")]
                  for d in profile["evaluated_depths"]] if opt.detail else []
    main = {part["stage"]: part for part in profile["main"]}
    pipeline = run_info["pipeline"]
    replay = main.get("replay_rules", {})
    return dict(wall_ms=profile["wall_ms"], loop_ms=run_info["elapsed_ms"],
                stop=run_info["reason"], completed=current["complete"],
                freeze_ms=main.get("freeze_deck", {}).get("ms"),
                replay_main_ms=replay.get("ms", 0), replay_main_steps=replay.get("calls", 0),
                replay_jobs=pipeline["recovered_jobs"], probes_ready=pipeline["probes_ready"],
                load_misses=stats["keyframes"]["load_misses"], scenes=stats["scenes"],
                max_depth=stats["max_raw_depth"], seats=stats["by_seat"],
                first_ms=profile["first_visible_terminal_ms"],
                peak_mib=stats["peak_private"] / 1048576, stored=stats["edges"],
                calls=calls, pending=current["pending"],
                ends=current["end_scenes"], walks=completion.get("terminal_walks"),
                expanded=completion.get("expanded_answers"), cycles=completion.get("cycles"),
                rule_ms=rule_ms, mean_rule_us=rule_ms * 1000 / calls if calls else None,
                depth_cost=depth_cost,
                plan=profile["engine_options"].get("deck_plan"),
                actions={name: {"calls": x["calls"], "ms": x["ms"]} for name, x in actions.items()},
                script_steps={name: x["script_steps"] for name, x in actions.items()
                              if "script_steps" in x},
                counters={name: v for name, v in profile["engine_parts"].items()
                          if name.startswith(("plan.", "refresh.", "idle.special"))})


def terminal_key(view, field=False):
    # 独立于 Rust 的分组实现。素材保留在原宿主下面，同名卡不去重。
    attached = [[] for _ in view["cards"]]
    counters = [[] for _ in view["cards"]]
    for owner, _, code in view.get("overlay", []):
        attached[owner].append(code)
    for owner, kind, count in view.get("counters", []):
        counters[owner].append((kind, count))
    cards = tuple(sorted(
        (seat, zone, pos & 5 != 0 if zone in (4, 8) else pos, code,
         tuple(sorted(attached[i])), tuple(sorted(counters[i])))
        for i, (seat, zone, _, pos, code) in enumerate(view["cards"])
        if not field or seat == 0 and zone in (4, 8)))
    if field:
        return cards
    return (cards, view["turn"], view["player"], view["phase"], tuple(view["lp"]),
            tuple(view["deck"]), tuple(view["extra"]), tuple(map(tuple, view["chain"])))


def check_interruption(exe, world, folder):
    """用实际对局核对写锁、内存采样和可恢复的暂停。"""
    def invoke(*args):
        return json.loads(subprocess.check_output([exe, *args], cwd=ROOT))

    command = [exe, "search", world, folder, "--mode", "exact",
               "--progress-ms", "0", "--edges", "2000000"]
    with subprocess.Popen(command, cwd=ROOT, stdout=subprocess.PIPE) as proc:
        try:
            deadline = time.monotonic() + 60
            while proc.poll() is None and time.monotonic() < deadline:
                if (folder / "search.sqlite3").exists():
                    check = subprocess.run([exe, "status", folder], cwd=ROOT, capture_output=True)
                    if not check.returncode and json.loads(check.stdout)["total"]["edges"] > 0:
                        break
                time.sleep(0.05)
            else:
                raise ValueError("未观察到正在搜索的已提交批次")
            other = subprocess.run([exe, "resume", folder, "--edges", "1"], cwd=ROOT,
                                   capture_output=True)
            require(other.returncode != 0, "同一搜索目录出现两个写入者")
            if os.name == "posix":
                proc.send_signal(signal.SIGINT)
                reason = "interrupt"
            else:
                require(invoke("pause", folder)["requested"], "未能请求暂停")
                reason = "pause_requested"
            raw, _ = proc.communicate(timeout=60)
            require(proc.returncode == 0, f"暂停时进程异常退出 {proc.returncode}")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    paused = json.loads(raw)
    require(paused["run"]["reason"] == reason and paused["current"]["pending"],
            "求解器没有在可续搜的批次边界暂停")
    require(paused["total"]["peak_private"] > 0 and paused["total"]["peak_resident"] > 0,
            "进程内存采样无效")
    resumed = invoke("resume", folder, "--edges", "128", "--progress-ms", "0")
    require(resumed["run"]["start_edges"] == paused["total"]["edges"]
            and resumed["total"]["edges"] > paused["total"]["edges"]
            and not resumed["current"]["blocked"], "续搜位置不正确")
    print(f"mo-ye  {reason}  写锁、内存与续搜通过", flush=True)


def check_layouts(name, world, reference, opt, case):
    def invoke(*args):
        return json.loads(subprocess.check_output([opt.exe, *args], cwd=ROOT))

    report = {"case": name, "modes": {}}
    if name == "mo-ye":
        check_interruption(opt.exe, world, case / "pause check")
    modes = ["exact", "smart", "fast"]
    if reference and reference["walks"] != "infinite":
        modes.append("tree")
    for mode in modes:
        folder = case / mode
        result = invoke("search", world, str(folder), "--mode", mode,
                        "--edges", "2000000", "--progress-ms", "0")
        current = result["current"]
        require(current["complete"] and not current["blocked"] and not current["cuts"],
                f"{mode} 未搜完或有裁剪")
        with closing(connect(folder)) as db:
            bodies = {b for b, in db.execute("SELECT body FROM views WHERE ends>0")}
            if mode == "exact" and reference:
                require(len(bodies) == reference["ends"], "严格图终场数变化")
                require(result["total"]["scenes"] == reference["scenes"], "严格图场面数变化")
        boards = list(map(json.loads, bodies))
        resources = {terminal_key(v) for v in boards}
        fields = {terminal_key(v, True) for v in boards}
        require(len(bodies) == current["end_scenes"], f"{mode} 终场数与数据库不同")
        row = dict(answers=current["answers"], concrete=len(bodies),
                   resources=len(resources), fields=len(fields))
        if mode == "exact":
            require(not current["scoped"], "严格图范围受限")
            baseline = bodies, resources, fields
            if name == "mo-ye":
                require((len(bodies), len(resources), len(fields)) == (1067, 29, 9),
                        "莫邪练习的参考结果变化")
        else:
            concrete, expected, expected_fields = baseline
            require(bodies <= concrete, f"{mode} 产生严格图之外的终场")
            require(resources == expected and fields == expected_fields,
                    f"{mode} 少了 {len(expected - resources)} 组资源、"
                    f"{len(expected_fields - fields)} 种场面")
            require((current["resource_groups"], current["field_groups"]) ==
                    (len(resources), len(fields)), f"{mode} 汇总计数不同")
            review = invoke("verify-reductions", str(folder))
            for key in ("ordinary_row", "equivalent_zone", "position"):
                group = review["groups"].get(key, {})
                require(not group.get("different") and not group.get("unverified"),
                        f"{mode} 的 {key} 回放有差异，{review.get('samples', [])[:1]}")
                row[key] = group.get("checked", 0)
            if name == "mo-ye":
                require(row["ordinary_row"] and row["position"] and len(bodies) < len(concrete),
                        f"{mode} 未对莫邪练习执行选格和攻守约简")
        for group, expected_set in (("resources", resources), ("field", fields)):
            actual, variants, after = set(), 0, -1
            while True:
                page = invoke("scenes", str(folder), "--terminal", "--group", group,
                              "--after", str(after), "--limit", "17")
                require(page["group_count"] == len(expected_set), f"{mode} 的 {group} 分组计数不同")
                for item in page["scenes"]:
                    actual.add(terminal_key(item["board"], group == "field"))
                    variants += item["variants"]
                if page["next_after"] is None:
                    break
                require(page["next_after"] > after, "分组分页游标没有前进")
                after = page["next_after"]
            require(actual == expected_set and variants == len(bodies),
                    f"{mode} 的 {group} 查询没有覆盖全部终场")
        report["modes"][mode] = row
    print(f"{name:18} {len(resources):6} 组资源，{len(fields):5} 种场面，{len(modes)} 种模式一致", flush=True)
    return report


def scenario(name, data, full, slots, reference, opt, tmp):
    case = tmp / name
    case.mkdir()
    if isinstance(data, str):
        world = data
    else:
        path = case / "world.json"
        path.write_text(json.dumps(data), encoding="utf-8")
        world = str(path)
    if opt.layouts:
        world = checkpoint(opt.exe, world, slots, case / "start", [])
        return check_layouts(name, world, reference, opt, case)
    control = [] if opt.baseline else ["--no-deck-plan"]
    if opt.plain:
        control += ["--no-rule-cache", "--no-burst", "--no-defer-scope"]
    seed = None
    if opt.resume_at:
        seed = prepare_resume(opt.baseline or opt.exe, world, case / "paused", control, opt,
                              full, slots)
    trials = []
    for i in range(opt.repeat):
        out = {k: case / f"{k}-{i + 1}" for k in ("base", "new")}
        variants = [("base", opt.baseline or opt.exe, control), ("new", opt.exe, [])]
        if i % 2:
            variants.reverse()
        trial = {k: run(exe, world, out[k], extra, opt, full, slots, seed) for k, exe, extra in variants}
        a, b = trial["base"], trial["new"]
        require(b["plan"] is True, "新版未开启卡组预计算")
        if not opt.baseline:
            require(a["plan"] is False, "对照组未成功关闭卡组预计算")
        trial["comparison"] = compare(out["base"], out["new"], full)
        for key in ("completed", "ends", "pending", "walks", "expanded"):
            require(a[key] == b[key], f"{key} 不同 {a[key]} / {b[key]}")
        if opt.detail:
            require(a["script_steps"] and a["script_steps"] == b["script_steps"],
                    f"脚本回调计数不同 {a['script_steps']} / {b['script_steps']}")
            require(a["depth_cost"] == b["depth_cost"], "逐深度的双方回答或脚本执行计数不同")
        if full:
            for key in ("scenes", "ends", "walks", "expanded"):
                require(a[key] == b[key] == reference[key],
                        f"{key} 与既有完整图不同，实测 {a[key]}/{b[key]}，基准 {reference[key]}")
        trials.append(trial)
    old = median(t["base"]["wall_ms"] for t in trials)
    new = median(t["new"]["wall_ms"] for t in trials)
    coverage = "完整图" if full else f"前缀 {trials[0]['new']['stored']} 条"
    if seed:
        coverage = f"从 {opt.resume_at} 条续搜，{coverage}"
    print(f"{name:18} {old:9.1f} -> {new:9.1f} ms   {old / new:.2f}x   "
          f"终场 {trials[0]['new']['ends']}   {coverage}等价", flush=True)
    return {"case": name, "full": full, "resumed_at": opt.resume_at if seed else 0,
            "base_ms": old, "new_ms": new,
            "speedup": old / new, "runs": trials}


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="只核对几个典型起局可用 --only sword-baronne gunkan sky-ash sword-vs-ryzeal")
    parser.add_argument("--exe", type=Path, default=BINARY, help="待测的求解器可执行文件")
    parser.add_argument("--baseline", type=Path, help="用已有发行版替代同程序关闭预计算的对照")
    parser.add_argument("--plain", action="store_true", help="对照端同时关闭规则快路和内核连走")
    parser.add_argument("--detail", action="store_true", help="逐单元计时，核对各动作的脚本步数")
    parser.add_argument("--all", action="store_true", help="包括 16 个补充起局")
    parser.add_argument("--layouts", action="store_true",
                        help="对照七个完整起局和莫邪练习的终场资源与自动选格、攻守")
    parser.add_argument("--only", nargs="+", metavar="CASE", help="只运行指定起局，可传多个")
    parser.add_argument("--mode", choices=("exact", "smart", "fast"), default="exact",
                        help="限步起局的模式，完整图始终用 exact")
    parser.add_argument("--edges", type=int, default=25000, help="每份限步起局的回答上限")
    parser.add_argument("--resume-at", type=int, default=0,
                        help="取对照端第 N 条记录后的暂停库，两侧续搜至完整或 --edges 总数。计时只含续搜")
    parser.add_argument("--repeat", type=int, default=1, help="每组交替顺序运行次数")
    save = parser.add_mutually_exclusive_group()
    save.add_argument("--out", type=Path, help="新建目录，保留两侧数据库和 JSON 汇总")
    save.add_argument("--report", type=Path, help="只保留汇总 JSON，路径须为新文件")
    opt = parser.parse_args()
    os.environ.setdefault("YGO_ROOT", str(ROOT.parent / "ygopro-core-rust" / "data"))
    for key in ("exe", "baseline"):
        p = getattr(opt, key)
        if p is not None:
            if not p.is_file():
                parser.error(f"找不到 {p}，请先执行 cargo build --release --locked 或指定可执行文件")
            setattr(opt, key, str(p.resolve()))
    if opt.edges <= 0 or opt.repeat <= 0:
        parser.error("回答上限和运行次数都要大于零")
    if not 0 <= opt.resume_at < opt.edges:
        parser.error("--resume-at 须在 0 到 --edges 之间，且小于 --edges")
    groups = json.loads(CASES.read_bytes())
    matchups = groups["matchups"]
    hands = {
        f"{name}-{kind}": {**groups["setup"], "players": [deck, game["opponent"]],
                           "field": game["field"]}
        for name, deck in groups["decks"].items() for kind, game in matchups.items()
    }
    for left, right in groups["versus"].items():
        hands[f"{left}-vs-{right}"] = {
            **groups["setup"], "players": [groups["decks"][left], groups["decks"][right]],
            "field": [],
        }
    special = {
        name: {**groups["setup"], "players": [item["deck"], matchups["ash"]["opponent"]],
               "field": item["field"]}
        for name, item in groups["special"].items()
    }
    tails = groups["continuations"]
    complete = {**groups["complete"], **{k: hands[v["world"]] for k, v in tails.items()}}
    cases = {**complete, **hands, **special}
    names = opt.only or [*complete, *hands]
    if opt.all and not opt.only:
        names.extend(groups["special"])
    if opt.layouts:
        if (opt.all or opt.baseline or opt.plain or opt.detail or opt.resume_at
                or opt.mode != "exact" or opt.repeat != 1 or opt.edges != 25000):
            parser.error("--layouts 对照不同模式的完整搜索，可搭配 --only、--exe、--out 或 --report")
        cases = {**complete, "mo-ye": str(ROOT / "data/examples/mo-ye.json")}
        names = opt.only or list(cases)
    if len(set(names)) != len(names) or set(names) - cases.keys():
        parser.error(f"起局重复或不在可选列表中 {list(cases)}")
    report = {"options": vars(opt), "requested": names, "cases": [], "passed": False}
    build = ROOT / "target"
    build.mkdir(exist_ok=True)
    if opt.out and opt.out.exists():
        parser.error(f"结果目录已存在 {opt.out}，请指定新目录")
    if opt.report and opt.report.exists():
        parser.error(f"汇总文件已存在 {opt.report}，请指定新文件")
    if opt.out:
        opt.out = opt.out.resolve()
        opt.out.mkdir(parents=True)
    report_path = opt.out / "report.json" if opt.out else opt.report
    if opt.report:
        opt.report.parent.mkdir(parents=True, exist_ok=True)
        opt.report.touch(exist_ok=False)

    def save_report():
        if report_path:
            report_path.write_text(
                json.dumps(report, ensure_ascii=False, default=str, indent=2), encoding="utf-8")

    for name in names:
        slots = tails.get(name, {}).get("slots", [])
        reference = groups["expected"].get(name)
        if name in complete and reference is None:
            parser.error(f"起局 {name} 缺少既有完整图基准")
        try:
            if opt.out:
                item = scenario(name, cases[name], name in complete, slots, reference, opt, opt.out)
            else:
                with tempfile.TemporaryDirectory(prefix="deck-check-", dir=build) as tmp:
                    item = scenario(name, cases[name], name in complete, slots, reference, opt, Path(tmp))
        except (ValueError, OSError, subprocess.CalledProcessError, sqlite3.Error) as exc:
            report["failure"] = {"case": name, "message": str(exc)}
            save_report()
            raise SystemExit(f"起局 {name} 失败，{exc}") from exc
        report["cases"].append(item)
    report["passed"] = True
    if opt.layouts:
        save_report()
        print(f"通过 {len(names)} 个起局的终场资源和选项对照。")
        return
    report["totals"] = {}
    for full, key, label in ((True, "full", "完整图"), (False, "limited", "限步起局")):
        rows = [r for r in report["cases"] if r["full"] == full]
        if not rows:
            continue
        base, new = (sum(r[k] for r in rows) for k in ("base_ms", "new_ms"))
        report["totals"][key] = dict(count=len(rows), base_ms=base, new_ms=new, speedup=base / new)
        print(f"{label}的各局耗时中位数合计  {base / 1000:.3f} -> {new / 1000:.3f} 秒  {base / new:.2f}x")
    save_report()
    print(f"通过 {len(names)} 个起局，{sum(n in complete for n in names)} 个完整图。")


if __name__ == "__main__":
    main()
