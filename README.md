<p align="center">
  <img width="100%" src="assets/swordsoul.webp" alt="相剑展开的搜索树中，一条金色路线从莫邪通往承影。A golden path through the Swordsoul search tree leads from Mo Ye to Chengying.">
</p>

<h1 align="center">YGO Solver</h1>

<p align="center">
  基于 Rust 的游戏王局面求解器，支持单回合终场枚举、展开路线搜索与决策路径回放。<br>
  A Rust solver for Yu-Gi-Oh! that enumerates end boards and replays combo lines within a single turn. · <a href="README.en.md">English</a>
</p>

<p align="center">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024-C65D35?style=flat-square&amp;logo=rust&amp;logoColor=white&amp;labelColor=24292F" alt="Rust edition 2024"></a>
  <a href="docs/guide.md"><img src="https://img.shields.io/badge/Windows-x64-2874C2?style=flat-square&amp;labelColor=24292F" alt="Windows x64"></a>
  <a href="https://github.com/YGO-research/ygopro-core-rust"><img src="https://img.shields.io/badge/Engine-ygopro--core--rust-087F75?style=flat-square&amp;labelColor=24292F" alt="Engine: ygopro-core-rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later-6554C0?style=flat-square&amp;labelColor=24292F" alt="AGPL-3.0-or-later"></a>
</p>

<p align="center">
  <a href="#run-example"><strong>快速开始</strong></a> ·
  <a href="docs/guide.md">使用指南</a> ·
  <a href="#performance">性能实测</a> ·
  <a href="#roadmap">路线图</a>
</p>

## 搜索模型

