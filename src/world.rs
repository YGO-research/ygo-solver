use crate::{Mode, Result, State};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};
use ygo_core::{
    api::NewCardInfo,
    carddb::CardDb,
    constants::*,
    duel::{Duel, DuelOptions, PlayerOptions},
    script::Scripts,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Player {
    /// 输入按牌顶到牌底排列。初始手牌是前 opening 张。
    pub main: Vec<u32>,
    #[serde(default)]
    pub extra: Vec<u32>,
    pub lp: u32,
    pub opening: u32,
    pub draw: u32,
}
impl Player {
    pub fn new(main: Vec<u32>) -> Self {
        Self {
            main,
            extra: vec![],
            lp: 8000,
            opening: 5,
            draw: 1,
        }
    }
    fn options(&self) -> PlayerOptions {
        PlayerOptions {
            starting_lp: self.lp,
            starting_draw_count: self.opening,
            draw_count_per_turn: self.draw,
        }
    }
}

/// 只表示从该设置开始的新实验。已发生的额度、连锁和墓地历史用快照或前缀恢复。
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupCard {
    pub seat: u8,
    pub location: u32,
    pub sequence: u32,
    pub position: u32,
    pub code: u32,
}

impl SetupCard {
    pub fn monster(seat: u8, sequence: u32, code: u32) -> Self {
        Self {
            seat,
            location: LOCATION_MZONE,
            sequence,
            position: POS_FACEUP_ATTACK,
            code,
        }
    }
    fn info(self) -> NewCardInfo {
        NewCardInfo {
            team: self.seat,
            con: self.seat,
            duelist: 0,
            loc: self.location,
            seq: self.sequence,
            pos: self.position,
            code: self.code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct World {
    pub seed: [u64; 4],
    pub flags: u64,
    pub players: [Player; 2],
    #[serde(default)]
    pub field: Vec<SetupCard>,
}

impl World {
    pub fn new(first: Player, second: Player, seed: [u64; 4]) -> Self {
        Self {
            seed,
            players: [first, second],
            flags: DUEL_MODE_MR5,
            field: vec![],
        }
    }
    fn ordered(&self) -> impl Iterator<Item = SetupCard> + '_ {
        self.players
            .iter()
            .enumerate()
            .flat_map(|(seat, p)| {
                [(LOCATION_DECK, &p.main), (LOCATION_EXTRA, &p.extra)]
                    .into_iter()
                    .flat_map(move |(location, pile)| {
                        pile.iter().rev().map(move |&code| SetupCard {
                            seat: seat as u8,
                            location,
                            sequence: 0,
                            position: POS_FACEDOWN_DEFENSE,
                            code,
                        })
                    })
            })
            .chain(self.field.iter().copied())
    }
}

#[derive(Clone)]
pub struct Environment {
    pub(crate) db: Arc<CardDb>,
    pub(crate) scripts: Arc<Scripts>,
}

impl Environment {
    pub fn load() -> Result<Self> {
        let dir = crate::catalog::card_dir();
        if crate::engine_options().packed_cards
            && dir == Path::new(env!("YGO_PACKED_DIR"))
            && let Some(db) = preloaded()
        {
            return Self::from_db(db);
        }
        Self::open(&dir)
    }
    pub fn open(cdb: &Path) -> Result<Self> {
        let db = crate::search::profile::timed("card_db", || CardDb::load(cdb))
            .map_err(|e| format!("卡片库加载失败 {e}"))?;
        Self::from_db(db)
    }
    fn from_db(db: CardDb) -> Result<Self> {
        if db.cards.is_empty() {
            return Err("卡片库为空".into());
        }
        let scripts = crate::search::profile::timed("scripts", ygo_cards::scripts);
        let n = ygo_cards::cards::ALL.len();
        if !cfg!(feature = "dev-cards") && (n != 13671 || db.cards.len() != 20857) {
            return Err(format!(
                "固定版本需要 13671 份脚本、20857 个卡号，当前为 {n}、{}。请核对版本与 YGO_CARDS_ONLY",
                db.cards.len()
            ));
        }
        Ok(Self {
            db: Arc::new(db),
            scripts: Arc::new(scripts),
        })
    }
    pub fn script_count(&self) -> usize {
        ygo_cards::cards::ALL.len()
    }
    pub fn card_count(&self) -> usize {
        self.db.cards.len()
    }
    pub fn name(&self, code: u32) -> Option<&str> {
        self.db.names.get(&code).map(String::as_str)
    }
    pub fn create(&self, world: &World) -> Result<State> {
        self.create_with(world, Mode::default())
    }
    pub fn create_with(&self, world: &World, mode: Mode) -> Result<State> {
        State::start(self, world, mode)
    }

    pub(crate) fn init(&self, w: &World) -> Result<Duel> {
        if w.seed == [0; 4] {
            return Err("随机状态不能全零".into());
        }
        if w.flags & (DUEL_SIMPLE_AI | DUEL_RELAY | DUEL_PSEUDO_SHUFFLE) != 0 {
            return Err("研究环境要求双边人工应答和正常的规则洗切".into());
        }
        for p in &w.players {
            if p.lp == 0
                || p.lp > i32::MAX as u32
                || p.opening as usize > p.main.len()
                || p.opening > u16::MAX as u32
                || p.draw > u16::MAX as u32
            {
                return Err("初始生命值、抽牌数或牌组长度不合法".into());
            }
        }
        for card in &w.field {
            if card.seat > 1
                || !matches!(card.position, 1 | 2 | 4 | 8)
                || !matches!(
                    (card.location, card.sequence),
                    (LOCATION_MZONE, 0..=6) | (LOCATION_SZONE, 0..=7)
                )
            {
                return Err(format!("无效的初始场上配置 {card:?}"));
            }
        }
        let mut d = Duel::new(
            &DuelOptions {
                seed: w.seed,
                flags: w.flags,
                team1: w.players[0].options(),
                team2: w.players[1].options(),
            },
            self.db.clone(),
            self.scripts.clone(),
        );
        ygo_cards::load_global_scripts(&mut d);
        for item in w.ordered() {
            let Some(cd) = self.db.cards.get(&item.code) else {
                return Err(format!("卡库未收录 {}", item.code));
            };
            let script_id = if cd.alias != 0 && cd.alias.abs_diff(item.code) < 10 {
                cd.alias
            } else {
                item.code
            };
            let ordinary = cd.type_ & TYPE_MONSTER != 0
                && cd.type_ & TYPE_EFFECT == 0
                && cd.type_ & TYPE_PENDULUM == 0;
            if !ordinary && self.scripts.get(script_id).is_none() {
                return Err(format!("缺少卡片 {} 对应的效果脚本 {script_id}", item.code));
            }
            if item.location == LOCATION_DECK || item.location == LOCATION_EXTRA {
                let extra =
                    cd.type_ & TYPE_MONSTER != 0 && cd.type_ & d.get_extra_deck_types() != 0;
                if extra != (item.location == LOCATION_EXTRA) || cd.type_ & TYPE_TOKEN != 0 {
                    return Err(format!("牌组类型错误 {item:?}"));
                }
            }
            if !d.is_location_useable(item.seat as u32, item.location, item.sequence) {
                return Err(format!("初始格位不可用 {item:?}"));
            }
            d.ocg_new_card(&item.info());
        }
        for (seat, p) in w.players.iter().enumerate() {
            let pl = &d.player[seat];
            if !pl
                .list_main
                .iter()
                .rev()
                .map(|&id| d.card(id).data.code)
                .eq(p.main.iter().copied())
                || !pl
                    .list_extra
                    .iter()
                    .rev()
                    .map(|&id| d.card(id).data.code)
                    .eq(p.extra.iter().copied())
            {
                return Err(format!("席位 {seat} 建立牌组后顺序不一致"));
            }
        }
        d.ocg_start_duel();
        Ok(d)
    }
}

fn preloaded() -> Option<CardDb> {
    use crate::search::profile;
    use ygo_core::types::{CardData, SetCodes};
    fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (part, rest) = data.split_at_checked(n)?;
        *data = rest;
        Some(part)
    }
    fn word(data: &mut &[u8]) -> Option<u32> {
        Some(u32::from_le_bytes(take(data, 4)?.try_into().ok()?))
    }
    let mut data: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cards.bin"));
    let _span = profile::span("catalog_decode");
    let n = word(&mut data)? as usize;
    let mut db = CardDb::default();
    db.cards.reserve(n);
    db.names.reserve(n);
    db.order.reserve(n);
    db.ots.reserve(n);
    for _ in 0..n {
        let code = word(&mut data)?;
        let alias = word(&mut data)?;
        let type_ = word(&mut data)?;
        let level = word(&mut data)?;
        let attribute = word(&mut data)?;
        let attack = word(&mut data)? as i32;
        let defense = word(&mut data)? as i32;
        let lscale = word(&mut data)?;
        let rscale = word(&mut data)?;
        let link_marker = word(&mut data)?;
        let ot = word(&mut data)?;
        let race = u64::from_le_bytes(take(&mut data, 8)?.try_into().ok()?);
        let mut setcodes = SetCodes::default();
        for _ in 0..take(&mut data, 1)?[0] {
            setcodes.insert(u16::from_le_bytes(take(&mut data, 2)?.try_into().ok()?));
        }
        let len = word(&mut data)? as usize;
        let name = std::str::from_utf8(take(&mut data, len)?).ok()?;
        db.cards.insert(
            code,
            CardData {
                code,
                alias,
                setcodes,
                type_,
                level,
                attribute,
                race,
                attack,
                defense,
                lscale,
                rscale,
                link_marker,
            },
        );
        db.names.insert(code, name.to_owned());
        db.ots.insert(code, ot);
        db.order.push(code);
    }
    data.is_empty().then_some(db)
}
