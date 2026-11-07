//! One line per recall, beside the ingest queue: what was asked, under which
//! parameters, what came back and how long it took (ported from
//! `apps/server/src/recall-journal.ts`).
//!
//! Prompt and returned context pass the same screening and expiration rules as
//! retained ingest text; only an admin reads their content back.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use memory_core::base64url::{base64_url_decode, base64_url_encode};
use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::namespaces::encode_namespace;
use memory_store::atomic::atomic_write_file;
use memory_store::ledger::one_per_file;
use memory_store::port::StoreError;
use memory_store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};

use crate::ingest_queue::{appended_tail, record_dropped};
use crate::log_scrub::scrub_text;
use crate::sanitize::{NeverStoreRule, screen_content};

/// The recall parameters a line records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallParams {
    pub budget_tokens: f64,
    pub limit: f64,
    pub max_hops: f64,
    pub beam_width: f64,
    pub min_score: f64,
    pub hop_decay: f64,
    pub mmr_lambda: f64,
}

/// One graph-walk step, as recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedWalk {
    pub id: String,
    pub score: f64,
    pub hops: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedRerank {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub latency_ms: f64,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub probs: Vec<RerankProb>,
    pub kept: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RerankProb {
    pub id: String,
    pub p: Option<f64>,
}

/// One journal line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallJournalEntry {
    pub at: String,
    /// Orders entries that share an instant; with `at`, the pagination cursor.
    pub seq: u64,
    pub token_id: String,
    pub namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub prompt_hash: String,
    pub params: RecallParams,
    pub seeds: Vec<memory_core::search::port::SearchHit>,
    pub selected_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub walk: Option<Vec<RecordedWalk>>,
    /// `{ id: score }`, the shape the Node reader indexes by id. Kept as raw
    /// JSON so a field this port does not know still round-trips.
    pub scores: JsonValue,
    pub packed_tokens: f64,
    pub truncated: bool,
    pub latency_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerank: Option<RecordedRerank>,
}

/// The input the writer builds one entry from.
#[derive(Clone, Debug)]
pub struct RecallInput {
    pub at: String,
    pub token_id: String,
    pub namespace: String,
    pub session_key: Option<String>,
    pub context: Option<String>,
    pub prompt: String,
    pub params: RecallParams,
    pub seeds: Vec<memory_core::search::port::SearchHit>,
    pub selected_ids: Vec<String>,
    pub walk: Option<Vec<RecordedWalk>>,
    pub ranked: Vec<(String, f64)>,
    pub packed_tokens: f64,
    pub truncated: bool,
    pub latency_ms: f64,
    pub never_store: Vec<NeverStoreRule>,
    pub rerank: Option<RecordedRerank>,
}

/// `recallParamsOf`.
#[must_use]
pub fn recall_params_of(params: &RecallParams) -> RecallParams {
    params.clone()
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// `recallEntry`: the next process sequence number, screening the text.
#[must_use]
pub fn recall_entry(input: &RecallInput) -> RecallJournalEntry {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let prompt_hash = compute_hash(&input.prompt);
    let (prompt, prompt_hash) = if screen_content(&input.prompt, &input.never_store).store {
        (Some(scrub_text(&input.prompt)), prompt_hash)
    } else {
        (None, prompt_hash)
    };
    let context_hash = input.context.as_deref().map(compute_hash);
    let context = match input.context.as_deref() {
        Some(context) if screen_content(context, &input.never_store).store => {
            Some(scrub_text(context))
        }
        Some(_) => None,
        None => None,
    };
    RecallJournalEntry {
        at: input.at.clone(),
        seq,
        token_id: input.token_id.clone(),
        namespace: input.namespace.clone(),
        session_key: input.session_key.clone(),
        context,
        context_hash,
        prompt,
        prompt_hash,
        params: input.params.clone(),
        seeds: input.seeds.clone(),
        selected_ids: input.selected_ids.clone(),
        walk: input.walk.clone(),
        scores: scores_json(&input.ranked),
        packed_tokens: input.packed_tokens,
        truncated: input.truncated,
        latency_ms: input.latency_ms,
        rerank: input.rerank.clone(),
    }
}

/// The `scores` object: one member per ranked id, in rank order.
#[must_use]
pub fn scores_json(ranked: &[(String, f64)]) -> JsonValue {
    JsonValue::Object(
        ranked
            .iter()
            .map(|(id, score)| (id.clone(), JsonValue::Number(*score)))
            .collect(),
    )
}

/// `withoutPrompt`: the line minus prompt and context.
#[must_use]
pub fn without_prompt(entry: &RecallJournalEntry) -> RecallJournalEntry {
    RecallJournalEntry {
        prompt: None,
        context: None,
        ..entry.clone()
    }
}

#[must_use]
pub fn recall_journal_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(encode_namespace(namespace))
        .join("recall-journal.jsonl")
}

