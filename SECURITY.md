# 安全与隐私

[首页](README.md) · [参与开发](CONTRIBUTING.md) · [English](#english)

YGO Solver 按完全信息模式运行。起局、快照、搜索库和回放输出可能包含双方的手牌、牌序、盖卡、随机种子和未公开的选择。计时报告还可能包含本机目录。

## 分享复现步骤

1. 优先用[莫邪练习](data/examples/mo-ye.json)或[固定起局](data/inputs/)重现问题，写明所用文件和命令。
2. 如果必须使用自定义起局，只保留复现所需的牌和动作。在新目录重跑，确认精简后的输入仍会触发问题。
3. 公开前检查起局、输出和截图。一般只需提供首个异常询问、双方选择、`current` 摘要或经过检查的计时字段。请不要附上整个运行目录。

## 敏感问题

需要私下沟通时，先通过 [Issue](https://github.com/YGO-research/ygo-solver/issues/new) 请求私下联系。公开说明受影响的版本和功能即可，暂时省略敏感细节、复现文件和个人联系方式。

<a id="english"></a>

## Security and privacy

Snapshots, searches and replays can reveal both hands, deck order, face-down cards, the seed and private decisions. Timing reports may include local paths.

Prefer [the teaching example](data/examples/mo-ye.json) or a [fixed opening](data/inputs/) when reporting a problem. If you need a custom input, minimize it and reproduce the issue in a fresh directory. Check screenshots and output before posting. A command, the first differing prompt and a redacted summary are usually enough. Keep the full run directory private.

For a sensitive issue, [request a private contact](https://github.com/YGO-research/ygo-solver/issues/new) first. Name the affected version and feature. Keep sensitive details, reproductions and personal contact information out of public issues.
