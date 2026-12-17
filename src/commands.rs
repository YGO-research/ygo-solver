//! Windows 搜索命令。只读列表和统计查询无需加载规则库。
mod reports;
use crate::cli::{open, save_json, show};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use ygo_solver::{
    Mode, State,
    search::{
        ChoiceStats, ConsoleGuard, Filter, GraphOptions, Limits, NodeId, OrderPolicy, Progress,
        RandomPolicy, Reader, Rules, SearchResult, Session, StepStats, ZonePolicy, profile,
        request_pause,
    },
};

pub const HELP: &str = r#"单回合持久化搜索，节点 0 是输入的当前状态
  search <样例或 JSON> <新目录> [预算]        固定双方完整信息，从当前点开始穷举
  extend <probe目录> <牌组名> <新目录> [预算] 导入三层快照并继续开放前缀
  resume <目录> [预算] [--retry]              接着搜索，可重试阻塞的任务
  pause <目录>                                请求在可保存的边界暂停
  status <目录> [--details]                   进度、速度、内存和分叉宽度
  here <目录> [--limit N]                     当前入口、实际前缀、可选动作和已提交子节点
  focus <目录> [节点] [--action N|--choice N] 直接接管节点或随选一步，保存当前入口
       --home 回到起点，--back 返回上一入口。正在搜索时先在事务边界暂停再切换
       可同时指定 --edges 或 --ms 接着搜索。之后 resume 只处理当前入口内的待办
       --rebind N 按真实入口移植最多 N 条已知后缀回答，默认 512，指定续搜预算时默认 0
  verify-reductions <目录> [--batch] [--save 文件] 重放约简动作及已核对合流的全部下一步，比较落点、消息和选材状态
  choices <目录> [--batch] [--actor 0|1] [--prompt 提示名] [--action 动作名] [--limit N] [--save 文件]
       按席位、提示、具体动作统计单选、分叉、合流和实测耗时
       --batch 合计各子目录。--limit 只限制排行。--action 筛选回答，菜单宽度始终按完整提示统计
  steps <目录> [--batch] [--actor 0|1] [--prompt 提示名] [--save 汇总.json] [--csv 逐条.csv]
       按实际步数和分叉深度统计菜单宽度、单选与每条回答耗时。CSV 逐条输出，未计时的记录留空
  profile <目录> [--run N] [--batch] [--save 文件] 读取指定轮次的计时报告，默认当前轮
       --hotspots 启用内核处理单元计时，包含 --profile。细分开销不重复累加到总量
       --no-defer-scope 批量展开时每次进入新脚本均创建恢复快照
       --no-deck-plan 关闭按双方实体预计算的规则索引，保留常规规则优化
       --no-rule-cache 关闭召唤来源和效果依赖缓存，--no-burst 关闭连续内核推进
       --dense-tables --no-effect-cache --no-direct-fork 可分别关闭共享表、效果前缀缓存和直接分支
       --no-material-cache 只关闭已完成的选材段复用
       --serial-fusion 只在调度线程探查固定配方的第一轮选材
       --serial-keys 由调度线程计算候选键和编码，不在工作线程预先处理
       --fresh-cards 直接读取 SQLite 卡库，忽略编译时的预载数据
       给搜索、续搜、导入、分支或查询命令加 --profile 可开启计时。只读查询不写报告
  graph <目录> [--limit N]                   分量、循环出口、未完成范围及终止走法
  find <目录> <组合> [--terminal]             从已到达的场面提取路线。多个卡号用 + 分隔
       如 "90673288+52340445" 或 "0:4:90673288:6+0:2:14558127"。席位:区域:卡号[:格位]
  nodes <目录> [筛选]                         按路径列出节点和产生它的动作
  scenes <目录> [--terminal] [--card 编号]    按场面分组，可加 --seat 和 --zone
       --group resources|field|exact 指定终场分组，隐含 --terminal。resources 保留双方资源，
       field 只看一方场面，默认我方，可用 --seat 改选。exact 逐条列出已保存的具体场面
       新建非严格搜索的 --terminal 默认按资源分组。每组的 node 是可回放的实际节点
  node <目录> <节点> [--offset N] [--limit N] 恢复完整局面，查看候选和进入时的中途变化
       --explain 显示牌序、敏感卡号、选格与攻守约简，以及筛选后实际保留的动作
  paths <目录> <场面编号> [--terminal]     该场面的全部来源，含回答内部的变化位置
  incoming <目录> <节点>                     查询共享同一后继的全部入边和理由
  trace <目录> <节点> [--events] [--timing]   展开完整动作前缀，可附每步可选动作数和实测用时
       --decisions 仅展示分叉，汇总被折叠的单选数
  best <目录> [--limit N]                     查看启用 --optimize 后的低消耗终局和路线
  export <目录> longest <新文件>             按真实入边重放无环严格图的最长路线
  export <目录> <节点> <新文件>               导出可用于 step、inspect 的 JSON 快照
  branch <目录> <节点> <新目录> [--action N]  从该节点另开搜索，可先执行指定动作
       --action 使用原始下标，--choice 使用来源搜索筛选后的下标
       默认继承来源图的随机、位置和顺序约定。显式给 --mode 时重新选择整组约定
