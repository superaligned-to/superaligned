//! The ingest log: what became of every observation, at every stage, in a
//! file meant to be scanned.
//!
//! Aggregates derive from these lines rather than from a parallel counter, so
//! there is no second thing that can be wrong, which is why a dropped append
//! is itself counted.
//!
//! Text is kept only where it would otherwise be unrecoverable, and never where
//! a rule refused it: a never-store rule honoured in the memory store but not
//! here would not be honoured at all.

use std::path::{Path, PathBuf};

use bfm_core::content_hash::compute_hash;
use bfm_core::json::num;
use bfm_store::ledger::{
    append_line, one_per_file as one_per_file_lock, read_dropped_count, read_jsonl,
    read_jsonl_tail, read_jsonl_window,
};
use bfm_store::port::StoreError;
use serde_json::Value;

use crate::sanitize::{NeverStoreRule, screen_content};
use bfm_core::scrub::scrub_text;

/// The verdicts a buffer entry can carry.
pub const BUFFER_VERDICTS: [&str; 5] = ["queued", "held", "below_min_chars", "deduped", "empty"];

/// `REJECT_REASONS`, composed here because the log is what writes them.
pub const REJECT_REASONS: [&str; 6] = [
    "credential",
    "never_store",
    "judge",
    "importance",
    "duplicate",
    "semantic_duplicate",
];

/// The stages a log line can belong to.
pub const LOG_STAGES: [&str; 4] = ["observed", "buffer", "extraction", "persist"];

/// Composed, never retyped: `retain_text` is exhaustive over exactly this set.
pub const LOG_VERDICTS: [&str; 13] = [
    "queued",
    "held",
    "below_min_chars",
    "deduped",
    "empty",
    "written",
    "kept_by_operator",
    "credential",
    "never_store",
    "judge",
    "importance",
    "duplicate",
    "semantic_duplicate",
];

/// How much of a line's text survives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRetention {
    Retain,
    HashOnly,
    None,
}

/// Text is kept only where it would otherwise be unrecoverable,
/// and never where a rule refused it.
#[must_use]
pub fn retain_text(verdict: &str) -> TextRetention {
    match verdict {
        "credential" | "never_store" => TextRetention::HashOnly,
        "judge" | "importance" | "held" | "below_min_chars" | "deduped" | "kept_by_operator" => {
            TextRetention::Retain
        }
        _ => TextRetention::None,
    }
}

