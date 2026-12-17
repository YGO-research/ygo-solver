use crate::{
    fixtures::*,
    trial::{activate, choose},
    *,
};
use ygo_core::constants::*;

#[test]
fn ash_forks() -> Result<()> {
    let env = Environment::load()?;
    let mut s = env.create(&ash())?;
    assert_eq!(
        s.board().codes(0, LOCATION_HAND),
        ash().players[0].main[..5]
    );
    assert_eq!(
        s.board().codes(0, LOCATION_DECK),
        ash().players[0].main[5..]
    );
    activate(&mut s, ROTA)?;
    assert_eq!(s.actions()?.count(), 2);
    assert_eq!(s.prompt().unwrap().seat, 1);
    let witness = s.checkpoint();
    let pass = choose(&s, |a| matches!(a, Answer::Pass))?;
    let fire = choose(
        &s,
        |a| matches!(a,Answer::Chain{source,..} if source.code==ASH),
    )?;
    let mut allowed = s.snapshot();
    allowed.step(&pass)?;
    assert_eq!(allowed.actions()?.count(), 2);
    assert!(allowed.prompt().unwrap().in_effect);
    let mut negated = s.snapshot();
    negated.step(&fire)?;
    assert_eq!(s.checkpoint(), witness);
    assert!(negated.board().codes(1, LOCATION_GRAVE).contains(&ASH));
    assert!(negated.board().codes(0, LOCATION_GRAVE).contains(&ROTA));
    assert!(
        TARGETS
            .iter()
            .all(|id| negated.board().codes(0, LOCATION_DECK).contains(id))
    );
    for &target in &TARGETS {
        let a = choose(
            &allowed,
            |a| matches!(a,Answer::Cards{cards,..} if cards.len()==1 && cards[0].code==target),
        )?;
        let mut next = allowed.clone();
        next.step(&a)?;
        assert!(next.board().codes(0, LOCATION_HAND).contains(&target));
        assert!(next.board().codes(1, LOCATION_HAND).contains(&ASH));
        let cp = next.checkpoint();
        assert_eq!(cp, env.restore(&cp)?.checkpoint());
        for i in 0..=next.depth() {
            let mut partial = env.restore_prefix(&cp, i)?;
            for f in &cp.frames[i..] {
                let choice = choose(&partial, |a| a == &f.answer)?;
                partial.step_one(&choice)?;
            }
            assert_eq!(cp, partial.checkpoint());
        }
    }
    assert_eq!(s.checkpoint(), witness);
    Ok(())
}

#[test]
fn discard_limit() -> Result<()> {
    let env = Environment::load()?;
    let root = env.create(&discard())?;
    assert_eq!(root.actions()?.count(), 7);
    let mut gone = std::collections::BTreeSet::new();
    for a in root.actions()? {
        let mut child = root.snapshot();
        child.step(&a)?;
        assert_eq!(child.stop(), &Stop::TurnEnd { turn: 1, player: 0 });
        let b = child.board();
        assert_eq!(b.codes(0, LOCATION_HAND).len(), 6);
        assert_eq!(b.codes(1, LOCATION_HAND).len(), 7);
        gone.insert(b.codes(0, LOCATION_GRAVE)[0]);
        assert_eq!(
            child.checkpoint(),
            env.restore(&child.checkpoint())?.checkpoint()
        );
    }
    assert_eq!(gone.len(), 7);
    Ok(())
}