预算   --edges N 本次最多提交 N 个原始回答（包括单选），--ms N 本次毫秒数
       --memory-mb N 私有内存软预算（默认 512），--disk-mb N 数据库页软预算（默认 2048）
       --storage auto|memory|sqlite 自动选择、优先内存图、直接写库。退回直接写库时报告原因
       --graph-mb N 内存图分段软上限，0 自动，至多为总内存预算的四分之一
       --cache N 关键帧数量上限（默认 4096，自适应从至多 512 个开始，0 关闭），--progress-ms N 进度间隔，0 关闭
       --cache-policy adaptive|cost|fifo 按实际命中调整关键帧数量、固定恢复代价策略或先进先出
       --checkpoint inline|worker 默认独立线程回写 WAL。--wal-batches N 每 1 到 8 批回写一次，默认 2
       --replay-ahead N 通常按领取量提前恢复至多 8 项，严格图持续缺帧时至多 16 项。显式指定最多 64 项，0 关闭
       --subtree N 严格模式单个分支最多试算 1 至 2048 条回答，0 关闭。默认 1536，短调用默认关闭
       只合并已经逐步验证过的完整后续。--edges 限制入图条数，试算量另见 run.subtree
       --prefetch-forced N 线程单选预计算上限，默认 8，0 关闭
       --commit-ms N 后续事务目标间隔，默认 160 毫秒。首个终止点提前提交
       --view-cache-mb N 场面写入缓存，默认 4 MiB，0 关闭
       --parents N 同时领取的父菜单上限，1 只并行同一菜单，最多 128。默认 0 自动分配
       严格批量展开按分支长度和待办密度调整，至多 128。普通搜索至多 32，组合或历史约束至多 12
       --threads N 规则线程总数，默认按本机可用并发数取至多 6，严格批量展开至多 16。--tt-mb N 置换表和规范键缓存，默认 32 MiB，0 仅用数据库
       --mode smart|exact|tree|fast 默认 smart，exact 保留随机、位置和顺序。fast 为可漏解的约简组合
       --rng ignore|keep 只影响共享后继，模拟与重放始终保留随机源
       --zones compact|auto|all 非严格模式默认 compact 合并可互换格位。auto 只合并部分手牌
       魔陷的发动格，all 保留全部格位。普通区与额外怪兽区不共用代表
       --order auto|keep-hand|keep-extra|keep-piles|all 默认独立判断两种牌堆
       keep-hand、keep-extra、keep-piles 分别保留手牌、额外或两者的顺序。all 同时保留点选顺序
       默认不限深度。Ctrl+C 或另一个窗口的 pause 均可请求停止。
约简   --dedup-by-code 或 --copies all|code，--unordered hand,extra,grave,banished
       --canonical-zones --sort-field --commute --dominance --elide-forced --compact-sort
       --positions all|auto|atk|def|first --materials menu|sets|combinations|ordered
       非严格模式默认 --early-zones --positions auto，不能战斗且无表示依赖时合并表侧攻守
       --zones all --positions all 保留具体格位和攻守。exact 默认全部保留
       --equivalence base|extended 快速模式默认扩展动作等价，base 沿用既有口径
       --early-zones 在推进前合并可互换落点，--late-zones 保留落地后判等
       --max-subsets N --max-width N --assign "卡号|卡号" --watch 卡号
       --novelty N [--novelty-width 1|2] --burn-limit N --burn-slack N --optimize
起手   search 可用 --hand "卡号|卡号"、--opp-hand "卡号|卡号" 设置起手，原文件保持不动
约束   --player 0|1 --opponent all|pass|respond --fire 卡号 [--fire-open] [--fire-at first|any|N]
       --fire-no-chain 卡号 --fire-spare 卡号。窗口只统计本次起点后该卡实际可选的时点
       --no-activate 卡号[@区域] --no-chain 卡号，对手用 --opp-no-activate、--opp-no-chain
       --mp1-only --no-self-negate --negate 卡号[:效果说明编号] --no-command set-spell,reposition
       --summon "次数:卡号|卡号" --material "卡号:light,dark" --summon-min 卡号[:次数]
       --resolve 卡号[@区域][:次数] --target 卡号[@区域] [--target-exact]
       --guard "次数:卡号@field|卡号@hand+oppbanished>=1" --guard-keep 卡号 --guard-off "opphand<=2"
       --max-actions N --max-summons N --max-decisions N --depth-basis original|effective
       original 按原始分叉计费，默认 effective 按筛选后分叉计费。branch 可用 --reset-rules 清空继承
筛选   --kind all|pending|blocked|cut|link|fork|decision|forced|wait|terminal|end|win
       --parent N --actor 0|1 --seat 0|1 --depth N --scene N
分页   nodes、scenes、paths、incoming 支持 --after N --limit N（默认 20），find 默认 1 条"#;

