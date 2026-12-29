use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use tokio::task::JoinSet;

use super::{
    Applied, CheckpointEntry, CheckpointMap, ExecutionMode, ImportItem, ItemKind, apply_item,
    checkpoint_key, imported_entry, retract_dropped, save_checkpoint,
};
use crate::http::client;

pub(super) const DEFAULT_API_MAX_CONCURRENCY: usize = 8;
pub(super) const DEFAULT_HARNESS_MAX_CONCURRENCY: usize = 4;

#[must_use]
pub(super) fn default_max_concurrency(mode: &ExecutionMode) -> usize {
    match mode {
        ExecutionMode::Passthrough { .. } => DEFAULT_API_MAX_CONCURRENCY,
        ExecutionMode::Worker { provider, .. } => {
            if provider.eq_ignore_ascii_case("openai") {
                DEFAULT_API_MAX_CONCURRENCY
            } else {
                DEFAULT_HARNESS_MAX_CONCURRENCY
            }
        }
    }
}

#[must_use]
pub(super) fn resolve_max_concurrency(
    cli_override: Option<usize>,
    worker_max_concurrency: Option<usize>,
    mode: &ExecutionMode,
) -> usize {
    cli_override
        .or(worker_max_concurrency)
        .unwrap_or_else(|| default_max_concurrency(mode))
        .max(1)
}

#[must_use]
pub fn effective_concurrency(queue_len: usize, max_concurrency: usize) -> usize {
    if queue_len <= 2 || max_concurrency <= 1 {
        return 1;
    }
    queue_len.div_ceil(2).clamp(1, max_concurrency)
}

#[must_use]
pub fn is_throttle_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("504")
        || lower.contains("503")
}

#[must_use]
pub fn is_quota_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("usage limit")
        || lower.contains("usage_limit")
        || lower.contains("weekly limit")
        || lower.contains("hit your limit")
        || lower.contains("limit reached")
        || lower.contains("quota")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptiveWindow {
    current_limit: usize,
    max_limit: usize,
    consecutive_ok: usize,
}

impl AdaptiveWindow {
    #[must_use]
    pub fn new(initial_limit: usize) -> Self {
        let limit = initial_limit.max(1);
        Self {
            current_limit: limit,
            max_limit: limit,
            consecutive_ok: 0,
        }
    }

    #[must_use]
    pub fn current_limit(&self) -> usize {
        self.current_limit
    }

    pub fn record_success(&mut self) {
        if self.current_limit < self.max_limit {
            self.consecutive_ok += 1;
            if self.consecutive_ok >= 2 {
                self.current_limit = (self.current_limit + 1).min(self.max_limit);
                self.consecutive_ok = 0;
            }
        } else {
            self.consecutive_ok = 0;
        }
    }

    pub fn record_error(&mut self, err: &str) {
        self.consecutive_ok = 0;
        if is_throttle_error(err) {
            self.current_limit = (self.current_limit / 2).max(1);
        }
    }
}

pub(super) struct ExecutionOutcome {
    pub imported_docs: usize,
    pub imported_sessions: usize,
    pub failures: Vec<String>,
}

type Joined = (usize, ImportItem, Result<Option<Applied>, String>);

struct Dropped {
    idx: usize,
    item: ImportItem,
    ids: Vec<String>,
}

fn record_import(
    checkpoint: &mut CheckpointMap,
    item: &ImportItem,
    server: &str,
    graph: &str,
    applied: Option<Applied>,
) -> Vec<String> {
    let previous = imported_entry(checkpoint, item, server, graph)
        .map(|e| (e.written.clone(), e.shared.clone()))
        .unwrap_or_default();
    let mut dropped = Vec::new();
    let (written, shared) = match applied {
        None => previous,
        Some(applied) => {
            let (own, shared): (Vec<String>, Vec<String>) = applied
                .kept
                .into_iter()
                .partition(|id| previous.0.contains(id) || applied.written.contains(id));
            let mut written = applied.written;
            written.extend(own);
            written.sort();
            written.dedup();
            dropped = previous.0;
            dropped.retain(|id| !written.contains(id) && !shared.contains(id));
            if item.kind == ItemKind::Session {
                written.append(&mut dropped);
            }
            (written, shared)
        }
    };
    checkpoint.remove(&item.source_key);
    checkpoint.insert(
        checkpoint_key(item, server),
        CheckpointEntry {
            sha256: if dropped.is_empty() {
                item.sha256.clone()
            } else {
                String::new()
            },
            graph: graph.to_owned(),
            imported_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            written: written.into_iter().chain(dropped.clone()).collect(),
            shared,
        },
    );
    dropped
}

