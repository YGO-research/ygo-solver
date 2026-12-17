<p align="center">
  <img width="100%" src="assets/swordsoul.webp" alt="A golden path through the Swordsoul search tree leads from Mo Ye to Chengying.">
</p>

<h1 align="center">YGO Solver</h1>

<p align="center">
  A Rust solver for Yu-Gi-Oh! that enumerates end boards and replays combo lines within a single turn. · <a href="README.md">简体中文</a>
</p>

<p align="center">
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-2024-C65D35?style=flat-square&amp;logo=rust&amp;logoColor=white&amp;labelColor=24292F" alt="Rust edition 2024"></a>
  <a href="docs/guide.en.md"><img src="https://img.shields.io/badge/Windows-x64-2874C2?style=flat-square&amp;labelColor=24292F" alt="Windows x64"></a>
  <a href="https://github.com/YGO-research/ygopro-core-rust"><img src="https://img.shields.io/badge/Engine-ygopro--core--rust-087F75?style=flat-square&amp;labelColor=24292F" alt="Engine: ygopro-core-rust"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-AGPL--3.0--or--later-6554C0?style=flat-square&amp;labelColor=24292F" alt="AGPL-3.0-or-later"></a>
</p>

<p align="center">
  <a href="#run-example"><strong>Quick start</strong></a> ·
  <a href="docs/guide.en.md">Guide</a> ·
  <a href="#performance">Benchmarks</a> ·
  <a href="#roadmap">Roadmap</a>
</p>

## Search model

