use std::io::Read as _;
use std::time::Duration;

use bfm_engine::server::mcp::tools::{find_tool, tools};
use bfm_engine::service::config::{load_config_file, read_config_path};
use serde_json::{Map, Value, json};

use crate::args::{last_of, parse_long};
use crate::harness::settings::read_settings;
use crate::http::{client, failure_text};
use crate::result::CommandResult;
use crate::sys::Sys;

const TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_URL: &str = "http://127.0.0.1:8787";
const DEFAULT_GRAPH: &str = "default";
const VALUED_RESERVED: [&str; 4] = ["--url", "--token", "--input", "--config"];
const HELP: &str = "--help";
const JSON_OUT: &str = "--json";
const BARE_RESERVED: [&str; 2] = [HELP, JSON_OUT];
const WIDTH: usize = 30;

fn name_of(tool: &Value) -> &str {
    tool.get("name").and_then(Value::as_str).unwrap_or_default()
}

fn text_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn props(tool: &Value) -> Vec<(&str, &Value)> {
    tool.pointer("/inputSchema/properties")
        .and_then(Value::as_object)
        .map(|p| p.iter().map(|(k, v)| (k.as_str(), v)).collect())
        .unwrap_or_default()
}

fn required(tool: &Value) -> Vec<&str> {
    tool.pointer("/inputSchema/required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn slots(tool: &Value) -> Vec<&str> {
    required(tool)
        .into_iter()
        .filter(|k| *k != "graph")
        .collect()
}

fn kind(schema: &Value) -> &str {
    schema.get("type").and_then(Value::as_str).unwrap_or("json")
}

fn flag(key: &str) -> String {
    let mut out = String::from("--");
    for c in key.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else if c == '_' {
            out.push('-');
        } else {
            out.push(c);
        }
    }
    out
}

fn command(tool: &Value) -> String {
    match name_of(tool) {
        "recall_run" => "recall".to_owned(),
        n => n.replace('_', " "),
    }
}

fn resolve(words: &[String]) -> Option<(&'static Value, usize)> {
    (1..=words.len()).rev().find_map(|n| {
        let name = words[..n].join("_").replace('-', "_");
        let name = if name == "recall" {
            "recall_run"
        } else {
            &name
        };
        find_tool(name).map(|t| (t, n))
    })
}

fn text_of(raw: &str) -> Result<String, String> {
    if raw == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("stdin: {e}"))?;
        return Ok(s);
    }
    match raw.strip_prefix('@') {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}")),
        None => Ok(raw.to_owned()),
    }
}

fn coerce(key: &str, schema: &Value, raw: &str) -> Result<Value, String> {
    let f = flag(key);
    match kind(schema) {
        "string" => Ok(json!(raw)),
        "boolean" => Ok(Value::Bool(true)),
        "integer" => raw
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_| format!("{f} takes an integer")),
        "number" => raw
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| json!(n))
            .ok_or_else(|| format!("{f} takes a number")),
        k => {
            let text = text_of(raw)?;
            match serde_json::from_str::<Value>(&text) {
                Ok(v) if k != "array" || v.is_array() => Ok(v),
                Err(e) if k != "array" => Err(format!("{f} takes JSON: {e}")),
                _ => Ok(Value::Array(
                    text.split(',').map(|s| json!(s.trim())).collect(),
                )),
            }
        }
    }
}

