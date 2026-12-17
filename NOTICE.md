# 来源与许可 · Sources and licensing

[项目首页](README.md) · [English README](README.en.md) · [性能实验](docs/performance.md)

YGO Solver 的代码使用 [AGPL-3.0-or-later](LICENSE)。第三方代码和数据的来源分列如下。<br>
YGO Solver is licensed under [AGPL-3.0-or-later](LICENSE). Third-party code and data are identified separately below.

| 组件 / Component | 来源 / Source | 用途 / Use |
| --- | --- | --- |
| 规则引擎 / Engine | [YGO-research/ygopro-core-rust](https://github.com/YGO-research/ygopro-core-rust/tree/6c20a3e6989e00aa5b68ef20d539b8eb531cefe0), fork of [tsoj/ygopro-core-rust](https://github.com/tsoj/ygopro-core-rust) | 通过相邻目录中的 Rust 库执行决斗。Sibling Rust crates run the duel. |
| 规则与卡片脚本 / Rules and scripts | [edo9300/ygopro-core](https://github.com/edo9300/ygopro-core) · [ProjectIgnis/CardScripts](https://github.com/ProjectIgnis/CardScripts) | 引擎移植的上游实现。Sources of the Rust port. |
| 卡片数据 / Card data | [ProjectIgnis/BabelCDB](https://github.com/ProjectIgnis/BabelCDB/tree/f59125367f43ae566604e75ea4f5307fcc83b349) | 安装时单独获取，存放在引擎目录。Fetched separately into the engine directory. |
| [首页头图 / README banner](assets/swordsoul.webp) | [YGOPRODeck](https://ygoprodeck.com/api-guide/) | 相剑卡面来自 YGOPRODeck，背景由 AI 生成。代码许可不涵盖卡图。The banner uses card images from YGOPRODeck on an AI-generated background. The code license does not cover the card artwork. |
| 决策动图 / Decision replay | [莫邪练习 / Mo Ye exercise](data/examples/mo-ye.json) | [分层图](docs/guide.md#replay)按三种搜索模式的实测结果制作，覆盖九种我方场面。The [animation](docs/guide.en.md#replay) shows all nine fields recorded across three search modes. |
| 计时数据 / Timing data | [卡组预计算](docs/benchmarks/deck-plan.csv) · [格位与攻守](docs/benchmarks/layouts.csv) · [烙印对灰](docs/performance.md#branded-ash) | 使用固定起局比较预计算、选项约简和搜索覆盖范围。Local runs measure deck precomputation, choice reduction and search coverage. |
| 开局库 / Opening book | [tsoj/yugioh_AI · match2.jsonl.zst](https://github.com/tsoj/yugioh_AI/blob/813acf98273949b6db3d60a19ba2fe801ca82f7a/books/match2.jsonl.zst) | [五副固定起手](data/five.json)取自此库。仓库仅保留提取的样例。Only the extracted examples are included. |
| 组合求解器 / Combo solver | [Armytille/ygo-combo-solver](https://github.com/Armytille/ygo-combo-solver/tree/fd5d30e3d71fa309585b9411c895377da9c3e2fe) | 动作约简与局面判重的研究参考。Reference for action reduction and state merging. |

构建、搜索和牌组检查都直接使用仓库中的[样例](data/inputs/)。只有重新提取样例时才需要 Python 3.14 的 `compression.zstd`。[提取脚本](tools/five_hands.py)加上 `--download` 后会在内存中读取上游原库，核对 SHA-256 后再解压。若本地已有 `data/books/match2.jsonl.zst`，可去掉 `--download` 离线提取。<br>
The build, searches and deck checks work without the source book. Regenerating the examples requires Python 3.14 with `compression.zstd`. With `--download`, the script reads the pinned book into memory and checks its SHA-256 before decompression. Omit the flag to use a local copy at `data/books/match2.jsonl.zst`.

```powershell
python -B .\tools\five_hands.py .\target\five.json --scenarios .\target\inputs --download
```

请使用新的输出路径。发布可执行文件时请留意，[构建脚本](build.rs)会把预载卡片数据写入二进制文件。<br>
Use fresh output paths. The build script embeds preloaded card data in the binary. Review that data before redistributing a build.

本项目由社区独立开发，与游戏发行方无隶属关系。<br>
This independent project is unaffiliated with the game's publishers.
