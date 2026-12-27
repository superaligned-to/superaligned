use std::io::Read as _;
use std::time::Duration;

use serde_json::{Map, Value, json};
use superaligned_engine::memory::recall_sections::{SECTIONS, SectionId};
use superaligned_engine::server::mcp::tools::find_tool;
use superaligned_engine::service::config::{load_config_file, read_config_path};

use super::gc;
use super::ontology::{self, SCHEMA_FLAG, parse_ontology_value};
use super::stats;
use crate::args::{has, last_of, parse_bool_value, parse_long, parse_long_with_bools};
use crate::cloud::{Bearer, send_failure};
use crate::graph_state::{
    DEFAULT_GRAPH, active_graph, clear_saved_graph_if_matches, parse_graph_name, write_saved_graph,
};
use crate::harness::settings::read_settings;
use crate::http::client;
use crate::install_paths::default_url;
use crate::result::CommandResult;
use crate::sys::Sys;

const TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const DEFAULT_URL: &str = "http://127.0.0.1:8787";
const VALUED_RESERVED: [&str; 2] = ["--url", "--input"];
pub(crate) const DEFAULT_PAGE_LIMIT: u64 = 50;
pub(crate) const ALL_PAGE_SIZE: u64 = 1000;
pub(crate) const HELP: &str = "--help";
pub(crate) const JSON_OUT: &str = "--json";
pub(crate) const USE_FLAG: &str = "--use";
pub(crate) const ALL_FLAG: &str = "--all";
const BARE_RESERVED: [&str; 1] = [HELP];
const SECTION_SEPARATOR: &str = "\n\n---\n\n";

#[derive(Clone, Copy)]
struct PageSpec {
    array_key: &'static str,
    label: &'static str,
    default_limit: Option<u64>,
    client_side: bool,
}

#[derive(Clone, Copy)]
struct CliCommand {
    cmd: &'static str,
    aliases: &'static [&'static str],
    tool: &'static str,
    slots: &'static [&'static str],
    fixed_args: &'static [(&'static str, &'static str)],
    allowed_props: Option<&'static [&'static str]>,
    always_send_graph: bool,
    page: Option<PageSpec>,
}

const NODE_PAGE: PageSpec = PageSpec {
    array_key: "nodes",
    label: "nodes",
    default_limit: Some(DEFAULT_PAGE_LIMIT),
    client_side: false,
};

const EDGE_PAGE: PageSpec = PageSpec {
    array_key: "edges",
    label: "edges",
    default_limit: Some(DEFAULT_PAGE_LIMIT),
    client_side: false,
};

const HIT_PAGE: PageSpec = PageSpec {
    array_key: "hits",
    label: "hits",
    default_limit: None,
    client_side: false,
};

const GRAPH_PAGE: PageSpec = PageSpec {
    array_key: "graphs",
    label: "graphs",
    default_limit: Some(DEFAULT_PAGE_LIMIT),
    client_side: true,
};

