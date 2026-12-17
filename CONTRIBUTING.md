# 参与开发

[首页](README.md) · [使用指南](docs/guide.md) · [申请功能或报告问题](https://github.com/YGO-research/ygo-solver/issues/new/choose) · [English](#english)

欢迎用中文或英文提 Issue 和 PR。一个能重现问题的小起局、一条漏掉的展开或一份实测数据都很有帮助。

## 提交一个局面

- **漏选项或终场不同**　附上可公开的输入、搜索模式和预算。指出最早在哪个询问、哪一方、哪个回答出现差异。若从中途开始，请带上此前的必要动作。
- **搜索太慢**　提供牌表、起手、对手场面、线程数和停止条件。分别报告首个结果时间、总时间和实际覆盖范围。可参考[性能复盘](docs/performance.md)。
- **想找一条路线**　说明目标场面、允许的消耗和对手能做什么。请区分“有一种选法可达”和“对手怎么响应都能做到”。

可以从[莫邪练习](data/examples/mo-ye.json)或[固定起局](data/inputs/)精简问题。请先检查[隐私信息](SECURITY.md)，避免附上私人牌组、完整搜索库、卡库和编译产物。

## 准备 PR

只改文档或插图时，请检查相对链接、实际命令和窄屏显示。改动搜索逻辑时，先按[指南](docs/guide.md)准备依赖，再从仓库根目录运行以下命令。牌组检查还需要 Python 3.10 或更高版本。

```sh
cargo fmt --check
cargo fmt --manifest-path tools/xtask/Cargo.toml --check
cargo clippy --manifest-path tools/xtask/Cargo.toml --locked --all-targets -- -D warnings
cargo clippy --release --locked --lib --bins --no-deps -- -D warnings
cargo deck-check --only sword-baronne gunkan sky-ash
```

- 改判重、选材或规则推进时，选[相关起局](docs/verification.md)核对双方的合法回答和后续。说明哪些图搜完、哪些只比较了前缀。
- 改性能时，固定输入、引擎、线程和预算，交替运行对照端和新版。报告中位数、实算回答和入图回答。只切换卡组预计算的默认对照无法单独衡量其他优化，对照程序使用相同记录格式时，可通过 `--baseline` 指定。
- 改快照、游标或动作格式时，注明格式变化，并核对新建、暂停、续搜和回放的结果。

规则内核的改动请提交到[引擎仓库](https://github.com/YGO-research/ygopro-core-rust)。本仓库通过[依赖清单](tools/sources.json)固定引擎和数据版本。

<a id="english"></a>

## Contributing

[English home](README.en.md) · [Build guide](docs/guide.en.md) · [Open an issue](https://github.com/YGO-research/ygo-solver/issues/new/choose)

Issues and pull requests are welcome in Chinese or English. Share a public starting position, mode, limits, relevant prior actions and the first prompt where the behavior diverges. For a combo request, describe the target, the resources you can spend and which opposing replies the line must survive. Check [privacy guidance](SECURITY.md) before sharing files.

For documentation changes, check links, examples and narrow screens. For code, run the Cargo commands above after `cargo setup`. Deck checks need Python 3.10 or later. Include [relevant deck comparisons](docs/verification.md#english) and distinguish complete graphs from budgeted prefixes.

Keep the input, engine, thread count and limits fixed when comparing performance. Report median timings, evaluated answers and stored answers. Use `--baseline` for a build with the same record format. When the format changes, check creation, pause, resume and replay. Send engine changes to the [engine repository](https://github.com/YGO-research/ygopro-core-rust).