#[test]
fn gunkan_choice() -> Result<()> {
    let env = Environment::load()?;
    let mut s = env.create(&gunkan())?;
    activate(&mut s, GUNKAN)?;
    activate(&mut s, GUNKAN)?;
    assert_eq!(s.prompt().unwrap().seat, 1);
    assert_eq!(s.actions()?.count(), 3);
    let cp = s.checkpoint();
    let mut path_count = 0;
    let has_event = |msg| {
        cp.frames.iter().any(|f| {
            let mut events = &f.events[..];
            while !events.is_empty() {
                let n = u32::from_le_bytes(events[..4].try_into().unwrap()) as usize;
                if events[4] as u32 == msg {
                    return true;
                }
                events = &events[n + 4..];
            }
            false
        })
    };
    assert!(has_event(MSG_SHUFFLE_HAND));
    assert!(has_event(MSG_SHUFFLE_EXTRA));
    for a in s.actions()? {
        let mut t = s.snapshot();
        t.step(&a)?;
        let Answer::Codes { codes, .. } = a.answer() else {
            panic!("应为卡号选择")
        };
        match codes[0] {
            61027400 => {
                assert_eq!(t.actions()?.count(), 2);
                let mut copies = std::collections::BTreeSet::new();
                for choice in t.actions()? {
                    let mut after = t.clone();
                    after.step(&choice)?;
                    let card = after
                        .board()
                        .cards
                        .into_iter()
                        .find(|c| c.location as u32 == LOCATION_HAND && c.code == 61027400)
                        .unwrap();
                    copies.insert(card.id);
                    env.restore(&after.checkpoint())?;
                    path_count += 1;
                }
                assert_eq!(copies.len(), 2);
            }
            42377643 => {
                assert!(t.board().codes(0, LOCATION_HAND).contains(&42377643));
                assert_eq!(t.prompt().unwrap().kind, "SelectIdleCmd");
                path_count += 1;
            }
            78362751 => {
                assert!(t.board().codes(0, LOCATION_DECK).contains(&GUNKAN));
                assert!(!t.board().codes(0, LOCATION_SZONE).contains(&GUNKAN));
                path_count += 1;
            }
            _ => panic!("对手不可能选择这个编号"),
        }
        assert_eq!(env.restore(&t.checkpoint())?.checkpoint(), t.checkpoint());
    }
    assert_eq!(path_count, 4);
    assert_eq!(s.checkpoint(), cp);
    Ok(())
}
#[test]
fn flames_choice() -> Result<()> {
    let env = Environment::load()?;
    for lp in [4000, 1000] {
        let mut s = env.create(&flames(lp))?;
        activate(&mut s, FLAMES)?;
        if lp == 4000 {
            let p = s.prompt().unwrap();
            assert_eq!((p.seat, p.sum_target), (1, Some(5000)));
            assert_eq!(s.actions()?.count(), 3);
            for choice in s.actions()? {
                let mut after = s.clone();
                after.step(&choice)?;
                assert_eq!(after.board().codes(1, LOCATION_MZONE).len(), 1);
                env.restore(&after.checkpoint())?;
            }
        } else {
            let cp = s.checkpoint();
            assert!(matches!(s.stop(), Stop::TurnEnd { .. }));
            assert!(s.board().codes(1, LOCATION_MZONE).is_empty());
            let i = cp
                .frames
                .iter()
                .position(|x| x.prompt.sum_target == Some(8000))
                .unwrap();
            let before = env.restore_prefix(&cp, i)?;
            assert_eq!(before.prompt().unwrap().seat, 1);
            assert_eq!(before.actions()?.count(), 1);
            assert!(matches!(before.action(0)?.answer(),Answer::Cards{cards,..} if cards.len()==3));
        }
    }
    Ok(())
}

#[test]
fn auto_tree_preserves_branches_and_stops_at_turn_end() -> Result<()> {
    let env = Environment::load()?;
    let root = trial::ash_window(&env)?;
    let tree = trial::small_tree(&root, Mode::default(), 200)?;
    assert_eq!(
        (
            tree.branches,
            tree.raw_edges,
            tree.explicit_edges,
            tree.leaves.len()
        ),
        (8, 143, 30, 23)
    );
    let mut fields = std::collections::BTreeSet::new();
    for t in &tree.leaves {
        assert_eq!(t.stop, Stop::TurnEnd { turn: 1, player: 0 });
        let key: Vec<_> = t
            .board
            .cards
            .iter()
            .filter(|c| c.location as u32 != LOCATION_DECK)
            .map(|c| (c.controller, c.location, c.sequence, c.code, c.position))
            .collect();
        fields.insert(key);
    }
    assert_eq!(fields.len(), 23);
    assert!(trial::small_tree(&root, Mode::default(), 142).is_err());
    assert!(trial::small_tree(&root, Mode::Auto { max_forced: 0 }, 1000).is_err());
    let routes = trial::ash_routes(&root)?;
    for (_, cp) in routes {
        let buf = serde_json::to_vec(&cp).unwrap();
        let decoded: Checkpoint = serde_json::from_slice(&buf).unwrap();
        assert_eq!(env.restore(&decoded)?.checkpoint(), cp);
        assert!(tree.leaves.contains(&cp));
    }
    Ok(())
}

#[test]
fn paused_inside_forced_segment_and_stale_choices() -> Result<()> {
    let env = Environment::load()?;
    let s = trial::ash_window(&env)?;
    let a = choose(&s, |a| matches!(a, Answer::Chain { .. }))?;
    let mut cut = s.snapshot();
    cut.step_with(&a, Mode::Auto { max_forced: 1 })?;
    assert_eq!(cut.stop(), &Stop::Paused);
    let witness = cut.checkpoint();
    assert!(cut.step(&a).is_err());
    assert_eq!(cut.checkpoint(), witness);
    let mut resumed = env.restore(&witness)?;
    resumed.settle(Mode::default())?;
    let mut direct = s.snapshot();
    direct.step(&a)?;
    assert_eq!(resumed.checkpoint(), direct.checkpoint());
    let mut other = trial::ash_window(&env)?;
    assert!(other.step(&a).is_err());
    let mut tamper = witness.clone();
    tamper.world.seed[3] ^= 1;
    assert!(env.restore(&tamper).is_err());
    let mut tamper = witness.clone();
    tamper.frames[0].response[0] ^= 1;
    assert!(env.restore(&tamper).is_err());
    let mut tamper = witness;
    tamper.frames[1].events.push(0);
    assert!(env.restore(&tamper).is_err());
    Ok(())
}

