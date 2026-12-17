//! 终端简表复用同一份命令结果。默认 JSON 输出和 serve 协议不变。
use serde_json::Value;

pub fn supports(cmd: &str) -> bool {
    matches!(
        cmd,
        "search"
            | "resume"
            | "branch"
            | "extend"
            | "status"
            | "scenes"
            | "find"
            | "trace"
            | "inspect"
            | "step"
    )
}

fn fields(data: &Value, keys: &[&str]) {
    let values = keys
        .iter()
        .filter_map(|key| {
            let value = data.get(key).filter(|v| !v.is_null())?;
            Some(match value.as_str() {
                Some(text) => format!("{key}={text}"),
                None => format!("{key}={value}"),
            })
        })
        .collect::<Vec<_>>();
    if !values.is_empty() {
        println!("{}", values.join("  "));
    }
}

fn answer(value: &Value) -> String {
    let Some((kind, data)) = value.as_object().and_then(|m| m.iter().next()) else {
        return value.as_str().unwrap_or("-").to_owned();
    };
    match kind.as_str() {
        "Command" => {
            let command = data["command"].as_str().unwrap_or("-");
            match data["source"]["code"].as_u64() {
                Some(id) => format!("{command} {id}"),
                None => command.to_owned(),
            }
        }
        "Chain" => format!("Chain {}", data["source"]["code"]),
        "Toggle" => {
            let op = if data["remove"] == true {
                "Deselect"
            } else {
                "Select"
            };
            format!("{op} {}", data["card"]["code"])
        }
        "Cards" => {
            let codes = data["cards"]
                .as_array()
                .expect("cards")
                .iter()
                .map(|c| c["code"].to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("Cards {codes}")
        }
        "Codes" => format!("Codes {}", data["codes"]),
        "Places" => data
            .as_array()
            .expect("zones")
            .iter()
            .map(|zone| {
                format!(
                    "P{} zone={} slot={}",
                    zone["seat"], zone["location"], zone["sequence"]
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
        "Option" => format!("Option {}", data["index"]),
        _ => format!("{kind} {data}"),
    }
}

fn steps(route: &Value, decisions_only: bool) {
    let Some(rows) = route["steps"].as_array() else {
        return;
    };
    println!("    node   parent actor index  prompt                answer");
    for step in rows {
        if decisions_only && step["forced"] == true {
            continue;
        }
        println!(
            "{:>8} {:>8} {:>5} {:>5}  {:<21} {}",
            step["node"].to_string(),
            step["parent"].to_string(),
            step["actor"].to_string(),
            step["index"].to_string(),
            step["prompt"].as_str().unwrap_or("-"),
            answer(&step["answer"])
        );
    }
}

pub fn print(cmd: &str, data: &Value) {
    match cmd {
        "inspect" | "step" => {
            fields(data, &["raw_depth", "stop", "has_more"]);
            fields(&data["prompt"], &["seat", "kind"]);
            for action in data["actions"].as_array().expect("actions") {
                println!("{}\t{}", action["index"], answer(&action["answer"]));
            }
        }
        "find" => {
            let matches = data["matches"].as_array().expect("find matches");
            println!("matches={}", matches.len());
            fields(data, &["pending", "blocked", "scoped", "next_after"]);
            for item in matches {
                fields(item, &["node", "id", "event_offset"]);
                if matches.len() == 1 {
                    steps(&item["route"], true);
                }
            }
        }
        "trace" => steps(data, false),
        "scenes" => {
            fields(
                data,
                &["group_by", "group_count", "matched_scenes", "next_after"],
            );
            for item in data["scenes"].as_array().expect("scenes") {
                fields(
                    item,
                    &["id", "node", "variants", "terminal_hits", "total_hits"],
                );
            }
        }
        _ => {
            fields(&data["run"], &["status", "reason", "elapsed_ms"]);
            fields(
                &data["current"],
                &["complete", "scoped", "answers", "pending", "blocked"],
            );
            fields(
                &data["current"],
                &["field_groups", "resource_groups", "end_scenes"],
            );
        }
    }
}
