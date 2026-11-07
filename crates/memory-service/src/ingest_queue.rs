//! The ingest queue: what became of every observation, at every stage, in a
//! file meant to be scanned.
//!
//! Ported from `apps/server/src/ingest-journal.ts`. Aggregates
//! derive from these lines rather than from a parallel counter, so there is no
//! second thing that can be wrong — which is why a dropped append is itself
//! counted.
//!
//! Text is kept only where it would otherwise be unrecoverable, and never where
//! a rule refused it: a never-store rule honoured in the memory store but not
//! here would not be honoured at all.

use std::path::{Path, PathBuf};

use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_store::atomic::atomic_write_file;
use memory_store::backup::BackupSink;
use memory_store::ledger::{
    append_line, one_per_file as one_per_file_lock, read_dropped_count, read_jsonl,
    read_jsonl_tail, read_jsonl_window,
};
use memory_store::port::StoreError;

use crate::log_scrub::scrub_text;
use crate::sanitize::{NeverStoreRule, screen_content};

/// The verdicts a buffer entry can carry, in the order the TypeScript array
/// names them.
pub const BUFFER_VERDICTS: [&str; 5] = ["queued", "held", "below_min_chars", "deduped", "empty"];

/// `REJECT_REASONS`, composed here because the journal is what writes them.
pub const REJECT_REASONS: [&str; 6] = [
    "credential",
    "never_store",
    "judge",
    "importance",
    "duplicate",
    "semantic_duplicate",
];

/// The stages a journal line can belong to.
pub const JOURNAL_STAGES: [&str; 4] = ["observed", "buffer", "extraction", "persist"];

