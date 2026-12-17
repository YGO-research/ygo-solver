use crate::{
    Result,
    cursor::{Allocation, Picks, SumPicks, sum_ok},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc as Rc;
use ygo_core::{constants::*, duel::Duel, playerop::is_declarable, types::CardId, units::Unit};

/// 属于完整研究局面，包含对手私有信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entity {
    pub id: u32,
    pub code: u32,
    pub controller: u8,
    pub location: u8,
    pub sequence: u32,
    pub position: u32,
}

impl Entity {
    pub(crate) fn read(d: &Duel, id: CardId) -> Self {
        let c = d.card(id);
        Self {
            id: id.0,
            code: c.data.code,
            controller: c.current.controler,
            location: c.current.location,
            sequence: c.current.sequence,
            position: c.current.position,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Zone {
    pub seat: u8,
    pub location: u8,
    pub sequence: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    pub seat: u8,
    pub kind: String,
    pub in_effect: bool,
    /// 选和须读处理单元的完整值。消息里只保留目标的低 16 位。
    pub sum_target: Option<i32>,
    pub request: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    Summon,
    SpecialSummon,
    ChangePosition,
    SetMonster,
    SetSpell,
    Activate,
    Battle,
    End,
    Attack,
    Main2,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Command {
        command: Command,
        index: u16,
        source: Option<Entity>,
        battle: bool,
    },
    Chain {
        index: u32,
        source: Entity,
    },
    Pass,
    YesNo(bool),
    Option {
        index: u32,
        value: u64,
    },
    Cards {
        indices: Vec<u32>,
        cards: Vec<Entity>,
    },
    Codes {
        indices: Vec<u32>,
        codes: Vec<u32>,
    },
    Toggle {
        index: u32,
        remove: bool,
        card: Entity,
    },
    /// 内核对“完成或取消”使用同一个响应。
    CancelOrFinish,
    Places(Vec<Zone>),
    Position(u32),
    Counters(Vec<u16>),
    /// 原候选索引到新槽位的映射。
    Sort(Vec<u8>),
    CancelSort,
    Race(u64),
    Attribute(u32),
    DeclareCard(u32),
    Hand(u8),
}

impl Answer {
    pub(crate) fn encode(&self) -> Vec<u8> {
        use Answer::*;
        let word = |x: u32| x.to_le_bytes().to_vec();
        match self {
            Command {
                command,
                index,
                battle,
                ..
            } => {
                use crate::actions::Command::*;
                let op = match command {
                    Summon => 0,
                    SpecialSummon => 1,
                    ChangePosition => 2,
                    SetMonster => 3,
                    SetSpell => 4,
                    Activate if *battle => 0,
                    Activate => 5,
                    Battle => 6,
                    End if *battle => 3,
                    End => 7,
                    Attack => 1,
                    Main2 => 2,
                };
                word(op | (u32::from(*index) << 16))
            }
            Chain { index, .. } | Option { index, .. } => word(*index),
            Pass | CancelOrFinish => word(u32::MAX),
            YesNo(v) => word(*v as u32),
            Cards { indices, .. } | Codes { indices, .. } => {
                let mut b = Vec::with_capacity(8 + 4 * indices.len());
                b.extend(0u32.to_le_bytes());
                b.extend((indices.len() as u32).to_le_bytes());
                for i in indices {
                    b.extend(i.to_le_bytes());
                }
                b
            }
            Toggle { index, .. } => [1u32.to_le_bytes(), index.to_le_bytes()].concat(),
            Places(z) => z
                .iter()
                .flat_map(|z| [z.seat, z.location, z.sequence])
                .collect(),
            Position(x) | Attribute(x) | DeclareCard(x) => word(*x),
            Counters(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            Sort(p) => p.clone(),
            CancelSort => vec![0xff],
            Race(x) => x.to_le_bytes().to_vec(),
            Hand(x) => word(*x as u32),
        }
    }
}

/// 只有同一个待答点及其直接副本可以使用这项动作，避免跨提示误用索引。
#[derive(Debug, Clone)]
pub struct Action {
    pub(crate) origin: Rc<()>,
    pub(crate) answer: Answer,
}

impl Action {
    pub fn answer(&self) -> &Answer {
        &self.answer
    }
    pub fn response(&self) -> Vec<u8> {
        self.answer.encode()
    }
}

fn pending(d: &Duel) -> Result<&Unit> {
    d.core
        .units
        .front()
        .filter(|u| u.needs_answer() && u.step() != 0)
        .ok_or_else(|| "等待回答时找不到对应的处理单元".into())
}

pub(crate) fn prompt(d: &Duel, msg: &[u8]) -> Result<Prompt> {
    use Unit::*;
    let unit = pending(d)?;
    let (tag, seat) = match unit {
        SelectBattleCmd(q) => (MSG_SELECT_BATTLECMD, q.playerid),
        SelectIdleCmd(q) => (MSG_SELECT_IDLECMD, q.playerid),
        SelectEffectYesNo(q) => (MSG_SELECT_EFFECTYN, q.playerid),
        SelectYesNo(q) => (MSG_SELECT_YESNO, q.playerid),
        SelectOption(q) => (MSG_SELECT_OPTION, q.playerid),
        SelectCard(q) => (MSG_SELECT_CARD, q.playerid),
        SelectCardCodes(q) => (MSG_SELECT_CARD, q.playerid),
        SelectUnselectCard(q) => (MSG_SELECT_UNSELECT_CARD, q.playerid),
        SelectChain(q) => (MSG_SELECT_CHAIN, q.playerid),
        SelectPlace(q) => (
            if q.disable_field {
                MSG_SELECT_DISFIELD
            } else {
                MSG_SELECT_PLACE
            },
            q.playerid,
        ),
        SelectPosition(q) => (MSG_SELECT_POSITION, q.playerid),
        SelectTributeP(q) => (MSG_SELECT_TRIBUTE, q.playerid),
        SelectCounter(q) => (MSG_SELECT_COUNTER, q.playerid),
        SelectSum(q) => (MSG_SELECT_SUM, q.playerid),
        SortCard(q) => (
            if q.is_chain {
                MSG_SORT_CHAIN
            } else {
                MSG_SORT_CARD
            },
            q.playerid,
        ),
        AnnounceRace(q) => (MSG_ANNOUNCE_RACE, q.playerid),
        AnnounceAttribute(q) => (MSG_ANNOUNCE_ATTRIB, q.playerid),
        AnnounceCard(q) => (MSG_ANNOUNCE_CARD, q.playerid),
        AnnounceNumber(q) => (MSG_ANNOUNCE_NUMBER, q.playerid),
        RockPaperScissors(q) if matches!(q.step, 1 | 2) => {
            (MSG_ROCK_PAPER_SCISSORS, (q.step - 1) as u8)
        }
        _ => return Err(format!("不支持的待答单元 {}", unit.name())),
    };
    if seat > 1 || !msg.starts_with(&[tag as u8, seat]) {
        return Err(format!(
            "提示与处理单元不匹配，预期 {tag} 席位 {seat}，收到 {:?}",
            msg.get(..2)
        ));
    }
    let kind = match tag {
        MSG_SELECT_DISFIELD => "SelectDisfield",
        MSG_SORT_CHAIN => "SortChain",
        _ => unit.name(),
    };
    Ok(Prompt {
        seat,
        kind: kind.to_owned(),
        in_effect: d.scope_waiting(),
        sum_target: if let SelectSum(q) = unit {
            Some(q.acc)
        } else {
            None
        },
        request: msg.to_vec(),
    })
}

fn chain_source(d: &Duel, index: usize) -> Result<Entity> {
    let effect = d.core.select_chains[index]
        .triggering_effect
        .ok_or("候选连锁缺少效果")?;
    Ok(Entity::read(d, effect.get_handler(d)))
}

fn commands(d: &Duel, battle: bool) -> Result<Vec<Answer>> {
    use Command::*;
    let c = &d.core;
    let mut out = Vec::new();
    let mut add = |command, index: usize, source| -> Result<()> {
        if index > i16::MAX as usize {
            return Err("动作超出内核有符号索引范围".into());
        }
        out.push(Answer::Command {
            command,
            index: index as u16,
            source,
            battle,
        });
        Ok(())
    };
    if !battle {
        for (op, list) in [
            (Summon, &c.summonable_cards),
            (SpecialSummon, &c.spsummonable_cards),
            (ChangePosition, &c.repositionable_cards),
            (SetMonster, &c.msetable_cards),
            (SetSpell, &c.ssetable_cards),
        ] {
            for (i, &id) in list.iter().enumerate() {
                add(op, i, Some(Entity::read(d, id)))?;
            }
        }
    }
    for i in 0..c.select_chains.len() {
        add(Activate, i, Some(chain_source(d, i)?))?;
    }
    if battle {
        for (i, &id) in c.attackable_cards.iter().enumerate() {
            add(Attack, i, Some(Entity::read(d, id)))?;
        }
        if c.to_m2 {
            add(Main2, 0, None)?;
        }
    } else if u32::from(d.infos.phase) == PHASE_MAIN1 && c.to_bp {
        add(Battle, 0, None)?;
    }
    if c.to_ep {
        add(End, 0, None)?;
    }
    // 两席都省略空闲菜单的操作 8。效果引起的洗切仍由内核实际执行。
    Ok(out)
}

fn cards(d: &Duel, v: Vec<usize>) -> Answer {
    Answer::Cards {
        cards: v
            .iter()
            .map(|&i| Entity::read(d, d.core.select_cards[i]))
            .collect(),
        indices: v.into_iter().map(|i| i as u32).collect(),
    }
}
pub(crate) mod wide;
type Domain<'a> = Box<dyn Iterator<Item = Answer> + 'a>;

/// 使用当前内核单元，不沿用策略层的同名过滤、位置代表项或限宽。
pub(crate) fn domain(d: &Duel) -> Result<Domain<'_>> {
    use Unit::*;
    let c = &d.core;
    let ids = &c.select_cards;
    let n = ids.len();
    let cancel = |yes: bool| yes.then_some(Answer::CancelOrFinish).into_iter();
    if let Some(source) = wide::Wide::new(d)? {
        return Ok(Box::new(source.iter(d)));
    }
    let result: Domain<'_> = match pending(d)? {
        SelectIdleCmd(_) => Box::new(commands(d, false)?.into_iter()),
        SelectBattleCmd(_) => Box::new(commands(d, true)?.into_iter()),
        SelectYesNo(_) | SelectEffectYesNo(_) => {
            Box::new([false, true].into_iter().map(Answer::YesNo))
        }
        SelectOption(_) | AnnounceNumber(_) => Box::new(c.select_options.iter().enumerate().map(
            |(i, &v)| Answer::Option {
                index: i as u32,
                value: v,
            },
        )),
        SelectChain(q) => {
            if c.select_chains.is_empty() && !q.forced {
                return Ok(Box::new(std::iter::once(Answer::Pass)));
            }
            let mut v = Vec::with_capacity(c.select_chains.len() + 1);
            if !q.forced {
                v.push(Answer::Pass);
            }
            for i in 0..c.select_chains.len() {
                v.push(Answer::Chain {
                    index: i as u32,
                    source: chain_source(d, i)?,
                });
            }
            Box::new(v.into_iter())
        }
        SelectPosition(q) => Box::new(
            [1, 2, 4, 8]
                .into_iter()
                .filter(move |p| q.positions & p != 0)
                .map(|p| Answer::Position(p as u32)),
        ),
        SelectUnselectCard(q) => Box::new(
            cancel(q.cancelable || q.finishable).chain(
                ids.iter()
                    .chain(c.unselect_cards.iter())
                    .enumerate()
                    .map(move |(i, &id)| Answer::Toggle {
                        index: i as u32,
                        remove: i >= n,
                        card: Entity::read(d, id),
                    }),
            ),
        ),
        RockPaperScissors(_) => Box::new((1..=3).map(Answer::Hand)),
        other => return Err(format!("未实现有效回答生成 {}", other.name())),
    };
    Ok(result)
}
