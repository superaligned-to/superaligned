use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use superaligned_engine::core::access::GraphName;

use crate::cloud::Bearer;
use crate::daemon::worker_log_path;
use crate::http::client;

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
const MAX_USEFULNESS_BYTES: u64 = 2 * 1024 * 1024;
const IGNORED_MIN_INJECTIONS: u64 = 20;
const MIN_PENALTY_FACTOR: f64 = 0.25;
const COOLDOWN_DECAY_SECS: i64 = 7 * 86_400;
const EMBEDDINGS_WARNING_MARKERS: &[&str] = &[
    "embeddings backend unreachable",
    "embeddings backend slow or unreachable",
    "falling back to bm25",
    "keyword-only (bm25)",
];
pub const SPOOL_BACKLOG_THRESHOLD: usize = 50;
pub const SPOOL_STALL_SECS: i64 = 3600;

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
    pub embeddings_warning_count: usize,
    pub last_embeddings_warning: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SpoolHealth {
    pub waiting_sessions: usize,
    pub oldest_waiting_at: Option<String>,
    pub last_learned_at: Option<String>,
    pub stalled_secs: Option<i64>,
    pub backlog: bool,
    pub stalled: bool,
}

pub async fn inspect_routed_graphs(
    server_url: &str,
    token: &Bearer,
    graphs: &[String],
) -> Option<Vec<RoutedGraphStatus>> {
    if graphs.is_empty() {
        return None;
    }
    let http = client().ok()?;
    let base = server_url.trim_end_matches('/');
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
        let res = match token
            .send(http.get(&url).timeout(GRAPH_STATS_TIMEOUT))
            .await
        {
            Ok(r) => r,
            Err(e) => {
                if idx == 0 {
                    return None;
                }
                results.push(RoutedGraphStatus {
                    graph: graph.clone(),
                    state: RoutedGraphState::Unavailable { reason: e },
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

fn is_embeddings_warning_line(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    !lower.is_empty() && EMBEDDINGS_WARNING_MARKERS.iter().any(|m| lower.contains(m))
}

struct LogScan {
    error_count: usize,
    last_error: Option<String>,
    embeddings_warning_count: usize,
    last_embeddings_warning: Option<String>,
}

pub(crate) fn read_tail_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let truncated = len > max_bytes;
    if truncated {
        file.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let text = if truncated {
        raw.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        raw.as_ref()
    };
    Some(text.to_owned())
}

fn scan_log_file(path: &Path) -> Option<LogScan> {
    let text = read_tail_bounded(path, MAX_LOG_SCAN_BYTES)?;

    let mut error_count = 0usize;
    let mut last_error: Option<String> = None;
    let mut embeddings_warning_count = 0usize;
    let mut last_embeddings_warning: Option<String> = None;
    for line in text.lines() {
        if line.contains(WORKER_START_MARKER) {
            error_count = 0;
            last_error = None;
            embeddings_warning_count = 0;
            last_embeddings_warning = None;
            continue;
        }
        if is_embeddings_warning_line(line) {
            embeddings_warning_count += 1;
            last_embeddings_warning = Some(line.trim().to_owned());
        }
        if is_worker_error_line(line) {
            error_count += 1;
            last_error = Some(line.trim().to_owned());
        }
    }
    Some(LogScan {
        error_count,
        last_error,
        embeddings_warning_count,
        last_embeddings_warning,
    })
}

fn has_log_findings(scan: &LogScan) -> bool {
    scan.error_count > 0 || scan.embeddings_warning_count > 0
}

#[must_use]
pub fn inspect_worker_log(home: &str, state_dir: &str) -> WorkerLogSummary {
    let primary = worker_log_path(home);
    let primary_scan = scan_log_file(Path::new(&primary));
    let primary_exists = primary_scan.is_some();
    if let Some(scan) = primary_scan
        && has_log_findings(&scan)
    {
        return WorkerLogSummary {
            path: Some(primary),
            error_count: scan.error_count,
            last_error: scan.last_error,
            embeddings_warning_count: scan.embeddings_warning_count,
            last_embeddings_warning: scan.last_embeddings_warning,
        };
    }

    let secondary = Path::new(state_dir)
        .join("worker.log")
        .to_string_lossy()
        .into_owned();
    if secondary != primary
        && let Some(scan) = scan_log_file(Path::new(&secondary))
        && (has_log_findings(&scan) || !primary_exists)
    {
        return WorkerLogSummary {
            path: Some(secondary),
            error_count: scan.error_count,
            last_error: scan.last_error,
            embeddings_warning_count: scan.embeddings_warning_count,
            last_embeddings_warning: scan.last_embeddings_warning,
        };
    }

    if primary_exists {
        return WorkerLogSummary {
            path: Some(primary),
            error_count: 0,
            last_error: None,
            embeddings_warning_count: 0,
            last_embeddings_warning: None,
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
    token: &Bearer,
    graph: &str,
    workspace: &str,
) -> Option<(u64, bool)> {
    let req = http
        .post(format!("{base}/v1/graphs/{graph}/query"))
        .timeout(GRAPH_STATS_TIMEOUT)
        .json(&serde_json::json!({
            "where": {"workspace": workspace},
            "limit": WORKSPACE_COUNT_LIMIT
        }));
    let res = token.send(req).await.ok()?;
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
    token: &Bearer,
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
            "worker: warning: superaligned-worker v{w} does not match superaligned v{s}; run `superaligned update` or `superaligned start`"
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

#[must_use]
pub fn worker_embeddings_warning(
    summary: &WorkerLogSummary,
    doctor_prefix: bool,
) -> Option<String> {
    if summary.embeddings_warning_count == 0 {
        return None;
    }
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    let src = summary.path.as_deref().unwrap_or("worker.log");
    let mut line = format!(
        "{prefix}: worker log ({src}) has {} embeddings fallback warning(s) (recall degraded to keyword-only BM25)",
        summary.embeddings_warning_count
    );
    if let Some(ref last) = summary.last_embeddings_warning {
        line.push_str(&format!("; last: {last}"));
    }
    Some(line)
}

#[derive(Deserialize)]
struct SpoolTurnMeta {
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    cloud: bool,
}

fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw).ok().map(|dt| dt.to_utc())
}

fn read_last_learned_at(state_dir: &Path) -> Option<DateTime<Utc>> {
    let raw = std::fs::read_to_string(state_dir.join("learning.json")).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    parse_rfc3339_utc(doc.get("last_learned_at").and_then(Value::as_str)?)
}

#[must_use]
pub fn inspect_spool_health(state_dir: &Path, now: DateTime<Utc>) -> SpoolHealth {
    inspect_spool_health_for(state_dir, now, false, None)
}

#[must_use]
pub fn inspect_spool_health_for(
    state_dir: &Path,
    now: DateTime<Utc>,
    cloud_only: bool,
    last_learned_fallback: Option<&str>,
) -> SpoolHealth {
    let mut sessions = BTreeSet::new();
    let mut oldest: Option<DateTime<Utc>> = None;
    if let Ok(file) = File::open(state_dir.join("spool.jsonl")) {
        let reader = BufReader::new(file);
        for line in reader.lines() {
            let Ok(line) = line else {
                continue;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(meta) = serde_json::from_str::<SpoolTurnMeta>(trimmed) else {
                continue;
            };
            if cloud_only && !meta.cloud {
                continue;
            }
            if let Some(session) = meta.session
                && !session.trim().is_empty()
            {
                sessions.insert(session);
            }
            if let Some(at) = meta.at
                && let Some(utc) = parse_rfc3339_utc(&at)
            {
                oldest = Some(match oldest {
                    Some(prev) if prev <= utc => prev,
                    _ => utc,
                });
            }
        }
    }
    let waiting_sessions = sessions.len();
    let last_learned = last_learned_fallback
        .and_then(parse_rfc3339_utc)
        .or_else(|| read_last_learned_at(state_dir));
    let stalled_secs = if waiting_sessions > 0 {
        oldest.map(|old| {
            let since = match last_learned {
                Some(last) if last > old => last,
                _ => old,
            };
            now.signed_duration_since(since).num_seconds().max(0)
        })
    } else {
        None
    };
    let backlog = waiting_sessions > SPOOL_BACKLOG_THRESHOLD;
    let stalled = stalled_secs.is_some_and(|s| s > SPOOL_STALL_SECS);
    SpoolHealth {
        waiting_sessions,
        oldest_waiting_at: oldest.map(|dt| dt.to_rfc3339()),
        last_learned_at: last_learned.map(|dt| dt.to_rfc3339()),
        stalled_secs,
        backlog,
        stalled,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IgnoredMemory {
    pub id: String,
    pub label: String,
    pub injected_count: u64,
    pub used_count: u64,
    #[serde(default)]
    pub workspace: Option<String>,
    pub cooling_down: bool,
    pub penalty_factor: f64,
    pub pinned: bool,
}

#[derive(Debug, Default, Deserialize)]
struct PersistedRollingState {
    #[serde(default)]
    items: BTreeMap<String, PersistedRollingStat>,
}

#[derive(Debug, Default, Deserialize)]
struct PersistedRollingStat {
    #[serde(default)]
    injected_count: u64,
    #[serde(default)]
    used_count: u64,
    #[serde(default)]
    cooldown_started_at: Option<i64>,
    #[serde(default)]
    label: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    pinned: bool,
}

fn penalty_factor_for(stat: &PersistedRollingStat, now_secs: i64) -> f64 {
    if stat.pinned || stat.used_count > 0 || stat.injected_count < IGNORED_MIN_INJECTIONS {
        return 1.0;
    }
    let Some(started_at) = stat.cooldown_started_at else {
        return 1.0;
    };
    let elapsed = now_secs.saturating_sub(started_at);
    if elapsed >= COOLDOWN_DECAY_SECS {
        return 1.0;
    }
    let ratio = (elapsed.max(0) as f64) / (COOLDOWN_DECAY_SECS as f64);
    (MIN_PENALTY_FACTOR + (1.0 - MIN_PENALTY_FACTOR) * ratio).clamp(MIN_PENALTY_FACTOR, 1.0)
}

#[must_use]
pub fn load_ignored_memories_offline(
    state_dir: &Path,
    limit: usize,
    now_secs: i64,
) -> Vec<IgnoredMemory> {
    if limit == 0 {
        return Vec::new();
    }
    let path = state_dir.join("usefulness.json");
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_USEFULNESS_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || (buf.len() as u64) > MAX_USEFULNESS_BYTES
    {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<PersistedRollingState>(&buf) else {
        return Vec::new();
    };
    let mut out: Vec<IgnoredMemory> = parsed
        .items
        .into_iter()
        .filter_map(|(id, stat)| {
            if stat.pinned || stat.used_count > 0 || stat.injected_count < IGNORED_MIN_INJECTIONS {
                return None;
            }
            let penalty_factor = penalty_factor_for(&stat, now_secs);
            Some(IgnoredMemory {
                id,
                label: stat.label,
                injected_count: stat.injected_count,
                used_count: stat.used_count,
                workspace: stat.workspace,
                cooling_down: penalty_factor < 1.0,
                penalty_factor,
                pinned: stat.pinned,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.cooling_down
            .cmp(&a.cooling_down)
            .then_with(|| b.injected_count.cmp(&a.injected_count))
            .then_with(|| a.id.cmp(&b.id))
    });
    out.truncate(limit);
    out
}

#[must_use]
pub fn format_ignored_memories(items: &[IgnoredMemory], indent: &str) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let state = if item.cooling_down {
                format!("cooling down {:.2}x", item.penalty_factor)
            } else {
                "recovered".to_owned()
            };
            let ws = item
                .workspace
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| format!(" [{s}]"))
                .unwrap_or_default();
            let label = if item.label.trim().is_empty() {
                ""
            } else {
                item.label.trim()
            };
            if label.is_empty() {
                format!(
                    "{indent}{} ({}x injected, {} used, {state}){ws}",
                    item.id, item.injected_count, item.used_count
                )
            } else {
                format!(
                    "{indent}{} ({}x injected, {} used, {state}){ws} \"{label}\"",
                    item.id, item.injected_count, item.used_count
                )
            }
        })
        .collect()
}

#[must_use]
pub fn ignored_memories_warning(items: &[IgnoredMemory], doctor_prefix: bool) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    Some(format!(
        "{prefix}: {} chronically ignored memory(ies) with 0 reuse (run `superaligned status --verbose` to inspect)",
        items.len()
    ))
}

#[must_use]
pub fn spool_warnings(health: &SpoolHealth, doctor_prefix: bool) -> Vec<String> {
    let prefix = if doctor_prefix {
        "worker: warning"
    } else {
        "warning"
    };
    let mut out = Vec::new();
    if health.backlog {
        out.push(format!(
            "{prefix}: learning queue backlog has {} waiting session(s) (threshold: {SPOOL_BACKLOG_THRESHOLD})",
            health.waiting_sessions
        ));
    }
    if health.stalled {
        let secs = health.stalled_secs.unwrap_or(0);
        let mins = secs / 60;
        let oldest = health.oldest_waiting_at.as_deref().unwrap_or("unknown");
        out.push(format!(
            "{prefix}: learning queue stalled for {mins}m ({} waiting session(s), oldest turn: {oldest})",
            health.waiting_sessions
        ));
    }
    out
}
