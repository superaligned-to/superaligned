use serde_json::{Map, Value};

use crate::args::last_of;
use crate::graph_state::{active_graph, parse_graph_name};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::tool::{HELP, JSON_OUT, base_of, call_mcp_raw, pretty_body};

const DRY_RUN: &str = "--dry-run";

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

pub(crate) fn gc_help() -> Vec<String> {
    if let Some(pg) = crate::help::page("graph gc") {
        return crate::help::render_page(&pg);
    }
    crate::help::render_dynamic_page(
        &["graph gc [graph] [options]".to_owned()],
        "Deterministically clean up a graph: prune uncited orphan turn nodes, remove synthetic co_occurs edges, merge or normalize type-prefixed entity nodes, and repair malformed memory nodes.",
        &[
            (
                "--graph <name>".to_owned(),
                "Graph name (default: active graph)".to_owned(),
            ),
            (
                "--dry-run".to_owned(),
                "Preview counts without modifying the graph".to_owned(),
            ),
            (
                "--json".to_owned(),
                "Print the full JSON response".to_owned(),
            ),
            ("--url <url>".to_owned(), "Server base URL".to_owned()),
            ("--config <path>".to_owned(), "Config file path".to_owned()),
            ("-h, --help".to_owned(), "Print help".to_owned()),
        ],
        None,
        Some("superaligned graph gc default --dry-run"),
    )
}

pub(crate) fn format_gc(body: &str, fallback_graph: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return vec![body.to_owned()];
    };
    let graph = parsed
        .get("graph")
        .and_then(Value::as_str)
        .unwrap_or(fallback_graph);
    let rev = parsed.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let dry_run = parsed
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let count = |key: &str| parsed.get(key).and_then(Value::as_u64).unwrap_or(0);
    let orphan_turns = count("orphan_turns_pruned");
    let co_occurs = count("co_occurs_edges_removed");
    let merged = count("duplicate_nodes_merged");
    let normalized = count("prefixed_nodes_normalized");
    let rewired = count("edges_rewired");
    let deduped = count("edges_deduplicated");
    let promoted = count("memories_promoted");
    let closed_empty = count("empty_memories_closed");

    let mode = if dry_run { "dry-run" } else { "applied" };
    let mut out = vec![
        format!("graph: {graph} (rev {rev}, {mode})"),
        format!("  orphan turns pruned:        {orphan_turns}"),
        format!("  co_occurs edges removed:    {co_occurs}"),
        format!("  duplicate nodes merged:     {merged}"),
        format!("  prefixed nodes normalized:  {normalized}"),
        format!("  edges rewired:              {rewired}"),
        format!("  edges deduplicated:         {deduped}"),
        format!("  memories promoted:          {promoted}"),
        format!("  empty memories closed:      {closed_empty}"),
    ];
    if orphan_turns + co_occurs + merged + normalized + promoted + closed_empty == 0 {
        out.push("graph is already clean".to_owned());
    }
    out
}

pub(crate) async fn run(
    rest: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[DRY_RUN, JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![e, "see superaligned graph gc --help".to_owned()]);
        }
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(gc_help());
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
                "superaligned graph gc takes at most [graph]".to_owned(),
                "see superaligned graph gc --help".to_owned(),
            ]);
        }
    };
    let graph = match parse_graph_name(&graph_raw) {
        Ok(g) => g.as_str().to_owned(),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let dry_run = flags.iter().any(|(k, _)| k == DRY_RUN);
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let mut args = Map::new();
    args.insert("graph".to_owned(), Value::String(graph.clone()));
    if dry_run {
        args.insert("dry_run".to_owned(), Value::Bool(true));
    }
    let body = match call_mcp_raw(&base, token.as_deref(), "graph_gc", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(format_gc(&body, &graph))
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
            "sa-gc-{tag}-{}-{}",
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
    fn formats_gc_report_for_dry_run_applied_and_clean_states() {
        let dry = json!({
            "graph": "default",
            "dry_run": true,
            "revision": 42,
            "orphan_turns_pruned": 5,
            "co_occurs_edges_removed": 18,
            "duplicate_nodes_merged": 2,
            "prefixed_nodes_normalized": 1,
            "edges_rewired": 4,
            "edges_deduplicated": 1,
            "memories_promoted": 3,
            "empty_memories_closed": 6
        })
        .to_string();
        let lines = format_gc(&dry, "default");
        assert_eq!(lines[0], "graph: default (rev 42, dry-run)");
        assert!(lines[1].contains("5"));
        assert!(lines[2].contains("18"));
        assert!(lines[3].contains("2"));
        assert!(lines[4].contains("1"));
        assert!(lines[5].contains("4"));
        assert!(lines[6].contains("1"));
        assert!(lines[7].contains("3"));
        assert!(lines[8].contains("6"));
        assert_eq!(lines.len(), 9);

        let clean = json!({
            "graph": "ops",
            "dry_run": false,
            "revision": 7,
            "orphan_turns_pruned": 0,
            "co_occurs_edges_removed": 0,
            "duplicate_nodes_merged": 0,
            "prefixed_nodes_normalized": 0,
            "edges_rewired": 0,
            "edges_deduplicated": 0
        })
        .to_string();
        let lines = format_gc(&clean, "ops");
        assert_eq!(lines[0], "graph: ops (rev 7, applied)");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("graph is already clean")
        );
    }

    #[tokio::test]
    async fn gc_command_supports_active_graph_positional_flag_dry_run_json_and_errors() {
        let stub = super::super::test_http::serve(|req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let tool_name = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let graph = rpc
                .pointer("/params/arguments/graph")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let dry_run = rpc
                .pointer("/params/arguments/dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            assert_eq!(tool_name, "graph_gc");
            let payload = json!({
                "graph": graph,
                "dry_run": dry_run,
                "revision": 9,
                "orphan_turns_pruned": 3,
                "co_occurs_edges_removed": 7,
                "duplicate_nodes_merged": 1,
                "prefixed_nodes_normalized": 2,
                "edges_rewired": 4,
                "edges_deduplicated": 1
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
                .contains("superaligned graph gc [graph]")
        );

        let active = run(&strs(&["--url", &stub.url]), None, &s).await;
        assert_eq!(active.exit_code, 0, "{:?}", active.err);
        assert_eq!(active.out[0], "graph: ops (rev 9, applied)");

        let positional_dry = run(&strs(&["eng", "--dry-run", "--url", &stub.url]), None, &s).await;
        assert_eq!(positional_dry.exit_code, 0, "{:?}", positional_dry.err);
        assert_eq!(positional_dry.out[0], "graph: eng (rev 9, dry-run)");

        let json_out = run(
            &strs(&[
                "--graph",
                "alpha",
                "--dry-run",
                "--json",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(json_out.exit_code, 0, "{:?}", json_out.err);
        let parsed: Value = serde_json::from_str(&json_out.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["graph"], "alpha");
        assert_eq!(parsed["dry_run"], true);
        assert_eq!(parsed["orphan_turns_pruned"], 3);
        assert_eq!(parsed["co_occurs_edges_removed"], 7);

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