/// One log line: the union of every stage's fields, with absent fields
/// skipped. The key set is the constructor's, which is what the format is.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LogEntry {
    pub at: String,
    pub namespace: String,
    #[serde(rename = "sessionKey")]
    pub session_key: String,
    #[serde(rename = "observationId")]
    pub observation_id: String,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(rename = "batchId", skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    #[serde(rename = "observationIds", skip_serializing_if = "Option::is_none")]
    pub observation_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffered: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facts: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrections: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(rename = "latencyMs", skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(rename = "keptId", skip_serializing_if = "Option::is_none")]
    pub kept_id: Option<String>,
    #[serde(rename = "memoryId", skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    #[serde(rename = "keptBy", skip_serializing_if = "Option::is_none")]
    pub kept_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<RefusedFields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(rename = "tokenId", skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}

/// What a `kept_by_operator` entry overrode: the verdict, its reason, and the
/// refused text.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RefusedFields {
    pub verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

impl LogEntry {
    fn base(
        at: &str,
        namespace: &str,
        session_key: &str,
        observation_id: &str,
        stage: &str,
    ) -> Self {
        Self {
            at: at.to_owned(),
            namespace: namespace.to_owned(),
            session_key: session_key.to_owned(),
            observation_id: observation_id.to_owned(),
            stage: stage.to_owned(),
            ..Self::default()
        }
    }

    /// The entry's verdict, whichever stage carries one.
    #[must_use]
    pub fn verdict(&self) -> Option<&str> {
        self.verdict.as_deref()
    }

    /// A stage that threw, which is not that stage producing nothing.
    #[must_use]
    pub fn is_stage_error(&self) -> bool {
        self.error.is_some()
    }
}

/// The stamp: the caller's `at` or now.
#[must_use]
pub fn stamp(at: Option<&str>) -> String {
    at.map(str::to_owned).unwrap_or_else(now_iso)
}

fn now_iso() -> String {
    let held = CLOCK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match held.as_ref() {
        Some(now) => now(),
        None => chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }
}

type NowFn = std::sync::Arc<dyn Fn() -> String + Send + Sync>;

static CLOCK: std::sync::RwLock<Option<NowFn>> = std::sync::RwLock::new(None);

pub fn set_clock(now: Option<NowFn>) {
    *CLOCK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = now;
}

fn text_fields_for(
    verdict: &str,
    content: Option<&str>,
    never_store: &[NeverStoreRule],
) -> (Option<String>, Option<String>) {
    let retention = retain_text(verdict);
    let Some(content) = content else {
        return (None, None);
    };
    if retention == TextRetention::None {
        return (None, None);
    }
    let hash = compute_hash(content);
    if retention == TextRetention::HashOnly {
        return (None, Some(hash));
    }
    // Retention a rule allows is still refused outright when the content is
    // one the store would have refused — a credential shape, or an operator's
    // own never-store rule. The hash keeps the entry correlatable.
    if !screen_content(content, never_store).store {
        return (None, Some(hash));
    }
    (Some(scrub_text(content)), None)
}

fn detail_fields_for(
    verdict: &str,
    detail: Option<&str>,
    never_store: &[NeverStoreRule],
) -> Option<String> {
    let detail = detail?;
    if verdict != "judge" {
        return Some(detail.to_owned());
    }
    if !screen_content(detail, never_store).store {
        return None;
    }
    Some(scrub_text(detail))
}

/// The input to a persist entry, shared by the constructor and the sink.
#[derive(Clone, Debug, Default)]
pub struct PersistInput {
    pub at: Option<String>,
    pub namespace: String,
    pub session_key: String,
    pub observation_id: String,
    pub batch_id: String,
    pub observation_ids: Vec<String>,
    pub verdict: String,
    pub content: Option<String>,
    pub detail: Option<String>,
    pub kept_id: Option<String>,
    pub memory_id: Option<String>,
    pub never_store: Vec<NeverStoreRule>,
}

#[must_use]
pub fn persist_entry(input: &PersistInput) -> LogEntry {
    let (text, hash) =
        text_fields_for(&input.verdict, input.content.as_deref(), &input.never_store);
    let mut entry = LogEntry::base(
        &stamp(input.at.as_deref()),
        &input.namespace,
        &input.session_key,
        &input.observation_id,
        "persist",
    );
    entry.batch_id = Some(input.batch_id.clone());
    entry.observation_ids = Some(input.observation_ids.clone());
    entry.verdict = Some(input.verdict.clone());
    entry.detail = detail_fields_for(&input.verdict, input.detail.as_deref(), &input.never_store);
    entry.kept_id = input.kept_id.clone();
    entry.memory_id = input.memory_id.clone();
    entry.text = text;
    entry.hash = hash;
    entry
}

/// The observed entry's fields: one struct rather than an eight-argument list.
#[derive(Clone, Debug, Default)]
pub struct ObservedInput {
    pub at: Option<String>,
    pub namespace: String,
    pub session_key: String,
    pub observation_id: String,
    pub role: Option<String>,
    pub content: Option<String>,
    pub never_store: Vec<NeverStoreRule>,
    pub token_id: Option<String>,
}

#[must_use]
pub fn observed_entry(input: &ObservedInput) -> LogEntry {
    let mut entry = LogEntry::base(
        &stamp(input.at.as_deref()),
        &input.namespace,
        &input.session_key,
        &input.observation_id,
        "observed",
    );
    entry.role = input.role.clone();
    entry.token_id = input.token_id.clone();
    if let Some(content) = &input.content {
        let (text, hash) = text_fields_for("held", Some(content), &input.never_store);
        entry.hash = Some(compute_hash(content));
        entry.text = text.or(entry.text);
        entry.hash = entry.hash.or(hash);
    }
    entry
}

/// The buffer entry's fields.
#[derive(Clone, Debug, Default)]
pub struct BufferInput {
    pub at: Option<String>,
    pub namespace: String,
    pub session_key: String,
    pub observation_id: String,
    pub verdict: String,
    pub content: Option<String>,
    pub buffered: Option<i64>,
    pub never_store: Vec<NeverStoreRule>,
}

#[must_use]
pub fn buffer_entry(input: &BufferInput) -> LogEntry {
    let (text, hash) =
        text_fields_for(&input.verdict, input.content.as_deref(), &input.never_store);
    let mut entry = LogEntry::base(
        &stamp(input.at.as_deref()),
        &input.namespace,
        &input.session_key,
        &input.observation_id,
        "buffer",
    );
    entry.verdict = Some(input.verdict.clone());
    entry.buffered = input.buffered;
    entry.text = text;
    entry.hash = hash;
    entry
}

/// The extraction/stage-error entry's fields.
#[derive(Clone, Debug, Default)]
pub struct ExtractionInput {
    pub at: Option<String>,
    pub namespace: String,
    pub session_key: String,
    pub observation_id: String,
    pub batch_id: String,
    pub observation_ids: Vec<String>,
    pub facts: i64,
    pub corrections: i64,
    pub model: String,
    pub latency_ms: i64,
}

#[must_use]
pub fn extraction_entry(input: &ExtractionInput) -> LogEntry {
    let mut entry = LogEntry::base(
        &stamp(input.at.as_deref()),
        &input.namespace,
        &input.session_key,
        &input.observation_id,
        "extraction",
    );
    entry.batch_id = Some(input.batch_id.clone());
    entry.observation_ids = Some(input.observation_ids.clone());
    entry.facts = Some(input.facts);
    entry.corrections = Some(input.corrections);
    entry.model = Some(input.model.clone());
    entry.latency_ms = Some(input.latency_ms);
    entry
}

/// A throw produced nothing, but it is not the extraction that found nothing:
/// the summary counts the two apart. The message is scrubbed, because a stage
/// tends to quote what it choked on.
#[must_use]
pub fn stage_error_entry(input: &ExtractionInput, stage: &str, error: &str) -> LogEntry {
    let mut entry = extraction_entry(input);
    entry.stage = stage.to_owned();
    entry.error = Some(scrub_text(error));
    entry
}

#[must_use]
pub fn log_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(bfm_core::namespaces::encode_namespace(namespace))
        .join("ingest-log.jsonl")
}

