use crate::{Action, Answer, Entity, Environment, Prompt, Result, World, actions};
use serde::{Deserialize, Serialize};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc as Rc,
};
use ygo_core::{
    api::ocg::{MAX_PROCESS_UNITS, MAX_QUEUED_UNITS},
    constants::*,
    duel::Duel,
    processor1::Status,
    units::Unit,
};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Mode {
    /// 每个真实提示都停下。
    Single,
    /// 本次调用可自动提交的唯一回答数。预算用完仍停在可恢复的提示上。
    Auto { max_forced: usize },
}
impl Default for Mode {
    fn default() -> Self {
        Self::Auto { max_forced: 4096 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Stop {
    Waiting,
    TurnEnd { turn: i16, player: u8 },
    Win { player: u8, reason: u8 },
    Paused,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Frame {
    pub prompt: Prompt,
    pub answer: Answer,
    pub response: Vec<u8>,
    /// 回答执行后到下一个停点的原始消息，逐条带 u32 小端长度。
    pub events: Vec<u8>,
}

/// 仅供观察与重放核对。不可把可见场面当作完整内核状态或去重键。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Board {
    pub turn: i16,
    pub player: u8,
    pub phase: u16,
    pub life: [i32; 2],
    pub chain: Vec<(u8, u16, u32)>,
    pub cards: Vec<Entity>,
    pub next_card_id: u32,
    pub next_field_id: u32,
    pub event_id: u32,
    /// 在独立随机源副本上取样。真正的随机状态保存在 State 内。
    pub random_probe: [u64; 4],
}

impl Board {
    pub fn codes(&self, seat: u8, location: u32) -> Vec<u32> {
        self.cards
            .iter()
            .filter(|c| c.controller == seat && c.location as u32 == location)
            .map(|c| c.code)
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub world: World,
    pub opening: Vec<u8>,
    pub frames: Vec<Frame>,
    pub board: Board,
    pub prompt: Option<Prompt>,
    pub stop: Stop,
}

// 分叉共享已经核对过的事件前缀。切换兄弟分支时不复制整条历史。
struct Link {
    prev: Option<Rc<Link>>,
    frame: Frame,
    effects_after: usize,
    single_target: bool,
    fixed_mix: bool,
}
impl Drop for Link {
    fn drop(&mut self) {
        // 长串单选也不能在释放最后一条路径时递归耗尽线程栈。
        let mut tail = self.prev.take();
        while let Some(inner) = tail.and_then(Rc::into_inner) {
            let mut inner = inner;
            tail = inner.prev.take();
        }
    }
}
#[derive(Clone)]
pub struct State {
    duel: Duel,
    world: Rc<World>,
    origin: Rc<()>,
    log: Option<Rc<Link>>,
    depth: usize,
    opening: Rc<Vec<u8>>,
    prompt: Option<Prompt>,
    stop: Stop,
}

struct Landing {
    prompt: Option<Prompt>,
    stop: Stop,
    events: Vec<u8>,
}

pub(crate) fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(e) => {
            let s = e
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| e.downcast_ref::<&str>().copied())
                .unwrap_or("未提供错误文本");
            Err(format!("内核执行异常 {s}"))
        }
    }
}

fn decode_block(mut data: &[u8]) -> Result<(&[u8], Option<Stop>)> {
    let mut last = &[][..];
    let mut win = None;
    while !data.is_empty() {
        let header = data.get(..4).ok_or("消息长度缺失")?;
        let len = u32::from_le_bytes(header.try_into().unwrap()) as usize;
        let (body, rest) = data[4..].split_at_checked(len).ok_or("内核消息长度越界")?;
        match body.first().copied().ok_or("空的内核消息")? as u32 {
            MSG_RETRY => return Err("内核请求重试，当前回答未获接受".into()),
            MSG_WIN => {
                if body.len() < 3 {
                    return Err("胜负消息未写完整".into());
                }
                win = Some(Stop::Win {
                    player: body[1],
                    reason: body[2],
                });
            }
            _ => {}
        }
        last = body;
        data = rest;
    }
    Ok((last, win))
}

/// 依照固定版 ocg_process 的重置与消息边界推进。额外观察 Turn 的 20 → 0，
/// 不进入下一回合，也不会把结束阶段尚未处理的弃牌和诱发跳掉。
type Observer<'a> = dyn FnMut(&Duel, usize) + 'a;
fn drive(d: &mut Duel, observer: Option<&mut Observer<'_>>) -> Result<Landing> {
    d.buff.clear();
    d.script_steps = 0;
    if crate::search::profile::detailed() {
        drive_inner::<true>(d, observer, None)
    } else {
        drive_inner::<false>(d, observer, None)
    }
}
fn resume_name(d: &Duel) -> &'static str {
    match d.core.units.front() {
        Some(Unit::SelectUnselectCard(_)) => "resume_toggle",
        Some(Unit::SelectCard(_)) => "resume_card",
        Some(Unit::SelectPlace(_)) => "resume_place",
        Some(Unit::SelectPosition(_)) => "resume_position",
        _ => "resume_other",
    }
}
fn drive_inner<const DETAIL: bool>(
    d: &mut Duel,
    mut observer: Option<&mut Observer<'_>>,
    mut first: Option<Status>,
) -> Result<Landing> {
    use crate::search::profile;
    use ygo_core::units::Turn;
    let mut events = Vec::new();
    let mut scripts = 0;
    let burst = !DETAIL && crate::engine_options().burst;
    let mut left = MAX_PROCESS_UNITS;
    while left > 0 {
        left -= 1;
        if first.is_none() && d.core.units.len() + d.core.subunits.len() > MAX_QUEUED_UNITS {
            return Err("处理单元队列超限".into());
        }
        let finishing = first.is_none()
            && !d.scope_waiting()
            && d.core.subunits.is_empty()
            && matches!(
                d.core.units.front(),
                Some(Unit::Turn(Turn { step: 20, .. }))
            );
        let status = if let Some(status) = first.take() {
            status
        } else if DETAIL {
            if d.scope_waiting() {
                profile::unit(resume_name(d), || d.process())
            } else {
                let (name, step) = d
                    .core
                    .subunits
                    .front()
                    .or_else(|| d.core.units.front())
                    .map_or(("empty", 0), |u| (u.name(), u.step()));
                profile::unit_step(name, step, || d.process())
            }
        } else if burst {
            let (result, used) = d.process_search(left + 1);
            left -= used - 1;
            result
        } else {
            d.process()
        };
        if !d.messages.is_empty() {
            if DETAIL {
                profile::unit("generate_buffer", || d.generate_buffer())
            } else {
                d.generate_buffer()
            }
        }
        if let Some((_, why)) = d.logs.iter().find(|(t, _)| *t == 0) {
            return Err(format!("内核日志 {why}"));
        }
        if d.muted_error {
            return Err("内核报告静默错误".into());
        }
        if DETAIL && (finishing || !d.buff.is_empty() || status != Status::Continue) {
            scripts += d.script_steps;
            profile::script_steps(scripts);
        }
        if !d.buff.is_empty() || status != Status::Continue {
            let (last, win) = if DETAIL {
                profile::unit("decode_block", || decode_block(&d.buff))
            } else {
                decode_block(&d.buff)
            }?;
            events.extend_from_slice(&d.buff);
            if let Some(stop) = win {
                return Ok(Landing {
                    prompt: None,
                    stop,
                    events,
                });
            }
            match status {
                Status::Awaiting => {
                    let q = if DETAIL {
                        profile::unit("decode_prompt", || actions::prompt(d, last))
                    } else {
                        actions::prompt(d, last)
                    }?;
                    return Ok(Landing {
                        prompt: Some(q),
                        stop: Stop::Waiting,
                        events,
                    });
                }
                Status::End => return Err("内核提前结束且没有规则胜负消息".into()),
                Status::Continue => {
                    if let Some(f) = &mut observer {
                        f(d, events.len());
                    }
                }
            }
            d.buff.clear();
            d.script_steps = 0;
        }
        if finishing {
            if !matches!(d.core.units.front(), Some(Unit::Turn(Turn { step: 0, .. })))
                || !d.core.subunits.is_empty()
                || d.scope_waiting()
            {
                return Err("回合收尾后的处理队列与固定版本不符".into());
            }
            return Ok(Landing {
                prompt: None,
                stop: Stop::TurnEnd {
                    turn: d.infos.turn_id,
                    player: d.infos.turn_player,
                },
                events,
            });
        }
    }
    Err("两个真实提示之间的执行量超过内核预算".into())
}

