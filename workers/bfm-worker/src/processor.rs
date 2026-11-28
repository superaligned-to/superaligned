//! Queue processor that executes ontology-driven ingestion strictly over the
//! public BFM HTTP API using `sdks/rust` (`bfm::Client`) and `BFM-On-Behalf-Of`
//! origin attribution.

use std::collections::BTreeMap;
use std::sync::Arc;

use bfm::graphs::{
    AliasEntryInput, AliasVerdict, BatchAddEdge, BatchAddNode, BatchOp, BatchRetract,
    BatchSetNode, BatchWrite, BatchWriteCondition, MutateBatch, RecordSourceTurn,
    SupersessionCause,
};
use bfm::{Client, ErrorKind};
use serde_json::json;

pub use crate::connectors::{Origin, TurnPayload};
use crate::connectors::fact::DecodedFact;
use crate::connectors::{ConnectorRegistry, ConnectorUnit, FactConnector, SourceConnector};
use crate::llm::{ExtractionInput, Extractor};
use crate::ontology::OntologySpec;
use crate::queue::{BufferedTurn, IngestLogEntry, QueueItem, WorkerStore};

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
    connectors: ConnectorRegistry,
    graph_instructions: BTreeMap<String, String>,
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
            connectors: ConnectorRegistry::with_defaults(),
            graph_instructions: BTreeMap::new(),
            worker_id: format!("bfm-worker-{}", uuid::Uuid::new_v4().simple()),
            batch_size,
            max_attempts,
            lease_ms,
            retry_base_ms,
        }
    }

    /// Replaces the connector registry (for plugging in custom [`crate::connectors::SourceConnector`]s).
    #[must_use]
    pub fn with_connectors(mut self, connectors: ConnectorRegistry) -> Self {
        self.connectors = connectors;
        self
    }

    /// Configures per-graph ingestion instructions (worker config, never engine config).
    #[must_use]
    pub fn with_graph_instructions(mut self, instructions: BTreeMap<String, String>) -> Self {
        self.graph_instructions = instructions;
        self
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
                let mut provenance = BTreeMap::new();
                provenance.insert("source".to_owned(), json!("agent-session"));
                provenance.insert("session_key".to_owned(), json!(row.session_key));
                provenance.insert("observation_id".to_owned(), json!(turn.observation_id));
                let unit = ConnectorUnit {
                    session_key: row.session_key.clone(),
                    observation_id: turn.observation_id.clone(),
                    role: turn.role.clone(),
                    content: turn.content.clone(),
                    at: turn.at.clone(),
                    origin,
                    record_source_turn: true,
                    buffer_only: false,
                    document_ref: None,
                    provenance,
                };
                if self
                    .process_unit(Some(store), &row.graph, "agent-session", &unit, now_ms)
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
        self.process_item_with_store(Some(store), item, now_ms).await
    }

    async fn process_item_with_store(
        &self,
        store: Option<&WorkerStore>,
        item: &QueueItem,
        now_ms: i64,
    ) -> Result<(), ItemError> {
        let connector_name = self
            .connectors
            .resolve(&item.source, &item.kind)
            .map(SourceConnector::name);
        if connector_name == Some("fact") {
            let fact = FactConnector::decode_fact(item).map_err(ItemError::Permanent)?;
            if let Some(store) = store {
                let _ = store
                    .append_log(&IngestLogEntry {
                        at: fact.observed_at.clone(),
                        graph: item.graph.clone(),
                        session_key: fact.session_key.clone(),
                        observation_id: fact.observation_id.clone(),
                        stage: "observed".to_owned(),
                        role: Some("fact".to_owned()),
                        batch_id: None,
                        verdict: Some("queued".to_owned()),
                        reason: None,
                        payload: json!({
                            "queueId": item.id,
                            "source": item.source,
                            "kind": item.kind,
                            "connector": "fact",
                        }),
                        created_ms: now_ms,
                    })
                    .await;
            }
            return self
                .process_direct_fact(store, &item.graph, &fact, now_ms)
                .await;
        }

        let (connector_name, units) = self
            .connectors
            .decode(item)
            .map_err(ItemError::Permanent)?;

        for unit in units {
            if let Some(store) = store {
                let _ = store
                    .append_log(&IngestLogEntry {
                        at: unit.at.clone(),
                        graph: item.graph.clone(),
                        session_key: unit.session_key.clone(),
                        observation_id: unit.observation_id.clone(),
                        stage: "observed".to_owned(),
                        role: Some(unit.role.clone()),
                        batch_id: None,
                        verdict: Some("queued".to_owned()),
                        reason: None,
                        payload: json!({
                            "queueId": item.id,
                            "source": item.source,
                            "kind": item.kind,
                            "connector": connector_name,
                        }),
                        created_ms: now_ms,
                    })
                    .await;
            }

            if unit.buffer_only {
                let Some(store) = store else {
                    return Err(ItemError::Permanent(
                        "signal_buffer requires an attached WorkerStore".to_owned(),
                    ));
                };
                let turn = BufferedTurn {
                    observation_id: unit.observation_id.clone(),
                    role: unit.role.clone(),
                    content: unit.content.clone(),
                    at: unit.at.clone(),
                    origin_token: unit.origin.token.clone(),
                    origin_principal: unit.origin.principal.clone(),
                };
                store
                    .buffer_push(
                        &item.graph,
                        &unit.origin.token,
                        &unit.session_key,
                        &turn,
                        now_ms,
                    )
                    .await
                    .map_err(ItemError::Transient)?;
                continue;
            }

            self.process_unit(store, &item.graph, connector_name, &unit, now_ms)
                .await?;
        }

        Ok(())
    }

    async fn process_direct_fact(
        &self,
        store: Option<&WorkerStore>,
        graph: &str,
        fact: &DecodedFact,
        now_ms: i64,
    ) -> Result<(), ItemError> {
        let client = self
            .delegated_client(&fact.origin)
            .map_err(ItemError::Permanent)?;
        let graphs = client.graphs();

        let mut write = BatchWrite::new(&fact.content, &fact.category)
            .session_key(&fact.session_key)
            .condition(BatchWriteCondition::IfAbsentByHash);
        if let Some(subject) = &fact.subject {
            write = write.subject(subject);
        }
        if let Some(entity_ref) = &fact.entity_ref {
            write = write.entity_ref(entity_ref);
        }
        if !fact.tags.is_empty() {
            write = write.tags(fact.tags.clone());
        }
        if let Some(valid_at) = &fact.valid_at {
            write = write.valid_at(valid_at);
        }
        if !fact.observed_at.is_empty() {
            write = write.observed_at(&fact.observed_at);
        }
        if let Some(confidence) = fact.confidence {
            write = write.confidence(confidence);
        }

        let batch = MutateBatch::new(vec![BatchOp::write(write)])
            .idempotency_key(format!("worker:{}:{}", graph, fact.observation_id))
            .session_key(&fact.session_key);
        graphs
            .mutate(graph, &batch)
            .await
            .map_err(|e| classify_sdk_error("mutate", &e))?;

        if let Some(store) = store {
            let _ = store
                .append_log(&IngestLogEntry {
                    at: fact.observed_at.clone(),
                    graph: graph.to_owned(),
                    session_key: fact.session_key.clone(),
                    observation_id: fact.observation_id.clone(),
                    stage: "persist".to_owned(),
                    role: Some("fact".to_owned()),
                    batch_id: None,
                    verdict: Some("written".to_owned()),
                    reason: None,
                    payload: json!({
                        "mutated_ops": 1,
                        "written": 1,
                        "nodes": 0,
                        "edges": 0,
                        "aliases": 0,
                    }),
                    created_ms: now_ms,
                })
                .await;
        }

        Ok(())
    }

    async fn process_unit(
        &self,
        store: Option<&WorkerStore>,
        graph: &str,
        connector_name: &str,
        unit: &ConnectorUnit,
        now_ms: i64,
    ) -> Result<(), ItemError> {
        let client = self
            .delegated_client(&unit.origin)
            .map_err(ItemError::Permanent)?;
        let graphs = client.graphs();

        // 1. Record the source turn through the public graph API (when applicable).
        if unit.record_source_turn {
            let mut turn_req = RecordSourceTurn::with_observation_id(
                &unit.observation_id,
                &unit.session_key,
                &unit.role,
                &unit.content,
            );
            if !unit.at.is_empty() {
                turn_req = turn_req.at(&unit.at);
            }
            graphs
                .record_source_turn(graph, &turn_req)
                .await
                .map_err(|e| classify_sdk_error("source_turn", &e))?;
        }

        // 2. Read the destination graph's ontology through the public API.
        let ontology_doc = graphs
            .export_ontology(graph, None)
            .await
            .map_err(|e| classify_sdk_error("export_ontology", &e))?;
        let ontology = OntologySpec::from_document(&ontology_doc);

        // 3. Read extraction snapshot through the public graph API.
        let snapshot = graphs
            .extraction_snapshot(graph, Some(false))
            .await
            .map_err(|e| classify_sdk_error("extraction_snapshot", &e))?;

        // 4. Run ontology-driven extraction.
        let input = ExtractionInput {
            graph: graph.to_owned(),
            source: connector_name.to_owned(),
            session_key: unit.session_key.clone(),
            role: unit.role.clone(),
            content: unit.content.clone(),
            at: unit.at.clone(),
            document_ref: unit.document_ref.clone(),
            ontology,
            instructions: self.graph_instructions.get(graph).cloned(),
            snapshot,
        };
        let plan = self
            .extractor
            .extract(&input)
            .await
            .map_err(ItemError::Transient)?;

        if let Some(store) = store {
            let _ = store
                .append_log(&IngestLogEntry {
                    at: unit.at.clone(),
                    graph: graph.to_owned(),
                    session_key: unit.session_key.clone(),
                    observation_id: unit.observation_id.clone(),
                    stage: "extraction".to_owned(),
                    role: Some(unit.role.clone()),
                    batch_id: None,
                    verdict: Some(if plan.is_empty() {
                        "empty".to_owned()
                    } else {
                        "extracted".to_owned()
                    }),
                    reason: None,
                    payload: json!({
                        "nodes": plan.nodes.len(),
                        "edges": plan.edges.len(),
                        "updates": plan.updates.len(),
                        "close_nodes": plan.close_nodes.len(),
                        "close_edges": plan.close_edges.len(),
                        "memories": plan.memories.len(),
                        "retractions": plan.retractions.len(),
                        "recurrences": plan.recurrences.len(),
                        "aliases": plan.aliases.len(),
                    }),
                    created_ms: now_ms,
                })
                .await;
        }

        // 5. Commit all graph mutations (nodes, updates, closures, edges, memories, retractions)
        //    in a single atomic `POST /v1/graphs/{graph}/mutate` batch.
        let mut ops: Vec<BatchOp> = Vec::with_capacity(plan.mutation_count());

        for node in &plan.nodes {
            let mut op = BatchAddNode::new(&node.node_type).properties(node.properties.clone());
            if let Some(ref_id) = &node.ref_id {
                op = op.ref_id(ref_id);
            }
            if let Some(valid_at) = &node.valid_at {
                op = op.valid_at(valid_at);
            } else if !unit.at.is_empty() {
                op = op.valid_at(&unit.at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::add_node(op));
        }

        for upd in &plan.updates {
            let mut op =
                BatchSetNode::new(&upd.id, &upd.node_type).properties(upd.properties.clone());
            if let Some(valid_at) = &upd.valid_at {
                op = op.valid_at(valid_at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::set_node(op));
        }

        for id in &plan.close_nodes {
            ops.push(BatchOp::close_node(id));
        }

        for edge in &plan.edges {
            let mut op = BatchAddEdge::new(&edge.edge_type, &edge.from, &edge.to)
                .properties(edge.properties.clone());
            if let Some(valid_at) = &edge.valid_at {
                op = op.valid_at(valid_at);
            } else if !unit.at.is_empty() {
                op = op.valid_at(&unit.at);
            }
            if !unit.provenance.is_empty() {
                op = op.provenance(unit.provenance.clone());
            }
            ops.push(BatchOp::add_edge(op));
        }

        for id in &plan.close_edges {
            ops.push(BatchOp::close_edge(id));
        }

        for mem in &plan.memories {
            let mut w = BatchWrite::new(&mem.content, &mem.category)
                .session_key(&unit.session_key)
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
            if !unit.at.is_empty() {
                w = w.observed_at(&unit.at);
            }
            if let Some(doc_ref) = &unit.document_ref {
                w = w.document_ref(doc_ref);
            }
            ops.push(BatchOp::write(w));
        }

        for ret in &plan.retractions {
            let mut r = BatchRetract::new(&ret.target_id)
                .cause(SupersessionCause::Correction)
                .session_key(&unit.session_key);
            if let Some(reason) = &ret.reason {
                r = r.reason(reason);
            }
            ops.push(BatchOp::retract(r));
        }

        let mutated_ops = ops.len();
        if !ops.is_empty() {
            let batch = MutateBatch::new(ops)
                .idempotency_key(format!("worker:{}:{}", graph, unit.observation_id))
                .session_key(&unit.session_key);
            graphs
                .mutate(graph, &batch)
                .await
                .map_err(|e| classify_sdk_error("mutate", &e))?;
        }

        // 6. Bump recurrence for any re-observed nodes.
        for node_id in &plan.recurrences {
            let at = (!unit.at.is_empty()).then_some(unit.at.as_str());
            graphs
                .bump_recurrence(graph, node_id, at)
                .await
                .map_err(|e| classify_sdk_error("recurrence", &e))?;
        }

        // 7. Commit entity resolution / alias decisions via public worker route.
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
                    if !unit.at.is_empty() {
                        entry = entry.at(&unit.at);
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
                .map_err(|e| classify_sdk_error("aliases", &e))?;
        }

        if let Some(store) = store {
            let _ = store
                .append_log(&IngestLogEntry {
                    at: unit.at.clone(),
                    graph: graph.to_owned(),
                    session_key: unit.session_key.clone(),
                    observation_id: unit.observation_id.clone(),
                    stage: "persist".to_owned(),
                    role: Some(unit.role.clone()),
                    batch_id: None,
                    verdict: Some("written".to_owned()),
                    reason: None,
                    payload: json!({
                        "mutated_ops": mutated_ops,
                        "written": plan.memories.len(),
                        "nodes": plan.nodes.len(),
                        "edges": plan.edges.len(),
                        "aliases": plan.aliases.len(),
                    }),
                    created_ms: now_ms,
                })
                .await;
        }

        Ok(())
    }
}

#[derive(Debug)]
enum ItemError {
    Permanent(String),
    Transient(String),
}

fn classify_sdk_error(step: &str, err: &bfm::Error) -> ItemError {
    let msg = format!("{step}: {err}");
    match err.kind() {
        ErrorKind::Forbidden
        | ErrorKind::Unauthenticated
        | ErrorKind::InvalidRequest
        | ErrorKind::NotFound => ItemError::Permanent(msg),
        _ => ItemError::Transient(msg),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::Value;
    use tokio::net::TcpListener;

    use super::*;
    use crate::llm::ExtractFuture;
    use crate::queue::Status;

    struct CountingPanicExtractor {
        calls: Arc<AtomicUsize>,
    }

    impl Extractor for CountingPanicExtractor {
        fn extract<'a>(&'a self, _input: &'a ExtractionInput) -> ExtractFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err("LLM extractor must not be called for fact items".to_owned()) })
        }
    }

    #[derive(Clone, Debug)]
    struct RecordedMutateCall {
        path: String,
        on_behalf_of: Option<String>,
        body: Value,
    }

    #[derive(Clone, Default)]
    struct MockMutateState {
        calls: Arc<Mutex<Vec<RecordedMutateCall>>>,
    }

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

    #[tokio::test]
    async fn fact_item_commits_batch_write_without_invoking_llm() {
        let state = MockMutateState::default();
        let router = Router::new()
            .route(
                "/v1/graphs/{graph}/mutate",
                post(
                    |State(st): State<MockMutateState>,
                     Path(graph): Path<String>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let obo = headers
                            .get("bfm-on-behalf-of")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        if let Ok(mut guard) = st.calls.lock() {
                            guard.push(RecordedMutateCall {
                                path: format!("/v1/graphs/{graph}/mutate"),
                                on_behalf_of: obo,
                                body,
                            });
                        }
                        (
                            StatusCode::OK,
                            Json(json!({
                                "revision": 1,
                                "idempotent_replay": false,
                                "results": [{
                                    "kind": "written",
                                    "id": "mem-fact-1",
                                    "superseded_ids": []
                                }]
                            })),
                        )
                    },
                ),
            )
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind mock: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("local_addr: {e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let llm_calls = Arc::new(AtomicUsize::new(0));
        let client = Client::builder(format!("http://{addr}"))
            .bearer("worker-tok")
            .build()
            .unwrap_or_else(|e| panic!("build client: {e}"));
        let processor = Processor::new(
            client,
            Arc::new(CountingPanicExtractor {
                calls: Arc::clone(&llm_calls),
            }),
            8,
            3,
            60_000,
            1_000,
        );

        let item = QueueItem {
            id: 55,
            graph: "ops".to_owned(),
            source: "ci".to_owned(),
            kind: "fact".to_owned(),
            external_id: Some("fact-55".to_owned()),
            at: "2026-11-28T11:00:00Z".to_owned(),
            session: Some("sess-fact".to_owned()),
            actor: None,
            payload: json!({
                "origin": { "principal": "ada", "token": "tok-ada" },
                "body": {
                    "content": "Primary database runs on PostgreSQL 17",
                    "category": "fact",
                    "entityRef": "service:postgres",
                    "tags": ["infra"],
                    "validAt": "2026-11-20T00:00:00Z"
                }
            })
            .to_string(),
            status: Status::Claimed,
            attempts: 0,
            claimed_by: None,
            lease_until_ms: None,
            not_before_ms: 0,
            last_error: None,
            created_ms: 0,
            updated_ms: 0,
        };

        processor
            .process_item_with_store(None, &item, 10_000)
            .await
            .unwrap_or_else(|e| panic!("process fact failed: {e:?}"));

        assert_eq!(llm_calls.load(Ordering::SeqCst), 0);

        let recorded = state
            .calls
            .lock()
            .unwrap_or_else(|e| panic!("lock calls: {e}"))
            .clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].path, "/v1/graphs/ops/mutate");
        assert_eq!(recorded[0].on_behalf_of.as_deref(), Some("tok-ada"));
        assert_eq!(recorded[0].body["operations"][0]["op"], "write");
        assert_eq!(
            recorded[0].body["operations"][0]["content"],
            "Primary database runs on PostgreSQL 17"
        );
        assert_eq!(recorded[0].body["operations"][0]["category"], "fact");
        assert_eq!(
            recorded[0].body["operations"][0]["entity_ref"],
            "service:postgres"
        );
        assert_eq!(recorded[0].body["operations"][0]["tags"], json!(["infra"]));
        assert_eq!(
            recorded[0].body["operations"][0]["session_key"],
            "sess-fact"
        );
        assert_eq!(
            recorded[0].body["operations"][0]["valid_at"],
            "2026-11-20T00:00:00Z"
        );
    }
}
