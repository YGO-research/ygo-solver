# YGO Solver user guide

[English home](../README.en.md) · [中文指南](guide.md) · [Deck comparisons](verification.md#english) · [Performance notes in Chinese](performance.md)

## Build on Windows x64

Install PowerShell 7, Git 2.49 or later and [stable Rust with the MSVC toolchain](https://rustup.rs/). In Visual Studio Build Tools, select **Desktop development with C++** and include the Windows SDK. The CLI runs without Python.

```powershell
git clone https://github.com/YGO-research/ygo-solver.git
Set-Location ygo-solver
.\run.ps1 setup
.\run.ps1 build
$ygo = '.\target\release\ygo-solver.exe'
```

`setup` reads [the pinned revisions](../tools/sources.json), checks out the engine next to this repository and verifies the SHA-256 hashes of 14 database files. A detached HEAD is expected. A conflicting engine revision or database file stops setup and leaves existing files intact. The first release build compiles the full card registry and can take several minutes.

```text
workspace/
├── ygo-solver/
│   ├── data/examples/                README exercise
│   ├── data/inputs/                  five decks with fixed openings
│   └── target/release/ygo-solver.exe
└── ygopro-core-rust/
    └── data/external/BabelCDB/        local card data
```

To use a separate data directory, set `YGO_ROOT` to the directory containing `external/BabelCDB`. Once the engine and data are in place, run `build`. The build embeds the card catalog. If you update the databases in place, rebuild or pass `--fresh-cards` to read the SQLite files directly.

Run the examples from the repository root in the same PowerShell session. Use fresh paths for new searches, branches and exported files. Resume and replay with the same solver, engine and card data that produced the records. The solver reads only the current snapshot and database formats.

<a id="opening"></a>

## Search one turn

The [README exercise](../data/examples/mo-ye.json) uses small teaching decks. Player 0 opens with Mo Ye and Taia from a six-card Main Deck and has only Chixiao in the Extra Deck. Player 1 opens with Infinite Impermanence from a three-card deck. The seed and both deck orders are fixed. A full deck will give different results.

Skip to the next section if you already ran the README example.

```powershell
$run = '.\runs\mo-ye'
$result = & $ygo search .\data\examples\mo-ye.json $run --progress-ms 0 | ConvertFrom-Json
$result.current | Select-Object complete, scoped, field_groups, resource_groups, end_scenes
(& $ygo graph $run | ConvertFrom-Json).graph | Select-Object terminal_walks, cycles
```

Expect `complete=True` and `scoped=True`. The default `smart` search has finished within its chosen scope. Players can repeatedly select and deselect a material before completing the summon, so `terminal_walks` is `infinite` even with a finite number of boards.

<a id="endings"></a>

## Reading the three end-board counts

| Question | Default result | Query |
| --- | ---: | --- |
| What stays on my field? | 9 fields | `scenes --group field`, or add `--seat 1` for the opponent |
| What resources do both players have? | 29 groups | `scenes --terminal` or `--group resources` |
| How many concrete end boards were saved? | 53 boards | `scenes --group exact` |

`field` compares the cards in one player’s Monster and Spell & Trap Zones, including copies, face-up or face-down status, counters and the materials attached to each Xyz Monster. `resources` also includes both hands, Graveyards, banished cards, LP and remaining Main and Extra Deck sizes. Both ignore slots, face-up battle positions, ordering within zones and the order of materials on a monster. A group describes a [recorded board](../src/search/view.rs). Its members can have different effect histories or different next draws.

```powershell
$fields = & $ygo scenes $run --group field | ConvertFrom-Json
$fields.scenes | Format-Table id, node, variants
& $ygo trace $run $fields.scenes[0].node --decisions
& $ygo scenes $run --terminal --group resources --limit 5
& $ygo scenes $run --terminal --group exact --card 69248256 --limit 5
```

`--group` implies terminal boards. `group_count` gives the number of matching groups and `matched_scenes` gives the number of concrete boards before grouping. Each row includes `variants`, the number of boards it represents, and a real `node` and `board` for replay. Pass `next_after` to `--after` to get the next page. An `exact` query only lists saved boards. To explore skipped choices, start a separate exact search.

```powershell
$full = '.\runs\mo-ye-exact'
& $ygo search .\data\examples\mo-ye.json $full --mode exact --progress-ms 0
(& $ygo status $full --details | ConvertFrom-Json).current
```

Here `end_scenes=1067` with the same 29 resource groups and 9 fields. Chixiao with a Set Blackout alone accounts for 280 boards across seven Monster Zones, two battle positions, five back-row slots, the choice of drawing with Mo Ye and whether Imperm was spent. Exact searches list concrete boards by default. You can request either grouping on existing records. During a search, `status --details` counts groups recorded so far.

<a id="find"></a>

## Find Chixiao and Blackout together

```powershell
$hit = & $ygo find $run '69248256+0:8:14821890' --terminal | ConvertFrom-Json
$node = $hit.matches[0].node
(& $ygo trace $run $node --decisions | ConvertFrom-Json).steps |
    Format-Table node, actor, prompt, index
& $ygo export $run $node .\runs\finish.json
& $ygo verify .\runs\finish.json
```

`69248256` asks for Chixiao in your Monster Zone. `0:8:14821890` asks for Blackout in your Spell & Trap Zone. By default, `find` returns one match from the recorded graph. Drop `--terminal` to include intermediate boards or add `--limit 5` to see more matches. A miss while work is pending means no match has been recorded yet.

A goal takes the form `seat:zone:card_id[:slot]`. Seats and slots start at 0. A bare card ID refers to player 0’s Monster Zone. Join conditions with `+`. Each condition needs its own copy of the card.

| Zone | Hand | Monster | Spell & Trap | Graveyard | Banished |
| --- | ---: | ---: | ---: | ---: | ---: |
| ID | 2 | 4 | 8 | 16 | 32 |

`trace --decisions` shows branch points. Omit `--decisions` to see every answer. `verify` replays a snapshot from the initial state. This verifies one route. Check the search status separately for coverage.

<a id="imperm"></a>

### Did your opponent use Imperm on board 8?

Use `$ygo` and `$run` from the README example. Start with Chixiao and a Set Blackout, then look for Infinite Impermanence (`10045474`) in your opponent’s hand (`1:2`) or Graveyard (`1:16`).

```powershell
$board = '69248256+0:8:14821890'
$held = & $ygo find $run "$board+1:2:10045474" --terminal --limit 10 | ConvertFrom-Json
$used = & $ygo find $run "$board+1:16:10045474" --terminal --limit 10 | ConvertFrom-Json
$held.matches.Count
$used.matches.Count
```

After a complete `smart` search, each query returns four end states. Finding Imperm in the Graveyard alone tells you nothing about its timing or target. Pick one result and export the position just before activation. Use the full trace here. With only one legal target, `--decisions` skips the target selection.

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

Mo Ye (`20001443`) and the Swordsoul Token (`20001444`) are already on the field. The opponent picks a card only once in this line. The last command prints Mo Ye’s ID (`20001443`). With the Token already in play, you can still Synchro Summon Chixiao. Compare this with line A below, where your opponent chains Imperm to Mo Ye’s effect.

<a id="replay"></a>

## Follow all nine fields, one layer at a time

The [animation](../assets/mo-ye.en.gif) groups decisions by how they change your field. Each layer reveals its branches together. Numbered fields stay visible as other lines continue. Slot selection, material choices, Chain order and repeated passes can take several engine prompts within one illustrated layer.

1. **Five opening moves.** End immediately, Set Mo Ye, Set Taia or Normal Summon Taia for fields 1–4. Normal Summoning Mo Ye opens the next layer.
2. **Mo Ye’s effect.** Decline or have Imperm negate it to end on Mo Ye alone (5). Reveal Taia and resolve the effect to summon a Token.
3. **Synchro Summon.** Keep Mo Ye and the Token (6), or use both to summon Chixiao.
4. **Blackout’s destination.** Declining Chixiao’s effect or losing it to Imperm gives field 7. If it resolves, add Blackout to your hand or banish it.
5. **Blackout’s effect.** Set Blackout for field 8, or use its effect when banished to summon a Token for field 9. Keeping it in hand or declining the Token also leads to field 7.

| # | Your field | Resource groups | `fast` | `smart` | All slots | `exact` |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Empty field | 1 | 1 | 1 | 1 | 1 |
| 2 | Set Mo Ye | 1 | 1 | 1 | 5 | 5 |
| 3 | Set Taia | 1 | 1 | 1 | 5 | 5 |
| 4 | Taia | 2 | 2 | 2 | 10 | 10 |
| 5 | Mo Ye | 2 | 2 | 2 | 10 | 10 |
| 6 | Mo Ye + Token | 2 | 2 | 2 | 40 | 80 |
| 7 | Chixiao | 12 | 28 | 28 | 98 | 196 |
| 8 | Chixiao + Set Blackout | 4 | 8 | 8 | 140 | 280 |
| 9 | Chixiao + Token | 4 | 8 | 8 | 120 | 480 |
| | **Total** | **29** | **53** | **53** | **429** | **1,067** |

Rows split by whether the opponent spent Imperm, whether Mo Ye drew a card and where Blackout ended up. The horizontal expansion first groups face-up battle positions in the exact records while keeping every slot. That intermediate view has 429 boards. Separating Attack and Defense Positions gives 1,067.

Stored answers include forced ones. The final screen shows median local timings from five runs per mode with `--profile`, each in a fresh directory. All three modes matched on the same nine fields and 29 resource groups.

### Replay examples for fields 5, 7 and 8

These three lines check the timing of Imperm. All begin with a Normal Summon of Mo Ye revealing Taia. In B and C, Mo Ye and the Token become Chixiao. Mo Ye activates in the Graveyard as Chain Link 1 and Chixiao activates as Chain Link 2.

| Line | Opponent’s choice | Your field at turn end | Your hand | Answers |
| --- | --- | --- | --- | ---: |
| A | Chain Imperm to Mo Ye | Mo Ye | Taia | 15 |
| B | Pass on Mo Ye, chain Imperm to Chixiao | Chixiao | Taia, Blue-Eyes White Dragon | 30 |
| C | Keep Imperm in hand | Chixiao and a Set Blackout | Taia, Blue-Eyes White Dragon | 34 |

Multiple Chain orders can lead to the same board. To reproduce these three sequences, use `--single` to stop at every prompt. The arrays below are original menu indices for this fixture and this action order. A zero always selects the first item at that prompt, which could mean selecting a card, confirming a choice or passing.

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

Each replay should report `verified=true` and `TurnEnd`. A step 6 is the response window after revealing Taia. B step 21 is the window after Chixiao joins the Chain. In both prompts, player 1 can choose `0` to pass or `1` to activate Imperm.

```powershell
(& $ygo inspect .\runs\replay\A-6.json --single | ConvertFrom-Json).actions
(& $ygo inspect .\runs\replay\B-21.json --single | ConvertFrom-Json).actions
```

The nine fields count from the opening hand, including setting Taia and simply ending the turn. Start from step 6 of line A after revealing Taia and five fields remain. Chaining Imperm immediately leaves just one.

<a id="branch"></a>

## Continue from a decision

Use [the replay instructions](#replay) to create `A-6.json` if you haven’t already. Start just after Mo Ye reveals Taia, then search the branch where your opponent chains Imperm.

```powershell
$window = '.\runs\window'
& $ygo search .\runs\replay\A-6.json $window --mode exact --edges 256 --progress-ms 0
(& $ygo here $window | ConvertFrom-Json).choices
$early = & $ygo branch $window 0 .\runs\early --action 1 --progress-ms 0 | ConvertFrom-Json
$early.current | Select-Object complete, end_scenes
```

Node 0 now refers to the saved window. Activating Imperm here leaves one end board. `branch` writes an independent search. To stay in the original graph, move its active root with `focus`.

```powershell
& $ygo focus $window 0 --action 0
& $ygo resume $window --edges 5000
& $ygo focus $window --home
& $ygo status $window
```

`focus --back` returns to the previous root. `--home` restores the original root. `resume` works within the active root. `--action` selects an original menu index and `--choice` selects a filtered index. Check `here` or `node` before picking an action in another position.

<a id="decks"></a>

## Try a full deck

Each row uses the same five-card hand in three [starting positions](../data/inputs/). Compare an uninterrupted opening with Ash Blossom in your opponent’s hand or Baronne de Fleur on their field. Each link opens the input file.

| Deck | Open | Ash | Baronne |
| --- | --- | --- | --- |
| Swordsoul | [Open](../data/inputs/sword-open.json) | [Ash](../data/inputs/sword-ash.json) | [Baronne](../data/inputs/sword-field.json) |
| Branded | [Open](../data/inputs/branded-open.json) | [Ash](../data/inputs/branded-ash.json) | [Baronne](../data/inputs/branded-field.json) |
| Sky Striker | [Open](../data/inputs/sky-open.json) | [Ash](../data/inputs/sky-ash.json) | [Baronne](../data/inputs/sky-field.json) |
| Salamangreat | [Open](../data/inputs/salam-open.json) | [Ash](../data/inputs/salam-ash.json) | [Baronne](../data/inputs/salam-field.json) |
| Ryzeal | [Open](../data/inputs/ryzeal-open.json) | [Ash](../data/inputs/ryzeal-ash.json) | [Baronne](../data/inputs/ryzeal-field.json) |

The commands below start Swordsoul against Baronne. To try another position, replace `sword-field.json` with the file you picked and give `$deck` a new path. The first run stops after at most 5,000 recorded answers. Use `resume` to keep searching.

```powershell
$deck = '.\runs\sword'
& $ygo search .\data\inputs\sword-field.json $deck --mode exact --edges 5000 --profile
& $ygo status $deck
& $ygo resume $deck --edges 5000
& $ygo profile $deck --run 1
& $ygo choices $deck --actor 1
& $ygo steps $deck
```

- `--edges` caps new answers recorded in this invocation, including forced answers. Workers may evaluate more. `--ms` sets a time budget.
- In a second PowerShell window, use `& .\target\release\ygo-solver.exe pause .\runs\sword`. Wait for the current batch to commit before running `resume` or `focus`.
- `--profile` records timing. `choices` groups work by action type and `steps` groups it by depth. Collect engine-level counters separately with `--hotspots`.

<a id="modes"></a>

## Interpret the result

| Mode | Use |
| --- | --- |
| `exact` | Keep RNG state, slots and order. Verified identical continuations can share storage. |
| `smart` | The default. Merging may ignore the RNG cursor. Both players’ cards inform which slots and hand or Extra Deck orders matter. |
| `fast` | Apply extra action reductions to find candidates. Some routes may be missed. |
| `tree` | Expand individual paths. Set a time or answer budget when actions can repeat. |

New `smart`, `fast` and `tree` searches default to `--zones compact --early-zones --positions auto`. Main and Extra Monster Zones keep separate representatives. Link arrows, columns, restricted zones, position-sensitive effects, combat and explicit targets can require distinct choices. Tree mode still expands paths separately. `resume` preserves the saved policy.

- `--zones all --positions all` retains individual slots and positions. Other mode-specific rules still apply. `--zones auto` only tries to merge certain Spell and Trap activations from hand.
- Inspect `layout` in `node DIR NODE --explain` to see slot and position constraints. Use `--action` to select a skipped slot or position from the original menu, or `--choice` to pick a retained option.
- `verify-reductions DIR` replays automatically collapsed choices. Explicit `--positions atk` or `def` restricts the search to a preferred face-up position when available.

The simulation uses the seed for actual shuffles. Voluntary hand rearrangement is excluded. To explore all responses, use `--mode exact` with the default `--opponent all` and no extra action restrictions. An opponent who always passes defines a narrower question.

Check the active root and `complete`, `pending`, `blocked`, `cuts` and `scoped`. A replay proves that both players can make these choices and reach the board. A guarantee against every response requires further analysis.

## Supply a position

Copy [the small example](../data/examples/mo-ye.json), keep `seed` and `flags`, then edit both `players` and the initial `field`. The `main` array starts at the top of the deck. `opening` sets the hand size. Each field card specifies `seat`, `location`, `sequence`, `position` and `code`. See [World](../src/world.rs) for the schema.

For a different opening hand, `search` accepts `--hand "id|id"` and `--opp-hand "id|id"`. Your cards must already be in your deck. You may specify up to the hand size. Deck order fills the remaining slots. Opposing cards absent from the deck can replace placeholders.

For an ongoing Chain, once-per-turn limits or Graveyard history, continue from an exported snapshot. Hand-editing a board cannot reconstruct earlier choices. Check [privacy guidance](../SECURITY.md#english) before sharing files. Run `& $ygo --help` for more options. CLI help and errors are currently in Chinese.