async fn retract_all_dropped(
    http: &reqwest::Client,
    mode: &ExecutionMode,
    graph: &str,
    dropped: Vec<Dropped>,
    ckpt_path: &Path,
    checkpoint: &mut CheckpointMap,
) -> Vec<(usize, String)> {
    let ExecutionMode::Passthrough { server_url, token } = mode else {
        return Vec::new();
    };
    let mut failures = Vec::new();
    let server = mode.server();
    for Dropped { idx, item, ids } in dropped {
        let own_key = checkpoint_key(&item, &server);
        let mut failed = None;
        for id in &ids {
            let used_elsewhere = checkpoint.iter().any(|(key, e)| {
                *key != own_key
                    && e.graph == graph
                    && (e.written.contains(id) || e.shared.contains(id))
            });
            if !used_elsewhere
                && let Err(e) =
                    retract_dropped(http, server_url, token, graph, &item.display_path, id).await
            {
                failed = Some(e);
                break;
            }
            if let Some(entry) = checkpoint.get_mut(&own_key) {
                entry.written.retain(|w| w != id);
            }
        }
        match failed {
            Some(e) => failures.push((
                idx,
                format!(
                    "{}: the new text is saved, but older text could not be retracted: {e}",
                    item.display_path
                ),
            )),
            None => {
                if let Some(entry) = checkpoint.get_mut(&own_key) {
                    entry.sha256.clone_from(&item.sha256);
                }
            }
        }
        if let Err(e) = save_checkpoint(ckpt_path, checkpoint) {
            failures.push((
                idx,
                format!("checkpoint save failed after {}: {e}", item.display_path),
            ));
        }
    }
    failures
}