struct Options<'a> {
    values: BTreeMap<&'a str, &'a str>,
    switches: BTreeSet<&'a str>,
    rules: Vec<(&'a str, &'a str)>,
}
const RULE_KEYS: &str = "player equivalence opponent no-activate opp-no-activate no-chain opp-no-chain no-command negate fire fire-at fire-no-chain fire-spare summon summon-min resolve material guard guard-keep guard-off max-summons max-actions max-decisions depth-basis max-subsets max-width copies unordered positions materials novelty novelty-width burn-limit burn-slack assign watch target";
const RULE_FLAGS: &str = "no-self-negate fire-open mp1-only dedup-by-code canonical-zones early-zones late-zones sort-field commute dominance compact-sort elide-forced target-exact optimize";
const REPEAT: &str = "no-activate opp-no-activate no-chain opp-no-chain no-command negate fire fire-no-chain fire-spare summon summon-min resolve material guard guard-keep assign watch target";
impl<'a> Options<'a> {
    fn parse(args: &'a [String], keys: &str, flags: &str) -> SearchResult<Self> {
        let mut p = Self {
            values: BTreeMap::new(),
            switches: BTreeSet::new(),
            rules: Vec::new(),
        };
        let mut it = args.iter().map(String::as_str);
        while let Some(opt) = it.next() {
            let key = opt
                .strip_prefix("--")
                .ok_or_else(|| format!("无效选项 {opt}"))?;
            let new_search = keys.split_whitespace().any(|k| k == "mode");
            let rule_flag = new_search && RULE_FLAGS.split_whitespace().any(|k| k == key);
            let rule_arg = new_search && RULE_KEYS.split_whitespace().any(|k| k == key);
            if rule_flag || flags.split_whitespace().any(|k| k == key) {
                if rule_flag {
                    p.rules.push((key, ""));
                }
                if !p.switches.insert(key) {
                    return Err(format!("重复选项 {opt}").into());
                }
            } else if rule_arg || keys.split_whitespace().any(|k| k == key) {
                let value = it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or_else(|| format!("{opt} 缺少值"))?;
                if rule_arg {
                    p.rules.push((key, value));
                }
                if p.values.insert(key, value).is_some()
                    && !REPEAT.split_whitespace().any(|k| k == key)
                {
                    return Err(format!("重复参数 {opt}").into());
                }
            } else {
                return Err(format!("此命令不接受参数 {opt}").into());
            }
        }
        Ok(p)
    }
    fn num<T: std::str::FromStr>(&self, key: &str) -> SearchResult<Option<T>> {
        self.values
            .get(key)
            .map(|v| {
                v.parse()
                    .map_err(|_| format!("--{key} 数值无效 {v}").into())
            })
            .transpose()
    }
    fn seat(&self, key: &str) -> SearchResult<Option<u8>> {
        let n = self.num::<u8>(key)?;
        if n.is_some_and(|x| x > 1) {
            return Err("席位必须为 0 或 1".into());
        }
        Ok(n)
    }
    fn limits(&self) -> SearchResult<Limits> {
        let d = Limits::default();
        let mut cfg = Limits {
            storage: match self.values.get("storage").copied() {
                None | Some("auto") => ygo_solver::search::Storage::Auto,
                Some("memory") => ygo_solver::search::Storage::Memory,
                Some("sqlite") => ygo_solver::search::Storage::Sqlite,
                _ => return Err("--storage 取 auto、memory 或 sqlite".into()),
            },
            edges: self.num("edges")?,
            ms: self.num("ms")?,
            memory_mb: self.num("memory-mb")?.unwrap_or(d.memory_mb),
            disk_mb: self.num("disk-mb")?.unwrap_or(d.disk_mb),
            graph_mb: self.num("graph-mb")?.unwrap_or(d.graph_mb),
            cache_nodes: self.num("cache")?.unwrap_or(d.cache_nodes),
            cost_cache: match self.values.get("cache-policy").copied() {
                Some("cost" | "adaptive") => true,
                Some("fifo") => false,
                None => d.cost_cache,
                _ => return Err("--cache-policy 取 adaptive、cost 或 fifo".into()),
            },
            adaptive_cache: self
                .values
                .get("cache-policy")
                .map_or(d.adaptive_cache, |v| *v == "adaptive"),
            view_cache_mb: self.num("view-cache-mb")?.unwrap_or(d.view_cache_mb),
            commit_ms: self.num("commit-ms")?.unwrap_or(d.commit_ms),
            wal_batches: self.num("wal-batches")?.unwrap_or(d.wal_batches),
            async_checkpoint: match self.values.get("checkpoint").copied() {
                None => d.async_checkpoint,
                Some("worker") => true,
                Some("inline") => false,
                _ => return Err("--checkpoint 取 inline 或 worker".into()),
            },
            replay_ahead: self.num("replay-ahead")?.unwrap_or(d.replay_ahead),
            auto_replay: !self.values.contains_key("replay-ahead"),
            subtree: self.num("subtree")?.unwrap_or(d.subtree),
            prefetch_forced: self.num("prefetch-forced")?.unwrap_or(d.prefetch_forced),
            progress_ms: self.num("progress-ms")?.unwrap_or(d.progress_ms),
            retry: self.switches.contains("retry"),
            threads: self.num("threads")?.unwrap_or(d.threads),
            auto_threads: !self.values.contains_key("threads"),
            parents: self.num("parents")?.unwrap_or(d.parents),
            tt_mb: self.num("tt-mb")?.unwrap_or(d.tt_mb),
        };
        if cfg.memory_mb == 0 || cfg.disk_mb == 0 {
            return Err("内存和数据库预算必须大于零".into());
        }
        if !(1..=128).contains(&cfg.threads) {
            return Err("--threads 需在 1 到 128 之间".into());
        }
        if !(1..=500).contains(&cfg.commit_ms) {
            return Err("--commit-ms 取 1 到 500 毫秒".into());
        }
        if !(1..=8).contains(&cfg.wal_batches) {
            return Err("--wal-batches 取 1 至 8".into());
        }
        if cfg.replay_ahead > 64 {
            return Err("--replay-ahead 取 0 到 64".into());
        }
        if cfg.prefetch_forced > 16 {
            return Err("--prefetch-forced 取 0 至 16".into());
        }
        if cfg.subtree > 2048 {
            return Err("--subtree 取 0 至 2048".into());
        }
        if cfg.view_cache_mb > 128 {
            return Err("场面缓存上限为 128 MiB".into());
        }
        if cfg.parents > 128 {
            return Err("--parents 取 0 至 128，0 自动分配".into());
        }
        if cfg.short() && !self.values.contains_key("subtree") {
            cfg.subtree = 0;
        }
        Ok(cfg)
    }
    fn restrictions(
        &self,
        root: &State,
        inherited: Option<Rules>,
        graph: Option<GraphOptions>,
    ) -> SearchResult<Rules> {
        let mode = self.values.get("mode").copied();
        let mut r = match (mode, inherited) {
            (Some("fast"), _) => Rules::fast(),
            (Some("exact"), _) => Rules::default(),
            (None, Some(saved)) if !self.switches.contains("reset-rules") => saved,
            (None, _) if graph == Some(GraphOptions::EXACT) => Rules::default(),
            _ => Rules::smart(),
        };
        if graph.is_none() {
            r.placement = Some(self.zones(r.placement.unwrap_or_default())?);
        }
        if let Some(v) = self.values.get("player") {
            r.apply(root, "player", v)?;
        }
        for &(k, v) in &self.rules {
            if k != "player" {
                r.apply(root, k, v)?
            }
        }
        if self.switches.contains("optimize") && !self.values.contains_key("burn-slack") {
            r.burn_slack = 6;
        }
        if mode == Some("exact") && r.reduces() {
            return Err("exact 保留完整动作范围；自定义约简请使用 smart".into());
        }
        if self.switches.contains("early-zones") && self.switches.contains("late-zones") {
            return Err("--early-zones 和 --late-zones 只能使用一个".into());
        }
        if graph.map(|g| g.zones).or(r.placement) == Some(ZonePolicy::All) {
            if self.switches.contains("canonical-zones")
                || self.switches.contains("sort-field")
                || self.switches.contains("early-zones")
            {
                return Err("--zones all 与格位约简冲突".into());
            }
            r.canonical_zones = false;
            r.early_zones = false;
            r.sort_field = false;
        }
        if let Some(&order) = self.values.get("order") {
            match order {
                "all" | "keep-piles" => r.unordered = 0,
                "keep-hand" => r.unordered &= !ygo_core::constants::LOCATION_HAND,
                "keep-extra" => r.unordered &= !ygo_core::constants::LOCATION_EXTRA,
                _ => (),
            }
            if order == "all" {
                r.material_order = ygo_solver::search::Materials::Menu;
                r.compact_sort = false;
            }
        }
        r.validate()?;
        Ok(r)
    }
    fn zones(&self, default: ZonePolicy) -> SearchResult<ZonePolicy> {
        match self.values.get("zones").copied() {
            None => Ok(default),
            Some("auto") => Ok(ZonePolicy::Auto),
            Some("all") => Ok(ZonePolicy::All),
            Some("compact") => Ok(ZonePolicy::Compact),
            _ => Err("--zones 取 auto、all 或 compact".into()),
        }
    }
    fn graph(&self, inherited: Option<Option<GraphOptions>>) -> SearchResult<Option<GraphOptions>> {
        let defaults = inherited
            .flatten()
            .filter(|_| !self.values.contains_key("mode"))
            .unwrap_or_default();
        let mode = self
            .values
            .get("mode")
            .copied()
            .unwrap_or(if inherited == Some(None) {
                "tree"
            } else {
                "smart"
            });
        if !matches!(mode, "smart" | "fast")
            && (["rng", "order"].iter().any(|k| self.values.contains_key(k))
                || (mode != "tree" && self.values.contains_key("zones")))
        {
            return Err("自定义随机、位置和顺序规则请用 --mode smart".into());
        }
        match mode {
            "tree" => Ok(None),
            "exact" => Ok(Some(GraphOptions::EXACT)),
            "smart" | "fast" => Ok(Some(GraphOptions {
                rng: match self.values.get("rng").copied() {
                    None => defaults.rng,
                    Some("ignore") => RandomPolicy::Ignore,
                    Some("keep") => RandomPolicy::Keep,
                    _ => return Err("--rng 取 ignore 或 keep".into()),
                },
                zones: self.zones(defaults.zones)?,
                order: match self.values.get("order").copied() {
                    None => defaults.order,
                    Some("auto") => OrderPolicy::Auto,
                    Some("keep-hand") => OrderPolicy::KeepHand,
                    Some("keep-extra") => OrderPolicy::KeepExtra,
                    Some("keep-piles") => OrderPolicy::KeepPiles,
                    Some("all") => OrderPolicy::All,
                    _ => {
                        return Err(
                            "--order 取 auto、keep-hand、keep-extra、keep-piles 或 all".into()
                        );
                    }
                },
            })),
            _ => Err("--mode 取 smart、fast、exact 或 tree".into()),
        }
    }
}
fn id(s: &str) -> SearchResult<NodeId> {
    let n = s.parse::<NodeId>()?;
    if n < 0 {
        return Err("节点编号须非负".into());
    }
    Ok(n)
}