YGO Solver 从初始局面或对局快照出发，固定牌序和随机种子。[规则引擎](https://github.com/YGO-research/ygopro-core-rust)负责生成合法选项和结算效果。求解器按指定模式枚举双方的选择，记录本回合可达的终场及对应路径。

[搜索图](src/search/graph.rs)以对局状态为节点，以一次操作或响应为边。多条路径到达等价状态时，求解器可以复用后续计算。每条路径仍可独立回放。

### 终场枚举示例

[示例输入](data/examples/mo-ye.json)采用精简的相剑卡组。我方起手是莫邪和泰阿，额外卡组只有赤霄。对手起手只有无限泡影。图中金色标出每一层新增的分支，编号对应不同的我方终场。

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/mo-ye-narrow.gif">
    <img width="100%" src="assets/mo-ye.gif" alt="从莫邪和泰阿逐层展开，依次得到 4、5、6、7、9 种我方场面。按双方资源分成 29 组，区分全部格位和攻守后有 1,067 条具体记录。">
  </picture>
</p>

在这个例子中，三种模式都搜出了 [**9 种我方场面**](docs/guide.md#replay)和 [**29 种双方资源组合**](docs/guide.md#endings)。以第 8 种场面为例，我方场上是赤霄和盖放的暗转。此时对手的泡影可能在手牌，也可能在墓地。按双方资源分组时，这两种情况会分开统计。

## 当前能力与搜索模式

- [从起手搜展开](docs/guide.md#opening)。固定双方手牌和牌序，看对手在不同时点交手坑会怎样。练习后攻时，也可以从[对手已有鲜花女男爵](data/inputs/sword-field.json)的场面开始。
- [按卡片组合查路线](docs/guide.md#find)。在已有结果里筛选目标场面，回放双方每一步，检查对手用了哪些干扰。
- [从任一步继续搜](docs/guide.md#branch)。随时暂停或恢复搜索，回到某个选择重走另一条路线，或导出快照另开一次搜索。

| 模式 | 什么时候用 |
| --- | --- |
| `fast` | 先找一条可行路线。部分同名卡只试一张，有些素材和互不影响的操作只试一种顺序，可能漏解。 |
| `smart` | **默认模式**，适合看一手牌有哪些展开。按双方卡效合并可互换的格位和表侧攻守。比较局面时，可忽略部分区域的牌序差异和随机数序列的当前位置。 |
| `exact` | 核实某个终场能否达成。保留格位、攻守、牌序和随机状态，确认两条路线的后续相同才复用结果。 |

搜索模式决定展开哪些分支，终场分组决定如何统计已有记录。上例中，`fast` 和 `smart` 各保存了 53 条终场记录。`exact` 保留全部格位和攻守表示的差异，共 [1,067 条](docs/guide.md#replay)。

<a id="run-example"></a>

## 快速开始

在 Windows x64 上安装 PowerShell 7、Git 2.49 或更高版本、[Rust 稳定版（MSVC）](https://rustup.rs/)，并在 Visual Studio Build Tools 中勾选「使用 C++ 的桌面开发」。

### 搜完动图里的这一手

在 PowerShell 中运行以下命令。`setup` 会下载引擎和卡库。首次编译要处理全部卡片脚本，可能需要十几分钟。

```powershell
git clone https://github.com/YGO-research/ygo-solver.git
Set-Location ygo-solver
.\run.ps1 setup
.\run.ps1 build

$ygo = '.\target\release\ygo-solver.exe'
$run = '.\runs\mo-ye'
$result = & $ygo search .\data\examples\mo-ye.json $run --progress-ms 0 | ConvertFrom-Json
$result.current | Select-Object complete, field_groups, resource_groups, end_scenes
```

默认使用 `smart`。搜完后，`complete` 应为 `True`，后三列依次为 `9`、`29`、`53`。重新搜索时，请给 `$run` 换个新路径。要继续暂停的搜索，运行 `& $ygo resume $run`。

### 查一条对手用过泡影的路线

在同一个 PowerShell 窗口里，筛出我方场上有赤霄和暗转、对手墓地里有泡影的终场。回放时只看对手做过的选择。

```powershell
$goal = '69248256+0:8:14821890+1:16:10045474'
$hit = & $ygo find $run $goal --terminal | ConvertFrom-Json
$node = $hit.matches[0].node
(& $ygo trace $run $node --decisions | ConvertFrom-Json).steps |
    Where-Object actor -eq 1 |
    Format-Table prompt, index
```

这条路线中，两次 `SelectChain` 的选项依次是 `0` 和 `1`。对手先放行，等衍生物登场后才发动泡影。[快照和选卡记录](docs/guide.md#imperm)能确认泡影的目标是莫邪。要验证对手提前交泡影会怎样，可以回到莫邪发动效果的那一步，单独搜索对手连锁泡影的分支。

要逐一检查格位和攻守，新建搜索时加上 `--mode exact`，再用 `& $ygo status $run --details` 查看分组数。

换成完整卡组时，可以从[五副牌的 15 个起局](docs/guide.md#decks)里挑一个。每副牌的五张起手固定，方便对比无干扰、对手手里有灰流丽、对手场上有鲜花女男爵这三种情况。

[起局文件](data/inputs/) · [从快照继续](docs/guide.md#branch) · [了解搜索范围](docs/guide.md#modes)

<a id="performance"></a>

## 搜索性能

目前的优化重点是加快规则结算，避免重复推演。完整搜索比较总耗时和实际推演次数。限时搜索比较在相同时间内能找到多少种场面和资源组合。

### 已实现的优化

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/efficiency-narrow.png">
    <img width="100%" src="assets/benchmarks/efficiency.png" alt="相剑对鲜花女男爵的五组独立对照。内存图与后台写入使耗时从 29.65 秒降至 9.88 秒。复用等价分支后，六线程耗时从 8.022 秒降至 3.634 秒。">
  </picture>
</p>

[五组历史实验](docs/performance.md#history)都用相剑对鲜花女男爵的固定局面。每行的加速比都以当轮的对照版本为基准。复用等价分支的一组固定使用 6 个线程，最后一组同时调整了线程数和并行任务上限。

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/work-narrow.png">
    <img width="100%" src="assets/benchmarks/work.png" alt="合并可互换的格位与表侧攻守后，smart 在八个局面中的实际推演次数减少了 30.22% 至 99.97%。莫邪和泰阿从 5,876,036 次降至 1,765 次。">
  </picture>
</p>

以动图里的莫邪和泰阿为例，合并可互换的格位和表侧攻守后，`smart` 的实际推演次数从 5,876,036 降到 **1,765**。搜完整个回合的耗时从 **59.10 秒降到 79 毫秒**，看到首个终场的时间则从 41.2 毫秒变为 41.8 毫秒。

推演次数包括只有一个选项的操作和未写入搜索图的试算。在这八个测试局面中，`smart` 和 `fast` 找到的我方场面和双方资源组合都与 `exact` 一致。

<details>
<summary>八个局面的完整搜索耗时与测试条件</summary>

| 测试局面 | 合并前 | 合并后 |
| --- | ---: | ---: |
| 莫邪＋泰阿 | 59,096&nbsp;ms | 78.6&nbsp;ms |
| 军贯 | 17,542&nbsp;ms | 70.7&nbsp;ms |
| 相剑对鲜花女男爵 | 2,874&nbsp;ms | 626.8&nbsp;ms |
| 闪刀姬（中途） | 472.7&nbsp;ms | 85.8&nbsp;ms |
| 雷火沸动（中途） | 264.1&nbsp;ms | 66.0&nbsp;ms |
| 相剑（中途） | 172.0&nbsp;ms | 84.7&nbsp;ms |
| 烙印（中途） | 126.5&nbsp;ms | 76.6&nbsp;ms |
| 转生炎兽（中途） | 61.5&nbsp;ms | 59.1&nbsp;ms |

表中是 `smart` 从指定局面搜到回合结束的耗时。「中途」表示从保存的决策点开始。新旧版本在同一台 Windows 10 x64 电脑（Ryzen 7 9800X3D）上各跑三轮，取中位数。动图末尾显示的是另一次五轮测试的中位数。

[完整对照](docs/performance.md#layouts) · [逐次耗时](docs/benchmarks/layouts.csv) · [验证方法](docs/verification.md)

</details>

在烙印对灰流丽的测试中，我们给每次搜索 5 秒。五种起手各测三次，资源组数和场面数先逐手取中位数，再相加。

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/coverage-narrow.png">
    <img width="100%" src="assets/benchmarks/coverage.png" alt="烙印对灰流丽，每次限时 5 秒。五种起手的资源组总数，smart 从 4,091 组增至 13,210 组，fast 从 8,281 组增至 14,446 组。各跑 15 次，找到冰剑龙留场路线的次数分别由 5 次增至 9 次、12 次增至 15 次。">
  </picture>
</p>

在相同的时间预算内，新版 `smart` 覆盖的资源组数是旧版的 **3.23 倍**，`fast` 是旧版的 **1.74 倍**。所有运行都在时限到达后暂停。对手可以选择不交灰，只要找到一条冰剑龙留场的路线，该次搜索就算命中。

[五手逐局结果](docs/performance.md#time-budget) · [原始计时数据](docs/benchmarks/branded-ash.csv) · [图表生成方法](docs/performance.md#charts)

### 实现与源码

| 环&nbsp;节 | 具体做法 |
| --- | --- |
| [判重](src/search/graph/key.rs) | 先用索引筛出可能重复的局面，再逐一核对引擎状态。 |
| [复用](src/search/subtree.rs) | 多条路线汇合后，相同的后续只搜一次，每条路线仍可单独回放。 |
| [剪枝](src/search/graph/policy.rs) | 默认合并可互换的格位和表侧攻守，保留影响同列效果、连接箭头、连锁或战斗的选择。 |
| [分组](src/search/endings.rs) | 同一份结果可以按一方场面或双方资源分组，每组都能选出一条路线回放。 |
| [缓存](src/search/cache.rs) | 优先为频繁访问且恢复耗时的节点保存关键帧，按命中率和内存压力调整容量。 |
| [并行](src/search/pool.rs) | 多个线程同时搜索不同分支，再按原来的选项顺序合并结果。 |
| [写入](src/search/memory/writer.rs) | 后台保存上一批结果时，搜索线程继续推演下一批。 |
| [规则](https://github.com/YGO-research/ygopro-core-rust/blob/6c20a3e6989e00aa5b68ef20d539b8eb531cefe0/ygo-core/src/search_plan.rs) | 开局时为双方卡组的效果依赖和召唤手续建立索引，减少每一步的重复检查。 |

[性能复盘](docs/performance.md)记录了每轮的瓶颈、尝试过的方案，以及哪些改动没有带来预期的收益。

<a id="roadmap"></a>

## 项目路线图

### 基础能力

- [ ] 加快规则模拟和搜索（**进行中**）
- [ ] 识别等价局面，减少重复搜索
- [ ] 引入更多搜索算法，优化分支顺序
- [ ] 扩充基准用例，核对结果并跟踪性能变化
- [ ] 支持多回合搜索，处理对手手牌未知等情况

### 求解能力

- [ ] 根据目标终场引导搜索
- [ ] 寻找达成指定组合的路线，比较步数和资源消耗
- [ ] 分析对手的应对，求解双方的策略
- [ ] 统计搜索结果，计算达成目标的概率

### 玩家应用

- [ ] 根据起手推荐展开路线
- [ ] 比较手坑和其他干扰在不同时点的效果
- [ ] 评估终场强度，寻找突破路线
- [ ] 比较卡组构筑，优化卡片投入张数
- [ ] 复盘对局，针对关键选择反复练习

### 工具与生态

- [ ] 在图形界面中查看和切换分支
- [ ] 接入主流对战模拟器
- [ ] 开放 API，提供开发者工具

## 参与开发

遇到漏掉的操作或特别慢的局面，欢迎[提 Issue](https://github.com/YGO-research/ygo-solver/issues/new/choose)。请附上起手、对手场面、搜索模式和出问题的那一步。想找一条展开，也可以直接写出目标终场和对手能用的干扰。

欢迎[提交 PR](CONTRIBUTING.md)，补充起局、改进文档或优化搜索。快照包含双方手牌、牌序和随机种子，分享前请确认[哪些信息可以公开](SECURITY.md)。

[引擎、卡图与数据来源](NOTICE.md) · [开源许可](LICENSE)