#[must_use]
pub fn recall_dropped_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(encode_namespace(namespace))
        .join("recall-journal-dropped.json")
}

/// `readRecallDropped`.
pub async fn read_recall_dropped(data_dir: &Path, namespace: &str) -> Result<u64, StoreError> {
    Ok(
        memory_store::ledger::read_dropped_count(&recall_dropped_path_for(data_dir, namespace))
            .await?
            .count,
    )
}

/// `appendRecallEntry`: never throws — losing the record of a recall must not
/// lose the recall.
pub async fn append_recall_entry(data_dir: &Path, entry: &RecallJournalEntry) {
    let target = recall_journal_path_for(data_dir, &entry.namespace);
    let line = match serde_json::to_string(entry) {
        Ok(line) => line,
        Err(_) => return,
    };
    if append_state_file(&target, &format!("{line}\n"))
        .await
        .is_err()
    {
        let _ = record_dropped(
            &recall_dropped_path_for(data_dir, &entry.namespace),
            "recall journal",
            &entry.namespace,
        )
        .await;
    }
}

/// `readRecallJournal`: newest first, by instant then sequence.
pub async fn read_recall_journal(
    data_dir: &Path,
    namespace: &str,
) -> Result<Vec<RecallJournalEntry>, StoreError> {
    let raw = read_state(&recall_journal_path_for(data_dir, namespace)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut entries: Vec<RecallJournalEntry> = raw
        .split('\n')
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str(trimmed).ok()
            }
        })
        .collect();
    entries.sort_by(newer);
    Ok(entries)
}

pub async fn read_recall_journal_tail(
    data_dir: &Path,
    namespace: &str,
    enough: impl Fn(&[RecallJournalEntry]) -> bool,
) -> Result<Vec<RecallJournalEntry>, StoreError> {
    let target = recall_journal_path_for(data_dir, namespace);
    let mut entries = match memory_store::ledger::read_jsonl_tail(&target, enough).await? {
        Some(rows) => rows,
        None => return read_recall_journal(data_dir, namespace).await,
    };
    entries.sort_by(newer);
    Ok(entries)
}

pub async fn read_recall_journal_since(
    data_dir: &Path,
    namespace: &str,
    since_ms: f64,
) -> Result<Vec<RecallJournalEntry>, StoreError> {
    read_recall_journal_tail(data_dir, namespace, |rows| {
        rows.iter()
            .any(|e| crate::parse_instant(&e.at).is_some_and(|at| at < since_ms - 86_400_000.0))
    })
    .await
}

/// `newer`: descending by instant, then sequence.
#[must_use]
pub fn newer(left: &RecallJournalEntry, right: &RecallJournalEntry) -> std::cmp::Ordering {
    if left.at != right.at {
        // Newest first: a later instant sorts before.
        return right.at.cmp(&left.at);
    }
    right.seq.cmp(&left.seq)
}

/// The selection filter over recall lines.
#[derive(Clone, Debug, Default)]
pub struct RecallMatch {
    pub token_id: Option<String>,
    pub session: Option<String>,
    pub since: Option<f64>,
    pub until: Option<f64>,
}

