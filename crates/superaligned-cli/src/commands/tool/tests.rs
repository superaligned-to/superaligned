use std::sync::{Arc, Mutex};

use superaligned_engine::core::compat::Env;

use super::*;
use crate::args::strs;
use crate::graph_state::{graph_file_path, read_saved_graph};

fn spec_and_tool(cmd: &str) -> (&'static CliCommand, &'static Value) {
    let spec = find_cli_command(cmd).unwrap_or_else(|| panic!("no cli command {cmd}"));
    let tool = find_tool(spec.tool).unwrap_or_else(|| panic!("no tool {}", spec.tool));
    (spec, tool)
}

fn build(cmd: &str, pos: &[&str], flags: &[(&str, &str)]) -> Result<Value, String> {
    build_with(cmd, pos, flags, &sys())
}

fn build_with(cmd: &str, pos: &[&str], flags: &[(&str, &str)], s: &Sys) -> Result<Value, String> {
    let parsed: Vec<(String, String)> = flags
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let (spec, tool) = spec_and_tool(cmd);
    args_of(spec, tool, &strs(pos), &parsed, s).map(Value::Object)
}

fn sys() -> Sys {
    Sys {
        home: "/nonexistent-home".to_owned(),
        cwd: "/nonexistent-cwd".to_owned(),
        env: Env::new(),
    }
}

fn temp_sys(tag: &str) -> Sys {
    let dir = std::env::temp_dir().join(format!(
        "sa-tool-{tag}-{}-{}",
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

fn ok_rpc(payload: Value) -> (u16, String) {
    (
        200,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [{"type": "text", "text": payload.to_string()}],
                "isError": false
            }
        })
        .to_string(),
    )
}

#[test]
fn words_resolve_to_the_longest_cli_command_and_leave_positionals() {
    let at = |w: &[&str]| resolve(&strs(w)).map(|(spec, _, n)| (spec.tool, n));
    assert_eq!(at(&["recall", "how do we ship"]), Some(("recall", 1)));
    assert_eq!(
        at(&["graph", "search", "lexical", "orbit"]),
        Some(("search", 3))
    );
    assert_eq!(at(&["graph", "search-lexical"]), Some(("search", 2)));
    assert_eq!(at(&["graph", "batch"]), Some(("batch", 2)));
    assert_eq!(at(&["graph", "apply"]), Some(("batch", 2)));
    assert_eq!(at(&["graph_apply"]), Some(("batch", 1)));
    assert_eq!(at(&["serve"]), None);
}

#[test]
fn every_cli_command_resolves_to_a_live_mcp_tool_with_collision_free_flags() {
    for spec in &CLI_COMMANDS {
        let t = find_tool(spec.tool).unwrap_or_else(|| panic!("missing tool {}", spec.tool));
        let words: Vec<String> = spec.cmd.split(' ').map(str::to_owned).collect();
        assert_eq!(
            resolve(&words).map(|(r, _, n)| (r.cmd, n)),
            Some((spec.cmd, words.len())),
            "{}",
            spec.cmd
        );
        let mut seen = VALUED_RESERVED.map(str::to_owned).to_vec();
        seen.extend(BARE_RESERVED.map(str::to_owned));
        if spec.tool == "recall" {
            seen.push(JSON_OUT.to_owned());
        }
        if spec.tool == "graph_create" {
            seen.push(USE_FLAG.to_owned());
        }
        if let Some(s) = spec.page {
            seen.push(ALL_FLAG.to_owned());
            if s.client_side {
                seen.push("--limit".to_owned());
                seen.push("--offset".to_owned());
            }
        }
        for (key, _) in props_for(spec, t) {
            let f = flag(key);
            assert!(!seen.contains(&f), "{}: {f}", spec.cmd);
            seen.push(f);
        }
    }
}