fn args_of(
    tool: &Value,
    pos: &[String],
    parsed: &[(String, String)],
) -> Result<Map<String, Value>, String> {
    let ps = props(tool);
    let schema = |key: &str| ps.iter().find(|(k, _)| *k == key).map(|(_, s)| *s);
    let mut args = match last_of(parsed, "--input") {
        None => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(&text_of(raw)?) {
            Ok(Value::Object(m)) => m,
            _ => return Err("--input takes a JSON object".to_owned()),
        },
    };
    let slots = slots(tool);
    let one_text = slots.len() == 1 && schema(slots[0]).is_some_and(|s| kind(s) == "string");
    let joined = [pos.join(" ")];
    let pos = if one_text && pos.len() > 1 {
        &joined[..]
    } else {
        pos
    };
    if pos.len() > slots.len() {
        return Err(match slots.len() {
            0 => format!(
                "superaligned {} takes no positional argument",
                command(tool)
            ),
            _ => format!(
                "superaligned {} takes at most <{}> as positional arguments",
                command(tool),
                slots.join("> <")
            ),
        });
    }
    for (key, raw) in slots.iter().zip(pos) {
        if let Some(s) = schema(key) {
            args.insert((*key).to_owned(), coerce(key, s, raw)?);
        }
    }
    for (f, raw) in parsed {
        if let Some((key, s)) = ps.iter().find(|(k, _)| flag(k) == *f) {
            args.insert((*key).to_owned(), coerce(key, s, raw)?);
        }
    }
    if required(tool).contains(&"graph") && !args.contains_key("graph") {
        args.insert("graph".to_owned(), json!(DEFAULT_GRAPH));
    }
    if name_of(tool) == "recall_run" && !args.contains_key("withMemories") {
        args.insert("withMemories".to_owned(), Value::Bool(true));
    }
    let missing: Vec<String> = required(tool)
        .into_iter()
        .filter(|k| !args.contains_key(*k))
        .map(flag)
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "superaligned {} needs {}; see superaligned {} --help",
            command(tool),
            missing.join(", "),
            command(tool)
        ));
    }
    Ok(args)
}

fn row(left: &str, right: &str) -> String {
    format!("  {left:<WIDTH$} {right}").trim_end().to_owned()
}

fn help(tool: &Value) -> Vec<String> {
    let pos: String = slots(tool).iter().map(|s| format!(" <{s}>")).collect();
    let mut out = vec![
        format!("usage: superaligned {}{pos} [options]", command(tool)),
        String::new(),
        text_at(tool, "description").to_owned(),
        String::new(),
    ];
    let req = required(tool);
    for (key, schema) in props(tool) {
        let left = match kind(schema) {
            "boolean" => flag(key),
            k => format!("{} <{k}>", flag(key)),
        };
        let mut right = text_at(schema, "description").to_owned();
        if key == "graph" {
            right = format!("graph name (default: {DEFAULT_GRAPH})");
        } else if req.contains(&key) {
            right = format!("required. {right}").trim_end().to_owned();
        }
        out.push(row(&left, &right));
    }
    if name_of(tool) == "recall_run" {
        out.push(row(
            "--json",
            "print the full JSON response instead of formatted memories",
        ));
    }
    out.push(row(
        "--input <object|@file|->",
        "every argument as one JSON object; flags override it",
    ));
    out.push(row(
        "--url <base>",
        "server address (default: BFM_URL, ~/.superaligned/harness.toml, bfm.toml, then http://127.0.0.1:8787)",
    ));
    out.push(row(
        "--token <token>",
        "bearer token (default: BFM_TOKEN, ~/.superaligned/harness.toml)",
    ));
    out.push(String::new());
    out.push(
        "array and object values take JSON, @file, or - for stdin; an array also takes a,b,c"
            .to_owned(),
    );
    out
}

fn graph_help() -> Vec<String> {
    let mut out = vec![
        "usage: superaligned graph <action> [arguments] [options]".to_owned(),
        String::new(),
        "Each command calls one graph tool on the running server and prints its JSON result. `superaligned graph <action> --help` lists its arguments.".to_owned(),
        String::new(),
    ];
    for t in tools() {
        let cmd = command(t);
        if !cmd.starts_with("graph ") {
            continue;
        }
        let desc = text_at(t, "description");
        let first = desc.split_once(". ").map_or(desc, |(a, _)| a);
        out.push(row(&cmd, first.trim_end_matches('.')));
    }
    out
}

