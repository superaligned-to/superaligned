use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use superaligned_engine::core::content_hash::sha256_hex;

use crate::args::has;
use crate::commands::tool::{base_of, token_of};
use crate::graph_state::{active_graph, parse_graph_name};
use crate::http::{client, failure_text};
use crate::result::CommandResult;
use crate::sys::Sys;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);

const PACK_VERSION: u32 = 1;

const PAGE_LIMIT: usize = 1000;

const APPLY_CHUNK_SIZE: usize = 25;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExportNode {
    pub id: String,
    pub category: String,
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ContextPack {
    pub version: u32,
    pub name: String,
    pub graph: String,
    pub exported_at: String,
    pub sha256: String,
    pub nodes: Vec<ExportNode>,
    #[serde(default)]
    pub edges: Vec<Value>,
}

fn export_usage() -> Vec<String> {
    vec![
        "Usage: superaligned export [--format markdown|jsonl] [--out <path>] [--graph <name>] [--url <url>]".to_owned(),
        "".to_owned(),
        "Exports memories from the active local or hosted graph in a lossless portable format.".to_owned(),
    ]
}

fn pack_usage() -> Vec<String> {
    vec![
        "Usage:".to_owned(),
        "  superaligned pack export --out <file.sapack.json> [--name <label>] [--graph <name>] [--url <url>]".to_owned(),
        "  superaligned pack import <file.sapack.json> [--graph <name>] [--dry-run] [--url <url>]".to_owned(),
        "".to_owned(),
        "Create or import portable, checksum-verified Superaligned Context Packs.".to_owned(),
    ]
}

fn str_field(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn normalize_export_node(raw: &Value) -> Option<ExportNode> {
    let obj = raw.as_object()?;
    let id = str_field(obj, &["id"])?;
    let props = obj
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let content = str_field(obj, &["content", "label"])
        .or_else(|| str_field(&props, &["content", "name", "title"]))
        .unwrap_or_default();
    let category = str_field(obj, &["type", "category"])
        .or_else(|| str_field(&props, &["category"]))
        .unwrap_or_else(|| "fact".to_owned());
    let status = str_field(obj, &["status"])
        .or_else(|| str_field(&props, &["status"]))
        .unwrap_or_else(|| "active".to_owned());
    let origin = str_field(obj, &["origin"]).or_else(|| str_field(&props, &["origin"]));
    let workspace = str_field(obj, &["workspace"]).or_else(|| str_field(&props, &["workspace"]));
    let entity_ref =
        str_field(obj, &["about"]).or_else(|| str_field(&props, &["about", "entity_ref"]));
    let created_at = str_field(obj, &["created_at", "createdAt", "recorded_at"]);
    Some(ExportNode {
        id,
        category,
        content,
        status,
        origin,
        workspace,
        entity_ref,
        created_at,
        properties: props,
    })
}

async fn fetch_paged_collection(
    http: &reqwest::Client,
    server_url: &str,
    token: Option<&str>,
    graph: &str,
    collection: &str,
) -> Result<Vec<Value>, String> {
    let base = server_url.trim_end_matches('/');
    let mut items: Vec<Value> = Vec::new();
    let mut offset = 0usize;

    loop {
        let url =
            format!("{base}/v1/graphs/{graph}/{collection}?limit={PAGE_LIMIT}&offset={offset}");
        let mut req = http.get(&url).timeout(REQUEST_TIMEOUT);
        if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(tok);
        }

        let res = req.send().await.map_err(|e| {
            format!(
                "{server_url}: {}; is `superaligned serve` running there?",
                failure_text(&e)
            )
        })?;

        let status = res.status().as_u16();
        let body = res.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}: {}", body.trim()));
        }

        let parsed: Value =
            serde_json::from_str(&body).map_err(|e| format!("invalid {collection} JSON: {e}"))?;
        let page = parsed
            .as_array()
            .or_else(|| parsed.get(collection).and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        let page_len = page.len();
        items.extend(page);

        let has_more = parsed
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(page_len >= PAGE_LIMIT);
        if !has_more {
            break;
        }

        let next_offset = parsed
            .get("next_offset")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());

        match next_offset {
            Some(next) if next > offset => offset = next,
            Some(_) => break,
            None if page_len == 0 => break,
            None => offset = offset.saturating_add(page_len),
        }
    }

    Ok(items)
}

