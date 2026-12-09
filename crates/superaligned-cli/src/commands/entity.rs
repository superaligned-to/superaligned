use serde_json::{Map, Value, json};

use crate::args::{has, last_of, parse_mixed};
use crate::harness::settings::read_settings;
use crate::result::CommandResult;
use crate::sys::Sys;

use super::memory::{
    fetch_paginated_nodes, format_inline_value, non_empty_flag, parse_attr_pair,
    parse_typed_scalar, resolve_graph, revision_suffix, run_link_edge, truncate_snippet,
};
use super::tool::{ALL_FLAG, HELP, JSON_OUT, base_of, call_mcp_raw, pretty_body};

const DEFAULT_ENTITY_LIMIT: u64 = 20;
const ATTR_SUMMARY_LIMIT: usize = 80;

async fn run_add(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned entity add --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--attr", "--valid-at", "--invalid-at", "--graph", "--url"],
        &[JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("entity add"));
    }
    if pos.len() < 2 {
        return CommandResult::fail(vec![
            "superaligned entity add requires <type> <name>".to_owned(),
            hint(),
        ]);
    }
    let entity_type = pos[0].trim();
    let name = pos[1..].join(" ").trim().to_owned();
    if entity_type.is_empty() || name.is_empty() {
        return CommandResult::fail(vec![
            "superaligned entity add requires non-empty <type> and <name>".to_owned(),
            hint(),
        ]);
    }
    let mut properties = Map::new();
    properties.insert("name".to_owned(), Value::String(name.clone()));
    for (k, v) in &flags {
        if k == "--attr" {
            match parse_attr_pair(v) {
                Ok((ak, av)) => {
                    properties.insert(ak, parse_typed_scalar(&av));
                }
                Err(e) => return CommandResult::fail(vec![e, hint()]),
            }
        }
    }
    let valid_at = match non_empty_flag(&flags, "--valid-at") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let invalid_at = match non_empty_flag(&flags, "--invalid-at") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut op = Map::new();
    op.insert("op".to_owned(), json!("add_node"));
    op.insert("ref_id".to_owned(), json!("e1"));
    op.insert("type".to_owned(), json!(entity_type));
    op.insert("properties".to_owned(), Value::Object(properties));
    if let Some(v) = &valid_at {
        op.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(v) = &invalid_at {
        op.insert("invalid_at".to_owned(), json!(v));
    }

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert(
        "operations".to_owned(),
        Value::Array(vec![Value::Object(op)]),
    );

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let id = doc
        .pointer("/results/0/id")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let rev = revision_suffix(&doc);
    if rev.is_empty() {
        CommandResult::ok(vec![format!("added entity {id} [{entity_type} | {name}]")])
    } else {
        CommandResult::ok(vec![format!(
            "added entity {id} [{entity_type} | {name}] ({rev})"
        )])
    }
}

fn format_entity_card(body: &str) -> Vec<String> {
    let Ok(node) = serde_json::from_str::<Value>(body) else {
        return vec![body.to_owned()];
    };
    let id = node.get("id").and_then(Value::as_str).unwrap_or("unknown");
    let kind = node.get("type").and_then(Value::as_str).unwrap_or("entity");
    let props = node.get("properties").and_then(Value::as_object);
    let mut lines = vec![format!("id:         {id}"), format!("type:       {kind}")];
    if let Some(name) = props
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("name:       {name}"));
    }
    if let Some(valid_at) = node.get("valid_at").and_then(Value::as_str) {
        lines.push(format!("valid_at:   {valid_at}"));
    }
    if let Some(invalid_at) = node.get("invalid_at").and_then(Value::as_str) {
        lines.push(format!("invalid_at: {invalid_at}"));
    }
    if let Some(map) = props {
        let mut keys: Vec<&str> = map
            .keys()
            .map(String::as_str)
            .filter(|k| *k != "name")
            .collect();
        keys.sort_unstable();
        if !keys.is_empty() {
            lines.push("properties:".to_owned());
            for key in keys {
                if let Some(val) = map.get(key) {
                    lines.push(format!("  {key}: {}", format_inline_value(val)));
                }
            }
        }
    }
    lines
}