fn format_recall(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return body.to_owned();
    };
    let context = v
        .get("context")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let mut out = if !context.is_empty() {
        context.to_owned()
    } else {
        let lines: Vec<String> = v
            .get("memories")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| m.get("content").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("- {s}"))
            .collect();
        if lines.is_empty() {
            "No relevant memories.".to_owned()
        } else {
            lines.join("\n")
        }
    };
    if let Some(trace) = v.get("trace").filter(|t| !t.is_null()) {
        let mut summary = Map::new();
        for k in ["seedCount", "expandedCount", "truncated", "stagesMs"] {
            if let Some(val) = v.get(k) {
                summary.insert(k.to_owned(), val.clone());
            }
        }
        summary.insert("trace".to_owned(), trace.clone());
        let rendered = serde_json::to_string_pretty(&Value::Object(summary))
            .unwrap_or_else(|_| trace.to_string());
        out.push_str("\n\n---\n\n## Trace\n");
        out.push_str(&rendered);
    }
    out
}

fn base_of(flags: &[String], given: Option<&str>, sys: &Sys) -> String {
    let url = given
        .map(str::to_owned)
        .or_else(|| read_settings(&sys.env, &sys.home).url)
        .or_else(|| {
            let path = read_config_path(flags, &sys.cwd, &sys.home).ok()?;
            let cfg = load_config_file(&path, &sys.env, false).ok()?;
            let host = match cfg.listen_address.as_str() {
                "0.0.0.0" | "::" | "" => "127.0.0.1",
                other => other,
            };
            Some(format!("http://{host}:{}", cfg.listen_port))
        })
        .unwrap_or_else(|| DEFAULT_URL.to_owned());
    url.trim_end_matches('/').to_owned()
}

async fn call(
    base: &str,
    token: Option<&str>,
    name: &str,
    args: Map<String, Value>,
    pretty_json: bool,
) -> CommandResult {
    let http = match client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": args},
    });
    let mut req = http
        .post(format!("{base}/mcp"))
        .header("content-type", "application/json")
        .timeout(TIMEOUT)
        .body(rpc.to_string());
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let res = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return CommandResult::fail(vec![format!(
                "{base}: {}; is `superaligned serve` running there?",
                failure_text(&e)
            )]);
        }
    };
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let doc = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    if let Some(msg) = doc.pointer("/error/message").and_then(Value::as_str) {
        return CommandResult::fail(vec![msg.to_owned()]);
    }
    let Some(body) = doc
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
    else {
        return CommandResult::fail(vec![format!("HTTP {status}: {text}")]);
    };
    let pretty = || {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| body.to_owned())
    };
    if doc.pointer("/result/isError") == Some(&Value::Bool(true)) {
        return CommandResult::fail(vec![pretty()]);
    }
    let shown = if pretty_json {
        pretty()
    } else {
        format_recall(body)
    };
    CommandResult::ok(vec![shown])
}

