//! The corrections ledger: one file answers what corrections the system saw
//! and what it did with them.
//!
//! A detection, an application, a refusal and an undo share a record shape
//! because the read models over this ledger should not have to know which
//! writer produced a line; `kind` says that. The id is a replay guard, not an
//! identity: a retried observation records once even though its text is seen
//! twice, and `occurrences` carries the second and later sightings of the same
//! id.

use std::path::{Path, PathBuf};

use crate::core::json::num;
use crate::store::ledger::one_per_file;
use crate::store::port::{LockFailed, StoreError, skipped_round};
use crate::store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::service::random::hex_lower;

/// One sighting of a detection: a replay inside the window is not a repeat.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionOccurrence {
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
}

/// The lifecycle fields an application replaced, captured before the patch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_at: Option<String>,
    #[serde(rename = "invalid_at", skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersession_cause: Option<String>,
}

impl CorrectionSnapshot {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.superseded_by.is_none()
            && self.superseded_at.is_none()
            && self.invalid_at.is_none()
            && self.supersession_cause.is_none()
    }
}

/// One ledger record. The field order is the writer's; the file is read by
/// both engines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionRecord {
    pub id: String,
    pub at: String,
    pub namespace: String,
    pub kind: String,
    pub trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polarity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<CorrectionSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrences: Option<Vec<CorrectionOccurrence>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<f64>,
}

/// The record without its derived id, the shape every writer carries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionEvent {
    pub at: String,
    pub namespace: String,
    pub kind: String,
    pub trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub polarity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<CorrectionSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occurrences: Option<Vec<CorrectionOccurrence>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<f64>,
}

impl CorrectionEvent {
    #[must_use]
    pub fn into_record(self) -> CorrectionRecord {
        let id = correction_id(&self);
        CorrectionRecord {
            id,
            at: self.at,
            namespace: self.namespace,
            kind: self.kind,
            trigger: self.trigger,
            polarity: self.polarity,
            confidence: self.confidence,
            token_id: self.token_id,
            session_key: self.session_key,
            target_hint: self.target_hint,
            superseded_id: self.superseded_id,
            successor_id: self.successor_id,
            target_key: self.target_key,
            previous_status: self.previous_status,
            previous: self.previous,
            occurrences: self.occurrences,
            proposal: self.proposal,
            reason: self.reason,
            candidates: self.candidates,
        }
    }
}

impl From<&CorrectionRecord> for CorrectionEvent {
    fn from(record: &CorrectionRecord) -> Self {
        Self {
            at: record.at.clone(),
            namespace: record.namespace.clone(),
            kind: record.kind.clone(),
            trigger: record.trigger.clone(),
            polarity: record.polarity.clone(),
            confidence: record.confidence,
            token_id: record.token_id.clone(),
            session_key: record.session_key.clone(),
            target_hint: record.target_hint.clone(),
            superseded_id: record.superseded_id.clone(),
            successor_id: record.successor_id.clone(),
            target_key: record.target_key.clone(),
            previous_status: record.previous_status.clone(),
            previous: record.previous.clone(),
            occurrences: record.occurrences.clone(),
            proposal: record.proposal.clone(),
            reason: record.reason.clone(),
            candidates: record.candidates,
        }
    }
}

#[must_use]
pub fn corrections_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("corrections.jsonl")
}

/// `correctionId`: namespace + target + trigger + marker, SHA-256, `cor_`.
#[must_use]
pub fn correction_id(event: &CorrectionEvent) -> String {
    let target = event
        .superseded_id
        .as_deref()
        .or(event.target_hint.as_deref())
        .unwrap_or("");
    let marker = if event.kind == "undone" {
        format!(
            "undone:{}",
            event
                .successor_id
                .as_deref()
                .or(event.polarity.as_deref())
                .unwrap_or("")
        )
    } else {
        event.successor_id.clone().unwrap_or_else(|| {
            format!("{}:{}", event.kind, event.polarity.as_deref().unwrap_or(""))
        })
    };
    let key = format!(
        "{}\u{0}{target}\u{0}{}\u{0}{marker}",
        event.namespace, event.trigger
    );
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    format!("cor_{}", &hex_lower(&hasher.finalize())[..24])
}