impl State {
    pub(crate) fn start(env: &Environment, w: &World, mode: Mode) -> Result<Self> {
        let options = crate::engine_options();
        let mut duel = guarded(|| env.init(w))?;
        let first = guarded(|| drive(&mut duel, None))?;
        if options.shared_tables {
            crate::search::profile::timed("freeze_deck", || {
                duel.freeze_for_search(options.deck_plan)
            });
        }
        let mut state = Self {
            duel,
            world: Rc::new(w.clone()),
            origin: Rc::new(()),
            log: None,
            depth: 0,
            opening: Rc::new(first.events),
            prompt: first.prompt,
            stop: first.stop,
        };
        state.settle(mode)?;
        Ok(state)
    }
    pub fn stop(&self) -> &Stop {
        &self.stop
    }
    pub fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref()
    }
    pub fn depth(&self) -> usize {
        self.depth
    }
    pub fn snapshot(&self) -> Self {
        self.clone()
    }
    pub fn latest(&self) -> Option<&Frame> {
        self.log.as_ref().map(|x| &x.frame)
    }
    pub(crate) fn recent(&self) -> impl Iterator<Item = &Frame> {
        std::iter::successors(self.log.as_deref(), |p| p.prev.as_deref()).map(|p| &p.frame)
    }
    /// 新效果最早出现时的真实回答前缀。只用于排除不可能共享脚本入口的候选。
    /// 发生碰撞时继续走原重放与核对路径。
    pub(crate) fn effect_prefix(&self, root: &Self, slot: usize) -> u64 {
        use std::hash::Hasher;
        let mut h = rustc_hash::FxHasher::default();
        let mut link = self.log.as_deref();
        let mut depth = self.depth;
        while depth > root.depth {
            let Some(f) = link else { break };
            link = f.prev.as_deref();
            if link.is_none_or(|p| p.effects_after <= slot) || depth == root.depth + 1 {
                h.write_usize(depth);
                h.write(&f.frame.response);
                break;
            }
            depth -= 1;
        }
        while depth > root.depth + 1 {
            let Some(f) = link else { break };
            h.write_usize(f.frame.response.len());
            h.write(&f.frame.response);
            link = f.prev.as_deref();
            depth -= 1;
        }
        h.finish()
    }
    /// 仅用于定位两个独立恢复的前缀。效果数量只排除在分叉之后才分配的槽，
    /// 不构成状态相同的证明。
    pub(crate) fn common_effect_prefix(
        &self,
        other: &Self,
        root: &Self,
        slot: usize,
    ) -> Option<usize> {
        if !Rc::ptr_eq(&self.world, &other.world) || !Rc::ptr_eq(&self.world, &root.world) {
            return None;
        }
        let path = |s: &Self| s.depth.saturating_sub(root.depth);
        let left = std::iter::successors(self.log.as_deref(), |p| p.prev.as_deref())
            .take(path(self))
            .collect::<Vec<_>>();
        let right = std::iter::successors(other.log.as_deref(), |p| p.prev.as_deref())
            .take(path(other))
            .collect::<Vec<_>>();
        let mut common = None;
        for (i, (a, b)) in left
            .into_iter()
            .rev()
            .zip(right.into_iter().rev())
            .enumerate()
        {
            if a.frame != b.frame {
                break;
            }
            if a.effects_after > slot && b.effects_after > slot && !std::ptr::eq(a, b) {
                common = Some(i + 1);
            }
        }
        common
    }
    /// 上游原生副本，可用于检查内核状态和测量复制成本。
    pub fn core_snapshot(&self) -> Duel {
        self.duel.clone()
    }
    pub fn board(&self) -> Board {
        let d = &self.duel;
        let mut cards = Vec::new();
        for p in &d.player {
            for id in p
                .list_main
                .iter()
                .rev()
                .chain(&p.list_hand)
                .chain(p.list_mzone.iter().flatten())
                .chain(p.list_szone.iter().flatten())
                .chain(&p.list_grave)
                .chain(&p.list_remove)
                .chain(p.list_extra.iter().rev())
            {
                cards.push(Entity::read(d, *id));
                for &m in &d.card(*id).xyz_materials {
                    cards.push(Entity::read(d, m));
                }
            }
        }
        let mut rng = d.random.clone();
        Board {
            turn: d.infos.turn_id,
            player: d.infos.turn_player,
            phase: d.infos.phase,
            life: [d.player[0].lp, d.player[1].lp],
            chain: d
                .core
                .current_chain
                .iter()
                .map(|c| {
                    (
                        c.triggering_player,
                        c.chain_id,
                        c.triggering_effect
                            .map_or(0, |e| d.card(e.get_handler(d)).data.code),
                    )
                })
                .collect(),
            cards,
            next_card_id: d.infos.card_id,
            next_field_id: d.infos.field_id,
            event_id: d.infos.event_id,
            random_probe: std::array::from_fn(|_| rng.next()),
        }
    }
    /// 固定版“融合”的固定素材流程。取消只返回唯一目标，已选项只用于撤回。
    /// 已选与合法可选的并集须等于必选张数。初始素材池可含无关的通常怪兽。
    /// 不在普通 SelectUnselectCard 上推断顺序无关。
    fn only_fusion_click(&self) -> Option<Answer> {
        let d = &self.duel;
        let Unit::SelectUnselectCard(q) = d.core.units.front()? else {
            return None;
        };
        let Unit::SelectFusion(f) = d.core.units.get(1)? else {
            return None;
        };
        let n = q.min as usize;
        let c = &d.core;
        if !d.scope_waiting()
            || f.step != 2
            || q.finishable
            || q.min != q.max
            || n < 2
            || f.playerid != q.playerid
            || f.forced_materials.is_some()
            || c.select_effects.len() != 1
            || c.current_chain.len() != 1
            || c.select_cards.len() + c.unselect_cards.len() != n
        {
            return None;
        }
        let source = c.current_chain[0].triggering_effect?.get_handler(d);
        if d.card(source).data.code != 24094653 {
            return None;
        }
        let pool = d.group(f.fusion_materials?);
        // 只处理标准融合的无效果通常怪兽素材。替代、额外素材效果和动态条件仍逐次询问。
        if !pool
            .iter()
            .all(|id| d.card(id).data.type_ == (TYPE_MONSTER | TYPE_NORMAL))
        {
            return None;
        }
        if !c
            .select_cards
            .iter()
            .chain(&c.unselect_cards)
            .all(|&id| pool.contains(id))
        {
            return None;
        }
        // 在原始记录中追到本次选择的融合怪兽。存在模式选择或其他目标时保留退回路径。
        let mut h = self.log.as_deref()?;
        for _ in 0..c.unselect_cards.len() {
            if !h.fixed_mix
                || !matches!(&h.frame.answer,Answer::Toggle{remove:false,card,..} if c.unselect_cards.iter().any(|id|id.0==card.id))
            {
                return None;
            }
            h = h.prev.as_deref()?;
        }
        let target = f.pcard?;
        let pick = &h.frame;
        if pick.prompt.seat != q.playerid
            || !pick.prompt.in_effect
            || !matches!(&pick.answer,Answer::Cards{cards,..} if cards.len()==1 && cards[0].id==target.0)
            || !h.single_target
        {
            return None;
        }
        let id = *c.select_cards.first()?;
        Some(Answer::Toggle {
            index: 0,
            remove: false,
            card: Entity::read(d, id),
        })
    }

    fn answer_domain(&self, effective: bool) -> Result<Box<dyn Iterator<Item = Answer> + '_>> {
        let values: Box<dyn Iterator<Item = Answer> + '_> = match &self.stop {
            Stop::Waiting | Stop::Paused => {
                if effective && let Some(one) = self.only_fusion_click() {
                    Box::new(std::iter::once(one))
                } else {
                    actions::domain(&self.duel)?
                }
            }
            Stop::Failed(s) => return Err(s.clone()),
            _ => Box::new(std::iter::empty()),
        };
        Ok(values)
    }
    pub(crate) fn answers(&self) -> Result<Box<dyn Iterator<Item = Answer> + '_>> {
        self.answer_domain(true)
    }
    fn choices(&self, effective: bool) -> Result<impl Iterator<Item = Action> + '_> {
        Ok(self.answer_domain(effective)?.map(|answer| Action {
            origin: self.origin.clone(),
            answer,
        }))
    }

    /// 对照、重放使用的底层应答，保留纯点选次序和撤回。两种入口都排除主动洗手牌。
    pub fn prompt_answers(&self) -> Result<impl Iterator<Item = Action> + '_> {
        self.choices(false)
    }
    /// 供搜索展开的有效动作。
    pub fn actions(&self) -> Result<impl Iterator<Item = Action> + '_> {
        self.choices(true)
    }
    pub fn action(&self, index: usize) -> Result<Action> {
        self.actions()?
            .nth(index)
            .ok_or_else(|| format!("此提示没有第 {index} 号回答"))
    }
    pub fn step(&mut self, action: &Action) -> Result<()> {
        self.step_with(action, Mode::default())
    }
    pub fn step_one(&mut self, action: &Action) -> Result<()> {
        self.step_with(action, Mode::Single)
    }
    pub fn fork_one(&self, action: &Action) -> Result<Self> {
        if !Rc::ptr_eq(&self.origin, &action.origin) || self.prompt.is_none() {
            return Err("动作不属于当前待答点".into());
        }
        if self.can_fork_effect() {
            guarded(|| self.fork_effect(action.answer.clone(), None))
        } else {
            let mut next = self.snapshot();
            next.commit(action.answer.clone())?;
            Ok(next)
        }
    }
    pub fn step_with(&mut self, action: &Action, mode: Mode) -> Result<()> {
        if !Rc::ptr_eq(&self.origin, &action.origin) || self.prompt.is_none() {
            return Err("动作不属于当前待答点".into());
        }
        self.commit(action.answer.clone())?;
        self.settle(mode)
    }
    fn fail<T>(&mut self, msg: String) -> Result<T> {
        self.stop = Stop::Failed(msg.clone());
        self.prompt = None;
        Err(msg)
    }
    pub(crate) fn engine(&self) -> &Duel {
        &self.duel
    }
    pub(crate) fn commit(&mut self, answer: Answer) -> Result<()> {
        self.commit_traced(answer, None)
    }
    #[inline]
    pub(crate) fn can_fork_effect(&self) -> bool {
        self.duel.scope_waiting()
            && !self.duel.fine_steps
            && self.duel.scope.as_ref().is_some_and(|s| s.ops.is_empty())
            && crate::engine_options().direct_fork
    }
    pub(crate) fn fork_effect(
        &self,
        answer: Answer,
        observer: Option<&mut Observer<'_>>,
    ) -> Result<State> {
        let d = &self.duel;
        if d.core.units.len() + d.core.subunits.len() > MAX_QUEUED_UNITS {
            return Err("处理单元队列超限".into());
        }
        let fixed_mix = matches!(answer, Answer::Toggle { remove: false, .. })
            && self.only_fusion_click().is_some();
        let single_target = matches!(d.core.units.front(),Some(Unit::SelectCard(q)) if !q.cancelable&&q.min==1&&q.max==1&&d.core.select_cards.len()==1);
        let prompt = self.prompt.clone().ok_or("效果没有待答提示")?;
        let response = answer.encode();
        let detail = crate::search::profile::detailed();
        let (mut duel, status) = if detail {
            crate::search::profile::unit(resume_name(d), || d.fork_scope_response(&response))
        } else {
            d.fork_scope_response(&response)
        }
        .ok_or("当前对局无法从效果入口分支")?;
        let landing = if detail {
            drive_inner::<true>(&mut duel, observer, Some(status))
        } else {
            drive_inner::<false>(&mut duel, observer, Some(status))
        }?;
        let effects_after = duel.effects.len();
        Ok(Self {
            duel,
            world: self.world.clone(),
            origin: Rc::new(()),
            log: Some(Rc::new(Link {
                prev: self.log.clone(),
                effects_after,
                fixed_mix,
                single_target,
                frame: Frame {
                    prompt,
                    answer,
                    response,
                    events: landing.events,
                },
            })),
            depth: self.depth + 1,
            opening: self.opening.clone(),
            prompt: landing.prompt,
            stop: landing.stop,
        })
    }
    pub(crate) fn commit_traced(
        &mut self,
        answer: Answer,
        observer: Option<&mut Observer<'_>>,
    ) -> Result<()> {
        let fixed_mix = matches!(answer, Answer::Toggle { remove: false, .. })
            && self.only_fusion_click().is_some();
        let single_target = matches!(self.duel.core.units.front(), Some(Unit::SelectCard(q)) if !q.cancelable && q.min==1 && q.max==1 && self.duel.core.select_cards.len()==1);
        let prompt = self.prompt.take().ok_or("当前没有可回答的提示")?;
        let response = answer.encode();
        let landing = guarded(|| {
            self.duel.ocg_set_response(&response);
            drive(&mut self.duel, observer)
        });
        let landing = match landing {
            Ok(x) => x,
            Err(e) => {
                return self.fail(format!(
                    "第 {} 步，席位 {} {}，响应 {response:?}，{e}",
                    self.depth + 1,
                    prompt.seat,
                    prompt.kind
                ));
            }
        };
        self.log = Some(Rc::new(Link {
            prev: self.log.take(),
            effects_after: self.duel.effects.len(),
            single_target,
            fixed_mix,
            frame: Frame {
                prompt,
                answer,
                response,
                events: landing.events,
            },
        }));
        self.depth += 1;
        self.origin = Rc::new(());
        self.prompt = landing.prompt;
        self.stop = landing.stop;
        Ok(())
    }
    fn only(&self) -> Result<Option<Answer>> {
        if let Some(Unit::SelectChain(q)) = self.duel.core.units.front()
            && self.duel.core.select_chains.is_empty()
            && !q.forced
        {
            return Ok(Some(Answer::Pass));
        }
        if let Some(a) = self.only_fusion_click() {
            return Ok(Some(a));
        }
        let mut it = actions::domain(&self.duel)?;
        let first = it
            .next()
            .ok_or_else(|| format!("{} 没有可验证的回答", self.prompt.as_ref().unwrap().kind))?;
        Ok(if it.next().is_none() {
            Some(first)
        } else {
            None
        })
    }
    pub fn settle(&mut self, mode: Mode) -> Result<()> {
        if let Stop::Failed(s) = &self.stop {
            return Err(s.clone());
        }
        if self.prompt.is_none() {
            return Ok(());
        }
        self.stop = Stop::Waiting;
        let Mode::Auto { mut max_forced } = mode else {
            return Ok(());
        };
        while self.prompt.is_some() {
            let only = match guarded(|| self.only()) {
                Ok(v) => v,
                Err(e) => return self.fail(e),
            };
            let Some(forced) = only else { break };
            if max_forced == 0 {
                self.stop = Stop::Paused;
                break;
            }
            self.commit(forced)?;
            max_forced -= 1;
        }
        Ok(())
    }
    pub fn checkpoint(&self) -> Checkpoint {
        let mut frames = Vec::with_capacity(self.depth);
        let mut node = self.log.as_deref();
        while let Some(link) = node {
            frames.push(link.frame.clone());
            node = link.prev.as_deref();
        }
        frames.reverse();
        Checkpoint {
            world: (*self.world).clone(),
            opening: (*self.opening).clone(),
            frames,
            board: self.board(),
            prompt: self.prompt.clone(),
            stop: self.stop.clone(),
        }
    }
}

