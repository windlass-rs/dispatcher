//! Human output of the domain commands (`--json` prints the action's
//! output instead).

use serde_json::Value;

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Columns padded to their widest cell.
fn table(columns: &[String], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = columns.iter().map(|c| c.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count());
            }
        }
    }
    let line = |cells: &[String]| {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            let width = widths.get(i).copied().unwrap_or(0);
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<width$}   "));
            }
        }
        out.trim_end().to_owned()
    };
    let mut out = line(columns);
    out.push('\n');
    for row in rows {
        out.push_str(&line(row));
        out.push('\n');
    }
    out
}

fn print_table(out: &Value) {
    let columns: Vec<String> = out["columns"]
        .as_array()
        .into_iter()
        .flatten()
        .map(s)
        .collect();
    let rows: Vec<Vec<String>> = out["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r.as_array().into_iter().flatten().map(s).collect())
        .collect();
    if rows.is_empty() {
        eprintln!("no {} found", s(&out["kind"]).to_ascii_lowercase());
        return;
    }
    print!("{}", table(&columns, &rows));
    if out["truncated"] == true {
        eprintln!("(more not shown: use --limit or a selector)");
    }
}

pub fn print(action: &str, out: &Value) {
    match action {
        "context.list" => {
            let mut columns: Vec<String> = ["CURRENT", "NAME", "PROD", "TAGS", "SERVER"]
                .map(str::to_owned)
                .to_vec();
            let checked = out["contexts"]
                .as_array()
                .is_some_and(|cs| cs.iter().any(|c| c.get("reachable").is_some()));
            if checked {
                columns.push("VERSION".into());
            }
            let rows: Vec<Vec<String>> = out["contexts"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let tags: Vec<String> =
                        c["tags"].as_array().into_iter().flatten().map(s).collect();
                    let mut row = vec![
                        if c["current"] == true { "*" } else { "" }.to_owned(),
                        s(&c["name"]),
                        match (c["prod"] == true, c["stale"] == true) {
                            (true, true) => "PROD (stale tags)",
                            (true, false) => "PROD",
                            (false, true) => "- (stale tags)",
                            (false, false) => "-",
                        }
                        .to_owned(),
                        tags.join(","),
                        s(&c["server"]),
                    ];
                    if checked {
                        row.push(s(&c["version"]));
                    }
                    row
                })
                .collect();
            if rows.is_empty() {
                eprintln!("no contexts in {}", s(&out["kubeconfig"]));
            } else {
                print!("{}", table(&columns, &rows));
            }
            if let Some(e) = out["config_error"].as_str() {
                eprintln!("capstan.toml can't be used ({e}): every context counts as prod");
            }
        }
        "context.tag" => {
            let prod = if out["prod"] == true {
                "prod"
            } else {
                "not prod"
            };
            let tags: Vec<String> = out["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .map(s)
                .collect();
            println!(
                "{}: {prod}, tags [{}], protected {}",
                s(&out["name"]),
                tags.join(", "),
                out["protected_namespaces"]
            );
        }
        "resource.list" | "event.list" => print_table(out),
        "resource.get" => {
            match out.get("yaml").and_then(Value::as_str) {
                Some(yaml) => print!("{yaml}"),
                None => println!(
                    "{}",
                    serde_json::to_string_pretty(&out["object"]).unwrap_or_default()
                ),
            }
            if let Some(events) = out.get("events") {
                println!("\nEvents:");
                print_table(events);
            }
        }
        "resource.reveal" => {
            if let Some(map) = out["data"].as_object() {
                for (k, v) in map {
                    println!("{k}={}", s(v));
                }
            }
        }
        "log.read" => {
            print!("{}", s(&out["text"]));
            if out["truncated"] == true {
                eprintln!("(cut: more than 10 pods or 256 KiB)");
            }
        }
        "resource.diff" | "resource.apply" => {
            print!("{}", s(&out["diff"]));
            let done = if out["dry_run"] == true {
                "dry run"
            } else {
                "applied"
            };
            eprintln!("{done}: {}", s(&out["summary"]));
        }
        "resource.delete" => {
            let kind = s(&out["kind"]).to_ascii_lowercase();
            for name in out["deleted"].as_array().into_iter().flatten() {
                println!("deleted {kind}/{}", s(name));
            }
        }
        "workload.scale" => println!(
            "scaled {}/{}: {} → {}",
            s(&out["kind"]).to_ascii_lowercase(),
            s(&out["name"]),
            s(&out["from"]),
            s(&out["to"])
        ),
        "workload.restart" => println!(
            "restarted {}/{} at {}",
            s(&out["kind"]).to_ascii_lowercase(),
            s(&out["name"]),
            s(&out["restarted_at"])
        ),
        "rollout.undo" => println!(
            "rolled back deployment/{}: {}",
            s(&out["name"]),
            s(&out["summary"])
        ),
        "pod.exec" => {
            print!("{}", s(&out["stdout"]));
            eprint!("{}", s(&out["stderr"]));
            if out["truncated"] == true {
                eprintln!("(output cut at 64 KiB)");
            }
            if out["timed_out"] == true {
                eprintln!(
                    "timed out: the command may still run in pod {}",
                    s(&out["pod"])
                );
            }
            if out["masked"].as_u64().is_some_and(|n| n > 0) {
                eprintln!(
                    "({} Secret value(s) masked; `capstan reveal` shows a Secret)",
                    s(&out["masked"])
                );
            }
        }
        "port.forward" => {
            // The URL for HTTP, else the address (a database's client takes it).
            let url = s(&out["url"]);
            if url.starts_with("http") {
                println!("{url}");
            } else {
                println!("{}", s(&out["address"]));
            }
            let again = if out["reused"] == true {
                " (already running)"
            } else {
                ""
            };
            eprintln!(
                "forwarding {} → {} port {} (pod {} port {}){again}",
                s(&out["address"]),
                s(&out["target"]),
                s(&out["port"]),
                s(&out["pod"]),
                s(&out["pod_port"])
            );
            eprintln!(
                "id {}: `capstan forwards stop {}` stops it",
                s(&out["id"]),
                s(&out["id"])
            );
        }
        "port.list" => {
            let row = |f: &Value| {
                vec![
                    s(&f["id"]),
                    s(&f["context"]),
                    s(&f["namespace"]),
                    format!("{}:{}", s(&f["target"]), s(&f["port"])),
                    if s(&f["url"]).starts_with("http") {
                        s(&f["url"])
                    } else {
                        s(&f["address"])
                    },
                    s(&f["connections"]),
                    s(&f["started_by"]),
                    f.get("stopped")
                        .map(s)
                        .unwrap_or_else(|| f.get("last_error").map(s).unwrap_or_default()),
                ]
            };
            let columns: Vec<String> = [
                "ID",
                "CONTEXT",
                "NAMESPACE",
                "TARGET",
                "LOCAL",
                "CONNS",
                "BY",
                "NOTE",
            ]
            .map(str::to_owned)
            .to_vec();
            let running: Vec<Vec<String>> = out["forwards"]
                .as_array()
                .into_iter()
                .flatten()
                .map(row)
                .collect();
            if running.is_empty() {
                eprintln!("no port forwards running");
            } else {
                print!("{}", table(&columns, &running));
            }
            let stopped: Vec<Vec<String>> = out
                .get("stopped")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(row)
                .collect();
            if !stopped.is_empty() {
                println!("\nStopped:");
                print!("{}", table(&columns, &stopped));
            }
        }
        "port.stop" => {
            for f in out["stopped"].as_array().into_iter().flatten() {
                println!(
                    "stopped {} ({}:{})",
                    s(&f["id"]),
                    s(&f["target"]),
                    s(&f["port"])
                );
            }
        }
        _ => println!("{}", serde_json::to_string_pretty(out).unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_pad_but_not_the_last_column() {
        let t = table(
            &["NAME".into(), "AGE".into()],
            &[vec!["a-long-name".into(), "3d".into()]],
        );
        assert_eq!(t, "NAME          AGE\na-long-name   3d\n");
    }
}