fn text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn occurrence_of(value: Option<&Value>) -> Option<Vec<CorrectionOccurrence>> {
    let Some(Value::Array(items)) = value else {
        return None;
    };
    let mut out = Vec::new();
    for item in items {
        let Some(at) = text(item.get("at")) else {
            continue;
        };
        out.push(CorrectionOccurrence {
            at,
            session_key: text(item.get("sessionKey")),
        });
    }
    if out.is_empty() { None } else { Some(out) }
}

fn snapshot_of(value: Option<&Value>) -> Option<CorrectionSnapshot> {
    let Some(Value::Object(_)) = value else {
        return None;
    };
    let snapshot = CorrectionSnapshot {
        status: text(value.and_then(|item| item.get("status"))),
        superseded_by: text(value.and_then(|item| item.get("supersededBy"))),
        superseded_at: text(value.and_then(|item| item.get("supersededAt"))),
        invalid_at: text(value.and_then(|item| item.get("invalid_at"))),
        supersession_cause: text(value.and_then(|item| item.get("supersessionCause"))),
    };
    if snapshot.is_empty() {
        None
    } else {
        Some(snapshot)
    }
}

/// `parseCorrectionLine`: a line written before ids and attribution existed
/// still reads; only a line without a timestamp or a namespace is refused.
#[must_use]
pub fn parse_correction_line(line: &str) -> Option<CorrectionRecord> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(trimmed) else {
        return None;
    };
    let field = |key: &str| -> Option<&Value> { fields.get_key_value(key).map(|(_, value)| value) };
    let at = text(field("at"))?;
    let namespace = text(field("namespace"))?;
    let superseded_id = text(field("supersededId"));
    let declared = field("kind").and_then(Value::as_str);
    let kind = match declared {
        Some("detected") => "detected",
        Some("undone") => "undone",
        Some("applied") => "applied",
        _ if superseded_id.is_some() => "applied",
        _ => "unresolved",
    };
    let polarity = match field("polarity").and_then(Value::as_str) {
        Some("update") => Some("update".to_owned()),
        Some("retract") => Some("retract".to_owned()),
        _ => None,
    };
    let record = CorrectionRecord {
        id: text(field("id")).unwrap_or_default(),
        at,
        namespace,
        kind: kind.to_owned(),
        trigger: text(field("trigger")).unwrap_or_else(|| "unknown".to_owned()),
        polarity,
        confidence: finite(field("confidence")),
        token_id: text(field("tokenId")),
        session_key: text(field("sessionKey")),
        target_hint: text(field("targetHint")),
        superseded_id,
        successor_id: text(field("successorId")),
        target_key: text(field("targetKey")),
        previous_status: text(field("previousStatus")),
        previous: snapshot_of(field("previous")),
        occurrences: occurrence_of(field("occurrences")),
        proposal: text(field("proposal")),
        reason: text(field("reason")),
        candidates: finite(field("candidates")),
    };
    if record.id.is_empty() {
        Some(record.with_derived_id())
    } else {
        Some(record)
    }
}

impl CorrectionRecord {
    fn with_derived_id(self) -> Self {
        let id = correction_id(&CorrectionEvent::from(&self));
        CorrectionRecord { id, ..self }
    }