#[must_use]
pub fn swept_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(bfm_core::namespaces::encode_namespace(namespace))
        .join("ingest-log-swept.json")
}

#[must_use]
pub fn dropped_append_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(bfm_core::namespaces::encode_namespace(namespace))
        .join("ingest-log-dropped.json")
}

/// A counter file that was never written is genuinely no drops; a file that
/// will not parse is named (0 is returned, and the caller can tell the two
/// apart from the `unknown` flag of [`read_dropped_count`]).
pub async fn read_dropped_appends(data_dir: &Path, namespace: &str) -> Result<f64, StoreError> {
    let read = read_dropped_count(&dropped_append_path_for(data_dir, namespace)).await?;
    Ok(read.count as f64)
}

/// Reads the counter, adds one, and writes it back, under the same per-file
/// lock the sweep uses.
pub async fn record_dropped(target: &Path) -> Result<(), StoreError> {
    let target = target.to_path_buf();
    one_per_file_lock(&target, || async {
        let current = read_dropped_count(&target).await?.count as f64;
        let next = current + 1.0;
        bfm_store::registry::write_state_file(
            &target,
            &format!(
                "{}\n",
                Value::Object(
                    vec![("dropped".to_owned(), num(next),)]
                        .into_iter()
                        .collect()
                )
            ),
        )
        .await
    })
    .await
}

