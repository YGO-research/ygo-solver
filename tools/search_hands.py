"""对五副牌的 15 个固定起局批量搜索。每个子目录都能单独续搜。"""

import argparse
import json
import os
from pathlib import Path
import subprocess
from time import perf_counter

ROOT = Path(__file__).resolve().parents[1]
DECKS = ("branded", "sky", "ryzeal", "sword", "salam")
GROUPS = ("open", "ash", "field")
STOP = {"pause_requested", "interrupt", "disk_budget", "memory_budget", "wal_backlog"}


def invoke(exe, *args):
    return json.loads(subprocess.check_output([exe, *args], cwd=ROOT))


def summarize(name, mode, result, process_ms, import_ms):
    total, run = result["total"], result["run"]
    graph = total.get("graph") or {}
    limits, pipe = run["limits"], run["pipeline"]
    keys = total["keyframes"]
    changes = total["reductions"]
    row = dict(name=name, mode=mode, imported=result["imported_edges"],
               opponent=total["decision_by_seat"][1], process_ms=round(process_ms, 3),
               rate=round(run["rate"]), peak_private_mib=round(total["peak_private"] / 2**20, 2),
               cold_replay_ms=round(total["cold_replay_ns"] / 1e6, 3),
               tt_peak_mib=round(pipe["tt_peak"] / 2**20, 3),
               graph_peak_mib=round(pipe["memory_high_water"] / 2**20, 3),
               keyframe_hit_pct=(round(100 * keys["direct_hits"] / keys["loads"], 2)
                                 if keys["loads"] else None),
               ordinary_row=changes["filters"].get("ordinary_row", 0),
               material_copy=changes["filters"].get("material_copy", 0),
               extended_equivalence=total["rules"]["extended_equivalence"],
               checkpoint="worker" if limits["async_checkpoint"] else "inline",
               cache_policy=("adaptive" if limits["adaptive_cache"] else
                             "cost" if limits["cost_cache"] else "fifo"))

    def columns(source, names, **aliases):
        row.update((key, source.get(key)) for key in names.split())
        row.update((key, source.get(field)) for key, field in aliases.items())

    columns(total, "edges forced turns wins end_scenes scenes pending blocked elapsed_ms "
            "replayed_edges frame_refs frame_bytes_saved parallel_steps prefix_hits "
            "anchor_refreshes anchor_evictions local_jobs scene_cache_hits scene_updates_saved",
            decisions="decision_edges", max_width_seen="width_lower_bound",
            decision_depth="max_decision_depth", empty_pass="empty_chain_passes",
            filtered_shuffles="excluded_hand_shuffles", speculative="speculative_steps")
    columns(run, "status reason cross_parent_steps parent_claims parents_returned "
            "computed_by_worker published_by_worker", peak_parents="max_active_parents",
            used_forced="prefetched_forced")
    columns(graph, "links menu random zone pile rematch mask shared_prefix_saved shared_rechecks "
            "shared_recovered shared_steps menu_rechecks menu_recovered lookup_skips "
            "cached_proofs budget_reopens inline_skips", structural="exact",
            state_hits="normalized", material_hits="material_sets", candidate_replays="proof_steps")
    columns(graph.get("options", {}), "rng zones order")
    columns(limits, "threads parents cache_nodes commit_ms wal_batches prefetch_forced "
            "storage replay_ahead auto_replay", graph_mib="graph_mb", tt_mib="tt_mb",
            view_cache_mib="view_cache_mb")
    columns(run.get("checkpoints") or {}, "barriers", checkpoint_ms="work_ms",
            checkpoint_calls="calls", max_wal_pages="peak_log_pages",
            max_lag_pages="peak_remaining_pages")
    columns(pipe, "field_rejections callback_rejections selection_rejections segments tt_rotations "
            "write_ms writer_wait_ms recovery_requests recovered_jobs recovery_batches "
            "shared_recovery_steps recovery_disk_reads shared_disk_reads recovered_answers "
            "recovery_wait_ms", peak_replay_window="recovery_window", memory_graph="active",
            storage_reason="reason", memory_nodes="nodes", memory_reads="in_memory_reads",
            write_batches="batches", commit_work_ms="commit_ms", database_bytes="bytes")
    columns(keys, "live_limit resizes peak_limit pressure_drops pressure_limit pressure_relaxations "
            "growth_deferred budget_limited released_on_workers early_sources early_hits "
            "inline_runs inline_steps", keyframe_loads="loads", keyframe_hits="direct_hits",
            peak_keyframes="peak_live", cache_expansions="expansions", cache_contractions="contractions",
            cache_misses="load_misses", keyframe_skipped_closed="skipped_closed",
            keyframe_skipped_probes="skipped_probes")
    columns(changes, "fusion_combinations fusion_reorders independent_steps material_returns "
            "covered_prefixes cut_nodes elided filters truncated cuts", fusion_probes="fusion_prefix_probes",
            fusion_reuses="fusion_prefix_reuses")
    if "profile" in result:
        profile = result["profile"]
        columns(profile, "wall_ms first_answer_ms first_commit_ms first_terminal_ms first_visible_terminal_ms")
        row.update(import_process_ms=round(import_ms, 3), profile_file=result.get("profile_file"),
                   main_stage=profile["main"][0]["stage"], main_stage_ms=profile["main"][0]["ms"])
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
                                     epilog="其余搜索选项按原样传给求解器，例如 --zones compact --cache 2048")
    parser.add_argument("output", type=Path)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--inputs", type=Path, default=ROOT / "data" / "inputs")
    parser.add_argument("--probe", type=Path, help="用 probe 的快照初始化五个对灰起局")
    parser.add_argument("--mode", choices=("smart", "fast", "exact", "tree"), default="smart")
    parser.add_argument("--edges", type=int, default=50000)
    parser.add_argument("--threads", type=int, default=min(6, os.cpu_count() or 1))
    parser.add_argument("--disk-mb", type=int, default=512)
    parser.add_argument("--profile", action="store_true")
    args, extra = parser.parse_known_args()
    if args.edges < 1 or args.disk_mb < 1 or not 1 <= args.threads <= 128:
        parser.error("回答数和磁盘预算须为正数，线程数应在 1 至 128 之间")
    if "--summary" in extra:
        parser.error("批量搜索直接生成 summary.jsonl，无需 --summary")
    exe = args.exe.resolve(strict=True)
    inputs = args.inputs.resolve(strict=True)
    output = args.output.resolve()
    tasks = [(deck, group, (inputs / f"{deck}-{group}.json").resolve(strict=True))
             for deck in DECKS for group in GROUPS]
    limits = ["--threads", str(args.threads), "--disk-mb", str(args.disk_mb), "--progress-ms", "0"]
    if args.profile:
        limits.append("--profile")
    policy = ["--mode", args.mode, *extra]
    if args.probe:
        probe = args.probe.resolve(strict=True)
        manifest = json.loads((probe / "manifest.json").read_bytes())
        for deck in DECKS:
            case = next((m["case"] for m in manifest if m["case"].startswith(deck + "-")), None)
            if not case or not case.removeprefix(deck + "-").isdigit():
                parser.error(f"导入清单缺少有效编号 {deck}")
            saved = json.loads((probe / f"{case}.json").read_bytes())["world"]
            if saved != json.loads((inputs / f"{deck}-ash.json").read_bytes()):
                parser.error(f"导入起局与指定输入不同 {deck}")
    output.mkdir(parents=True, exist_ok=False)
    with (output / "summary.jsonl").open("x", encoding="utf-8") as stream:
        for deck, group, world in tasks:
            name = f"{deck}-{group}"
            path = output / name
            start = perf_counter()
            import_ms = 0
            if args.probe and group == "ash":
                result = invoke(exe, "extend", probe, deck, path, "--edges", "0", *policy, *limits)
                remaining = args.edges - result["total"]["edges"]
                if remaining > 0:
                    import_ms = (perf_counter() - start) * 1000
                    result = invoke(exe, "resume", path, "--edges", str(remaining), *limits)
            else:
                result = invoke(exe, "search", world, path, "--edges", str(args.edges), *policy, *limits)
            row = summarize(name, args.mode, result, (perf_counter() - start) * 1000, import_ms)
            print(json.dumps(row, ensure_ascii=False), file=stream, flush=True)
            print(name, row["reason"], "answers", row["edges"], "pending", row["pending"],
                  "blocked", row["blocked"], flush=True)
            if row["reason"] in STOP:
                return
    if args.profile:
        for command, filename in (("choices", "choices.json"), ("steps", "steps.json"),
                                  ("profile", "timing.json")):
            invoke(exe, command, output, "--batch", "--save", output / filename)


if __name__ == "__main__":
    main()
