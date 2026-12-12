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

async fn fetch_graph_snapshot(
    server_url: &str,
    token: Option<&str>,
    graph: &str,
) -> Result<(Vec<ExportNode>, Vec<Value>), String> {
    let http = client()?;
    let base = server_url.trim_end_matches('/');

    let mut nodes: Vec<ExportNode> = Vec::new();
    let mut offset = 0usize;
    let limit = 200usize;
    for _ in 0..50 {
        let url = format!("{base}/v1/graphs/{graph}/nodes?limit={limit}&offset={offset}");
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
            serde_json::from_str(&body).map_err(|e| format!("invalid nodes JSON: {e}"))?;
        let list = parsed
            .as_array()
            .or_else(|| parsed.get("nodes").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default();
        let page_len = list.len();
        for item in &list {
            if let Some(n) = normalize_export_node(item) {
                nodes.push(n);
            }
        }
        let has_more = parsed
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(page_len >= limit);
        if !has_more || page_len == 0 {
            break;
        }
        offset += page_len;
    }

    let edges_url = format!("{base}/v1/graphs/{graph}/edges?limit=1000");
    let mut edge_req = http.get(&edges_url).timeout(REQUEST_TIMEOUT);
    if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
        edge_req = edge_req.bearer_auth(tok);
    }
    let edges = match edge_req.send().await {
        Ok(res) if res.status().is_success() => {
            let text = res.text().await.unwrap_or_default();
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.as_array()
                        .or_else(|| v.get("edges").and_then(Value::as_array))
                        .cloned()
                })
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };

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
    let mut imported = 0usize;
    for (batch_idx, chunk) in pack.nodes.chunks(25).enumerate() {
        let mut ops = Vec::with_capacity(chunk.len());
        for node in chunk {
            let mut props = node.properties.clone();
            props.insert("pack_name".to_owned(), json!(pack.name));
            props.insert("pack_sha256".to_owned(), json!(pack.sha256));
            let mut op = Map::new();
            op.insert("op".to_owned(), json!("write"));
            op.insert("content".to_owned(), json!(node.content));
            op.insert("category".to_owned(), json!(node.category));
            op.insert("origin".to_owned(), json!(format!("pack:{}", pack.name)));
            op.insert("status".to_owned(), json!("active"));
            op.insert("condition".to_owned(), json!("if_absent_by_hash"));
            op.insert("properties".to_owned(), Value::Object(props));
            if let Some(ref ws) = node.workspace {
                op.insert("workspace".to_owned(), json!(ws));
            }
            ops.push(Value::Object(op));
        }
        let body = json!({
            "idempotency_key": format!("pack:{}:{}:{batch_idx}", graph, &pack.sha256[..16.min(pack.sha256.len())]),
            "operations": ops,
        });
        let mut req = http
            .post(&apply_url)
            .header("content-type", "application/json")
            .timeout(REQUEST_TIMEOUT)
            .body(body.to_string());
        if let Some(tok) = token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(tok);
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                return CommandResult::fail(vec![format!("{server_url}: {}", failure_text(&e))]);
            }
        };
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let txt = res.text().await.unwrap_or_default();
            return CommandResult::fail(vec![format!("HTTP {status}: {}", txt.trim())]);
        }
        imported += chunk.len();
    }

    CommandResult::ok(vec![format!(
        "imported {imported} memories from pack {} into graph {graph}",
        pack.name
    )])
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
}
