# 五副固定起手的研究入口。每个搜索目录独立，可随时用 run.ps1 续搜。
param(
    [Parameter(Mandatory=$true)][string] $Output,
    [string] $Inputs,
    [string] $Probe,
    [ValidateSet('smart','exact','tree','fast')][string] $Mode='smart',
    [ValidateSet('auto','all','compact')][string] $Zones='auto',
    [ValidateSet('auto','keep-hand','keep-extra','keep-piles','all')][string] $Order='auto',
    [ValidateSet('ignore','keep')][string] $Rng='ignore',
    [ValidateSet('base','extended')][string] $Equivalence,
    [long] $Edges=50000,
    [int] $MemoryMiB=512,
    [int] $DiskMiB=512,
    [int] $Cache=4096,
    [ValidateRange(1,128)][int] $Threads=[Math]::Min(6,[Environment]::ProcessorCount),
    [ValidateSet('auto','memory','sqlite')][string] $Storage='auto',
    [ValidateRange(0,2147483647)][int] $GraphMiB=0,
    [ValidateRange(0,64)][int] $ReplayAhead=8,
    [ValidateRange(0,128)][int] $Parents=0,
    [ValidateSet('adaptive','cost','fifo')][string] $CachePolicy='adaptive',
    [ValidateRange(0,128)][int] $ViewCacheMiB=4,
    [ValidateRange(1,500)][int] $CommitMs=160,
    [ValidateSet('inline','worker')][string] $Checkpoint='worker',
    [ValidateRange(1,8)][int] $WalBatches=2,
    [ValidateRange(0,16)][int] $PrefetchForced=8,
    [ValidateRange(0,1024)][int] $TableMiB=32,
    [Alias('Profile')][switch] $MeasureTime,
    [string[]] $SearchOptions
)
$repo=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$engineData=if ($env:YGO_ROOT) { $env:YGO_ROOT } else { Join-Path (Split-Path -Parent $repo) 'ygopro-core-rust\data' }
if ($Edges -lt 1 -or $Cache -lt 0 -or $MemoryMiB -lt 1 -or $DiskMiB -lt 1){throw '搜索预算无效'}
if (!$Inputs){$Inputs=Join-Path $repo 'data\inputs'}
$policy=@('--mode',$Mode)
if ($Mode -in @('smart','fast')) {
    if ($PSBoundParameters.ContainsKey('Zones')) { $policy+=@('--zones',$Zones) }
    if ($PSBoundParameters.ContainsKey('Order')) { $policy+=@('--order',$Order) }
    if ($PSBoundParameters.ContainsKey('Rng')) { $policy+=@('--rng',$Rng) }
}
if ($Equivalence) { $policy+=@('--equivalence',$Equivalence) }
if ($SearchOptions) { $policy+=$SearchOptions }
if ($Probe -and !(Test-Path -LiteralPath (Join-Path $Probe 'manifest.json') -PathType Leaf)) {throw "找不到导入清单 $Probe"}
$Inputs=(Resolve-Path -LiteralPath $Inputs).ProviderPath
$Output=$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
$decks=@('branded','sky','ryzeal','sword','salam')
$groups=@('open','ash','field')
foreach($deck in $decks){
    foreach($group in $groups){
        if(!(Test-Path -LiteralPath (Join-Path $Inputs "$deck-$group.json") -PathType Leaf)){throw "缺少起局 $deck-$group"}
    }
}
if(Test-Path -LiteralPath $Output){throw '请选择未使用的新目录，已有搜索请用 resume 继续'}
& (Join-Path $repo 'run.ps1') build
if($LASTEXITCODE -ne 0){throw '构建失败'}
$bin=Join-Path $repo 'target\release\ygo-solver.exe'
$null=New-Item -ItemType Directory -Path $Output
$beforeRoot=$env:YGO_ROOT
try{
    $env:YGO_ROOT=$engineData
    foreach($deck in $decks){
        foreach($group in $groups){
            $name="$deck-$group"
            $path=Join-Path $Output $name
            $w=Join-Path $Inputs "$name.json"
            $limits=@('--memory-mb',$MemoryMiB,'--disk-mb',$DiskMiB,'--cache',$Cache,'--progress-ms',0,'--threads',$Threads,'--tt-mb',$TableMiB)
            $limits+=@('--parents',$Parents,'--cache-policy',$CachePolicy,'--view-cache-mb',$ViewCacheMiB,'--commit-ms',$CommitMs)
            $limits+=@('--checkpoint',$Checkpoint,'--wal-batches',$WalBatches,'--prefetch-forced',$PrefetchForced)
            $limits+=@('--storage',$Storage,'--graph-mb',$GraphMiB)
            if($PSBoundParameters.ContainsKey('ReplayAhead')){$limits+=@('--replay-ahead',$ReplayAhead)}
            if($MeasureTime){$limits+='--profile'}
            $processTimer=[System.Diagnostics.Stopwatch]::new()
            $importMs=0
            if($group -eq 'ash' -and $Probe){
                $processTimer.Start()
                $initial=& $bin extend $Probe $deck $path --edges 0 @policy @limits
                $processTimer.Stop()
                if($LASTEXITCODE -ne 0){throw "导入中断 $name"}
                $summary=$initial | ConvertFrom-Json
                $origin=Get-Content -LiteralPath $w -Raw -Encoding UTF8 | ConvertFrom-Json
                $manifest=Get-Content -LiteralPath (Join-Path $Probe 'manifest.json') -Raw -Encoding UTF8 | ConvertFrom-Json
                $first=($manifest | Where-Object { $_.case -like "$deck-*" } | Select-Object -First 1).case
                if($first -notmatch '^[a-zA-Z0-9_-]+$'){throw '导入文件名无效'}
                $saved=(Get-Content -LiteralPath (Join-Path $Probe "$first.json") -Raw -Encoding UTF8|ConvertFrom-Json).world
                if(($origin|ConvertTo-Json -Depth 12 -Compress) -ne ($saved|ConvertTo-Json -Depth 12 -Compress)){
                    throw "导入起局与指定输入不同 $name"
                }
                $left=$Edges-$summary.total.edges
                if($left -gt 0){
                    $importMs=$processTimer.Elapsed.TotalMilliseconds
                    $processTimer.Start()
                    $result=& $bin resume $path --edges $left @limits
                    $processTimer.Stop()
                }else{$result=$initial}
            }else{
                $processTimer.Start()
                $result=& $bin search $w $path --edges $Edges @policy @limits
                $processTimer.Stop()
            }
            if($LASTEXITCODE -ne 0){throw "搜索中断 $name，最后已提交的批次可继续"}
            $p=$result|ConvertFrom-Json
            $s=$p.total
            $pipe=$p.run.pipeline
            $row=[ordered]@{
                name=$name;status=$p.run.status;reason=$p.run.reason;edges=$s.edges;imported=$p.imported_edges
                forced=$s.forced;decisions=$s.decision_edges;opponent=$s.decision_by_seat[1]
                turns=$s.turns;wins=$s.wins;end_scenes=$s.end_scenes;scenes=$s.scenes;pending=$s.pending
                blocked=$s.blocked;max_width_seen=$s.width_lower_bound;decision_depth=$s.max_decision_depth
                peak_private_mib=[math]::Round($s.peak_private/1MB,2);rate=[math]::Round($p.run.rate)
                elapsed_ms=$s.elapsed_ms;replayed_edges=$s.replayed_edges
                process_ms=[math]::Round($processTimer.Elapsed.TotalMilliseconds,3)
                mode=$Mode;links=$s.graph.links;structural=$s.graph.exact;menu=$s.graph.menu
                random=$s.graph.random;zone=$s.graph.zone;pile=$s.graph.pile;rematch=$s.graph.rematch
                mask=$s.graph.mask;candidate_replays=$s.graph.proof_steps
                rng=$s.graph.options.rng;zones=$s.graph.options.zones;order=$s.graph.options.order
                empty_pass=$s.empty_chain_passes;filtered_shuffles=$s.excluded_hand_shuffles
                frame_refs=$s.frame_refs;frame_bytes_saved=$s.frame_bytes_saved
                threads=$Threads;parallel_steps=$s.parallel_steps;speculative=$s.speculative_steps
                parents=$Parents;peak_parents=$p.run.max_active_parents;cross_parent_steps=$p.run.cross_parent_steps
                parent_claims=$p.run.parent_claims;parents_returned=$p.run.parents_returned
                cache_policy=$CachePolicy;cache_nodes=$Cache;view_cache_mib=$ViewCacheMiB;commit_ms=$CommitMs
                checkpoint=$Checkpoint;checkpoint_ms=$p.run.checkpoints.work_ms;checkpoint_calls=$p.run.checkpoints.calls
                wal_batches=$WalBatches;max_wal_pages=$p.run.checkpoints.peak_log_pages;barriers=$p.run.checkpoints.barriers
                max_lag_pages=$p.run.checkpoints.peak_remaining_pages;prefetch_forced=$PrefetchForced
                storage=$Storage;graph_mib=$GraphMiB;replay_ahead=$ReplayAhead
                auto_replay=$p.run.limits.auto_replay;peak_replay_window=$pipe.recovery_window
                memory_graph=$pipe.active;storage_reason=$pipe.reason;memory_nodes=$pipe.nodes
                graph_peak_mib=[math]::Round($pipe.memory_high_water/1MB,3);memory_reads=$pipe.in_memory_reads
                field_rejections=$pipe.field_rejections;callback_rejections=$pipe.callback_rejections
                selection_rejections=$pipe.selection_rejections;shared_prefix_saved=$s.graph.shared_prefix_saved
                tt_mib=$TableMiB;tt_peak_mib=[math]::Round($pipe.tt_peak/1MB,3)
                segments=$pipe.segments;tt_rotations=$pipe.tt_rotations;write_batches=$pipe.batches
                write_ms=$pipe.write_ms;commit_work_ms=$pipe.commit_ms;writer_wait_ms=$pipe.writer_wait_ms
                recovery_requests=$pipe.recovery_requests;recovered_jobs=$pipe.recovered_jobs
                recovery_batches=$pipe.recovery_batches;shared_recovery_steps=$pipe.shared_recovery_steps
                recovery_disk_reads=$pipe.recovery_disk_reads;shared_disk_reads=$pipe.shared_disk_reads
                recovered_answers=$pipe.recovered_answers;recovery_wait_ms=$pipe.recovery_wait_ms
                database_bytes=$pipe.bytes
                used_forced=$p.run.prefetched_forced;computed_by_worker=$p.run.computed_by_worker
                published_by_worker=$p.run.published_by_worker
                prefix_hits=$s.prefix_hits;anchor_refreshes=$s.anchor_refreshes;anchor_evictions=$s.anchor_evictions
                keyframe_loads=$s.keyframes.loads;keyframe_hits=$s.keyframes.direct_hits
                keyframe_hit_pct=if($s.keyframes.loads){[math]::Round(100.0*$s.keyframes.direct_hits/$s.keyframes.loads,2)}else{$null}
                peak_keyframes=$s.keyframes.peak_live;live_limit=$s.keyframes.live_limit;resizes=$s.keyframes.resizes
                peak_limit=$s.keyframes.peak_limit;cache_expansions=$s.keyframes.expansions
                cache_contractions=$s.keyframes.contractions;pressure_drops=$s.keyframes.pressure_drops
                pressure_limit=$s.keyframes.pressure_limit;pressure_relaxations=$s.keyframes.pressure_relaxations
                growth_deferred=$s.keyframes.growth_deferred;cache_misses=$s.keyframes.load_misses
                budget_limited=$s.keyframes.budget_limited;released_on_workers=$s.keyframes.released_on_workers
                early_sources=$s.keyframes.early_sources;early_hits=$s.keyframes.early_hits
                keyframe_skipped_closed=$s.keyframes.skipped_closed;keyframe_skipped_probes=$s.keyframes.skipped_probes
                inline_runs=$s.keyframes.inline_runs;inline_steps=$s.keyframes.inline_steps;local_jobs=$s.local_jobs
                shared_rechecks=$s.graph.shared_rechecks;shared_recovered=$s.graph.shared_recovered;shared_steps=$s.graph.shared_steps
                cold_replay_ms=[math]::Round($s.cold_replay_ns/1000000,3)
                scene_cache_hits=$s.scene_cache_hits;scene_updates_saved=$s.scene_updates_saved
                fusion_combinations=$s.reductions.fusion_combinations;fusion_reorders=$s.reductions.fusion_reorders
                fusion_probes=$s.reductions.fusion_prefix_probes;fusion_reuses=$s.reductions.fusion_prefix_reuses
                independent_steps=$s.reductions.independent_steps
                extended_equivalence=$s.rules.extended_equivalence
                material_returns=$s.reductions.material_returns;covered_prefixes=$s.reductions.covered_prefixes
                ordinary_row=[long]$s.reductions.filters.ordinary_row;material_copy=[long]$s.reductions.filters.material_copy
                menu_rechecks=$s.graph.menu_rechecks;menu_recovered=$s.graph.menu_recovered
                lookup_skips=$s.graph.lookup_skips;state_hits=$s.graph.normalized;material_hits=$s.graph.material_sets
                cached_proofs=$s.graph.cached_proofs;budget_reopens=$s.graph.budget_reopens
                cut_nodes=$s.reductions.cut_nodes;elided=$s.reductions.elided;inline_skips=$s.graph.inline_skips
                filters=$s.reductions.filters;truncated=$s.reductions.truncated;cuts=$s.reductions.cuts
            }
            if($MeasureTime){
                $row.import_process_ms=[math]::Round($importMs,3)
                $row.profile_file=$p.profile_file
                $row.wall_ms=$p.profile.wall_ms
                $row.first_answer_ms=$p.profile.first_answer_ms
                $row.first_commit_ms=$p.profile.first_commit_ms
                $row.first_terminal_ms=$p.profile.first_terminal_ms
                $row.first_visible_terminal_ms=$p.profile.first_visible_terminal_ms
                $row.main_stage=$p.profile.main[0].stage
                $row.main_stage_ms=$p.profile.main[0].ms
            }
            $row|ConvertTo-Json -Compress | Add-Content -LiteralPath (Join-Path $Output 'summary.jsonl') -Encoding utf8
            Write-Output ("{0} {1} 原始回答 {2} 终止 {3} 开放 {4} 受阻 {5} 速度 {6}/秒" -f $name,$p.run.reason,$s.edges,($s.turns+$s.wins),$s.pending,$s.blocked,$row.rate)
            if($p.run.reason -in @('pause_requested','interrupt','disk_budget','memory_budget','wal_backlog')){return}
        }
    }
    if($MeasureTime){
        $analysis=& $bin choices $Output --batch --save (Join-Path $Output 'choices.json')
        if($LASTEXITCODE -ne 0){throw '选择统计未完成，搜索记录已保存'}
        $counts=($analysis|ConvertFrom-Json).answers
        Write-Output ("选择统计已保存到 choices.json，分叉回答 {0}，同一提示内合并 {1}" -f $counts.decisions,$counts.sibling_links)
        $steps=& $bin steps $Output --batch --save (Join-Path $Output 'steps.json')
        if($LASTEXITCODE -ne 0){throw '逐步统计未完成，搜索记录已保存'}
        $layers=$steps|ConvertFrom-Json
        Write-Output ("逐步统计已保存到 steps.json，原始深度 {0} 层，已计时 {1} 条回答" -f $layers.steps,$layers.total.measured)
        $timing=& $bin profile $Output --batch --save (Join-Path $Output 'timing.json')
        if($LASTEXITCODE -ne 0){throw '计时汇总未完成，搜索记录已保存'}
        $totals=$timing | ConvertFrom-Json
        Write-Output ("计时已保存到 timing.json，累计 {0:N2} 秒，缺失 {1} 轮" -f ($totals.wall_ms/1000),$totals.missing.Count)
    }
}finally{$env:YGO_ROOT=$beforeRoot}
