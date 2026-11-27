//! Queue processor that executes ingestion strictly over the public BFM HTTP API
//! using `sdks/rust` (`bfm::Client`) and `BFM-On-Behalf-Of` origin attribution.

use std::sync::Arc;

use bfm::graphs::{
    AliasEntryInput, AliasVerdict, BatchOp, BatchWrite, BatchWriteCondition, MutateBatch,
    RecordSourceTurn,
};
use bfm::{Client, ErrorKind};
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::llm::{ExtractionInput, Extractor};
use crate::queue::{BufferedTurn, IngestLogEntry, QueueItem, WorkerStore};

/// Origin identity carried by a queued payload.
///
/// Only `principal` and `token` (or legacy `access.tokenId`) are read.
/// Stored grants are NEVER read or replayed; the engine evaluates the live
/// intersection of the worker's delegating token and the origin token on every request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    pub principal: String,
    pub token: String,
}

fn deserialize_origin<'de, D: Deserializer<'de>>(de: D) -> Result<Origin, D::Error> {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default)]
        principal: String,
        #[serde(default, alias = "tokenId")]
        token: String,
    }
    let stored = Stored::deserialize(de)?;
    Ok(Origin {
        principal: stored.principal,
        token: stored.token,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnPayload {
    #[serde(default)]
    pub session_key: String,
    #[serde(default)]
    pub observation_id: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    pub origin: Origin,
}

fn default_role() -> String {
    "user".to_owned()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainSummary {
    pub claimed: usize,
    pub completed: usize,
    pub retried: usize,
    pub failed: usize,
}

pub struct Processor {
    client: Client,
    extractor: Arc<dyn Extractor>,
    worker_id: String,
    batch_size: usize,
    max_attempts: u32,
    lease_ms: i64,
    retry_base_ms: i64,
}

impl Processor {
    #[must_use]
    pub fn new(
        client: Client,
        extractor: Arc<dyn Extractor>,
        batch_size: usize,
        max_attempts: u32,
        lease_ms: i64,
        retry_base_ms: i64,
    ) -> Self {
        Self {
            client,
            extractor,
            worker_id: format!("bfm-worker-{}", uuid::Uuid::new_v4().simple()),
            batch_size,
            max_attempts,
            lease_ms,
            retry_base_ms,
        }
    }

    /// Builds the SDK client for a queued item's origin.
    ///
    /// When `origin.token` is non-empty and not `"local"`, sends
    /// `BFM-On-Behalf-Of: <origin.token>` so the engine attributes writes to
    /// the origin and enforces the live intersection of grants.
    pub fn delegated_client(&self, origin: &Origin) -> Result<Client, String> {
        let tok = origin.token.trim();
        if tok.is_empty() || tok == "local" {
            Ok(self.client.clone())
        } else {
            self.client
                .with_on_behalf_of(tok)
                .map_err(|e| format!("invalid origin token {tok:?}: {e}"))
        }
    }

    /// Claims up to `batch_size` ready items from `store` and processes each
    /// through the public BFM HTTP API.
    pub async fn drain_once(
        &self,
        store: &WorkerStore,
        now_ms: i64,
    ) -> Result<DrainSummary, String> {
        let _ = store.release_expired(now_ms, self.max_attempts).await?;
        let items = store
            .claim(self.batch_size, &self.worker_id, self.lease_ms, now_ms)
            .await?;
        let mut summary = DrainSummary {
            claimed: items.len(),
            ..DrainSummary::default()
        };

        for item in items {
            match self.process_item(store, &item, now_ms).await {
                Ok(()) => {
                    store.complete(&[item.id], now_ms).await?;
                    summary.completed += 1;
                }
                Err(ItemError::Permanent(msg)) => {
                    store.fail_permanent(&[item.id], &msg, now_ms).await?;
                    summary.failed += 1;
                }
                Err(ItemError::Transient(msg)) => {
                    let (retried, failed) = store
                        .fail(
                            &[item.id],
                            &msg,
                            now_ms,
                            self.max_attempts,
                            self.retry_base_ms,
                        )
                        .await?;
                    summary.retried += usize::try_from(retried).unwrap_or(0);
                    summary.failed += usize::try_from(failed).unwrap_or(0);
                }
            }
        }
        Ok(summary)
    }

    /// Flushes idle or ready sessions from `bfm_worker.signal_buffer`.
    pub async fn flush_signal_buffer(
        &self,
        store: &WorkerStore,
        idle_before_ms: i64,
        min_turns: usize,
        now_ms: i64,
    ) -> Result<usize, String> {
        let ready = store.buffer_take_ready(idle_before_ms, min_turns).await?;
        let mut flushed = 0usize;
        for row in ready {
            for turn in row.turns {
                let origin = Origin {
                    principal: turn.origin_principal.clone(),
                    token: if turn.origin_token.is_empty() {
                        row.origin_token.clone()
                    } else {
                        turn.origin_token.clone()
                    },
                };
                let payload = TurnPayload {
                    session_key: row.session_key.clone(),
                    observation_id: turn.observation_id.clone(),
                    role: turn.role.clone(),
                    content: turn.content.clone(),
                    at: turn.at.clone(),
                    origin,
                };
                if self
                    .process_turn(store, &row.graph, &payload, now_ms)
                    .await
                    .is_ok()
                {
                    flushed += 1;
                }
            }
        }
        Ok(flushed)
    }

    async fn process_item(
        &self,
        store: &WorkerStore,
        item: &QueueItem,
        now_ms: i64,
    ) -> Result<(), ItemError> {
        let mut payload: TurnPayload = serde_json::from_str(&item.payload)
            .map_err(|e| ItemError::Permanent(format!("invalid queue payload JSON: {e}")))?;
        if payload.session_key.is_empty()
            && let Some(session) = &item.session
        {
            payload.session_key = session.clone();
        }
        if payload.at.is_empty() {
            payload.at = item.at.clone();
        }
        if payload.observation_id.is_empty() {
            payload.observation_id = item
                .external_id
                .clone()
                .unwrap_or_else(|| format!("q-{}", item.id));
        }
        if payload.origin.token.is_empty()
            && let Some(actor) = &item.actor
        {
            payload.origin.token = actor.clone();
        }
        if payload.session_key.is_empty() {
            payload.session_key = "default".to_owned();
        }

        // Record observed stage in bfm_worker.ingest_log.
        let _ = store
            .append_log(&IngestLogEntry {
                at: payload.at.clone(),
                graph: item.graph.clone(),
                session_key: payload.session_key.clone(),
                observation_id: payload.observation_id.clone(),
                stage: "observed".to_owned(),
                role: Some(payload.role.clone()),
                batch_id: None,
                verdict: Some("queued".to_owned()),
                reason: None,
                payload: json!({ "queueId": item.id, "source": item.source, "kind": item.kind }),
                created_ms: now_ms,
            })
            .await;

        if item.kind == "buffer" {
            let turn = BufferedTurn {
                observation_id: payload.observation_id.clone(),
                role: payload.role.clone(),
                content: payload.content.clone(),
                at: payload.at.clone(),
                origin_token: payload.origin.token.clone(),
                origin_principal: payload.origin.principal.clone(),
            };
            store
                .buffer_push(
                    &item.graph,
                    &payload.origin.token,
                    &payload.session_key,
                    &turn,
                    now_ms,
                )
                .await
                .map_err(ItemError::Transient)?;
            return Ok(());
        }

        self.process_turn(store, &item.graph, &payload, now_ms).await
    }

    async fn process_turn(
        &self,
        store: &WorkerStore,
        graph: &str,
        payload: &TurnPayload,
        now_ms: i64,
    ) -> Result<(), ItemError> {
        let client = self
            .delegated_client(&payload.origin)
            .map_err(ItemError::Permanent)?;
        let graphs = client.graphs();

        // 1. Record the source turn through the public graph API.
        let mut turn_req = RecordSourceTurn::with_observation_id(
            &payload.observation_id,
            &payload.session_key,
            &payload.role,
            &payload.content,
        );
        if !payload.at.is_empty() {
            turn_req = turn_req.at(&payload.at);
        }
        graphs
            .record_source_turn(graph, &turn_req)
            .await
            .map_err(|e| classify_sdk_error(store, graph, payload, now_ms, "source_turn", &e))?;

        // 2. Read extraction snapshot through the public graph API.
        let snapshot = graphs
            .extraction_snapshot(graph, Some(false))
            .await
            .map_err(|e| {
                classify_sdk_error(store, graph, payload, now_ms, "extraction_snapshot", &e)
            })?;

        // 3. Run extraction.
        let input = ExtractionInput {
            graph: graph.to_owned(),
            session_key: payload.session_key.clone(),
            role: payload.role.clone(),
            content: payload.content.clone(),
            at: payload.at.clone(),
            snapshot,
        };
        let plan = self
            .extractor
            .extract(&input)
            .await
            .map_err(ItemError::Transient)?;

        let _ = store
            .append_log(&IngestLogEntry {
                at: payload.at.clone(),
                graph: graph.to_owned(),
                session_key: payload.session_key.clone(),
                observation_id: payload.observation_id.clone(),
                stage: "extraction".to_owned(),
                role: Some(payload.role.clone()),
                batch_id: None,
                verdict: Some(if plan.memories.is_empty() {
                    "empty".to_owned()
                } else {
                    "extracted".to_owned()
                }),
                reason: None,
                payload: json!({
                    "memories": plan.memories.len(),
                    "recurrences": plan.recurrences.len(),
                    "aliases": plan.aliases.len(),
                }),
                created_ms: now_ms,
            })
            .await;

        // 4. Write extracted memories via atomic graph batch mutation.
        if !plan.memories.is_empty() {
            let mut ops = Vec::with_capacity(plan.memories.len());
            for mem in &plan.memories {
                let mut w = BatchWrite::new(&mem.content, &mem.category)
                    .session_key(&payload.session_key)
                    .condition(BatchWriteCondition::IfAbsentByHash);
                if let Some(entity_ref) = &mem.entity_ref {
                    w = w.entity_ref(entity_ref);
                }
                if !mem.tags.is_empty() {
                    w = w.tags(mem.tags.clone());
                }
                if let Some(valid_at) = &mem.valid_at {
                    w = w.valid_at(valid_at);
                }
                if !payload.at.is_empty() {
                    w = w.observed_at(&payload.at);
                }
                ops.push(BatchOp::write(w));
            }
            let batch = MutateBatch::new(ops)
                .idempotency_key(format!("worker:{}:{}", graph, payload.observation_id))
                .session_key(&payload.session_key);
            graphs
                .mutate(graph, &batch)
                .await
                .map_err(|e| classify_sdk_error(store, graph, payload, now_ms, "mutate", &e))?;
        }

        // 5. Bump recurrence for any re-observed nodes.
        for node_id in &plan.recurrences {
            let at = (!payload.at.is_empty()).then_some(payload.at.as_str());
            graphs
                .bump_recurrence(graph, node_id, at)
                .await
                .map_err(|e| classify_sdk_error(store, graph, payload, now_ms, "recurrence", &e))?;
        }

        // 6. Commit any alias decisions.
        if !plan.aliases.is_empty() {
            let entries: Vec<AliasEntryInput> = plan
                .aliases
                .iter()
                .map(|a| {
                    let verdict = if a.same {
                        AliasVerdict::Same
                    } else {
                        AliasVerdict::Distinct
                    };
                    let mut entry = AliasEntryInput::new(&a.from, &a.to, verdict);
                    if !payload.at.is_empty() {
                        entry = entry.at(&payload.at);
                    }
                    if let Some(reason) = &a.reason {
                        entry = entry.reason(reason);
                    }
                    entry
                })
                .collect();
            graphs
                .commit_aliases(graph, &entries)
                .await
                .map_err(|e| classify_sdk_error(store, graph, payload, now_ms, "aliases", &e))?;
        }

        let _ = store
            .append_log(&IngestLogEntry {
                at: payload.at.clone(),
                graph: graph.to_owned(),
                session_key: payload.session_key.clone(),
                observation_id: payload.observation_id.clone(),
                stage: "persist".to_owned(),
                role: Some(payload.role.clone()),
                batch_id: None,
                verdict: Some("written".to_owned()),
                reason: None,
                payload: json!({ "written": plan.memories.len() }),
                created_ms: now_ms,
            })
            .await;

        Ok(())
    }
}

enum ItemError {
    Permanent(String),
    Transient(String),
}

fn classify_sdk_error(
    store: &WorkerStore,
    graph: &str,
    payload: &TurnPayload,
    now_ms: i64,
    step: &str,
    err: &bfm::Error,
) -> ItemError {
    let msg = format!("{step}: {err}");
    match err.kind() {
        ErrorKind::Forbidden
        | ErrorKind::Unauthenticated
        | ErrorKind::InvalidRequest
        | ErrorKind::NotFound => {
            let _ = (store, graph, payload, now_ms);
            ItemError::Permanent(msg)
        }
        _ => ItemError::Transient(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_access_payload_reads_only_token_and_never_replays_grants() {
        let raw = json!({
            "sessionKey": "s1",
            "observationId": "obs-1",
            "role": "user",
            "content": "deploy window is Friday",
            "at": "2026-11-27T00:00:00Z",
            "access": {
                "tokenId": "tok-origin-42",
                "principal": "ada",
                "grants": { "all": 31 },
                "catalog": ["admin"]
            }
        });
        let parsed: TurnPayload =
            serde_json::from_value(raw).unwrap_or_else(|e| panic!("parse payload: {e}"));
        assert_eq!(parsed.origin.token, "tok-origin-42");
        assert_eq!(parsed.origin.principal, "ada");
    }
}