fn draw_progress(p: &Progress) {
    let s = &p.total;
    eprintln!(
        "已走 {} 条回答（自动 {}） · 终止路径 {} · 待办 {} · 阻塞 {} · 最大分叉 {} · 深度 {} · {:.0} 回答/秒 · 私有内存 {:.1} MiB",
        s.edges,
        s.forced,
        s.turns + s.wins,
        s.available(),
        s.stalled(),
        s.width_lower_bound,
        s.max_decision_depth,
        p.run.interval_rate,
        p.run.private as f64 / 1048576.
    );
}
fn run_at(session: Session, limits: Limits, dir: &str) -> SearchResult<Value> {
    let _guard = ConsoleGuard::listen();
    let result = profile::timed("search_loop", || session.run(limits, draw_progress));
    let summary = match &result {
        Ok(p) => Some(session.current_summary(p)?),
        Err(_) => None,
    };
    profile::timed("session_close", || drop(session));
    let p = result?;
    let _span = profile::span("result_prepare");
    let mut v = serde_json::to_value(&p)?;
    v["current"] = json!(summary);
    v["directory"] = json!(dir);
    v["repeated_views"] = json!(p.total.nodes + p.total.midpoints - p.total.scenes);
    v["repeated_end_views"] = json!(p.total.turns + p.total.wins - p.total.end_scenes);
    Ok(v)
}
fn create(
    root: State,
    dir: &str,
    limits: Limits,
    opts: &Options<'_>,
    inherited: Option<(Option<GraphOptions>, Rules)>,
) -> SearchResult<Value> {
    let graph = opts.graph(inherited.as_ref().map(|(g, _)| *g))?;
    let rules = opts.restrictions(&root, inherited.map(|(_, r)| r), graph)?;
    let session = profile::timed("session_create", || {
        Session::with_rules(dir, root, graph, rules)
    })?;
    run_at(session, limits, dir)
}