YGO Solver starts from an opening position or a saved snapshot, with deck order and the random seed fixed. The [rules engine](https://github.com/YGO-research/ygopro-core-rust) generates legal actions and resolves effects. The search explores both players’ choices under the selected mode and records which end boards are reachable within the turn.

In the [search graph](src/search/graph.rs), each node represents a duel state and each edge an action or response. Paths that reach equivalent states can share the rest of the search. Each path remains available for replay.

### Enumerating end boards

In this [Swordsoul example](data/examples/mo-ye.json), the turn player opens with Mo Ye and Taia. Chixiao is the only Extra Deck monster. The opponent holds Infinite Impermanence. Gold highlights new branches at each layer. Numbers identify distinct end boards on the turn player’s side.

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/mo-ye-narrow.en.gif">
    <img width="100%" src="assets/mo-ye.en.gif" alt="The search reveals 4, 5, 6, 7 and finally 9 fields. There are 29 resource groups and 1,067 distinct end boards when every slot and battle position is counted.">
  </picture>
</p>

All three modes found [**9 distinct boards**](docs/guide.en.md#replay) on the turn player’s side and [**29 resource combinations**](docs/guide.en.md#endings) across both players. For example, board 8 always shows Chixiao and a Set Blackout. Whether Infinite Impermanence is in the opponent’s hand or Graveyard determines which resource group the result belongs to.

## What you can search

- [Explore an opening hand](docs/guide.en.md#opening). Fix both hands and deck order, then compare hand trap timings. To practice going second, try [playing into Baronne](data/inputs/sword-field.json).
- [Find a card combination](docs/guide.en.md#find). Filter saved positions by the cards you want, then replay both players’ decisions to see which interruptions the line faced.
- [Continue from a decision](docs/guide.en.md#branch). Pause and resume the search, try a different choice or export a snapshot to start a separate search.

| Mode | When to use it |
| --- | --- |
| `fast` | Find a line quickly. It skips some choices between duplicate cards and some ways of ordering materials or independent plays. It can miss lines. |
| `smart` | **Default** for exploring a hand. Effects in both decks determine which zones and face-up battle positions can be merged. Comparisons may ignore some differences in card order and how far the random sequence has advanced. |
| `exact` | Check whether a specific board is reachable. It tracks zones, battle positions, card order and RNG state. It reuses results only after verifying that the same plays follow. |

The search mode determines which branches to explore. Grouping determines how to count the saved results. In this example, `fast` and `smart` each saved 53 end states. Tracking every zone and battle position in `exact` produced [1,067](docs/guide.en.md#replay).

<a id="run-example"></a>

## Quick start

On Windows x64, install PowerShell 7, Git 2.49 or later and [stable Rust with MSVC](https://rustup.rs/). Select **Desktop development with C++** in Visual Studio Build Tools.

### Search the hand from the animation

Run these commands in PowerShell. `setup` downloads the engine and card databases. The first build compiles all card scripts and can take over ten minutes.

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

The default mode is `smart`. Expect `True` for `complete`, followed by `9`, `29` and `53`. Choose a new path for `$run` each time you start a fresh search. To continue a paused search, run `& $ygo resume $run`.

### Find a line where your opponent used Imperm

In the same PowerShell session, look for Chixiao and Blackout on your field with Imperm in your opponent’s Graveyard. Filter the replay to show only your opponent’s decisions.

```powershell
$goal = '69248256+0:8:14821890+1:16:10045474'
$hit = & $ygo find $run $goal --terminal | ConvertFrom-Json
$node = $hit.matches[0].node
(& $ygo trace $run $node --decisions | ConvertFrom-Json).steps |
    Where-Object actor -eq 1 |
    Format-Table prompt, index
```

The two `SelectChain` choices are `0` and `1`. Your opponent let Mo Ye resolve, then activated Imperm after the Token appeared. This line works against that timing. To test an earlier Imperm, search the branch where your opponent chains it to Mo Ye. [Check the timing and target](docs/guide.en.md#imperm).

To check every zone and battle position, add `--mode exact` to a fresh search. Run `& $ygo status $run --details` to see the group counts.

For a full deck, try [one of 15 starting positions](docs/guide.en.md#decks). Each deck has the same five-card hand against an open board, Ash Blossom in hand or Baronne on the field.

[Opening files](data/inputs/) · [Resume from a snapshot](docs/guide.en.md#branch) · [Check search coverage](docs/guide.en.md#modes)

<a id="performance"></a>

## Search performance

We’re speeding up effect resolution and avoiding repeated work. For complete searches, we measure elapsed time and the number of responses evaluated. For timed searches, we compare how many fields and resource combinations each build finds.

### Optimizations in use

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/efficiency-narrow.en.png">
    <img width="100%" src="assets/benchmarks/efficiency.en.png" alt="Five paired trials of Swordsoul against Baronne. An in-memory graph and background writes cut search time from 29.65 s to 9.88 s. Sharing continuations on six threads cut it from 8.022 s to 3.634 s.">
  </picture>
</p>

These [five experiments](docs/performance.md#history) used a fixed Swordsoul position against Baronne. Each row reports speedup against its own baseline. The shared-continuation experiment held the thread count at six. The last comparison changed both the thread count and the limit on concurrent tasks.

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/work-narrow.en.png">
    <img width="100%" src="assets/benchmarks/work.en.png" alt="After merging interchangeable zones and face-up battle positions, smart evaluated 30.22% to 99.97% fewer responses across eight positions. Mo Ye and Taia dropped from 5,876,036 to 1,765 evaluations.">
  </picture>
</p>

Merging interchangeable zones and face-up battle positions cut the number of responses evaluated in `smart` mode from 5,876,036 to **1,765** for the Mo Ye hand. The full search dropped from **59.10 s to 79 ms**. The wait for the first board barely changed, from 41.2 ms to 41.8 ms.

The counts include forced choices and work that never entered the graph. In all eight test positions, `smart` and `fast` found the same sets of fields and resource combinations as `exact`.

<details>
<summary>Timings and setup for all eight positions</summary>

| Starting position | Before | After |
| --- | ---: | ---: |
| Mo Ye + Taia | 59,096&nbsp;ms | 78.6&nbsp;ms |
| Gunkan | 17,542&nbsp;ms | 70.7&nbsp;ms |
| Swordsoul vs. Baronne | 2,874&nbsp;ms | 626.8&nbsp;ms |
| Sky Striker, mid-turn | 472.7&nbsp;ms | 85.8&nbsp;ms |
| Ryzeal, mid-turn | 264.1&nbsp;ms | 66.0&nbsp;ms |
| Swordsoul, mid-turn | 172.0&nbsp;ms | 84.7&nbsp;ms |
| Branded, mid-turn | 126.5&nbsp;ms | 76.6&nbsp;ms |
| Salamangreat, mid-turn | 61.5&nbsp;ms | 59.1&nbsp;ms |

Each time covers a full `smart` search from the listed position to the end of the turn. Mid-turn runs start at a saved decision. We report the median of three runs per build on Windows 10 x64 with a Ryzen 7 9800X3D. The animation uses a separate five-run median.

[Full comparison (Chinese)](docs/performance.md#layouts) · [Raw timings](docs/benchmarks/layouts.csv) · [Verification](docs/verification.md#english)

</details>

We tested five Branded hands against Ash Blossom with a five-second budget per search. We ran each hand three times, took its median counts for resource groups and fields, then summed across hands.

<p align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="assets/benchmarks/coverage-narrow.en.png">
    <img width="100%" src="assets/benchmarks/coverage.en.png" alt="Branded against Ash Blossom with five seconds per search. Across five hands, resource groups rose from 4,091 to 13,210 in smart and 8,281 to 14,446 in fast. Mirrorjade hits rose from 5 to 9 and from 12 to 15 out of 15 runs.">
  </picture>
</p>

On the same time budget, the new build found **3.23×** as many resource groups in `smart` and **1.74×** as many in `fast`. All runs stopped at the time limit. A hit means the search found at least one line ending on Mirrorjade. The opponent could choose to hold Ash Blossom.

[Results by hand (Chinese)](docs/performance.md#time-budget) · [Raw timings](docs/benchmarks/branded-ash.csv) · [Chart generator](tools/plot_benchmarks.py)

### Implementation

| Area | How it works |
| --- | --- |
| [Duplicates](src/search/graph/key.rs) | An index flags possible matches. The search then compares their engine states. |
| [Shared lines](src/search/subtree.rs) | When two lines converge, the search verifies that the same plays follow and explores them once. You can still replay either line. |
| [Placement](src/search/graph/policy.rs) | The default mode merges interchangeable choices but keeps those that affect columns, Link Arrows, Chains or combat. |
| [End boards](src/search/endings.rs) | Group saved results by one player’s field or both players’ resources. Each group includes a line you can replay. |
| [Cache](src/search/cache.rs) | The cache stores keyframes for positions that are costly to restore and frequently revisited. Its size adjusts to the hit rate and memory pressure. |
| [Parallelism](src/search/pool.rs) | Workers explore branches in parallel and merge results in the original choice order. |
| [Storage](src/search/memory/writer.rs) | A background thread saves one batch while the search works on the next. |
| [Card effects](https://github.com/YGO-research/ygopro-core-rust/blob/6c20a3e6989e00aa5b68ef20d539b8eb531cefe0/ygo-core/src/search_plan.rs) | The engine indexes effect dependencies and summoning procedures for both decks at the start of the duel to avoid repeated scans. |

The [engineering notes (Chinese)](docs/performance.md) cover the bottlenecks we measured, the changes we tried and the ones that fell short.

<a id="roadmap"></a>

## Project roadmap

### Core capabilities

- [ ] Speed up the rules engine and the search (**in progress**)
- [ ] Recognize equivalent positions and avoid searching them twice
- [ ] Add search algorithms and improve branch ordering
- [ ] Expand correctness checks and performance benchmarks
- [ ] Search across turns and account for hidden information such as an unknown hand

### Solver capabilities

- [ ] Guide the search toward a target board
- [ ] Find lines for a given combination of cards and compare their length and cost
- [ ] Find strategies that account for each player’s responses
- [ ] Analyze outcomes and calculate the odds of reaching a goal

### Player applications

- [ ] Suggest combo lines for an opening hand
- [ ] Compare different timings for hand traps and other interruptions
- [ ] Evaluate end boards and find ways to break them
- [ ] Compare deck builds and tune card ratios
- [ ] Review duels and practice key decisions

### Tools and integrations

- [ ] Explore branches in a graphical interface
- [ ] Connect to popular duel simulators
- [ ] Publish an API and developer tools

## Contribute

[Open an issue](https://github.com/YGO-research/ygo-solver/issues/new/choose) if a play is missing or a search is slow. Include your opening hand, your opponent’s board, the search mode and the decision where it happened. For a combo request, describe the board you want and the interruptions your opponent can use.

We welcome [pull requests](CONTRIBUTING.md#english) with new starting positions, clearer documentation or search improvements. Snapshots include both players’ hands, deck order and the random seed. Check [what’s safe to share](SECURITY.md#english) before posting one.

[Engine, artwork and data credits](NOTICE.md) · [License](LICENSE)
