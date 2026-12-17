//! 使用独立的内核应答检查验证生成器。合成待答点只测协议，完整实局由 checks 覆盖。
use super::*;
use crate::fixtures::*;
use ygo_core::{constants::*, duel::Duel, processor1::Status, units::*};

fn base(env: &Environment) -> Duel {
    let mut d = env
        .create_with(&ash(), Mode::Single)
        .unwrap()
        .core_snapshot();
    d.core.units.clear();
    d.core.subunits.clear();
    d.messages.clear();
    d.buff.clear();
    d.core.select_cards.clear();
    d.core.unselect_cards.clear();
    d.core.select_chains.clear();
    d.core.must_select_cards.clear();
    d
}

fn verify(mut d: Duel, unit: impl Into<Unit>, want: usize) -> Vec<Answer> {
    d.core.units.push_front(unit.into());
    assert_eq!(d.process(), Status::Awaiting);
    let msg = &d.messages.last().unwrap().data;
    let p = actions::prompt(&d, msg).unwrap();
    let all: Vec<_> = actions::domain(&d).unwrap().collect();
    assert_eq!(all.len(), want, "{} 个数不符", p.kind);
    let mut raw = std::collections::BTreeSet::new();
    for a in &all {
        let mut test = d.clone();
        let bytes = a.encode();
        assert!(raw.insert(bytes.clone()), "重复响应 {a:?}");
        test.messages.clear();
        test.ocg_set_response(&bytes);
        let status = test.process();
        assert!(
            !test.messages.iter().any(|m| m.data[0] as u32 == MSG_RETRY),
            "被拒绝的回答 {a:?}"
        );
        if p.kind != "RockPaperScissors" {
            assert_eq!(status, Status::Continue, "{a:?}");
        } else {
            assert_eq!(status, Status::Awaiting);
            let p2 = actions::prompt(&test, &test.messages.last().unwrap().data).unwrap();
            assert_eq!(p2.seat, 1);
            for other in actions::domain(&test).unwrap() {
                let mut last = test.clone();
                last.ocg_set_response(&other.encode());
                let tie = &other == a;
                assert_eq!(
                    last.process(),
                    if tie {
                        Status::Awaiting
                    } else {
                        Status::Continue
                    }
                );
                if tie {
                    assert_eq!(
                        actions::prompt(&last, &last.messages.last().unwrap().data)
                            .unwrap()
                            .seat,
                        0
                    );
                }
            }
        }
    }
    all
}

#[test]
fn individual_choices() -> Result<()> {
    let env = Environment::load()?;
    let mut d = base(&env);
    let id = d.player[0].list_hand[0];
    d.core.select_options = vec![42, 42, 99];
    verify(
        d.clone(),
        SelectEffectYesNo {
            step: 0,
            playerid: 1,
            pcard: Some(id),
            description: 0,
        },
        2,
    );
    verify(
        d.clone(),
        SelectYesNo {
            step: 0,
            playerid: 0,
            description: 0,
        },
        2,
    );
    verify(
        d.clone(),
        SelectOption {
            step: 0,
            playerid: 1,
        },
        3,
    );
    verify(
        d.clone(),
        AnnounceNumber {
            step: 0,
            playerid: 0,
        },
        3,
    );
    verify(
        d.clone(),
        SelectPosition {
            step: 0,
            playerid: 0,
            positions: 13,
            code: ROTA,
        },
        3,
    );
    verify(
        d.clone(),
        AnnounceRace {
            step: 0,
            playerid: 1,
            count: 2,
            available: 1 | (1 << 41) | (1 << 58),
        },
        3,
    );
    verify(
        d.clone(),
        AnnounceAttribute {
            step: 0,
            playerid: 1,
            count: 1,
            available: ATTRIBUTE_FIRE | ATTRIBUTE_LIGHT,
        },
        2,
    );
    verify(
        d.clone(),
        RockPaperScissors {
            step: 0,
            hand0: 0,
            repeat: true,
        },
        3,
    );
    d.core.select_options = vec![ROTA as u64, OPCODE_ISCODE];
    assert_eq!(
        verify(
            d,
            AnnounceCard {
                step: 0,
                playerid: 1
            },
            1
        ),
        [Answer::DeclareCard(ROTA)]
    );
    Ok(())
}