#[test]
fn positionals_and_flags_become_typed_arguments() {
    assert_eq!(
        build(
            "recall",
            &["how", "do", "we", "ship"],
            &[("--limit", "5"), ("--as-of", "2026-11-01T00:00:00Z")]
        ),
        Ok(json!({
            "prompt": "how do we ship",
            "withMemories": true,
            "limit": 5,
            "asOf": "2026-11-01T00:00:00Z"
        }))
    );
    assert_eq!(
        build(
            "recall",
            &["how", "do", "we", "ship"],
            &[("--graph", "ops")]
        ),
        Ok(json!({
            "prompt": "how do we ship",
            "graph": "ops",
            "withMemories": true
        }))
    );
    assert_eq!(
        build(
            "recall",
            &["how", "do", "we", "ship"],
            &[("--input", r#"{"withMemories":false}"#)]
        ),
        Ok(json!({
            "prompt": "how do we ship",
            "withMemories": false
        }))
    );
    assert_eq!(
        build(
            "graph search lexical",
            &["orbit coolify"],
            &[("--graph", "ops")]
        ),
        Ok(json!({"query": "orbit coolify", "graph": "ops"}))
    );
    assert_eq!(
        build(
            "graph traverse",
            &["n1, n2"],
            &[("--edge-weights", r#"{"uses":0.5}"#)]
        ),
        Ok(json!({"seeds": ["n1", "n2"], "edge_weights": {"uses": 0.5}, "graph": "default"}))
    );
    assert_eq!(
        build(
            "graph apply",
            &[r#"[{"op":"write","content":"x","category":"fact"}]"#],
            &[]
        ),
        Ok(json!({
            "operations": [{"op": "write", "content": "x", "category": "fact"}],
            "graph": "default"
        }))
    );
    assert_eq!(
        build(
            "graph query",
            &[],
            &[
                ("--input", r#"{"type":"project","limit":1}"#),
                ("--limit", "9")
            ]
        ),
        Ok(json!({"type": "project", "limit": 9, "graph": "default"}))
    );
    assert_eq!(
        build("graph delete", &["ops"], &[]),
        Ok(json!({"graph": "ops"}))
    );
    assert_eq!(
        build("graph get", &["ops"], &[]),
        Ok(json!({"graph": "ops"}))
    );
}

#[test]
fn active_graph_is_injected_for_recall_and_graph_commands_and_overridden_by_flag() {
    let mut s = temp_sys("active-args");
    write_saved_graph(&s.home, "ops").unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(
        build_with("recall", &["ship"], &[], &s),
        Ok(json!({"prompt": "ship", "graph": "ops", "withMemories": true}))
    );
    assert_eq!(
        build_with("graph query", &[], &[], &s),
        Ok(json!({"graph": "ops"}))
    );

    s.env
        .insert("SUPERALIGNED_GRAPH".to_owned(), "eng".to_owned());
    assert_eq!(
        build_with("recall", &["ship"], &[], &s),
        Ok(json!({"prompt": "ship", "graph": "eng", "withMemories": true}))
    );
    assert_eq!(
        build_with("graph nodes list", &[], &[], &s),
        Ok(json!({"graph": "eng"}))
    );
    assert_eq!(
        build_with("recall", &["ship"], &[("--graph", "default")], &s),
        Ok(json!({"prompt": "ship", "graph": "default", "withMemories": true}))
    );

    let _ = std::fs::remove_dir_all(&s.home);
}

#[test]
fn bad_input_is_refused_before_any_request() {
    let err = |r: Result<Value, String>| r.err().unwrap_or_default();
    assert!(err(build("recall", &[], &[])).contains("needs a prompt"));
    assert!(
        err(build("recall", &["p"], &[("--limit", "many")])).contains("--limit takes an integer")
    );
    assert!(err(build("graph traverse", &["a", "b"], &[])).contains("at most <seeds>"));
    assert!(err(build("graph list", &["x"], &[])).contains("takes no positional argument"));
    assert!(err(build("graph query", &[], &[("--where", "{")])).contains("--where takes JSON"));
    assert!(
        err(build("graph query", &[], &[("--input", "[1]")]))
            .contains("--input takes a JSON object")
    );
}

#[test]
fn help_and_graph_listing_come_from_the_tool_table() {
    let (recall_spec, recall_tool) = spec_and_tool("recall");
    let text = help(recall_spec, recall_tool).join("\n");
    assert!(
        text.contains("Usage:\n  superaligned recall <prompt> [options]"),
        "{text}"
    );
    assert!(text.contains("--json"), "{text}");
    assert!(text.contains("--input <obj|@file|->"), "{text}");
    assert!(text.contains("--limit <integer>"), "{text}");
    assert!(!text.contains("--token"), "{text}");
    assert!(!text.contains("harness.toml"), "{text}");

    let (create_spec, create_tool) = spec_and_tool("graph create");
    let create_help = help(create_spec, create_tool).join("\n");
    assert!(create_help.contains("--use"), "{create_help}");
    assert!(!create_help.contains("--json"), "{create_help}");

    for cmd in [
        "graph nodes list",
        "graph edges list",
        "graph query",
        "graph search lexical",
        "graph list",
    ] {
        let (s, t) = spec_and_tool(cmd);
        let lines = help(s, t);
        let rendered = lines.join("\n");
        assert!(rendered.contains("--all"), "{cmd}:\n{rendered}");
        assert!(rendered.contains("--limit <integer>"), "{cmd}:\n{rendered}");
        assert!(
            rendered.contains("--offset <integer>"),
            "{cmd}:\n{rendered}"
        );
        if matches!(
            cmd,
            "graph nodes list" | "graph edges list" | "graph query" | "graph list"
        ) {
            assert!(rendered.contains("(default: 50)"), "{cmd}:\n{rendered}");
        }
        for line in &lines {
            assert!(
                line.chars().count() <= 80,
                "{cmd}: {} cols: {line}",
                line.chars().count()
            );
        }
    }

    let listed = graph_help().join("\n");
    for section in ["Graphs:", "Schema:", "Nodes & Edges:", "Query:", "Options:"] {
        assert!(
            listed.lines().any(|l| l == section),
            "missing section {section}:\n{listed}"
        );
    }
    assert!(listed.contains("  use [name]"), "{listed}");
    assert!(listed.contains("  current"), "{listed}");
    for spec in &CLI_COMMANDS {
        if let Some(sub) = spec.cmd.strip_prefix("graph ") {
            assert!(
                listed.contains(&format!("  {sub}")),
                "{}:\n{listed}",
                spec.cmd
            );
        }
    }
    assert!(!listed.contains("  recall"));
}

#[test]
fn recall_formats_human_output_by_default() {
    let md = format_recall(
        &json!({
            "context": "## Relevant memories\n\n- Orbit ships via Coolify.",
            "memories": [{"id": "m1", "content": "Orbit ships via Coolify."}]
        })
        .to_string(),
    );
    assert_eq!(md, "- Orbit ships via Coolify.");

    let with_schema = format_recall(
        &json!({
            "context": "## Active schema\n\nCategories: fact\nEntities: tool\n\n---\n\n## Relevant memories\n\n### Sunday 7 June 2026\n\n- [fact | id:m1] First\n\n### Undated\n\n- [fact | id:m2] Second\n\n### Notes\n\nkept"
        })
        .to_string(),
    );
    assert_eq!(
        with_schema,
        "- [fact | id:m1] First\n\n- [fact | id:m2] Second\n\n### Notes\n\nkept"
    );

    let with_entities = format_recall(
        &json!({
            "context": "[PLAYBOOK: Deploy]\n\n---\n\n## Active schema\n\nCategories: fact\n\n---\n\n## Related entities\n\n### project:web\n- Web is owned by Ana.\n\n---\n\n## Relevant memories\n\n- [fact | id:m1] First"
        })
        .to_string(),
    );
    assert_eq!(
        with_entities,
        "[PLAYBOOK: Deploy]\n\n---\n\n## Related entities\n\n### project:web\n- Web is owned by Ana.\n\n---\n\n## Relevant memories\n\n- [fact | id:m1] First"
    );

    let fallback = format_recall(
        &json!({
            "context": "",
            "memories": [
                {"id": "m1", "content": "First"},
                {"id": "m2", "content": "Second"}
            ]
        })
        .to_string(),
    );
    assert_eq!(fallback, "- First\n- Second");

    assert_eq!(
        format_recall(&json!({"context": "", "memories": []}).to_string()),
        "No relevant memories."
    );

    let traced = format_recall(
        &json!({
            "context": "## Relevant memories\n\n- Fact",
            "seedCount": 1,
            "trace": {"selected": ["m1"]}
        })
        .to_string(),
    );
    assert!(
        traced.contains("- Fact") && traced.contains("## Trace") && traced.contains("\"selected\"")
    );
}

#[tokio::test]
async fn a_command_posts_one_tool_call_and_prints_its_result() {
    let stub = super::super::test_http::serve(|req| {
        if req.contains("\"graph_delete\"") {
            return (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32602, "message": "forbidden: graph_delete needs admin"}
                })
                .to_string(),
            );
        }
        let payload = json!({
            "context": "## Relevant memories\n\n- Postgres",
            "truncated": false,
            "memories": [{"id": "m1", "content": "Postgres"}]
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
    let mut s = sys();
    s.env
        .insert("SUPERALIGNED_TOKEN".to_owned(), "t0k".to_owned());
    let argv = strs(&["recall", "which datastore", "--url", &stub.url]);
    let r = run(&argv, None, &s)
        .await
        .unwrap_or_else(|| panic!("a tool"));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert_eq!(r.out, ["- Postgres"]);
    let req = stub.requests().join("\n");
    assert!(req.starts_with("POST /mcp "), "{req}");
    assert!(
        req.to_lowercase().contains("authorization: bearer t0k"),
        "{req}"
    );
    let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<Value>(body).ok(),
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "recall",
                "arguments": {"prompt": "which datastore", "withMemories": true}
            }
        }))
    );

    let argv_json = strs(&["recall", "which datastore", "--json", "--url", &stub.url]);
    let rj = run(&argv_json, None, &s)
        .await
        .unwrap_or_else(|| panic!("a tool"));
    assert_eq!(rj.exit_code, 0, "{:?}", rj.err);
    let parsed: Value = serde_json::from_str(&rj.out[0]).unwrap_or(Value::Null);
    assert_eq!(parsed["memories"][0]["content"], "Postgres");
    assert_eq!(parsed["context"], "## Relevant memories\n\n- Postgres");

    let bad_token = run(
        &strs(&["recall", "hi", "--token", "secret", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("a tool"));
    assert_eq!(bad_token.exit_code, 1);
    assert!(bad_token.err[0].contains("unknown flag: --token"));

    let bad_json = run(
        &strs(&["graph", "list", "--json", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("a tool"));
    assert_eq!(bad_json.exit_code, 1);
    assert!(bad_json.err[0].contains("unknown flag: --json"));

    let argv = strs(&["graph", "delete", "--graph", "ops", "--url", &stub.url]);
    let r = run(&argv, None, &s)
        .await
        .unwrap_or_else(|| panic!("a tool"));
    assert_eq!(r.exit_code, 1);
    assert_eq!(r.err, ["forbidden: graph_delete needs admin"]);

    assert!(run(&strs(&["serve"]), None, &s).await.is_none());
    assert!(run(&strs(&["tools"]), None, &s).await.is_none());
    let ghelp = run(&strs(&["graph", "--help"]), None, &s).await;
    assert!(
        ghelp.is_some_and(|h| h.exit_code == 0 && h.out.join("\n").contains("superaligned graph"))
    );
    let gbare = run(&strs(&["graph"]), None, &s).await;
    assert!(
        gbare.is_some_and(|h| h.exit_code == 1 && h.out.join("\n").contains("superaligned graph"))
    );
    let helped = run(&strs(&["recall", "--help"]), None, &s).await;
    assert!(helped.is_some_and(|h| h.exit_code == 0 && stub.requests().len() == 3));
}

#[tokio::test]
async fn graph_use_current_create_use_and_delete_manage_active_graph() {
    let stub = super::super::test_http::serve(|req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let doc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let tool = doc
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = doc
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or(Value::Null);
        if tool == "graph_get" {
            let g = args["graph"].as_str().unwrap_or_default();
            if g == "missing" {
                return (
                    200,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {
                            "code": -32000,
                            "message": "graph missing does not exist",
                            "data": {"code": "not_found"}
                        }
                    })
                    .to_string(),
                );
            }
            return ok_rpc(json!({"name": g, "revision": 0}));
        }
        ok_rpc(json!({"ok": true, "tool": tool, "args": args}))
    })
    .await;

    let mut s = temp_sys("multigraph");

    let cur0 = run(&strs(&["graph", "current"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph current"));
    assert_eq!(cur0.exit_code, 0);
    assert_eq!(cur0.out, ["default"]);

    let use_empty = run(&strs(&["graph", "use"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph use"));
    assert_eq!(use_empty.exit_code, 0);
    assert_eq!(use_empty.out, ["default"]);

    let bad_name = run(
        &strs(&["graph", "use", "BAD-NAME", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph use bad"));
    assert_eq!(bad_name.exit_code, 1);
    assert!(bad_name.err[0].contains("invalid graph name"));

    let missing = run(
        &strs(&["graph", "use", "missing", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph use missing"));
    assert_eq!(missing.exit_code, 1);
    assert_eq!(
        missing.err,
        ["graph 'missing' does not exist; run: superaligned graph create missing"]
    );
    assert_eq!(read_saved_graph(&s.home), None);

    let used = run(
        &strs(&["graph", "use", "ops", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph use ops"));
    assert_eq!(used.exit_code, 0, "{:?}", used.err);
    assert_eq!(used.out, ["using graph ops"]);
    assert_eq!(read_saved_graph(&s.home).as_deref(), Some("ops"));

    let cur1 = run(&strs(&["graph", "current"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph current"));
    assert_eq!(cur1.out, ["ops"]);

    s.env
        .insert("SUPERALIGNED_GRAPH".to_owned(), "env_graph".to_owned());
    let cur_env = run(&strs(&["graph", "current"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph current env"));
    assert_eq!(cur_env.out, ["env_graph"]);
    s.env.remove("SUPERALIGNED_GRAPH");

    let created = run(
        &strs(&["graph", "create", "eng", "--use", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph create --use"));
    assert_eq!(created.exit_code, 0, "{:?}", created.err);
    assert_eq!(read_saved_graph(&s.home).as_deref(), Some("eng"));

    let del_other = run(
        &strs(&["graph", "delete", "ops", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph delete ops"));
    assert_eq!(del_other.exit_code, 0, "{:?}", del_other.err);
    assert_eq!(read_saved_graph(&s.home).as_deref(), Some("eng"));

    let del_active = run(
        &strs(&["graph", "delete", "eng", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph delete eng"));
    assert_eq!(del_active.exit_code, 0, "{:?}", del_active.err);
    assert!(!std::path::Path::new(&graph_file_path(&s.home)).exists());
    let cur_after = run(&strs(&["graph", "current"]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph current after"));
    assert_eq!(cur_after.out, ["default"]);

    let _ = std::fs::remove_dir_all(&s.home);
}

#[tokio::test]
async fn paginated_commands_default_bound_merge_all_and_emit_stderr_hint() {
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let stub = super::super::test_http::serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let name = rpc
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let args = rpc
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or(Value::Null);
        if let Ok(mut guard) = seen_srv.lock() {
            guard.push((name.clone(), args.clone()));
        }
        match name.as_str() {
            "list" => {
                if args.get("kind").and_then(Value::as_str) == Some("edges") {
                    return ok_rpc(json!({
                        "graph": "default",
                        "revision": 7,
                        "edges": [{"id": "e1"}],
                        "has_more": false
                    }));
                }
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
                if args.get("type").and_then(Value::as_str) == Some("buggy") {
                    return ok_rpc(json!({
                        "graph": "default",
                        "revision": 7,
                        "nodes": [{"id": "n0"}],
                        "has_more": true,
                        "next_offset": offset
                    }));
                }
                if args.get("where").is_some() {
                    return ok_rpc(json!({
                        "graph": "default",
                        "revision": 7,
                        "nodes": [{"id": "q1"}],
                        "has_more": false
                    }));
                }
                let page_cap = limit.min(2);
                let all: Vec<Value> = (0..5).map(|i| json!({"id": format!("n{i}")})).collect();
                let start = offset.min(all.len());
                let slice: Vec<Value> = all[start..].iter().take(page_cap).cloned().collect();
                let has_more = start + slice.len() < all.len();
                let mut payload = json!({
                    "graph": "default",
                    "revision": 7,
                    "nodes": slice,
                    "has_more": has_more
                });
                if has_more {
                    payload["next_offset"] = json!(start + slice.len());
                }
                ok_rpc(payload)
            }
            "search" => {
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let all: Vec<Value> = (0..3).map(|i| json!({"id": format!("h{i}")})).collect();
                let start = offset.min(all.len());
                let slice: Vec<Value> = all[start..].iter().take(2).cloned().collect();
                let has_more = start + slice.len() < all.len();
                let mut payload = json!({
                    "graph": "default",
                    "revision": 7,
                    "hits": slice,
                    "has_more": has_more
                });
                if has_more {
                    payload["next_offset"] = json!(start + slice.len());
                }
                ok_rpc(payload)
            }
            "graph_list" => {
                let graphs: Vec<Value> = (0..55)
                    .map(|i| json!({"name": format!("g{i:02}"), "ontology": {"mode": "none"}}))
                    .collect();
                ok_rpc(json!({"graphs": graphs}))
            }
            _ => ok_rpc(json!({})),
        }
    })
    .await;

    let s = sys();

    let conflict = run(
        &strs(&[
            "graph", "nodes", "list", "--all", "--limit", "10", "--url", &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("conflict"));
    assert_eq!(conflict.exit_code, 1);
    assert_eq!(conflict.err, ["--all cannot be combined with --limit"]);

    let conflict_input = run(
        &strs(&[
            "graph",
            "query",
            "--all",
            "--input",
            r#"{"limit": 10}"#,
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("conflict input"));
    assert_eq!(conflict_input.exit_code, 1);
    assert_eq!(
        conflict_input.err,
        ["--all cannot be combined with --limit"]
    );

    let conflict_graphs = run(
        &strs(&["graph", "list", "--all", "--limit", "5", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("conflict graphs"));
    assert_eq!(conflict_graphs.exit_code, 1);
    assert_eq!(
        conflict_graphs.err,
        ["--all cannot be combined with --limit"]
    );
    assert!(
        seen.lock().map(|g| g.is_empty()).unwrap_or(false),
        "rejected flags must not call the server"
    );

    let default_nodes = run(
        &strs(&["graph", "nodes", "list", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("default nodes"));
    assert_eq!(default_nodes.exit_code, 0);
    let parsed_nodes: Value = serde_json::from_str(&default_nodes.out[0]).unwrap_or(Value::Null);
    assert_eq!(parsed_nodes["nodes"].as_array().map(Vec::len), Some(2));
    assert_eq!(parsed_nodes["has_more"], true);
    assert_eq!(parsed_nodes["next_offset"], 2);
    assert_eq!(
        default_nodes.err,
        [
            "showing 2 nodes (offset 0); more available. Pass --offset 2 for the next page, --limit <n>, or --all for all results."
        ]
    );

    let default_edges = run(
        &strs(&["graph", "edges", "list", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("default edges"));
    assert_eq!(default_edges.exit_code, 0);
    assert!(default_edges.err.is_empty());

    let default_query = run(
        &strs(&["graph", "query", "--where", "{}", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("default query"));
    assert_eq!(default_query.exit_code, 0);
    assert!(default_query.err.is_empty());

    let lex_default = run(
        &strs(&["graph", "search", "lexical", "alpha", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("lex default"));
    assert_eq!(lex_default.exit_code, 0);
    assert_eq!(
        lex_default.err,
        [
            "showing 2 hits (offset 0); more available. Pass --offset 2 for the next page, --limit <n>, or --all for all results."
        ]
    );

    let all_nodes = run(
        &strs(&["graph", "nodes", "list", "--all", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("all nodes"));
    assert_eq!(all_nodes.exit_code, 0);
    assert!(all_nodes.err.is_empty());
    let merged_doc: Value = serde_json::from_str(&all_nodes.out[0]).unwrap_or(Value::Null);
    assert_eq!(merged_doc["has_more"], false);
    assert!(merged_doc.get("next_offset").is_none());
    let merged_ids: Vec<&str> = merged_doc["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(merged_ids, ["n0", "n1", "n2", "n3", "n4"]);

    let all_offset = run(
        &strs(&[
            "graph", "nodes", "list", "--all", "--offset", "2", "--url", &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("all offset"));
    assert_eq!(all_offset.exit_code, 0);
    let offset_doc: Value = serde_json::from_str(&all_offset.out[0]).unwrap_or(Value::Null);
    let offset_ids: Vec<&str> = offset_doc["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(offset_ids, ["n2", "n3", "n4"]);

    let buggy_guard = run(
        &strs(&[
            "graph", "nodes", "list", "--type", "buggy", "--all", "--url", &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("buggy guard"));
    assert_eq!(buggy_guard.exit_code, 0);
    let buggy_doc: Value = serde_json::from_str(&buggy_guard.out[0]).unwrap_or(Value::Null);
    assert_eq!(buggy_doc["nodes"].as_array().map(Vec::len), Some(1));
    assert_eq!(buggy_doc["has_more"], false);

    let graphs_default = run(&strs(&["graph", "list", "--url", &stub.url]), None, &s)
        .await
        .unwrap_or_else(|| panic!("graph list"));
    assert_eq!(graphs_default.exit_code, 0);
    let gd: Value = serde_json::from_str(&graphs_default.out[0]).unwrap_or(Value::Null);
    assert_eq!(gd["graphs"].as_array().map(Vec::len), Some(50));
    assert_eq!(gd["has_more"], true);
    assert_eq!(gd["next_offset"], 50);
    assert_eq!(
        graphs_default.err,
        [
            "showing 50 graphs (offset 0); more available. Pass --offset 50 for the next page, --limit <n>, or --all for all results."
        ]
    );

    let graphs_page2 = run(
        &strs(&["graph", "list", "--offset", "50", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph list page 2"));
    assert_eq!(graphs_page2.exit_code, 0);
    assert!(graphs_page2.err.is_empty());
    let gp2: Value = serde_json::from_str(&graphs_page2.out[0]).unwrap_or(Value::Null);
    assert_eq!(gp2["graphs"].as_array().map(Vec::len), Some(5));
    assert_eq!(gp2["has_more"], false);
    assert!(gp2.get("next_offset").is_none());

    let graphs_all = run(
        &strs(&["graph", "list", "--all", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph list all"));
    assert_eq!(graphs_all.exit_code, 0);
    assert!(graphs_all.err.is_empty());
    let ga: Value = serde_json::from_str(&graphs_all.out[0]).unwrap_or(Value::Null);
    assert_eq!(ga["graphs"].as_array().map(Vec::len), Some(55));
    assert_eq!(ga["has_more"], false);

    let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        calls[0],
        ("list".to_owned(), json!({"graph": "default", "limit": 50}))
    );
    assert_eq!(
        calls[1],
        (
            "list".to_owned(),
            json!({"graph": "default", "kind": "edges", "limit": 50})
        )
    );
    assert_eq!(
        calls[2],
        (
            "list".to_owned(),
            json!({"graph": "default", "where": {}, "limit": 50})
        )
    );
    assert_eq!(
        calls[3],
        (
            "search".to_owned(),
            json!({"graph": "default", "query": "alpha"})
        )
    );
    assert_eq!(
        calls[4],
        (
            "list".to_owned(),
            json!({"graph": "default", "limit": 1000, "offset": 0})
        )
    );
    assert_eq!(
        calls[5],
        (
            "list".to_owned(),
            json!({"graph": "default", "limit": 1000, "offset": 2})
        )
    );
    assert_eq!(
        calls[6],
        (
            "list".to_owned(),
            json!({"graph": "default", "limit": 1000, "offset": 4})
        )
    );
    for (tool_name, args) in calls.iter().filter(|(n, _)| n == "graph_list") {
        assert_eq!(tool_name, "graph_list");
        assert_eq!(args, &json!({}));
    }
}

#[tokio::test]
async fn graph_create_aliases_route_through_schema_handler() {
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let stub = super::super::test_http::serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let name = rpc
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let args = rpc
            .pointer("/params/arguments")
            .cloned()
            .unwrap_or(Value::Null);
        if let Ok(mut list) = seen_srv.lock() {
            list.push((name.clone(), args.clone()));
        }
        let payload = if name == "ontology_import" {
            json!({"revision": 1, "node_types": 1, "edge_types": 0})
        } else {
            json!({"name": args.get("name").cloned().unwrap_or(Value::Null)})
        };
        (
            200,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {"content": [{"type": "text", "text": payload.to_string()}]}
            })
            .to_string(),
        )
    })
    .await;

    let s = temp_sys("graph-create-alias");
    let schema_file = std::path::Path::new(&s.home).join("schema.yaml");
    std::fs::write(&schema_file, "node_types:\n  - name: service\n")
        .unwrap_or_else(|e| panic!("{e}"));
    let schema_str = schema_file.to_string_lossy().into_owned();

    let dashed = run(
        &strs(&[
            "graph-create",
            "alpha",
            "--schema",
            &schema_str,
            "--use",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph-create"));
    assert_eq!(dashed.exit_code, 0, "{:?}", dashed.err);
    assert_eq!(read_saved_graph(&s.home).as_deref(), Some("alpha"));

    let underscored = run(
        &strs(&["graph_create", "beta", "--use", "--url", &stub.url]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("graph_create"));
    assert_eq!(underscored.exit_code, 0, "{:?}", underscored.err);
    assert_eq!(read_saved_graph(&s.home).as_deref(), Some("beta"));

    let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[0].0, "graph_create");
    assert_eq!(calls[0].1["name"], json!("alpha_schema"));
    assert_eq!(calls[0].1["ontology"], json!("metamodel"));
    assert_eq!(calls[1].0, "ontology_import");
    assert_eq!(calls[2].0, "graph_create");
    assert_eq!(calls[2].1["name"], json!("alpha"));
    assert_eq!(
        calls[2].1["ontology"],
        json!({"graph": "alpha_schema", "revision": 1})
    );
    assert_eq!(calls[3].0, "graph_create");
    assert_eq!(calls[3].1["name"], json!("beta"));

    let _ = std::fs::remove_dir_all(&s.home);
}

#[tokio::test]
async fn recall_boolean_flags_support_equals_no_prefix_and_bare_values() {
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let stub = super::super::test_http::serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        if let Some(args) = rpc.pointer("/params/arguments")
            && let Ok(mut g) = seen_srv.lock()
        {
            g.push(args.clone());
        }
        ok_rpc(json!({
            "context": "",
            "memories": [{"id": "m1", "content": "Fact one"}]
        }))
    })
    .await;

    let s = sys();

    let r1 = run(
        &strs(&[
            "recall",
            "query",
            "--strict-workspace=false",
            "--min-relevance",
            "0.2",
            "--include-archived",
            "--workspace",
            "superaligned",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("recall r1"));
    assert_eq!(r1.exit_code, 0, "{:?}", r1.err);
    assert_eq!(r1.out, ["- Fact one"]);

    let r2 = run(
        &strs(&[
            "recall",
            "check",
            "flags",
            "--no-strict-workspace",
            "--no-include-context",
            "--no-include-source",
            "--include-archived=0",
            "--trace=yes",
            "--with-memories=1",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("recall r2"));
    assert_eq!(r2.exit_code, 0, "{:?}", r2.err);

    let r3 = run(
        &strs(&[
            "recall",
            "override",
            "--include-context=false",
            "--include-source=no",
            "--no-with-memories",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("recall r3"));
    assert_eq!(r3.exit_code, 0, "{:?}", r3.err);

    let bad_bool = run(
        &strs(&[
            "recall",
            "query",
            "--strict-workspace=maybe",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("bad bool"));
    assert_eq!(bad_bool.exit_code, 1);
    assert!(bad_bool.err[0].contains("takes a boolean"));

    let bad_no = run(
        &strs(&[
            "recall",
            "query",
            "--no-strict-workspace=false",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("bad no"));
    assert_eq!(bad_no.exit_code, 1);
    assert!(bad_no.err[0].contains("takes no value"));

    let bad_ws = run(
        &strs(&[
            "recall",
            "query",
            "--strict-workspace=   ",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("bad ws"));
    assert_eq!(bad_ws.exit_code, 1);
    assert!(bad_ws.err[0].contains("takes a boolean"));

    let r4 = run(
        &strs(&[
            "recall",
            "query",
            "--strict-workspace",
            "false",
            "--url",
            &stub.url,
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("recall r4"));
    assert_eq!(r4.exit_code, 0, "{:?}", r4.err);

    let r5 = run(
        &strs(&[
            "recall",
            "--url",
            &stub.url,
            "--strict-workspace=false",
            "--",
            "--literal",
            "-h",
        ]),
        None,
        &s,
    )
    .await
    .unwrap_or_else(|| panic!("recall r5"));
    assert_eq!(r5.exit_code, 0, "{:?}", r5.err);

    let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert_eq!(
        calls[0],
        json!({
            "prompt": "query",
            "strictWorkspace": false,
            "minRelevance": 0.2,
            "includeArchived": true,
            "workspace": "superaligned",
            "withMemories": true
        })
    );
    assert_eq!(
        calls[1],
        json!({
            "prompt": "check flags",
            "strictWorkspace": false,
            "includeContext": false,
            "includeSource": false,
            "includeArchived": false,
            "trace": true,
            "withMemories": true
        })
    );
    assert_eq!(
        calls[2],
        json!({
            "prompt": "override",
            "includeContext": false,
            "includeSource": false,
            "withMemories": false
        })
    );
    assert_eq!(
        calls[3],
        json!({
            "prompt": "query",
            "strictWorkspace": false,
            "withMemories": true
        })
    );
    assert_eq!(
        calls[4],
        json!({
            "prompt": "--literal -h",
            "strictWorkspace": false,
            "withMemories": true
        })
    );
}

#[test]
fn base_of_ignores_inactive_cloud_profile_and_keeps_active_one() {
    let sys = temp_sys("base-of-active");
    let mut profile = crate::cloud::CloudProfile {
        url: "https://app.superaligned.to".to_owned(),
        token: "tok".to_owned(),
        active: true,
        ..crate::cloud::CloudProfile::default()
    };
    crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        base_of(None, None, &sys).unwrap_or_else(|e| panic!("{e}")),
        "https://app.superaligned.to"
    );

    profile.active = false;
    crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        base_of(None, None, &sys).unwrap_or_else(|e| panic!("{e}")),
        DEFAULT_URL
    );
    assert_eq!(
        base_of(None, Some("https://app.superaligned.to"), &sys).unwrap_or_else(|e| panic!("{e}")),
        "https://app.superaligned.to"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}