async fn fetch_graph_snapshot(
    server_url: &str,
    token: Option<&str>,
    graph: &str,
) -> Result<(Vec<ExportNode>, Vec<Value>), String> {
    let http = client()?;
    let raw_nodes = fetch_paged_collection(&http, server_url, token, graph, "nodes").await?;
    let nodes: Vec<ExportNode> = raw_nodes.iter().filter_map(normalize_export_node).collect();
    let edges = fetch_paged_collection(&http, server_url, token, graph, "edges").await?;
    Ok((nodes, edges))
}

pub fn render_markdown(graph: &str, nodes: &[ExportNode]) -> String {
    let mut grouped: BTreeMap<String, Vec<&ExportNode>> = BTreeMap::new();
    for n in nodes {
        grouped.entry(n.category.clone()).or_default().push(n);
    }
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("graph: {graph}\n"));
    out.push_str(&format!("memories: {}\n", nodes.len()));
    out.push_str("---\n\n");
    out.push_str(&format!("# Superaligned Memory Export ({graph})\n\n"));
    for (category, items) in grouped {
        out.push_str(&format!("## {category}\n\n"));
        for item in items {
            let mut meta = vec![format!("id:{}", item.id), format!("status:{}", item.status)];
            if let Some(ref ws) = item.workspace {
                meta.push(format!("workspace:{ws}"));
            }
            if let Some(ref ent) = item.entity_ref {
                meta.push(format!("about:{ent}"));
            }
            out.push_str(&format!(
                "- {} ({})\n",
                item.content.replace('\n', " "),
                meta.join(", ")
            ));
        }
        out.push('\n');
    }
    out
}

pub fn render_jsonl(nodes: &[ExportNode]) -> Result<String, String> {
    let mut lines = Vec::with_capacity(nodes.len());
    for n in nodes {
        let line = serde_json::to_string(n).map_err(|e| format!("serialize failed: {e}"))?;
        lines.push(line);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

pub fn compute_pack_checksum(nodes: &[ExportNode], edges: &[Value]) -> Result<String, String> {
    let canonical = serde_json::to_string(&json!({ "nodes": nodes, "edges": edges }))
        .map_err(|e| format!("pack checksum serialize failed: {e}"))?;
    Ok(sha256_hex(&canonical))
}

fn write_or_return(
    out_path: Option<&str>,
    cwd: &str,
    content: String,
    summary: String,
) -> CommandResult {
    match out_path {
        Some(raw) => {
            let p = Path::new(raw);
            let target = if p.is_absolute() {
                p.to_path_buf()
            } else {
                Path::new(cwd).join(p)
            };
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                return CommandResult::fail(vec![format!(
                    "could not create {}: {e}",
                    parent.display()
                )]);
            }
            if let Err(e) = std::fs::write(&target, content) {
                return CommandResult::fail(vec![format!(
                    "could not write {}: {e}",
                    target.display()
                )]);
            }
            CommandResult::ok(vec![format!("{summary} -> {}", target.display())])
        }
        None => CommandResult::ok(content.lines().map(str::to_owned).collect()),
    }
}

pub async fn run_export(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(export_usage());
    }
    let mut format = "markdown".to_owned();
    let mut out_path: Option<String> = None;
    let mut graph_arg: Option<String> = None;
    let mut url_arg: Option<String> = None;

    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        if !matches!(name, "--format" | "--out" | "--graph" | "--url") {
            return CommandResult::fail(vec![format!("unknown flag: {name}")]);
        }
        let val = match eq {
            Some(idx) => Some(tok[idx + 1..].to_owned()),
            None => argv.get(i).cloned().inspect(|_| i += 1),
        };
        let Some(v) = val.filter(|s| !s.is_empty()) else {
            return CommandResult::fail(vec![format!("{name} requires a value")]);
        };
        match name {
            "--format" => format = v.to_ascii_lowercase(),
            "--out" => out_path = Some(v),
            "--graph" => graph_arg = Some(v),
            "--url" => url_arg = Some(v),
            _ => {}
        }
    }

    if format != "markdown" && format != "jsonl" {
        return CommandResult::fail(vec![format!(
            "unsupported format {format:?} (expected markdown or jsonl)"
        )]);
    }

    let graph = match &graph_arg {
        Some(g) => match parse_graph_name(g) {
            Ok(parsed) => parsed.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    let server_url = match base_of(explicit_config, url_arg.as_deref(), sys) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&server_url, sys);

    let (nodes, _edges) = match fetch_graph_snapshot(&server_url, token.as_deref(), &graph).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let count = nodes.len();
    let body = if format == "jsonl" {
        match render_jsonl(&nodes) {
            Ok(s) => s,
            Err(e) => return CommandResult::fail(vec![e]),
        }
    } else {
        render_markdown(&graph, &nodes)
    };
    write_or_return(
        out_path.as_deref(),
        &sys.cwd,
        body,
        format!("exported {count} memories ({format}) from graph {graph}"),
    )
}

