use std::io::Read as _;
use std::time::Duration;

use serde_json::{Map, Value, json};
use superaligned_engine::memory::recall_sections::{SECTIONS, SectionId};
use superaligned_engine::service::config::{load_config_file, read_config_path};

use super::gc;
use super::ontology::{self, parse_ontology_value};
use super::stats;
use crate::args::{has, last_of, parse_bool_value, parse_long, parse_long_with_bools};
use crate::cloud::{Bearer, send_failure};
use crate::graph_state::{
    DEFAULT_GRAPH, active_graph, clear_saved_graph_if_matches, parse_graph_name, read_saved_graph,
    write_saved_graph,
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

type Flag = (&'static str, &'static str, &'static str);

struct CliCommand {
    cmd: &'static str,
    aliases: &'static [&'static str],
    tool: &'static str,
    about: &'static str,
    slots: &'static [&'static str],
    needs: &'static [&'static str],
    fixed_args: &'static [(&'static str, &'static str)],
    flags: &'static [Flag],
    always_send_graph: bool,
    page: Option<PageSpec>,
}

const PLAIN: CliCommand = CliCommand {
    cmd: "",
    aliases: &[],
    tool: "",
    about: "",
    slots: &[],
    needs: &[],
    fixed_args: &[],
    flags: &[],
    always_send_graph: true,
    page: None,
};

const GRAPH: Flag = ("graph", "string", "Graph name (default: active graph)");
const ID: Flag = ("id", "string", "Id of the node or edge");
const AS_OF: Flag = ("as_of", "string", "Show the state at this ISO time");
const REVISION: Flag = ("revision", "integer", "Show the state at this revision");
const LIMIT: Flag = ("limit", "integer", "Most results to return");
const OFFSET: Flag = ("offset", "integer", "Results to skip (default: 0)");
const TIMEOUT_MS: Flag = ("timeout_ms", "integer", "Query timeout in milliseconds");

const RECALL_FLAGS: &[Flag] = &[
    (
        "workspace",
        "string",
        "Only this project and shared memories",
    ),
    ("limit", "integer", "Most memories to return"),
    (
        "asOf",
        "string",
        "Answer from what was known at this ISO time",
    ),
    ("includeArchived", "boolean", "Also use retired memories"),
    GRAPH,
    ("prompt", "string", ""),
    ("sessionKey", "string", ""),
    ("principal", "string", ""),
    ("agent", "string", ""),
    ("includePlaybooks", "boolean", ""),
    ("channels", "array", ""),
    ("contextTags", "object", ""),
    ("taskContext", "string", ""),
    ("strictWorkspace", "boolean", ""),
    ("minRelevance", "number", ""),
    ("includeCandidates", "boolean", ""),
    ("withMemories", "boolean", ""),
    ("includeSource", "boolean", ""),
    ("includeContext", "boolean", ""),
    ("trace", "boolean", ""),
];

const WALK_FLAGS: &[Flag] = &[
    ("id", "string", "Id to start from"),
    ("seeds", "array", "Ids to start from"),
    ("edge_types", "array", "Only follow these edge types"),
    ("edge_weights", "object", "Weight per edge type"),
    (
        "direction",
        "string",
        "outgoing, incoming or both (default: outgoing)",
    ),
    ("max_hops", "integer", "Most steps to walk"),
    ("beam_width", "integer", "Most nodes to follow per step"),
    ("min_score", "number", "Lowest score to keep"),
    ("hop_decay", "number", "Score factor per step"),
    ("max_nodes", "integer", "Most nodes to visit"),
    ("max_edges", "integer", "Most edges to follow"),
    GRAPH,
    REVISION,
    AS_OF,
];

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

