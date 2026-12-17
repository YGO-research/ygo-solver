use super::*;

fn zone(s: &str) -> Result<u32> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "hand" | "手牌" | "main" => LOCATION_HAND,
        "field" | "场上" | "terrain" => LOCATION_ONFIELD,
        "mzone" | "monster" | "怪兽区" => LOCATION_MZONE,
        "szone" | "spell" | "魔陷区" => LOCATION_SZONE,
        "grave" | "gy" | "墓地" | "cimetiere" => LOCATION_GRAVE,
        "banished" | "removed" | "除外" | "banni" => LOCATION_REMOVED,
        "extra" | "额外" => LOCATION_EXTRA,
        "deck" | "牌组" => LOCATION_DECK,
        "any" | "all" | "全部" => 0x7f,
        other => return Err(format!("未知区域 {other}").into()),
    })
}

fn code(d: &Duel, s: &str) -> Result<u32> {
    let s = s.trim();
    if s.is_empty() {
        return Err("卡号或卡名不能为空".into());
    }
    if let Ok(n) = s.parse::<u32>() {
        if n == 0 || !d.db.cards.contains_key(&n) {
            return Err(format!("卡库中没有卡号 {n}").into());
        }
        return Ok(canon(d, n));
    }
    let needle = s.to_lowercase();
    let mut exact = BTreeSet::new();
    let mut found = BTreeSet::new();
    for (&n, name) in &d.db.names {
        let name = name.to_lowercase();
        if name == needle {
            exact.insert(canon(d, n));
        }
        if name.contains(&needle) {
            found.insert(canon(d, n));
        }
    }
    if !exact.is_empty() {
        found = exact;
    }
    if found.len() != 1 {
        return Err(format!("卡名 {s} 匹配到 {} 个卡号，请指定编号", found.len()).into());
    }
    Ok(*found.first().expect("一个卡号"))
}

fn card(d: &Duel, s: &str, default: u32) -> Result<CardAt> {
    let (name, loc) = s.rsplit_once('@').map_or((s, None), |(n, l)| (n, Some(l)));
    let (loc, position) = match loc.and_then(|v| v.split_once(':')) {
        None => (loc, 0),
        Some((where_, which)) => (
            Some(where_),
            match which.to_ascii_lowercase().as_str() {
                "fd" => POS_FACEDOWN,
                "up" => POS_FACEUP,
                "atk" => POS_FACEUP_ATTACK,
                "def" => POS_FACEUP_DEFENSE,
                _ => return Err("表示形式应为 fd、up、atk 或 def".into()),
            },
        ),
    };
    Ok(CardAt {
        code: code(d, name)?,
        zones: loc.map(zone).transpose()?.unwrap_or(default),
        position,
    })
}
fn pair(s: &str) -> Result<(&str, &str)> {
    s.split_once(':')
        .ok_or_else(|| format!("缺少冒号后的条件 {s}").into())
}
fn positive<T: std::str::FromStr + Default + PartialEq>(v: &str) -> Result<T> {
    v.trim()
        .parse()
        .ok()
        .filter(|n| *n != T::default())
        .ok_or_else(|| format!("需要正整数，收到 {v}").into())
}
fn attr(s: &str) -> Result<u32> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "light" | "光" => ATTRIBUTE_LIGHT,
        "dark" | "暗" => ATTRIBUTE_DARK,
        "earth" | "地" => ATTRIBUTE_EARTH,
        "water" | "水" => ATTRIBUTE_WATER,
        "fire" | "炎" => ATTRIBUTE_FIRE,
        "wind" | "风" => ATTRIBUTE_WIND,
        "divine" | "神" => ATTRIBUTE_DIVINE,
        _ => return Err(format!("不支持的素材属性 {s}").into()),
    })
}
fn atom(d: &Duel, v: &str) -> Result<Atom> {
    if let Some(n) = v.trim().strip_prefix("oppbanished>=") {
        Ok(Atom::OppBanished(n.trim().parse()?))
    } else {
        Ok(Atom::Card(card(d, v, LOCATION_ONFIELD)?))
    }
}

