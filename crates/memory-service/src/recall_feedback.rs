//! What an agent said about a recall's outcome, the file side (ported from
//! `apps/server/src/recall-feedback.ts`; the pure aggregation is
//! `memory_core::digest::recall_feedback`).
//!
//! The record is advisory: it never feeds ranking, corrections or forgetting,
//! and it carries no free text, so the only thing retained is which memory a
//! verdict named. The purge path is what makes it disappear with its target.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_store::atomic::atomic_write_file;
use memory_store::ledger::one_per_file;
use memory_store::port::{LockFailed, StoreError, skipped_round};
use memory_store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};

use crate::ingest_queue::{appended_tail, record_dropped};

pub const RECALL_FEEDBACK_VERDICTS: [&str; 3] = ["used", "irrelevant", "wrong"];
/// One recall's worth of verdicts; more ids than this is a client mistake.
pub const RECALL_FEEDBACK_MAX_IDS: usize = 50;
/// Writes one token may record per window.
pub const RECALL_FEEDBACK_WRITE_CAP: u64 = 60;
pub const RECALL_FEEDBACK_WINDOW_MS: f64 = 60_000.0;

/// One feedback line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallFeedbackEntry {
    pub at: String,
    pub token_id: String,
    pub namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    pub memory_ids: Vec<String>,
    pub verdict: String,
}

#[must_use]
pub fn is_recall_feedback_verdict(value: &str) -> bool {
    RECALL_FEEDBACK_VERDICTS.contains(&value)
}

#[must_use]
pub fn recall_feedback_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("recall-feedback.jsonl")
}

#[must_use]
pub fn recall_feedback_dropped_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("recall-feedback-dropped.json")
}

/// `readRecallFeedbackDropped`, through the shared counter reader.
pub async fn read_recall_feedback_dropped(data_dir: &Path) -> Result<u64, StoreError> {
    Ok(
        memory_store::ledger::read_dropped_count(&recall_feedback_dropped_path(data_dir))
            .await?
            .count,
    )
}

