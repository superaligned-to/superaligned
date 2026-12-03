use serde_json::{Map, Value};

use crate::args::last_of;
use crate::graph_state::{active_graph, parse_graph_name};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{HELP, JSON_OUT, base_of, call_mcp_raw, pretty_body, row};

const BAR_MAX: usize = 20;

type MixedArgs = (Vec<String>, Vec<(String, String)>);

fn parse_mixed(rest: &[String], valued: &[&str], bare: &[&str]) -> Result<MixedArgs, String> {
    let mut pos: Vec<String> = Vec::new();
    let mut flags: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let tok = rest[i].as_str();
        i += 1;
        if tok == "-h" {
            flags.push((HELP.to_owned(), String::new()));
            continue;
        }
        if !tok.starts_with("--") {
            pos.push(tok.to_owned());
            continue;
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |e| &tok[..e]);
        let is_bare = bare.contains(&name);
        if !is_bare && !valued.contains(&name) {
            return Err(format!("unknown flag: {name}"));
        }
        if is_bare {
            if eq.is_some() {
                return Err(format!("{name} takes no value"));
            }
            flags.push((name.to_owned(), String::new()));
            continue;
        }
        let val = match eq {
            Some(e) => Some(tok[e + 1..].to_owned()),
            None => match rest.get(i) {
                Some(n) if !n.starts_with("--") => {
                    i += 1;
                    Some(n.clone())
                }
                _ => None,
            },
        };
        match val {
            Some(v) if !v.is_empty() => flags.push((name.to_owned(), v)),
            _ => return Err(format!("{name} requires a value")),
        }
    }
    Ok((pos, flags))
}

pub(crate) fn stats_help() -> Vec<String> {
    vec![
        "usage: superaligned graph stats [graph] [options]".to_owned(),
        String::new(),
        "Show exact live node and edge counts grouped by type for a graph.".to_owned(),
        String::new(),
        row("--graph <name>", "graph name (default: active graph)"),
        row("--json", "print the full JSON response"),
        row(
            "--url <base>",
            "server base URL (default: SUPERALIGNED_URL, bfm.toml, or http://127.0.0.1:8787)",
        ),
        row("--config <path>", "config file path"),
    ]
}

fn format_binding(ontology: Option<&Value>) -> String {
    let Some(obj) = ontology.and_then(Value::as_object) else {
        return "unset".to_owned();
    };
    match obj.get("mode").and_then(Value::as_str) {
        Some("pinned") => {
            let graph = obj
                .get("graph")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            match obj.get("revision").and_then(Value::as_i64) {
                Some(rev) => format!("{graph}@{rev}"),
                None => graph.to_owned(),
            }
        }
        Some(mode) => mode.to_owned(),
        None => "unset".to_owned(),
    }
}

fn bar_width(count: u64, max_count: u64) -> usize {
    if count == 0 || max_count == 0 {
        return 0;
    }
    let scaled = ((u128::from(count) * u128::from(BAR_MAX as u64)) + (u128::from(max_count) / 2))
        / u128::from(max_count);
    usize::try_from(scaled).unwrap_or(BAR_MAX).clamp(1, BAR_MAX)
}

fn format_type_table(title: &str, counts: Option<&Map<String, Value>>, total: u64) -> Vec<String> {
    let mut rows: Vec<(String, u64)> = counts
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let count = v.as_u64()?;
            let label = if k.is_empty() {
                "(untyped)".to_owned()
            } else {
                k.clone()
            };
            Some((label, count))
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = vec![format!("{title}:")];
    if rows.is_empty() {
        out.push("  (none)".to_owned());
        return out;
    }
    let name_width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
    let count_width = rows
        .iter()
        .map(|(_, count)| count.to_string().len())
        .max()
        .unwrap_or(1);
    let max_count = rows.iter().map(|(_, count)| *count).max().unwrap_or(0);
    for (label, count) in rows {
        let pct = if total == 0 {
            0.0
        } else {
            (count as f64 * 100.0) / (total as f64)
        };
        let bar = "#".repeat(bar_width(count, max_count));
        out.push(
            format!("  {label:<name_width$}  {count:>count_width$}  {pct:5.1}%  {bar}")
                .trim_end()
                .to_owned(),
        );
    }
    out
}

pub(crate) fn format_stats(body: &str, fallback_graph: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return vec![body.to_owned()];
    };
    let graph = parsed
        .get("graph")
        .and_then(Value::as_str)
        .unwrap_or(fallback_graph);
    let rev = parsed.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let binding = format_binding(parsed.get("ontology"));
    let nodes = parsed.get("nodes").and_then(Value::as_u64).unwrap_or(0);
    let edges = parsed.get("edges").and_then(Value::as_u64).unwrap_or(0);
    let untyped = parsed
        .get("untyped_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut out = vec![
        format!("graph: {graph} (rev {rev}, ontology: {binding})"),
        format!("nodes: {nodes} ({untyped} untyped)  edges: {edges}"),
        String::new(),
    ];
    out.extend(format_type_table(
        "node types",
        parsed.get("node_types").and_then(Value::as_object),
        nodes,
    ));
    out.push(String::new());
    out.extend(format_type_table(
        "edge types",
        parsed.get("edge_types").and_then(Value::as_object),
        edges,
    ));
    out
}