/// Losing observability must not lose the memory it observes: a dropped append
/// is counted, not propagated.
pub async fn append_log_entry(data_dir: &Path, entry: &LogEntry) {
    let lock_path = log_path_for(data_dir, &entry.namespace);
    one_per_file_lock(&lock_path, || async {
        let target = log_path_for(data_dir, &entry.namespace);
        let line = match serde_json::to_string(entry) {
            Ok(line) => line,
            Err(_) => return,
        };
        if append_line(&target, &format!("{line}\n")).await.is_err() {
            let dropped = dropped_append_path_for(data_dir, &entry.namespace);
            let _ = record_dropped(&dropped).await;
        } else if crate::ingest_log::stats::log_appended(data_dir, entry)
            .await
            .is_err()
        {
            let _ = bfm_store::registry::remove_state_file(
                &data_dir
                    .join("stats")
                    .join(bfm_core::namespaces::encode_namespace(&entry.namespace))
                    .join("ingest.json"),
            )
            .await;
        }
    })
    .await;
}

/// Newest first, `limit` lines. The tail window serves the common page; the
/// whole-file read answers the rest.
pub async fn read_log(
    data_dir: &Path,
    namespace: &str,
    limit: usize,
) -> Result<Vec<LogEntry>, StoreError> {
    let target = log_path_for(data_dir, namespace);
    let entries = match read_jsonl_window::<LogEntry>(&target, limit).await? {
        Some(window) => window,
        None => read_jsonl::<LogEntry>(&target).await?,
    };
    let mut tail: Vec<LogEntry> = entries;
    if tail.len() > limit {
        tail = tail.split_off(tail.len() - limit);
    }
    tail.reverse();
    Ok(tail)
}

/// Oldest first: the file's tail until `enough` holds, or the whole file on a
/// store that cannot read a tail.
pub async fn read_log_tail(
    data_dir: &Path,
    namespace: &str,
    enough: impl Fn(&[LogEntry]) -> bool,
) -> Result<Vec<LogEntry>, StoreError> {
    let target = log_path_for(data_dir, namespace);
    match read_jsonl_tail::<LogEntry>(&target, enough).await? {
        Some(rows) => Ok(rows),
        None => read_jsonl(&target).await,
    }
}

pub async fn read_log_since(
    data_dir: &Path,
    namespace: &str,
    since_ms: f64,
) -> Result<Vec<LogEntry>, StoreError> {
    let target = log_path_for(data_dir, namespace);
    if let Some(mut rows) =
        bfm_store::ledger::read_jsonl_since::<LogEntry>(&target, since_ms - 86_400_000.0, |e| {
            crate::parse_instant(&e.at)
        })
        .await?
    {
        rows.reverse();
        return Ok(rows);
    }
    let entries = read_log_tail(data_dir, namespace, |rows| {
        rows.iter()
            .any(|e| crate::parse_instant(&e.at).is_some_and(|at| at < since_ms - 86_400_000.0))
    })
    .await?;
    Ok(entries.into_iter().rev().collect())
}

/// The log-selection filter, the semantics of `bfm ingest-log`.
#[derive(Clone, Debug, Default)]
pub struct LogMatch {
    pub stage: Option<String>,
    pub verdict: Option<String>,
    pub session: Option<String>,
    /// Only `observed` lines carry it; the other stages are matched through
    /// their observation ids.
    pub token_id: Option<String>,
    /// Inclusive.
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub limit: usize,
}

fn observations_of(entries: &[LogEntry], token_id: &str) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.stage == "observed" && entry.token_id.as_deref() == Some(token_id))
        .map(|entry| entry.observation_id.clone())
        .collect()
}

fn touches(entry: &LogEntry, ids: &[String]) -> bool {
    if ids.contains(&entry.observation_id) {
        return true;
    }
    entry
        .observation_ids
        .as_ref()
        .is_some_and(|list| list.iter().any(|id| ids.contains(id)))
}

fn matches_log_entry(entry: &LogEntry, filter: &LogMatch) -> bool {
    if let Some(stage) = &filter.stage
        && &entry.stage != stage
    {
        return false;
    }
    if let Some(session) = &filter.session
        && &entry.session_key != session
    {
        return false;
    }
    if let Some(verdict) = &filter.verdict {
        if entry.is_stage_error() {
            return false;
        }
        if entry.stage != "buffer" && entry.stage != "persist" {
            return false;
        }
        if entry.verdict() != Some(verdict.as_str()) {
            return false;
        }
    }
    if filter.since.is_some() || filter.until.is_some() {
        let Some(at) = bfm_core::temporal::parse_instant(&entry.at) else {
            return false;
        };
        if filter.since.is_some_and(|since| at < since) {
            return false;
        }
        if filter.until.is_some_and(|until| at > until) {
            return false;
        }
    }
    true
}

