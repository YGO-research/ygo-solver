//! 固定开局只用于功能和性能对照，不代表赛事牌表或自然分布。
use crate::{Player, SetupCard, World};
use ygo_core::constants::{LOCATION_SZONE, POS_FACEDOWN_DEFENSE};

pub const ASH: u32 = 14558127;
pub const ROTA: u32 = 32807846;
pub const TARGETS: [u32; 2] = [11321183, 20721928];
pub const GUNKAN: u32 = 83008724;
pub const FLAMES: u32 = 31044787;
pub const SEED: [u64; 4] = [1, 2, 3, 4];
pub const VANILLA: [u32; 16] = [
    2964201, 2971090, 3797883, 4035199, 4179849, 4392470, 6631034, 6740720, 7562372, 8353769,
    9540040, 10538007, 11250655, 11714098, 11761845, 12146024,
];

pub fn player(top: &[u32]) -> Player {
    let main = top
        .iter()
        .copied()
        .chain(VANILLA.into_iter().cycle())
        .take(40)
        .collect();
    Player::new(main)
}

pub fn ash() -> World {
    let mut p = player(&[ROTA]);
    p.main[8] = TARGETS[0];
    p.main[26] = TARGETS[1];
    World::new(p, player(&[ASH]), SEED)
}

pub fn discard() -> World {
    let mut p = player(&[]);
    p.opening = 7;
    World::new(p.clone(), p, SEED)
}

pub fn gunkan() -> World {
    let mut p = player(&[GUNKAN, 24639891]);
    p.extra = vec![75215744, 23995346];
    p.main[7] = 61027400;
    p.main[17] = 61027400;
    p.main[11] = 42377643;
    World::new(p, player(&[]), SEED)
}

pub fn flames(lp: u32) -> World {
    let mut a = player(&[]);
    a.lp = lp;
    let mut w = World::new(a, player(&[]), SEED);
    w.field = vec![
        SetupCard {
            seat: 0,
            location: LOCATION_SZONE,
            sequence: 1,
            position: POS_FACEDOWN_DEFENSE,
            code: FLAMES,
        },
        SetupCard::monster(1, 0, 24639891),
        SetupCard::monster(1, 1, 89631139),
        SetupCard::monster(1, 2, 55410871),
    ];
    w
}

pub fn fusion() -> World {
    let mut p = player(&[24094653, 21844576, 58932615]);
    p.extra = vec![35809262];
    World::new(p, player(&[]), SEED)
}

pub fn opponent() -> World {
    let mut w = ash();
    w.field.push(SetupCard {
        seat: 1,
        location: LOCATION_SZONE,
        sequence: 0,
        position: POS_FACEDOWN_DEFENSE,
        code: 41420027,
    });
    w
}

pub fn counter_ash() -> World {
    let mut w = ash();
    w.players[0].main[1] = 24224830;
    w
}
pub fn life_change() -> World {
    let mut w = flames(7000);
    w.players[1].lp = 7000;
    w.field.push(SetupCard {
        seat: 1,
        location: LOCATION_SZONE,
        sequence: 0,
        position: POS_FACEDOWN_DEFENSE,
        code: 39526584,
    });
    w
}

/// 初始场上各有一只通常怪兽，对方盖放 Transmission Gear。允许本回合战斗。
pub fn gear() -> World {
    let mut w = World::new(player(&[]), player(&[]), SEED);
    w.flags |= ygo_core::constants::DUEL_ATTACK_FIRST_TURN;
    w.field = vec![
        SetupCard::monster(0, 2, 89631139),
        SetupCard::monster(1, 2, 46986414),
        SetupCard {
            seat: 1,
            location: LOCATION_SZONE,
            sequence: 3,
            position: POS_FACEDOWN_DEFENSE,
            code: 58297729,
        },
    ];
    w
}