#[test]
fn commands_use_real_indices_and_both_seats() -> Result<()> {
    let env = Environment::load()?;
    let mut d = base(&env);
    d.core.summonable_cards.clear();
    d.core.spsummonable_cards.clear();
    d.core.repositionable_cards.clear();
    d.core.msetable_cards.clear();
    d.core.ssetable_cards.clear();
    d.core
        .ssetable_cards
        .extend_from_slice(&d.player[0].list_hand[..2]);
    d.core.to_bp = true;
    d.core.to_m2 = true;
    d.core.to_ep = true;
    d.infos.phase = PHASE_MAIN1 as u16;
    for playerid in [0, 1] {
        for flag in [true, false] {
            d.infos.can_shuffle = flag;
            let out = verify(d.clone(), SelectIdleCmd { step: 0, playerid }, 4);
            let ops: Vec<_> = out
                .iter()
                .map(|a| u32::from_le_bytes(a.encode().try_into().unwrap()))
                .collect();
            assert_eq!(ops, [4, 65540, 6, 7]);
        }
    }
    d.core.attackable_cards = vec![d.player[0].list_hand[0]];
    verify(
        d,
        SelectBattleCmd {
            step: 0,
            playerid: 1,
        },
        3,
    );
    let mut ch = trial::ash_window(&env)?.core_snapshot();
    ch.core.units.clear();
    ch.core.subunits.clear();
    let entry = ch.core.select_chains[0].clone();
    ch.core.select_chains.push_back(entry);
    for playerid in [0, 1] {
        for forced in [true, false] {
            let out = verify(
                ch.clone(),
                SelectChain {
                    step: 0,
                    playerid,
                    spe_count: 0,
                    forced,
                },
                if forced { 2 } else { 3 },
            );
            assert_eq!(out.contains(&Answer::Pass), !forced);
        }
    }
    Ok(())
}

#[test]
fn cards_codes_toggles_and_sort() -> Result<()> {
    let env = Environment::load()?;
    let mut d = base(&env);
    let list = d.player[0].list_main[..8].to_vec();
    d.core.select_cards = list.clone();
    verify(
        d.clone(),
        SelectCard {
            step: 0,
            playerid: 1,
            cancelable: false,
            min: 4,
            max: 4,
        },
        70,
    );
    verify(
        d.clone(),
        SelectCard {
            step: 0,
            playerid: 0,
            cancelable: false,
            min: 8,
            max: 8,
        },
        1,
    );
    verify(
        d.clone(),
        SelectCard {
            step: 0,
            playerid: 0,
            cancelable: true,
            min: 8,
            max: 8,
        },
        2,
    );
    d.core.select_cards.truncate(3);
    verify(
        d.clone(),
        SelectCard {
            step: 0,
            playerid: 0,
            cancelable: false,
            min: 0,
            max: 3,
        },
        9,
    );
    d.core.select_cards_codes = vec![(123, 1), (123, 2), (124, 3)];
    verify(
        d.clone(),
        SelectCardCodes {
            step: 0,
            playerid: 1,
            cancelable: false,
            min: 1,
            max: 1,
        },
        3,
    );
    verify(
        d.clone(),
        SelectCardCodes {
            step: 0,
            playerid: 1,
            cancelable: false,
            min: 2,
            max: 2,
        },
        6,
    );
    d.core.unselect_cards = vec![list[4]];
    verify(
        d.clone(),
        SelectUnselectCard {
            step: 0,
            playerid: 1,
            cancelable: true,
            min: 1,
            max: 3,
            finishable: true,
        },
        5,
    );
    for is_chain in [false, true] {
        let options = verify(
            d.clone(),
            SortCard {
                step: 0,
                playerid: 0,
                is_chain,
            },
            7,
        );
        assert!(options.contains(&Answer::Sort(vec![1, 2, 0])));
        assert_eq!(options.iter().filter(|x| x.encode() == [255]).count(), 1);
    }
    for (i, id) in list[..3].iter().enumerate() {
        d.card_mut(*id).release_param = [2, 1, 1][i];
    }
    verify(
        d,
        SelectTributeP {
            step: 0,
            playerid: 0,
            cancelable: false,
            min: 2,
            max: 2,
        },
        4,
    );
    Ok(())
}