fn text(value: Option<&JsonValue>) -> Option<String> {
    match value {
        Some(JsonValue::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// A line without a timestamp, a namespace, a verdict or any id is one nothing
/// downstream can place.
#[must_use]
pub fn parse_recall_feedback_line(line: &str) -> Option<RecallFeedbackEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(JsonValue::Object(fields)) = JsonValue::from_json_str(trimmed) else {
        return None;
    };
    let field = |key: &str| -> Option<&JsonValue> {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let at = text(field("at"))?;
    let token_id = text(field("tokenId"))?;
    let namespace = text(field("namespace"))?;
    let verdict = text(field("verdict"))?;
    if !is_recall_feedback_verdict(&verdict) {
        return None;
    }
    let memory_ids: Vec<String> = match field("memoryIds") {
        Some(JsonValue::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    if memory_ids.is_empty() {
        return None;
    }
    Some(RecallFeedbackEntry {
        at,
        token_id,
        namespace,
        session_key: text(field("sessionKey")),
        memory_ids,
        verdict,
    })
}

/// `readRecallFeedback`.
pub async fn read_recall_feedback(data_dir: &Path) -> Result<Vec<RecallFeedbackEntry>, StoreError> {
    let raw = read_state(&recall_feedback_path(data_dir)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    Ok(raw
        .split('\n')
        .filter_map(parse_recall_feedback_line)
        .collect())
}

/// `appendRecallFeedback`: never throws — a verdict is advisory.
pub async fn append_recall_feedback(data_dir: &Path, entry: &RecallFeedbackEntry) {
    let gate = recall_feedback_path(data_dir);
    one_per_file(&gate, || async {
        let target = recall_feedback_path(data_dir);
        let line = match serde_json::to_string(entry) {
            Ok(line) => line,
            Err(_) => return,
        };
        if append_state_file(&target, &format!("{line}\n"))
            .await
            .is_err()
        {
            let _ = record_dropped(
                &recall_feedback_dropped_path(data_dir),
                "recall feedback",
                "state",
            )
            .await;
        } else {
            let _ = crate::overview_stats::feedback_appended(data_dir, entry).await;
        }
    })
    .await;
}

/// The sweep's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecallFeedbackSweep {
    pub removed: u64,
}

impl LockFailed for RecallFeedbackSweep {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        Self::default()
    }
}

/// The recall journal's whole-line retention, applied to feedback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecallFeedbackRetention {
    /// Whole lines expire with the recall journal's entries; absent skips the
    /// sweep.
    pub recall_journal_retention_days: Option<f64>,
}

/// `sweepRecallFeedback`.
pub async fn sweep_recall_feedback(
    data_dir: &Path,
    retention: RecallFeedbackRetention,
    now_ms: f64,
) -> RecallFeedbackSweep {
    let Some(days) = retention.recall_journal_retention_days else {
        return RecallFeedbackSweep::default();
    };
    let target = recall_feedback_path(data_dir);
    one_per_file(&target, || async {
        let Ok(before) = memory_store::registry::read_state_file(&target).await else {
            return RecallFeedbackSweep::default();
        };
        let cutoff_ms = now_ms - days * 86_400_000.0;
        let mut kept: Vec<String> = Vec::new();
        let mut removed = 0u64;
        for line in before.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry = parse_recall_feedback_line(trimmed);
            let at = entry
                .as_ref()
                .and_then(|entry| crate::parse_instant(&entry.at));
            if at.is_none_or(|at| at < cutoff_ms) {
                removed += 1;
                continue;
            }
            kept.push(trimmed.to_owned());
        }
        if removed == 0 {
            return RecallFeedbackSweep::default();
        }
        // An append landing while this was deciding must survive the rename.
        let Ok(after) = memory_store::registry::read_state_file(&target).await else {
            return RecallFeedbackSweep::default();
        };
        let Some(tail) = appended_tail(&before, &after) else {
            return RecallFeedbackSweep::default();
        };
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        if atomic_write_file(&target, &format!("{body}{tail}"))
            .await
            .is_err()
        {
            return RecallFeedbackSweep::default();
        }
        let _ = crate::overview_stats::refresh_feedback(data_dir).await;
        RecallFeedbackSweep { removed }
    })
    .await
}

/// `eraseRecallFeedbackFor`: a line that named other memories keeps them; a
/// line with nothing left goes.
pub async fn erase_recall_feedback_for(data_dir: &Path, ids: &[String]) -> u64 {
    if ids.is_empty() {
        return 0;
    }
    let target = recall_feedback_path(data_dir);
    one_per_file(&target, || async {
        let Ok(Some(raw)) = read_state(&target).await else {
            return 0;
        };
        let mut kept: Vec<String> = Vec::new();
        let mut erased = 0u64;
        for line in raw.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(entry) = parse_recall_feedback_line(trimmed) else {
                kept.push(trimmed.to_owned());
                continue;
            };
            if !entry.memory_ids.iter().any(|id| ids.contains(id)) {
                kept.push(trimmed.to_owned());
                continue;
            }
            erased += 1;
            let remaining: Vec<String> = entry
                .memory_ids
                .iter()
                .filter(|id| !ids.contains(id))
                .cloned()
                .collect();
            if !remaining.is_empty() {
                let next = RecallFeedbackEntry {
                    memory_ids: remaining,
                    ..entry
                };
                kept.push(serde_json::to_string(&next).unwrap_or_default());
            }
        }
        if erased == 0 {
            return 0;
        }
        let body = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        if atomic_write_file(&target, &body).await.is_ok() {
            let _ = crate::overview_stats::refresh_feedback(data_dir).await;
        }
        erased
    })
    .await
}

/// One token's write timestamps inside the sliding window, for the caller's
/// rate check (the pure budget lives with the read models).
#[must_use]
pub fn recent_writes(entries: &[RecallFeedbackEntry], token_id: &str, now_ms: f64) -> u64 {
    let since = now_ms - RECALL_FEEDBACK_WINDOW_MS;
    entries
        .iter()
        .filter(|entry| {
            entry.token_id == token_id
                && crate::parse_instant(&entry.at).is_some_and(|at| at >= since && at <= now_ms)
        })
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(at: &str, ids: &[&str], verdict: &str) -> RecallFeedbackEntry {
        RecallFeedbackEntry {
            at: at.to_owned(),
            token_id: "google:abc".to_owned(),
            namespace: "main".to_owned(),
            session_key: None,
            memory_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            verdict: verdict.to_owned(),
        }
    }

    #[test]
    fn a_line_without_placeable_fields_is_refused() {
        assert!(parse_recall_feedback_line(r#"{"at":"x"}"#).is_none());
        assert!(parse_recall_feedback_line("not json").is_none());
        let good = r#"{"at":"2026-06-15T00:00:00.000Z","tokenId":"t","namespace":"main","memoryIds":["mem-1"],"verdict":"used"}"#;
        let parsed = parse_recall_feedback_line(good).unwrap_or_else(|| panic!("reads"));
        assert_eq!(parsed.verdict, "used");
        // An unknown verdict is not a verdict.
        let bad = good.replace("used", "maybe");
        assert!(parse_recall_feedback_line(&bad).is_none());
    }

    #[test]
    fn the_window_counts_only_the_token_s_own_recent_writes() {
        let now = crate::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let entries = vec![
            entry("2026-06-14T23:59:30.000Z", &["mem-1"], "used"),
            entry("2026-06-14T23:58:00.000Z", &["mem-2"], "wrong"),
        ];
        assert_eq!(recent_writes(&entries, "google:abc", now), 1);
        assert_eq!(recent_writes(&entries, "google:other", now), 0);
    }

    #[tokio::test]
    async fn erasure_keeps_the_lines_that_named_a_survivor() {
        let dir = crate::test_support::temp_dir("memory-feedback-");
        append_recall_feedback(
            dir.path(),
            &entry("2026-06-14T23:59:30.000Z", &["mem-1", "mem-2"], "used"),
        )
        .await;
        append_recall_feedback(
            dir.path(),
            &entry("2026-06-14T23:59:31.000Z", &["mem-3"], "wrong"),
        )
        .await;
        let erased = erase_recall_feedback_for(dir.path(), &["mem-1".to_owned()]).await;
        assert_eq!(erased, 1);
        let kept = read_recall_feedback(dir.path())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].memory_ids, vec!["mem-2".to_owned()]);
        // Erasing the only id of a line drops it.
        let erased = erase_recall_feedback_for(dir.path(), &["mem-3".to_owned()]).await;
        assert_eq!(erased, 1);
        let kept = read_recall_feedback(dir.path())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(kept.len(), 1);
    }
}
