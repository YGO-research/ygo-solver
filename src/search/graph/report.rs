//! 用非递归 Tarjan 分量分析实际后继图。边号就是到达节点的编号。
//! 所有入边都保留，包括目标相同的平行边。回放父链不参与回边跳转。
use super::{Connection, Result};
use crate::search::memory::Topology;
pub(in crate::search) struct Entry {
    pub actual: i64,
    pub parent: Option<i64>,
    pub slot: i64,
    pub width: Option<u32>,
    pub link: bool,
    pub terminal: bool,
    pub open: bool,
    pub wait: bool,
    pub target: Option<i64>,
}
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub root: i64,
    pub shortcuts: u64,
    pub vertices: u64,
    pub components: u64,
    pub cycles: u64,
    pub cyclic_vertices: u64,
    pub cycle_exits: u64,
    pub closed_cycles: u64,
    pub cycles_without_known_exit: u64,
    pub complete: bool,
    pub terminal_walks: String,
    /// 沿所有入口展开，公共前缀只数一次，共享后续按每个入口计数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expanded_answers: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_expanded_depth: Option<u32>,
    #[serde(skip)]
    pub longest: Vec<i64>,
    pub samples: Vec<Value>,
}

const NONE: u32 = u32::MAX;
#[derive(Clone, Copy)]
struct Vertex {
    head: u32,
    to: u32,
    sibling: u32,
    terminal: bool,
    open: bool,
    seen: u32,
    low: u32,
    component: u32,
}

#[derive(Clone, Copy, Default)]
struct Routes {
    paths: u128,
    answers: u128,
    answer_overflow: bool,
    overflow: bool,
    infinite: bool,
    open: bool,
}
impl Routes {
    // 分量出栈后不再需要 lowlink。把常用的小计数和标志存在原槽里，
    // 仅为不能内联的路径数另存完整 u128，不为每个节点预留一份 Routes。
    const WIDE: u32 = 1 << 31;
    const PATH_BITS: u32 = 14;
    const OPEN: u32 = 1 << 30;
    const INFINITE: u32 = 1 << 29;
    fn pack(self, wide: &mut Vec<Self>) -> Result<u32> {
        if !self.overflow
            && !self.answer_overflow
            && self.paths < (1u128 << Self::PATH_BITS)
            && self.answers < u128::from(Self::INFINITE >> Self::PATH_BITS)
        {
            let flags = if self.open { Self::OPEN } else { 0 }
                | if self.infinite { Self::INFINITE } else { 0 };
            return Ok(flags | self.paths as u32 | ((self.answers as u32) << Self::PATH_BITS));
        }
        let index = u32::try_from(wide.len())?;
        if index >= Self::WIDE {
            return Err("大路径计数索引超限".into());
        }
        wide.push(self);
        Ok(Self::WIDE | index)
    }
    fn unpack(code: u32, wide: &[Self]) -> Self {
        if code & Self::WIDE != 0 {
            return wide[(code & !Self::WIDE) as usize];
        }
        Self {
            open: code & Self::OPEN != 0,
            infinite: code & Self::INFINITE != 0,
            paths: u128::from(code & ((1 << Self::PATH_BITS) - 1)),
            answers: u128::from((code & (Self::INFINITE - 1)) >> Self::PATH_BITS),
            answer_overflow: false,
            overflow: false,
        }
    }
    fn add(&mut self, r: Self) {
        self.infinite |= r.infinite;
        self.answer_overflow |= r.answer_overflow;
        if let Some(sum) = self
            .answers
            .checked_add(r.answers)
            .and_then(|n| n.checked_add(1))
        {
            self.answers = sum;
        } else {
            self.answer_overflow = true;
        }
        self.open |= r.open;
        let (sum, overflow) = self.paths.overflowing_add(r.paths);
        self.overflow |= overflow || r.overflow;
        self.paths = if self.overflow { u128::MAX } else { sum };
    }
    fn show(self) -> String {
        if self.infinite {
            "infinite".into()
        } else if self.overflow {
            format!(">{}", u128::MAX)
        } else {
            self.paths.to_string()
        }
    }
}

pub(in crate::search) fn analyze(
    db: &Connection,
    n: u64,
    links: u64,
    samples: usize,
) -> Result<Summary> {
    analyze_graph(db, n, links, samples, 0, false, None)
}
pub(in crate::search) fn finish_graph(
    db: &Connection,
    n: u64,
    links: u64,
    samples: usize,
    topology: Option<Topology>,
) -> Result<Summary> {
    analyze_graph(db, n, links, samples, 0, true, topology)
}

