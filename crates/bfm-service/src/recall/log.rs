//! One line per recall, beside the ingest log: what was asked, under which
//! parameters, what came back and how long it took.
//!
//! Prompt and returned context pass the same screening and expiration rules as
//! retained ingest text; only an admin reads their content back.

use bfm_core::log;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bfm_core::base64url::{base64_url_decode, base64_url_encode};
use bfm_core::content_hash::compute_hash;
use bfm_core::json::num;
use bfm_core::namespaces::encode_namespace;
use bfm_store::port::StoreError;
use bfm_store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ingest_log::record_dropped;
use crate::sanitize::{NeverStoreRule, screen_content};
use crate::stream_sweep::{Plan, Verdict, sweep};
use bfm_core::scrub::scrub_text;

pub const RECALL_LOG_RETENTION_DAYS: f64 = 7.0;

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

/// One recall-log line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallLogEntry {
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
    pub seeds: Vec<bfm_core::search::port::SearchHit>,
    pub selected_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub walk: Option<Vec<RecordedWalk>>,
    /// `{ id: score }`, the shape readers index by id. Kept as raw
    /// JSON so an unknown field still round-trips.
    pub scores: Value,
    #[serde(serialize_with = "rounded")]
    pub packed_tokens: f64,
    pub truncated: bool,
    #[serde(serialize_with = "rounded")]
    pub latency_ms: f64,
}

fn rounded<S: serde::Serializer>(x: &f64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_i64(x.round() as i64)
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
    pub seeds: Vec<bfm_core::search::port::SearchHit>,
    pub selected_ids: Vec<String>,
    pub walk: Option<Vec<RecordedWalk>>,
    pub ranked: Vec<(String, f64)>,
    pub packed_tokens: f64,
    pub truncated: bool,
    pub latency_ms: f64,
    pub never_store: Vec<NeverStoreRule>,
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// `recallEntry`: the next process sequence number, screening the text.
#[must_use]
pub fn recall_entry(input: &RecallInput) -> RecallLogEntry {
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
    RecallLogEntry {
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
    }
}

/// The `scores` object: one member per ranked id, in rank order.
#[must_use]
pub fn scores_json(ranked: &[(String, f64)]) -> Value {
    Value::Object(
        ranked
            .iter()
            .map(|(id, score)| (id.clone(), num(*score)))
            .collect(),
    )
}

/// `withoutPrompt`: the line minus prompt and context.
#[must_use]
pub fn without_prompt(entry: &RecallLogEntry) -> RecallLogEntry {
    RecallLogEntry {
        prompt: None,
        context: None,
        ..entry.clone()
    }
}

#[must_use]
pub fn recall_log_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(encode_namespace(namespace))
        .join("recall-log.jsonl")
}

#[must_use]
pub fn recall_dropped_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(encode_namespace(namespace))
        .join("recall-log-dropped.json")
}

/// `appendRecallEntry`: never throws — losing the record of a recall must not
/// lose the recall.
pub async fn append_recall_entry(data_dir: &Path, entry: &RecallLogEntry) {
    let target = recall_log_path_for(data_dir, &entry.namespace);
    let line = match serde_json::to_string(entry) {
        Ok(line) => line,
        Err(_) => return,
    };
    if append_state_file(&target, &format!("{line}\n"))
        .await
        .is_err()
    {
        let _ = record_dropped(&recall_dropped_path_for(data_dir, &entry.namespace)).await;
    }
}