async fn run_get(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned entity get --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("entity get"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned entity get requires <id>".to_owned(),
            hint(),
        ]);
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert("id".to_owned(), json!(id));

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_node_get", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    CommandResult::ok(format_entity_card(&body))
}

fn format_entity_list_lines(doc: &Value) -> Vec<String> {
    let nodes = doc
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if nodes.is_empty() {
        return vec!["No entities found.".to_owned()];
    }
    let mut lines = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let id = node.get("id").and_then(Value::as_str).unwrap_or("unknown");
        let kind = node.get("type").and_then(Value::as_str).unwrap_or("entity");
        let props = node.get("properties").and_then(Value::as_object);
        let name = props
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("(unnamed)");
        let mut extras = Vec::new();
        if let Some(map) = props {
            let mut keys: Vec<&str> = map
                .keys()
                .map(String::as_str)
                .filter(|k| *k != "name")
                .collect();
            keys.sort_unstable();
            for key in keys {
                if let Some(val) = map.get(key) {
                    extras.push(format!("{key}={}", format_inline_value(val)));
                }
            }
        }
        if extras.is_empty() {
            lines.push(format!("- [{kind} | id:{id}] {name}"));
        } else {
            let summary = truncate_snippet(&extras.join(", "), ATTR_SUMMARY_LIMIT);
            lines.push(format!("- [{kind} | id:{id}] {name} ({summary})"));
        }
    }
    lines
}

async fn run_list(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned entity list --help".to_owned();
    let (pos, flags) = match parse_mixed(
        rest,
        &["--type", "--limit", "--offset", "--graph", "--url"],
        &[ALL_FLAG, JSON_OUT, HELP],
    ) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("entity list"));
    }
    if !pos.is_empty() {
        return CommandResult::fail(vec![
            "superaligned entity list takes no positional arguments".to_owned(),
            hint(),
        ]);
    }
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let entity_type = match non_empty_flag(&flags, "--type") {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    if let Some(ty) = &entity_type {
        args.insert("type".to_owned(), json!(ty));
    }
    args.insert("where".to_owned(), json!({ "name": { "$exists": true } }));
    args.insert("order_by".to_owned(), json!("name"));
    args.insert("order".to_owned(), json!("asc"));

    let (doc, err) = match fetch_paginated_nodes(
        &base,
        token.as_deref(),
        "graph_query",
        args,
        &flags,
        DEFAULT_ENTITY_LIMIT,
        "entities",
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if want_json {
        let rendered = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string());
        return CommandResult {
            exit_code: 0,
            out: vec![rendered],
            err,
        };
    }
    CommandResult {
        exit_code: 0,
        out: format_entity_list_lines(&doc),
        err,
    }
}

async fn run_close(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let hint = || "see superaligned entity close --help".to_owned();
    let (pos, flags) = match parse_mixed(rest, &["--graph", "--url"], &[JSON_OUT, HELP]) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if flags.iter().any(|(k, _)| k == HELP) {
        return CommandResult::ok(crate::help::for_topic("entity close"));
    }
    let [id] = pos.as_slice() else {
        return CommandResult::fail(vec![
            "superaligned entity close requires <id>".to_owned(),
            hint(),
        ]);
    };
    let graph = match resolve_graph(&flags, sys) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, last_of(&flags, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let want_json = flags.iter().any(|(k, _)| k == JSON_OUT);

    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(graph));
    args.insert(
        "operations".to_owned(),
        json!([{
            "op": "close_node",
            "id": id.trim(),
        }]),
    );

    let body = match call_mcp_raw(&base, token.as_deref(), "graph_apply", args).await {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e.into_message()]),
    };
    if want_json {
        return CommandResult::ok(vec![pretty_body(&body)]);
    }
    let Ok(doc) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![body]);
    };
    let closed = doc
        .pointer("/results/0/closed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let rev = revision_suffix(&doc);
    let label = if closed {
        format!("closed entity {}", id.trim())
    } else {
        format!("entity {} already closed or not found", id.trim())
    };
    if rev.is_empty() {
        CommandResult::ok(vec![label])
    } else {
        CommandResult::ok(vec![format!("{label} ({rev})")])
    }
}

