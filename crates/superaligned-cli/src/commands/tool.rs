use std::io::Read as _;
use std::time::Duration;

use bfm_engine::server::mcp::tools::{find_tool, tools};
use bfm_engine::service::config::{Config, load_config_file, read_config_path};
use serde_json::{Map, Value, json};

use super::ontology::{self, SCHEMA_FLAG, parse_ontology_value};
use super::stats;
use crate::args::{has, last_of, parse_long};
use crate::graph_state::{
    DEFAULT_GRAPH, active_graph, clear_saved_graph_if_matches, parse_graph_name, write_saved_graph,
};
use crate::harness::settings::read_settings;
use crate::http::{client, failure_text};
use crate::result::CommandResult;
use crate::sys::Sys;

const TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_URL: &str = "http://127.0.0.1:8787";
const VALUED_RESERVED: [&str; 2] = ["--url", "--input"];
pub(crate) const HELP: &str = "--help";
pub(crate) const JSON_OUT: &str = "--json";
pub(crate) const USE_FLAG: &str = "--use";
const BARE_RESERVED: [&str; 1] = [HELP];
const WIDTH: usize = 30;

pub(crate) enum McpCallError {
    NotFound(String),
    Other(String),
}

impl McpCallError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::NotFound(msg) | Self::Other(msg) => msg,
        }
    }
}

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
    let include_graph = matches!(name_of(tool), "graph_get" | "graph_delete" | "graph_stats");
    required(tool)
        .into_iter()
        .filter(|k| include_graph || *k != "graph")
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