async fn run_tool(tool: &Value, pos: &[String], flags: &[String], sys: &Sys) -> CommandResult {
    let ps = props(tool);
    let mut valued = VALUED_RESERVED.map(str::to_owned).to_vec();
    let mut bare = BARE_RESERVED.map(str::to_owned).to_vec();
    for (key, schema) in &ps {
        if kind(schema) == "boolean" {
            bare.push(flag(key));
        } else {
            valued.push(flag(key));
        }
    }
    let valued: Vec<&str> = valued.iter().map(String::as_str).collect();
    let bare: Vec<&str> = bare.iter().map(String::as_str).collect();
    let hint = || format!("see superaligned {} --help", command(tool));
    let parsed = match parse_long(flags, &valued, &bare) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if parsed.iter().any(|(k, _)| k == HELP) || pos == ["-h"] {
        return CommandResult::ok(help(tool));
    }
    let args = match args_of(tool, pos, &parsed) {
        Ok(a) => a,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = parsed.iter().any(|(k, _)| k == JSON_OUT);
    let pretty_json = name_of(tool) != "recall_run" || want_json;
    let base = base_of(flags, last_of(&parsed, "--url"), sys);
    let token = last_of(&parsed, "--token")
        .map(str::to_owned)
        .or_else(|| read_settings(&sys.env, &sys.home).token);
    call(&base, token.as_deref(), name_of(tool), args, pretty_json).await
}

pub async fn run(argv: &[String], sys: &Sys) -> Option<CommandResult> {
    if argv.first().map(String::as_str) == Some("graph") {
        match argv.get(1).map(String::as_str) {
            None => {
                return Some(CommandResult {
                    exit_code: 1,
                    out: graph_help(),
                    err: Vec::new(),
                    linger: false,
                });
            }
            Some("--help" | "-h") => return Some(CommandResult::ok(graph_help())),
            _ => {}
        }
    }
    let words = argv.iter().take_while(|a| !a.starts_with("--")).count();
    let (tool, used) = resolve(&argv[..words])?;
    Some(run_tool(tool, &argv[used..words], &argv[words..], sys).await)
}

#[cfg(test)]
mod tests {
    use bfm_engine::core::compat::Env;

    use super::*;
    use crate::args::strs;

    fn tool(name: &str) -> &'static Value {
        find_tool(name).unwrap_or_else(|| panic!("no tool {name}"))
    }

    fn build(name: &str, pos: &[&str], flags: &[(&str, &str)]) -> Result<Value, String> {
        let parsed: Vec<(String, String)> = flags
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        args_of(tool(name), &strs(pos), &parsed).map(Value::Object)
    }

    fn sys() -> Sys {
        Sys {
            home: "/nonexistent-home".to_owned(),
            cwd: "/nonexistent-cwd".to_owned(),
            env: Env::new(),
        }
    }

    #[test]
    fn words_resolve_to_the_longest_tool_name_and_leave_positionals() {
        let at = |w: &[&str]| resolve(&strs(w)).map(|(t, n)| (name_of(t), n));
        assert_eq!(at(&["recall", "how do we ship"]), Some(("recall_run", 1)));
        assert_eq!(
            at(&["graph", "search", "lexical", "orbit"]),
            Some(("graph_search_lexical", 3))
        );
        assert_eq!(
            at(&["graph", "search-lexical"]),
            Some(("graph_search_lexical", 2))
        );
        assert_eq!(at(&["graph_apply"]), Some(("graph_apply", 1)));
        assert_eq!(at(&["serve"]), None);
    }

    #[test]
    fn every_tool_has_a_command_and_flags_that_collide_with_nothing() {
        for t in tools() {
            let words: Vec<String> = command(t).split(' ').map(str::to_owned).collect();
            assert_eq!(
                resolve(&words).map(|(r, n)| (name_of(r), n)),
                Some((name_of(t), words.len())),
                "{}",
                name_of(t)
            );
            let mut seen = VALUED_RESERVED.map(str::to_owned).to_vec();
            seen.extend(BARE_RESERVED.map(str::to_owned));
            for (key, _) in props(t) {
                let f = flag(key);
                assert!(!seen.contains(&f), "{}: {f}", name_of(t));
                seen.push(f);
            }
        }
    }

    #[test]
    fn positionals_and_flags_become_typed_arguments() {
        assert_eq!(
            build(
                "recall_run",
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
                "recall_run",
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
                "recall_run",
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
                "graph_search_lexical",
                &["orbit coolify"],
                &[("--graph", "ops")]
            ),
            Ok(json!({"text": "orbit coolify", "graph": "ops"}))
        );
        assert_eq!(
            build(
                "graph_traverse",
                &["n1, n2"],
                &[("--edge-weights", r#"{"uses":0.5}"#)]
            ),
            Ok(json!({"seeds": ["n1", "n2"], "edge_weights": {"uses": 0.5}, "graph": "default"}))
        );
        assert_eq!(
            build(
                "graph_apply",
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
                "graph_query",
                &[],
                &[
                    ("--input", r#"{"type":"project","limit":1}"#),
                    ("--limit", "9")
                ]
            ),
            Ok(json!({"type": "project", "limit": 9, "graph": "default"}))
        );
    }

    #[test]
    fn bad_input_is_refused_before_any_request() {
        let err = |r: Result<Value, String>| r.err().unwrap_or_default();
        assert!(err(build("recall_run", &[], &[])).contains("needs --prompt"));
        assert!(
            err(build("recall_run", &["p"], &[("--limit", "many")]))
                .contains("--limit takes an integer")
        );
        assert!(err(build("graph_traverse", &["a", "b"], &[])).contains("at most <seeds>"));
        assert!(err(build("graph_list", &["x"], &[])).contains("takes no positional argument"));
        assert!(err(build("graph_query", &[], &[("--where", "{")])).contains("--where takes JSON"));
        assert!(
            err(build("graph_query", &[], &[("--input", "[1]")]))
                .contains("--input takes a JSON object")
        );
    }

    #[test]
    fn help_and_graph_listing_come_from_the_tool_table() {
        let text = help(tool("recall_run")).join("\n");
        assert!(
            text.starts_with("usage: superaligned recall <prompt> [options]"),
            "{text}"
        );
        assert!(text.contains("--json"), "{text}");
        assert!(text.contains("--input <object|@file|->"), "{text}");
        assert!(text.contains("--limit <integer>"), "{text}");
        let listed = graph_help().join("\n");
        for t in tools() {
            let cmd = command(t);
            if cmd.starts_with("graph ") {
                assert!(listed.contains(&format!("  {cmd}")), "{}", name_of(t));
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
        assert_eq!(md, "## Relevant memories\n\n- Orbit ships via Coolify.");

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
            traced.contains("- Fact")
                && traced.contains("## Trace")
                && traced.contains("\"selected\"")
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
        let argv = strs(&[
            "recall",
            "which datastore",
            "--url",
            &stub.url,
            "--token",
            "t0k",
        ]);
        let r = run(&argv, &sys()).await.unwrap_or_else(|| panic!("a tool"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert_eq!(r.out, ["## Relevant memories\n\n- Postgres"]);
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
                    "name": "recall_run",
                    "arguments": {"prompt": "which datastore", "withMemories": true}
                }
            }))
        );

        let argv_json = strs(&[
            "recall",
            "which datastore",
            "--json",
            "--url",
            &stub.url,
            "--token",
            "t0k",
        ]);
        let rj = run(&argv_json, &sys())
            .await
            .unwrap_or_else(|| panic!("a tool"));
        assert_eq!(rj.exit_code, 0, "{:?}", rj.err);
        let parsed: Value = serde_json::from_str(&rj.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["memories"][0]["content"], "Postgres");

        let argv = strs(&["graph", "delete", "--graph", "ops", "--url", &stub.url]);
        let r = run(&argv, &sys()).await.unwrap_or_else(|| panic!("a tool"));
        assert_eq!(r.exit_code, 1);
        assert_eq!(r.err, ["forbidden: graph_delete needs admin"]);

        assert!(run(&strs(&["serve"]), &sys()).await.is_none());
        assert!(run(&strs(&["tools"]), &sys()).await.is_none());
        let ghelp = run(&strs(&["graph", "--help"]), &sys()).await;
        assert!(ghelp.is_some_and(|h| h.exit_code == 0 && h.out[0].contains("superaligned graph")));
        let gbare = run(&strs(&["graph"]), &sys()).await;
        assert!(gbare.is_some_and(|h| h.exit_code == 1 && h.out[0].contains("superaligned graph")));
        let helped = run(&strs(&["recall", "--help"]), &sys()).await;
        assert!(helped.is_some_and(|h| h.exit_code == 0 && stub.requests().len() == 3));
    }
}
