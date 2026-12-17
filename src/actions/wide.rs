//! 搜索和交互共用候选生成器。大菜单的游标保留组合本身、余量或选和前缀栈。
//! 预算耗尽不等于候选耗尽，尤其不能拿一页的一条记录判定唯一解。
use super::*;

#[derive(Serialize, Deserialize)]
pub(crate) struct Wide {
    first: Option<Answer>,
    body: Body,
}
#[derive(Serialize, Deserialize)]
enum Body {
    Cards(Picks),
    Codes(Picks),
    Tribute(Picks, i32),
    Place(Picks, Vec<Zone>),
    Counter(Allocation),
    Sum {
        picks: SumPicks,
        fixed: Vec<i32>,
        target: i32,
        at_least: bool,
    },
    Sort(Picks),
    Mask(Picks, Vec<u64>, bool),
    Declaration(usize),
}
pub(crate) enum Draw {
    Answer(Answer),
    Exhausted,
    Pending,
}

impl Wide {
    /// 封锁多个格位时，内核的两个消费者都只读取最终掩码。
    /// 搜索可直接枚举组合，交互入口继续暴露全部原始排列。
    pub(crate) fn place_sets(&mut self, d: &Duel) -> Option<Vec<Zone>> {
        let Body::Place(picks, zones) = &mut self.body else {
            return None;
        };
        let Some(Unit::SelectPlace(q)) = d.core.units.front() else {
            return None;
        };
        if !q.disable_field || q.count < 2 {
            return None;
        }
        let n = q.count as usize;
        *picks = Picks::new(zones.len(), n, n, false);
        Some(zones.clone())
    }

    pub(crate) fn new(d: &Duel) -> Result<Option<Self>> {
        use Unit::*;
        let c = &d.core;
        let n = c.select_cards.len();
        let mut first = None;
        let mut cancel = |enabled: bool| first = enabled.then_some(Answer::CancelOrFinish);
        let body = match pending(d)? {
            SelectCard(q) => {
                cancel(q.cancelable || q.min == 0);
                Body::Cards(Picks::new(n, q.min as usize, q.max as usize, false))
            }
            SelectCardCodes(q) => {
                cancel(q.cancelable || q.min == 0);
                Body::Codes(Picks::new(
                    c.select_cards_codes.len(),
                    q.min as usize,
                    q.max as usize,
                    true,
                ))
            }
            SelectTributeP(q) => {
                cancel(q.cancelable || q.min == 0);
                Body::Tribute(Picks::new(n, 0, q.max as usize, false), q.min as i32)
            }
            SelectPlace(q) => {
                let zones: Vec<_> = (0u8..32)
                    .filter(|&i| (q.flag & (1u32 << i)) == 0 && i % 16 != 7)
                    .map(|i| Zone {
                        seat: q.playerid ^ (i / 16),
                        location: if i % 16 < 8 {
                            LOCATION_MZONE
                        } else {
                            LOCATION_SZONE
                        } as u8,
                        sequence: i % 8,
                    })
                    .collect();
                let count = q.count as usize;
                Body::Place(Picks::new(zones.len(), count, count, true), zones)
            }
            SelectCounter(q) => {
                let caps = c
                    .select_cards
                    .iter()
                    .map(|id| {
                        u16::try_from(id.get_counter(d, q.countertype))
                            .map_err(|_| "计数物容量越界".to_string())
                    })
                    .collect::<Result<Vec<_>>>()?;
                if caps.iter().any(|&x| x.min(q.count) > i16::MAX as u16) {
                    return Err("计数物分配超出内核有符号表示".into());
                }
                Body::Counter(Allocation::new(caps, q.count))
            }
            SelectSum(q) => {
                let at_least = q.max == 0;
                let (min, max) = if at_least {
                    (0, n)
                } else {
                    if q.min < 0 || q.max < q.min {
                        return Err("选和张数边界非法".into());
                    }
                    (q.min as usize, q.max as usize)
                };
                let fixed: Vec<_> = c
                    .must_select_cards
                    .iter()
                    .map(|&id| d.card(id).sum_param as i32)
                    .collect();
                let params = c
                    .select_cards
                    .iter()
                    .map(|&id| d.card(id).sum_param as i32)
                    .collect();
                let picks = SumPicks::new(&fixed, params, q.acc, min, max, at_least);
                Body::Sum {
                    picks,
                    fixed,
                    target: q.acc,
                    at_least,
                }
            }
            SortCard(_) => {
                if n > 128 {
                    return Err("排序超出内核有符号下标范围".into());
                }
                first = Some(Answer::CancelSort);
                Body::Sort(Picks::new(n, n, n, true))
            }
            AnnounceRace(q) => Self::mask(q.available, q.count, true),
            AnnounceAttribute(q) => Self::mask(q.available as u64, q.count, false),
            AnnounceCard(_) => Body::Declaration(0),
            _ => return Ok(None),
        };
        Ok(Some(Self { first, body }))
    }