fn handles(cmd: &str) -> bool {
    matches!(
        cmd,
        "extend"
            | "search"
            | "resume"
            | "pause"
            | "status"
            | "focus"
            | "here"
            | "verify-reductions"
            | "choices"
            | "steps"
            | "profile"
            | "graph"
            | "best"
            | "find"
            | "nodes"
            | "scenes"
            | "paths"
            | "incoming"
            | "node"
            | "atom"
            | "trace"
            | "export"
            | "branch"
    )
}
pub fn run(args: &[String]) -> SearchResult<Value> {
    let mut options = ygo_solver::EngineOptions::default();
    let mut filtered = Vec::with_capacity(args.len());
    for arg in args {
        match arg.as_str() {
            "--no-rule-cache" => options.rule_cache = false,
            "--no-deck-plan" => options.deck_plan = false,
            "--no-burst" => options.burst = false,
            "--no-defer-scope" => options.defer_scope = false,
            "--dense-tables" => options.shared_tables = false,
            "--fresh-cards" => options.packed_cards = false,
            "--no-effect-cache" => {
                options.effect_cache = false;
                options.material_cache = false;
            }
            "--no-material-cache" => options.material_cache = false,
            "--no-direct-fork" => options.direct_fork = false,
            "--serial-keys" => options.parallel_keys = false,
            "--serial-fusion" => options.parallel_fusion = false,
            _ => filtered.push(arg.clone()),
        }
    }
    if filtered.is_empty() {
        return Err(HELP.into());
    }
    ygo_solver::configure_engine(options)?;
    let args = filtered.as_slice();
    let detailed = args.iter().any(|a| a == "--hotspots");
    if !detailed && !args.iter().any(|a| a == "--profile") {
        return run_inner(args);
    }
    let cleaned = args
        .iter()
        .filter(|a| !matches!(a.as_str(), "--profile" | "--hotspots"))
        .cloned()
        .collect::<Vec<_>>();
    if cleaned.is_empty()
        || args.iter().filter(|a| a.as_str() == "--profile").count() > 1
        || args.iter().filter(|a| a.as_str() == "--hotspots").count() > 1
    {
        return Err("请给一条命令添加一次 --profile".into());
    }
    let args = cleaned;
    let cmd = args[0].as_str();
    let writing = matches!(cmd, "search" | "extend" | "resume" | "branch" | "focus");
    if detailed {
        profile::begin_detailed();
    } else {
        profile::begin();
    }
    let stage = if writing {
        "command"
    } else if handles(cmd) {
        "query"
    } else {
        "environment"
    };
    let result = profile::timed(stage, || run_inner(&args));
    let mut report = profile::finish(cmd);
    report["engine_options"] = json!(ygo_solver::engine_options());
    report["allocator"] = json!(if cfg!(any(
        feature = "system-allocator",
        feature = "allocation-meter"
    )) {
        "system"
    } else {
        "mimalloc"
    });
    let mut value = result?;
    if let Some(run) = report["run"].as_u64() {
        let dir = value["directory"].as_str().ok_or("计时报告缺少搜索目录")?;
        let path = Path::new(dir).join(format!("profile-{run:06}.json"));
        report["checkpoints"] = value["run"]["checkpoints"].clone();
        report["result"] = json!({
            "status":value["run"]["status"],"reason":value["run"]["reason"],
            "limits":value["run"]["limits"],"start_edges":value["run"]["start_edges"],
            "loop_ms":value["run"]["elapsed_ms"],"edges":value["total"]["edges"],
            "peak_private_bytes":value["total"]["peak_private"],"pending":value["current"]["pending"],
            "blocked":value["current"]["blocked"],"root":value["current"]["root"],
            "global_pending":value["total"]["pending"],"global_blocked":value["total"]["blocked"]
        });
        report["scheduling"] = json!({"pipeline":value["run"]["pipeline"],"parent_claims":value["run"]["parent_claims"],
            "parents_returned":value["run"]["parents_returned"],"max_active_parents":value["run"]["max_active_parents"],
            "cross_parent_steps":value["run"]["cross_parent_steps"],"published_by_worker":value["run"]["published_by_worker"],
            "computed_by_worker":value["run"]["computed_by_worker"],"prefetched_forced":value["run"]["prefetched_forced"]});
        if let Some(workers) = report["workers"].as_array_mut() {
            for (index, w) in workers.iter_mut().enumerate() {
                let published = value["run"]["published_by_worker"][index + 1]
                    .as_u64()
                    .unwrap_or(0);
                w["published"] = json!(published);
                w["unused"] = json!(w["tasks"].as_u64().unwrap_or(0).saturating_sub(published));
            }
        }
        match save_json(&path, &report) {
            Ok(()) => value["profile_file"] = json!(path),
            Err(why) => {
                eprintln!("搜索已提交，计时报告仅在本次输出中可用。{why}");
                value["profile_save_error"] = json!(why);
            }
        }
    }
    value["profile"] = report;
    Ok(value)
}
fn run_inner(args: &[String]) -> SearchResult<Value> {
    let cmd = args[0].as_str();
    if !handles(cmd) {
        return Ok(crate::cli::environment(args)?);
    }
    let need = match cmd {
        "focus" if args.get(2).is_some_and(|s| !s.starts_with("--")) => 3,
        "search" | "node" | "atom" | "trace" | "paths" | "incoming" | "find" => 3,
        "branch" | "export" | "extend" => 4,
        _ => 2,
    };
    if args.len() < need || args[1..need].iter().any(|x| x.starts_with("--")) {
        return Err(HELP.into());
    }
    let rest = &args[need..];
    let (keys, flags) = match cmd {
        "search" => (
            "edges ms memory-mb disk-mb graph-mb cache progress-ms mode rng zones order threads parents tt-mb storage cache-policy view-cache-mb commit-ms checkpoint wal-batches replay-ahead prefetch-forced subtree hand opp-hand",
            "",
        ),
        "extend" => (
            "edges ms memory-mb disk-mb graph-mb cache progress-ms mode rng zones order threads parents tt-mb storage cache-policy view-cache-mb commit-ms checkpoint wal-batches replay-ahead prefetch-forced subtree",
            "",
        ),
        "branch" => (
            "edges ms memory-mb disk-mb graph-mb cache progress-ms action choice mode rng zones order threads parents tt-mb storage cache-policy view-cache-mb commit-ms checkpoint wal-batches replay-ahead prefetch-forced subtree",
            "reset-rules",
        ),
        "resume" => (
            "edges ms memory-mb disk-mb graph-mb cache progress-ms threads parents tt-mb storage cache-policy view-cache-mb commit-ms checkpoint wal-batches replay-ahead prefetch-forced subtree",
            "retry",
        ),
        "status" => ("", "details"),
        "here" => ("limit", ""),
        "focus" => (
            "action choice limit rebind edges ms memory-mb disk-mb graph-mb cache progress-ms threads parents tt-mb storage cache-policy view-cache-mb commit-ms checkpoint wal-batches replay-ahead prefetch-forced subtree",
            "home back retry",
        ),
        "verify-reductions" => ("save", "batch"),
        "profile" => ("run save", "batch"),
        "choices" => ("actor prompt action limit save", "batch"),
        "steps" => ("actor prompt save csv", "batch"),
        "graph" | "best" => ("limit", ""),
        "scenes" => ("after limit card seat zone group", "terminal"),
        "nodes" => ("after limit parent actor seat depth kind scene", ""),
        "node" => ("offset limit", "explain"),
        "atom" => ("action samples", ""),
        "paths" | "find" => ("after limit", "terminal"),
        "incoming" => ("after limit", ""),
        "trace" => ("", "events decisions timing"),
        _ => ("", ""),
    };
    let opts = Options::parse(rest, keys, flags)?;
    let arg = &args[1];
    match cmd {
        "search" => {
            let limits = opts.limits()?;
            let env = crate::cli::environment_once()?;
            let start = profile::timed("input_root", || {
                Rules::hands(
                    &env,
                    open(&env, arg, Mode::Single)?,
                    opts.seat("player")?.unwrap_or(0),
                    opts.values.get("hand").copied(),
                    opts.values.get("opp-hand").copied(),
                )
            })?;
            create(start, &args[2], limits, &opts, None)
        }
        "extend" => {
            let limits = opts.limits()?;
            let env = crate::cli::environment_once()?;
            let session = profile::timed("session_import", || {
                let graph = opts.graph(None)?;
                Session::extend_filtered(&env, arg, &args[2], &args[3], graph, |root| {
                    opts.restrictions(root, None, graph)
                })
            })?;
            run_at(session, limits, &args[3])
        }
        "resume" => {
            let limits = opts.limits()?;
            let env = crate::cli::environment_once()?;
            let session = profile::timed("session_resume", || Session::resume(&env, arg))?;
            run_at(session, limits, arg)
        }
        "pause" => request_pause(arg),
        "status" => Reader::open(arg)?.status(opts.switches.contains("details")),
        "here" => Reader::open(arg)?.current(
            &crate::cli::environment_once()?,
            opts.num("limit")?.unwrap_or(32),
        ),
        "focus" => {
            use ygo_solver::search::MoveTo;
            let base = if need == 3 { Some(id(&args[2])?) } else { None };
            let action = opts.num::<usize>("action")?;
            let choice = opts.num::<usize>("choice")?;
            let home = opts.switches.contains("home");
            let back = opts.switches.contains("back");
            let limits = opts.limits()?;
            let limit = opts.num::<usize>("limit")?.unwrap_or(32);
            if !(1..=1000).contains(&limit) {
                return Err("每页范围为 1 至 1000 项".into());
            }
            if home && back
                || action.is_some() && choice.is_some()
                || (home || back) && (base.is_some() || action.is_some() || choice.is_some())
            {
                return Err("返回入口、原始下标和筛选下标不能混用".into());
            }
            let env = crate::cli::environment_once()?;
            if base.is_none() && action.is_none() && choice.is_none() && !home && !back {
                return Reader::open(arg)?.current(&env, limit);
            }
            let target = if home {
                MoveTo::Home
            } else if back {
                MoveTo::Back
            } else {
                MoveTo::Node {
                    base,
                    action,
                    choice,
                }
            };
            let session = Session::take_over(&env, arg)?;
            let rebind =
                opts.num("rebind")?
                    .unwrap_or(if limits.edges.is_some() || limits.ms.is_some() {
                        0
                    } else {
                        512
                    });
            let change = profile::timed("focus_switch", || session.focus(target, rebind))?;
            let mut value = if limits.edges.is_some() || limits.ms.is_some() {
                run_at(session, limits, arg)?
            } else {
                let result = Reader::open(arg)?.current(&env, limit)?;
                drop(session);
                result
            };
            value["switch"] = change;
            Ok(value)
        }
        "profile" => {
            let report = reports::profile(arg, opts.num("run")?, opts.switches.contains("batch"))?;
            if let Some(path) = opts.values.get("save") {
                save_json(Path::new(path), &report)?;
                Ok(
                    json!({"saved":path,"new_answers":report["new_answers"],"wall_ms":report["wall_ms"],
                   "missing":report["missing"],"main":report["main"]}),
                )
            } else {
                Ok(report)
            }
        }
        "verify-reductions" => {
            let env = crate::cli::environment_once()?;
            let mut review = ygo_solver::search::Review::default();
            for path in reports::sessions(arg, opts.switches.contains("batch"))? {
                review.read(
                    &env,
                    &Reader::open(&path)?,
                    &path.file_name().unwrap_or_default().to_string_lossy(),
                )?;
            }
            let report = review.report();
            if let Some(path) = opts.values.get("save") {
                save_json(Path::new(path), &report)?;
            }
            Ok(report)
        }
        "steps" => {
            let dirs = reports::sessions(arg, opts.switches.contains("batch"))?;
            let csv = opts.values.get("csv").map(Path::new);
            let mut stats =
                StepStats::new(opts.seat("actor")?, opts.values.get("prompt").copied(), csv)?;
            for dir in dirs {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                stats.read(&Reader::open(&dir)?, &name)?;
            }
            let report = stats.finish()?;
            if let Some(path) = opts.values.get("save") {
                save_json(Path::new(path), &report)?;
                Ok(
                    json!({"saved":path,"csv":csv,"total":report["total"],"steps":report["steps"].as_array().map(Vec::len)}),
                )
            } else {
                Ok(report)
            }
        }
        "choices" => {
            let mut stats = ChoiceStats::new(
                opts.seat("actor")?,
                opts.values.get("prompt").copied(),
                opts.values.get("action").copied(),
            );
            for dir in reports::sessions(arg, opts.switches.contains("batch"))? {
                Reader::open(dir)?.count_choices(&mut stats)?;
            }
            let report = stats.report(opts.num("limit")?.unwrap_or(10))?;
            if let Some(path) = opts.values.get("save") {
                save_json(Path::new(path), &report)?;
                Ok(
                    json!({"saved":path,"answers":report["answers"],"menus":report["menus"],"top":report["top"]}),
                )
            } else {
                Ok(report)
            }
        }
        "graph" => Reader::open(arg)?.graph(opts.num("limit")?.unwrap_or(8)),
        "best" => Reader::open(arg)?.best(opts.num("limit")?.unwrap_or(1)),
        "find" => Reader::open(arg)?.find(
            &args[2].parse()?,
            opts.switches.contains("terminal"),
            opts.num("after")?.unwrap_or(-1),
            opts.num("limit")?.unwrap_or(1),
        ),
        "nodes" => Reader::open(arg)?.list(&Filter {
            kind: opts
                .values
                .get("kind")
                .copied()
                .unwrap_or("all")
                .to_string(),
            parent: opts.num("parent")?,
            actor: opts.seat("actor")?,
            seat: opts.seat("seat")?,
            depth: opts.num("depth")?,
            scene: opts.num("scene")?,
            after: opts.num("after")?.unwrap_or(-1),
            limit: opts.num("limit")?.unwrap_or(20),
        }),
        "scenes" if opts.values.contains_key("group") => Reader::open(arg)?.endings(
            opts.num("after")?.unwrap_or(-1),
            opts.num("limit")?.unwrap_or(20),
            opts.num("card")?,
            opts.seat("seat")?.map(u32::from),
            opts.num("zone")?,
            opts.values.get("group").copied(),
        ),
        "scenes" => Reader::open(arg)?.scenes(
            opts.num("after")?.unwrap_or(-1),
            opts.num("limit")?.unwrap_or(20),
            opts.switches.contains("terminal"),
            opts.num("card")?,
            opts.seat("seat")?.map(u32::from),
            opts.num("zone")?,
        ),
        "incoming" => Reader::open(arg)?.incoming(
            id(&args[2])?,
            opts.num("after")?.unwrap_or(-1),
            opts.num("limit")?.unwrap_or(20),
        ),
        "paths" => Reader::open(arg)?.paths(
            id(&args[2])?,
            opts.num("after")?.unwrap_or(-1),
            opts.num("limit")?.unwrap_or(20),
            opts.switches.contains("terminal"),
        ),
        "trace" => Reader::open(arg)?.trace_with_timing(
            id(&args[2])?,
            opts.switches.contains("events"),
            opts.switches.contains("decisions"),
            opts.switches.contains("timing"),
        ),
        _ => {
            let env = crate::cli::environment_once()?;
            let reader = Reader::open(arg)?;
            if cmd == "export" && args[2] == "longest" {
                let s = profile::timed("restore_walk", || reader.longest_state(&env))?;
                profile::timed("export_snapshot", || {
                    save_json(Path::new(&args[3]), &s.checkpoint())
                })?;
                return Ok(
                    json!({"walk":"longest","saved":args[3],"depth":s.depth(),"stop":s.stop()}),
                );
            }
            let n = id(&args[2])?;
            let mut s = profile::timed("restore_node", || reader.state(&env, n))?;
            match cmd {
                "atom" => {
                    let mut v = crate::bench::atom(
                        &s,
                        opts.num("action")?.unwrap_or(0),
                        opts.num("samples")?.unwrap_or(32),
                    )?;
                    v["node"] = json!(n);
                    Ok(v)
                }
                "node" => {
                    let limit = opts.num("limit")?.unwrap_or(32);
                    if !(1..=1000).contains(&limit) {
                        return Err("每页范围为 1 至 1000 项".into());
                    }
                    let offset = opts.num("offset")?.unwrap_or(0);
                    let mut v = show(&s, offset, limit)?;
                    v["node"] = json!(n);
                    v["link"] = reader.link(n)?;
                    v["midpoints"] = reader.midpoints(n)?;
                    if opts.switches.contains("explain") {
                        v["explanation"] =
                            profile::timed("explain_node", || reader.explain_node(n, &s, limit))?;
                    }
                    Ok(v)
                }
                "export" => {
                    profile::timed("export_snapshot", || {
                        save_json(Path::new(&args[3]), &s.checkpoint())
                    })?;
                    Ok(json!({"node":n,"saved":args[3],"depth":s.depth(),"stop":s.stop()}))
                }
                "branch" => {
                    let limits = opts.limits()?;
                    if let Some(i) = opts.num::<usize>("choice")? {
                        if opts.values.contains_key("action") {
                            return Err("--choice 和 --action 只能选一个".into());
                        }
                        profile::timed("branch_choice", || reader.choose(n, &mut s, i))?;
                    } else if let Some(i) = opts.num::<usize>("action")? {
                        profile::timed("branch_choice", || {
                            let a = s.action(i)?;
                            s.step_one(&a)
                        })?;
                    }
                    let total = reader.progress()?.total;
                    let inherited = Some((total.graph.map(|g| g.options), total.rules));
                    drop(reader);
                    create(s, &args[3], limits, &opts, inherited)
                }
                _ => Err(HELP.into()),
            }
        }
    }
}
