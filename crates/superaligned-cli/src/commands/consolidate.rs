use std::time::Duration;

use serde_json::{Value, json};
use superaligned_engine::core::access::GraphName;

use crate::args::{has, last_of, parse_long};
use crate::commands::tool::{base_of, token_of};
use crate::http::client as http_client;
use crate::result::CommandResult;
use crate::sys::Sys;

const CONSOLIDATE_TIMEOUT: Duration = Duration::from_secs(60);

fn consolidate_usage() -> Vec<String> {
    crate::help::for_topic("consolidate")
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
    let base_url = match base_of(explicit_config, last_of(&parsed, "--url"), sys) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let token = token_of(&base_url, sys);
    let url = format!("{base_url}/v1/internal/graphs/{graph}/consolidate");

    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let req = client
        .post(&url)
        .timeout(CONSOLIDATE_TIMEOUT)
        .json(&json!({ "dryRun": dry_run, "limit": limit }));
    let resp = match token.send(req).await {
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

    CommandResult::ok(format_consolidate(&val, graph))
}

pub(crate) fn format_consolidate(val: &Value, graph: &str) -> Vec<String> {
    let count = |k: &str| val.get(k).and_then(Value::as_u64).unwrap_or(0);
    let is_dry = val.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let mode = if is_dry { " (dry run)" } else { "" };
    vec![
        format!("memories in graph {graph}{mode}:"),
        format!(
            "  confirmed by repeats:    {} ({} joined)",
            count("candidatesPromoted"),
            count("candidatesMerged")
        ),
        format!(
            "  seen in more sessions:   {}",
            count("candidatesCorroborated")
        ),
        format!(
            "  groups of repeats:       {} ({} memories replaced)",
            count("duplicateClustersMerged"),
            count("duplicatesSuperseded")
        ),
        format!(
            "  contradictions linked:   {}",
            count("contradictionsLinked")
        ),
        format!("  expired and paused:      {}", count("dormantMarked")),
        format!("  playbooks joined:        {}", count("playbooksMerged")),
        format!("  changes in total:        {}", count("opsApplied")),
    ]
}