impl Environment {
    /// 逐个真实提示核对，允许在自动段中间停下，返回的副本可立即续走。
    pub fn restore_prefix(&self, record: &Checkpoint, n: usize) -> Result<State> {
        if n > record.frames.len() {
            return Err("前缀长度超过记录".into());
        }
        let mut state = self.create_with(&record.world, Mode::Single)?;
        if *state.opening != record.opening {
            return Err("初始事件不一致".into());
        }
        for (i, frame) in record.frames[..n].iter().enumerate() {
            if state.prompt() != Some(&frame.prompt) {
                return Err(format!("第 {} 步提示不一致", i + 1));
            }
            let choice = state
                .prompt_answers()?
                .find(|a| a.answer() == &frame.answer)
                .ok_or_else(|| format!("第 {} 步回答不在有效集合内", i + 1))?;
            if choice.response() != frame.response {
                return Err(format!("第 {} 步回答字节不一致", i + 1));
            }
            state.step_one(&choice)?;
            if state.latest() != Some(frame) {
                return Err(format!("第 {} 步事件不一致", i + 1));
            }
        }
        Ok(state)
    }
    pub fn restore(&self, record: &Checkpoint) -> Result<State> {
        let mut state = self.restore_prefix(record, record.frames.len())?;
        if record.stop == Stop::Paused {
            state.settle(Mode::Auto { max_forced: 0 })?;
        }
        if state.stop() != &record.stop
            || state.prompt() != record.prompt.as_ref()
            || state.board() != record.board
        {
            return Err("恢复后场面、随机探针、提示或终止原因不匹配".into());
        }
        Ok(state)
    }
}