    /// Serialize one record the way the writer appends it.
    #[must_use]
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// `readCorrections`.
pub async fn read_corrections(data_dir: &Path) -> Result<Vec<CorrectionRecord>, StoreError> {
    let raw = read_state(&corrections_path(data_dir)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    Ok(raw.split('\n').filter_map(parse_correction_line).collect())
}

/// A replay and a repeat share an id; the occurrence list tells them apart.
const OCCURRENCE_CAP: usize = 10;
/// A second sighting inside this window, from the same session, is the first
/// one retried.
const OCCURRENCE_REPLAY_MS: f64 = 30_000.0;

fn occurrences_of(record: &CorrectionRecord) -> Vec<CorrectionOccurrence> {
    match &record.occurrences {
        Some(occurrences) if !occurrences.is_empty() => occurrences.clone(),
        _ => vec![CorrectionOccurrence {
            at: record.at.clone(),
            session_key: record.session_key.clone(),
        }],
    }
}

fn immediate_replay(held: &CorrectionRecord, incoming: &CorrectionRecord) -> bool {
    let Some(incoming_session) = incoming.session_key.as_deref() else {
        return true;
    };
    let Some(last) = occurrences_of(held).last().cloned() else {
        return false;
    };
    if last.session_key.as_deref() != Some(incoming_session) {
        return false;
    }
    let (Some(before), Some(after)) = (
        crate::service::parse_instant(&last.at),
        crate::service::parse_instant(&incoming.at),
    ) else {
        return true;
    };
    (after - before).abs() <= OCCURRENCE_REPLAY_MS
}

fn with_occurrence(held: &CorrectionRecord, incoming: &CorrectionRecord) -> CorrectionRecord {
    let mut next = occurrences_of(held);
    next.push(CorrectionOccurrence {
        at: incoming.at.clone(),
        session_key: incoming.session_key.clone(),
    });
    let keep = next.len().saturating_sub(OCCURRENCE_CAP);
    CorrectionRecord {
        occurrences: Some(next.split_off(keep)),
        ..held.clone()
    }
}

/// Why a write landed or did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorrectionWriteReason {
    Recorded,
    Replay,
    Failed,
}

/// `CorrectionWrite`: best-effort; losing a line must not lose the turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorrectionWrite {
    pub written: bool,
    pub reason: CorrectionWriteReason,
}

/// `writeCorrection`, returning any store error so transactional callers can roll back.
pub async fn try_write_correction(
    data_dir: &Path,
    event: &CorrectionEvent,
) -> Result<CorrectionWrite, StoreError> {
    let record = event.clone().into_record();
    let target = corrections_path(data_dir);
    one_per_file(&target, || async {
        let raw = read_state(&target).await?;
        let mut lines: Vec<String> = raw
            .as_deref()
            .unwrap_or_default()
            .split('\n')
            .map(str::to_owned)
            .collect();
        let mut held: Option<(usize, CorrectionRecord)> = None;
        for (index, line) in lines.iter().enumerate() {
            if let Some(parsed) = parse_correction_line(line)
                && parsed.id == record.id
            {
                held = Some((index, parsed));
                break;
            }
        }
        match held {
            None => {
                append_state_file(&target, &format!("{}\n", record.to_line())).await?;
                Ok(CorrectionWrite {
                    written: true,
                    reason: CorrectionWriteReason::Recorded,
                })
            }
            Some((index, held)) => {
                if immediate_replay(&held, &record) {
                    return Ok(CorrectionWrite {
                        written: false,
                        reason: CorrectionWriteReason::Replay,
                    });
                }
                lines[index] = with_occurrence(&held, &record).to_line();
                let body: Vec<String> = lines
                    .into_iter()
                    .filter(|line| !line.trim().is_empty())
                    .collect();
                crate::store::registry::write_state_file(
                    &target,
                    &format!("{}\n", body.join("\n")),
                )
                .await?;
                Ok(CorrectionWrite {
                    written: false,
                    reason: CorrectionWriteReason::Replay,
                })
            }
        }
    })
    .await
}