#[test]
fn known_rng_and_rule_shuffle() -> Result<()> {
    let env = Environment::load()?;
    let s = env.create_with(&discard(), Mode::Single)?;
    let mut d = s.core_snapshot();
    d.random = ygo_core::duel::Xoshiro256::new(SEED);
    let mut other = d.clone();
    let before = d.player[0].list_hand.clone();
    d.shuffle(0, LOCATION_HAND as u8);
    assert_eq!(
        d.player[0].list_hand,
        [5, 1, 2, 3, 4, 6, 0].map(|i| before[i])
    );
    assert_eq!(d.get_next_integer(1, 6), 5);
    assert_eq!(other.get_next_integer(1, 6), 1);
    assert_eq!(other.player[0].list_hand, before);
    Ok(())
}

#[test]
fn reject_invalid_world_and_distinguish_win() -> Result<()> {
    let env = Environment::load()?;
    let mut w = ash();
    w.seed = [0; 4];
    assert!(env.create(&w).is_err());
    let mut w = ash();
    w.flags |= DUEL_SIMPLE_AI;
    assert!(env.create(&w).is_err());
    let mut w = ash();
    w.players[0].main[0] = 0;
    assert!(env.create(&w).is_err());
    let mut w = flames(4000);
    w.field.push(w.field[0]);
    assert!(env.create(&w).is_err());
    let mut w = discard();
    w.flags |= DUEL_1ST_TURN_DRAW;
    w.players[0].main.truncate(7);
    let s = env.create(&w)?;
    assert!(matches!(s.stop(), Stop::Win { player: 1, .. }));
    assert_eq!(s.actions()?.count(), 0);
    assert_eq!(env.restore(&s.checkpoint())?.checkpoint(), s.checkpoint());
    Ok(())
}

#[test]
fn opponent_on_board_changes_sum_at_resolution() -> Result<()> {
    let env = Environment::load()?;
    let w = life_change();
    let mut first = env.create(&w)?;
    activate(&mut first, FLAMES)?;
    assert_eq!(first.prompt().unwrap().seat, 1);
    let mut pass = first.clone();
    pass.step(&choose(&first, |x| matches!(x, Answer::Pass))?)?;
    assert_eq!(pass.prompt().unwrap().sum_target, Some(2000));
    let mut respond = first.snapshot();
    activate(&mut respond, 39526584)?;
    let cp = respond.checkpoint();
    assert_eq!(cp.board.life[0], 10000);
    assert_eq!(cp.board.codes(1, LOCATION_MZONE).len(), 3);
    assert!(cp.frames.iter().all(|f| f.prompt.sum_target.is_none()));
    assert_eq!(env.restore(&cp)?.checkpoint(), cp);
    Ok(())
}

#[test]
fn counter_ash_in_chain() -> Result<()> {
    let env = Environment::load()?;
    let w = counter_ash();
    let mut s = env.create(&w)?;
    activate(&mut s, ROTA)?;
    activate(&mut s, ASH)?;
    let p = s.prompt().unwrap();
    assert_eq!((p.seat, p.kind.as_str()), (0, "SelectChain"));
    let mut counter = s.clone();
    let a = choose(
        &counter,
        |a| matches!(a,Answer::Chain{source,..} if source.code==24224830),
    )?;
    counter.step(&a)?;
    let slot = choose(
        &counter,
        |a| matches!(a,Answer::Places(z) if z.len()==1 && z[0].sequence==0),
    )?;
    counter.step(&slot)?;
    assert!(counter.board().codes(1, LOCATION_REMOVED).contains(&ASH));
    assert_eq!(counter.prompt().unwrap().kind, "SelectCard");
    assert_eq!(counter.actions()?.count(), 2);
    env.restore(&counter.checkpoint())?;
    assert!(s.board().codes(1, LOCATION_GRAVE).contains(&ASH));
    Ok(())
}