pub async fn run_pack(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if argv.is_empty() || has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(pack_usage());
    }
    let sub = argv[0].as_str();
    let rest = &argv[1..];
    match sub {
        "export" => run_pack_export(rest, explicit_config, sys).await,
        "import" => run_pack_import(rest, explicit_config, sys).await,
        other => CommandResult::fail(vec![
            format!("unknown pack subcommand: {other}"),
            "expected `pack export` or `pack import`".to_owned(),
        ]),
    }
}

async fn run_pack_export(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let mut out_path: Option<String> = None;
    let mut name_arg: Option<String> = None;
    let mut graph_arg: Option<String> = None;
    let mut url_arg: Option<String> = None;

    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        if !matches!(name, "--out" | "--name" | "--graph" | "--url") {
            return CommandResult::fail(vec![format!("unknown flag: {name}")]);
        }
        let val = match eq {
            Some(idx) => Some(tok[idx + 1..].to_owned()),
            None => argv.get(i).cloned().inspect(|_| i += 1),
        };
        let Some(v) = val.filter(|s| !s.is_empty()) else {
            return CommandResult::fail(vec![format!("{name} requires a value")]);
        };
        match name {
            "--out" => out_path = Some(v),
            "--name" => name_arg = Some(v),
            "--graph" => graph_arg = Some(v),
            "--url" => url_arg = Some(v),
            _ => {}
        }
    }

    let graph = match &graph_arg {
        Some(g) => match parse_graph_name(g) {
            Ok(parsed) => parsed.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    let server_url = match base_of(explicit_config, url_arg.as_deref(), sys) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&server_url, sys);
    let (nodes, edges) = match fetch_graph_snapshot(&server_url, token.as_deref(), &graph).await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let active_nodes: Vec<ExportNode> =
        nodes.into_iter().filter(|n| n.status == "active").collect();
    let checksum = match compute_pack_checksum(&active_nodes, &edges) {
        Ok(h) => h,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let pack = ContextPack {
        version: PACK_VERSION,
        name: name_arg.unwrap_or_else(|| graph.clone()),
        graph: graph.clone(),
        exported_at: chrono::Utc::now().to_rfc3339(),
        sha256: checksum,
        nodes: active_nodes,
        edges,
    };
    let mut rendered = match serde_json::to_string_pretty(&pack) {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![format!("pack serialize failed: {e}")]),
    };
    rendered.push('\n');
    write_or_return(
        out_path.as_deref(),
        &sys.cwd,
        rendered,
        format!(
            "packed {} active memories from graph {graph} (sha256: {})",
            pack.nodes.len(),
            &pack.sha256[..pack.sha256.len().min(12)]
        ),
    )
}

