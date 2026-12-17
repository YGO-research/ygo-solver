# 牌组等价检查

[首页](../README.md) · [使用指南](guide.md) · [性能复盘](performance.md) · [English](#english)

同一手牌下，即使两个程序都报出 623 种终场，也可能有一条合法路线漏了，另一条错误路线恰好补上。检查器会核对双方能做的选择、实际回答和中途变化，再比较终场集合。

## 怎么跑

按[指南](guide.md#setup)准备引擎和卡库，安装 Python 3.10 或更高版本。从仓库根目录运行下列命令。`cargo deck-check` 默认先编译发行版，从 Cargo 的构建结果读取可执行文件路径。

```sh
cargo deck-check --only sword-baronne gunkan sky-ash
cargo deck-check --all --edges 25000
cargo deck-check --only sword-baronne gunkan sky-ash sword-vs-ryzeal --resume-at 12000 --edges 32000
```

默认对照在同一个程序内关闭和开启卡组预计算。两边使用相同起局、种子、模式和预算。要检查另一项优化，可用 `--baseline` 指向使用相同记录格式的对照程序。

| 选项 | 用途 |
| --- | --- |
| `--only 名称…` | 只跑所列起局。名称见[用例清单](../data/deck_cases.json) |
| `--baseline 路径` | 改用指定程序作对照。此时不会自动给对照端加 `--no-deck-plan` |
| `--plain --detail` | 对照端再关闭部分规则优化，两端都开启细分计时，核对脚本步数和各深度计数 |
| `--resume-at N` | 复制同一个已暂停的数据库，各自续搜。限步用例的 `--edges` 包含暂停前的回答 |
| `--repeat 3` | 每组跑三对，交替先后，分别取中位数 |
| `--report 文件` | 仅保存汇总 JSON |
| `--out 目录` | 保留双方完整数据库、计时明细和汇总，便于追查差异 |

`--report` 和 `--out` 二选一，使用新路径。测速度时去掉 `--detail`，细分计时会改变执行路径。要复跑首页的计时，见[配对实验](performance.md#deck-plan)和[逐次数据](benchmarks/deck-plan.csv)。

## 检查到哪一步

[检查器](../tools/check_decks.py)默认跑 27 组，加 `--all` 共 43 组。**7 组必须完全搜完，36 组只比较限步前缀**。首页的[莫邪练习](../data/examples/mo-ye.json)另作演示，未计入 43 组。

完整图使用 `exact`。从两边的根同时遍历，核对行动方、菜单、选项、回应字节、中途场面及终止状态。合流点编号可以不同，所有出口都要一致。按场面内容排序后，逐项比较两侧的场面和终场标记，再对照[固定参考值](../data/deck_cases.json)核实场面数、终场数、终止路线数和展开后的回答数。

| 完整图 / Fixture | 已有回答 / Prefix | 可达场面 / Scenes | 终场 / End boards | 终止路线 / Walks |
| --- | ---: | ---: | ---: | ---: |
| `sword-baronne` | 0 | 13,700 | 2,523 | 294,247 |
| `gunkan` | 11 | 1,684 | 623 | ∞ |
| `sky-tail` | 1 | 5,976 | 1,020 | 28,230 |
| `branded-tail` | 15 | 5,406 | 297 | 9,366 |
| `ryzeal-tail` | 9 | 782 | 370 | ∞ |
| `sword-tail` | 15 | 1,128 | 390 | ∞ |
| `salam-tail` | 11 | 821 | 60 | 780 |

`-tail` 只从指定中途节点开始。`∞` 表示存在带出口的循环，玩家可以反复选材、退选后再结束。`sword-baronne` 使用固定的五张起手，和 `data/inputs/sword-field.json` 的起手不同。

烙印改用 [`branded-ash` 五卡对灰](performance.md#branded-ash)衡量从起手搜索的性能。此处的 `branded-tail` 是另一份回归输入，已执行 15 次回答。两者不能直接比较耗时。

其余 36 组包括五副牌各三种起局、五场双方完整牌表对局和 16 个特殊场景。限步比较会展开压缩帧的引用，逐条核对回答原文、场面、中途变化、合流和剩余待办。两边通过只能说明被比较的部分一致。两边共用的规则脚本仍有可能存在相同错误。

<a id="layouts"></a>

## 选格和攻守约简

```sh
cargo deck-check --layouts
cargo deck-check --layouts --only mo-ye gunkan --out target/layout-check
```

这项检查独立于上面的卡组预计算对照。它使用七个完整起局和首页的莫邪练习，每个起局分别跑 `exact`、`smart` 和 `fast`。四个终止路线有限的参考起局还会跑 `tree`。只比较搜完的图，跑到 200 万条回答还留有待办就报错。`tree` 会保留重复路径，在可无限退选的起局中应设置预算。

1. 核对严格图的场面数和终场数。非严格模式留下的每一条具体终场都必须在严格图中出现。
2. Python 从原始记录独立计算资源组和一方场面，比较集合内容。重复卡片数量、表里、指示物和每张卡挂载的超量素材必须一致。素材堆叠顺序可以不同。
3. 从终场查询中连续翻页，检查各组代表能覆盖整个集合，且所有 `variants` 加起来等于具体记录数。
4. `verify-reductions` 重放自动省略的选格和表侧攻守，核对落点及下一次询问。手动指定只保留攻击或守备的操作不计入自动约简。

这八组是固定样本。分组相同并不保证所有卡组、所有动作历史或下一回合都等价。需要检查某个具体位置时，仍应以 `exact` 为准。

## 自动检查

[GitHub Actions](../.github/workflows/deck-check.yml) 在 Windows、Linux 和 macOS 上分别准备引擎与卡库、编译、验证首页示例并执行八组约简对照。莫邪用例还检查写锁、内存采样和暂停恢复。Linux 和 macOS 使用 `SIGINT`，Windows 使用 `pause` 命令。PR 检查 5 个起局，主分支检查 43 个。手动运行还会比较 4 个断点。只改文档、素材等忽略路径时跳过编译。

<a id="english"></a>

## Running the comparisons

[English home](../README.en.md) · [Build guide](guide.en.md) · [Layout timings](benchmarks/layouts.csv) · [Precomputation timings](benchmarks/deck-plan.csv)

Install Python 3.10 or later in addition to the normal build tools. Run the Cargo commands above from the repository root. The first checks three cases, the second covers all 43, and the third resumes four pairs from copies of the same paused graph. The budget for a resumed prefix includes answers already stored.

The default run compares the same executable with deck precomputation off and on. Use `--baseline PATH` to compare another binary that writes the same record format. `--plain --detail` disables additional shortcuts in the control and checks script steps. Drop `--detail` when timing. `--repeat 3` alternates run order and reports per-case medians. Save a summary with `--report FILE` or keep both databases with `--out DIR`. Use a fresh path.

The default suite has 27 fixtures. With `--all`, the seven complete graphs must match on every reachable decision, response, intermediate change and end state. The checker compares scene contents and terminal flags directly and checks counts against the fixed reference values. A `-tail` fixture starts partway through a turn. A cycle with an exit allows infinitely many walks to finite end boards. The 36 budgeted comparisons cover only the recorded prefix, including pending work. The README exercise is separate. The Branded opening benchmark now uses [five starting cards against Ash Blossom](performance.md#branded-ash). The `branded-tail` regression begins 15 answers into a different duel.

To repeat the earlier deck precomputation comparison, run `cargo deck-check --all --edges 50000 --repeat 3`. The precomputation CSV contains 129 initial pairs and 84 additional pairs for the 12 initially slower fixtures. For the headline totals, use `series=initial`, take each fixture’s median `wall_ms` separately for `deck_plan=off` and `on`, then sum by `coverage`. Keep the targeted follow-up separate.

Run `cargo deck-check --layouts` to compare the seven complete fixtures and the Mo Ye exercise across `exact`, `smart` and `fast`. It also runs `tree` on the four fixtures with finite reference walk counts. The checker verifies that every retained board occurs in the exact search. It computes resource and field sets independently, checks paginated representatives and replays automatically skipped slot and battle position choices. It preserves each Xyz Monster’s material multiset while ignoring stack order. Passing these fixtures only establishes agreement for the cases compared.

The README timing comparison uses three pairs per case and mode on Windows 10 x64 with a Ryzen 7 9800X3D. It compares the previous release build with the updated defaults. Each pair alternates run order and uses fresh directories, automatic concurrency, `--profile --progress-ms 0 --edges 8000000 --disk-mb 4096`. All 96 searches finished. Compare the median `wall_ms` for each `fixture`, `mode` and `build` in [the timing data](benchmarks/layouts.csv). Three short `fast` cases were about 1–3.5 ms slower. The old executable is not bundled.

The workflow runs on Windows, Linux and macOS. Each platform checks setup, the README example, eight layout comparisons, locking, memory sampling and pause/resume. The pause check uses SIGINT on Unix and the pause command on Windows. Pull requests run five precomputation cases and the main branch runs all 43. A manual run adds four resume checks. Documentation-only changes skip compilation.
