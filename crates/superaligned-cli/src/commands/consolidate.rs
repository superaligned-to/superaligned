use std::path::Path;
use std::time::Duration;

use bfm_engine::core::access::GraphName;
use bfm_engine::service::config::read_config_path;
use serde_json::{Value, json};

use crate::args::{has, last_of, parse_long};
use crate::commands::init::listen_port_from_config;
use crate::http::client as http_client;
use crate::result::CommandResult;
use crate::sys::Sys;

const CONSOLIDATE_TIMEOUT: Duration = Duration::from_secs(60);

fn consolidate_usage() -> Vec<String> {
    crate::help::for_topic("consolidate")
}

fn resolve_server_url(
    explicit_url: Option<&str>,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> String {
    if let Some(u) = explicit_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.trim_end_matches('/').to_owned();
    }
    let cfg_path = explicit_config
        .map(str::to_owned)
        .or_else(|| read_config_path(&[], &sys.cwd, &sys.home).ok())
        .unwrap_or_else(|| bfm_engine::service::config::home_config_path(&sys.home));
    let port = listen_port_from_config(Path::new(&cfg_path));
    format!("http://127.0.0.1:{port}")
}

pub async fn run_consolidate(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(consolidate_usage());
    }
    let parsed = match parse_long(
        argv,
        &["--graph", "--limit", "--url"],
        &["--dry-run", "--json"],
    ) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(consolidate_usage());
            return CommandResult::fail(err);
        }
    };
    let graph = last_of(&parsed, "--graph").unwrap_or("default");
    if GraphName::parse(graph).is_none() {
        return CommandResult::fail(vec![format!("invalid graph name: {graph:?}")]);
    }
    let limit = match last_of(&parsed, "--limit") {
        None => 100usize,
        Some(raw) => match raw.trim().parse::<usize>() {
            Ok(n) if (1..=1000).contains(&n) => n,
            _ => {
                return CommandResult::fail(vec![
                    "--limit must be an integer in [1, 1000]".to_owned(),
                ]);
            }
        },
    };
    let dry_run = parsed.iter().any(|(k, _)| k == "--dry-run");
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let base_url = resolve_server_url(last_of(&parsed, "--url"), explicit_config, sys);
    let url = format!("{base_url}/v1/internal/graphs/{graph}/consolidate");

    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let resp = match client
        .post(&url)
        .timeout(CONSOLIDATE_TIMEOUT)
        .json(&json!({ "dryRun": dry_run, "limit": limit }))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => return CommandResult::fail(vec![format!("request to {url} failed: {e}")]),
    };
    let status = resp.status();
    let val: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![format!("invalid JSON from {url}: {e}")]),
    };
    if !status.is_success() {
        return CommandResult::fail(vec![format!("HTTP {status}: {val}")]);
    }
    if as_json {
        let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
        return CommandResult::ok(vec![text]);
    }

    let get_u64 = |k: &str| val.get(k).and_then(Value::as_u64).unwrap_or(0);
    let mode = if dry_run { " (dry run)" } else { "" };
    CommandResult::ok(vec![
        format!("consolidation on graph {graph}{mode}:"),
        format!(
            "  candidates promoted:   {} ({} merged)",
            get_u64("candidatesPromoted"),
            get_u64("candidatesMerged")
        ),
        format!(
            "  duplicates merged:     {} clusters ({} superseded)",
            get_u64("duplicateClustersMerged"),
            get_u64("duplicatesSuperseded")
        ),
        format!(
            "  contradictions linked: {}",
            get_u64("contradictionsLinked")
        ),
        format!("  ephemeral dormant:     {}", get_u64("dormantMarked")),
        format!("  operations applied:    {}", get_u64("opsApplied")),
    ])
}