const CLI_COMMANDS: &[CliCommand] = &[
    CliCommand {
        cmd: "recall",
        tool: "recall",
        about: "Ask your memory a question. Prints the memories and playbooks that fit it.",
        slots: &["prompt"],
        needs: &["prompt"],
        flags: RECALL_FLAGS,
        always_send_graph: false,
        ..PLAIN
    },
    CliCommand {
        cmd: "graph list",
        tool: "graph_list",
        about: "List your graphs.",
        always_send_graph: false,
        page: Some(GRAPH_PAGE),
        ..PLAIN
    },
    CliCommand {
        cmd: "graph create",
        tool: "graph_create",
        about: "Create a graph.",
        slots: &["name"],
        needs: &["name"],
        flags: &[
            ("name", "string", "Name of the new graph"),
            (
                "schema",
                "file|spec",
                "Schema YAML file (imported as <name>_schema), or default, none, metamodel, <profile>, <profile>@<rev>, or JSON",
            ),
        ],
        always_send_graph: false,
        ..PLAIN
    },
    CliCommand {
        cmd: "graph get",
        tool: "graph_get",
        about: "Print a graph's name, schema and revision as JSON.",
        slots: &["graph"],
        flags: &[GRAPH],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph rename",
        tool: "graph_rename",
        about: "Rename a graph.",
        slots: &["graph", "name"],
        needs: &["graph", "name"],
        flags: &[
            ("graph", "string", "Graph to rename"),
            ("name", "string", "New name"),
        ],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph delete",
        tool: "graph_delete",
        about: "Delete a graph with everything in it.",
        slots: &["graph"],
        flags: &[GRAPH],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph show",
        aliases: &["graph stats"],
        tool: "graph_stats",
        slots: &["graph"],
        flags: &[GRAPH],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph gc",
        tool: "graph_gc",
        slots: &["graph"],
        flags: &[GRAPH],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph apply",
        aliases: &["graph batch"],
        tool: "batch",
        about: "Apply a list of graph operations as one change.",
        slots: &["operations"],
        needs: &["operations"],
        flags: &[
            ("operations", "array", "Operations to apply, in order"),
            ("idempotency_key", "string", "Key that makes a repeat safe"),
            ("session_key", "string", "Session the change belongs to"),
            ("agent", "string", "Agent that makes the change"),
            GRAPH,
        ],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph nodes list",
        tool: "list",
        about: "List the nodes of a graph as JSON.",
        flags: &[
            ("type", "string", "Only this node type"),
            GRAPH,
            REVISION,
            AS_OF,
            LIMIT,
            OFFSET,
        ],
        page: Some(NODE_PAGE),
        ..PLAIN
    },
    CliCommand {
        cmd: "graph node get",
        tool: "get",
        about: "Print one node as JSON.",
        slots: &["id"],
        needs: &["id"],
        flags: &[ID, GRAPH, REVISION, AS_OF],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph node erase",
        tool: "forget",
        about: "Erase one node for good.",
        slots: &["id"],
        needs: &["id"],
        flags: &[ID, GRAPH],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph edges list",
        tool: "list",
        about: "List the edges of a graph as JSON.",
        fixed_args: &[("kind", "edges")],
        flags: &[
            ("type", "string", "Only this edge type"),
            ("from", "string", "Only edges from this node"),
            ("to", "string", "Only edges to this node"),
            GRAPH,
            REVISION,
            AS_OF,
            LIMIT,
            OFFSET,
        ],
        page: Some(EDGE_PAGE),
        ..PLAIN
    },
    CliCommand {
        cmd: "graph edge get",
        tool: "get",
        about: "Print one edge as JSON.",
        slots: &["id"],
        needs: &["id"],
        fixed_args: &[("kind", "edge")],
        flags: &[ID, GRAPH, REVISION, AS_OF],
        ..PLAIN
    },
    CliCommand {
        cmd: "graph search lexical",
        aliases: &["graph search-lexical"],
        tool: "search",
        about: "Find nodes that contain the exact words.",
        slots: &["query"],
        needs: &["query"],
        flags: &[
            ("query", "string", "Words to find"),
            ("session_key", "string", "Session whose task adds hits"),
            ("workspace", "string", "Project whose task adds hits"),
            ("task_context", "boolean", "Let the current task add hits"),
            GRAPH,
            LIMIT,
            OFFSET,
            REVISION,
            AS_OF,
            TIMEOUT_MS,
        ],
        page: Some(HIT_PAGE),
        ..PLAIN
    },
    CliCommand {
        cmd: "graph query",
        tool: "list",
        about: "Find nodes by type and property values.",
        flags: &[
            ("type", "string", "Only this node type"),
            ("about", "string", "Only nodes about this entity"),
            ("workspace", "string", "Only this project"),
            ("where", "object", "Filter on property values"),
            ("order_by", "string", "Property to sort by"),
            ("order", "string", "asc or desc"),
            GRAPH,
            LIMIT,
            OFFSET,
            REVISION,
            AS_OF,
            TIMEOUT_MS,
        ],
        page: Some(NODE_PAGE),
        ..PLAIN
    },
    CliCommand {
        cmd: "graph traverse",
        tool: "neighbors",
        about: "Walk the links from one or more nodes.",
        slots: &["seeds"],
        flags: WALK_FLAGS,
        ..PLAIN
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

fn flag(key: &str) -> String {
    if key == "workspace" {
        return "--project".to_owned();
    }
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

fn resolve(words: &[String]) -> Option<(&'static CliCommand, usize)> {
    (1..=words.len()).rev().find_map(|n| {
        let candidate = normalize_cmd_words(&words[..n].join(" "));
        CLI_COMMANDS
            .iter()
            .find(|spec| {
                std::iter::once(&spec.cmd)
                    .chain(spec.aliases)
                    .any(|name| normalize_cmd_words(name) == candidate)
            })
            .map(|spec| (spec, n))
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

fn coerce(key: &str, kind: &str, raw: &str) -> Result<Value, String> {
    if key == "schema" {
        return parse_ontology_value(raw, true);
    }
    let f = flag(key);
    match kind {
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
    pos: &[String],
    parsed: &[(String, String)],
    sys: &Sys,
) -> Result<Map<String, Value>, String> {
    let kind_of = |key: &str| {
        spec.flags
            .iter()
            .find(|(k, _, _)| *k == key)
            .map(|(_, kind, _)| *kind)
    };
    let mut args = match last_of(parsed, "--input") {
        None => Map::new(),
        Some(raw) => match serde_json::from_str::<Value>(&text_of(raw)?) {
            Ok(Value::Object(m)) => m,
            _ => return Err("--input takes a JSON object".to_owned()),
        },
    };
    let slots = spec.slots;
    let one_text = slots.len() == 1 && slots[0] != "graph" && kind_of(slots[0]) == Some("string");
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
        if let Some(kind) = kind_of(key) {
            args.insert((*key).to_owned(), coerce(key, kind, raw)?);
        }
    }
    for (f, raw) in parsed {
        if let Some((key, kind, _)) = spec.flags.iter().find(|(k, _, _)| flag(k) == *f) {
            args.insert((*key).to_owned(), coerce(key, kind, raw)?);
        }
    }
    for (k, v) in spec.fixed_args {
        args.insert((*k).to_owned(), json!(v));
    }
    if !args.contains_key("graph") && kind_of("graph").is_some() {
        let active = active_graph(sys)?;
        if spec.always_send_graph || active != DEFAULT_GRAPH {
            args.insert("graph".to_owned(), json!(active));
        }
    }
    if spec.tool == "recall" && !args.contains_key("withMemories") {
        args.insert("withMemories".to_owned(), Value::Bool(true));
    }
    let missing: Vec<String> = spec
        .needs
        .iter()
        .filter(|k| !args.contains_key(**k))
        .map(|k| flag(k))
        .collect();
    if !missing.is_empty() {
        if spec.tool == "recall" {
            return Err(
                "superaligned recall needs a question, e.g. superaligned recall \"when do we ship?\"; see superaligned recall --help"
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
    resolve(words).map(|(spec, _)| help(spec))
}

pub(crate) fn graph_create_help() -> Vec<String> {
    help_for_words(&["graph create".to_owned()]).unwrap_or_default()
}

fn help(spec: &CliCommand) -> Vec<String> {
    let pos: String = spec
        .slots
        .iter()
        .map(|s| match *s {
            "graph" if !spec.needs.contains(s) => " [graph]".to_owned(),
            "prompt" => " <question>".to_owned(),
            s => format!(" <{s}>"),
        })
        .collect();
    let usage_lines = vec![format!("{}{pos} [options]", spec.cmd)];
    let mut options: Vec<(String, String)> = Vec::new();
    for (key, kind, about) in spec.flags.iter().filter(|(_, _, about)| !about.is_empty()) {
        let left = match *kind {
            "boolean" => flag(key),
            kind => format!("{} <{kind}>", flag(key)),
        };
        let right = match spec.page.and_then(|s| s.default_limit) {
            _ if spec.needs.contains(key) => format!("Required. {about}"),
            Some(def) if *key == "limit" => format!("{about} (default: {def})"),
            _ => (*about).to_owned(),
        };
        options.push((left, right));
    }
    if let Some(s) = spec.page {
        if s.client_side {
            options.push((
                "--limit <integer>".to_owned(),
                format!("Most {} to return (default: {DEFAULT_PAGE_LIMIT})", s.label),
            ));
            options.push((
                "--offset <integer>".to_owned(),
                format!("{} to skip (default: 0)", s.label),
            ));
        }
        options.push((ALL_FLAG.to_owned(), "Return all results".to_owned()));
    }
    if spec.tool == "recall" {
        options.push((
            JSON_OUT.to_owned(),
            "Print the full JSON response".to_owned(),
        ));
    }
    if spec.tool == "graph_create" {
        options.push((USE_FLAG.to_owned(), "Make it the active graph".to_owned()));
    }
    options.push((
        "--input <obj|@file|->".to_owned(),
        "Pass all arguments as one JSON object".to_owned(),
    ));
    options.push(("--url <url>".to_owned(), "Server base URL".to_owned()));
    options.push(("--config <path>".to_owned(), "Config file path".to_owned()));
    options.push(("-h, --help".to_owned(), "Print help".to_owned()));
    let takes_json = spec
        .flags
        .iter()
        .any(|(_, kind, about)| !about.is_empty() && matches!(*kind, "array" | "object"));
    let note = takes_json.then_some(
        "Array and object values take JSON, @file, or - for stdin; an array also takes a,b,c.",
    );
    crate::help::render_dynamic_page(&usage_lines, spec.about, &options, note, None)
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
        return CommandResult::fail(vec![e, "see superaligned graph use --help".to_owned()]);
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
    pos: &[String],
    flags: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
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
    for (key, kind, _) in spec.flags {
        if *kind == "boolean" {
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
        return CommandResult::ok(help(spec));
    }
    let args = match args_of(spec, &all_pos, &parsed, sys) {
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
    let name_of = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
    let deleted_name = name_of("graph").filter(|_| spec.tool == "graph_delete");
    let renamed = name_of("graph")
        .zip(name_of("name"))
        .filter(|_| spec.tool == "graph_rename");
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
    if res.exit_code == 0
        && let Some((old, new)) = renamed
        && read_saved_graph(&sys.home).is_some_and(|saved| saved == old)
        && let Err(e) = write_saved_graph(&sys.home, &new)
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
            Some("show" | "stats") => {
                return Some(stats::run(&argv[2..], explicit_config, sys).await);
            }
            Some("gc") => {
                return Some(gc::run(&argv[2..], explicit_config, sys).await);
            }
            _ => {}
        }
    }
    let words = argv.iter().take_while(|a| !a.starts_with("--")).count();
    let Some((spec, used)) = resolve(&argv[..words]) else {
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
