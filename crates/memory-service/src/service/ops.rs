use std::collections::HashMap;
use std::sync::Mutex;

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::temporal::is_administratively_removed;
use memory_store::port::{MemoryPatch, StorageLike};

use super::agent::clamp;
use super::{MemoryService, assert_safe_id, memory_id_shape, require_text};
use crate::correction_apply::{
    CorrectionUndoDeps, CorrectionUndoOutcome, CorrectionUndoRequest, UndoAudit, UndoError,
    undo_correction,
};
use crate::fault::{Fault, ServiceCode};
use crate::governance::ApplyDeps;
use crate::janitor::admin::{
    ApplyResult, apply_proposal, load_proposal, select_actions, unmark_restored,
};
use crate::janitor::ledger::find_ledger_entry;
use crate::llm::TransportFuture;
use crate::purge::{PurgeDeps, PurgeOptions, PurgeReport, run_purge};
use crate::recall_feedback::{
    RECALL_FEEDBACK_MAX_IDS, RECALL_FEEDBACK_VERDICTS, RECALL_FEEDBACK_WINDOW_MS,
    RECALL_FEEDBACK_WRITE_CAP, RecallFeedbackEntry, append_recall_feedback,
    is_recall_feedback_verdict,
};
use crate::settings::{AuditEntry, append_audit_strict};

pub const MIN_PURGE_WINDOW_DAYS: f64 = 30.0;