#[test]
fn places_and_counter_distribution() -> Result<()> {
    let env = Environment::load()?;
    let d = base(&env);
    for playerid in [0, 1] {
        for disable_field in [false, true] {
            let a = verify(
                d.clone(),
                SelectPlace {
                    step: 0,
                    playerid,
                    count: 2,
                    flag: !(1 | (1 << 17) | (1 << 31)),
                    disable_field,
                },
                6,
            );
            assert!(
                a.iter()
                    .any(|x| x.encode() == [playerid, 4, 0, 1 - playerid, 8, 7])
            );
        }
    }
    let mut w = discard();
    w.field = vec![
        SetupCard::monster(0, 0, VANILLA[1]),
        SetupCard::monster(1, 3, VANILLA[2]),
    ];
    let mut d = env.create_with(&w, Mode::Single)?.core_snapshot();
    d.core.units.clear();
    d.core.subunits.clear();
    for seat in 0..2 {
        let card = d.player[seat].list_mzone[seat * 3].unwrap();
        d.card_mut(card).counters = vec![(1, [(seat + 1) as u16, 0])];
    }
    let a = verify(
        d,
        SelectCounter {
            step: 0,
            countertype: 1,
            count: 2,
            playerid: 0,
            self_: 1,
            oppo: 1,
        },
        2,
    );
    assert_eq!(
        a,
        [Answer::Counters(vec![0, 2]), Answer::Counters(vec![1, 1])]
    );
    Ok(())
}

#[test]
fn sums_use_full_target_and_mandatory_cards() -> Result<()> {
    let env = Environment::load()?;
    let mut d = base(&env);
    let list = d.player[0].list_hand.clone();
    d.core.select_cards = list[..3].to_vec();
    let sum = |acc, min, max| SelectSum {
        step: 0,
        playerid: 1,
        acc,
        min,
        max,
    };
    for (id, v) in list.iter().zip([2, 3, 4]) {
        d.card_mut(*id).sum_param = v;
    }
    let a = verify(d.clone(), sum(5, 0, 0), 3);
    assert!(
        a.iter()
            .all(|a| matches!(a,Answer::Cards{cards,..} if cards.len()==2))
    );
    for (id, v) in list.iter().zip([1, 32768, 32769]) {
        d.card_mut(*id).sum_param = v;
    }
    for (t, count) in [(1, 1), (65537, 2)] {
        let a = verify(d.clone(), sum(t, 1, 2), 1);
        assert!(matches!(&a[0],Answer::Cards{cards,..} if cards.len()==count));
    }
    d.core.must_select_cards = vec![list[3]];
    d.card_mut(list[3]).sum_param = 3 | (5 << 16);
    d.card_mut(list[0]).sum_param = 2;
    d.card_mut(list[1]).sum_param = 4;
    d.card_mut(list[2]).sum_param = 8;
    verify(d.clone(), sum(7, 1, 1), 2);
    verify(d, sum(5, 0, 2), 2);
    Ok(())
}

#[test]
fn sum_pruning_against_real_validator() -> Result<()> {
    use std::collections::BTreeSet;
    let env = Environment::load()?;
    let mut d = base(&env);
    let ids = d.player[0].list_main[..8].to_vec();
    d.core.select_cards = ids[..7].to_vec();
    for (&id, x) in ids
        .iter()
        .zip([2, 3, 3, 6, 4 | (7 << 16), 1 | (5 << 16), 9, 1 | (2 << 16)])
    {
        d.card_mut(id).sum_param = x;
    }
    for fixed in [false, true] {
        d.core.must_select_cards = if fixed { vec![ids[7]] } else { vec![] };
        for (min, max) in [(0, 0), (0, 7), (2, 4)] {
            for acc in 1..=37 {
                let mut start = d.clone();
                start.core.units.push_front(
                    SelectSum {
                        playerid: 1,
                        step: 0,
                        acc,
                        min,
                        max,
                    }
                    .into(),
                );
                assert_eq!(start.process(), Status::Awaiting);
                let got: BTreeSet<_> = actions::domain(&start)?.map(|a| a.encode()).collect();
                let mut want = BTreeSet::new();
                for mask in 0u32..128 {
                    let mut copy = start.clone();
                    let mut bytes = vec![0; 4];
                    bytes.extend(mask.count_ones().to_le_bytes());
                    for bit in 0u32..7 {
                        if mask & (1 << bit) != 0 {
                            bytes.extend(bit.to_le_bytes());
                        }
                    }
                    copy.ocg_set_response(&bytes);
                    if copy.process() == Status::Continue {
                        want.insert(bytes);
                    }
                }
                assert_eq!(got, want, "{fixed} {acc} {min} {max}");
            }
        }
    }
    Ok(())
}

#[test]
fn wide_mandatory_sum() {
    let all = cursor::SumPicks::new(&[], vec![1; 64], 64, 0, 64, true).collect::<Vec<_>>();
    assert_eq!(all, vec![(0..64).collect::<Vec<_>>()]);
    assert_eq!(
        cursor::SumPicks::new(&[], vec![1; 64], 65, 1, 64, false).count(),
        0
    );
}