const CLI_COMMANDS: [CliCommand; 16] = [
    CliCommand {
        cmd: "recall",
        aliases: &[],
        tool: "recall",
        slots: &["prompt"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: false,
        page: None,
    },
    CliCommand {
        cmd: "graph list",
        aliases: &["graph_list", "graph-list"],
        tool: "graph_list",
        slots: &[],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: false,
        page: Some(GRAPH_PAGE),
    },
    CliCommand {
        cmd: "graph create",
        aliases: &["graph_create", "graph-create"],
        tool: "graph_create",
        slots: &["name"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: false,
        page: None,
    },
    CliCommand {
        cmd: "graph get",
        aliases: &["graph_get", "graph-get"],
        tool: "graph_get",
        slots: &["graph"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph delete",
        aliases: &["graph_delete", "graph-delete"],
        tool: "graph_delete",
        slots: &["graph"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph stats",
        aliases: &["graph_stats", "graph-stats"],
        tool: "graph_stats",
        slots: &["graph"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph gc",
        aliases: &["graph_gc", "graph-gc"],
        tool: "graph_gc",
        slots: &["graph"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph apply",
        aliases: &[
            "graph batch",
            "graph_batch",
            "graph-batch",
            "graph_apply",
            "graph-apply",
        ],
        tool: "batch",
        slots: &["operations"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph nodes list",
        aliases: &[],
        tool: "list",
        slots: &[],
        fixed_args: &[],
        allowed_props: Some(&["graph", "type", "revision", "as_of", "limit", "offset"]),
        always_send_graph: true,
        page: Some(NODE_PAGE),
    },
    CliCommand {
        cmd: "graph node get",
        aliases: &[],
        tool: "get",
        slots: &["id"],
        fixed_args: &[],
        allowed_props: Some(&["graph", "id", "revision", "as_of"]),
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph node erase",
        aliases: &[],
        tool: "forget",
        slots: &["id"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph edges list",
        aliases: &[],
        tool: "list",
        slots: &[],
        fixed_args: &[("kind", "edges")],
        allowed_props: Some(&[
            "graph", "type", "from", "to", "revision", "as_of", "limit", "offset",
        ]),
        always_send_graph: true,
        page: Some(EDGE_PAGE),
    },
    CliCommand {
        cmd: "graph edge get",
        aliases: &[],
        tool: "get",
        slots: &["id"],
        fixed_args: &[("kind", "edge")],
        allowed_props: Some(&["graph", "id", "revision", "as_of"]),
        always_send_graph: true,
        page: None,
    },
    CliCommand {
        cmd: "graph search lexical",
        aliases: &["graph search-lexical"],
        tool: "search",
        slots: &["query"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: Some(HIT_PAGE),
    },
    CliCommand {
        cmd: "graph query",
        aliases: &[],
        tool: "list",
        slots: &[],
        fixed_args: &[],
        allowed_props: Some(&[
            "graph",
            "type",
            "about",
            "workspace",
            "where",
            "order_by",
            "order",
            "limit",
            "offset",
            "revision",
            "as_of",
            "timeout_ms",
        ]),
        always_send_graph: true,
        page: Some(NODE_PAGE),
    },
    CliCommand {
        cmd: "graph traverse",
        aliases: &[],
        tool: "neighbors",
        slots: &["seeds"],
        fixed_args: &[],
        allowed_props: None,
        always_send_graph: true,
        page: None,
    },
];

pub(crate) fn parse_limit_flag(raw: &str) -> Result<u64, String> {
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| "--limit takes an integer".to_owned())?;
    if parsed <= 0 {
        return Err("--limit must be greater than 0".to_owned());
    }
    u64::try_from(parsed).map_err(|_| "--limit takes an integer".to_owned())
}

pub(crate) fn parse_offset_flag(raw: &str) -> Result<u64, String> {
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| "--offset takes an integer".to_owned())?;
    if parsed < 0 {
        return Err("--offset must be a non-negative integer".to_owned());
    }
    u64::try_from(parsed).map_err(|_| "--offset takes an integer".to_owned())
}

pub(crate) fn pagination_hint(count: usize, label: &str, offset: u64, next_offset: u64) -> String {
    format!(
        "showing {count} {label} (offset {offset}); more available. Pass --offset {next_offset} for the next page, --limit <n>, or --all for all results."
    )
}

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

fn text_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn props(tool: &Value) -> Vec<(&str, &Value)> {
    tool.pointer("/inputSchema/properties")
        .and_then(Value::as_object)
        .map(|p| p.iter().map(|(k, v)| (k.as_str(), v)).collect())
        .unwrap_or_default()
}

fn props_for<'a>(spec: &CliCommand, tool: &'a Value) -> Vec<(&'a str, &'a Value)> {
    let all = props(tool);
    match spec.allowed_props {
        Some(allowed) => all
            .into_iter()
            .filter(|(k, _)| allowed.contains(k))
            .collect(),
        None => all,
    }
}

fn required(tool: &Value) -> Vec<&str> {
    tool.pointer("/inputSchema/required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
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

fn normalize_cmd_words(raw: &str) -> String {
    raw.replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn find_cli_command(cmd: &str) -> Option<&'static CliCommand> {
    CLI_COMMANDS.iter().find(|c| c.cmd == cmd)
}

fn resolve(words: &[String]) -> Option<(&'static CliCommand, &'static Value, usize)> {
    (1..=words.len()).rev().find_map(|n| {
        let candidate = normalize_cmd_words(&words[..n].join(" "));
        CLI_COMMANDS.iter().find_map(|spec| {
            let matches = normalize_cmd_words(spec.cmd) == candidate
                || spec
                    .aliases
                    .iter()
                    .any(|a| normalize_cmd_words(a) == candidate);
            if matches {
                find_tool(spec.tool).map(|tool| (spec, tool, n))
            } else {
                None
            }
        })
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
    if key == "schema" {
        return parse_ontology_value(raw, true);
    }
    let f = flag(key);
    match kind(schema) {
        "string" => Ok(json!(raw)),
        "boolean" => parse_bool_value(&f, raw).map(Value::Bool),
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
    spec: &CliCommand,
    tool: &Value,
    pos: &[String],
    parsed: &[(String, String)],
    sys: &Sys,
) -> Result<Map<String, Value>, String> {
    let ps = props_for(spec, tool);
    let schema = |key: &str| ps.iter().find(|(k, _)| *k == key).map(|(_, s)| *s);
    let mut args = match last_of(parsed, "--input") {
        None => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(&text_of(raw)?) {
            Ok(Value::Object(m)) => m,
            _ => return Err("--input takes a JSON object".to_owned()),
        },
    };
    let slots = spec.slots;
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
            0 => format!("superaligned {} takes no positional argument", spec.cmd),
            _ => format!(
                "superaligned {} takes at most <{}> as positional arguments",
                spec.cmd,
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
    for (k, v) in spec.fixed_args {
        args.insert((*k).to_owned(), json!(v));
    }
    if !args.contains_key("graph") && ps.iter().any(|(k, _)| *k == "graph") {
        let active = active_graph(sys)?;
        if spec.always_send_graph || active != DEFAULT_GRAPH {
            args.insert("graph".to_owned(), json!(active));
        }
    }
    if spec.tool == "recall" && !args.contains_key("withMemories") {
        args.insert("withMemories".to_owned(), Value::Bool(true));
    }
    let missing: Vec<String> = required(tool)
        .into_iter()
        .filter(|k| !args.contains_key(*k))
        .map(flag)
        .collect();
    if !missing.is_empty() {
        if spec.tool == "recall" && missing.len() == 1 && missing[0] == "--prompt" {
            return Err(
                "superaligned recall needs a prompt, e.g. superaligned recall \"when do we ship?\"; see superaligned recall --help"
                    .to_owned(),
            );
        }
        return Err(format!(
            "superaligned {} needs {}; see superaligned {} --help",
            spec.cmd,
            missing.join(", "),
            spec.cmd
        ));
    }
    if spec.tool == "neighbors" && !args.contains_key("seeds") && !args.contains_key("id") {
        return Err(format!(
            "superaligned {} needs --seeds or --id; see superaligned {} --help",
            spec.cmd, spec.cmd
        ));
    }
    Ok(args)
}

pub fn help_for_words(words: &[String]) -> Option<Vec<String>> {
    resolve(words).map(|(spec, tool, _)| help(spec, tool))
}

pub(crate) fn graph_create_help() -> Vec<String> {
    match find_cli_command("graph create").and_then(|s| find_tool(s.tool).map(|t| (s, t))) {
        Some((s, t)) => help(s, t),
        None => vec![
            "Usage:".to_owned(),
            "  superaligned graph create <name> [options]".to_owned(),
        ],
    }
}

fn help(spec: &CliCommand, tool: &Value) -> Vec<String> {
    let pos: String = spec
        .slots
        .iter()
        .map(|s| {
            if *s == "graph" {
                " [graph]".to_owned()
            } else {
                format!(" <{s}>")
            }
        })
        .collect();
    let usage_lines = vec![format!("{}{pos} [options]", spec.cmd)];
    let req = required(tool);
    let ps = props_for(spec, tool);
    let mut options: Vec<(String, String)> = Vec::new();
    for (key, schema) in &ps {
        let left = if *key == "schema" {
            format!("{SCHEMA_FLAG} <file|spec>")
        } else {
            match kind(schema) {
                "boolean" => flag(key),
                k => format!("{} <{k}>", flag(key)),
            }
        };
        let mut right = text_at(schema, "description").to_owned();
        if *key == "graph" {
            right = "Graph name (default: active graph)".to_owned();
        } else if *key == "schema" {
            right = "Schema YAML file (imported as <name>_schema), or default, none, metamodel, <profile>, <profile>@<rev>, or JSON".to_owned();
        } else if req.contains(key) {
            right = format!("Required. {right}").trim_end().to_owned();
        } else if *key == "limit"
            && let Some(def) = spec.page.and_then(|s| s.default_limit)
        {
            let base = right.split(" (default").next().unwrap_or(&right).trim_end();
            right = format!("{base} (default: {def})");
        }
        options.push((left, right));
    }
    if let Some(s) = spec.page {
        if s.client_side {
            options.push((
                "--limit <integer>".to_owned(),
                format!(
                    "Maximum {} to return (default: {DEFAULT_PAGE_LIMIT})",
                    s.label
                ),
            ));
            options.push((
                "--offset <integer>".to_owned(),
                format!("Number of {} to skip (default: 0)", s.label),
            ));
        }
        options.push((
            ALL_FLAG.to_owned(),
            "Return all results without pagination".to_owned(),
        ));
    }
    if spec.tool == "recall" {
        options.push((
            "--json".to_owned(),
            "Print the full JSON response".to_owned(),
        ));
    }
    if spec.tool == "graph_create" {
        options.push((
            "--use".to_owned(),
            "Set the new graph as the active graph".to_owned(),
        ));
    }
    options.push((
        "--input <obj|@file|->".to_owned(),
        "Pass all arguments as one JSON object".to_owned(),
    ));
    options.push((
        "--url <url>".to_owned(),
        "Server base URL (default: SUPERALIGNED_URL, config.toml, or http://127.0.0.1:8787)"
            .to_owned(),
    ));
    options.push(("--config <path>".to_owned(), "Config file path".to_owned()));
    options.push(("-h, --help".to_owned(), "Print help".to_owned()));

    let has_bool = ps.iter().any(|(_, s)| kind(s) == "boolean");
    let note = if has_bool {
        "Boolean flags accept =true/=false or --no-<flag>. Array and object values take JSON, @file, or - for stdin; an array also takes a,b,c."
    } else {
        "Array and object values take JSON, @file, or - for stdin; an array also takes a,b,c."
    };

    crate::help::render_dynamic_page(
        &usage_lines,
        text_at(tool, "description"),
        &options,
        Some(note),
        None,
    )
}

fn graph_use_help() -> Vec<String> {
    crate::help::for_topic("graph use")
}

fn graph_current_help() -> Vec<String> {
    crate::help::for_topic("graph current")
}

fn graph_help() -> Vec<String> {
    crate::help::for_topic("graph")
}

fn section_heading(id: SectionId) -> Option<String> {
    SECTIONS
        .iter()
        .find(|s| s.id == id)
        .map(|s| format!("## {}\n\n", s.title))
}

fn is_day_heading(block: &str) -> bool {
    block.strip_prefix("### ").is_some_and(|label| {
        label == "Undated" || chrono::NaiveDate::parse_from_str(label, "%A %d %B %Y").is_ok()
    })
}

fn readable_context(context: &str) -> String {
    let schema = section_heading(SectionId::Ontology);
    let shown = context
        .split(SECTION_SEPARATOR)
        .filter(|s| !schema.as_deref().is_some_and(|h| s.starts_with(h)))
        .collect::<Vec<_>>()
        .join(SECTION_SEPARATOR);
    let memories = section_heading(SectionId::Memories)
        .and_then(|h| shown.strip_prefix(h.as_str()))
        .unwrap_or(&shown);
    memories
        .split("\n\n")
        .filter(|block| !is_day_heading(block))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_recall(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return body.to_owned();
    };
    let context = v
        .get("context")
        .and_then(Value::as_str)
        .map(|c| readable_context(c.trim()))
        .unwrap_or_default();
    let mut out = if !context.is_empty() {
        context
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
        return Ok(default_url(&cfg));
    }
    if let Some(profile) = crate::cloud::active(&sys.home) {
        return Ok(profile.url.trim_end_matches('/').to_owned());
    }
    let from_cfg = read_config_path(&[], &sys.cwd, &sys.home)
        .ok()
        .and_then(|path| load_config_file(&path, &sys.env, false).ok())
        .map(|cfg| default_url(&cfg));
    Ok(from_cfg.unwrap_or_else(|| DEFAULT_URL.to_owned()))
}

pub(crate) fn token_of(base: &str, sys: &Sys) -> Bearer {
    crate::cloud::bearer_for_url(&sys.home, &sys.env, base)
}

pub(crate) fn pretty_body(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| body.to_owned())
}

pub(crate) async fn call_mcp_raw(
    base: &str,
    token: &Bearer,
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
    let req = http
        .post(format!("{base}/mcp"))
        .header("content-type", "application/json")
        .timeout(TIMEOUT)
        .body(rpc.to_string());
    let res = token
        .send(req)
        .await
        .map_err(|e| McpCallError::Other(send_failure(base, &e)))?;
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
    token: &Bearer,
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

async fn call_client_paginated(
    base: &str,
    token: &Bearer,
    name: &str,
    mut args: Map<String, Value>,
    parsed: &[(String, String)],
    spec: PageSpec,
    show_all: bool,
) -> CommandResult {
    let limit_in = args.remove("limit");
    let offset_in = args.remove("offset");
    if show_all
        && (last_of(parsed, "--limit").is_some() || limit_in.as_ref().is_some_and(|v| !v.is_null()))
    {
        return CommandResult::fail(vec!["--all cannot be combined with --limit".to_owned()]);
    }
    let limit = match last_of(parsed, "--limit") {
        Some(raw) => match parse_limit_flag(raw) {
            Ok(n) => n,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match limit_in.filter(|v| !v.is_null()) {
            Some(v) => match v.as_u64() {
                Some(n) if n > 0 => n,
                _ => return CommandResult::fail(vec!["--limit must be greater than 0".to_owned()]),
            },
            None => spec.default_limit.unwrap_or(DEFAULT_PAGE_LIMIT),
        },
    };
    let offset = match last_of(parsed, "--offset") {
        Some(raw) => match parse_offset_flag(raw) {
            Ok(n) => n,
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match offset_in.filter(|v| !v.is_null()) {
            Some(v) => match v.as_u64() {
                Some(n) => n,
                None => {
                    return CommandResult::fail(vec![
                        "--offset must be a non-negative integer".to_owned(),
                    ]);
                }
            },
            None => 0,
        },
    };
    let body = match call_mcp_raw(base, token, name, args).await {
        Ok(b) => b,
        Err(err) => return CommandResult::fail(vec![err.into_message()]),
    };
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&body) else {
        return CommandResult::ok(vec![pretty_body(&body)]);
    };
    let Some(all_items) = obj.get(spec.array_key).and_then(Value::as_array).cloned() else {
        return CommandResult::ok(vec![pretty_body(&body)]);
    };
    let total = all_items.len();
    let start = usize::try_from(offset).unwrap_or(usize::MAX).min(total);
    let items: Vec<Value> = if show_all {
        all_items.into_iter().skip(start).collect()
    } else {
        let cap = usize::try_from(limit).unwrap_or(usize::MAX);
        all_items.into_iter().skip(start).take(cap).collect()
    };
    let count = items.len();
    let has_more = !show_all && start.saturating_add(count) < total;
    obj.insert(spec.array_key.to_owned(), Value::Array(items));
    obj.insert("has_more".to_owned(), Value::Bool(has_more));
    let mut err = Vec::new();
    if has_more {
        let next_offset = offset.saturating_add(count as u64);
        obj.insert("next_offset".to_owned(), Value::from(next_offset));
        err.push(pagination_hint(count, spec.label, offset, next_offset));
    } else {
        obj.remove("next_offset");
    }
    let rendered =
        serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_else(|_| pretty_body(&body));
    CommandResult {
        exit_code: 0,
        out: vec![rendered],
        err,
    }
}

async fn call_server_paginated(
    base: &str,
    token: &Bearer,
    name: &str,
    mut args: Map<String, Value>,
    parsed: &[(String, String)],
    spec: PageSpec,
    show_all: bool,
) -> CommandResult {
    let has_limit = parsed.iter().any(|(k, _)| k == "--limit")
        || args.get("limit").is_some_and(|v| !v.is_null());
    if show_all && has_limit {
        return CommandResult::fail(vec!["--all cannot be combined with --limit".to_owned()]);
    }
    if show_all {
        let start_offset = match args.get("offset").filter(|v| !v.is_null()) {
            None => 0,
            Some(v) => match v.as_u64() {
                Some(n) => n,
                None => {
                    return CommandResult::fail(vec![
                        "--offset must be a non-negative integer".to_owned(),
                    ]);
                }
            },
        };
        let mut current_offset = start_offset;
        let mut merged: Vec<Value> = Vec::new();
        let mut out_obj = loop {
            let mut page_args = args.clone();
            page_args.insert("limit".to_owned(), Value::from(ALL_PAGE_SIZE));
            page_args.insert("offset".to_owned(), Value::from(current_offset));
            let body = match call_mcp_raw(base, token, name, page_args).await {
                Ok(b) => b,
                Err(err) => return CommandResult::fail(vec![err.into_message()]),
            };
            let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&body) else {
                return CommandResult::ok(vec![pretty_body(&body)]);
            };
            let page_items = obj
                .get(spec.array_key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let page_len = page_items.len();
            let has_more = obj.get("has_more").and_then(Value::as_bool) == Some(true);
            let next_offset = obj
                .get("next_offset")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| current_offset.saturating_add(page_len as u64));
            merged.extend(page_items);
            if !has_more || page_len == 0 || next_offset <= current_offset {
                break obj;
            }
            current_offset = next_offset;
        };
        out_obj.insert(spec.array_key.to_owned(), Value::Array(merged));
        out_obj.insert("has_more".to_owned(), Value::Bool(false));
        out_obj.remove("next_offset");
        let rendered = serde_json::to_string_pretty(&Value::Object(out_obj))
            .unwrap_or_else(|_| "{}".to_owned());
        return CommandResult::ok(vec![rendered]);
    }
    if let Some(default_limit) = spec.default_limit
        && !args.get("limit").is_some_and(|v| !v.is_null())
    {
        args.insert("limit".to_owned(), Value::from(default_limit));
    }
    let req_offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let body = match call_mcp_raw(base, token, name, args).await {
        Ok(b) => b,
        Err(err) => return CommandResult::fail(vec![err.into_message()]),
    };
    let mut err = Vec::new();
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&body)
        && obj.get("has_more").and_then(Value::as_bool) == Some(true)
    {
        let count = obj
            .get(spec.array_key)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let next_offset = obj
            .get("next_offset")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| req_offset.saturating_add(count as u64));
        err.push(pagination_hint(count, spec.label, req_offset, next_offset));
    }
    CommandResult {
        exit_code: 0,
        out: vec![pretty_body(&body)],
        err,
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
    let token = token_of(&base, sys);
    let mut args = Map::new();
    args.insert("graph".to_owned(), json!(parsed.as_str()));
    match call_mcp_raw(&base, &token, "graph_get", args).await {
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
    spec: &CliCommand,
    tool: &Value,
    pos: &[String],
    flags: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let ps = props_for(spec, tool);
    let mut valued = VALUED_RESERVED.map(str::to_owned).to_vec();
    let mut bare = BARE_RESERVED.map(str::to_owned).to_vec();
    if spec.tool == "recall" {
        bare.push(JSON_OUT.to_owned());
    }
    if let Some(s) = spec.page {
        bare.push(ALL_FLAG.to_owned());
        if s.client_side {
            valued.push("--limit".to_owned());
            valued.push("--offset".to_owned());
        }
    }
    let mut bools: Vec<String> = Vec::new();
    for (key, schema) in &ps {
        if kind(schema) == "boolean" {
            bools.push(flag(key));
        } else {
            valued.push(flag(key));
        }
    }
    let (flag_part, tail_pos) = match flags.iter().position(|f| f == "--") {
        Some(sep) => (&flags[..sep], &flags[sep + 1..]),
        None => (flags, &[][..]),
    };
    let mut all_pos: Vec<String> = pos.to_vec();
    all_pos.extend(tail_pos.iter().cloned());
    let valued: Vec<&str> = valued.iter().map(String::as_str).collect();
    let bare: Vec<&str> = bare.iter().map(String::as_str).collect();
    let bools: Vec<&str> = bools.iter().map(String::as_str).collect();
    let hint = || format!("see superaligned {} --help", spec.cmd);
    let parsed = match parse_long_with_bools(flag_part, &valued, &bare, &bools) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, hint()]),
    };
    if parsed.iter().any(|(k, _)| k == HELP) || pos.iter().any(|p| p == "-h") {
        return CommandResult::ok(help(spec, tool));
    }
    let args = match args_of(spec, tool, &all_pos, &parsed, sys) {
        Ok(a) => a,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let want_json = parsed.iter().any(|(k, _)| k == JSON_OUT);
    let show_all = parsed.iter().any(|(k, _)| k == ALL_FLAG);
    let pretty_json = spec.tool != "recall" || want_json;
    let base = match base_of(explicit_config, last_of(&parsed, "--url"), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base, sys);
    let deleted_name = (spec.tool == "graph_delete")
        .then(|| args.get("graph").and_then(Value::as_str).map(str::to_owned))
        .flatten();
    let res = match spec.page {
        Some(s) if s.client_side => {
            call_client_paginated(&base, &token, spec.tool, args, &parsed, s, show_all).await
        }
        Some(s) => {
            call_server_paginated(&base, &token, spec.tool, args, &parsed, s, show_all).await
        }
        None => call(&base, &token, spec.tool, args, pretty_json).await,
    };
    if res.exit_code == 0
        && let Some(name) = deleted_name
        && let Err(e) = clear_saved_graph_if_matches(&sys.home, &name)
    {
        return CommandResult::fail(vec![e]);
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
            Some("schema" | "ontology") => {
                return Some(ontology::run(&argv[2..], explicit_config, sys).await);
            }
            Some("create") => {
                return Some(ontology::run_graph_create(&argv[2..], explicit_config, sys).await);
            }
            Some("stats") => {
                return Some(stats::run(&argv[2..], explicit_config, sys).await);
            }
            Some("gc") => {
                return Some(gc::run(&argv[2..], explicit_config, sys).await);
            }
            _ => {}
        }
    }
    let words = argv.iter().take_while(|a| !a.starts_with("--")).count();
    let Some((spec, tool, used)) = resolve(&argv[..words]) else {
        if argv.first().map(String::as_str) == Some("graph") {
            let bad = argv.get(1).map_or("", String::as_str);
            let mut err = vec![format!("unknown graph command: {bad}")];
            err.extend(graph_help());
            return Some(CommandResult::fail(err));
        }
        return None;
    };
    if spec.tool == "graph_create" {
        return Some(ontology::run_graph_create(&argv[used..], explicit_config, sys).await);
    }
    Some(
        run_tool(
            spec,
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
mod tests;
