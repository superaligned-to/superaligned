use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use superaligned_engine::core::access::GraphName;

use crate::daemon::worker_log_path;
use crate::http::{client, failure_text};

const GRAPH_STATS_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LOG_SCAN_BYTES: u64 = 512 * 1024;
const STARVED_ROUTE_RATIO: u64 = 10;
const WORKSPACE_COUNT_LIMIT: u64 = 1000;

const HARD_ERROR_MARKERS: &[&str] = &[
    "parse extraction json",
    "timed out",
    "status 4",
    "status 5",
    "error:",
    "failed",
    "invalid request",
    "unavailable",
    "refused",
    "gave up",
];

const SOFT_ERROR_MARKERS: &[&str] = &["connection"];

const INFO_MARKERS: &[&str] = &["listening on", "started", "ready", "flushed"];

const WORKER_START_MARKER: &str = "superaligned-worker: started ";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RoutedGraphState {
    Missing,
    Empty,
    Active {
        nodes: u64,
        edges: u64,
        revision: i64,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RoutedGraphStatus {
    pub graph: String,
    #[serde(flatten)]
    pub state: RoutedGraphState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WorkerLogSummary {
    pub path: Option<String>,
    pub error_count: usize,
    pub last_error: Option<String>,
}

pub async fn inspect_routed_graphs(
    server_url: &str,
    token: Option<&str>,
    graphs: &[String],
) -> Option<Vec<RoutedGraphStatus>> {
    if graphs.is_empty() {
        return None;
    }
    let http = client().ok()?;
    let base = server_url.trim_end_matches('/');
    let auth_token = token.map(str::trim).filter(|t| !t.is_empty());
    let mut results = Vec::with_capacity(graphs.len());

    for (idx, graph) in graphs.iter().enumerate() {
        if GraphName::parse(graph).is_none() {
            results.push(RoutedGraphStatus {
                graph: graph.clone(),
                state: RoutedGraphState::Unavailable {
                    reason: "invalid graph name".to_owned(),
                },
            });
            continue;
        }
        let url = format!("{base}/v1/graphs/{graph}/stats");
        let mut req = http.get(&url).timeout(GRAPH_STATS_TIMEOUT);
        if let Some(tok) = auth_token {
            req = req.bearer_auth(tok);
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if idx == 0 {
                    return None;
                }
                results.push(RoutedGraphStatus {
                    graph: graph.clone(),
                    state: RoutedGraphState::Unavailable {
                        reason: failure_text(&e),
                    },
                });
                break;
            }
        };
        let status = res.status().as_u16();
        let state = match status {
            404 => RoutedGraphState::Missing,
            200 => {
                let body = res.text().await.unwrap_or_default();
                match serde_json::from_str::<Value>(&body) {
                    Ok(parsed) => {
                        let nodes = parsed.get("nodes").and_then(Value::as_u64).unwrap_or(0);
                        let edges = parsed.get("edges").and_then(Value::as_u64).unwrap_or(0);
                        let revision = parsed.get("revision").and_then(Value::as_i64).unwrap_or(0);
                        if nodes == 0 && revision <= 0 {
                            RoutedGraphState::Empty
                        } else {
                            RoutedGraphState::Active {
                                nodes,
                                edges,
                                revision,
                            }
                        }
                    }
                    Err(_) => RoutedGraphState::Unavailable {
                        reason: "invalid stats JSON".to_owned(),
                    },
                }
            }
            other => RoutedGraphState::Unavailable {
                reason: format!("HTTP {other}"),
            },
        };
        results.push(RoutedGraphStatus {
            graph: graph.clone(),
            state,
        });
    }

    Some(results)
}

fn is_worker_error_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if HARD_ERROR_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if INFO_MARKERS.iter().any(|m| lower.contains(m)) {
        return false;
    }
    SOFT_ERROR_MARKERS.iter().any(|m| lower.contains(m))
}

fn scan_log_file(path: &Path) -> Option<(usize, Option<String>)> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let truncated = len > MAX_LOG_SCAN_BYTES;
    if truncated {
        file.seek(SeekFrom::Start(len - MAX_LOG_SCAN_BYTES)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let text = if truncated {
        raw.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        raw.as_ref()
    };

    let mut error_count = 0usize;
    let mut last_error: Option<String> = None;
    for line in text.lines() {
        if line.trim_start().starts_with(WORKER_START_MARKER) {
            error_count = 0;
            last_error = None;
            continue;
        }
        if is_worker_error_line(line) {
            error_count += 1;
            last_error = Some(line.trim().to_owned());
        }
    }
    Some((error_count, last_error))
}

#[must_use]
pub fn inspect_worker_log(home: &str, state_dir: &str) -> WorkerLogSummary {
    let primary = worker_log_path(home);
    let primary_scan = scan_log_file(Path::new(&primary));
    let primary_exists = primary_scan.is_some();
    if let Some((error_count, last_error)) = primary_scan
        && error_count > 0
    {
        return WorkerLogSummary {
            path: Some(primary),
            error_count,
            last_error,
        };
    }

    let secondary = Path::new(state_dir)
        .join("worker.log")
        .to_string_lossy()
        .into_owned();
    if secondary != primary
        && let Some((error_count, last_error)) = scan_log_file(Path::new(&secondary))
        && (error_count > 0 || !primary_exists)
    {
        return WorkerLogSummary {
            path: Some(secondary),
            error_count,
            last_error,
        };
    }

    if primary_exists {
        return WorkerLogSummary {
            path: Some(primary),
            error_count: 0,
            last_error: None,
        };
    }

    WorkerLogSummary::default()
}

fn route_workspace(key: &str) -> Option<String> {
    key.trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty() && *s != "~")
        .map(str::to_owned)
}

async fn count_workspace_nodes(
    http: &reqwest::Client,
    base: &str,
    token: Option<&str>,
    graph: &str,
    workspace: &str,
) -> Option<(u64, bool)> {
    let mut req = http
        .post(format!("{base}/v1/graphs/{graph}/query"))
        .timeout(GRAPH_STATS_TIMEOUT)
        .json(&serde_json::json!({
            "where": {"workspace": workspace},
            "limit": WORKSPACE_COUNT_LIMIT
        }));
    if let Some(tok) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let body: Value = res.json().await.ok()?;
    let n = body.get("nodes").and_then(Value::as_array)?.len();
    let more = body
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some((u64::try_from(n).unwrap_or(u64::MAX), more))
}

pub async fn starved_route_warnings(
    server_url: &str,
    token: Option<&str>,
    default_graph: &str,
    routes: &BTreeMap<String, String>,
    statuses: &[RoutedGraphStatus],
    doctor_prefix: bool,
) -> Vec<String> {
    let Ok(http) = client() else {
        return Vec::new();
    };
    let base = server_url.trim_end_matches('/');
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (key, graph) in routes {
        if graph == default_graph {
            continue;
        }
        let Some(ws) = route_workspace(key) else {
            continue;
        };
        if !seen.insert((ws.clone(), graph.clone())) {
            continue;
        }
        let routed = match statuses
            .iter()
            .find(|s| &s.graph == graph)
            .map(|s| &s.state)
        {
            Some(RoutedGraphState::Active { nodes, .. }) => *nodes,
            Some(RoutedGraphState::Empty | RoutedGraphState::Missing) => 0,
            _ => continue,
        };
        let Some((held, more)) =
            count_workspace_nodes(&http, base, token, default_graph, &ws).await
        else {
            continue;
        };
        if held == 0 || routed.saturating_mul(STARVED_ROUTE_RATIO) >= held {
            continue;
        }
        let plus = if more { "+" } else { "" };
        out.push(format!(
            "{prefix}: workspace '{ws}' routes to graph '{graph}' ({routed} node(s)) while default graph '{default_graph}' holds {held}{plus} node(s) for it; sessions there recall only user-level kinds from '{default_graph}'"
        ));
    }
    out
}

#[must_use]
pub fn routed_graph_warnings(
    statuses: &[RoutedGraphStatus],
    server_url: &str,
    doctor_prefix: bool,
) -> Vec<String> {
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    let mut out = Vec::new();
    for item in statuses {
        match &item.state {
            RoutedGraphState::Missing => {
                out.push(format!(
                    "{prefix}: routed graph '{}' does not exist on server ({server_url})",
                    item.graph
                ));
            }
            RoutedGraphState::Empty => {
                out.push(format!(
                    "{prefix}: routed graph '{}' has 0 nodes (zero writes recorded)",
                    item.graph
                ));
            }
            RoutedGraphState::Active { .. } | RoutedGraphState::Unavailable { .. } => {}
        }
    }
    out
}

#[must_use]
pub fn version_mismatch_warning(worker: &str, server: &str) -> Option<String> {
    let (w, s) = (
        worker.trim_start_matches('v'),
        server.trim_start_matches('v'),
    );
    (w != s).then(|| {
        format!(
            "worker: warning: superaligned-worker v{w} does not match superaligned v{s}; run `superaligned update` or `superaligned service install`"
        )
    })
}

#[must_use]
pub fn worker_log_warning(summary: &WorkerLogSummary, doctor_prefix: bool) -> Option<String> {
    if summary.error_count == 0 {
        return None;
    }
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    let src = summary.path.as_deref().unwrap_or("worker.log");
    let mut line = format!(
        "{prefix}: worker log ({src}) has {} recent error(s)",
        summary.error_count
    );
    if let Some(ref last) = summary.last_error {
        line.push_str(&format!("; last: {last}"));
    }
    Some(line)
}
