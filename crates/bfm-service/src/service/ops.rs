//! Operator actions: confirm, purge and undo requests, and the single-use feedback windows.

use bfm_core::log;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use bfm_core::access::{Erase, Lifecycle, Permit, Write};
use bfm_core::source_turn::linked_turn_ids;
use bfm_core::temporal::is_administratively_removed;
use bfm_store::port::{MemoryPatch, StorageLike};
use bfm_store::vectors::Owner;
use serde_json::Value;

use super::agent::clamp;
use super::{MemoryService, assert_safe_id, memory_id_shape, require_text};
use crate::audit::{AuditEntry, append_audit_strict};
use crate::correction::apply::{
    CorrectionUndoDeps, CorrectionUndoOutcome, CorrectionUndoRequest, UndoAudit, UndoError,
    undo_correction,
};
use crate::correction::ledger::erase_corrections_for;
use crate::embeddings::vector_store::vector_store_for;
use crate::fault::{Fault, ServiceCode};
use crate::http::TransportFuture;
use crate::purge::{PurgeDeps, PurgeOptions, PurgeReport, run_purge};
use crate::recall::feedback::{
    RECALL_FEEDBACK_MAX_IDS, RECALL_FEEDBACK_VERDICTS, RECALL_FEEDBACK_WINDOW_MS,
    RECALL_FEEDBACK_WRITE_CAP, RecallFeedbackEntry, append_recall_feedback,
    erase_recall_feedback_for, is_recall_feedback_verdict,
};

pub(crate) const MIN_PURGE_WINDOW_DAYS: f64 = 30.0;

#[derive(Clone, Debug)]
pub struct ConfirmRequest {
    pub ids: Value,
}

#[derive(Clone, Debug)]
pub struct PurgeRequest {
    pub window_days: Option<f64>,
    pub apply: bool,
    pub expect: Option<f64>,
}

pub(crate) struct FeedbackWindows {
    inner: Mutex<HashMap<String, Vec<f64>>>,
}

