use serde_json::{Map, Value};

use crate::args::last_of;
use crate::graph_state::{active_graph, parse_graph_name};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{HELP, JSON_OUT, base_of, call_mcp_raw, pretty_body};

const BAR_MAX: usize = 20;
const ALL_GRAPHS: &str = "--all";

fn usage_err(msg: &str) -> CommandResult {
    CommandResult::fail(vec![
        msg.to_owned(),
        "see superaligned graph stats --help".to_owned(),
    ])
}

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
    crate::help::for_topic("graph stats")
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
    usize::try_from(scaled).unwrap_or(BAR_MAX).min(BAR_MAX)
}

fn format_bar(count: u64, max_count: u64) -> String {
    if count == 0 || max_count == 0 {
        return String::new();
    }
    let width = bar_width(count, max_count);
    if width == 0 {
        ".".to_owned()
    } else {
        "#".repeat(width)
    }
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
        let bar = format_bar(count, max_count);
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

struct AllStatsRow {
    graph: String,
    rev: String,
    ontology: String,
    nodes: String,
    untyped: String,
    edges: String,
}

pub(crate) fn format_all_stats(entries: &[Value]) -> Vec<String> {
    if entries.is_empty() {
        return vec!["(none)".to_owned()];
    }
    let rows: Vec<AllStatsRow> = entries
        .iter()
        .map(|entry| AllStatsRow {
            graph: entry
                .get("graph")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            rev: entry
                .get("revision")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .to_string(),
            ontology: format_binding(entry.get("ontology")),
            nodes: entry
                .get("nodes")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
            untyped: entry
                .get("untyped_nodes")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
            edges: entry
                .get("edges")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .to_string(),
        })
        .collect();

    let graph_w = rows
        .iter()
        .map(|r| r.graph.len())
        .max()
        .unwrap_or(0)
        .max("GRAPH".len());
    let rev_w = rows
        .iter()
        .map(|r| r.rev.len())
        .max()
        .unwrap_or(0)
        .max("REV".len());
    let onto_w = rows
        .iter()
        .map(|r| r.ontology.len())
        .max()
        .unwrap_or(0)
        .max("ONTOLOGY".len());
    let nodes_w = rows
        .iter()
        .map(|r| r.nodes.len())
        .max()
        .unwrap_or(0)
        .max("NODES".len());
    let untyped_w = rows
        .iter()
        .map(|r| r.untyped.len())
        .max()
        .unwrap_or(0)
        .max("UNTYPED".len());
    let edges_w = rows
        .iter()
        .map(|r| r.edges.len())
        .max()
        .unwrap_or(0)
        .max("EDGES".len());

    let mut out = Vec::with_capacity(rows.len() + 1);
    out.push(format!(
        "{:<graph_w$}  {:>rev_w$}  {:<onto_w$}  {:>nodes_w$}  {:>untyped_w$}  {:>edges_w$}",
        "GRAPH", "REV", "ONTOLOGY", "NODES", "UNTYPED", "EDGES"
    ));
    for row in rows {
        out.push(format!(
            "{:<graph_w$}  {:>rev_w$}  {:<onto_w$}  {:>nodes_w$}  {:>untyped_w$}  {:>edges_w$}",
            row.graph, row.rev, row.ontology, row.nodes, row.untyped, row.edges
        ));
    }
    out
}

async fn run_all(base: &str, token: Option<&str>, want_json: bool) -> CommandResult {
    let list_body = match call_mcp_raw(base, token, "graph_list", Map::new()).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    let list_doc: Value = match serde_json::from_str(&list_body) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![format!("invalid graph_list response: {e}")]),
    };
    let mut names: Vec<String> = list_doc
        .get("graphs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|g| g.get("name").and_then(Value::as_str).map(ToOwned::to_owned))
        .collect();
    names.sort();
    names.dedup();

    let mut entries: Vec<Value> = Vec::with_capacity(names.len());
    for name in names {
        let mut args = Map::new();
        args.insert("graph".to_owned(), Value::String(name.clone()));
        let body = match call_mcp_raw(base, token, "graph_stats", args).await {
            Ok(b) => b,
            Err(e) => return CommandResult::fail(vec![e.into_message()]),
        };
        let doc: Value = match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(e) => {
                return CommandResult::fail(vec![format!(
                    "invalid graph_stats response for {name}: {e}"
                )]);
            }
        };
        entries.push(doc);
    }

    if want_json {
        let mut doc = Map::new();
        doc.insert("graphs".to_owned(), Value::Array(entries));
        let rendered = serde_json::to_string_pretty(&Value::Object(doc))
            .unwrap_or_else(|_| "{\"graphs\":[]}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }
    CommandResult::ok(format_all_stats(&entries))
}

pub(crate) async fn run(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[ALL_GRAPHS, JSON_OUT, HELP])
    {
        Ok(v) => v,
        Err(e) => return usage_err(&e),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(stats_help());
    }
    let all_graphs = flags.iter().any(|(k, _)| k == ALL_GRAPHS);
    let flag_graph = last_of(&flags, "--graph");
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    if all_graphs {
        if !pos.is_empty() || flag_graph.is_some() {
            return usage_err("--all cannot be combined with a graph name");
        }
        let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
            Ok(b) => b,
            Err(e) => return CommandResult::fail(vec![e]),
        };
        let token = read_settings(&sys.env).token;
        return run_all(&base, token.as_deref(), want_json).await;
    }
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
        _ => return usage_err("superaligned graph stats takes at most [graph]"),
    };
    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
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
        assert!(
            helped
                .out
                .join("\n")
                .contains("superaligned graph stats [graph]")
        );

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

    #[test]
    fn sub_unit_bar_scaling_distinguishes_tiny_nonzero_from_one_cell_and_zero() {
        assert_eq!(bar_width(1, 38_582), 0);
        assert_eq!(format_bar(1, 38_582), ".");
        assert_eq!(bar_width(1_973, 38_582), 1);
        assert_eq!(format_bar(1_973, 38_582), "#");
        assert_eq!(bar_width(5, 80), 1);
        assert_eq!(format_bar(5, 80), "#");
        assert_eq!(bar_width(0, 80), 0);
        assert_eq!(format_bar(0, 80), "");
        assert_eq!(format_bar(0, 0), "");

        let payload = json!({
            "graph": "large",
            "revision": 99,
            "ontology": { "mode": "pinned", "graph": "ontology_default", "revision": 1 },
            "nodes": 40_556,
            "edges": 100,
            "untyped_nodes": 0,
            "node_types": {
                "entity": 38_582,
                "principle": 1_973,
                "tool": 1,
                "unused": 0
            },
            "edge_types": { "about": 100 }
        })
        .to_string();
        let lines = format_stats(&payload, "large");
        assert_eq!(lines[3], "node types:");
        assert_eq!(lines[4], "  entity     38582   95.1%  ####################");
        assert_eq!(lines[5], "  principle   1973    4.9%  #");
        assert_eq!(lines[6], "  tool           1    0.0%  .");
        assert_eq!(lines[7], "  unused         0    0.0%");
    }

    #[test]
    fn formats_all_stats_table_empty_and_populated() {
        assert_eq!(format_all_stats(&[]), vec!["(none)"]);

        let entries = vec![
            json!({
                "graph": "default",
                "revision": 42,
                "ontology": { "mode": "pinned", "graph": "ontology_default", "revision": 3 },
                "nodes": 105,
                "untyped_nodes": 5,
                "edges": 340
            }),
            json!({
                "graph": "ontology_default",
                "revision": 3,
                "ontology": { "mode": "metamodel" },
                "nodes": 12,
                "untyped_nodes": 0,
                "edges": 8
            }),
            json!({
                "graph": "scratch",
                "revision": 0,
                "ontology": { "mode": "none" },
                "nodes": 0,
                "untyped_nodes": 0,
                "edges": 0
            }),
            json!({
                "graph": "legacy",
                "revision": 1,
                "nodes": 2,
                "untyped_nodes": 2,
                "edges": 0
            }),
        ];
        let lines = format_all_stats(&entries);
        assert_eq!(
            lines,
            vec![
                "GRAPH             REV  ONTOLOGY            NODES  UNTYPED  EDGES",
                "default            42  ontology_default@3    105        5    340",
                "ontology_default    3  metamodel              12        0      8",
                "scratch             0  none                    0        0      0",
                "legacy              1  unset                   2        2      0",
            ]
        );
    }

    #[tokio::test]
    async fn stats_all_lists_every_graph_supports_json_empty_and_rejects_graph_args() {
        let stub = super::super::test_http::serve(|req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let tool = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let payload = if tool == "graph_list" {
                json!({
                    "graphs": [
                        { "name": "scratch", "ontology": { "mode": "none" } },
                        { "name": "default", "ontology": { "mode": "pinned", "graph": "ontology_default", "revision": 2 } },
                        { "name": "ontology_default", "ontology": { "mode": "metamodel" } }
                    ]
                })
                .to_string()
            } else {
                let graph = rpc
                    .pointer("/params/arguments/graph")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                match graph {
                    "default" => json!({
                        "graph": "default",
                        "revision": 12,
                        "ontology": { "mode": "pinned", "graph": "ontology_default", "revision": 2 },
                        "nodes": 40,
                        "edges": 18,
                        "untyped_nodes": 3,
                        "node_types": { "fact": 37, "": 3 },
                        "edge_types": { "about": 18 }
                    }),
                    "ontology_default" => json!({
                        "graph": "ontology_default",
                        "revision": 2,
                        "ontology": { "mode": "metamodel" },
                        "nodes": 9,
                        "edges": 4,
                        "untyped_nodes": 0,
                        "node_types": { "node_type": 9 },
                        "edge_types": { "connects": 4 }
                    }),
                    _ => json!({
                        "graph": graph,
                        "revision": 0,
                        "ontology": { "mode": "none" },
                        "nodes": 0,
                        "edges": 0,
                        "untyped_nodes": 0,
                        "node_types": {},
                        "edge_types": {}
                    }),
                }
                .to_string()
            };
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

        let s = temp_sys("all");

        let human = run(&strs(&["--all", "--url", &stub.url]), None, &s).await;
        assert_eq!(human.exit_code, 0, "{:?}", human.err);
        assert_eq!(
            human.out,
            vec![
                "GRAPH             REV  ONTOLOGY            NODES  UNTYPED  EDGES",
                "default            12  ontology_default@2     40        3     18",
                "ontology_default    2  metamodel               9        0      4",
                "scratch             0  none                    0        0      0",
            ]
        );

        let as_json = run(&strs(&["--all", "--json", "--url", &stub.url]), None, &s).await;
        assert_eq!(as_json.exit_code, 0, "{:?}", as_json.err);
        let doc: Value = serde_json::from_str(&as_json.out[0]).unwrap_or(Value::Null);
        let graphs = doc["graphs"].as_array().cloned().unwrap_or_default();
        assert_eq!(graphs.len(), 3);
        assert_eq!(graphs[0]["graph"], "default");
        assert_eq!(graphs[0]["nodes"], 40);
        assert_eq!(graphs[0]["untyped_nodes"], 3);
        assert_eq!(graphs[0]["edges"], 18);
        assert_eq!(graphs[1]["graph"], "ontology_default");
        assert_eq!(graphs[1]["revision"], 2);
        assert_eq!(graphs[2]["graph"], "scratch");
        assert_eq!(graphs[2]["ontology"]["mode"], "none");

        let with_pos = run(&strs(&["--all", "default"]), None, &s).await;
        assert_eq!(with_pos.exit_code, 1);
        assert_eq!(
            with_pos.err[0],
            "--all cannot be combined with a graph name"
        );

        let with_flag = run(&strs(&["--all", "--graph", "default"]), None, &s).await;
        assert_eq!(with_flag.exit_code, 1);
        assert_eq!(
            with_flag.err[0],
            "--all cannot be combined with a graph name"
        );

        let empty_stub = super::super::test_http::serve(|_| {
            (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "content": [{"type": "text", "text": json!({ "graphs": [] }).to_string()}],
                        "isError": false
                    }
                })
                .to_string(),
            )
        })
        .await;

        let empty_human = run(&strs(&["--all", "--url", &empty_stub.url]), None, &s).await;
        assert_eq!(empty_human.exit_code, 0, "{:?}", empty_human.err);
        assert_eq!(empty_human.out, vec!["(none)"]);

        let empty_json = run(
            &strs(&["--all", "--json", "--url", &empty_stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(empty_json.exit_code, 0, "{:?}", empty_json.err);
        let empty_doc: Value = serde_json::from_str(&empty_json.out[0]).unwrap_or(Value::Null);
        assert_eq!(empty_doc, json!({ "graphs": [] }));

        let _ = std::fs::remove_dir_all(&s.home);
    }
}