#[test]
fn real_fusion_prompts() -> Result<()> {
    let env = Environment::load()?;
    let mut s = env.create(&fusion())?;
    activate(&mut s, 24094653)?;
    assert_eq!(s.prompt().unwrap().kind, "SelectPlace");
    assert_eq!(s.actions()?.count(), 7);
    let cp = s.checkpoint();
    let toggles: Vec<_> = cp
        .frames
        .iter()
        .enumerate()
        .filter(|(_, f)| matches!(f.answer, Answer::Toggle { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(toggles.len(), 2);
    let start = env.restore_prefix(&cp, toggles[0])?;
    assert_eq!(start.actions()?.count(), 1);
    assert_eq!(start.prompt_answers()?.count(), 3);
    let last = env.restore_prefix(&cp, toggles[1])?;
    assert_eq!(last.prompt_answers()?.count(), 2);
    assert_eq!(last.actions()?.count(), 1);
    // “返回”确实回到单一的强制融合目标。两个素材点击顺序到达同一个落点询问。
    for first in start.prompt_answers()? {
        let mut alt = start.snapshot();
        alt.step_one(&first)?;
        if matches!(first.answer(), Answer::CancelOrFinish) {
            let back = env.restore_prefix(&cp, toggles[0] - 1)?;
            assert_eq!(alt.prompt(), back.prompt());
            assert_eq!(alt.board(), back.board());
            assert_eq!(alt.actions()?.count(), 1);
            continue;
        }
        let second = alt
            .prompt_answers()?
            .find(|a| matches!(a.answer(), Answer::Toggle { remove: false, .. }))
            .unwrap();
        alt.step_one(&second)?;
        assert_eq!(alt.prompt(), s.prompt());
        assert_eq!(alt.board(), s.board());
        assert_eq!(alt.latest().unwrap().events, s.latest().unwrap().events);
        env.restore(&alt.checkpoint())?;
    }
    // 落点和表示是实质选择，七个区域、两种表示全部保留。
    for place in s.actions()? {
        let mut pos = s.clone();
        pos.step(&place)?;
        assert_eq!(pos.actions()?.count(), 2);
        for side in pos.actions()? {
            let mut after = pos.clone();
            after.step(&side)?;
            assert!(after.board().codes(0, LOCATION_MZONE).contains(&35809262));
            let grave = after.board().codes(0, LOCATION_GRAVE);
            assert!(grave.contains(&21844576) && grave.contains(&58932615));
            env.restore(&after.checkpoint())?;
        }
    }
    Ok(())
}

#[test]
fn fusion_choices_are_not_mistaken_for_unique() -> Result<()> {
    let env = Environment::load()?;
    let mut w = fusion();
    w.players[0].main[3] = 21844576;
    let mut s = env.create(&w)?;
    activate(&mut s, 24094653)?;
    assert_eq!(s.prompt().unwrap().kind, "SelectUnselectCard");
    assert_eq!(
        s.actions()?
            .filter(|a| matches!(a.answer(), Answer::Toggle { .. }))
            .count(),
        3
    );
    let material = choose(
        &s,
        |a| matches!(a,Answer::Toggle{card,..} if card.code==21844576),
    )?;
    s.step(&material)?;
    assert_eq!(s.actions()?.count(), 2);
    let mut two = fusion();
    two.players[0].extra.push(35809262);
    let mut s = env.create(&two)?;
    activate(&mut s, 24094653)?;
    assert_eq!(s.prompt().unwrap().kind, "SelectCard");
    assert_eq!(s.actions()?.count(), 2);
    let target = s.action(0)?;
    s.step(&target)?;
    let back = choose(&s, |x| matches!(x, Answer::CancelOrFinish))?;
    s.step(&back)?;
    assert_eq!(s.prompt().unwrap().kind, "SelectCard");
    assert_eq!(s.actions()?.count(), 2);
    Ok(())
}

#[test]
fn live_hand_and_set_interruptions() -> Result<()> {
    let env = Environment::load()?;
    let mut s = env.create(&opponent())?;
    activate(&mut s, ROTA)?;
    assert_eq!(s.prompt().unwrap().seat, 1);
    let choices: Vec<_> = s.actions()?.map(|a| a.answer().clone()).collect();
    assert_eq!(choices.len(), 3, "{choices:?}");
    assert!(choices.contains(&Answer::Pass));
    let trap = choose(
        &s,
        |a| matches!(a,Answer::Chain{source,..} if source.code==41420027),
    )?;
    let ash = choose(
        &s,
        |a| matches!(a,Answer::Chain{source,..} if source.code==ASH),
    )?;
    let mut paid = s.clone();
    paid.step(&trap)?;
    assert_eq!(paid.board().life[1], 4000);
    assert!(paid.board().codes(1, LOCATION_HAND).contains(&ASH));
    let mut hand = s.clone();
    hand.step(&ash)?;
    assert_eq!(hand.board().life[1], 8000);
    assert!(hand.board().codes(1, LOCATION_SZONE).contains(&41420027));
    assert!(hand.board().codes(1, LOCATION_GRAVE).contains(&ASH));
    assert_eq!(s.board().life[1], 8000);
    env.restore(&paid.checkpoint())?;
    env.restore(&hand.checkpoint())?;
    Ok(())
}