/// `writeCorrection`.
pub async fn write_correction(data_dir: &Path, event: &CorrectionEvent) -> CorrectionWrite {
    match try_write_correction(data_dir, event).await {
        Ok(write) => write,
        Err(_) => {
            let _ = record_correction_dropped(data_dir).await;
            CorrectionWrite {
                written: false,
                reason: CorrectionWriteReason::Failed,
            }
        }
    }
}

/// `recordCorrection`.
pub async fn record_correction(data_dir: &Path, event: &CorrectionEvent) -> bool {
    write_correction(data_dir, event).await.written
}

/// `withCorrectionsLock`: read and mutate as one decision.
pub async fn with_corrections_lock<T, F, Fut>(data_dir: &Path, work: F) -> T
where
    F: FnOnce(Vec<CorrectionRecord>) -> Fut + Send,
    Fut: std::future::Future<Output = T> + Send,
    T: Send + LockFailed,
{
    let records = read_corrections(data_dir).await.unwrap_or_default();
    one_per_file(&corrections_path(data_dir), || work(records)).await
}

#[must_use]
pub fn corrections_dropped_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("corrections-dropped.json")
}

/// `readDroppedCorrectionAppends`.
pub async fn read_dropped_correction_appends(data_dir: &Path) -> f64 {
    let Ok(Some(raw)) = read_state(&corrections_dropped_path(data_dir)).await else {
        return 0.0;
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(entries)) => entries
            .get_key_value("dropped")
            .and_then(|(_, value)| value.as_f64())
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

/// One dropped-append increment, best-effort.
pub async fn record_correction_dropped(data_dir: &Path) -> Result<(), StoreError> {
    let target = corrections_dropped_path(data_dir);
    one_per_file(&target, || async {
        let next = read_dropped_correction_appends(data_dir).await + 1.0;
        crate::store::registry::write_state_file(
            &target,
            &format!(
                "{}\n",
                Value::Object(
                    vec![("dropped".to_owned(), num(next))]
                        .into_iter()
                        .collect()
                )
            ),
        )
        .await
    })
    .await
}

const DAY_MS: f64 = 86_400_000.0;

/// The retention policy the sweep reads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CorrectionRetention {
    pub ingest_log_retention_days: f64,
    pub ingest_log_max_age_days: f64,
}

/// The sweep's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CorrectionSweep {
    pub stripped: u64,
    pub removed: u64,
}

impl LockFailed for CorrectionSweep {
    fn lock_failed(err: StoreError) -> Self {
        skipped_round(&err);
        Self::default()
    }
}

/// The hint and the model's proposal are content; everything else is the
/// account.
#[must_use]
pub fn without_text(record: &CorrectionRecord) -> CorrectionRecord {
    CorrectionRecord {
        target_hint: None,
        proposal: None,
        reason: None,
        previous: None,
        target_key: None,
        ..record.clone()
    }
}

/// A line the sweep cannot date is a line it cannot bound, so it goes.
#[must_use]
pub fn sweep_body(raw: &str, text_cutoff_ms: f64, drop_cutoff_ms: f64) -> (String, u64, u64) {
    let mut kept: Vec<String> = Vec::new();
    let mut stripped = 0u64;
    let mut removed = 0u64;
    for line in raw.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(record) = parse_correction_line(trimmed) else {
            removed += 1;
            continue;
        };
        let Some(at) = crate::service::parse_instant(&record.at) else {
            removed += 1;
            continue;
        };
        if at < drop_cutoff_ms {
            removed += 1;
            continue;
        }
        if at < text_cutoff_ms && (record.target_hint.is_some() || record.proposal.is_some()) {
            kept.push(without_text(&record).to_line());
            stripped += 1;
            continue;
        }
        // Verbatim, so a field this module has never heard of still survives.
        kept.push(trimmed.to_owned());
    }
    let body = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    (body, stripped, removed)
}