/// Which of `entries` the filter keeps, position by position.
#[must_use]
pub fn log_matches(entries: &[LogEntry], filter: &LogMatch) -> Vec<bool> {
    let ids = filter
        .token_id
        .as_deref()
        .map(|token| observations_of(entries, token));
    entries
        .iter()
        .map(|entry| {
            matches_log_entry(entry, filter) && ids.as_ref().is_none_or(|ids| touches(entry, ids))
        })
        .collect()
}

#[must_use]
pub fn select_log_entries(entries: &[LogEntry], filter: &LogMatch) -> Vec<LogEntry> {
    entries
        .iter()
        .zip(log_matches(entries, filter))
        .filter(|(_, keep)| *keep)
        .map(|(entry, _)| entry.clone())
        .take(filter.limit)
        .collect()
}

/// Scrubs erased memory ids, orphaned turn observation ids, and erased content
/// needles from `ingest-log.jsonl` for `namespace`.
pub async fn scrub_ingest_log(
    data_dir: &Path,
    namespace: &str,
    ids: &[String],
    orphan_turn_ids: &std::collections::HashSet<String>,
    needles: &[String],
) {
    if ids.is_empty() && orphan_turn_ids.is_empty() && needles.is_empty() {
        return;
    }
    let id_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut obs_ids: Vec<String> = Vec::new();
    for tid in orphan_turn_ids {
        if let Some(stripped) = tid.strip_prefix(bfm_core::source_turn::TURN_PREFIX) {
            obs_ids.push(stripped.to_owned());
        }
        obs_ids.push(tid.clone());
    }
    let target = log_path_for(data_dir, namespace);
    one_per_file_lock(&target, || async {
        let _ = crate::stream_sweep::scrub_stream(&target, &|chunk| {
            let mut lines: Vec<String> = Vec::new();
            let mut stripped = 0i64;
            for line in chunk.split('\n') {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(mut entry) = serde_json::from_str::<LogEntry>(trimmed) else {
                    lines.push(trimmed.to_owned());
                    continue;
                };
                let mem_match = entry
                    .memory_id
                    .as_deref()
                    .is_some_and(|m| id_set.contains(m));
                let kept_match = entry.kept_id.as_deref().is_some_and(|k| id_set.contains(k));
                let turn_match = !obs_ids.is_empty() && touches(&entry, &obs_ids);
                let text_match = [
                    entry.text.as_deref(),
                    entry.detail.as_deref(),
                    entry.error.as_deref(),
                    entry.refused.as_ref().and_then(|r| r.text.as_deref()),
                ]
                .into_iter()
                .flatten()
                .any(|t| crate::sanitize::text_matches_erased(t, ids, needles));

                if mem_match || kept_match || turn_match || text_match {
                    let mut changed = false;
                    if mem_match {
                        entry.memory_id = None;
                        changed = true;
                    }
                    if kept_match {
                        entry.kept_id = None;
                        changed = true;
                    }
                    changed |= entry.text.take().is_some();
                    changed |= entry.detail.take().is_some();
                    changed |= entry.error.take().is_some();
                    changed |= entry.refused.take().is_some();
                    if changed && let Ok(out) = serde_json::to_string(&entry) {
                        stripped += 1;
                        lines.push(out);
                        continue;
                    }
                }
                lines.push(trimmed.to_owned());
            }
            let body = if lines.is_empty() {
                String::new()
            } else {
                format!("{}\n", lines.join("\n"))
            };
            crate::stream_sweep::Verdict {
                body,
                stripped,
                removed: 0,
            }
        })
        .await;
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn namespace_dir(prefix: &str) -> std::path::PathBuf {
        crate::test_support::bound_dir(prefix)
    }

    #[test]
    fn retention_is_exhaustive_over_the_verdict_set() {
        for verdict in LOG_VERDICTS {
            let retention = retain_text(verdict);
            match verdict {
                "credential" | "never_store" => assert_eq!(retention, TextRetention::HashOnly),
                "judge" | "importance" | "held" | "below_min_chars" | "deduped"
                | "kept_by_operator" => assert_eq!(retention, TextRetention::Retain),
                _ => assert_eq!(retention, TextRetention::None),
            }
        }
    }

    #[test]
    fn text_survives_only_where_it_is_recoverable() {
        let rule = crate::sanitize::never_store_rule("secret_\\d+")
            .unwrap_or_else(|error| panic!("{error}"));
        let entry = buffer_entry(&BufferInput {
            at: Some("2026-03-01T10:00:00.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            verdict: "held".to_owned(),
            content: Some("kept text".to_owned()),
            buffered: Some(2),
            never_store: Vec::new(),
        });
        assert_eq!(entry.text.as_deref(), Some("kept text"));
        let entry = buffer_entry(&BufferInput {
            at: Some("2026-03-01T10:00:00.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            verdict: "credential".to_owned(),
            content: Some("sk-abcdefghij0123456789xy".to_owned()),
            buffered: None,
            never_store: Vec::new(),
        });
        assert_eq!(entry.text, None);
        assert_eq!(
            entry.hash.as_deref(),
            Some(compute_hash("sk-abcdefghij0123456789xy").as_str())
        );
        let entry = buffer_entry(&BufferInput {
            at: Some("2026-03-01T10:00:00.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            verdict: "held".to_owned(),
            content: Some("say secret_42".to_owned()),
            buffered: None,
            never_store: vec![rule.clone()],
        });
        assert_eq!(
            entry.text, None,
            "a rule refuses the text even where retention allows"
        );
        assert!(entry.hash.is_some());
    }

    #[tokio::test]
    async fn appends_reads_and_drops_round_trip() {
        let dir = namespace_dir("memory-ingest-log-");
        let entry = buffer_entry(&BufferInput {
            at: Some("2026-03-01T10:00:00.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            verdict: "held".to_owned(),
            content: Some("kept text".to_owned()),
            buffered: Some(2),
            never_store: Vec::new(),
        });
        append_log_entry(&dir, &entry).await;
        append_log_entry(&dir, &entry).await;
        let read = read_log(&dir, "main", 10)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read.len(),
            2,
            "oldest first in the file, newest first in the page"
        );
        assert_eq!(read[0], entry);
        // A dropped append is counted, not panicked.
        let dropped = dropped_append_path_for(&dir, "main");
        record_dropped(&dropped)
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            read_dropped_appends(&dir, "main")
                .await
                .unwrap_or_else(|error| panic!("{error}")),
            1.0
        );
    }

    #[test]
    fn selection_matches_the_recorded_semantics() {
        let observed = observed_entry(&ObservedInput {
            at: Some("2026-03-01T10:00:00.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            role: Some("user".to_owned()),
            content: Some("a turn".to_owned()),
            never_store: Vec::new(),
            token_id: Some("google:abc".to_owned()),
        });
        let buffer = buffer_entry(&BufferInput {
            at: Some("2026-03-01T10:00:01.000Z".to_owned()),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            verdict: "held".to_owned(),
            content: Some("a turn".to_owned()),
            buffered: Some(1),
            never_store: Vec::new(),
        });
        let entries = vec![buffer.clone(), observed.clone()];
        let filter = LogMatch {
            stage: Some("buffer".to_owned()),
            limit: 200,
            ..LogMatch::default()
        };
        assert_eq!(select_log_entries(&entries, &filter), vec![buffer.clone()]);
        let filter = LogMatch {
            verdict: Some("held".to_owned()),
            limit: 200,
            ..LogMatch::default()
        };
        assert_eq!(select_log_entries(&entries, &filter), vec![buffer]);
        let filter = LogMatch {
            token_id: Some("google:abc".to_owned()),
            limit: 200,
            ..LogMatch::default()
        };
        assert_eq!(select_log_entries(&entries, &filter), entries);
        let filter = LogMatch {
            token_id: Some("someone-else".to_owned()),
            limit: 200,
            ..LogMatch::default()
        };
        assert!(select_log_entries(&entries, &filter).is_empty());
    }
}
