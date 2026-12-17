mod catalog;
use std::{fs, path::Path};

// 区域类别、具体列号和牌堆顺序是三个独立的问题。只对白名单形式剥离
// “是否在主怪兽区”的条件；复杂表达式保留具体位置依赖。
fn sensitivity_bits(script: &str) -> u8 {
    let mut bits = 0;
    for line in script
        .lines()
        .map(|l| l.split("//").next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
    {
        let code = line.to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|x| code.contains(x));
        let only_region = has(&["get_sequence(", "get_previous_sequence("])
            && code.matches("sequence(").count() == 1
            && [") < 5", ") > 4", ") >= 5", ") <= 4"]
                .iter()
                .any(|s| code.ends_with(s));
        let deck_move =
            has(&["move_sequence("]) && has(&["seq_decktop", "seq_deckbottom", "seq_deckshuffle"]);
        if only_region {
            bits |= 8;
        }
        if has(&[
            "column",
            "swap_sequence",
            "get_field_card",
            "select_disable_field",
            "select_field_zone",
            "disable_field",
            "force_mzone",
            "force_szone",
            "check_location",
            "set_zone",
            "get_pzone",
            "get_zone",
            "triggering_sequence",
            "get_column",
            "use_extra_szone",
        ]) || (!only_region && !deck_move && has(&["sequence"]))
        {
            bits |= 1;
        }
        if (!only_region
            && has(&[
                "sequence",
                "shuffle_hand",
                "shuffle_extra",
                "sort_deck",
                "get_field_card",
                "confirm_decktop",
                "get_location_card",
                "reverse_deck",
            ]))
            || deck_move
        {
            bits |= 2;
        }
        if has(&[
            "copy_effect",
            "replace_effect",
            "load_card_script",
            "recreate",
            "card::set_code",
            "change_code",
        ]) {
            bits |= 4;
        }
        if has(&["get_linked", "get_link_marker"]) {
            bits |= 16;
        }
        if has(&[
            "get_location_count_from_ex",
            "get_mzone_count",
            "use_extra_mzone",
        ]) {
            bits |= 32;
        }
    }
    bits
}

// 顺序偏好分开记录。洗手、洗额外与操作主牌组互不推导；
// 读下标但不能确定所属区域的脚本同时保护两种排列。
fn pile_bits(script: &str) -> u8 {
    let mut bits = 0;
    for line in script.lines() {
        let code = line
            .split("//")
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|s| code.contains(s));
        if has(&["shuffle_hand", "list_hand", "random_select_hand"]) {
            bits |= 1;
        }
        if has(&["shuffle_extra", "list_extra"]) {
            bits |= 2;
        }
        let deck_move = has(&["move_sequence("])
            && has(&["seq_decktop", "seq_deckbottom", "seq_deckshuffle"])
            && code.matches("sequence(").count() == 1;
        if has(&["sequence", "get_field_card", "get_location_card"])
            && !deck_move
            && sensitivity_bits(&code) & 2 != 0
        {
            bits |= 3;
        }
    }
    bits
}

fn prepare_catalog(out: &Path) {
    println!("cargo:rerun-if-env-changed=YGO_ROOT");
    let dir = catalog::card_dir();
    println!("cargo:rerun-if-changed={}", dir.display());
    println!("cargo:rerun-if-changed=catalog.rs");
    println!("cargo:rustc-env=YGO_PACKED_DIR={}", dir.display());
    let dest = out.join("cards.bin");
    let Ok(db) = ygo_core::carddb::CardDb::load(&dir) else {
        fs::write(dest, []).unwrap();
        return;
    };
    let mut bytes = Vec::with_capacity(db.order.len() * 96);
    bytes.extend((db.order.len() as u32).to_le_bytes());
    for id in &db.order {
        let c = &db.cards[id];
        for v in [
            *id,
            c.alias,
            c.type_,
            c.level,
            c.attribute,
            c.attack as u32,
            c.defense as u32,
            c.lscale,
            c.rscale,
            c.link_marker,
            db.ots[id],
        ] {
            bytes.extend(v.to_le_bytes())
        }
        bytes.extend(c.race.to_le_bytes());
        bytes.push(c.setcodes.len() as u8);
        for sc in c.setcodes.iter() {
            bytes.extend(sc.to_le_bytes());
        }
        let name = &db.names[id];
        bytes.extend((name.len() as u32).to_le_bytes());
        bytes.extend(name.as_bytes());
    }
    fs::write(dest, bytes).expect("预载卡库生成失败");
}

fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    prepare_catalog(&out);

    let dir = Path::new("../ygopro-core-rust/ygo-cards/src/cards");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut files = fs::read_dir(dir)
        .expect("读取卡片脚本目录")
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    files.sort_unstable();
    let mut sensitivity = String::new();
    let mut piles = String::new();
    let mut positions = String::new();
    let mut set_turn_traps = String::new();
    let mut fixed_mixes = String::new();
    let mut count_only = String::new();
    for path in files {
        let Some(code) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix('c'))
            .and_then(|s| s.strip_suffix(".rs"))
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let s = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} {e}", path.display()));
        let bits = sensitivity_bits(&s);
        if s.lines().any(|l| {
            l.split("//")
                .next()
                .unwrap_or("")
                .contains("EFFECT_TRAP_ACT_IN_SET_TURN")
        }) {
            set_turn_traps.push_str(&format!("{code},"));
        }
        // 只接受显式使用默认区域、仅取返回值中数量的直接调用。
        // 多行、带掩码、使用第二个返回值和未知写法一律保留区域差异。
        if bits & 32 != 0
            && s.lines()
                .map(|l| l.split("//").next().unwrap_or("").trim())
                .filter(|l| {
                    l.contains("get_location_count_from_ex")
                        || l.contains("get_mzone_count")
                        || l.contains("use_extra_mzone")
                })
                .all(|l| {
                    !l.contains("get_mzone_count")
                        && !l.contains("use_extra_mzone")
                        && l.matches("get_location_count_from_ex(").count() == 1
                        && l.contains("duel::get_location_count_from_ex(d,")
                        && l.ends_with(", None).0 > 0")
                })
        {
            count_only.push_str(&format!("{code},"));
        }
        // 仅接受使用单一标准固定配方的脚本。选择时仍以当前内核菜单为准。
        let mix = s
            .lines()
            .map(|l| l.split("//").next().unwrap_or_default())
            .collect::<String>();
        if mix.matches("fusion::add_proc_mix(").count() == 1
            && mix.matches("fusion::add_proc_").count() == 1
            && !mix.contains("EFFECT_FUSION_MATERIAL")
            && !mix.contains("fusion::operation_")
            && bits & 4 == 0
        {
            fixed_mixes.push_str(&format!("{code},"));
        }
        sensitivity.push_str(&format!("({code},{bits}),"));
        let order = pile_bits(&s);
        if order != 0 {
            piles.push_str(&format!("({code},{order}),"));
        }
        if s.lines().any(|raw| {
            let code = raw.split("//").next().unwrap_or("");
            [
                "is_attack_pos(",
                "is_defense_pos(",
                "get_position(",
                "get_previous_position(",
                "change_position(",
                "EFFECT_DEFENSE_ATTACK",
                "EFFECT_SET_POSITION",
                "EFFECT_MUST_ATTACK",
                "EFFECT_CANNOT_CHANGE_POSITION",
                "EFFECT_FORCE_ATTACK",
            ]
            .iter()
            .any(|s| code.contains(s))
                || (code.contains("position(")
                    && [
                        "POS_ATTACK",
                        "POS_DEFENSE",
                        "POS_FACEUP_ATTACK",
                        "POS_FACEUP_DEFENSE",
                    ]
                    .iter()
                    .any(|s| code.contains(s)))
        }) {
            positions.push_str(&format!("{code},"));
        }
    }
    fs::write(out.join("zone_hints.rs"), format!("&[{sensitivity}]")).unwrap();
    fs::write(out.join("pile_hints.rs"), format!("&[{piles}]")).unwrap();
    fs::write(out.join("position_hints.rs"), format!("&[{positions}]")).unwrap();
    fs::write(
        out.join("set_turn_traps.rs"),
        format!("&[{set_turn_traps}]"),
    )
    .unwrap();
    fs::write(out.join("count_only.rs"), format!("&[{count_only}]")).unwrap();
    fs::write(out.join("fixed_mixes.rs"), format!("&[{fixed_mixes}]")).unwrap();
}