/// `sweepCorrections`.
pub async fn sweep_corrections(
    data_dir: &Path,
    retention: CorrectionRetention,
    now_ms: f64,
) -> CorrectionSweep {
    let target = corrections_path(data_dir);
    one_per_file(&target, || async {
        let Ok(Some(raw)) = read_state(&target).await else {
            return CorrectionSweep::default();
        };
        let (body, stripped, removed) = sweep_body(
            &raw,
            now_ms - retention.ingest_log_retention_days * DAY_MS,
            now_ms - retention.ingest_log_max_age_days * DAY_MS,
        );
        if stripped == 0 && removed == 0 {
            return CorrectionSweep::default();
        }
        if crate::store::registry::write_state_file(&target, &body)
            .await
            .is_err()
        {
            return CorrectionSweep::default();
        }
        CorrectionSweep { stripped, removed }
    })
    .await
}

/// `eraseCorrectionsFor`: a purged record is gone; matching entries keep their
/// non-sensitive metadata and lose hints, proposals, reasons, keys, and prior
/// snapshots.
pub async fn erase_corrections_for(data_dir: &Path, ids: &[String]) -> u64 {
    erase_corrections(data_dir, ids, &[], &[]).await
}

/// Scrubs corrections ledger records referencing erased node ids, content
/// needles, or erased session keys (including `detected` / `unresolved`
/// events, `reason`, `previous`, and `targetKey`).
pub async fn erase_corrections(
    data_dir: &Path,
    ids: &[String],
    needles: &[String],
    sessions: &[String],
) -> u64 {
    if ids.is_empty() && needles.is_empty() && sessions.is_empty() {
        return 0;
    }
    let target = corrections_path(data_dir);
    let purged: Vec<&str> = ids.iter().map(String::as_str).collect();
    let session_set: std::collections::HashSet<&str> =
        sessions.iter().map(String::as_str).collect();
    one_per_file(&target, || async {
        let Ok(Some(raw)) = read_state(&target).await else {
            return 0;
        };
        let parsed: Vec<(&str, Option<CorrectionRecord>)> = raw
            .split('\n')
            .filter_map(|line| {
                let trimmed = line.trim();
                (!trimmed.is_empty()).then(|| (trimmed, parse_correction_line(trimmed)))
            })
            .collect();

        let matches_direct = |record: &CorrectionRecord| -> bool {
            let named = record
                .superseded_id
                .as_deref()
                .is_some_and(|id| purged.contains(&id))
                || record
                    .successor_id
                    .as_deref()
                    .is_some_and(|id| purged.contains(&id))
                || record
                    .previous
                    .as_ref()
                    .and_then(|p| p.superseded_by.as_deref())
                    .is_some_and(|id| purged.contains(&id));
            if named {
                return true;
            }
            let field_hit = [
                record.target_hint.as_deref(),
                record.proposal.as_deref(),
                record.reason.as_deref(),
                record.target_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|text| crate::service::sanitize::text_matches_erased(text, ids, needles));
            if field_hit {
                return true;
            }
            matches!(record.kind.as_str(), "detected" | "unresolved")
                && record
                    .session_key
                    .as_deref()
                    .is_some_and(|s| session_set.contains(s))
        };

        let mut related_texts: Vec<String> = Vec::new();
        let mut related_sessions: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for (_, rec) in &parsed {
            let Some(record) = rec else {
                continue;
            };
            if matches_direct(record) {
                for opt in [
                    record.target_hint.as_deref(),
                    record.proposal.as_deref(),
                    record.target_key.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    if !opt.is_empty() {
                        related_texts.push(opt.to_owned());
                    }
                }
                if let Some(s) = &record.session_key {
                    related_sessions.insert(s.clone());
                }
            }
        }

        let mut kept: Vec<String> = Vec::with_capacity(parsed.len());
        let mut erased = 0u64;
        for (trimmed, rec) in parsed {
            match rec {
                Some(record)
                    if (matches_direct(&record)
                        || (matches!(record.kind.as_str(), "detected" | "unresolved")
                            && (record
                                .session_key
                                .as_deref()
                                .is_some_and(|s| related_sessions.contains(s))
                                || [
                                    record.target_hint.as_deref(),
                                    record.proposal.as_deref(),
                                    record.target_key.as_deref(),
                                ]
                                .into_iter()
                                .flatten()
                                .any(|t| {
                                    crate::service::sanitize::text_matches_erased(
                                        t,
                                        &[],
                                        &related_texts,
                                    )
                                }))))
                        && (record.target_hint.is_some()
                            || record.proposal.is_some()
                            || record.reason.is_some()
                            || record.previous.is_some()
                            || record.target_key.is_some()) =>
                {
                    kept.push(without_text(&record).to_line());
                    erased += 1;
                }
                _ => kept.push(trimmed.to_owned()),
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
        let _ = crate::store::registry::write_state_file(&target, &body).await;
        erased
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, marker: Option<&str>) -> CorrectionEvent {
        CorrectionEvent {
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            namespace: "main".to_owned(),
            kind: kind.to_owned(),
            trigger: "explicit-correction".to_owned(),
            polarity: Some("update".to_owned()),
            confidence: Some(0.85),
            token_id: None,
            session_key: Some("s1".to_owned()),
            target_hint: marker.map(str::to_owned),
            superseded_id: None,
            successor_id: None,
            target_key: None,
            previous_status: None,
            previous: None,
            occurrences: None,
            proposal: None,
            reason: None,
            candidates: None,
        }
    }

    #[test]
    fn the_id_is_stable_per_target_trigger_and_marker() {
        let first = correction_id(&event("detected", Some("the port")));
        assert!(first.starts_with("cor_"));
        assert_eq!(first.len(), 28);
        assert_eq!(first, correction_id(&event("detected", Some("the port"))));
        assert_ne!(first, correction_id(&event("detected", Some("other"))));
        assert_ne!(first, correction_id(&event("unresolved", Some("the port"))));
    }

    #[test]
    fn a_legacy_line_infers_its_kind_and_id() {
        let line = r#"{"at":"2026-06-15T03:00:00.000Z","namespace":"main","trigger":"no-longer","targetHint":"x","supersededId":"mem-1","successorId":"mem-2"}"#;
        let record = parse_correction_line(line).unwrap_or_else(|| panic!("the line reads"));
        assert_eq!(record.kind, "applied");
        assert!(record.id.starts_with("cor_"));
        // A line with nothing to place is refused.
        assert!(parse_correction_line(r#"{"kind":"detected"}"#).is_none());
        assert!(parse_correction_line("not json").is_none());
    }

    #[test]
    fn the_sweep_strips_text_then_drops_lines() {
        let now = crate::service::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let day = 86_400_000.0;
        let old_text = format!(
            r#"{{"id":"cor_a","at":"{}","namespace":"main","kind":"detected","trigger":"t","targetHint":"hint","proposal":"proposed"}}"#,
            crate::service::iso_instant(now - 40.0 * day).unwrap_or_default()
        );
        let drop_line = format!(
            r#"{{"id":"cor_b","at":"{}","namespace":"main","kind":"detected","trigger":"t"}}"#,
            crate::service::iso_instant(now - 400.0 * day).unwrap_or_default()
        );
        let fresh = format!(
            r#"{{"id":"cor_c","at":"{}","namespace":"main","kind":"detected","trigger":"t","targetHint":"kept"}}"#,
            crate::service::iso_instant(now - day).unwrap_or_default()
        );
        let raw = format!("{old_text}\n{drop_line}\n{fresh}\n");
        let (body, stripped, removed) = sweep_body(&raw, now - 30.0 * day, now - 365.0 * day);
        assert_eq!(stripped, 1);
        assert_eq!(removed, 1);
        assert!(!body.contains("hint"));
        assert!(!body.contains("proposed"));
        assert!(body.contains("kept"));
        assert!(body.contains("cor_c"));
    }
}