pub async fn run(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    let Some(sub) = rest.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: crate::help::for_topic("entity"),
            err: Vec::new(),
        };
    };
    if sub == "--help" || sub == "-h" {
        return CommandResult::ok(crate::help::for_topic("entity"));
    }
    let tail = &rest[1..];
    match sub {
        "add" => run_add(tail, explicit_config, sys).await,
        "get" => run_get(tail, explicit_config, sys).await,
        "list" => run_list(tail, explicit_config, sys).await,
        "link" => {
            run_link_edge(
                tail,
                explicit_config,
                sys,
                "entity link",
                "<from_id> <relation> <to_id>",
            )
            .await
        }
        "close" => run_close(tail, explicit_config, sys).await,
        other => {
            if has(rest, "--help") || has(rest, "-h") {
                return CommandResult::ok(crate::help::for_topic("entity"));
            }
            let mut err = vec![format!("unknown entity command: {other}")];
            err.extend(crate::help::for_topic("entity"));
            CommandResult::fail(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use bfm_engine::core::compat::Env;

    use super::*;
    use crate::args::strs;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-ent-{tag}-{}-{}",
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

    #[tokio::test]
    async fn entity_add_get_list_link_and_close_emit_valid_schemas_and_format_output() {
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
            if let Ok(mut g) = seen_srv.lock() {
                g.push((name.clone(), args.clone()));
            }
            match name.as_str() {
                "graph_apply" => {
                    let op = args
                        .pointer("/operations/0/op")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match op {
                        "add_node" => ok_rpc(json!({
                            "revision": 3,
                            "results": [{"kind": "node_added", "id": "ent-1", "ref_id": "e1"}]
                        })),
                        "add_edge" => ok_rpc(json!({
                            "revision": 4,
                            "results": [{"kind": "edge_added", "id": "edge-2"}]
                        })),
                        "close_node" => {
                            let id = args
                                .pointer("/operations/0/id")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            ok_rpc(json!({
                                "revision": 5,
                                "results": [{"kind": "node_closed", "id": id, "closed": id == "ent-1"}]
                            }))
                        }
                        _ => ok_rpc(json!({"revision": 6, "results": []})),
                    }
                }
                "graph_node_get" => ok_rpc(json!({
                    "id": "ent-1",
                    "type": "tool",
                    "properties": {"name": "postgres", "port": 5432, "managed": true},
                    "valid_at": "2026-12-01T00:00:00Z"
                })),
                "graph_query" => {
                    if args.get("type").and_then(Value::as_str) == Some("tool") {
                        ok_rpc(json!({
                            "graph": "default",
                            "revision": 5,
                            "nodes": [
                                {"id": "ent-1", "type": "tool", "properties": {"name": "postgres"}}
                            ],
                            "has_more": true,
                            "next_offset": 1
                        }))
                    } else {
                        ok_rpc(json!({
                            "graph": "default",
                            "revision": 5,
                            "nodes": [
                                {"id": "ent-1", "type": "tool", "properties": {"name": "postgres", "port": 5432}},
                                {"id": "ent-2", "type": "person", "properties": {"name": "Ada Lovelace"}}
                            ],
                            "has_more": false
                        }))
                    }
                }
                _ => ok_rpc(json!({})),
            }
        })
        .await;

        let s = temp_sys("ops");

        let added = run(
            &strs(&[
                "add",
                "tool",
                "postgres",
                "--attr",
                "port=5432",
                "--attr",
                "managed=true",
                "--attr",
                "version=17.2",
                "--attr",
                "engine=pg",
                "--url",
                &stub.url,
            ]),
            None,
            &s,
        )
        .await;
        assert_eq!(added.exit_code, 0, "{:?}", added.err);
        assert_eq!(added.out, ["added entity ent-1 [tool | postgres] (rev 3)"]);

        let got = run(&strs(&["get", "ent-1", "--url", &stub.url]), None, &s).await;
        assert_eq!(got.exit_code, 0, "{:?}", got.err);
        let card = got.out.join("\n");
        assert!(card.contains("id:         ent-1"), "{card}");
        assert!(card.contains("type:       tool"), "{card}");
        assert!(card.contains("name:       postgres"), "{card}");
        assert!(card.contains("  managed: true"), "{card}");
        assert!(card.contains("  port: 5432"), "{card}");

        let listed = run(&strs(&["list", "--url", &stub.url]), None, &s).await;
        assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
        assert_eq!(
            listed.out,
            [
                "- [tool | id:ent-1] postgres (port=5432)",
                "- [person | id:ent-2] Ada Lovelace",
            ]
        );

        let listed_typed = run(
            &strs(&["list", "--type", "tool", "--limit", "1", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(listed_typed.exit_code, 0, "{:?}", listed_typed.err);
        assert_eq!(listed_typed.out, ["- [tool | id:ent-1] postgres"]);
        assert_eq!(listed_typed.err.len(), 1);
        assert!(listed_typed.err[0].contains("showing 1 entities"));

        let linked = run(
            &strs(&["link", "ent-1", "depends_on", "ent-2", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(linked.exit_code, 0, "{:?}", linked.err);
        assert_eq!(
            linked.out,
            ["linked ent-1 -[depends_on]-> ent-2 (edge edge-2, rev 4)"]
        );

        let closed = run(&strs(&["close", "ent-1", "--url", &stub.url]), None, &s).await;
        assert_eq!(closed.exit_code, 0, "{:?}", closed.err);
        assert_eq!(closed.out, ["closed entity ent-1 (rev 5)"]);

        let closed_miss = run(&strs(&["close", "ent-9", "--url", &stub.url]), None, &s).await;
        assert_eq!(closed_miss.exit_code, 0, "{:?}", closed_miss.err);
        assert_eq!(
            closed_miss.out,
            ["entity ent-9 already closed or not found (rev 5)"]
        );

        let closed_json = run(
            &strs(&["close", "ent-1", "--json", "--url", &stub.url]),
            None,
            &s,
        )
        .await;
        assert_eq!(closed_json.exit_code, 0, "{:?}", closed_json.err);
        let parsed: Value = serde_json::from_str(&closed_json.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["results"][0]["closed"], true);

        let bare = run(&[], None, &s).await;
        assert_eq!(bare.exit_code, 1);
        assert!(bare.out.join("\n").contains("superaligned entity"));

        let unknown = run(&strs(&["bogus"]), None, &s).await;
        assert_eq!(unknown.exit_code, 1);
        assert!(unknown.err[0].contains("unknown entity command: bogus"));

        for bad in [
            &["add", "tool", "pg", "--valid-at", "   "][..],
            &["add", "tool", "pg", "--invalid-at", "   "],
            &["list", "--type", "   "],
        ] {
            let res = run(&strs(bad), None, &s).await;
            assert_eq!(res.exit_code, 1, "{bad:?}");
            assert!(
                res.err[0].contains("must not be empty"),
                "{bad:?}: {:?}",
                res.err
            );
        }

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        for (name, args) in &calls {
            if name == "graph_apply" {
                super::super::memory::assert_valid_graph_apply_args(args);
            }
        }
        assert_eq!(
            calls[0],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "add_node",
                        "ref_id": "e1",
                        "type": "tool",
                        "properties": {
                            "name": "postgres",
                            "port": 5432,
                            "managed": true,
                            "version": 17.2,
                            "engine": "pg"
                        }
                    }]
                })
            )
        );
        assert_eq!(
            calls[2],
            (
                "graph_query".to_owned(),
                json!({
                    "graph": "default",
                    "where": {"name": {"$exists": true}},
                    "order_by": "name",
                    "order": "asc",
                    "limit": 20
                })
            )
        );
        assert_eq!(
            calls[3],
            (
                "graph_query".to_owned(),
                json!({
                    "graph": "default",
                    "type": "tool",
                    "where": {"name": {"$exists": true}},
                    "order_by": "name",
                    "order": "asc",
                    "limit": 1
                })
            )
        );
        assert_eq!(
            calls[4],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "add_edge",
                        "type": "depends_on",
                        "from": "ent-1",
                        "to": "ent-2"
                    }]
                })
            )
        );
        assert_eq!(
            calls[5],
            (
                "graph_apply".to_owned(),
                json!({
                    "graph": "default",
                    "operations": [{
                        "op": "close_node",
                        "id": "ent-1"
                    }]
                })
            )
        );

        let _ = std::fs::remove_dir_all(&s.home);
    }
}