pub(crate) async fn run(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![e, "see superaligned graph stats --help".to_owned()]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(stats_help());
    }
    let flag_graph = last_of(&flags, "--graph");
    let graph_raw = match (pos.as_slice(), flag_graph) {
        ([], Some(g)) => g.to_owned(),
        ([], None) => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        ([g], None) => g.clone(),
        ([_], Some(_)) => {
            return CommandResult::fail(vec![
                "graph specified both positionally and with --graph".to_owned(),
            ]);
        }
        _ => {
            return CommandResult::fail(vec![
                "superaligned graph stats takes at most [graph]".to_owned(),
                "see superaligned graph stats --help".to_owned(),
            ]);
        }
    };
    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.clone()));
    let body = match call_mcp_raw(&base, token.as_deref(), "graph_stats", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(format_stats(&body, &graph))
}

#[cfg(test)]
mod tests {
    use bfm_engine::core::compat::Env;
    use serde_json::json;

    use super::*;
    use crate::args::strs;
    use crate::graph_state::write_saved_graph;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-stats-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::new(),
        }
    }

    #[test]
    fn formats_populated_stats_sorted_descending_with_untyped_label_and_bars() {
        let payload = json!({
            "graph": "default",
            "revision": 42,
            "ontology": { "mode": "pinned", "graph": "ontology_default", "revision": 3 },
            "nodes": 105,
            "edges": 340,
            "untyped_nodes": 5,
            "node_types": { "": 5, "decision": 20, "fact": 80 },
            "edge_types": { "about": 200, "co_occurs": 140 }
        })
        .to_string();
        let lines = format_stats(&payload, "default");
        assert_eq!(
            lines[0],
            "graph: default (rev 42, ontology: ontology_default@3)"
        );
        assert_eq!(lines[1], "nodes: 105 (5 untyped)  edges: 340");
        assert_eq!(lines[3], "node types:");
        assert_eq!(lines[4], "  fact       80   76.2%  ####################");
        assert_eq!(lines[5], "  decision   20   19.0%  #####");
        assert_eq!(lines[6], "  (untyped)   5    4.8%  #");
        assert_eq!(lines[8], "edge types:");
        assert_eq!(lines[9], "  about      200   58.8%  ####################");
        assert_eq!(lines[10], "  co_occurs  140   41.2%  ##############");
    }

    #[test]
    fn formats_empty_graph_and_non_pinned_ontology() {
        let payload = json!({
            "graph": "scratch",
            "revision": 0,
            "ontology": { "mode": "none" },
            "nodes": 0,
            "edges": 0,
            "untyped_nodes": 0,
            "node_types": {},
            "edge_types": {}
        })
        .to_string();
        let lines = format_stats(&payload, "scratch");
        assert_eq!(lines[0], "graph: scratch (rev 0, ontology: none)");
        assert_eq!(lines[1], "nodes: 0 (0 untyped)  edges: 0");
        assert_eq!(lines[3], "node types:");
        assert_eq!(lines[4], "  (none)");
        assert_eq!(lines[6], "edge types:");
        assert_eq!(lines[7], "  (none)");
    }

    #[tokio::test]
    async fn stats_command_uses_active_graph_supports_positional_flag_json_and_errors() {
        let stub = super::super::test_http::serve(|req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let graph = rpc
                .pointer("/params/arguments/graph")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let payload = json!({
                "graph": graph,
                "revision": 7,
                "ontology": { "mode": "metamodel" },
                "nodes": 3,
                "edges": 1,
                "untyped_nodes": 1,
                "node_types": { "fact": 2, "": 1 },
                "edge_types": { "about": 1 }
            })
            .to_string();
            (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "content": [{"type": "text", "text": payload}],
                        "isError": false
                    }
                })
                .to_string(),
            )
        })
        .await;

        let s = temp_sys("cmd");
        write_saved_graph(&s.home, "ops").unwrap_or_else(|e| panic!("{e}"));

        let helped = run(&strs(&["--help"]), None, &s).await;
        assert_eq!(helped.exit_code, 0);
        assert!(helped.out[0].contains("superaligned graph stats [graph]"));

        let active = run(&strs(&["--url", &stub.url]), None, &s).await;
        assert_eq!(active.exit_code, 0, "{:?}", active.err);
        assert_eq!(active.out[0], "graph: ops (rev 7, ontology: metamodel)");
        assert_eq!(active.out[1], "nodes: 3 (1 untyped)  edges: 1");

        let positional = run(&strs(&["eng", "--url", &stub.url]), None, &s).await;
        assert_eq!(positional.exit_code, 0, "{:?}", positional.err);
        assert_eq!(positional.out[0], "graph: eng (rev 7, ontology: metamodel)");

        let json_out = run(
            &strs(&["--graph", "alpha", "--json", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(json_out.exit_code, 0, "{:?}", json_out.err);
        let parsed: Value = serde_json::from_str(&json_out.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["graph"], "alpha");
        assert_eq!(parsed["nodes"], 3);
        assert_eq!(parsed["untyped_nodes"], 1);

        let both = run(&strs(&["eng", "--graph", "ops"]), None, &s).await;
        assert_eq!(both.exit_code, 1);
        assert!(both.err[0].contains("both positionally and with --graph"));

        let bad_flag = run(&strs(&["--bogus"]), None, &s).await;
        assert_eq!(bad_flag.exit_code, 1);
        assert!(bad_flag.err[0].contains("unknown flag: --bogus"));

        let bad_graph = run(&strs(&["Bad-Name!"]), None, &s).await;
        assert_eq!(bad_graph.exit_code, 1);
        assert!(bad_graph.err[0].contains("invalid graph name"));

        let _ = std::fs::remove_dir_all(&s.home);
    }
}