#[must_use]
pub fn matches_recall_entry(entry: &RecallJournalEntry, filter: &RecallMatch) -> bool {
    if filter
        .session
        .as_deref()
        .is_some_and(|session| entry.session_key.as_deref() != Some(session))
    {
        return false;
    }
    if filter
        .token_id
        .as_deref()
        .is_some_and(|token| entry.token_id != token)
    {
        return false;
    }
    if filter.since.is_some() || filter.until.is_some() {
        let Some(at) = crate::parse_instant(&entry.at) else {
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

/// The keyset cursor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub at: String,
    pub seq: u64,
}

#[must_use]
pub fn encode_cursor(cursor: &Cursor) -> String {
    let json = serde_json::to_string(cursor).unwrap_or_default();
    base64_url_encode(json.as_bytes())
}

#[must_use]
pub fn decode_cursor(raw: &str) -> Option<Cursor> {
    let json = base64_url_decode(raw).ok()?;
    serde_json::from_str(&json).ok()
}

/// One page of the journal.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallPage {
    pub entries: Vec<RecallJournalEntry>,
    /// Names the last entry returned; `None` when nothing older remains.
    pub cursor: Option<String>,
}

/// `pageRecallJournal`: the cursor names an entry, not an offset.
#[must_use]
pub fn page_recall_journal(
    entries: &[RecallJournalEntry],
    cursor: Option<&Cursor>,
    limit: usize,
) -> RecallPage {
    let from: Vec<&RecallJournalEntry> = match cursor {
        None => entries.iter().collect(),
        Some(cursor) => entries
            .iter()
            .filter(|entry| {
                if entry.at != cursor.at {
                    entry.at < cursor.at
                } else {
                    entry.seq < cursor.seq
                }
            })
            .collect(),
    };
    let page: Vec<RecallJournalEntry> = from
        .iter()
        .take(limit)
        .map(|entry| (*entry).clone())
        .collect();
    let more = page.len() < from.len();
    let next = page.last().filter(|_| more).map(|last| {
        encode_cursor(&Cursor {
            at: last.at.clone(),
            seq: last.seq,
        })
    });
    RecallPage {
        entries: page,
        cursor: next,
    }
}

const DAY_MS: f64 = 86_400_000.0;

/// One namespace's sweep counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallSweepOutcome {
    pub namespace: String,
    pub stripped: u64,
    pub removed: u64,
}

/// `sweepBody`: strips prompt/context, then drops whole lines.
#[must_use]
pub fn sweep_body(raw: &str, text_cutoff_ms: f64, drop_cutoff_ms: f64) -> (String, u64, u64) {
    let mut kept: Vec<(String, bool)> = Vec::new();
    let mut stripped = 0u64;
    let mut removed = 0u64;
    for line in raw.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RecallJournalEntry>(trimmed) else {
            removed += 1;
            continue;
        };
        let Some(at) = crate::parse_instant(&entry.at) else {
            removed += 1;
            continue;
        };
        if at < drop_cutoff_ms {
            removed += 1;
            continue;
        }
        if at < text_cutoff_ms && (entry.prompt.is_some() || entry.context.is_some()) {
            kept.push((
                serde_json::to_string(&without_prompt(&entry)).unwrap_or_default(),
                true,
            ));
            stripped += 1;
            continue;
        }
        kept.push((trimmed.to_owned(), at < text_cutoff_ms));
    }
    let mut over = kept
        .len()
        .saturating_sub(crate::ingest_queue::JOURNAL_MAX_ROWS);
    kept.retain(|(_, old)| {
        if over == 0 || !*old {
            return true;
        }
        over -= 1;
        removed += 1;
        false
    });
    let kept: Vec<String> = kept.into_iter().map(|(line, _)| line).collect();
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    (body, stripped, removed)
}

async fn rewrite_namespace(
    data_dir: &Path,
    namespace: &str,
    text_cutoff_ms: f64,
    drop_cutoff_ms: f64,
) -> Option<RecallSweepOutcome> {
    let target = recall_journal_path_for(data_dir, namespace);
    let namespace_owned = namespace.to_owned();
    one_per_file(&target, || async {
        let Ok(before) = memory_store::registry::read_state_file(&target).await else {
            return Some(RecallSweepOutcome {
                namespace: namespace_owned,
                stripped: 0,
                removed: 0,
            });
        };
        let (body, stripped, removed) = sweep_body(&before, text_cutoff_ms, drop_cutoff_ms);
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
        Some(RecallSweepOutcome {
            namespace: namespace_owned,
            stripped,
            removed,
        })
    })
    .await
}

/// The sweep policy.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallSweepPolicy {
    /// Prompt text expires with the ingest queue's retained text.
    pub journal_retention_days: f64,
    /// Whole entries expire sooner; absent skips the sweep.
    pub recall_journal_retention_days: Option<f64>,
    pub namespaces: Vec<String>,
}

/// `sweepRecallJournals`.
pub async fn sweep_recall_journals(
    data_dir: &Path,
    policy: &RecallSweepPolicy,
    now_ms: f64,
) -> Vec<RecallSweepOutcome> {
    let Some(entry_days) = policy.recall_journal_retention_days else {
        return Vec::new();
    };
    let text_cutoff_ms = now_ms - policy.journal_retention_days * DAY_MS;
    let drop_cutoff_ms = now_ms - entry_days * DAY_MS;
    let mut swept = Vec::new();
    for namespace in &policy.namespaces {
        if let Some(outcome) =
            rewrite_namespace(data_dir, namespace, text_cutoff_ms, drop_cutoff_ms).await
        {
            swept.push(outcome);
        }
    }
    swept
}