async fn run_pack_import(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let mut file_arg: Option<String> = None;
    let mut graph_arg: Option<String> = None;
    let mut url_arg: Option<String> = None;
    let mut dry_run = false;

    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if !tok.starts_with("--") {
            if file_arg.is_none() {
                file_arg = Some(tok.to_owned());
                continue;
            }
            return CommandResult::fail(vec![format!("unexpected argument: {tok}")]);
        }
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        if name == "--dry-run" {
            dry_run = true;
            continue;
        }
        if !matches!(name, "--graph" | "--url") {
            return CommandResult::fail(vec![format!("unknown flag: {name}")]);
        }
        let val = match eq {
            Some(idx) => Some(tok[idx + 1..].to_owned()),
            None => argv.get(i).cloned().inspect(|_| i += 1),
        };
        let Some(v) = val.filter(|s| !s.is_empty()) else {
            return CommandResult::fail(vec![format!("{name} requires a value")]);
        };
        match name {
            "--graph" => graph_arg = Some(v),
            "--url" => url_arg = Some(v),
            _ => {}
        }
    }

    let Some(raw_path) = file_arg else {
        return CommandResult::fail(vec!["missing pack file path".to_owned()]);
    };
    let p = Path::new(&raw_path);
    let path = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(&sys.cwd).join(p)
    };
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            return CommandResult::fail(vec![format!("could not read {}: {e}", path.display())]);
        }
    };
    let pack: ContextPack = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![format!("invalid pack JSON: {e}")]),
    };
    if pack.version != PACK_VERSION {
        return CommandResult::fail(vec![format!(
            "unsupported pack version {} (expected {PACK_VERSION})",
            pack.version
        )]);
    }
    let expected = match compute_pack_checksum(&pack.nodes, &pack.edges) {
        Ok(h) => h,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    if expected != pack.sha256 {
        return CommandResult::fail(vec![
            "context pack checksum mismatch; refusing to import corrupted bundle".to_owned(),
        ]);
    }

    let graph = match &graph_arg {
        Some(g) => match parse_graph_name(g) {
            Ok(parsed) => parsed.as_str().to_owned(),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => match active_graph(sys) {
            Ok(g) => g,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    if dry_run {
        return CommandResult::ok(vec![
            format!("pack: {} (v{})", pack.name, pack.version),
            format!("target graph: {graph}"),
            format!("verified sha256: {}", pack.sha256),
            format!("memories ready to import: {}", pack.nodes.len()),
            format!("edges ready to import: {}", pack.edges.len()),
            "dry run: no memories were imported".to_owned(),
        ]);
    }

    let server_url = match base_of(explicit_config, url_arg.as_deref(), sys) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&server_url, sys);
    let http = match client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let apply_url = format!(
        "{}/v1/graphs/{graph}/apply",
        server_url.trim_end_matches('/')
    );
    let sha16 = &pack.sha256[..16.min(pack.sha256.len())];

    let mut id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut imported = 0usize;

    for (batch_idx, chunk) in pack.nodes.chunks(APPLY_CHUNK_SIZE).enumerate() {
        let mut ops = Vec::with_capacity(chunk.len());
        for node in chunk {
            let mut props = node.properties.clone();
            props.insert("pack_name".to_owned(), json!(pack.name));
            props.insert("pack_sha256".to_owned(), json!(pack.sha256));
            let origin = match node.origin.as_deref() {
                Some("inferred") => "inferred",
                _ => "explicit",
            };
            let mut op = Map::new();
            op.insert("op".to_owned(), json!("write"));
            op.insert("content".to_owned(), json!(node.content));
            op.insert("category".to_owned(), json!(node.category));
            op.insert("origin".to_owned(), json!(origin));
            op.insert("status".to_owned(), json!("active"));
            op.insert("condition".to_owned(), json!("if_absent_by_hash"));
            op.insert("properties".to_owned(), Value::Object(props));
            if let Some(ref ws) = node.workspace {
                op.insert("workspace".to_owned(), json!(ws));
            }
            ops.push(Value::Object(op));
        }

        let body = json!({
            "idempotency_key": format!("pack:{graph}:{sha16}:{batch_idx}"),
            "operations": ops,
        });
        let parsed = match post_apply(&http, &apply_url, &server_url, token.as_deref(), &body).await
        {
            Ok(v) => v,
            Err(e) => return CommandResult::fail(vec![e]),
        };

        if let Some(results) = parsed.get("results").and_then(Value::as_array) {
            for (node, result) in chunk.iter().zip(results.iter()) {
                if let Some(target_id) = result_node_id(result) {
                    id_map.insert(node.id.clone(), target_id.to_owned());
                }
            }
        }
        imported += chunk.len();
    }

    let mut edge_ops: Vec<Value> = Vec::new();
    let mut skipped_edges = 0usize;

    for raw_edge in &pack.edges {
        match build_add_edge_op(raw_edge, &id_map) {
            Some(op) => edge_ops.push(op),
            None => skipped_edges += 1,
        }
    }

    let mut imported_edges = 0usize;
    for (batch_idx, chunk) in edge_ops.chunks(APPLY_CHUNK_SIZE).enumerate() {
        let body = json!({
            "idempotency_key": format!("pack:{graph}:{sha16}:edges:{batch_idx}"),
            "operations": chunk,
        });
        if let Err(e) = post_apply(&http, &apply_url, &server_url, token.as_deref(), &body).await {
            return CommandResult::fail(vec![e]);
        }
        imported_edges += chunk.len();
    }

    CommandResult::ok(vec![format!(
        "imported {imported} memories and {imported_edges} edges ({skipped_edges} skipped) from pack {} into graph {graph}",
        pack.name
    )])
}

async fn post_apply(
    http: &reqwest::Client,
    apply_url: &str,
    server_url: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<Value, String> {
    let mut req = http
        .post(apply_url)
        .header("content-type", "application/json")
        .timeout(REQUEST_TIMEOUT)
        .body(body.to_string());
    if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
        req = req.bearer_auth(tok);
    }

    let res = req
        .send()
        .await
        .map_err(|e| format!("{server_url}: {}", failure_text(&e)))?;
    let status = res.status().as_u16();
    let txt = res.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", txt.trim()));
    }

    serde_json::from_str(&txt).map_err(|e| format!("invalid apply JSON: {e}"))
}

fn result_node_id(result: &Value) -> Option<&str> {
    let obj = result.as_object()?;
    match obj.get("kind").and_then(Value::as_str)? {
        "written" => obj.get("id").and_then(Value::as_str),
        "deduplicated" => obj.get("kept_id").and_then(Value::as_str),
        _ => None,
    }
}

fn build_add_edge_op(raw_edge: &Value, id_map: &BTreeMap<String, String>) -> Option<Value> {
    let obj = raw_edge.as_object()?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let from = obj
        .get("from")
        .and_then(Value::as_str)
        .and_then(|id| id_map.get(id))?;
    let to = obj
        .get("to")
        .and_then(Value::as_str)
        .and_then(|id| id_map.get(id))?;

    let mut op = Map::new();
    op.insert("op".to_owned(), json!("add_edge"));
    op.insert("type".to_owned(), json!(kind));
    op.insert("from".to_owned(), json!(from));
    op.insert("to".to_owned(), json!(to));
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        op.insert("properties".to_owned(), Value::Object(props.clone()));
    }
    if let Some(valid_at) = obj.get("valid_at").and_then(Value::as_str) {
        op.insert("valid_at".to_owned(), json!(valid_at));
    }
    if let Some(invalid_at) = obj.get("invalid_at").and_then(Value::as_str) {
        op.insert("invalid_at".to_owned(), json!(invalid_at));
    }
    Some(Value::Object(op))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-export-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    #[tokio::test]
    async fn exports_markdown_jsonl_and_roundtrips_verified_context_pack() {
        let applied: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let applied_srv = std::sync::Arc::clone(&applied);

        let stub = crate::commands::test_http::serve(move |req| {
            let line = req.lines().next().unwrap_or_default();
            if line.starts_with("GET /v1/graphs/default/nodes") {
                return (
                    200,
                    json!({
                        "nodes": [
                            {
                                "id": "m1",
                                "type": "decision",
                                "content": "Use PostgreSQL 18 as primary database",
                                "status": "active",
                                "workspace": "superaligned"
                            }
                        ],
                        "has_more": false
                    })
                    .to_string(),
                );
            }
            if line.starts_with("GET /v1/graphs/default/edges") {
                return (200, json!({ "edges": [] }).to_string());
            }
            if line.starts_with("POST /v1/graphs/default/apply") {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                if let Ok(mut g) = applied_srv.lock() {
                    g.push(body);
                }
                return (200, json!({ "created": ["m2"] }).to_string());
            }
            (404, json!({ "error": "not found" }).to_string())
        })
        .await;

        let sys = temp_sys("roundtrip");

        let md = run_export(
            &strs(&["--format", "markdown", "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(md.exit_code, 0, "{:?}", md.err);
        assert!(
            md.out
                .join("\n")
                .contains("Use PostgreSQL 18 as primary database")
        );

        let jl = run_export(
            &strs(&["--format", "jsonl", "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(jl.exit_code, 0, "{:?}", jl.err);
        assert_eq!(jl.out.len(), 1);
        assert!(jl.out[0].contains("\"category\":\"decision\""));

        let pack_file = format!("{}/team.sapack.json", sys.cwd);
        let pk_exp = run_pack(
            &strs(&[
                "export",
                "--out",
                &pack_file,
                "--name",
                "backend-standards",
                "--url",
                &stub.url,
            ]),
            None,
            &sys,
        )
        .await;
        assert_eq!(pk_exp.exit_code, 0, "{:?}", pk_exp.err);
        assert!(Path::new(&pack_file).exists());

        let pk_dry = run_pack(&strs(&["import", &pack_file, "--dry-run"]), None, &sys).await;
        assert_eq!(pk_dry.exit_code, 0, "{:?}", pk_dry.err);
        assert!(pk_dry.out.join("\n").contains("verified sha256:"));

        let pk_imp = run_pack(
            &strs(&["import", &pack_file, "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(pk_imp.exit_code, 0, "{:?}", pk_imp.err);
        assert_eq!(applied.lock().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn pack_export_pages_edges_via_next_offset_and_errors_on_edge_failure() {
        let edge_queries: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let edge_queries_srv = std::sync::Arc::clone(&edge_queries);

        let stub = crate::commands::test_http::serve(move |req| {
            let line = req.lines().next().unwrap_or_default().to_owned();
            if line.starts_with("GET /v1/graphs/default/nodes") {
                return (
                    200,
                    json!({
                        "nodes": [
                            { "id": "n1", "type": "fact", "content": "Node 1", "status": "active" },
                            { "id": "n2", "type": "fact", "content": "Node 2", "status": "active" },
                            { "id": "n3", "type": "fact", "content": "Node 3", "status": "active" }
                        ],
                        "has_more": false
                    })
                    .to_string(),
                );
            }
            if line.starts_with("GET /v1/graphs/default/edges") {
                if let Ok(mut g) = edge_queries_srv.lock() {
                    g.push(line.clone());
                }
                if line.contains("offset=0") {
                    return (
                        200,
                        json!({
                            "edges": [
                                { "id": "e1", "type": "related_to", "from": "n1", "to": "n2", "properties": {} },
                                { "id": "e2", "type": "related_to", "from": "n2", "to": "n3", "properties": {} }
                            ],
                            "has_more": true,
                            "next_offset": 2
                        })
                        .to_string(),
                    );
                }
                if line.contains("offset=2") {
                    return (
                        200,
                        json!({
                            "edges": [
                                { "id": "e3", "type": "depends_on", "from": "n1", "to": "n3", "properties": { "weight": 2 } }
                            ],
                            "has_more": false
                        })
                        .to_string(),
                    );
                }
            }
            (404, json!({ "error": "not found" }).to_string())
        })
        .await;

        let sys = temp_sys("edge-paging");
        let pack_file = format!("{}/paged.sapack.json", sys.cwd);
        let res = run_pack(
            &strs(&["export", "--out", &pack_file, "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);

        let raw = std::fs::read_to_string(&pack_file).unwrap_or_default();
        let pack: ContextPack = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pack.nodes.len(), 3);
        assert_eq!(pack.edges.len(), 3);

        let queries = edge_queries
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .clone();
        assert_eq!(queries.len(), 2, "{queries:?}");
        assert!(queries[0].contains("limit=1000&offset=0"), "{}", queries[0]);
        assert!(queries[1].contains("limit=1000&offset=2"), "{}", queries[1]);

        let failing_stub = crate::commands::test_http::serve(|req| {
            let line = req.lines().next().unwrap_or_default();
            if line.starts_with("GET /v1/graphs/default/nodes") {
                return (200, json!({ "nodes": [], "has_more": false }).to_string());
            }
            if line.starts_with("GET /v1/graphs/default/edges") {
                return (500, json!({ "error": "edge store down" }).to_string());
            }
            (404, json!({ "error": "not found" }).to_string())
        })
        .await;

        let failed = run_pack(&strs(&["export", "--url", &failing_stub.url]), None, &sys).await;
        assert_eq!(failed.exit_code, 1);
        assert!(
            failed.err.join("\n").contains("HTTP 500"),
            "{:?}",
            failed.err
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn pack_import_maps_written_and_deduplicated_ids_and_replays_edges() {
        let batches: std::sync::Arc<std::sync::Mutex<Vec<Value>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let batches_srv = std::sync::Arc::clone(&batches);

        let stub = crate::commands::test_http::serve(move |req| {
            let line = req.lines().next().unwrap_or_default();
            if line.starts_with("POST /v1/graphs/default/apply") {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
                let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let is_edges = parsed
                    .get("idempotency_key")
                    .and_then(Value::as_str)
                    .is_some_and(|k| k.contains(":edges:"));
                if let Ok(mut g) = batches_srv.lock() {
                    g.push(parsed);
                }
                if is_edges {
                    return (
                        200,
                        json!({
                            "revision": 2,
                            "results": [{ "kind": "edge_added", "id": "cloud-e1" }]
                        })
                        .to_string(),
                    );
                }
                return (
                    200,
                    json!({
                        "revision": 1,
                        "results": [
                            { "kind": "written", "id": "cloud-n1", "superseded_ids": [] },
                            { "kind": "deduplicated", "kept_id": "cloud-n2" }
                        ]
                    })
                    .to_string(),
                );
            }
            (404, json!({ "error": "not found" }).to_string())
        })
        .await;

        let sys = temp_sys("edge-replay");
        let nodes = vec![
            ExportNode {
                id: "local-n1".to_owned(),
                category: "fact".to_owned(),
                content: "Primary db is Postgres".to_owned(),
                status: "active".to_owned(),
                origin: Some("explicit".to_owned()),
                workspace: Some("superaligned".to_owned()),
                entity_ref: None,
                created_at: None,
                properties: Map::new(),
            },
            ExportNode {
                id: "local-n2".to_owned(),
                category: "decision".to_owned(),
                content: "Use pnpm for workspace scripts".to_owned(),
                status: "active".to_owned(),
                origin: None,
                workspace: Some("superaligned".to_owned()),
                entity_ref: None,
                created_at: None,
                properties: Map::new(),
            },
        ];
        let edges = vec![
            json!({
                "id": "local-e1",
                "type": "supports",
                "from": "local-n1",
                "to": "local-n2",
                "properties": { "note": "verified" },
                "valid_at": "2026-01-01T00:00:00Z",
                "invalid_at": "2027-01-01T00:00:00Z"
            }),
            json!({
                "id": "local-e2",
                "type": "supports",
                "from": "local-n1",
                "to": "retracted-n3",
                "properties": {}
            }),
        ];
        let checksum = compute_pack_checksum(&nodes, &edges).unwrap_or_else(|e| panic!("{e}"));
        let pack = ContextPack {
            version: PACK_VERSION,
            name: "local-copy".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: checksum,
            nodes,
            edges,
        };
        let pack_file = format!("{}/edges.sapack.json", sys.cwd);
        std::fs::write(
            &pack_file,
            serde_json::to_string_pretty(&pack).unwrap_or_else(|e| panic!("{e}")),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let dry = run_pack(&strs(&["import", &pack_file, "--dry-run"]), None, &sys).await;
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(
            dry.out.join("\n").contains("edges ready to import: 2"),
            "{:?}",
            dry.out
        );

        let imp = run_pack(
            &strs(&["import", &pack_file, "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(imp.exit_code, 0, "{:?}", imp.err);
        assert!(
            imp.out
                .join("\n")
                .contains("imported 2 memories and 1 edges (1 skipped)"),
            "{:?}",
            imp.out
        );

        let sent = batches.lock().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(sent.len(), 2, "{:?}", *sent);

        let edge_batch = &sent[1];
        let edge_key = edge_batch
            .get("idempotency_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(edge_key.contains(":edges:0"), "{edge_key}");

        let edge_ops = edge_batch
            .get("operations")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("missing operations"));
        assert_eq!(edge_ops.len(), 1);
        assert_eq!(edge_ops[0]["op"], json!("add_edge"));
        assert_eq!(edge_ops[0]["type"], json!("supports"));
        assert_eq!(edge_ops[0]["from"], json!("cloud-n1"));
        assert_eq!(edge_ops[0]["to"], json!("cloud-n2"));
        assert_eq!(edge_ops[0]["properties"], json!({ "note": "verified" }));
        assert_eq!(edge_ops[0]["valid_at"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(edge_ops[0]["invalid_at"], json!("2027-01-01T00:00:00Z"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
