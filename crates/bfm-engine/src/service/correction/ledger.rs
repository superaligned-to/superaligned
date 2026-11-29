//! The corrections ledger: one file answers what corrections the system
//! applied. The id is a replay guard so retried batch operations do not
//! duplicate a record.

use std::path::{Path, PathBuf};

use crate::store::ledger::one_per_file;
use crate::store::locator::sha256_hex;
use crate::store::port::{LockFailed, StoreError, skipped_round};
use crate::store::registry::{append_state_file, read_state};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// One ledger record.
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
    let marker = event
        .successor_id
        .clone()
        .unwrap_or_else(|| format!("{}:{}", event.kind, event.polarity.as_deref().unwrap_or("")));
    let key = format!(
        "{}\u{0}{target}\u{0}{}\u{0}{marker}",
        event.namespace, event.trigger
    );
    format!("cor_{}", &sha256_hex(&key)[..24])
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
    let polarity = match field("polarity").and_then(Value::as_str) {
        Some("update") => Some("update".to_owned()),
        Some("retract") => Some("retract".to_owned()),
        _ => None,
    };
    let record = CorrectionRecord {
        id: text(field("id")).unwrap_or_default(),
        at,
        namespace,
        kind: "applied".to_owned(),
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

/// Appends a correction event if its derived `correction_id` is not yet
/// present, returning `Ok(true)` if written and `Ok(false)` on replay.
pub async fn try_write_correction(
    data_dir: &Path,
    event: &CorrectionEvent,
) -> Result<bool, StoreError> {
    let record = event.clone().into_record();
    let target = corrections_path(data_dir);
    one_per_file(&target, || async {
        let raw = read_state(&target).await?;
        let already_recorded = raw
            .as_deref()
            .unwrap_or_default()
            .split('\n')
            .filter_map(parse_correction_line)
            .any(|parsed| parsed.id == record.id);
        if already_recorded {
            return Ok(false);
        }
        append_state_file(&target, &format!("{}\n", record.to_line())).await?;
        Ok(true)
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

/// Scrubs corrections ledger records referencing erased node ids or content
/// needles (clearing `target_hint`, `proposal`, `reason`, `previous`, and `target_key`).
pub async fn erase_corrections(
    data_dir: &Path,
    ids: &[String],
    needles: &[String],
    _sessions: &[String],
) -> u64 {
    if ids.is_empty() && needles.is_empty() {
        return 0;
    }
    let target = corrections_path(data_dir);
    let purged: Vec<&str> = ids.iter().map(String::as_str).collect();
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
            [
                record.target_hint.as_deref(),
                record.proposal.as_deref(),
                record.reason.as_deref(),
                record.target_key.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|text| crate::service::sanitize::text_matches_erased(text, ids, needles))
        };

        let mut kept: Vec<String> = Vec::with_capacity(parsed.len());
        let mut erased = 0u64;
        for (trimmed, rec) in parsed {
            match rec {
                Some(record)
                    if matches_direct(&record)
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

    fn event(polarity: &str, marker: Option<&str>) -> CorrectionEvent {
        CorrectionEvent {
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            namespace: "main".to_owned(),
            kind: "applied".to_owned(),
            trigger: "batch".to_owned(),
            polarity: Some(polarity.to_owned()),
            confidence: Some(1.0),
            token_id: None,
            session_key: Some("s1".to_owned()),
            target_hint: marker.map(str::to_owned),
            superseded_id: None,
            successor_id: None,
            target_key: None,
            previous_status: None,
            previous: None,
            proposal: None,
            reason: None,
            candidates: None,
        }
    }

    #[test]
    fn the_id_is_stable_per_target_trigger_and_marker() {
        let first = correction_id(&event("update", Some("the port")));
        assert!(first.starts_with("cor_"));
        assert_eq!(first.len(), 28);
        assert_eq!(first, correction_id(&event("update", Some("the port"))));
        assert_ne!(first, correction_id(&event("update", Some("other"))));
        assert_ne!(first, correction_id(&event("retract", Some("the port"))));
    }

    #[test]
    fn a_legacy_line_infers_its_kind_and_id() {
        let line = r#"{"at":"2026-06-15T03:00:00.000Z","namespace":"main","trigger":"no-longer","targetHint":"x","supersededId":"mem-1","successorId":"mem-2"}"#;
        let record = parse_correction_line(line).unwrap_or_else(|| panic!("the line reads"));
        assert_eq!(record.kind, "applied");
        assert!(record.id.starts_with("cor_"));
        // A line with nothing to place is refused.
        assert!(parse_correction_line(r#"{"kind":"applied"}"#).is_none());
        assert!(parse_correction_line("not json").is_none());
    }

    #[test]
    fn the_sweep_strips_text_then_drops_lines() {
        let now = crate::service::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let day = 86_400_000.0;
        let old_text = format!(
            r#"{{"id":"cor_a","at":"{}","namespace":"main","kind":"applied","trigger":"t","targetHint":"hint","proposal":"proposed"}}"#,
            crate::service::iso_instant(now - 40.0 * day).unwrap_or_default()
        );
        let drop_line = format!(
            r#"{{"id":"cor_b","at":"{}","namespace":"main","kind":"applied","trigger":"t"}}"#,
            crate::service::iso_instant(now - 400.0 * day).unwrap_or_default()
        );
        let fresh = format!(
            r#"{{"id":"cor_c","at":"{}","namespace":"main","kind":"applied","trigger":"t","targetHint":"kept"}}"#,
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