impl Rules {
    /// 仅对尚未进行回答的新世界调整起手，用户给出的起局和已保存快照不写回。
    pub fn hands(
        env: &crate::Environment,
        state: State,
        seat: u8,
        own: Option<&str>,
        other: Option<&str>,
    ) -> Result<State> {
        if own.is_none() && other.is_none() {
            return Ok(state);
        }
        if seat > 1 || state.depth() != 0 {
            return Err("起手设置需要从未回答过的初始世界开始".into());
        }
        let d = state.engine();
        let mut world = state.checkpoint().world;
        for (index, list) in [(seat, own), (seat ^ 1, other)] {
            let Some(list) = list else { continue };
            let p = &mut world.players[index as usize];
            let cards = list
                .split('|')
                .map(|s| code(d, s))
                .collect::<Result<Vec<_>>>()?;
            if cards.len() > p.opening as usize {
                return Err("指定的卡超过初始手牌数".into());
            }
            // 优先把牌组里的原有副本换到前面。对方手坑允许替换起手占位卡。
            for (i, &want) in cards.iter().enumerate() {
                if let Some(j) = (i..p.main.len()).find(|&j| canon(d, p.main[j]) == want) {
                    p.main.swap(i, j);
                } else if index != seat {
                    p.main[i] = want;
                } else {
                    return Err(format!("我方牌组没有足够的卡号 {want}").into());
                }
            }
        }
        Ok(env.create_with(&world, crate::Mode::Single)?)
    }
    pub fn apply(&mut self, root: &State, key: &str, v: &str) -> Result<()> {
        let d = root.engine();
        let seat = self.player as usize;
        match key {
            "player" => {
                self.player = match v {
                    "0" => 0,
                    "1" => 1,
                    _ => return Err("--player 只接受 0 或 1".into()),
                }
            }
            "opponent" => {
                self.opponent = match v {
                    "all" => Opponent::All,
                    "pass" => Opponent::Pass,
                    "respond" => Opponent::Respond,
                    _ => return Err("--opponent 取 all、pass 或 respond".into()),
                }
            }
            "no-activate" | "opp-no-activate" => {
                let n = seat ^ usize::from(key.starts_with("opp-"));
                let c = card(d, v, LOCATION_ONFIELD)?;
                *self.no_activate[n].entry(c.code).or_default() |= c.zones;
            }
            "no-chain" | "opp-no-chain" => {
                let n = seat ^ usize::from(key.starts_with("opp-"));
                self.no_chain[n].insert(code(d, v)?);
            }
            "no-command" => {
                for name in v.split(',').map(str::trim) {
                    if !matches!(
                        name,
                        "summon"
                            | "special"
                            | "reposition"
                            | "set-monster"
                            | "set-spell"
                            | "activate"
                            | "attack"
                            | "battle"
                            | "main2"
                    ) {
                        return Err(format!("不支持的动作 {name}").into());
                    }
                    self.no_commands.insert(name.to_owned());
                }
            }
            "no-self-negate" => self.no_self_negate = true,
            "negate" => {
                let (name, desc) = v.rsplit_once(':').map_or((v, None), |(n, m)| (n, Some(m)));
                self.negates
                    .insert((code(d, name)?, desc.map(str::parse).transpose()?));
                self.no_self_negate = true;
            }
            "fire" => {
                self.fire_origin = Some(root.depth());
                self.fire.insert(code(d, v)?);
            }
            "fire-open" => self.fire_open = true,
            "fire-at" => {
                self.fire_at = Some(match v {
                    "any" => 0,
                    "first" => 1,
                    _ => positive(v)?,
                })
            }
            "fire-no-chain" => {
                self.fire_no_chain.insert(code(d, v)?);
            }
            "fire-spare" => {
                self.fire_spare.insert(code(d, v)?);
            }
            "mp1-only" => self.mp1_only = true,
            "summon" => {
                let (n, names) = pair(v)?;
                let req = self.summons.entry(positive(n)?).or_default();
                for name in names.split('|') {
                    req.insert(code(d, name)?);
                }
            }
            "summon-min" | "resolve" => {
                let (term, n) = match v.rsplit_once(':') {
                    Some((term, n)) if n.trim().bytes().all(|c| c.is_ascii_digit()) => {
                        (term, positive(n)?)
                    }
                    _ => (v, 1),
                };
                let summon = key == "summon-min";
                let c = card(d, term, if summon { LOCATION_MZONE } else { 0x7f })?;
                if c.position != 0 {
                    return Err(
                        "结算和召唤计数只接受区域，表示形式请在 --target 或 --guard 中指定".into(),
                    );
                }
                if summon && c.zones != LOCATION_MZONE {
                    return Err("--summon-min 只计怪兽的召唤".into());
                }
                self.counts.push(Count {
                    card: c,
                    min: n,
                    summon,
                });
            }
            "material" => {
                let (c, attrs) = pair(v)?;
                let mut mask = 0;
                for name in attrs.split(',') {
                    mask |= attr(name)?;
                }
                self.materials.push((code(d, c)?, mask));
            }
            "guard" => {
                let (n, cond) = pair(v)?;
                let any = cond
                    .split('|')
                    .map(|cl| {
                        cl.split('+')
                            .map(|v| atom(d, v))
                            .collect::<Result<Vec<_>>>()
                    })
                    .collect::<Result<Vec<_>>>()?;
                let start = n.trim().parse()?;
                if let Some(guard) = self.guard.iter_mut().find(|g| g.start == start) {
                    guard.any.extend(any);
                } else {
                    self.guard.push(Guard { start, any });
                }
            }
            "guard-keep" => {
                self.guard_keep.insert(code(d, v)?);
            }
            "guard-off" => {
                self.guard_off = Some(
                    v.strip_prefix("opphand<=")
                        .ok_or("--guard-off 使用 opphand<=N")?
                        .parse()?,
                )
            }
            "max-summons" => self.max_summons = Some(v.parse()?),
            "max-actions" => self.max_actions = Some(v.parse()?),
            "max-decisions" => self.max_decisions = Some(v.parse()?),
            "depth-basis" => {
                self.original_depth = match v {
                    "original" => true,
                    "effective" => false,
                    _ => return Err("--depth-basis 取 original 或 effective".into()),
                }
            }
            "max-subsets" => self.max_subsets = Some(positive(v)?),
            "max-width" => self.max_width = Some(positive(v)?),
            "equivalence" => {
                self.extended_equivalence = match v {
                    "base" => false,
                    "extended" => true,
                    _ => return Err("--equivalence 取 base 或 extended".into()),
                };
                if self.extended_equivalence {
                    self.local_choices = true;
                }
            }
            "dedup-by-code" => {
                self.dedup_by_code = true;
                self.local_choices = true;
            }
            "copies" => {
                self.local_choices = true;
                self.dedup_by_code = match v {
                    "all" | "instance" => false,
                    "code" | "auto" => true,
                    _ => return Err("--copies 取 all、auto 或 code".into()),
                }
            }
            "canonical-zones" => {
                self.canonical_zones = true;
                self.local_choices = true;
            }
            "early-zones" => {
                self.early_zones = true;
                self.local_choices = true;
            }
            "late-zones" => self.early_zones = false,
            "sort-field" => self.sort_field = true,
            "commute" => {
                self.commute = true;
                self.local_choices = true;
            }
            "dominance" => self.dominance = true,
            "unordered" => {
                self.unordered = 0;
                for name in v.split(',') {
                    let all = LOCATION_HAND | LOCATION_EXTRA | LOCATION_GRAVE | LOCATION_REMOVED;
                    let mask = match name.trim() {
                        "all" => all,
                        "none" => 0,
                        other => zone(other)?,
                    };
                    if mask & !all != 0 {
                        return Err(
                            "--unordered 允许 hand、extra、grave、banished、all 或 none".into()
                        );
                    }
                    self.unordered |= mask;
                }
            }
            "positions" => {
                self.local_choices = true;
                self.positions = match v {
                    "all" => Positions::All,
                    "auto" => Positions::Auto,
                    "atk" => Positions::Atk,
                    "def" => Positions::Def,
                    "first" => Positions::First,
                    _ => return Err("--positions 取 all、auto、atk、def 或 first".into()),
                }
            }
            "materials" => {
                self.material_order = match v {
                    "menu" | "all" => Materials::Menu,
                    "sets" => Materials::Sets,
                    "combinations" => {
                        self.local_choices = true;
                        Materials::Combinations
                    }
                    "ordered" => Materials::Ordered,
                    _ => return Err("--materials 取 menu、sets、combinations 或 ordered".into()),
                }
            }
            "compact-sort" => self.compact_sort = true,
            "elide-forced" => self.elide_forced = true,
            "novelty" => self.novelty = Some(v.parse()?),
            "novelty-width" => {
                self.novelty_width = match v {
                    "1" => 1,
                    "2" => 2,
                    _ => return Err("新颖性宽度只接受 1 或 2".into()),
                }
            }
            "burn-limit" => self.burn_limit = Some(v.parse()?),
            "burn-slack" => self.burn_slack = v.parse()?,
            "assign" => {
                for c in v.split('|') {
                    self.assign.insert(code(d, c)?);
                }
            }
            "watch" => {
                self.watch.insert(code(d, v)?);
            }
            "target" => self.target.push(card(d, v, LOCATION_MZONE)?),
            "target-exact" => self.target_exact = true,
            "optimize" => {
                self.optimize = true;
                self.dominance = true;
            }
            _ => return Err(format!("未知搜索约定 {key}").into()),
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.player > 1 {
            return Err("席位超出范围".into());
        }
        if self.guard.is_empty() && (!self.guard_keep.is_empty() || self.guard_off.is_some()) {
            return Err("请同时指定 --guard".into());
        }
        if self.fire.is_empty()
            && (self.fire_open
                || self.fire_at.is_some()
                || !self.fire_spare.is_empty()
                || !self.fire_no_chain.is_empty())
        {
            return Err("指定响应窗口、后续禁连锁或可舍弃目标需要 --fire".into());
        }
        if self.novelty.is_none() && self.novelty_width > 0 {
            return Err("--novelty-width 需要 --novelty".into());
        }
        if self.target_exact && self.target.is_empty() {
            return Err("--target-exact 需要 --target".into());
        }
        if self.burn_slack > 0 && self.burn_limit.is_none() && !self.optimize {
            return Err("--burn-slack 需要 --burn-limit 或 --optimize".into());
        }
        if !self.fire.is_empty() && self.opponent != Opponent::All {
            return Err("--fire 不能与 --opponent pass 或 respond 同用".into());
        }
        if self
            .fire
            .iter()
            .any(|n| self.no_chain[1 - self.player as usize].contains(n))
        {
            return Err("同一卡不能同时要求对方发动和禁止其连锁".into());
        }
        Ok(())
    }
}