impl FeedbackWindows {
    #[must_use]
    pub(crate) fn new() -> Self {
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

fn json_of<T: serde::Serialize>(val: &T) -> Value {
    serde_json::to_string(val)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn confirm(
        &self,
        p: Permit<'_, Lifecycle>,
        req: &ConfirmRequest,
    ) -> Result<usize, Fault> {
        let namespace = p.graph().as_str().to_owned();
        let raw = req.ids.as_array().map_or(&[][..], Vec::as_slice);
        if raw.is_empty() {
            return Err(Fault::bad_request("ids must be a non-empty array"));
        }
        let ids = raw
            .iter()
            .map(assert_safe_id)
            .collect::<Result<Vec<_>, _>>()?;
        let at = self.now();
        let mut confirmed_ids = Vec::new();
        for id in ids {
            let Some(file) = self.storage.get_memory_by_id(&id, None).await? else {
                continue;
            };
            let fm = &file.frontmatter;
            if fm.get("namespace").and_then(Value::as_str) != Some(namespace.as_str()) {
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
            confirmed_ids.push(id);
        }
        let confirmed = confirmed_ids.len();
        if confirmed > 0 {
            append_audit_strict(
                &self.cfg.data_dir,
                &AuditEntry {
                    at,
                    actor: p.actor().clone(),
                    graph: namespace,
                    key: "memory.confirm".to_owned(),
                    from: serde_json::json!({ "ids": confirmed_ids }),
                    to: serde_json::json!({ "confirmed": confirmed }),
                },
            )
            .await?;
        }
        Ok(confirmed)
    }

    pub async fn purge(
        &self,
        p: Permit<'_, Erase>,
        req: &PurgeRequest,
    ) -> Result<PurgeReport, Fault> {
        let namespace = p.graph().as_str().to_owned();
        let window_days = clamp(req.window_days, MIN_PURGE_WINDOW_DAYS, 36500.0, 365.0);
        let now = || self.now();
        if req.apply {
            let Some(expect) = req.expect else {
                return Err(Fault::bad_request(
                    "apply needs expect: the number of purged memories a dry run with the same windowDays reports",
                ));
            };
            let dry = run_purge(
                &PurgeDeps {
                    storage: &*self.storage,
                    data_dir: &self.data_dir,
                    now: &now,
                    embeddings: None,
                },
                &namespace,
                &PurgeOptions {
                    window_days,
                    apply: false,
                },
            )
            .await?;
            if dry.purged.len() as f64 != expect {
                return Err(Fault::service(
                    ServiceCode::Conflict,
                    "expect does not match what a dry run reports now; nothing was purged. Run the dry run again",
                ));
            }
        }
        let linked: HashMap<String, Vec<String>> = if req.apply {
            self.storage
                .read_all_memories(Some(&namespace))
                .await?
                .iter()
                .filter_map(|f| {
                    Some((
                        f.frontmatter.id()?.to_owned(),
                        linked_turn_ids(&f.frontmatter),
                    ))
                })
                .collect()
        } else {
            HashMap::new()
        };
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
        if req.apply {
            let purged_ids: Vec<&str> = report.purged.iter().map(|c| c.id.as_str()).collect();
            append_audit_strict(
                &self.cfg.data_dir,
                &AuditEntry {
                    at: self.now(),
                    actor: p.actor().clone(),
                    graph: namespace.clone(),
                    key: "memory.purge".to_owned(),
                    from: serde_json::json!({ "windowDays": window_days }),
                    to: serde_json::json!({ "purged": purged_ids.len(), "ids": purged_ids }),
                },
            )
            .await?;
        }
        if req.apply && !report.purged.is_empty() {
            let turns: HashSet<String> = report
                .purged
                .iter()
                .filter_map(|c| linked.get(&c.id))
                .flatten()
                .cloned()
                .collect();
            self.drop_orphan_turns(&namespace, &turns).await;
            self.reindex(&namespace);
        }
        if !report.failed.is_empty() {
            log::warn(
                "service",
                "purge could not remove every candidate",
                &[
                    ("namespace", Value::String(namespace.to_string())),
                    ("failed", Value::String(report.failed.len().to_string())),
                ],
            );
        }
        Ok(report)
    }

    /// Erases every version of node `id`, its vectors in every space, its
    /// derived rows, and its correction/feedback ledger entries, leaving a
    /// content-free tombstone and writing an audit entry.
    pub async fn erase_node(&self, p: Permit<'_, Erase>, id: &str) -> Result<bool, Fault> {
        let namespace = p.graph().as_str().to_owned();
        if id.trim().is_empty() {
            return Err(Fault::bad_request("id must be a non-empty string"));
        }
        let record = self.storage.get_memory_by_id(id, None).await?;
        if let Some(file) = &record
            && file.frontmatter.get("namespace").and_then(Value::as_str)
                != Some(namespace.as_str())
        {
            return Ok(false);
        }
        let turns: HashSet<String> = record
            .as_ref()
            .map(|f| linked_turn_ids(&f.frontmatter).into_iter().collect())
            .unwrap_or_default();
        let erased = self.storage.erase_node(id).await?;
        if !erased {
            return Ok(false);
        }
        if let Some(embeddings) = self.embeddings.as_deref()
            && let Ok(space) = embeddings.space()
        {
            let vectors = vector_store_for(&self.data_dir, Owner::Node, &space);
            vectors.forget(id).await;
        }
        let ids = vec![id.to_owned()];
        erase_corrections_for(&self.data_dir, &ids).await;
        erase_recall_feedback_for(&self.data_dir, &ids).await;
        append_audit_strict(
            &self.cfg.data_dir,
            &AuditEntry {
                at: self.now(),
                actor: p.actor().clone(),
                graph: namespace.clone(),
                key: "node.erase".to_owned(),
                from: serde_json::json!({ "id": id }),
                to: serde_json::json!({ "erased": true }),
            },
        )
        .await?;
        self.drop_orphan_turns(&namespace, &turns).await;
        self.reindex(&namespace);
        Ok(true)
    }

    pub async fn undo_correction(
        &self,
        p: Permit<'_, Lifecycle>,
        id: &Value,
    ) -> Result<CorrectionUndoOutcome, Fault> {
        require_text("id", id)?;
        let id = id.as_str().unwrap_or_default().to_owned();
        let corrections = crate::correction::ledger::read_corrections(&self.data_dir).await?;
        let correction = corrections
            .iter()
            .find(|correction| correction.id == id)
            .ok_or_else(|| Fault::not_found("correction not found"))?;
        if correction.namespace != p.graph().as_str() {
            return Err(Fault::not_found("correction not found"));
        }
        let now = || self.now();
        let actor = p.actor().clone();
        let origin = actor.origin();
        let graph = p.graph().as_str().to_owned();
        let audit = |undo: UndoAudit| -> TransportFuture<'_, Result<(), String>> {
            let actor = actor.clone();
            let graph = graph.clone();
            Box::pin(async move {
                let from = Value::Object(
                    vec![
                        ("correctionId".to_owned(), Value::String(undo.id)),
                        ("supersededId".to_owned(), Value::String(undo.superseded_id)),
                        ("successorId".to_owned(), Value::String(undo.successor_id)),
                    ]
                    .into_iter()
                    .collect(),
                );
                append_audit_strict(
                    &self.cfg.data_dir,
                    &AuditEntry {
                        at: self.now(),
                        actor,
                        graph,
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
                actor: Some(origin.token.clone()),
            },
        )
        .await
        .map_err(undo_fault)?;
        if outcome.undone
            && let Some(namespace) = &outcome.namespace
        {
            self.reindex(namespace);
        }
        Ok(outcome)
    }

    pub async fn recall_feedback(
        &self,
        p: Permit<'_, Write>,
        memory_ids: &Value,
        verdict: &Value,
        session_key: Option<&Value>,
    ) -> Result<Value, Fault> {
        let namespace = p.graph().as_str();
        let origin = p.actor().origin();
        let verdict = match verdict.as_str() {
            Some(v) if is_recall_feedback_verdict(v) => v.to_owned(),
            _ => {
                return Err(Fault::bad_request(format!(
                    "verdict takes one of: {}",
                    RECALL_FEEDBACK_VERDICTS.join(", ")
                )));
            }
        };
        let raw = memory_ids.as_array().map_or(&[][..], Vec::as_slice);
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
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            Some(_) => return Err(Fault::bad_request("sessionKey must be a non-empty string")),
        };
        let mut accepted: Vec<String> = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        for id in ids {
            let record = self.storage.get_memory_by_id(&id, None).await?;
            let readable = record.as_ref().is_some_and(|f| {
                f.frontmatter.get("namespace").and_then(Value::as_str) == Some(namespace)
            });
            if readable {
                accepted.push(id);
            } else {
                dropped.push(id);
            }
        }
        if !accepted.is_empty() {
            self.feedback
                .consume(&origin.token, (self.clock.wall_ms)())?;
            append_recall_feedback(
                &self.data_dir,
                &RecallFeedbackEntry {
                    at: self.now(),
                    token_id: origin.token,
                    namespace: namespace.to_owned(),
                    session_key: session,
                    memory_ids: accepted.clone(),
                    verdict,
                },
            )
            .await;
        }
        let list = |v: Vec<String>| Value::Array(v.into_iter().map(Value::String).collect());
        Ok(Value::Object(
            vec![
                ("accepted".to_owned(), list(accepted)),
                ("dropped".to_owned(), list(dropped)),
            ]
            .into_iter()
            .collect(),
        ))
    }
}