pub(super) async fn execute_pending_items(
    mut pending: VecDeque<(usize, ImportItem)>,
    effective: usize,
    mode: &ExecutionMode,
    target_graph: &str,
    ckpt_path: &Path,
    checkpoint: &mut CheckpointMap,
    on_done: &mut (dyn FnMut(usize) + Send),
) -> Result<ExecutionOutcome, String> {
    if pending.is_empty() {
        return Ok(ExecutionOutcome {
            imported_docs: 0,
            imported_sessions: 0,
            failures: Vec::new(),
        });
    }

    let shared_http = match mode {
        ExecutionMode::Passthrough { .. } => Some(client()?),
        ExecutionMode::Worker { .. } => None,
    };
    let shared_mode = Arc::new(mode.clone());
    let shared_graph: Arc<str> = Arc::from(target_graph);
    let server = mode.server();

    let mut window = AdaptiveWindow::new(effective);
    let mut join_set: JoinSet<Joined> = JoinSet::new();
    let mut imported_docs = 0usize;
    let mut imported_sessions = 0usize;
    let mut done = 0usize;
    let mut indexed_failures: Vec<(usize, String)> = Vec::new();
    let mut all_dropped: Vec<Dropped> = Vec::new();

    while !pending.is_empty() || !join_set.is_empty() {
        while join_set.len() < window.current_limit()
            && let Some((idx, item)) = pending.pop_front()
        {
            let task_mode = Arc::clone(&shared_mode);
            let task_graph = Arc::clone(&shared_graph);
            let task_http = shared_http.clone();
            let previous = imported_entry(checkpoint, &item, &server, target_graph)
                .map(|e| e.written.clone())
                .unwrap_or_default();
            join_set.spawn(async move {
                let res = apply_item(
                    &task_mode,
                    task_http.as_ref(),
                    &task_graph,
                    &item,
                    &previous,
                )
                .await;
                (idx, item, res)
            });
        }

        let Some(joined) = join_set.join_next().await else {
            break;
        };
        match joined {
            Ok((idx, item, Ok(applied))) => {
                window.record_success();
                match item.kind {
                    ItemKind::Doc => imported_docs += 1,
                    ItemKind::Session => imported_sessions += 1,
                }
                let ids = record_import(checkpoint, &item, &server, target_graph, applied);
                if let Err(e) = save_checkpoint(ckpt_path, checkpoint) {
                    indexed_failures.push((
                        idx,
                        format!("checkpoint save failed after {}: {e}", item.display_path),
                    ));
                }
                if !ids.is_empty() {
                    all_dropped.push(Dropped { idx, item, ids });
                }
            }
            Ok((idx, item, Err(e))) => {
                window.record_error(&e);
                if is_quota_error(&e) && !pending.is_empty() {
                    indexed_failures.push((
                        usize::MAX,
                        format!(
                            "import stopped: provider usage limit reached; {} item(s) not attempted, re-run after the limit resets to continue",
                            pending.len()
                        ),
                    ));
                    pending.clear();
                }
                indexed_failures.push((idx, format!("{}: {e}", item.display_path)));
            }
            Err(join_err) => {
                indexed_failures.push((usize::MAX, format!("import task failed: {join_err}")));
            }
        }
        done += 1;
        on_done(done);
    }

    if let Some(http) = &shared_http {
        indexed_failures.extend(
            retract_all_dropped(http, mode, target_graph, all_dropped, ckpt_path, checkpoint).await,
        );
    }

    indexed_failures.sort_by_key(|(idx, _)| *idx);
    let failures = indexed_failures.into_iter().map(|(_, msg)| msg).collect();
    Ok(ExecutionOutcome {
        imported_docs,
        imported_sessions,
        failures,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn effective_concurrency_scales_with_queue_len_and_respects_caps() {
        let cases = [
            (0, 1, 1),
            (1, 1, 1),
            (2, 1, 1),
            (3, 1, 1),
            (20, 1, 1),
            (716, 1, 1),
            (0, 4, 1),
            (1, 4, 1),
            (2, 4, 1),
            (3, 4, 2),
            (4, 4, 2),
            (5, 4, 3),
            (6, 4, 3),
            (7, 4, 4),
            (8, 4, 4),
            (20, 4, 4),
            (716, 4, 4),
            (0, 8, 1),
            (1, 8, 1),
            (2, 8, 1),
            (3, 8, 2),
            (4, 8, 2),
            (5, 8, 3),
            (6, 8, 3),
            (7, 8, 4),
            (8, 8, 4),
            (9, 8, 5),
            (16, 8, 8),
            (20, 8, 8),
            (716, 8, 8),
            (10, 0, 1),
        ];
        for (queue_len, cap, expected) in cases {
            assert_eq!(
                effective_concurrency(queue_len, cap),
                expected,
                "queue_len={queue_len}, cap={cap}"
            );
        }
    }

    #[test]
    fn provider_defaults_and_override_precedence() {
        let passthrough = ExecutionMode::Passthrough {
            server_url: "http://127.0.0.1:8787".to_owned(),
            token: crate::cloud::Bearer::None,
        };
        let openai = ExecutionMode::Worker {
            bin: "superaligned-worker".to_owned(),
            worker_config: PathBuf::from("/tmp/worker.toml"),
            provider: "openai".to_owned(),
            server_url: "http://127.0.0.1:8787".to_owned(),
            server_override: None,
        };
        let harness = ExecutionMode::Worker {
            bin: "superaligned-worker".to_owned(),
            worker_config: PathBuf::from("/tmp/worker.toml"),
            provider: "claude-code".to_owned(),
            server_url: "http://127.0.0.1:8787".to_owned(),
            server_override: None,
        };

        assert_eq!(default_max_concurrency(&passthrough), 8);
        assert_eq!(default_max_concurrency(&openai), 8);
        assert_eq!(default_max_concurrency(&harness), 4);

        assert_eq!(resolve_max_concurrency(None, None, &harness), 4);
        assert_eq!(resolve_max_concurrency(None, Some(6), &harness), 6);
        assert_eq!(resolve_max_concurrency(Some(2), Some(6), &harness), 2);
        assert_eq!(resolve_max_concurrency(Some(0), None, &passthrough), 1);
    }

    #[test]
    fn throttle_error_detection_matches_rate_limits_and_timeouts() {
        for msg in [
            "HTTP 429: Too Many Requests",
            "API Rate Limit exceeded",
            "upstream rate_limit_exceeded",
            "HTTP 503: Service Unavailable",
            "HTTP 504: Gateway Timeout",
            "http://127.0.0.1:8787: timed out",
            "superaligned-worker import failed: request timeout",
        ] {
            assert!(is_throttle_error(msg), "expected throttle: {msg}");
        }
        for msg in [
            "HTTP 400: bad request",
            "HTTP 401: unauthorized",
            "HTTP 404: graph not found",
            "connection refused",
        ] {
            assert!(!is_throttle_error(msg), "expected non-throttle: {msg}");
        }
    }

    #[test]
    fn quota_error_detection_matches_usage_limits() {
        assert!(is_quota_error(
            "codex exited with exit status: 1: You've hit your usage limit. Try again at 7:10 PM."
        ));
        assert!(is_quota_error(
            "claude-code exited with exit status: 1: You've hit your weekly limit · resets 11am (Europe/Berlin)"
        ));
        assert!(is_quota_error("insufficient_quota"));
        assert!(!is_quota_error("HTTP 429: Too Many Requests"));
    }

    #[test]
    fn adaptive_window_backs_off_on_throttle_and_recovers_after_two_successes() {
        let mut win = AdaptiveWindow::new(8);
        assert_eq!(win.current_limit(), 8);

        win.record_error("HTTP 429: rate limit exceeded");
        assert_eq!(win.current_limit(), 4);

        win.record_error("request timed out");
        assert_eq!(win.current_limit(), 2);

        win.record_error("HTTP 503: service unavailable");
        assert_eq!(win.current_limit(), 1);

        win.record_error("HTTP 504: gateway timeout");
        assert_eq!(win.current_limit(), 1);

        win.record_success();
        assert_eq!(win.current_limit(), 1);

        win.record_success();
        assert_eq!(win.current_limit(), 2);

        win.record_success();
        assert_eq!(win.current_limit(), 2);
        win.record_error("HTTP 400: invalid payload");
        assert_eq!(win.current_limit(), 2);
        win.record_success();
        assert_eq!(win.current_limit(), 2);
        win.record_success();
        assert_eq!(win.current_limit(), 3);

        for _ in 0..20 {
            win.record_success();
        }
        assert_eq!(win.current_limit(), 8);
    }
}