/// Composed, never retyped: `retain_text` is exhaustive over exactly this set.
pub const JOURNAL_VERDICTS: [&str; 13] = [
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

/// One journal line: the union of every stage's fields, with absent fields
/// skipped. The key set is the constructor's, which is what the format is.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct JournalEntry {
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

impl JournalEntry {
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
    at.map(str::to_owned).unwrap_or_else(crate::costs::now_iso)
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

/// A judge reason is the model's prose about the content the entry has just
/// refused, so it can quote it; every other detail names a shape, a score or a
/// record id. Only the first is treated as content.
#[must_use]
pub fn detail_is_content(entry: &JournalEntry) -> bool {
    entry.stage == "persist" && !entry.is_stage_error() && entry.verdict() == Some("judge")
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

/// The refusal minus its content; the verdict and hash still say what was
/// overridden.
#[must_use]
pub fn without_refused_text(refused: &RefusedFields) -> RefusedFields {
    RefusedFields {
        verdict: refused.verdict.clone(),
        detail: if refused.verdict == "judge" {
            None
        } else {
            refused.detail.clone()
        },
        text: None,
        hash: refused.hash.clone(),
    }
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
pub fn persist_entry(input: &PersistInput) -> JournalEntry {
    let (text, hash) =
        text_fields_for(&input.verdict, input.content.as_deref(), &input.never_store);
    let mut entry = JournalEntry::base(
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
pub fn observed_entry(input: &ObservedInput) -> JournalEntry {
    let mut entry = JournalEntry::base(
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
pub fn buffer_entry(input: &BufferInput) -> JournalEntry {
    let (text, hash) =
        text_fields_for(&input.verdict, input.content.as_deref(), &input.never_store);
    let mut entry = JournalEntry::base(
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
pub fn extraction_entry(input: &ExtractionInput) -> JournalEntry {
    let mut entry = JournalEntry::base(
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
pub fn stage_error_entry(input: &ExtractionInput, stage: &str, error: &str) -> JournalEntry {
    let mut entry = extraction_entry(input);
    entry.stage = stage.to_owned();
    entry.error = Some(scrub_text(error));
    entry
}

#[must_use]
pub fn journal_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(memory_core::namespaces::encode_namespace(namespace))
        .join("ingest-journal.jsonl")
}

#[must_use]
pub fn dropped_append_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(memory_core::namespaces::encode_namespace(namespace))
        .join("ingest-journal-dropped.json")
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
pub async fn record_dropped(
    target: &Path,
    journal: &str,
    _namespace: &str,
) -> Result<(), StoreError> {
    let _ = journal;
    let target = target.to_path_buf();
    one_per_file_lock(&target, || async {
        let current = read_dropped_count(&target).await?.count as f64;
        let next = current + 1.0;
        atomic_write_file(
            &target,
            &format!(
                "{}\n",
                JsonValue::Object(vec![("dropped".to_owned(), JsonValue::Number(next),)])
                    .to_json_string()
            ),
        )
        .await
    })
    .await
}

/// Never throws: losing observability must not lose the memory it observes.
/// A dropped append is counted, not propagated.
pub async fn append_journal_entry(data_dir: &Path, entry: &JournalEntry) {
    let gate = journal_path_for(data_dir, &entry.namespace);
    one_per_file_lock(&gate, || async {
        let target = journal_path_for(data_dir, &entry.namespace);
        let line = match serde_json::to_string(entry) {
            Ok(line) => line,
            Err(_) => return,
        };
        if append_line(&target, &format!("{line}\n")).await.is_err() {
            let dropped = dropped_append_path_for(data_dir, &entry.namespace);
            let _ = record_dropped(&dropped, "ingest queue", &entry.namespace).await;
        } else if crate::overview_stats::journal_appended(data_dir, entry)
            .await
            .is_err()
        {
            let _ = memory_store::registry::remove_state_file(
                &data_dir
                    .join("stats")
                    .join(memory_core::namespaces::encode_namespace(&entry.namespace))
                    .join("ingest.json"),
            )
            .await;
        }
    })
    .await;
}

/// Newest first, `limit` lines. The tail window serves the common page; the
/// whole-file read answers the rest.
pub async fn read_journal(
    data_dir: &Path,
    namespace: &str,
    limit: usize,
) -> Result<Vec<JournalEntry>, StoreError> {
    let target = journal_path_for(data_dir, namespace);
    let entries = match read_jsonl_window::<JournalEntry>(&target, limit).await? {
        Some(window) => window,
        None => read_jsonl::<JournalEntry>(&target).await?,
    };
    let mut tail: Vec<JournalEntry> = entries;
    if tail.len() > limit {
        tail = tail.split_off(tail.len() - limit);
    }
    tail.reverse();
    Ok(tail)
}

/// Oldest first: the file's tail until `enough` holds, or the whole file on a
/// store that cannot read a tail.
pub async fn read_queue_tail(
    data_dir: &Path,
    namespace: &str,
    enough: impl Fn(&[JournalEntry]) -> bool,
) -> Result<Vec<JournalEntry>, StoreError> {
    let target = journal_path_for(data_dir, namespace);
    match read_jsonl_tail::<JournalEntry>(&target, enough).await? {
        Some(rows) => Ok(rows),
        None => read_jsonl(&target).await,
    }
}

pub async fn read_journal_since(
    data_dir: &Path,
    namespace: &str,
    since_ms: f64,
) -> Result<Vec<JournalEntry>, StoreError> {
    let entries = read_queue_tail(data_dir, namespace, |rows| {
        rows.iter()
            .any(|e| crate::parse_instant(&e.at).is_some_and(|at| at < since_ms - 86_400_000.0))
    })
    .await?;
    Ok(entries.into_iter().rev().collect())
}

/// The journal-selection filter, the semantics of `memory ingest-queue`.
#[derive(Clone, Debug, Default)]
pub struct JournalMatch {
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

fn observations_of(entries: &[JournalEntry], token_id: &str) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.stage == "observed" && entry.token_id.as_deref() == Some(token_id))
        .map(|entry| entry.observation_id.clone())
        .collect()
}

fn touches(entry: &JournalEntry, ids: &[String]) -> bool {
    if ids.contains(&entry.observation_id) {
        return true;
    }
    entry
        .observation_ids
        .as_ref()
        .is_some_and(|list| list.iter().any(|id| ids.contains(id)))
}

fn matches_journal_entry(entry: &JournalEntry, filter: &JournalMatch) -> bool {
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
        let Some(at) = memory_core::temporal::parse_instant(&entry.at) else {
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
pub fn journal_matches(entries: &[JournalEntry], filter: &JournalMatch) -> Vec<bool> {
    let ids = filter
        .token_id
        .as_deref()
        .map(|token| observations_of(entries, token));
    entries
        .iter()
        .map(|entry| {
            matches_journal_entry(entry, filter)
                && ids.as_ref().is_none_or(|ids| touches(entry, ids))
        })
        .collect()
}

#[must_use]
pub fn select_journal_entries(
    entries: &[JournalEntry],
    filter: &JournalMatch,
) -> Vec<JournalEntry> {
    entries
        .iter()
        .zip(journal_matches(entries, filter))
        .filter(|(_, keep)| *keep)
        .map(|(entry, _)| entry.clone())
        .take(filter.limit)
        .collect()
}

const DAY_MS: f64 = 86_400_000.0;

/// One namespace's sweep outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SweepOutcome {
    pub namespace: String,
    pub stripped: i64,
    pub removed: i64,
}

/// Lines past the text window beyond this many go, oldest first, so a busy
/// store's journal stays a bounded read. Lines inside the window always stay.
pub const JOURNAL_MAX_ROWS: usize = 100_000;

/// What the sweep does to one file body. A line the sweep cannot date is a
/// line it cannot bound, so it goes: `read_journal` already reads past it, and
/// keeping it would make it the one thing in the file that never expires.
#[must_use]
pub fn sweep_body(raw: &str, text_cutoff_ms: f64, drop_cutoff_ms: f64) -> (String, i64, i64) {
    let (body, stripped, removed, _) = sweep_body_archived(raw, text_cutoff_ms, drop_cutoff_ms);
    (body, stripped, removed)
}

/// [`sweep_body`] plus the original lines it strips or drops, verbatim.
#[must_use]
pub fn sweep_body_archived(
    raw: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
) -> (String, i64, i64, Vec<String>) {
    let mut archived: Vec<String> = Vec::new();
    let mut kept: Vec<(String, bool)> = Vec::new();
    let mut stripped = 0i64;
    let mut removed = 0i64;
    for line in raw.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = JsonValue::from_json_str(trimmed) else {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        };
        let at = entry
            .get("at")
            .and_then(JsonValue::as_str)
            .and_then(memory_core::temporal::parse_instant);
        let Some(at) = at else {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        };
        if at < drop_cutoff_ms {
            archived.push(trimmed.to_owned());
            removed += 1;
            continue;
        }
        let detail_is_text = entry.get("stage").and_then(JsonValue::as_str) == Some("persist")
            && entry.get("verdict").and_then(JsonValue::as_str) == Some("judge")
            && entry.get("error").is_none()
            && entry.get("detail").is_some();
        let refused = entry.get("refused");
        let refused_is_text = refused.is_some_and(|refused| {
            refused.get("text").is_some()
                || (refused.get("verdict").and_then(JsonValue::as_str) == Some("judge")
                    && refused.get("detail").is_some())
        });
        if at < text_cutoff_ms && (entry.get("text").is_some() || detail_is_text || refused_is_text)
        {
            // Verbatim except the text fields: a field this module has never
            // heard of still survives.
            let mut rebuilt: Vec<(String, JsonValue)> = Vec::new();
            for (key, value) in entry.as_object().unwrap_or(&[]) {
                if key == "text" || (key == "detail" && detail_is_text) {
                    continue;
                }
                if key == "refused" {
                    let refused_entries = value.as_object().unwrap_or(&[]);
                    let verdict_is_judge = refused_entries
                        .iter()
                        .any(|(k, v)| k == "verdict" && v.as_str() == Some("judge"));
                    let filtered: Vec<(String, JsonValue)> = refused_entries
                        .iter()
                        .filter(|(k, _)| !(k == "text" || (k == "detail" && verdict_is_judge)))
                        .cloned()
                        .collect();
                    rebuilt.push((key.clone(), JsonValue::Object(filtered)));
                    continue;
                }
                rebuilt.push((key.clone(), value.clone()));
            }
            kept.push((JsonValue::Object(rebuilt).to_json_string(), true));
            archived.push(trimmed.to_owned());
            stripped += 1;
            continue;
        }
        kept.push((trimmed.to_owned(), at < text_cutoff_ms));
    }
    let mut over = kept.len().saturating_sub(JOURNAL_MAX_ROWS);
    if over > 0 {
        kept.retain(|(line, old)| {
            if over == 0 || !*old {
                return true;
            }
            over -= 1;
            archived.push(line.clone());
            removed += 1;
            false
        });
    }
    let kept: Vec<String> = kept.into_iter().map(|(line, _)| line).collect();
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    (body, stripped, removed, archived)
}

/// What landed while the sweep was deciding. Appends only ever grow the
/// journal, so the bytes the sweep read must still be its prefix; anything else
/// means the file was rewritten under the sweep and the offset names nothing.
#[must_use]
pub fn appended_tail(before: &str, after: &str) -> Option<String> {
    after.strip_prefix(before).map(str::to_owned)
}

/// `journal/<ns>/ingest/<id>-<n>.jsonl`, unique per sweep.
#[must_use]
pub fn archive_key(namespace: &str, now_ms: f64) -> String {
    format!(
        "journal/{}/ingest/{}-{}.jsonl",
        memory_core::namespaces::encode_namespace(namespace),
        crate::backup::id_of(now_ms),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// The sweep's read-modify-write for one namespace.
pub async fn sweep_namespace(
    data_dir: &Path,
    namespace: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
) -> Option<SweepOutcome> {
    sweep_namespace_into(
        data_dir,
        namespace,
        text_cutoff_ms,
        drop_cutoff_ms,
        None,
        0.0,
    )
    .await
}

/// [`sweep_namespace`] that first archives what it strips or drops into
/// `sink`; when that write fails the journal is left as it was.
pub async fn sweep_namespace_into(
    data_dir: &Path,
    namespace: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
    sink: Option<&dyn BackupSink>,
    now_ms: f64,
) -> Option<SweepOutcome> {
    let target = journal_path_for(data_dir, namespace);
    let namespace_owned = namespace.to_owned();
    let mut archived_lines: Option<std::collections::HashSet<String>> = None;
    if let Some(sink) = sink {
        let before = memory_store::registry::read_state_file(&target)
            .await
            .unwrap_or_default();
        let (_, _, _, archived) = sweep_body_archived(&before, text_cutoff_ms, drop_cutoff_ms);
        if !archived.is_empty() {
            let key = archive_key(&namespace_owned, now_ms);
            let lines = format!("{}\n", archived.join("\n"));
            if let Err(e) = sink.put(&key, lines.as_bytes()).await {
                eprintln!(
                    "memory: journal archive to {} failed, nothing stripped: {e}",
                    sink.describe()
                );
                return None;
            }
        }
        archived_lines = Some(archived.into_iter().collect());
    }
    one_per_file_lock(&target, || async {
        let Ok(before) = memory_store::registry::read_state_file(&target).await else {
            return Some(SweepOutcome {
                namespace: namespace_owned,
                stripped: 0,
                removed: 0,
            });
        };
        let (body, stripped, removed, archived) =
            sweep_body_archived(&before, text_cutoff_ms, drop_cutoff_ms);
        if let Some(done) = &archived_lines
            && archived.iter().any(|l| !done.contains(l))
        {
            return None;
        }
        let Ok(after) = memory_store::registry::read_state_file(&target).await else {
            return None;
        };
        let tail = appended_tail(&before, &after)?;
        if atomic_write_file(&target, &format!("{body}{tail}"))
            .await
            .is_err()
        {
            return None;
        }
        Some(SweepOutcome {
            namespace: namespace_owned,
            stripped,
            removed,
        })
    })
    .await
}

/// Retained text expires, whole lines expire later, and every configured
/// namespace is swept.
pub async fn sweep_journals(
    data_dir: &Path,
    namespaces: &[String],
    journal_retention_days: u32,
    journal_max_age_days: u32,
    now_ms: f64,
    audit_retention_days: Option<u32>,
    sink: Option<&dyn BackupSink>,
) -> Vec<SweepOutcome> {
    let text_cutoff_ms = now_ms - f64::from(journal_retention_days) * DAY_MS;
    let drop_cutoff_ms = now_ms - f64::from(journal_max_age_days) * DAY_MS;
    let mut swept = Vec::new();
    for namespace in namespaces {
        if let Some(outcome) = sweep_namespace_into(
            data_dir,
            namespace,
            text_cutoff_ms,
            drop_cutoff_ms,
            sink,
            now_ms,
        )
        .await
        {
            swept.push(outcome);
        }
    }
    if let Some(days) = audit_retention_days {
        let _ = crate::settings::sweep_audit(&data_dir.to_string_lossy(), days, now_ms).await;
    }
    swept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn namespace_dir(prefix: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("{error}"));
        path
    }

    #[test]
    fn retention_is_exhaustive_over_the_verdict_set() {
        for verdict in JOURNAL_VERDICTS {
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
        let dir = namespace_dir("memory-journal-");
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
        append_journal_entry(&dir, &entry).await;
        append_journal_entry(&dir, &entry).await;
        let read = read_journal(&dir, "main", 10)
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
        record_dropped(&dropped, "ingest queue", "main")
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
        let filter = JournalMatch {
            stage: Some("buffer".to_owned()),
            limit: 200,
            ..JournalMatch::default()
        };
        assert_eq!(
            select_journal_entries(&entries, &filter),
            vec![buffer.clone()]
        );
        let filter = JournalMatch {
            verdict: Some("held".to_owned()),
            limit: 200,
            ..JournalMatch::default()
        };
        assert_eq!(select_journal_entries(&entries, &filter), vec![buffer]);
        let filter = JournalMatch {
            token_id: Some("google:abc".to_owned()),
            limit: 200,
            ..JournalMatch::default()
        };
        assert_eq!(select_journal_entries(&entries, &filter), entries);
        let filter = JournalMatch {
            token_id: Some("someone-else".to_owned()),
            limit: 200,
            ..JournalMatch::default()
        };
        assert!(select_journal_entries(&entries, &filter).is_empty());
    }

    fn sweep_fixture(
        prefix: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        f64,
        f64,
        String,
        String,
    ) {
        let dir = namespace_dir(prefix);
        let now_ms = memory_core::temporal::parse_instant("2026-06-01T00:00:00.000Z")
            .unwrap_or_else(|| panic!("now"));
        let day = 86_400_000.0;
        let old_at = memory_core::temporal::iso_instant(now_ms - 30.0 * day).unwrap_or_default();
        let recent_at = memory_core::temporal::iso_instant(now_ms - day).unwrap_or_default();
        let ancient_at =
            memory_core::temporal::iso_instant(now_ms - 200.0 * day).unwrap_or_default();
        let mut body = String::new();
        for at in [&old_at, &recent_at, &ancient_at] {
            let entry = buffer_entry(&BufferInput {
                at: Some(at.clone()),
                namespace: "main".to_owned(),
                session_key: "s1".to_owned(),
                observation_id: "obs-1".to_owned(),
                verdict: "held".to_owned(),
                content: Some(if at == &ancient_at { "ancient" } else { "kept" }.to_owned()),
                buffered: None,
                never_store: Vec::new(),
            });
            body.push_str(&serde_json::to_string(&entry).unwrap_or_default());
            body.push('\n');
        }
        body.push_str("{not json\n");
        let file = journal_path_for(&dir, "main");
        std::fs::create_dir_all(file.parent().unwrap_or(&dir))
            .unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(&file, &body).unwrap_or_else(|error| panic!("{error}"));
        (dir, file, now_ms, day, recent_at, body)
    }

    #[tokio::test]
    async fn the_sweep_strips_text_then_lines() {
        let (dir, file, now_ms, day, recent_at, _) = sweep_fixture("memory-sweep-");
        let outcome = sweep_namespace(&dir, "main", now_ms - 14.0 * day, now_ms - 90.0 * day)
            .await
            .unwrap_or_else(|| panic!("the sweep ran"));
        assert_eq!(
            outcome.stripped, 1,
            "the 30-day line keeps its verdict, loses its text"
        );
        assert_eq!(outcome.removed, 2, "the 200-day line and the bad line go");
        let after = std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("{error}"));
        assert!(after.contains(&recent_at));
        assert!(!after.contains("ancient"));
        assert!(!after.contains("{not json"));
        assert_eq!(
            after.matches("\"text\"").count(),
            1,
            "only the recent line keeps its text: {after}"
        );
    }

    struct Refusing;

    impl BackupSink for Refusing {
        fn put<'a>(
            &'a self,
            _: &'a str,
            _: &'a [u8],
        ) -> memory_store::backup::BoxFut<'a, Result<(), StoreError>> {
            Box::pin(async { Err(StoreError::message("sink down")) })
        }
        fn get<'a>(
            &'a self,
            _: &'a str,
        ) -> memory_store::backup::BoxFut<'a, Result<Option<Vec<u8>>, StoreError>> {
            Box::pin(async { Ok(None) })
        }
        fn list<'a>(
            &'a self,
            _: &'a str,
        ) -> memory_store::backup::BoxFut<'a, Result<Vec<String>, StoreError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn dirs<'a>(
            &'a self,
            _: &'a str,
        ) -> memory_store::backup::BoxFut<'a, Result<Vec<String>, StoreError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn delete<'a>(
            &'a self,
            _: &'a str,
        ) -> memory_store::backup::BoxFut<'a, Result<(), StoreError>> {
            Box::pin(async { Ok(()) })
        }
        fn describe(&self) -> String {
            "refusing".to_owned()
        }
    }

    #[tokio::test]
    async fn a_failing_archive_strips_nothing() {
        let (dir, file, now_ms, day, _, body) = sweep_fixture("memory-sweep-refused-");
        let outcome = sweep_namespace_into(
            &dir,
            "main",
            now_ms - 14.0 * day,
            now_ms - 90.0 * day,
            Some(&Refusing),
            now_ms,
        )
        .await;
        assert!(outcome.is_none());
        assert_eq!(std::fs::read_to_string(&file).ok(), Some(body));
    }

    #[tokio::test]
    async fn the_archive_holds_what_the_sweep_strips_and_drops() {
        let (dir, file, now_ms, day, recent_at, body) = sweep_fixture("memory-sweep-archived-");
        let archive = namespace_dir("memory-sweep-archive-");
        let sink = memory_store::backup::FsSink::new(&archive);
        let outcome = sweep_namespace_into(
            &dir,
            "main",
            now_ms - 14.0 * day,
            now_ms - 90.0 * day,
            Some(&sink),
            now_ms,
        )
        .await
        .unwrap_or_else(|| panic!("the sweep ran"));
        assert_eq!((outcome.stripped, outcome.removed), (1, 2));
        let keys = sink.list("journal/main/ingest/").await.unwrap_or_default();
        assert_eq!(keys.len(), 1, "{keys:?}");
        let got = sink.get(&keys[0]).await.ok().flatten().unwrap_or_default();
        let got = String::from_utf8(got).unwrap_or_default();
        let swept: Vec<&str> = body.lines().filter(|l| !l.contains(&recent_at)).collect();
        assert_eq!(got.lines().collect::<Vec<_>>(), swept);
        assert!(got.contains("ancient") && got.contains("\"text\":\"kept\""));
        let after = std::fs::read_to_string(&file).unwrap_or_default();
        assert_eq!(after.matches("\"text\"").count(), 1);
    }

    #[test]
    fn the_row_cap_drops_the_oldest_lines_outside_the_text_window_only() {
        let day = 86_400_000.0;
        let now = 1_780_000_000_000.0;
        let line = |ms: f64, n: usize| {
            format!(
                r#"{{"at":"{}","stage":"observed","namespace":"team","n":{n}}}"#,
                memory_core::temporal::iso_instant(ms).unwrap_or_default()
            )
        };
        let old = JOURNAL_MAX_ROWS + 10;
        let mut raw = String::new();
        for n in 0..old {
            raw.push_str(&line(now - 20.0 * day + n as f64, n));
            raw.push('\n');
        }
        for n in 0..5 {
            raw.push_str(&line(now - day + n as f64, old + n));
            raw.push('\n');
        }
        let (body, _, removed, archived) =
            sweep_body_archived(&raw, now - 14.0 * day, now - 90.0 * day);
        let kept: Vec<&str> = body.lines().collect();
        assert_eq!(kept.len(), JOURNAL_MAX_ROWS);
        assert_eq!(removed, 15);
        assert_eq!(archived.len(), 15);
        assert!(kept[0].contains(r#""n":15}"#));
        assert!(
            kept.last()
                .is_some_and(|l| l.contains(&format!(r#""n":{}}}"#, old + 4)))
        );

        let mut fresh = String::new();
        for n in 0..JOURNAL_MAX_ROWS + 3 {
            fresh.push_str(&line(now - day + n as f64, n));
            fresh.push('\n');
        }
        let (body, _, removed, _) = sweep_body_archived(&fresh, now - 14.0 * day, now - 90.0 * day);
        assert_eq!(removed, 0, "lines inside the text window are never capped");
        assert_eq!(body.lines().count(), JOURNAL_MAX_ROWS + 3);
    }
}