/// `js_trim` is used by callers building prompts; re-exported so the recall
/// path trims exactly like Node's `String.prototype.trim`.
#[must_use]
pub fn trimmed(text: &str) -> &str {
    js_trim(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> RecallParams {
        RecallParams {
            budget_tokens: 1000.0,
            limit: 8.0,
            max_hops: 2.0,
            beam_width: 4.0,
            min_score: 0.1,
            hop_decay: 0.7,
            mmr_lambda: 0.7,
        }
    }

    fn entry(seq: u64, at: &str) -> RecallJournalEntry {
        RecallJournalEntry {
            at: at.to_owned(),
            seq,
            token_id: "google:abc".to_owned(),
            namespace: "main".to_owned(),
            session_key: Some("s1".to_owned()),
            context: None,
            context_hash: None,
            prompt: Some("a prompt".to_owned()),
            prompt_hash: "h".to_owned(),
            params: params(),
            seeds: Vec::new(),
            selected_ids: Vec::new(),
            walk: None,
            scores: JsonValue::Object(Vec::new()),
            packed_tokens: 10.0,
            truncated: false,
            latency_ms: 5.0,
            rerank: None,
        }
    }

    #[test]
    fn a_credential_shaped_prompt_keeps_its_hash_and_loses_its_text() {
        let input = RecallInput {
            at: "2026-06-15T00:00:00.000Z".to_owned(),
            token_id: "google:abc".to_owned(),
            namespace: "main".to_owned(),
            session_key: None,
            context: Some("a normal context".to_owned()),
            prompt: "my key is sk-abcdefghij0123456789xy".to_owned(),
            params: params(),
            seeds: Vec::new(),
            selected_ids: Vec::new(),
            walk: None,
            ranked: Vec::new(),
            packed_tokens: 0.0,
            truncated: false,
            latency_ms: 0.0,
            never_store: Vec::new(),
            rerank: None,
        };
        let entry = recall_entry(&input);
        assert!(entry.prompt.is_none(), "the credential is not retained");
        assert!(!entry.prompt_hash.is_empty());
        assert_eq!(entry.context.as_deref(), Some("a normal context"));
    }

    #[test]
    fn the_order_is_instant_then_sequence_and_the_cursor_is_total() {
        let entries = vec![
            entry(1, "2026-06-15T00:00:00.000Z"),
            entry(2, "2026-06-15T00:00:00.000Z"),
            entry(3, "2026-06-14T00:00:00.000Z"),
        ];
        let mut sorted = entries.clone();
        sorted.sort_by(newer);
        assert_eq!(
            sorted.iter().map(|entry| entry.seq).collect::<Vec<u64>>(),
            vec![2, 1, 3]
        );
        let page = page_recall_journal(&sorted, None, 2);
        assert_eq!(page.entries.len(), 2);
        let cursor = page.cursor.clone().unwrap_or_else(|| panic!("a cursor"));
        let next = page_recall_journal(&sorted, decode_cursor(&cursor).as_ref(), 2);
        assert_eq!(next.entries.len(), 1);
        assert_eq!(next.entries[0].seq, 3);
        assert!(next.cursor.is_none());
    }

    #[test]
    fn the_sweep_strips_prompt_text_before_dropping_lines() {
        let now = crate::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let day = 86_400_000.0;
        let old = serde_json::to_string(&entry(
            1,
            &crate::iso_instant(now - 40.0 * day).unwrap_or_default(),
        ))
        .unwrap_or_default();
        let dropped = serde_json::to_string(&entry(
            2,
            &crate::iso_instant(now - 400.0 * day).unwrap_or_default(),
        ))
        .unwrap_or_default();
        let mut fresh_entry = entry(3, &crate::iso_instant(now - day).unwrap_or_default());
        fresh_entry.prompt = Some("a kept prompt".to_owned());
        let fresh = serde_json::to_string(&fresh_entry).unwrap_or_default();
        let raw = format!("{old}\n{dropped}\n{fresh}\n");
        let (body, stripped, removed) = sweep_body(&raw, now - 30.0 * day, now - 365.0 * day);
        assert_eq!(stripped, 1);
        assert_eq!(removed, 1);
        assert!(!body.contains("a prompt"), "the old prompt is stripped");
        assert!(body.contains("a kept prompt"));
        assert!(body.contains("\"seq\":3"));
    }
}
