use std::path::Path;

pub use superaligned_migrate::{ContextPack, ExportNode, render_markdown};
use superaligned_migrate::{
    EndpointConfig, RetryPolicy, export_pack, fetch_export_nodes, import_pack, read_bounded_file,
    validate_endpoint_url, verify_pack,
};

const MAX_PACK_BYTES: u64 = 128 * 1024 * 1024;

use crate::args::{has, without};
use crate::commands::migrate::with_token;
use crate::commands::tool::{base_of, token_of};
use crate::graph_state::{active_graph, parse_graph_name};
use crate::result::CommandResult;
use crate::sys::Sys;

pub(crate) fn is_pack(raw: &str, cwd: &str) -> bool {
    raw.ends_with(".sapack.json")
        || (raw.ends_with(".json")
            && read_bounded_file(&Path::new(cwd).join(raw), MAX_PACK_BYTES, "context pack")
                .is_ok_and(|text| serde_json::from_str::<ContextPack>(&text).is_ok()))
}

pub fn render_jsonl(nodes: &[ExportNode]) -> Result<String, String> {
    superaligned_migrate::render_jsonl(nodes).map_err(|e| e.to_string())
}

pub fn compute_pack_checksum(
    nodes: &[ExportNode],
    edges: &[serde_json::Value],
) -> Result<String, String> {
    superaligned_migrate::compute_pack_checksum(nodes, edges).map_err(|e| e.to_string())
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
        return CommandResult::ok(crate::help::for_topic("export"));
    }
    if has(argv, "--pack") {
        return run_pack_export(&without(argv, "--pack"), explicit_config, sys).await;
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
        Ok(u) => match validate_endpoint_url(&u) {
            Ok(valid) => valid,
            Err(e) => return CommandResult::fail(vec![e.to_string()]),
        },
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let nodes = match with_token(&token_of(&server_url, sys), async |token| {
        let ep = EndpointConfig::new(&server_url, token);
        fetch_export_nodes(&ep, &graph, RetryPolicy::default()).await
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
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
    let sub = argv.first().map_or("export", String::as_str);
    if argv.is_empty() || has(argv, "--help") || has(argv, "-h") {
        let topic = if sub == "import" { "import" } else { "export" };
        return CommandResult::ok(crate::help::for_topic(topic));
    }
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
    let mut include_candidates = false;
    let mut include_history = false;

    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        let eq = tok.find('=');
        let name = eq.map_or(tok, |idx| &tok[..idx]);
        if name == "--include-candidates" {
            if eq.is_some() {
                return CommandResult::fail(vec!["--include-candidates takes no value".to_owned()]);
            }
            include_candidates = true;
            continue;
        }
        if name == "--include-history" {
            if eq.is_some() {
                return CommandResult::fail(vec!["--include-history takes no value".to_owned()]);
            }
            include_history = true;
            continue;
        }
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
        Ok(u) => match validate_endpoint_url(&u) {
            Ok(valid) => valid,
            Err(e) => return CommandResult::fail(vec![e.to_string()]),
        },
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let pack = match with_token(&token_of(&server_url, sys), async |token| {
        export_pack(
            &EndpointConfig::new(&server_url, token),
            &graph,
            name_arg.as_deref(),
            include_candidates,
            include_history,
            RetryPolicy::default(),
        )
        .await
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };

    let mut rendered = match serde_json::to_string_pretty(&pack) {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![format!("pack serialize failed: {e}")]),
    };
    rendered.push('\n');
    let summary = if pack.entities.is_empty() {
        format!(
            "packed {} active memories from graph {graph} (sha256: {})",
            pack.nodes.len(),
            &pack.sha256[..pack.sha256.len().min(12)]
        )
    } else {
        format!(
            "packed {} entities and {} memories from graph {graph} (sha256: {})",
            pack.entities.len(),
            pack.nodes.len(),
            &pack.sha256[..pack.sha256.len().min(12)]
        )
    };
    write_or_return(out_path.as_deref(), &sys.cwd, rendered, summary)
}

pub(crate) async fn run_pack_import(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let mut file_arg: Option<String> = None;
    let mut graph_arg: Option<String> = None;
    let mut url_arg: Option<String> = None;
    let mut dry_run = false;
    let mut scrub_pii = false;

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
        if name == "--remove-personal-data" {
            scrub_pii = true;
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
    let raw = match read_bounded_file(&path, MAX_PACK_BYTES, "context pack") {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };
    let pack: ContextPack = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![format!("invalid pack JSON: {e}")]),
    };
    if let Err(err) = verify_pack(&pack) {
        let msg = match err {
            superaligned_migrate::MigrateError::ChecksumMismatch { .. } => {
                "context pack checksum mismatch; refusing to import corrupted bundle".to_owned()
            }
            other => other.to_string(),
        };
        return CommandResult::fail(vec![msg]);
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
        let mut lines = vec![
            format!("pack: {} (v{})", pack.name, pack.version),
            format!("target graph: {graph}"),
            format!("verified sha256: {}", pack.sha256),
        ];
        if !pack.entities.is_empty() {
            lines.push(format!("entities ready to import: {}", pack.entities.len()));
        }
        lines.push(format!("memories ready to import: {}", pack.nodes.len()));
        lines.push(format!("edges ready to import: {}", pack.edges.len()));
        lines.push("dry run: no memories were imported".to_owned());
        return CommandResult::ok(lines);
    }

    let server_url = match base_of(explicit_config, url_arg.as_deref(), sys) {
        Ok(u) => match validate_endpoint_url(&u) {
            Ok(valid) => valid,
            Err(e) => return CommandResult::fail(vec![e.to_string()]),
        },
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let report = match with_token(&token_of(&server_url, sys), async |token| {
        let ep = EndpointConfig::new(&server_url, token);
        import_pack(&ep, &graph, &pack, scrub_pii, RetryPolicy::default()).await
    })
    .await
    {
        Ok(r) => r,
        Err(e) => return CommandResult::fail(vec![e.to_string()]),
    };

    let entities_total = report.entities_imported + report.entities_deduplicated;
    let memories_total = report.memories_imported + report.memories_deduplicated;
    let edges_total = report.edges_imported + report.edges_deduplicated;

    let msg = if entities_total == 0 {
        format!(
            "imported {memories_total} memories and {edges_total} edges ({} skipped) from pack {} into graph {graph}",
            report.edges_skipped, pack.name
        )
    } else {
        format!(
            "imported {entities_total} entities, {memories_total} memories, and {edges_total} edges ({} skipped) from pack {} into graph {graph}",
            report.edges_skipped, pack.name
        )
    };
    let mut lines = vec![msg];
    if let Some(reason) = &report.first_refusal {
        let noun = if report.refused == 1 { "item" } else { "items" };
        lines.push(format!(
            "the server refused {} {noun}, the rest was imported; first reason: {reason}",
            report.refused
        ));
    }
    CommandResult::ok(lines)
}

#[cfg(test)]
mod tests {
    use aclp_hooks::cloud::{SESSION_ENDED, now_secs};
    use serde_json::{Map, Value, json};
    use superaligned_migrate::{PACK_VERSION, PACK_VERSION_V1};

    use super::*;
    use crate::args::strs;
    use crate::commands::test_cloud::{FakeCloud, bearer, sign_in, token_requests};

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
    async fn an_export_runs_again_after_a_401_and_stops_when_the_session_ended() {
        let (cloud, stub) = FakeCloud::start().await;
        let sys = temp_sys("refused");
        sign_in(&sys.home, &stub.url, "refresh-0", now_secs() + 3000);
        cloud.accept_only("revoked-elsewhere");
        let args = strs(&["--url", &stub.url]);
        let res = run_export(&args, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(res.out.join("\n").contains("memory from the cloud"));
        assert_eq!(token_requests(&stub).len(), 1);
        let used: Vec<String> = stub
            .requests()
            .iter()
            .filter(|r| r.starts_with("GET /v1/graphs/default/nodes"))
            .map(|r| bearer(r))
            .collect();
        assert_eq!(used, ["access-0", "access-1"]);

        sign_in(&sys.home, &stub.url, "refresh-used", now_secs() + 3000);
        let ended = run_export(&args, None, &sys).await;
        assert_eq!(ended.exit_code, 1);
        assert!(ended.err.join("\n").contains(SESSION_ENDED));

        let _ = std::fs::remove_dir_all(&sys.home);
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
        let pk_exp = run_export(
            &strs(&[
                "--pack",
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
        assert_eq!(applied.lock().unwrap_or_else(|e| panic!("{e}")).len(), 1);

        let renamed = format!("{}/team.json", sys.cwd);
        std::fs::copy(&pack_file, &renamed).unwrap_or_else(|e| panic!("{e}"));
        for file in [&pack_file, &renamed] {
            let args = strs(&[file, "--dry-run"]);
            let dry = crate::commands::import::run_import(&args, None, &sys).await;
            assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
            assert!(dry.out.join("\n").contains("verified sha256:"));
        }
        let other = format!("{}/other.json", sys.cwd);
        std::fs::write(&other, "{\"version\": 1}").unwrap_or_else(|e| panic!("{e}"));
        assert!(!is_pack(&other, &sys.cwd));
        assert!(!is_pack("team.md", &sys.cwd));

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
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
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
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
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
            version: PACK_VERSION_V1,
            name: "local-copy".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: checksum,
            nodes,
            entities: Vec::new(),
            edges,
            ontology: None,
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
        assert_eq!(edge_ops[0]["condition"], json!("if_absent"));
        assert_eq!(edge_ops[0]["from"], json!("cloud-n1"));
        assert_eq!(edge_ops[0]["to"], json!("cloud-n2"));
        assert_eq!(edge_ops[0]["properties"], json!({ "note": "verified" }));
        assert_eq!(edge_ops[0]["valid_at"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(edge_ops[0]["invalid_at"], json!("2027-01-01T00:00:00Z"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    fn mixed_pack(sys: &Sys) -> String {
        let nodes: Vec<ExportNode> = (0..4)
            .map(|i| ExportNode {
                id: format!("mem-{i}"),
                category: "fact".to_owned(),
                content: format!("Fact number {i}"),
                status: "active".to_owned(),
                origin: None,
                workspace: None,
                entity_ref: None,
                created_at: None,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                properties: Map::new(),
            })
            .collect();
        let entities = vec![
            json!({ "id": "pb-1", "type": "playbook", "properties": { "name": "Deploy API", "workspace": "core" } }),
            json!({ "id": "step-1", "type": "step", "properties": { "title": "Build", "action": "cargo build", "order": 1 } }),
            json!({ "id": "svc-1", "type": "service", "properties": { "name": "api" } }),
        ];
        let edges = vec![
            json!({ "id": "e1", "type": "supports", "from": "mem-0", "to": "mem-1" }),
            json!({ "id": "e2", "type": "starts_at", "from": "pb-1", "to": "step-1" }),
            json!({ "id": "e3", "type": "depends_on", "from": "pb-1", "to": "svc-1" }),
        ];
        let sha256 =
            superaligned_migrate::compute_pack_checksum_v2(&nodes, &entities, &edges, None)
                .unwrap_or_else(|e| panic!("{e}"));
        let pack = ContextPack {
            version: PACK_VERSION,
            name: "mixed".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256,
            nodes,
            entities,
            edges,
            ontology: None,
        };
        let file = format!("{}/mixed.sapack.json", sys.cwd);
        std::fs::write(&file, serde_json::to_string(&pack).unwrap_or_default())
            .unwrap_or_else(|e| panic!("{e}"));
        file
    }

    async fn refusing_stub(refuse: &'static str, status: u16) -> crate::commands::test_http::Stub {
        crate::commands::test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let ops = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|v| v["operations"].as_array().cloned())
                .unwrap_or_default();
            if ops.iter().any(|op| op.to_string().contains(refuse)) {
                return (
                    status,
                    json!({ "error": format!("refused {refuse}") }).to_string(),
                );
            }
            let results: Vec<Value> = ops
                .iter()
                .map(|op| {
                    let kind = match op["op"].as_str() {
                        Some("write") => "written",
                        Some("add_edge") => "edge_added",
                        _ => "node_added",
                    };
                    let name = op["properties"]["name"]
                        .as_str()
                        .or_else(|| op["properties"]["title"].as_str())
                        .or_else(|| op["content"].as_str())
                        .unwrap_or("edge");
                    json!({ "kind": kind, "id": format!("cloud {name}") })
                })
                .collect();
            (
                200,
                json!({ "revision": 1, "results": results }).to_string(),
            )
        })
        .await
    }

    fn sent_ops(stub: &crate::commands::test_http::Stub) -> Vec<Value> {
        let reqs = stub.reqs.lock().unwrap_or_else(|e| panic!("{e}"));
        reqs.iter()
            .filter_map(|r| serde_json::from_str::<Value>(r.split("\r\n\r\n").nth(1)?).ok())
            .flat_map(|v| v["operations"].as_array().cloned().unwrap_or_default())
            .collect()
    }

    #[tokio::test]
    async fn pack_import_links_playbooks_to_their_steps_before_it_sends_memories() {
        let stub = refusing_stub("nothing here is refused", 400).await;
        let sys = temp_sys("pack-order");
        let file = mixed_pack(&sys);
        let imp = run_pack(&strs(&["import", &file, "--url", &stub.url]), None, &sys).await;
        assert_eq!(imp.exit_code, 0, "{:?}", imp.err);
        assert_eq!(imp.out.len(), 1, "{:?}", imp.out);

        let ops = sent_ops(&stub);
        let at = |want: &str| {
            ops.iter()
                .position(|op| op.to_string().contains(want))
                .unwrap_or_else(|| panic!("{want} was not sent: {ops:?}"))
        };
        assert!(at("starts_at") < at("Fact number 0"), "{ops:?}");
        assert!(at("Fact number 3") < at("supports"), "{ops:?}");
        assert_eq!(ops[at("starts_at")]["from"], json!("cloud Deploy API"));
        assert_eq!(ops[at("starts_at")]["to"], json!("cloud Build"));
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn pack_import_skips_only_what_the_server_refuses() {
        for (refuse, imported, skipped) in [
            (
                "\"service\"",
                "imported 2 entities, 4 memories, and 2 edges",
                "(1 skipped)",
            ),
            (
                "Fact number 2",
                "imported 3 entities, 3 memories, and 3 edges",
                "(0 skipped)",
            ),
            (
                "starts_at",
                "imported 3 entities, 4 memories, and 2 edges",
                "(0 skipped)",
            ),
        ] {
            let stub = refusing_stub(refuse, 400).await;
            let sys = temp_sys("pack-refused");
            let file = mixed_pack(&sys);
            let imp = run_pack(&strs(&["import", &file, "--url", &stub.url]), None, &sys).await;
            assert_eq!(imp.exit_code, 0, "{refuse}: {:?}", imp.err);
            let out = imp.out.join("\n");
            assert!(out.contains(imported), "{refuse}: {out}");
            assert!(out.contains(skipped), "{refuse}: {out}");
            assert!(out.contains("refused 1 item,"), "{refuse}: {out}");
            assert!(out.contains(&format!("refused {refuse}")), "{out}");
            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[tokio::test]
    async fn pack_import_stops_on_other_errors_and_when_everything_is_refused() {
        for (refuse, status, reason) in [
            ("Fact number 2", 401, "HTTP 401"),
            ("Fact number 2", 500, "HTTP 500"),
            ("op", 400, "nothing was imported"),
        ] {
            let stub = refusing_stub(refuse, status).await;
            let sys = temp_sys("pack-stop");
            let file = mixed_pack(&sys);
            let imp = run_pack(&strs(&["import", &file, "--url", &stub.url]), None, &sys).await;
            assert_eq!(imp.exit_code, 1, "{status}: {:?}", imp.out);
            assert!(imp.err.join("\n").contains(reason), "{:?}", imp.err);
            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[tokio::test]
    async fn pack_preserves_entities_playbooks_timestamps_and_custom_properties() {
        let batches: std::sync::Arc<std::sync::Mutex<Vec<Value>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let batches_srv = std::sync::Arc::clone(&batches);

        let stub = crate::commands::test_http::serve(move |req| {
            let line = req.lines().next().unwrap_or_default();
            if line.starts_with("GET /v1/graphs/default/nodes") {
                return (
                    200,
                    json!({
                        "nodes": [
                            {
                                "id": "ent-1",
                                "type": "person",
                                "properties": { "name": "Alice Chen", "role": "staff" },
                                "provenance": { "agent": "cursor" }
                            },
                            {
                                "id": "pb-1",
                                "type": "playbook",
                                "properties": { "name": "Deploy API", "workspace": "core" },
                                "provenance": {}
                            },
                            {
                                "id": "step-1",
                                "type": "step",
                                "properties": { "title": "Build", "action": "cargo build", "order": 1 },
                                "provenance": {}
                            },
                            {
                                "id": "mem-1",
                                "type": "principle",
                                "content": "Always snapshot before migrating",
                                "valid_at": "2026-01-01T00:00:00Z",
                                "properties": {
                                    "status": "active",
                                    "pinned": true,
                                    "custom_tag": "infra"
                                },
                                "provenance": { "agent": "claude-code" }
                            }
                        ],
                        "has_more": false
                    })
                    .to_string(),
                );
            }
            if line.starts_with("GET /v1/graphs/default/edges") {
                return (
                    200,
                    json!({
                        "edges": [
                            {
                                "id": "e1",
                                "type": "starts_at",
                                "from": "pb-1",
                                "to": "step-1",
                                "properties": {},
                                "provenance": {}
                            }
                        ],
                        "has_more": false
                    })
                    .to_string(),
                );
            }
            if line.starts_with("POST /v1/graphs/default/apply") {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
                let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let key = parsed
                    .get("idempotency_key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if let Ok(mut g) = batches_srv.lock() {
                    g.push(parsed);
                }
                if key.contains(":entities:") {
                    return (
                        200,
                        json!({
                            "revision": 1,
                            "results": [
                                { "kind": "node_added", "id": "c-ent-1" },
                                { "kind": "node_added", "id": "c-pb-1" },
                                { "kind": "node_added", "id": "c-step-1" }
                            ]
                        })
                        .to_string(),
                    );
                }
                if key.contains(":edges:") {
                    return (
                        200,
                        json!({
                            "revision": 3,
                            "results": [{ "kind": "edge_added", "id": "c-e1" }]
                        })
                        .to_string(),
                    );
                }
                return (
                    200,
                    json!({
                        "revision": 2,
                        "results": [{ "kind": "written", "id": "c-mem-1", "superseded_ids": [] }]
                    })
                    .to_string(),
                );
            }
            (404, json!({ "error": "not found" }).to_string())
        })
        .await;

        let sys = temp_sys("lossless-pack");
        let pack_file = format!("{}/lossless.sapack.json", sys.cwd);
        let exp = run_pack(
            &strs(&["export", "--out", &pack_file, "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(exp.exit_code, 0, "{:?}", exp.err);

        let raw = std::fs::read_to_string(&pack_file).unwrap_or_default();
        let pack: ContextPack = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pack.entities.len(), 3);
        assert_eq!(pack.nodes.len(), 1);
        assert_eq!(pack.edges.len(), 1);
        assert_eq!(
            pack.nodes[0].valid_at.as_deref(),
            Some("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            pack.nodes[0].properties.get("custom_tag"),
            Some(&json!("infra"))
        );

        let imp = run_pack(
            &strs(&["import", &pack_file, "--url", &stub.url]),
            None,
            &sys,
        )
        .await;
        assert_eq!(imp.exit_code, 0, "{:?}", imp.err);
        let sent = batches.lock().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(sent.len(), 3, "{:?}", *sent);
        assert_eq!(sent[0]["operations"][0]["op"], json!("add_node"));
        assert_eq!(
            sent[0]["operations"][0]["condition"],
            json!("if_absent_by_name")
        );
        assert_eq!(sent[1]["operations"][0]["op"], json!("add_edge"));
        assert_eq!(sent[1]["operations"][0]["condition"], json!("if_absent"));
        assert_eq!(sent[2]["operations"][0]["op"], json!("write"));
        assert_eq!(
            sent[2]["operations"][0]["valid_at"],
            json!("2026-01-01T00:00:00Z")
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
