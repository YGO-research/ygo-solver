//! 在真实响应窗口分叉，不把其他场合的动作改成自动策略。
use crate::{Action, Answer, Command, Mode, Result, State};

/// 按意图查找候选，避免记住一个界面下标。
pub fn choose(s: &State, predicate: impl Fn(&Answer) -> bool) -> Result<Action> {
    s.actions()?.find(|a| predicate(a.answer())).ok_or_else(|| {
        format!(
            "未找到目标动作，当前 {:?}，提示 {:?}",
            s.stop(),
            s.prompt().map(|p| (&p.kind, p.seat))
        )
    })
}

/// 只固定展示用的公共前缀。列位依然属于有效选择。
pub fn activate(s: &mut State, code: u32) -> Result<()> {
    let a = choose(s, |a| {
        matches!(a,
        Answer::Command{command:Command::Activate,source:Some(c),..} | Answer::Chain{source:c,..}
            if c.code==code)
    })?;
    s.step(&a)?;
    if s.prompt().is_some_and(|p| p.kind == "SelectPlace") {
        let place = choose(
            s,
            |a| matches!(a,Answer::Places(z) if z.len()==1 && z[0].sequence==2),
        )?;
        s.step_with(&place, Mode::default())?;
    }
    Ok(())
}

use crate::{
    Checkpoint, Environment, Stop,
    fixtures::{ASH, ROTA, TARGETS, ash},
};
use ygo_core::constants::{LOCATION_DECK, LOCATION_GRAVE, LOCATION_HAND};

/// 固定“已发动增援并选择中列”之前的公共前缀，保留对手响应权。
pub fn ash_window(env: &Environment) -> Result<State> {
    let mut s = env.create(&ash())?;
    activate(&mut s, ROTA)?;
    if !s
        .prompt()
        .is_some_and(|p| p.seat == 1 && p.kind == "SelectChain")
        || s.actions()?.count() != 2
    {
        return Err("增援没有到达预期的双方响应窗口".into());
    }
    Ok(s)
}

/// 三条效果验证路线。放行组在效果结算后主动结束回合，随后另测不固定这些决定的全树。
pub fn ash_routes(root: &State) -> Result<Vec<(&'static str, Checkpoint)>> {
    let mut blocked = root.snapshot();
    blocked.step(&choose(
        root,
        |a| matches!(a,Answer::Chain{source,..} if source.code==ASH),
    )?)?;
    let b = blocked.board();
    if !b.codes(1, LOCATION_GRAVE).contains(&ASH)
        || !b.codes(0, LOCATION_GRAVE).contains(&ROTA)
        || !TARGETS
            .iter()
            .all(|c| b.codes(0, LOCATION_DECK).contains(c))
    {
        return Err("灰流丽的发动或无效结果与预期不一致".into());
    }
    let mut routes = vec![("ash", blocked.checkpoint())];
    let mut allowed = root.snapshot();
    allowed.step(&choose(root, |a| matches!(a, Answer::Pass))?)?;
    if allowed.actions()?.count() != 2
        || !allowed.prompt().is_some_and(|p| p.seat == 0 && p.in_effect)
    {
        return Err("放行后检索选择不完整".into());
    }
    for (target, label) in TARGETS.into_iter().zip(["target-a", "target-b"]) {
        let mut s = allowed.snapshot();
        let answer = choose(
            &s,
            |a| matches!(a,Answer::Cards{cards,..} if cards.len()==1 && cards[0].code==target),
        )?;
        s.step(&answer)?;
        let end = choose(&s, |a| {
            matches!(
                a,
                Answer::Command {
                    command: Command::End,
                    ..
                }
            )
        })?;
        s.step(&end)?;
        let b = s.board();
        if !b.codes(0, LOCATION_HAND).contains(&target) || !b.codes(1, LOCATION_HAND).contains(&ASH)
        {
            return Err("检索后双方手牌与预期不一致".into());
        }
        routes.push((label, s.checkpoint()));
    }
    if routes
        .iter()
        .any(|(_, s)| s.stop != Stop::TurnEnd { turn: 1, player: 0 })
    {
        return Err("演示路线没有全部走到第一回合末".into());
    }
    Ok(routes)
}

#[derive(Debug, Default)]
pub struct Tree {
    pub branches: usize,
    pub raw_edges: usize,
    pub explicit_edges: usize,
    pub leaves: Vec<Checkpoint>,
}

/// 有限小树遍历。无估值、去重或对手代答。达到上限时返回错误，不能误报完成。
pub fn small_tree(root: &State, mode: Mode, budget: usize) -> Result<Tree> {
    let mut tree = Tree::default();
    let mut start = root.snapshot();
    start.settle(mode)?;
    tree.raw_edges = start.depth() - root.depth();
    let mut stack = vec![start];
    while let Some(state) = stack.pop() {
        if tree.raw_edges > budget {
            return Err("验证树超过回答预算".into());
        }
        match state.stop() {
            Stop::TurnEnd { .. } | Stop::Win { .. } => {
                tree.leaves.push(state.checkpoint());
                continue;
            }
            Stop::Waiting => {}
            _ => return Err(format!("遇到未完成的节点 {:?}", state.stop())),
        }
        let mut count = 0usize;
        for action in state.actions()? {
            if tree.raw_edges >= budget {
                return Err("验证树仍有未展开的回答".into());
            }
            count += 1;
            let mut child = state.snapshot();
            child.step_with(&action, mode)?;
            tree.raw_edges += child.depth() - state.depth();
            tree.explicit_edges += 1;
            stack.push(child);
        }
        if count == 0 {
            return Err("待答点没有合法回答".into());
        }
        tree.branches += usize::from(count > 1);
    }
    Ok(tree)
}