    fn mask(mask: u64, count: u8, race: bool) -> Body {
        let bits: Vec<_> = (0..64)
            .map(|b| 1u64 << b)
            .filter(|b| b & mask != 0)
            .collect();
        Body::Mask(
            Picks::new(bits.len(), count as usize, count as usize, false),
            bits,
            race,
        )
    }

    pub(crate) fn pull(&mut self, d: &Duel, fuel: &mut usize) -> Draw {
        if let Some(a) = self.first.take() {
            return Draw::Answer(a);
        }
        let c = &d.core;
        let ids = &c.select_cards;
        macro_rules! take {
            ($g:expr) => {
                match $g.next() {
                    Some(v) => v,
                    None => return Draw::Exhausted,
                }
            };
        }
        while *fuel > 0 {
            *fuel -= 1;
            let a = match &mut self.body {
                Body::Cards(p) => cards(d, take!(p)),
                Body::Codes(p) => {
                    let v = take!(p);
                    Answer::Codes {
                        codes: v.iter().map(|&i| c.select_cards_codes[i].0).collect(),
                        indices: v.into_iter().map(|i| i as u32).collect(),
                    }
                }
                Body::Tribute(p, min) => {
                    let v = take!(p);
                    if v.iter()
                        .map(|&i| d.card(ids[i]).release_param as i32)
                        .sum::<i32>()
                        < *min
                    {
                        continue;
                    }
                    cards(d, v)
                }
                Body::Place(p, zones) => {
                    Answer::Places(take!(p).into_iter().map(|i| zones[i]).collect())
                }
                Body::Counter(a) => Answer::Counters(take!(a)),
                Body::Sum {
                    picks,
                    fixed,
                    target,
                    at_least,
                } => {
                    let Some(v) = picks.limited(fuel) else {
                        return if picks.finished() {
                            Draw::Exhausted
                        } else {
                            Draw::Pending
                        };
                    };
                    let mut chosen: Vec<_> = v.iter().map(|&i| ids[i]).collect();
                    chosen.sort_unstable();
                    let mut values = fixed.clone();
                    values.extend(chosen.iter().map(|&id| d.card(id).sum_param as i32));
                    if !sum_ok(&values, *target, *at_least) {
                        continue;
                    }
                    cards(d, v)
                }
                Body::Sort(p) => {
                    let order = take!(p);
                    let mut slots = vec![0; order.len()];
                    for (slot, i) in order.into_iter().enumerate() {
                        slots[i] = slot as u8;
                    }
                    Answer::Sort(slots)
                }
                Body::Mask(p, bits, race) => {
                    let v = take!(p).into_iter().fold(0, |m, i| m | bits[i]);
                    if *race {
                        Answer::Race(v)
                    } else {
                        Answer::Attribute(v as u32)
                    }
                }
                Body::Declaration(pos) => {
                    let Some(&code) = d.db.order.get(*pos) else {
                        return Draw::Exhausted;
                    };
                    *pos += 1;
                    if code == 0 || !is_declarable(&d.read_card(code), &c.select_options) {
                        continue;
                    }
                    Answer::DeclareCard(code)
                }
            };
            return Draw::Answer(a);
        }
        Draw::Pending
    }

    pub(crate) fn iter(mut self, d: &Duel) -> impl Iterator<Item = Answer> + '_ {
        std::iter::from_fn(move || {
            loop {
                let mut fuel = usize::MAX;
                match self.pull(d, &mut fuel) {
                    Draw::Answer(a) => return Some(a),
                    Draw::Exhausted => return None,
                    Draw::Pending => {}
                }
            }
        })
    }
}