pub(crate) fn text_of(raw: &str) -> Result<String, String> {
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
    if key == "ontology" {
        return parse_ontology_value(raw, true);
    }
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
    sys: &Sys,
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
    let one_text = slots.len() == 1
        && slots[0] != "graph"
        && schema(slots[0]).is_some_and(|s| kind(s) == "string");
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
    if !args.contains_key("graph") {
        if required(tool).contains(&"graph") {
            let active = active_graph(sys)?;
            args.insert("graph".to_owned(), json!(active));
        } else if name_of(tool) == "recall_run" {
            let active = active_graph(sys)?;
            if active != DEFAULT_GRAPH {
                args.insert("graph".to_owned(), json!(active));
            }
        }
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

pub(crate) fn row(left: &str, right: &str) -> String {
    format!("  {left:<WIDTH$} {right}").trim_end().to_owned()
}

pub(crate) fn graph_create_help() -> Vec<String> {
    match find_tool("graph_create") {
        Some(t) => help(t),
        None => vec!["usage: superaligned graph create <name> [options]".to_owned()],
    }
}

fn help(tool: &Value) -> Vec<String> {
    let pos: String = slots(tool)
        .iter()
        .map(|s| {
            if *s == "graph" {
                " [graph]".to_owned()
            } else {
                format!(" <{s}>")
            }
        })
        .collect();
    let mut out = vec![
        format!("usage: superaligned {}{pos} [options]", command(tool)),
        String::new(),
        text_at(tool, "description").to_owned(),
        String::new(),
    ];
    let req = required(tool);
    for (key, schema) in props(tool) {
        let left = if key == "ontology" {
            format!("{} <spec>", flag(key))
        } else {
            match kind(schema) {
                "boolean" => flag(key),
                k => format!("{} <{k}>", flag(key)),
            }
        };
        let mut right = text_at(schema, "description").to_owned();
        if key == "graph" {
            right = "graph name (default: active graph)".to_owned();
        } else if req.contains(&key) {
            right = format!("required. {right}").trim_end().to_owned();
        }
        out.push(row(&left, &right));
    }
    if name_of(tool) == "recall_run" {
        out.push(row("--json", "print the full JSON response"));
    }
    if name_of(tool) == "graph_create" {
        out.push(row(
            &format!("{SCHEMA_FLAG} <file>"),
            "create a paired ontology profile from a schema YAML file",
        ));
        out.push(row("--use", "set the new graph as the active graph"));
    }
    out.push(row(
        "--input <object|@file|->",
        "pass all arguments as one JSON object",
    ));
    out.push(row(
        "--url <base>",
        "server base URL (default: SUPERALIGNED_URL, bfm.toml, or http://127.0.0.1:8787)",
    ));
    out.push(row("--config <path>", "config file path"));
    out.push(String::new());
    out.push(
        "array and object values take JSON, @file, or - for stdin; an array also takes a,b,c"
            .to_owned(),
    );
    out
}

fn graph_use_help() -> Vec<String> {
    vec![
        "usage: superaligned graph use [name] [options]".to_owned(),
        String::new(),
        "Set the active graph, or print it when no name is given.".to_owned(),
        String::new(),
        row(
            "--url <base>",
            "server base URL (default: SUPERALIGNED_URL, bfm.toml, or http://127.0.0.1:8787)",
        ),
        row("--config <path>", "config file path"),
    ]
}

fn graph_current_help() -> Vec<String> {
    vec![
        "usage: superaligned graph current".to_owned(),
        String::new(),
        "Print the active graph name.".to_owned(),
    ]
}

fn graph_help() -> Vec<String> {
    let mut out = vec![
        "usage: superaligned graph <action> [arguments] [options]".to_owned(),
        String::new(),
        "Run `superaligned graph <action> --help` for action options.".to_owned(),
        String::new(),
        row("graph use [name]", "Set or show the active graph"),
        row("graph current", "Print the active graph name"),
        row(
            "graph ontology list",
            "List ontology profiles and revisions",
        ),
        row("graph ontology create", "Create an ontology profile"),
    ];
    for t in tools() {
        let cmd = command(t);
        if !cmd.starts_with("graph ") {
            continue;
        }
        let desc = text_at(t, "description");
        let first = desc.split_once(". ").map_or(desc, |(a, _)| a);
        let left = if cmd == "graph stats" {
            "graph stats [graph]"
        } else {
            cmd.as_str()
        };
        out.push(row(left, first.trim_end_matches('.')));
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

fn config_base_url(cfg: &Config) -> String {
    let host = match cfg.listen_address.as_str() {
        "0.0.0.0" | "::" | "" => "127.0.0.1",
        other => other,
    };
    let bracketed = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{bracketed}:{}", cfg.listen_port)
}

pub(crate) fn base_of(
    explicit_config: Option<&str>,
    given: Option<&str>,
    sys: &Sys,
) -> Result<String, String> {
    if let Some(u) = given {
        return Ok(u.trim_end_matches('/').to_owned());
    }
    if let Some(u) = read_settings(&sys.env).url {
        return Ok(u.trim_end_matches('/').to_owned());
    }
    if let Some(path) = explicit_config {
        let cfg = load_config_file(path, &sys.env, false).map_err(|e| e.text().to_owned())?;
        return Ok(config_base_url(&cfg));
    }
    let from_cfg = read_config_path(&[], &sys.cwd, &sys.home)
        .ok()
        .and_then(|path| load_config_file(&path, &sys.env, false).ok())
        .map(|cfg| config_base_url(&cfg));
    Ok(from_cfg.unwrap_or_else(|| DEFAULT_URL.to_owned()))
}

pub(crate) fn pretty_body(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| body.to_owned())
}

pub(crate) async fn call_mcp_raw(
    base: &str,
    token: Option<&str>,
    name: &str,
    args: Map<String, Value>,
) -> Result<String, McpCallError> {
    let http = client().map_err(McpCallError::Other)?;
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
    let res = req.send().await.map_err(|e| {
        McpCallError::Other(format!(
            "{base}: {}; is `superaligned serve` running there?",
            failure_text(&e)
        ))
    })?;
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let doc = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
    if let Some(msg) = doc.pointer("/error/message").and_then(Value::as_str) {
        let is_not_found = status == 404
            || doc.pointer("/error/data/code").and_then(Value::as_str) == Some("not_found")
            || msg.to_ascii_lowercase().contains("does not exist")
            || msg.to_ascii_lowercase().contains("not found");
        return if is_not_found {
            Err(McpCallError::NotFound(msg.to_owned()))
        } else {
            Err(McpCallError::Other(msg.to_owned()))
        };
    }
    let Some(body) = doc
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
    else {
        return Err(McpCallError::Other(format!("HTTP {status}: {text}")));
    };
    if doc.pointer("/result/isError") == Some(&Value::Bool(true)) {
        return Err(McpCallError::Other(pretty_body(body)));
    }
    Ok(body.to_owned())
}

async fn call(
    base: &str,
    token: Option<&str>,
    name: &str,
    args: Map<String, Value>,
    pretty_json: bool,
) -> CommandResult {
    match call_mcp_raw(base, token, name, args).await {
        Ok(body) => {
            let shown = if pretty_json {
                pretty_body(&body)
            } else {
                format_recall(&body)
            };
            CommandResult::ok(vec![shown])
        }
        Err(err) => CommandResult::fail(vec![err.into_message()]),
    }
}

fn run_graph_current(rest: &[String], sys: &Sys) -> CommandResult {
    if has(rest, "--help") || has(rest, "-h") {
        return CommandResult::ok(graph_current_help());
    }
    if let Err(e) = parse_long(rest, &[], &[]) {
        return CommandResult::fail(vec![e, "see superaligned graph current --help".to_owned()]);
    }
    match active_graph(sys) {
        Ok(name) => CommandResult::ok(vec![name]),
        Err(e) => CommandResult::fail(vec![e]),
    }
}

fn parse_graph_use(rest: &[String]) -> Result<(Option<String>, Option<String>), String> {
    let mut name: Option<String> = None;
    let mut url: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let tok = rest[i].as_str();
        i += 1;
        if tok == "--url" {
            match rest.get(i) {
                Some(v) if !v.is_empty() && !v.starts_with("--") => {
                    url = Some(v.clone());
                    i += 1;
                }
                _ => return Err("--url requires a value".to_owned()),
            }
            continue;
        }
        if let Some(v) = tok.strip_prefix("--url=") {
            if v.is_empty() {
                return Err("--url requires a value".to_owned());
            }
            url = Some(v.to_owned());
            continue;
        }
        if tok.starts_with("--") {
            let flag_name = tok.split('=').next().unwrap_or(tok);
            return Err(format!("unknown flag: {flag_name}"));
        }
        if name.is_some() {
            return Err("superaligned graph use takes at most <name>".to_owned());
        }
        name = Some(tok.to_owned());
    }
    Ok((name, url))
}

async fn run_graph_use(rest: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(rest, "--help") || has(rest, "-h") {
        return CommandResult::ok(graph_use_help());
    }
    let (target, url) = match parse_graph_use(rest) {
        Ok(v) => v,
        Err(e) => {
            return CommandResult::fail(vec![e, "see superaligned graph use --help".to_owned()]);
        }
    };
    let Some(name) = target else {
        return match active_graph(sys) {
            Ok(active) => CommandResult::ok(vec![active]),
            Err(e) => CommandResult::fail(vec![e]),
        };
    };
    let parsed = match parse_graph_name(&name) {
        Ok(g) => g,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base = match base_of(explicit_config, url.as_deref(), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(parsed.as_str()));
    match call_mcp_raw(&base, token.as_deref(), "graph_get", args).await {
        Ok(_) => {
            if let Err(e) = write_saved_graph(&sys.home, parsed.as_str()) {
                return CommandResult::fail(vec![e]);
            }
            CommandResult::ok(vec![format!("using graph {}", parsed.as_str())])
        }
        Err(McpCallError::NotFound(_)) => CommandResult::fail(vec![format!(
            "graph '{}' does not exist; run: superaligned graph create {}",
            parsed.as_str(),
            parsed.as_str()
        )]),
        Err(McpCallError::Other(msg)) => CommandResult::fail(vec![msg]),
    }
}

async fn run_tool(
    tool: &Value,
    pos: &[String],
    flags: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let ps = props(tool);
    let mut valued = VALUED_RESERVED.map(str::to_owned).to_vec();
    let mut bare = BARE_RESERVED.map(str::to_owned).to_vec();
    if name_of(tool) == "recall_run" {
        bare.push(JSON_OUT.to_owned());
    }
    if name_of(tool) == "graph_create" {
        bare.push(USE_FLAG.to_owned());
    }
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
    if parsed.iter().any(|(k, _)| k == HELP) || pos.iter().any(|p| p == "-h") {
        return CommandResult::ok(help(tool));
    }
    let args = match args_of(tool, pos, &parsed, sys) {
        Ok(a) => a,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = parsed.iter().any(|(k, _)| k == JSON_OUT);
    let use_after = parsed.iter().any(|(k, _)| k == USE_FLAG);
    let pretty_json = name_of(tool) != "recall_run" || want_json;
    let base = match base_of(explicit_config, last_of(&parsed, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = read_settings(&sys.env).token;
    let created_name = (name_of(tool) == "graph_create" && use_after)
        .then(|| args.get("name").and_then(Value::as_str).map(str::to_owned))
        .flatten();
    let deleted_name = (name_of(tool) == "graph_delete")
        .then(|| args.get("graph").and_then(Value::as_str).map(str::to_owned))
        .flatten();
    let res = call(&base, token.as_deref(), name_of(tool), args, pretty_json).await;
    if res.exit_code == 0 {
        if let Some(name) = created_name
            && let Err(e) = write_saved_graph(&sys.home, &name)
        {
            return CommandResult::fail(vec![e]);
        }
        if let Some(name) = deleted_name
            && let Err(e) = clear_saved_graph_if_matches(&sys.home, &name)
        {
            return CommandResult::fail(vec![e]);
        }
    }
    res
}

pub async fn run(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Option<CommandResult> {
    if argv.first().map(String::as_str) == Some("graph") {
        match argv.get(1).map(String::as_str) {
            None => {
                return Some(CommandResult {
                    exit_code: 1,
                    out: graph_help(),
                    err: Vec::new(),
                });
            }
            Some("--help" | "-h") => return Some(CommandResult::ok(graph_help())),
            Some("use") => return Some(run_graph_use(&argv[2..], explicit_config, sys).await),
            Some("current") => return Some(run_graph_current(&argv[2..], sys)),
            Some("ontology") => {
                return Some(ontology::run(&argv[2..], explicit_config, sys).await);
            }
            Some("create") => {
                return Some(ontology::run_graph_create(&argv[2..], explicit_config, sys).await);
            }
            Some("stats") => {
                return Some(stats::run(&argv[2..], explicit_config, sys).await);
            }
            _ => {}
        }
    }
    let words = argv.iter().take_while(|a| !a.starts_with("--")).count();
    let Some((tool, used)) = resolve(&argv[..words]) else {
        if argv.first().map(String::as_str) == Some("graph") {
            let bad = argv.get(1).map_or("", String::as_str);
            let mut err = vec![format!("unknown graph command: {bad}")];
            err.extend(graph_help());
            return Some(CommandResult::fail(err));
        }
        return None;
    };
    Some(
        run_tool(
            tool,
            &argv[used..words],
            &argv[words..],
            explicit_config,
            sys,
        )
        .await,
    )
}

#[cfg(test)]
mod tests {
    use bfm_engine::core::compat::Env;

    use super::*;
    use crate::args::strs;
    use crate::graph_state::{graph_file_path, read_saved_graph};

    fn tool(name: &str) -> &'static Value {
        find_tool(name).unwrap_or_else(|| panic!("no tool {name}"))
    }

    fn build(name: &str, pos: &[&str], flags: &[(&str, &str)]) -> Result<Value, String> {
        build_with(name, pos, flags, &sys())
    }

    fn build_with(
        name: &str,
        pos: &[&str],
        flags: &[(&str, &str)],
        s: &Sys,
    ) -> Result<Value, String> {
        let parsed: Vec<(String, String)> = flags
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        args_of(tool(name), &strs(pos), &parsed, s).map(Value::Object)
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
            if name_of(t) == "recall_run" {
                seen.push(JSON_OUT.to_owned());
            }
            if name_of(t) == "graph_create" {
                seen.push(USE_FLAG.to_owned());
                seen.push(SCHEMA_FLAG.to_owned());
            }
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
        assert_eq!(
            build("graph_delete", &["ops"], &[]),
            Ok(json!({"graph": "ops"}))
        );
        assert_eq!(
            build("graph_get", &["ops"], &[]),
            Ok(json!({"graph": "ops"}))
        );
    }

    #[test]
    fn active_graph_is_injected_for_recall_and_graph_commands_and_overridden_by_flag() {
        let mut s = temp_sys("active-args");
        write_saved_graph(&s.home, "ops").unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            build_with("recall_run", &["ship"], &[], &s),
            Ok(json!({"prompt": "ship", "graph": "ops", "withMemories": true}))
        );
        assert_eq!(
            build_with("graph_query", &[], &[], &s),
            Ok(json!({"graph": "ops"}))
        );

        s.env
            .insert("SUPERALIGNED_GRAPH".to_owned(), "eng".to_owned());
        assert_eq!(
            build_with("recall_run", &["ship"], &[], &s),
            Ok(json!({"prompt": "ship", "graph": "eng", "withMemories": true}))
        );
        assert_eq!(
            build_with("graph_nodes_list", &[], &[], &s),
            Ok(json!({"graph": "eng"}))
        );
        assert_eq!(
            build_with("recall_run", &["ship"], &[("--graph", "default")], &s),
            Ok(json!({"prompt": "ship", "graph": "default", "withMemories": true}))
        );

        let _ = std::fs::remove_dir_all(&s.home);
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
        assert!(!text.contains("--token"), "{text}");
        assert!(!text.contains("harness.toml"), "{text}");
        assert!(!text.contains("BFM_URL"), "{text}");
        assert!(!text.contains("BFM_TOKEN"), "{text}");

        let create_help = help(tool("graph_create")).join("\n");
        assert!(create_help.contains("--use"), "{create_help}");
        assert!(!create_help.contains("--json"), "{create_help}");

        let listed = graph_help().join("\n");
        assert!(listed.contains("  graph use [name]"), "{listed}");
        assert!(listed.contains("  graph current"), "{listed}");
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
        let mut s = sys();
        s.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "t0k".to_owned());
        let argv = strs(&["recall", "which datastore", "--url", &stub.url]);
        let r = run(&argv, None, &s)
            .await
            .unwrap_or_else(|| panic!("a tool"));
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

        let argv_json = strs(&["recall", "which datastore", "--json", "--url", &stub.url]);
        let rj = run(&argv_json, None, &s)
            .await
            .unwrap_or_else(|| panic!("a tool"));
        assert_eq!(rj.exit_code, 0, "{:?}", rj.err);
        let parsed: Value = serde_json::from_str(&rj.out[0]).unwrap_or(Value::Null);
        assert_eq!(parsed["memories"][0]["content"], "Postgres");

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
        assert!(ghelp.is_some_and(|h| h.exit_code == 0 && h.out[0].contains("superaligned graph")));
        let gbare = run(&strs(&["graph"]), None, &s).await;
        assert!(gbare.is_some_and(|h| h.exit_code == 1 && h.out[0].contains("superaligned graph")));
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
                let payload = json!({"name": g, "revision": 0}).to_string();
                return (
                    200,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {"content": [{"type": "text", "text": payload}], "isError": false}
                    })
                    .to_string(),
                );
            }
            let payload = json!({"ok": true, "tool": tool, "args": args}).to_string();
            (
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {"content": [{"type": "text", "text": payload}], "isError": false}
                })
                .to_string(),
            )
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
}