#[derive(Clone, Debug)]
pub struct MaintainRequest {
    pub apply: bool,
    pub trigger: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ConfirmRequest {
    pub ids: JsonValue,
}

#[derive(Clone, Debug)]
pub struct PurgeRequest {
    pub window_days: Option<f64>,
    pub apply: bool,
}

pub struct FeedbackWindows {
    inner: Mutex<HashMap<String, Vec<f64>>>,
}

impl FeedbackWindows {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    fn consume(&self, token_id: &str, now_ms: f64) -> Result<(), Fault> {
        let mut windows = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh: Vec<f64> = windows
            .get(token_id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|at| now_ms - at < RECALL_FEEDBACK_WINDOW_MS)
            .collect();
        if RECALL_FEEDBACK_WRITE_CAP as usize <= fresh.len() {
            windows.insert(token_id.to_owned(), fresh);
            return Err(Fault::service(
                ServiceCode::RateLimited,
                format!(
                    "recall feedback is capped at {RECALL_FEEDBACK_WRITE_CAP} writes per {}s",
                    RECALL_FEEDBACK_WINDOW_MS / 1000.0
                ),
            ));
        }
        fresh.push(now_ms);
        windows.insert(token_id.to_owned(), fresh);
        Ok(())
    }
}

impl Default for FeedbackWindows {
    fn default() -> Self {
        Self::new()
    }
}

fn undo_fault(err: UndoError) -> Fault {
    match err {
        UndoError::NotFound(msg) => Fault::not_found(msg),
        UndoError::Conflict(msg) => Fault::service(ServiceCode::Conflict, msg),
        UndoError::Store(err) => Fault::from(err),
        UndoError::Audit(msg) => Fault::internal(msg),
    }
}

fn json_of<T: serde::Serialize>(val: &T) -> JsonValue {
    serde_json::to_string(val)
        .ok()
        .and_then(|text| JsonValue::from_json_str(&text).ok())
        .unwrap_or(JsonValue::Null)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    #[must_use]
    pub fn janitor_busy(&self) -> bool {
        self.lock.busy()
    }

    pub async fn maintain(
        &self,
        access: &AccessContext<'_>,
        req: &MaintainRequest,
    ) -> Result<JsonValue, Fault> {
        if !access.capabilities.maintain {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "maintenance is not authorized",
            ));
        }
        let Some(maintenance) = self.maintenance.as_ref() else {
            return Err(Fault::bad_request("maintenance is not wired"));
        };
        let eff = self.settings.read().await;
        let namespace = access.write_namespace.to_owned();
        let apply = req.apply && eff.str("janitorMode") != Some("propose");
        let trigger = if req.trigger.as_deref() == Some("schedule") {
            "schedule"
        } else {
            "manual"
        };
        let report = self
            .lock
            .run(Some(&self.data_dir), Some(&namespace), || {
                maintenance.run(&namespace, apply, trigger)
            })
            .await??;
        if apply {
            self.reindex(&namespace).await;
        }
        Ok(report)
    }

    pub async fn confirm(
        &self,
        access: &AccessContext<'_>,
        req: &ConfirmRequest,
    ) -> Result<usize, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "confirm is not authorized",
            ));
        }
        let namespace = access.write_namespace.to_owned();
        let raw = req.ids.as_array().unwrap_or(&[]);
        if raw.is_empty() {
            return Err(Fault::bad_request("ids must be a non-empty array"));
        }
        let ids = raw
            .iter()
            .map(assert_safe_id)
            .collect::<Result<Vec<_>, _>>()?;
        let at = self.now();
        let mut confirmed = 0;
        for id in ids {
            let Some(file) = self.storage.get_memory_by_id(&id, None).await? else {
                continue;
            };
            let fm = &file.frontmatter;
            if fm.get("namespace").and_then(JsonValue::as_str) != Some(namespace.as_str()) {
                continue;
            }
            if !is_administratively_removed(fm) {
                continue;
            }
            if fm.get("confirmedAt").is_some() {
                continue;
            }
            let mut patch = MemoryPatch::new();
            patch.set("confirmedAt", at.clone());
            if let Some(updated) = fm.get("updated") {
                patch.set("updated", updated.clone());
            }
            self.storage.update_memory(&id, &patch, &[]).await?;
            confirmed += 1;
        }
        Ok(confirmed)
    }

    pub async fn purge(
        &self,
        access: &AccessContext<'_>,
        req: &PurgeRequest,
    ) -> Result<PurgeReport, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "purge is not authorized",
            ));
        }
        let namespace = access.write_namespace.to_owned();
        let window_days = clamp(req.window_days, MIN_PURGE_WINDOW_DAYS, 36500.0, 365.0);
        let now = || self.now();
        let report = run_purge(
            &PurgeDeps {
                storage: &*self.storage,
                data_dir: &self.data_dir,
                now: &now,
                embeddings: self.embeddings.as_deref(),
            },
            &namespace,
            &PurgeOptions {
                window_days,
                apply: req.apply,
            },
        )
        .await?;
        if req.apply && !report.purged.is_empty() {
            self.reindex(&namespace).await;
        }
        if !report.failed.is_empty() {
            eprintln!(
                "memory: purge could not remove every candidate namespace={namespace} failed={}",
                report.failed.len()
            );
        }
        Ok(report)
    }

    pub async fn undo_correction(
        &self,
        access: &AccessContext<'_>,
        id: &JsonValue,
    ) -> Result<CorrectionUndoOutcome, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "corrections.undo is not authorized",
            ));
        }
        require_text("id", id)?;
        let id = id.as_str().unwrap_or_default().to_owned();
        let corrections = crate::correction_ledger::read_corrections(&self.data_dir).await?;
        let correction = corrections
            .iter()
            .find(|correction| correction.id == id)
            .ok_or_else(|| Fault::not_found("correction not found"))?;
        if !access.can_write(&correction.namespace) {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "correction namespace is not writable",
            ));
        }
        let now = || self.now();
        let audit = |undo: UndoAudit| -> TransportFuture<'_, Result<(), String>> {
            let token_id = access.token_id.to_owned();
            Box::pin(async move {
                let from = JsonValue::Object(vec![
                    ("correctionId".to_owned(), JsonValue::String(undo.id)),
                    (
                        "supersededId".to_owned(),
                        JsonValue::String(undo.superseded_id),
                    ),
                    (
                        "successorId".to_owned(),
                        JsonValue::String(undo.successor_id),
                    ),
                ]);
                append_audit_strict(
                    &self.cfg.data_dir,
                    &AuditEntry {
                        at: self.now(),
                        token_id,
                        key: "correction.undo".to_owned(),
                        from,
                        to: json_of(&undo.restored),
                    },
                )
                .await
                .map_err(|e| e.to_string())
            })
        };
        let outcome = undo_correction(
            &CorrectionUndoDeps {
                data_dir: &self.data_dir,
                storage: &*self.storage,
                now: &now,
                audit: Some(&audit),
            },
            &CorrectionUndoRequest {
                id,
                actor: Some(access.token_id.to_owned()),
            },
        )
        .await
        .map_err(undo_fault)?;
        if outcome.undone
            && let Some(namespace) = &outcome.namespace
        {
            self.reindex(namespace).await;
        }
        Ok(outcome)
    }

    pub async fn restore(
        &self,
        access: &AccessContext<'_>,
        run_id: &str,
    ) -> Result<JsonValue, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "restore is not authorized",
            ));
        }
        let Some(maintenance) = self.maintenance.as_ref() else {
            return Err(Fault::bad_request("maintenance is not wired"));
        };
        let entry = find_ledger_entry(&self.data_dir, run_id).await?;
        let Some(entry) = entry else {
            return Err(Fault::not_found("maintenance run not found"));
        };
        if !access.can_write(&entry.namespace) {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "maintenance namespace is not writable",
            ));
        }
        let namespace = Some(entry.namespace.clone());
        let outcome = self
            .lock
            .run(Some(&self.data_dir), namespace.as_deref(), || {
                maintenance.restore(run_id)
            })
            .await??;
        match outcome.get("namespace").and_then(JsonValue::as_str) {
            Some(ns) => self.reindex(ns).await,
            None => {
                if outcome
                    .get("restored")
                    .and_then(JsonValue::as_f64)
                    .is_some_and(|n| n > 0.0)
                {
                    eprintln!(
                        "memory: restore ran without a namespace in its manifest runId={run_id}"
                    );
                }
            }
        }
        unmark_restored(&self.data_dir, &entry).await?;
        Ok(outcome)
    }

    pub async fn apply_janitor_actions(
        &self,
        access: &AccessContext<'_>,
        run_id: &JsonValue,
        action_ids: &JsonValue,
    ) -> Result<ApplyResult, Fault> {
        if !access.capabilities.admin {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "janitor is not authorized",
            ));
        }
        let proposal = load_proposal(&self.data_dir, run_id).await?;
        let namespace = proposal.namespace.clone();
        if !access.can_write(&namespace) {
            return Err(Fault::service(
                ServiceCode::Forbidden,
                "janitor namespace is not writable",
            ));
        }
        let selected = select_actions(&proposal, action_ids)?;
        let now = || self.now();
        let deps = ApplyDeps {
            storage: &*self.storage,
            data_dir: &self.data_dir,
            now: &now,
        };
        let result = self
            .lock
            .run(Some(&self.data_dir), Some(&namespace), || {
                apply_proposal(&deps, &proposal, &selected)
            })
            .await?
            .map_err(Fault::internal)?;
        if !result.applied.is_empty() {
            self.reindex(&namespace).await;
        }
        Ok(result)
    }

    pub async fn recall_feedback(
        &self,
        access: &AccessContext<'_>,
        memory_ids: &JsonValue,
        verdict: &JsonValue,
        session_key: Option<&JsonValue>,
    ) -> Result<JsonValue, Fault> {
        let namespace = access.write_namespace;
        let verdict = match verdict.as_str() {
            Some(v) if is_recall_feedback_verdict(v) => v.to_owned(),
            _ => {
                return Err(Fault::bad_request(format!(
                    "verdict takes one of: {}",
                    RECALL_FEEDBACK_VERDICTS.join(", ")
                )));
            }
        };
        let raw = memory_ids.as_array().unwrap_or(&[]);
        if raw.is_empty() || raw.len() > RECALL_FEEDBACK_MAX_IDS {
            return Err(Fault::bad_request(format!(
                "memoryIds must hold 1 to {RECALL_FEEDBACK_MAX_IDS} ids"
            )));
        }
        let mut ids: Vec<String> = Vec::new();
        for id in raw {
            match id.as_str() {
                Some(id) if memory_id_shape(id) => {
                    if !ids.iter().any(|held| held == id) {
                        ids.push(id.to_owned());
                    }
                }
                _ => return Err(Fault::bad_request("memoryIds must match mem-<hex>")),
            }
        }
        let session = match session_key {
            None => None,
            Some(JsonValue::String(s)) if !memory_core::js_text::js_trim(s).is_empty() => {
                Some(s.clone())
            }
            Some(_) => return Err(Fault::bad_request("sessionKey must be a non-empty string")),
        };
        let mut accepted: Vec<String> = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        for id in ids {
            let record = self.storage.get_memory_by_id(&id, None).await?;
            let readable = record.as_ref().is_some_and(|f| {
                let ns = f
                    .frontmatter
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                access.can_read(ns)
            });
            if readable {
                accepted.push(id);
            } else {
                dropped.push(id);
            }
        }
        if !accepted.is_empty() {
            self.feedback
                .consume(access.token_id, (self.clock.wall_ms)())?;
            append_recall_feedback(
                &self.data_dir,
                &RecallFeedbackEntry {
                    at: self.now(),
                    token_id: access.token_id.to_owned(),
                    namespace: namespace.to_owned(),
                    session_key: session,
                    memory_ids: accepted.clone(),
                    verdict,
                },
            )
            .await;
        }
        let list =
            |v: Vec<String>| JsonValue::Array(v.into_iter().map(JsonValue::String).collect());
        Ok(JsonValue::Object(vec![
            ("accepted".to_owned(), list(accepted)),
            ("dropped".to_owned(), list(dropped)),
        ]))
    }
}