pub(in crate::search) fn analyze_from(
    db: &Connection,
    root: i64,
    samples: usize,
) -> Result<Summary> {
    let (n,links)=db.query_row("SELECT count(*),coalesce(sum(n.kind='link'),0) FROM active_nodes a JOIN nodes n ON a.node=n.id",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
    analyze_graph(db, n, links, samples, root, false, None)
}
fn analyze_graph(
    db: &Connection,
    n: u64,
    links: u64,
    samples: usize,
    root: i64,
    verify: bool,
    topology: Option<Topology>,
) -> Result<Summary> {
    if n == 0 || n >= u64::from(NONE) {
        return Err("分量分析需要 1 至 4294967294 个记录".into());
    }
    let mut nodes: Vec<Vertex> = Vec::new();
    nodes.try_reserve_exact(n as usize)?;
    let mut ids = Vec::<i64>::new();
    let mut push = |entry: Entry| -> Result<()> {
        let actual = entry.actual;
        let id = if root == 0 {
            u32::try_from(actual)?
        } else {
            nodes.len() as u32
        };
        let translate = |v: i64| -> Result<u32> {
            if root == 0 {
                Ok(u32::try_from(v)?)
            } else {
                Ok(ids
                    .binary_search(&v)
                    .map_err(|_| format!("局部图存在未还原的外部入口 {v}"))?
                    as u32)
            }
        };
        let parent = if actual == root {
            None
        } else {
            entry.parent.map(translate).transpose()?
        };
        let link = entry.link;
        let target = entry.target.map(translate).transpose()?;
        if root != 0 {
            ids.push(actual);
        }
        if id as usize != nodes.len()
            || link != target.is_some()
            || target.is_some_and(|t| t >= id || nodes[t as usize].to != t)
        {
            return Err(format!("分量分析遇到非法记录 {id}").into());
        }
        let mut v = Vertex {
            head: NONE,
            to: target.unwrap_or(id),
            sibling: NONE,
            terminal: entry.terminal,
            open: entry.open,
            seen: NONE,
            low: NONE,
            component: NONE,
        };
        // 完整图只读一遍，借用尚未使用的 Tarjan 槽核对每个父菜单。
        // (parent,slot) 的唯一约束、下标范围和总数共同保证没有缺口。
        if verify {
            let w = entry.width;
            if w.is_some() != entry.wait {
                return Err(format!("节点 {id} 的菜单宽度无效").into());
            }
            v.low = w.unwrap_or(0);
            v.component = 0;
        }
        if let Some(p) = parent {
            if p >= id || nodes[p as usize].to != p {
                return Err(format!("父节点不可用 {p}").into());
            }
            if verify {
                let slot = entry.slot;
                let par = &mut nodes[p as usize];
                if slot < super::super::focus::EXTRA {
                    if slot < 0 || slot >= i64::from(par.low) {
                        return Err(format!("节点 {p} 的子边下标无效").into());
                    }
                    par.component += 1;
                }
            }
            v.sibling = nodes[p as usize].head;
            nodes[p as usize].head = id;
        } else if id != 0 {
            return Err("图中存在第二个根".into());
        }
        nodes.push(v);
        Ok(())
    };
    if let Some(topology) = topology {
        topology.read(db, push)?;
    } else {
        let read = if verify {
            "SELECT n.id,n.parent,n.kind='link',n.kind IN ('end','win'),
             n.kind='wait' AND n.width IS NULL,r.target,n.slot,n.width,n.kind='wait'
             FROM nodes n LEFT JOIN redirects r ON n.id=r.node ORDER BY n.id"
        } else if root == 0 {
            "SELECT n.id,n.parent,n.kind='link',n.kind IN ('end','win'),
             n.kind='wait' AND n.width IS NULL,r.target
             FROM nodes n LEFT JOIN redirects r ON n.id=r.node ORDER BY n.id"
        } else {
            "SELECT n.id,n.parent,n.kind='link',n.kind IN ('end','win'),
             n.kind='wait' AND n.width IS NULL,r.target
             FROM active_nodes a CROSS JOIN nodes n ON a.node=n.id
             LEFT JOIN redirects r ON n.id=r.node ORDER BY a.node"
        };
        let mut q = db.prepare(read)?;
        let mut rows = q.query([])?;
        while let Some(row) = rows.next()? {
            push(Entry {
                actual: row.get(0)?,
                parent: row.get(1)?,
                link: row.get(2)?,
                terminal: row.get(3)?,
                open: row.get(4)?,
                target: row.get(5)?,
                slot: if verify {
                    row.get::<_, Option<i64>>(6)?.unwrap_or(-1)
                } else {
                    0
                },
                width: if verify { row.get(7)? } else { None },
                wait: verify && row.get(8)?,
            })?;
        }
    }
    if nodes.len() != n as usize {
        return Err("图与进度中的节点数不同".into());
    }
    if verify {
        for (id, v) in nodes.iter_mut().enumerate() {
            if v.low != v.component {
                return Err(format!("节点 {id} 子菜单有缺口").into());
            }
            v.low = NONE;
            v.component = NONE;
        }
    }
    let mut shortcuts = 0;
    let mut q = db.prepare("SELECT parent,target FROM shortcuts")?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        let translate = |x: i64| {
            if root == 0 {
                usize::try_from(x).ok()
            } else {
                ids.binary_search(&x).ok()
            }
        };
        let (Some(parent), Some(target)) = (translate(row.get(0)?), translate(row.get(1)?)) else {
            continue;
        };
        if parent >= n as usize || target >= n as usize {
            return Err("交换见证的端点无效".into());
        }
        let mut edge = nodes[target];
        edge.sibling = nodes[parent].head;
        nodes[parent].head = u32::try_from(nodes.len())?;
        nodes.push(edge);
        shortcuts += 1;
    }
    let public = |v: usize| {
        if root == 0 {
            v as i64
        } else {
            ids.get(v).copied().unwrap_or(-1)
        }
    };
    let mut result = Summary {
        root,
        shortcuts,
        vertices: n - links,
        components: 0,
        cycles: 0,
        cyclic_vertices: 0,
        cycle_exits: 0,
        closed_cycles: 0,
        cycles_without_known_exit: 0,
        complete: false,
        terminal_walks: String::new(),
        expanded_answers: None,
        max_expanded_depth: None,
        longest: Vec::new(),
        samples: vec![],
    };
    let mut active = Vec::new();
    let mut dfs = vec![(0u32, nodes[0].head)];
    let mut serial = 0u32;
    let mut members = Vec::new();
    let mut wide = Vec::<Routes>::new();
    while let Some((id, next)) = dfs.last_mut() {
        let v = *id as usize;
        if nodes[v].seen == NONE {
            nodes[v].seen = serial;
            nodes[v].low = serial;
            serial += 1;
            active.push(v);
        }
        if *next != NONE {
            let e = nodes[*next as usize];
            *next = e.sibling;
            let to = e.to as usize;
            if nodes[to].seen == NONE {
                dfs.push((e.to, nodes[to].head));
            } else if nodes[to].component == NONE {
                nodes[v].low = nodes[v].low.min(nodes[to].seen);
            }
            continue;
        }
        dfs.pop();
        if let Some((p, _)) = dfs.last() {
            let p = *p as usize;
            nodes[p].low = nodes[p].low.min(nodes[v].low);
        }
        if nodes[v].low != nodes[v].seen {
            continue;
        }
        let label = result.components as u32;
        members.clear();
        loop {
            let x = active.pop().ok_or("分量栈提前耗尽")?;
            nodes[x].component = label;
            members.push(x);
            if x == v {
                break;
            }
        }
        let mut route = Routes::default();
        let mut best = NONE;
        let mut depth = 0u32;
        let mut exits = 0u64;
        let mut proof = None;
        let mut example = None;
        for &x in &members {
            let item = nodes[x];
            route.open |= item.open;
            if item.terminal {
                route.paths += 1;
            }
            let mut edge = item.head;
            while edge != NONE {
                let e = nodes[edge as usize];
                let next = nodes[e.to as usize].component;
                if next == label {
                    if e.to != edge {
                        proof = Some((public(x), public(edge as usize), public(e.to as usize)));
                    }
                } else {
                    if next >= label {
                        return Err("分量拓扑顺序无效".into());
                    }
                    let child = nodes[e.to as usize];
                    route.add(Routes::unpack(child.low, &wide));
                    // 已出栈分量不再使用发现序号和邻接表头，复用两个槽保存深度及最长入边。
                    if child.seen >= depth {
                        depth = child.seen + 1;
                        best = edge;
                    }
                    exits += 1;
                    if example.is_none() {
                        example = Some((public(x), public(edge as usize), public(e.to as usize)));
                    }
                }
                edge = e.sibling;
            }
        }
        if members.len() > 1 || proof.is_some() {
            if proof.is_none() {
                return Err("强连通分量没有回边记录".into());
            }
            result.cycles += 1;
            result.cyclic_vertices += members.len() as u64;
            result.cycle_exits += exits;
            if exits == 0 {
                result.cycles_without_known_exit += 1;
            }
            if !route.open {
                result.closed_cycles += 1;
            }
            if route.paths > 0 {
                route.infinite = true;
            }
            if result.samples.len() < samples {
                result.samples.push(json!({"entry":public(v),"size":members.len(),"exits":exits,
                    "back_edge":proof,"exit":example,"open_reachable":route.open,"terminal_walks":route.show()}));
            }
        }
        let code = route.pack(&mut wide)?;
        for &x in &members {
            nodes[x].low = code;
            nodes[x].seen = depth;
            nodes[x].head = best;
        }
        result.components += 1;
    }
    if u64::from(serial) != result.vertices {
        return Err("结果中存在不可达节点".into());
    }
    let from_root = Routes::unpack(nodes[0].low, &wide);
    result.complete = !from_root.open;
    result.terminal_walks = from_root.show();
    if result.complete && result.shortcuts == 0 {
        result.expanded_answers = Some(if result.cycles != 0 {
            "infinite".to_owned()
        } else if from_root.answer_overflow {
            format!(">{}", u128::MAX)
        } else {
            from_root.answers.to_string()
        });
        if result.cycles == 0 {
            result.max_expanded_depth = Some(nodes[0].seen);
            if !verify {
                let mut at = 0;
                while nodes[at].head != NONE {
                    let edge = nodes[at].head as usize;
                    result.longest.push(public(edge));
                    at = nodes[edge].to as usize;
                }
            }
        }
    }
    Ok(result)
}
