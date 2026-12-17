# YGO Solver 使用指南

[首页](../README.md) · [英文指南](guide.en.md) · [搜索性能复盘](performance.md) · [牌组等价检查](verification.md)

## 准备环境

使用 Windows x64、PowerShell 7、Git 2.49 或更高版本和 [Rust stable MSVC](https://rustup.rs/)。在 Visual Studio Build Tools 中勾选「使用 C++ 的桌面开发」，安装 MSVC 和 Windows SDK。普通搜索无需 Python。

```powershell
git clone https://github.com/YGO-research/ygo-solver.git
Set-Location ygo-solver
.\run.ps1 setup
.\run.ps1 build
$ygo = '.\target\release\ygo-solver.exe'
```

`setup` 按[依赖清单](../tools/sources.json)准备同级的引擎和 14 个卡库文件，并校验 SHA-256。引擎会停在固定提交上。已有版本或文件内容不符时，脚本会停下并保留原文件。首次编译需要处理全部卡片脚本，可能要十几分钟。

```text
workspace/
├── ygo-solver/
│   ├── data/examples/                首页练习
│   ├── data/inputs/                  五副牌的固定起局
│   └── target/release/ygo-solver.exe
└── ygopro-core-rust/
    └── data/external/BabelCDB/        本机卡库
```

已有独立卡库时，可将 `YGO_ROOT` 设为包含 `external/BabelCDB` 的目录。引擎和卡库已备好时，直接执行 `build`。编译时会预载卡库。在原目录更新卡库后，请重新编译，或给命令加上 `--fresh-cards` 直接读取 SQLite 文件。

以下示例均在仓库根目录、同一个 PowerShell 窗口运行。`search`、`branch` 和导出文件都需要新路径。续搜和回放请使用生成记录时的程序、引擎和卡库。求解器只读取当前格式，不迁移其他格式的快照或搜索库。

<a id="opening"></a>

## 先搜完整个回合

[首页练习](../data/examples/mo-ye.json)只保留讲解需要的牌。我方主卡组 6 张，起手莫邪和泰阿，额外卡组只有赤霄。对方主卡组 3 张，起手只有无限泡影。双方牌序和随机种子固定。换成完整构筑，结果会变。

已运行首页命令时直接看下一节。新建搜索时执行以下命令。

```powershell
$run = '.\runs\mo-ye'
$result = & $ygo search .\data\examples\mo-ye.json $run --progress-ms 0 | ConvertFrom-Json
$result.current | Select-Object complete, scoped, field_groups, resource_groups, end_scenes
(& $ygo graph $run | ConvertFrom-Json).graph | Select-Object terminal_walks, cycles
```

预期 `complete=True`、`scoped=True`。默认 `smart` 在本例中主动合并了选项，当前范围已搜完。素材可以反复选中、退选后再确认，因此 `terminal_walks` 为 `infinite`，终场数量仍然有限。

<a id="endings"></a>

## 为什么同一手牌有几种终场数

| 你想看什么 | 默认搜索的结果 | 查询方式 |
| --- | ---: | --- |
| 我方场上留了什么 | 9 种 | `scenes --group field`，加 `--seat 1` 可看对方 |
| 双方还剩哪些资源 | 29 组 | `scenes --terminal` 或 `--group resources` |
| 实际保存了多少条不同终场 | 53 条 | `scenes --group exact` |

`field` 看一方怪兽区和魔陷区的卡名、数量、表里、指示物和每张卡附带的超量素材。`resources` 还包括双方手牌、墓地、除外、生命值、主卡组和额外卡组剩余张数等。两种分组都忽略格位、表侧攻守、手牌及各区域内的排列和素材堆叠顺序。计数来自[场面记录](../src/search/view.rs)，分到同一组的路线仍可能用过不同效果或拥有不同的下一张抽牌。

```powershell
$fields = & $ygo scenes $run --group field | ConvertFrom-Json
$fields.scenes | Format-Table id, node, variants
& $ygo trace $run $fields.scenes[0].node --decisions
& $ygo scenes $run --terminal --group resources --limit 5
& $ygo scenes $run --terminal --group exact --card 69248256 --limit 5
```

`--group` 直接查询终场。`group_count` 是符合条件的总组数，`matched_scenes` 是分组前的记录数。每组的 `variants` 是该组的具体记录数，`node` 和 `board` 来自实际路线。用 `--after` 接上 `next_after` 翻页。`exact` 查询只列已有的具体记录。查询不会替你补搜被略去的格位。

要枚举全部原始选择，请另开严格搜索。也可以直接在已有的严格记录上使用上述两种分组。

```powershell
$full = '.\runs\mo-ye-exact'
& $ygo search .\data\examples\mo-ye.json $full --mode exact --progress-ms 0
(& $ygo status $full --details | ConvertFrom-Json).current
```

此时 `end_scenes=1067`，仍是 29 组双方资源和 9 种我方场面。例如“赤霄＋盖放暗转”在严格记录中有 7 个怪兽落点、2 种攻守、5 个盖放格、2 种莫邪抽卡选择、2 种泡影去向，合计 280 条。严格模式的 `scenes --terminal` 默认列具体记录。正在进行的搜索可用 `status --details` 查看已记录的分组数。

<a id="find"></a>

## 找到赤霄和暗转同时留场的路线

```powershell
$hit = & $ygo find $run '69248256+0:8:14821890' --terminal | ConvertFrom-Json
$node = $hit.matches[0].node
(& $ygo trace $run $node --decisions | ConvertFrom-Json).steps |
    Format-Table node, actor, prompt, index
& $ygo export $run $node .\runs\finish.json
& $ygo verify .\runs\finish.json
```

`69248256` 指我方怪兽区的赤霄，`0:8:14821890` 指我方魔陷区的相剑暗转。`find` 默认给出已记录的一条匹配路线。去掉 `--terminal` 可查途中场面，加 `--limit 5` 可多看几条。搜索仍有待办时，查不到目标只能说明当前记录里还没有。

目标写成 `席位:区域:卡号[:格位]`。席位和格位从 0 起。只写卡号默认查我方怪兽区，用 `+` 连接多个条件。同一张卡不能同时满足两个条件。

| 区域 | 手牌 | 怪兽区 | 魔陷区 | 墓地 | 除外 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 编号 | 2 | 4 | 8 | 16 | 32 |

`trace --decisions` 只列分叉，去掉 `--decisions` 可以查所有回答。`verify` 从起局重新执行快照中的操作。它可以检查这一条路线，无法单独证明整张图已经搜完。

<a id="imperm"></a>

### 第 8 种场面里，泡影用掉了吗？

沿用首页示例的 `$ygo` 和 `$run`。在「赤霄＋盖放的暗转」后面加一个条件，分别查对手手牌（`1:2`）和墓地（`1:16`）里的无限泡影（`10045474`）。

```powershell
$board = '69248256+0:8:14821890'
$held = & $ygo find $run "$board+1:2:10045474" --terminal --limit 10 | ConvertFrom-Json
$used = & $ygo find $run "$board+1:16:10045474" --terminal --limit 10 | ConvertFrom-Json
$held.matches.Count
$used.matches.Count
```

默认 `smart` 搜完后，两次查询各返回 4 条终场记录。泡影在墓地只能说明它已经离开了手牌。要看它何时发动、选了谁，取一条记录，导出发动前的快照。这次要查看完整操作，因为选择目标时只有一个选项，`--decisions` 会略过这一步。

```powershell
$node = $used.matches[0].node
$steps = (& $ygo trace $run $node | ConvertFrom-Json).steps
$imperm = $steps | Where-Object { $_.answer.Chain.source.code -eq 10045474 }
$before = '.\runs\before-imperm.json'
& $ygo export $run $imperm.parent $before
$state = & $ygo inspect $before --single | ConvertFrom-Json
$state.board.cards | Where-Object location -eq 4 | Format-Table code, sequence

$target = $steps | Where-Object { $_.actor -eq 1 -and $_.prompt -eq 'SelectCard' }
$target.answer.Cards.cards[0].code
```

快照里已有莫邪（`20001443`）和相剑衍生物（`20001444`）。这条路线里，对手只选过一次卡，最后一行输出的目标是莫邪（`20001443`）。泡影发动时衍生物已经在场，所以还能继续同调赤霄。要看对手直接连锁莫邪的分支，可对照下文的路线 A。

<a id="replay"></a>

## 逐层看完 9 种场面

[动图](../assets/mo-ye.gif)按影响我方场面构成的选择分成五层。同一层的分支一起展开，已经可以结束回合的场面保留编号。选格、选材、连锁顺序和重复放行等细节合并展示。图中的层数与引擎实际收到的回答次数分别统计。

1. **起手的五种选择。** 直接结束、盖放莫邪、盖放泰阿或通召泰阿，得到 1 至 4。通召莫邪的分支继续向下展开。
2. **莫邪的效果。** 不发动或被泡影无效时，场上只剩莫邪（5）。展示泰阿且效果通过时，衍生物登场。
3. **是否同调。** 保留莫邪与衍生物（6），或用两者同调召唤赤霄。
4. **暗转的去向。** 赤霄不发动或被泡影无效时得到赤霄单独留场（7）。效果通过时，可以把暗转加入手牌或除外。
5. **是否使用暗转。** 盖放暗转得到 8。暗转被除外后发动效果，生成衍生物，得到 9。把暗转留在手里或放弃除外后的效果，都会回到 7。

| 编号 | 我方场面 | 资源组 | `fast` | `smart` | 区分格位 | `exact` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 空场 | 1 | 1 | 1 | 1 | 1 |
| 2 | 盖放莫邪 | 1 | 1 | 1 | 5 | 5 |
| 3 | 盖放泰阿 | 1 | 1 | 1 | 5 | 5 |
| 4 | 泰阿 | 2 | 2 | 2 | 10 | 10 |
| 5 | 莫邪 | 2 | 2 | 2 | 10 | 10 |
| 6 | 莫邪＋衍生物 | 2 | 2 | 2 | 40 | 80 |
| 7 | 赤霄 | 12 | 28 | 28 | 98 | 196 |
| 8 | 赤霄＋盖放暗转 | 4 | 8 | 8 | 140 | 280 |
| 9 | 赤霄＋衍生物 | 4 | 8 | 8 | 120 | 480 |
| | **合计** | **29** | **53** | **53** | **429** | **1,067** |

同一行里，对手是否交泡影、莫邪是否抽牌、暗转留在牌组还是去了手牌或除外区，都会影响双方资源。横向展开时，先在严格记录中合并表侧攻守、保留所有格位，得到 429 条。再把攻击和守备分开，得到 1,067 条。429 只是演示用的中间计数。

结尾的入图回答数包括单选。耗时取本机对同一起局各跑五次的中位数，开启 `--profile`，每轮新建目录。三种模式的 9 种场面和 29 组资源逐组一致。

### 回放第 5、7、8 种场面

下面从三条具体路线核对泡影的发动时点。A、B、C 都从通召莫邪、展示泰阿开始。B、C 继续同调召唤赤霄，先发动墓地的莫邪，再连锁赤霄。

| 路线 | 对手的选择 | 回合结束时我方场上 | 我方手牌 | 回答数 |
| --- | --- | --- | --- | ---: |
| A | 连锁莫邪发动泡影 | 莫邪 | 泰阿 | 15 |
| B | 放行莫邪，连锁赤霄发动泡影 | 赤霄 | 泰阿、青眼白龙 | 30 |
| C | 保留泡影 | 赤霄、盖放的暗转 | 泰阿、青眼白龙 | 34 |

同一终场可能由不同的连锁顺序到达。要逐步核对这三条路线，可以用 `--single` 让每个实际询问都停下，再按原菜单的下标作答。下面的数组只适用于这份固定起局和当前的动作顺序。连续的 `0` 各自代表当时菜单的第一项，可能是选卡、确认，也可能是放行。

```powershell
$show = @(0,4,0,0,1,0)
$synchro = @(0,0,0,0,0,0,0,1,0,6,0,0,0,1,1)
$lines = [ordered]@{
    A = $show + @(1) + (@(0) * 8)
    B = $show + $synchro + @(1) + (@(0) * 8)
    C = $show + $synchro + (@(0) * 13)
}

$dest = New-Item -ItemType Directory -Path .\runs\replay
foreach ($label in $lines.Keys) {
    $state = '.\data\examples\mo-ye.json'
    $step = 0
    foreach ($choice in $lines[$label]) {
        $step++
        $file = Join-Path $dest.FullName "$label-$step.json"
        & $ygo step $state $choice $file --single | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "$label / $step" }
        $state = $file
    }
    & $ygo verify $state
}
```

每次 `verify` 都应返回 `verified=true` 和 `TurnEnd`。A 的第 6 步是莫邪展示泰阿后，B 的第 21 步是赤霄加入连锁后。分别查看两个响应窗口，席位 1 的下标 `0` 是放行，`1` 是发动泡影。

```powershell
(& $ygo inspect .\runs\replay\A-6.json --single | ConvertFrom-Json).actions
(& $ygo inspect .\runs\replay\B-21.json --single | ConvertFrom-Json).actions
```

整局的 9 种场面从尚未出牌时算起，包括盖放泰阿、直接结束等选项。固定路线 A 中莫邪的落点，展示泰阿后再搜，只剩 5 种我方场面。对手当场连锁泡影时只剩 1 种。

<a id="branch"></a>

## 从任一窗口继续搜索

如果还没有 `A-6.json`，先按[回放步骤](#replay)生成快照。从莫邪展示泰阿后开始，先搜一小段，再单独搜对手连锁泡影的分支。

```powershell
$window = '.\runs\window'
& $ygo search .\runs\replay\A-6.json $window --mode exact --edges 256 --progress-ms 0
(& $ygo here $window | ConvertFrom-Json).choices
$early = & $ygo branch $window 0 .\runs\early --action 1 --progress-ms 0 | ConvertFrom-Json
$early.current | Select-Object complete, end_scenes
```

此处节点 0 就是快照所在的时点。选定这次泡影后只剩 1 种终场。`branch` 新建独立目录，原图仍可继续。想留在原图中，使用 `focus` 切换入口。

```powershell
& $ygo focus $window 0 --action 0
& $ygo resume $window --edges 5000
& $ygo focus $window --home
& $ygo status $window
```

`focus --back` 回到上一入口，`--home` 回到整张图的根。`resume` 只处理当前入口下的待办。`--action` 是原菜单下标，`--choice` 是筛选后的下标。换局面前先看 `here` 或 `node` 的实际选项。

<a id="decks"></a>

## 换成完整牌组

同一行里的三个[起局](../data/inputs/)都用相同的五张起手。你可以先看没有干扰时的展开，再试对手手里有灰流丽，或场上已有鲜花女男爵的情况。点击表格里的链接可以查看对应的输入文件。

| 卡组 | 无干扰 | 灰流丽 | 鲜花女男爵 |
| --- | --- | --- | --- |
| 相剑 | [空场](../data/inputs/sword-open.json) | [手坑](../data/inputs/sword-ash.json) | [场上效果](../data/inputs/sword-field.json) |
| 烙印 | [空场](../data/inputs/branded-open.json) | [手坑](../data/inputs/branded-ash.json) | [场上效果](../data/inputs/branded-field.json) |
| 闪刀姬 | [空场](../data/inputs/sky-open.json) | [手坑](../data/inputs/sky-ash.json) | [场上效果](../data/inputs/sky-field.json) |
| 转生炎兽 | [空场](../data/inputs/salam-open.json) | [手坑](../data/inputs/salam-ash.json) | [场上效果](../data/inputs/salam-field.json) |
| 雷火沸动 | [空场](../data/inputs/ryzeal-open.json) | [手坑](../data/inputs/ryzeal-ash.json) | [场上效果](../data/inputs/ryzeal-field.json) |

下面用相剑对鲜花女男爵。换局面时，把 `sword-field.json` 替换成选中的文件名，并给 `$deck` 换个新路径。第一次运行最多记录 5,000 次回答，之后用 `resume` 继续。

```powershell
$deck = '.\runs\sword'
& $ygo search .\data\inputs\sword-field.json $deck --mode exact --edges 5000 --profile
& $ygo status $deck
& $ygo resume $deck --edges 5000
& $ygo profile $deck --run 1
& $ygo choices $deck --actor 1
& $ygo steps $deck
```

- `--edges` 限制本次新写入的回答数，单选也计入。工作线程试算的回答可能更多。`--ms` 可以另设时间预算。
- 可在另一个窗口执行 `& .\target\release\ygo-solver.exe pause .\runs\sword`。等当前批次保存后再用 `resume` 或 `focus`。
- `--profile` 记录阶段计时。`choices` 按动作类型统计，`steps` 按深度统计。希望看到内核细分时，用 `--hotspots` 单独复跑。

<a id="modes"></a>

## 结果能说明什么

| 模式 | 使用场景 |
| --- | --- |
| `exact` | 核对严格可达性。保留随机状态、格位和顺序，允许共享已验证相同的后续。 |
| `smart` | 默认模式。判重时可忽略随机游标，按双方卡片判断格位及手牌、额外卡组的顺序是否敏感。 |
| `fast` | 更积极地约简动作，可能漏解。适合先找候选路线。 |
| `tree` | 按路径分别展开。遇到循环时应设置时间或回答预算。 |

新建的 `smart`、`fast` 和 `tree` 默认使用 `--zones compact --early-zones --positions auto`。普通格与额外怪兽格各保留代表。连接指向、列限制、特定区域、攻守相关效果、战斗机会和指定表示的目标会影响保留范围。`tree` 仍按路径各自展开。`resume` 沿用建局时保存的搜索设置。

- `--zones all --positions all` 保留具体格位和攻守，其他规则仍按所选模式执行。`--zones auto` 只尝试合并部分从手牌发动的魔陷落点。
- `node 目录 节点 --explain` 的 `layout` 显示可用格位、限制和攻守偏好。`--action` 仍能从原菜单选用省略的格位或表示，`--choice` 选择保留的分支。
- `verify-reductions 目录` 重放被自动合并的选项。主动指定 `--positions atk` 或 `def` 会排除另一种表侧表示，属于自定义限制。

模拟按种子执行真实洗切，主动整理手牌不作为可选动作。要核对双方的全部响应，选 `--mode exact`，保留默认的 `--opponent all`，不要额外限制动作。指定对手总放行等条件后，结论只适用于该范围。

读结果时先确认当前入口、`complete`、`pending`、`blocked`、`cuts` 和 `scoped`。一条可回放路线说明双方做出这些选择时能抵达该场面。若要判断对手怎样应对都能做到，还要分析其他响应。

## 自定义起局与快照

复制一份[起局文件](../data/examples/mo-ye.json)，保留 `seed` 和 `flags`，修改双方的 `players` 和初始 `field`。`main` 从牌顶排到牌底，`opening` 是起手数。每张初始场上的牌需填写 `seat`、`location`、`sequence`、`position` 和 `code`。字段见 [World](../src/world.rs)。

只想改变起手时，`search` 可接受 `--hand "卡号|卡号"` 和 `--opp-hand "卡号|卡号"`。我方从牌组已有副本中取牌，指定数量不能超过起手数。少写的部分仍按牌序补齐。对手缺少指定卡时可替换起手占位牌。

已有连锁、次数限制或墓地历史时，请从 `export` 得到的快照继续。手填场面无法补回此前的操作。快照与路线可能包含双方的私有信息，分享前请看[安全与隐私](../SECURITY.md)。其余参数见 `& $ygo --help`。