/// Newest first, by instant then sequence.
pub async fn read_recall_log(
    data_dir: &Path,
    namespace: &str,
) -> Result<Vec<RecallLogEntry>, StoreError> {
    let raw = read_state(&recall_log_path_for(data_dir, namespace)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut entries: Vec<RecallLogEntry> = raw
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

pub async fn read_recall_log_tail(
    data_dir: &Path,
    namespace: &str,
    enough: impl Fn(&[RecallLogEntry]) -> bool,
) -> Result<Vec<RecallLogEntry>, StoreError> {
    let target = recall_log_path_for(data_dir, namespace);
    let mut entries = match bfm_store::ledger::read_jsonl_tail(&target, enough).await? {
        Some(rows) => rows,
        None => return read_recall_log(data_dir, namespace).await,
    };
    entries.sort_by(newer);
    Ok(entries)
}

pub async fn read_recall_log_since(
    data_dir: &Path,
    namespace: &str,
    since_ms: f64,
) -> Result<Vec<RecallLogEntry>, StoreError> {
    let target = recall_log_path_for(data_dir, namespace);
    if let Some(mut rows) = bfm_store::ledger::read_jsonl_since::<RecallLogEntry>(
        &target,
        since_ms - 86_400_000.0,
        |e| crate::parse_instant(&e.at),
    )
    .await?
    {
        rows.sort_by(newer);
        return Ok(rows);
    }
    read_recall_log_tail(data_dir, namespace, |rows| {
        rows.iter()
            .any(|e| crate::parse_instant(&e.at).is_some_and(|at| at < since_ms - 86_400_000.0))
    })
    .await
}

/// `newer`: descending by instant, then sequence.
#[must_use]
pub fn newer(left: &RecallLogEntry, right: &RecallLogEntry) -> std::cmp::Ordering {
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
pub fn matches_recall_entry(entry: &RecallLogEntry, filter: &RecallMatch) -> bool {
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

/// One page of the recall log.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallPage {
    pub entries: Vec<RecallLogEntry>,
    /// Names the last entry returned; `None` when nothing older remains.
    pub cursor: Option<String>,
}

/// The cursor names an entry, not an offset.
#[must_use]
pub fn page_recall_log(
    entries: &[RecallLogEntry],
    cursor: Option<&Cursor>,
    limit: usize,
) -> RecallPage {
    let from: Vec<&RecallLogEntry> = match cursor {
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
    let page: Vec<RecallLogEntry> = from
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
        let Ok(entry) = serde_json::from_str::<RecallLogEntry>(trimmed) else {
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
        .saturating_sub(crate::ingest_log::sweep::LOG_MAX_ROWS);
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
    let target = recall_log_path_for(data_dir, namespace);
    let mark = data_dir
        .join(encode_namespace(namespace))
        .join("recall-log-swept.json");
    let verdict = |raw: &str| {
        let (body, stripped, removed) = sweep_body(raw, text_cutoff_ms, drop_cutoff_ms);
        Verdict {
            body,
            stripped: i64::try_from(stripped).unwrap_or(i64::MAX),
            removed: i64::try_from(removed).unwrap_or(i64::MAX),
        }
    };
    let plan = Plan {
        text_cutoff_ms,
        drop_cutoff_ms,
        max_rows: crate::ingest_log::sweep::LOG_MAX_ROWS as u64,
        full_scan_rows: crate::stream_sweep::FULL_SCAN_ROWS,
        verdict: &verdict,
        archive: None,
    };
    match sweep(&target, &mark, &plan).await {
        Ok(counts) => Some(RecallSweepOutcome {
            namespace: namespace.to_owned(),
            stripped: u64::try_from(counts.stripped).unwrap_or(0),
            removed: u64::try_from(counts.removed).unwrap_or(0),
        }),
        Err(e) => {
            log::warn(
                "service",
                "recall log sweep stopped",
                &[
                    ("namespace", Value::String(namespace.to_string())),
                    ("error", Value::String(e.to_string())),
                ],
            );
            None
        }
    }
}

/// The sweep policy.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallSweepPolicy {
    /// Prompt text expires with the ingest log's retained text.
    pub ingest_log_retention_days: f64,
    /// Whole entries expire sooner; absent skips the sweep.
    pub recall_log_retention_days: Option<f64>,
    pub namespaces: Vec<String>,
}

/// `sweepRecallLogs`.
pub async fn sweep_recall_logs(
    data_dir: &Path,
    policy: &RecallSweepPolicy,
    now_ms: f64,
) -> Vec<RecallSweepOutcome> {
    let Some(entry_days) = policy.recall_log_retention_days else {
        return Vec::new();
    };
    let text_cutoff_ms = now_ms - policy.ingest_log_retention_days * DAY_MS;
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

/// Scrubs erased memory ids and content needles out of `recall-log.jsonl` for
/// `namespace` (`seeds`, `selectedIds`, `walk`, `scores`, `context`, `prompt`).
pub async fn scrub_recall_log(
    data_dir: &Path,
    namespace: &str,
    ids: &[String],
    needles: &[String],
) {
    if ids.is_empty() && needles.is_empty() {
        return;
    }
    let id_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let target = recall_log_path_for(data_dir, namespace);
    let _ = crate::stream_sweep::scrub_stream(&target, &|chunk| {
        let mut lines: Vec<String> = Vec::new();
        let mut stripped = 0i64;
        for line in chunk.split('\n') {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(mut entry) = serde_json::from_str::<RecallLogEntry>(trimmed) else {
                lines.push(trimmed.to_owned());
                continue;
            };
            let mut changed = false;
            let orig_seeds = entry.seeds.len();
            entry.seeds.retain(|h| !id_set.contains(h.id.as_str()));
            let mut hit_id = entry.seeds.len() != orig_seeds;

            let orig_sel = entry.selected_ids.len();
            entry
                .selected_ids
                .retain(|id| !id_set.contains(id.as_str()));
            hit_id |= entry.selected_ids.len() != orig_sel;

            if let Some(walk) = &mut entry.walk {
                let orig_walk = walk.len();
                walk.retain(|w| !id_set.contains(w.id.as_str()));
                hit_id |= walk.len() != orig_walk;
                for w in walk {
                    if w.from.as_deref().is_some_and(|f| id_set.contains(f)) {
                        w.from = None;
                        hit_id = true;
                    }
                }
            }
            if let Value::Object(map) = &mut entry.scores {
                for id in ids {
                    if map.remove(id).is_some() {
                        hit_id = true;
                    }
                }
            }
            changed |= hit_id;
            if (hit_id
                || entry
                    .context
                    .as_deref()
                    .is_some_and(|c| crate::sanitize::text_matches_erased(c, ids, needles)))
                && entry.context.is_some()
            {
                entry.context = None;
                changed = true;
            }
            if (hit_id
                || entry
                    .prompt
                    .as_deref()
                    .is_some_and(|p| crate::sanitize::text_matches_erased(p, ids, needles)))
                && entry.prompt.is_some()
            {
                entry.prompt = None;
                changed = true;
            }
            if changed && let Ok(out) = serde_json::to_string(&entry) {
                stripped += 1;
                lines.push(out);
            } else {
                lines.push(trimmed.to_owned());
            }
        }
        let body = if lines.is_empty() {
            String::new()
        } else {
            format!("{}\n", lines.join("\n"))
        };
        Verdict {
            body,
            stripped,
            removed: 0,
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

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

    fn entry(seq: u64, at: &str) -> RecallLogEntry {
        RecallLogEntry {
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
            scores: Value::Object(Map::new()),
            packed_tokens: 10.0,
            truncated: false,
            latency_ms: 5.0,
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
        let page = page_recall_log(&sorted, None, 2);
        assert_eq!(page.entries.len(), 2);
        let cursor = page.cursor.clone().unwrap_or_else(|| panic!("a cursor"));
        let next = page_recall_log(&sorted, decode_cursor(&cursor).as_ref(), 2);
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
