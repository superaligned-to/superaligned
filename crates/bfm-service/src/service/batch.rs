//! Atomic conditional mutation batch with validation, never-store screening,
//! idempotency, deterministic dedup/supersession, retraction, and correction
//! ledger guards.

use std::collections::BTreeMap;
use std::sync::Mutex;

use bfm_core::access::{Actor, Lifecycle, Permit, Write};
use bfm_core::content_hash::compute_hash;
use bfm_core::graph::types::{Edge, Node};
use bfm_core::importance::score_importance_in;
use bfm_core::ontology::{GraphOntology, METAMODEL_GRAPH, OntologySchema, compile_ontology};
use bfm_core::supersession::{
    plan_contradictions, plan_supersession, retraction_patch, supersession_key, supersession_patch,
};
use bfm_core::temporal::{is_current, is_indexable, parse_instant};
use bfm_core::types::{MemoryFile, MemoryLink, SupersessionCause};
use bfm_core::vocab::EdgeRole;
use bfm_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    sealed_to_memory_write,
};
use bfm_store::idempotency::{
    read_fingerprint_payload, record_fingerprint_payload, write_lock_path,
};
use bfm_store::port::{MemoryPatch, StorageLike, StoreError};
use bfm_store::registry::with_state_lock_result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::agent_identity::AgentIdentity;
use crate::audit::{AuditEntry, append_audit_strict};
use crate::correction::correction_snapshot;
use crate::correction::apply::{CORRECTION_BURST_LIMIT, count_applied_in};
use crate::correction::ledger::{
    CorrectionEvent, CorrectionRecord, correction_id, read_corrections, try_write_correction,
};
use crate::fault::{Fault, ServiceCode};
use crate::provenance::{parse_attribute_patch, parse_links, parse_sources};
use crate::sanitize::{NeverStoreRule, ScrubVerdict, screen_content, screen_value};

use super::ids::memory_id_shape;
use super::write::tag_of;
use super::{IngestPolicy, MemoryService};

/// Precondition controlling how a write operation behaves inside a batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WriteCondition {
    /// Always attempt to write (still subject to deterministic dedup & supersession).
    #[default]
    Always,
    /// Write only if no current memory in the namespace has the same content hash.
    IfAbsentByHash,
    /// Supersede current memories matching the candidate's supersession key.
    SupersedeByKey { cause: Option<SupersessionCause> },
}

/// A single memory write inside a [`MutationBatchRequest`].
#[derive(Clone, Debug)]
pub struct BatchWriteOp {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub session_key: Option<String>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub tags: Option<Vec<String>>,
    pub valid_at: Option<String>,
    pub observed_at: Option<String>,
    pub confidence: Option<f64>,
    pub workspace: Option<String>,
    pub document_ref: Option<String>,
    pub chunk_hash: Option<String>,
    pub sources: Option<Value>,
    pub links: Option<Value>,
    pub relations: Vec<(String, String)>,
    pub agent: Option<AgentIdentity>,
    pub condition: WriteCondition,
}

impl BatchWriteOp {
    #[must_use]
    pub fn new(content: &str, category: &str) -> Self {
        Self {
            content: content.to_owned(),
            category: category.to_owned(),
            subject: None,
            session_key: None,
            entity_ref: None,
            structured_attributes: None,
            tags: None,
            valid_at: None,
            observed_at: None,
            confidence: None,
            workspace: None,
            document_ref: None,
            chunk_hash: None,
            sources: None,
            links: None,
            relations: Vec::new(),
            agent: None,
            condition: WriteCondition::Always,
        }
    }
}

/// First-class retraction operation: closes a current memory without a successor.
#[derive(Clone, Debug)]
pub struct BatchRetractOp {
    pub target_id: String,
    pub cause: SupersessionCause,
    pub reason: Option<String>,
    pub session_key: Option<String>,
    pub trigger: Option<String>,
}

impl BatchRetractOp {
    #[must_use]
    pub fn new(target_id: impl Into<String>, cause: SupersessionCause) -> Self {
        Self {
            target_id: target_id.into(),
            cause,
            reason: None,
            session_key: None,
            trigger: None,
        }
    }
}

/// Appends links to an existing memory inside a batch.
#[derive(Clone, Debug)]
pub struct BatchAddLinksOp {
    pub target_id: String,
    pub links: Value,
}

/// Patches structured attributes on an existing memory inside a batch.
#[derive(Clone, Debug)]
pub struct BatchUpdateAttributesOp {
    pub target_id: String,
    pub patch: Value,
    pub agent: Option<AgentIdentity>,
}

/// Adds a graph node inside a batch. If `ref_id` is provided, later edge
/// operations in the same batch may reference it as `from` or `to`.
#[derive(Clone, Debug, Default)]
pub struct BatchAddNodeOp {
    pub ref_id: Option<String>,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

/// Replaces an open graph node inside a batch, keeping the prior version as history.
#[derive(Clone, Debug, Default)]
pub struct BatchSetNodeOp {
    pub id: String,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

/// Closes an open graph node (and its incident edges) inside a batch.
#[derive(Clone, Debug)]
pub struct BatchCloseNodeOp {
    pub id: String,
}

/// Adds a graph edge between two open nodes (or `ref_id` aliases from earlier in the batch).
#[derive(Clone, Debug, Default)]
pub struct BatchAddEdgeOp {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

/// Replaces an open graph edge inside a batch, keeping the prior version as history.
#[derive(Clone, Debug, Default)]
pub struct BatchSetEdgeOp {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

/// Closes an open graph edge inside a batch.
#[derive(Clone, Debug)]
pub struct BatchCloseEdgeOp {
    pub id: String,
}

/// One mutation inside a [`MutationBatchRequest`].
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum BatchMutation {
    Write(BatchWriteOp),
    Retract(BatchRetractOp),
    AddLinks(BatchAddLinksOp),
    UpdateAttributes(BatchUpdateAttributesOp),
    AddNode(BatchAddNodeOp),
    SetNode(BatchSetNodeOp),
    CloseNode(BatchCloseNodeOp),
    AddEdge(BatchAddEdgeOp),
    SetEdge(BatchSetEdgeOp),
    CloseEdge(BatchCloseEdgeOp),
}

/// An atomic batch of conditional mutations against one graph/namespace.
#[derive(Clone, Debug, Default)]
pub struct MutationBatchRequest {
    pub idempotency_key: Option<String>,
    pub session_key: Option<String>,
    pub operations: Vec<BatchMutation>,
}

/// Per-operation outcome inside [`MutationBatchOutcome`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BatchOpResult {
    Written {
        id: String,
        superseded_ids: Vec<String>,
    },
    Deduplicated {
        kept_id: String,
    },
    Retracted {
        id: String,
        replay: bool,
    },
    LinksAdded {
        id: String,
        changed: bool,
    },
    AttributesUpdated {
        id: String,
        changed: bool,
    },
    NodeAdded {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
    },
    NodeUpdated {
        id: String,
        changed: bool,
    },
    NodeClosed {
        id: String,
        closed: bool,
    },
    EdgeAdded {
        id: String,
    },
    EdgeUpdated {
        id: String,
        changed: bool,
    },
    EdgeClosed {
        id: String,
        closed: bool,
    },
}

/// Result of executing a [`MutationBatchRequest`] atomically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationBatchOutcome {
    pub revision: Option<String>,
    pub idempotent_replay: bool,
    pub results: Vec<BatchOpResult>,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Executes an atomic conditional mutation batch in a single transaction
    /// under the namespace advisory lock, returning the new store revision.
    pub async fn mutate_batch(
        &self,
        write: Option<Permit<'_, Write>>,
        lifecycle: Option<Permit<'_, Lifecycle>>,
        req: &MutationBatchRequest,
    ) -> Result<MutationBatchOutcome, Fault> {
        let (namespace, actor) = resolve_permits(write, lifecycle, req)?;
        if req.operations.is_empty() {
            return Err(Fault::bad_request("operations must not be empty"));
        }

        let policy = self.ingest_policy()?;
        validate_and_screen_batch(req, &policy, &self.vocab, &self.ontology.schema)?;

        let fingerprint = req
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| format!("{namespace}\u{0}batch\u{0}{k}"));

        let lock = write_lock_path(&self.data_dir, &namespace);
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);

        let tx_outcome = with_state_lock_result(&lock, || async {
            match self
                .execute_batch_tx(req, &namespace, &actor, &policy, fingerprint.as_deref())
                .await
            {
                Ok(outcome) => Ok(outcome),
                Err(fault) => {
                    let msg = fault.to_string();
                    if let Ok(mut guard) = held_fault.lock() {
                        *guard = Some(fault);
                    }
                    Err(StoreError::message(msg))
                }
            }
        })
        .await;

        let (mut outcome, changed) = match tx_outcome {
            Ok(pair) => pair,
            Err(store_err) => {
                if let Ok(mut guard) = held_fault.lock()
                    && let Some(fault) = guard.take()
                {
                    return Err(fault);
                }
                return Err(Fault::from(store_err));
            }
        };

        if outcome.idempotent_replay {
            return Ok(outcome);
        }

        let revision = self.storage.memory_revision().await?;
        outcome.revision = revision;

        if let Some(fp) = &fingerprint
            && let Ok(payload) = serde_json::to_string(&outcome)
        {
            let _ = record_fingerprint_payload(&self.data_dir, fp, &payload).await;
        }

        if changed {
            self.reindex(&namespace);
        }

        Ok(outcome)
    }

    /// Convenience primitive for retracting a single memory with `Lifecycle` scope.
    pub async fn retract(
        &self,
        p: Permit<'_, Lifecycle>,
        op: &BatchRetractOp,
    ) -> Result<MutationBatchOutcome, Fault> {
        self.mutate_batch(
            None,
            Some(p),
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: op.session_key.clone(),
                operations: vec![BatchMutation::Retract(op.clone())],
            },
        )
        .await
    }

    async fn execute_batch_tx(
        &self,
        req: &MutationBatchRequest,
        namespace: &str,
        actor: &Actor,
        policy: &IngestPolicy,
        fingerprint: Option<&str>,
    ) -> Result<(MutationBatchOutcome, bool), Fault> {
        if let Some(fp) = fingerprint
            && let Some(raw) = read_fingerprint_payload(&self.data_dir, fp).await?
        {
            if let Ok(mut cached) = serde_json::from_str::<MutationBatchOutcome>(&raw) {
                cached.idempotent_replay = true;
                return Ok((cached, false));
            }
            return Ok((
                MutationBatchOutcome {
                    revision: self.storage.memory_revision().await?,
                    idempotent_replay: true,
                    results: Vec::new(),
                },
                false,
            ));
        }

        let now_iso = self.now();
        let now_ms = parse_instant(&now_iso).unwrap_or(f64::NAN);
        let has_memory_ops = req
            .operations
            .iter()
            .any(|op| matches!(op, BatchMutation::Write(_) | BatchMutation::Retract(_)));
        let has_graph_ops = req.operations.iter().any(|op| {
            matches!(
                op,
                BatchMutation::AddNode(_)
                    | BatchMutation::SetNode(_)
                    | BatchMutation::CloseNode(_)
                    | BatchMutation::AddEdge(_)
                    | BatchMutation::SetEdge(_)
                    | BatchMutation::CloseEdge(_)
            )
        });

        let mut corpus: Vec<MemoryFile> = if has_memory_ops {
            self.storage
                .read_all_memories(Some(namespace))
                .await?
                .into_iter()
                .filter(|m| is_current(&m.frontmatter, now_ms))
                .collect()
        } else {
            Vec::new()
        };

        let mut by_hash: BTreeMap<String, String> = BTreeMap::new();
        for memory in &corpus {
            if let Some(id) = memory.frontmatter.id() {
                by_hash.insert(compute_hash(&memory.content), id.to_owned());
            }
        }

        let mut live_nodes: BTreeMap<String, String> = if has_graph_ops {
            self.storage
                .nodes_at(None)
                .await?
                .into_iter()
                .map(|n| (n.id, n.kind))
                .collect()
        } else {
            BTreeMap::new()
        };
        let mut ref_map: BTreeMap<String, String> = BTreeMap::new();
        let mut touched_node_kinds: Vec<String> = Vec::new();

        let mut pending_corrections: Option<Vec<CorrectionRecord>> = None;
        let mut results = Vec::with_capacity(req.operations.len());
        let mut any_changed = false;

        for op in &req.operations {
            match op {
                BatchMutation::Write(write_op) => {
                    let res = self
                        .exec_batch_write(
                            write_op,
                            req.session_key.as_deref(),
                            namespace,
                            actor,
                            policy,
                            &mut corpus,
                            &mut by_hash,
                            &mut pending_corrections,
                        )
                        .await?;
                    if matches!(res, BatchOpResult::Written { .. }) {
                        any_changed = true;
                    }
                    results.push(res);
                }
                BatchMutation::Retract(retract_op) => {
                    let res = self
                        .exec_batch_retract(
                            retract_op,
                            req.session_key.as_deref(),
                            namespace,
                            actor,
                            &mut corpus,
                            &mut by_hash,
                            &mut pending_corrections,
                        )
                        .await?;
                    if matches!(res, BatchOpResult::Retracted { replay: false, .. }) {
                        any_changed = true;
                    }
                    results.push(res);
                }
                BatchMutation::AddLinks(links_op) => {
                    let target = self
                        .storage
                        .get_memory_for_update(&links_op.target_id, Some(namespace))
                        .await?;
                    if target
                        .as_ref()
                        .and_then(|f| f.frontmatter.get("namespace").and_then(Value::as_str))
                        != Some(namespace)
                    {
                        return Err(Fault::not_found(format!(
                            "no such memory: {}",
                            links_op.target_id
                        )));
                    }
                    let parsed = parse_links(&links_op.links, &self.vocab)?;
                    for (i, link) in parsed.iter().enumerate() {
                        if link.target_id == links_op.target_id {
                            return Err(Fault::bad_request(format!(
                                "links[{i}].targetId names the memory itself"
                            )));
                        }
                        self.link_target(i, link, &[namespace.to_owned()]).await?;
                    }
                    let (_, changed) = self.append_links(&links_op.target_id, &parsed).await?;
                    if changed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::LinksAdded {
                        id: links_op.target_id.clone(),
                        changed,
                    });
                }
                BatchMutation::UpdateAttributes(attr_op) => {
                    let target = self
                        .storage
                        .get_memory_for_update(&attr_op.target_id, Some(namespace))
                        .await?;
                    if target
                        .as_ref()
                        .and_then(|f| f.frontmatter.get("namespace").and_then(Value::as_str))
                        != Some(namespace)
                    {
                        return Err(Fault::not_found(format!(
                            "no such memory: {}",
                            attr_op.target_id
                        )));
                    }
                    let patch = parse_attribute_patch(&attr_op.patch)?;
                    let (_, changed) = self
                        .patch_attributes(&attr_op.target_id, &patch, tag_of(attr_op.agent.as_ref()))
                        .await?;
                    if changed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::AttributesUpdated {
                        id: attr_op.target_id.clone(),
                        changed,
                    });
                }
                BatchMutation::AddNode(node_op) => {
                    self.ontology
                        .schema
                        .validate_node(&node_op.kind, &node_op.properties)
                        .map_err(Fault::bad_request)?;
                    let mut provenance = node_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let added = self
                        .storage
                        .add_node(Node {
                            id: String::new(),
                            kind: node_op.kind.clone(),
                            properties: node_op.properties.clone(),
                            content: None,
                            valid_at: node_op.valid_at.clone(),
                            invalid_at: node_op.invalid_at.clone(),
                            provenance,
                        })
                        .await?;
                    live_nodes.insert(added.id.clone(), added.kind.clone());
                    if let Some(ref_id) = &node_op.ref_id {
                        ref_map.insert(ref_id.clone(), added.id.clone());
                    }
                    any_changed = true;
                    results.push(BatchOpResult::NodeAdded {
                        id: added.id,
                        ref_id: node_op.ref_id.clone(),
                    });
                }
                BatchMutation::SetNode(node_op) => {
                    let resolved_id = resolve_ref(&ref_map, &node_op.id);
                    self.ontology
                        .schema
                        .validate_node(&node_op.kind, &node_op.properties)
                        .map_err(Fault::bad_request)?;
                    let mut provenance = node_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let prev_kind = live_nodes.get(&resolved_id).cloned();
                    let changed = self
                        .storage
                        .set_node(&Node {
                            id: resolved_id.clone(),
                            kind: node_op.kind.clone(),
                            properties: node_op.properties.clone(),
                            content: None,
                            valid_at: node_op.valid_at.clone(),
                            invalid_at: node_op.invalid_at.clone(),
                            provenance,
                        })
                        .await?;
                    if changed {
                        live_nodes.insert(resolved_id.clone(), node_op.kind.clone());
                        if prev_kind.as_deref() != Some(node_op.kind.as_str()) {
                            touched_node_kinds.push(resolved_id.clone());
                        }
                        any_changed = true;
                    }
                    results.push(BatchOpResult::NodeUpdated {
                        id: resolved_id,
                        changed,
                    });
                }
                BatchMutation::CloseNode(close_op) => {
                    let resolved_id = resolve_ref(&ref_map, &close_op.id);
                    let closed = self.storage.close_node(&resolved_id).await?;
                    if closed {
                        live_nodes.remove(&resolved_id);
                        any_changed = true;
                    }
                    results.push(BatchOpResult::NodeClosed {
                        id: resolved_id,
                        closed,
                    });
                }
                BatchMutation::AddEdge(edge_op) => {
                    let from_id = resolve_ref(&ref_map, &edge_op.from);
                    let to_id = resolve_ref(&ref_map, &edge_op.to);
                    let from_kind = live_nodes.get(&from_id).ok_or_else(|| {
                        Fault::bad_request(format!(
                            "edge endpoint {from_id} is not an open node of this graph"
                        ))
                    })?;
                    let to_kind = live_nodes.get(&to_id).ok_or_else(|| {
                        Fault::bad_request(format!(
                            "edge endpoint {to_id} is not an open node of this graph"
                        ))
                    })?;
                    self.ontology
                        .schema
                        .validate_edge(&edge_op.kind, from_kind, to_kind, &edge_op.properties)
                        .map_err(Fault::bad_request)?;
                    let mut provenance = edge_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let added = self
                        .storage
                        .add_edge(Edge {
                            id: String::new(),
                            kind: edge_op.kind.clone(),
                            from: from_id,
                            to: to_id,
                            properties: edge_op.properties.clone(),
                            valid_at: edge_op.valid_at.clone(),
                            invalid_at: edge_op.invalid_at.clone(),
                            provenance,
                        })
                        .await?;
                    any_changed = true;
                    results.push(BatchOpResult::EdgeAdded { id: added.id });
                }
                BatchMutation::SetEdge(edge_op) => {
                    let from_id = resolve_ref(&ref_map, &edge_op.from);
                    let to_id = resolve_ref(&ref_map, &edge_op.to);
                    let from_kind = live_nodes.get(&from_id).ok_or_else(|| {
                        Fault::bad_request(format!(
                            "edge endpoint {from_id} is not an open node of this graph"
                        ))
                    })?;
                    let to_kind = live_nodes.get(&to_id).ok_or_else(|| {
                        Fault::bad_request(format!(
                            "edge endpoint {to_id} is not an open node of this graph"
                        ))
                    })?;
                    self.ontology
                        .schema
                        .validate_edge(&edge_op.kind, from_kind, to_kind, &edge_op.properties)
                        .map_err(Fault::bad_request)?;
                    let mut provenance = edge_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let changed = self
                        .storage
                        .set_edge(&Edge {
                            id: edge_op.id.clone(),
                            kind: edge_op.kind.clone(),
                            from: from_id,
                            to: to_id,
                            properties: edge_op.properties.clone(),
                            valid_at: edge_op.valid_at.clone(),
                            invalid_at: edge_op.invalid_at.clone(),
                            provenance,
                        })
                        .await?;
                    if changed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::EdgeUpdated {
                        id: edge_op.id.clone(),
                        changed,
                    });
                }
                BatchMutation::CloseEdge(close_op) => {
                    let closed = self.storage.close_edge(&close_op.id).await?;
                    if closed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::EdgeClosed {
                        id: close_op.id.clone(),
                        closed,
                    });
                }
            }
        }

        if has_graph_ops && self.ontology_binding.is_metamodel() {
            let nodes = self.storage.nodes_at(None).await?;
            let edges = self.storage.edges_at(None).await?;
            compile_ontology(&nodes, &edges, Some(self.graph().as_str()), None)
                .map_err(Fault::bad_request)?;
        } else if !self.ontology.schema.is_schemaless()
            && !self.ontology_binding.is_metamodel()
            && !touched_node_kinds.is_empty()
        {
            let edges = self.storage.edges_at(None).await?;
            for edge in &edges {
                if touched_node_kinds.iter().any(|id| id == &edge.from || id == &edge.to)
                    && let (Some(fk), Some(tk)) =
                        (live_nodes.get(&edge.from), live_nodes.get(&edge.to))
                {
                    self.ontology
                        .schema
                        .validate_edge(&edge.kind, fk, tk, &edge.properties)
                        .map_err(Fault::bad_request)?;
                }
            }
        }

        let outcome = MutationBatchOutcome {
            revision: None,
            idempotent_replay: false,
            results,
        };
        if let Some(fp) = fingerprint {
            let payload = serde_json::to_string(&outcome)
                .map_err(|e| Fault::internal(e.to_string()))?;
            record_fingerprint_payload(&self.data_dir, fp, &payload).await?;
        }

        Ok((outcome, any_changed))
    }

    #[allow(clippy::too_many_arguments)]
    async fn exec_batch_write(
        &self,
        op: &BatchWriteOp,
        batch_session: Option<&str>,
        namespace: &str,
        actor: &Actor,
        policy: &IngestPolicy,
        corpus: &mut Vec<MemoryFile>,
        by_hash: &mut BTreeMap<String, String>,
        pending_corrections: &mut Option<Vec<CorrectionRecord>>,
    ) -> Result<BatchOpResult, Fault> {
        let trimmed = op.content.trim();
        let hash = compute_hash(trimmed);
        let at = self.now();

        if matches!(
            op.condition,
            WriteCondition::Always | WriteCondition::IfAbsentByHash
        ) && let Some(kept_id) = by_hash.get(&hash)
        {
            let kept_id = kept_id.clone();
            self.storage.record_recurrence(&kept_id, &at).await?;
            return Ok(BatchOpResult::Deduplicated { kept_id });
        }

        let session_key = op
            .session_key
            .as_deref()
            .or(batch_session)
            .unwrap_or("direct");
        let namespaces = [namespace.to_owned()];

        let sources = match &op.sources {
            Some(raw) => Some(parse_sources(raw, session_key, &at)?),
            None => None,
        };
        let mut links = match &op.links {
            Some(raw) => parse_links(raw, &policy.vocab)?,
            None => Vec::new(),
        };
        for (i, link) in links.iter().enumerate() {
            self.link_target(i, link, &namespaces).await?;
        }

        let importance = score_importance_in(
            trimmed,
            &op.category,
            &policy.vocab,
            op.tags.as_deref().unwrap_or(&[]),
        );

        let mut envelope = compose_memory_envelope_in(
            &MemoryWriteInput {
                content: trimmed.to_owned(),
                category: op.category.clone(),
                source: "write".to_owned(),
                namespace: namespace.to_owned(),
                subject: op.subject.clone(),
                confidence: op.confidence,
                tags: op.tags.clone(),
                valid_at: op.valid_at.clone(),
                observed_at: op.observed_at.clone(),
                entity_ref: op.entity_ref.clone(),
                document_ref: op.document_ref.clone(),
                chunk_hash: op.chunk_hash.clone(),
                agent: tag_of(op.agent.as_ref()),
                workspace: op.workspace.clone(),
                structured_attributes: op.structured_attributes.clone(),
                importance: Some(importance),
                sources,
                links: if links.is_empty() {
                    None
                } else {
                    Some(std::mem::take(&mut links))
                },
                actor: Some(actor.clone()),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: at.clone(),
                session_key: session_key.to_owned(),
            },
            ComposeOptions { salvage: false },
            &policy.vocab,
        )
        .map_err(|e| Fault::bad_request(e.message))?;

        if let Some(pinned) = self.ontology_binding.pinned() {
            envelope
                .frontmatter
                .set("ontology_graph", Value::String(pinned.graph.clone()));
            envelope
                .frontmatter
                .set("ontology_revision", Value::from(pinned.revision));
        }

        if !op.relations.is_empty() {
            envelope.frontmatter.set(
                "relations",
                Value::Array(
                    op.relations
                        .iter()
                        .map(|(ty, target)| {
                            Value::Object(
                                vec![
                                    ("type".to_owned(), Value::String(ty.clone())),
                                    ("target".to_owned(), Value::String(target.clone())),
                                ]
                                .into_iter()
                                .collect(),
                            )
                        })
                        .collect(),
                ),
            );
        }

        if let Some(def) = policy.vocab.edge_for(EdgeRole::Contradiction) {
            let contradictions = plan_contradictions(&envelope.frontmatter, corpus);
            if !contradictions.is_empty() {
                let mut existing_links = match envelope.frontmatter.get("links") {
                    Some(Value::Array(arr)) => arr.clone(),
                    _ => Vec::new(),
                };
                for plan in contradictions {
                    if let Some(target_id) = plan.predecessor.frontmatter.id()
                        && let Ok(val) =
                            serde_json::to_value(MemoryLink::new(&def.name, target_id))
                    {
                        existing_links.push(val);
                    }
                }
                envelope
                    .frontmatter
                    .set("links", Value::Array(existing_links));
            }
        }

        let sup_cause = match op.condition {
            WriteCondition::SupersedeByKey { cause } => {
                if supersession_key(&envelope.frontmatter, None).is_none() {
                    return Err(Fault::bad_request(
                        "supersede-by-key requires entityRef and structuredAttributes",
                    ));
                }
                cause.unwrap_or(SupersessionCause::Direct)
            }
            WriteCondition::Always | WriteCondition::IfAbsentByHash => SupersessionCause::Direct,
        };

        let path = self
            .storage
            .write_memory(sealed_to_memory_write(&envelope))
            .await?;
        let new_id = envelope.frontmatter.id().unwrap_or_default().to_owned();
        let file = MemoryFile {
            locator: path.to_string_lossy().into_owned(),
            frontmatter: envelope.frontmatter.clone(),
            content: envelope.content.clone(),
        };

        by_hash.insert(hash, new_id.clone());

        let plans = plan_supersession(&envelope.frontmatter, corpus);
        let mut superseded_ids = Vec::with_capacity(plans.len());

        for plan in plans {
            let Some(predecessor_id) = plan.predecessor.frontmatter.id().map(str::to_owned) else {
                continue;
            };
            if sup_cause == SupersessionCause::Correction {
                let records = match pending_corrections.as_mut() {
                    Some(r) => r,
                    None => {
                        let loaded = read_corrections(&self.data_dir).await?;
                        pending_corrections.insert(loaded)
                    }
                };
                let event = CorrectionEvent {
                    at: at.clone(),
                    namespace: namespace.to_owned(),
                    kind: "applied".to_owned(),
                    trigger: "batch".to_owned(),
                    polarity: Some("update".to_owned()),
                    confidence: Some(1.0),
                    token_id: Some(actor.origin().token),
                    session_key: Some(session_key.to_owned()),
                    target_hint: Some(predecessor_id.clone()),
                    superseded_id: Some(predecessor_id.clone()),
                    successor_id: Some(new_id.clone()),
                    target_key: supersession_key(&envelope.frontmatter, None),
                    previous_status: Some(
                        plan.predecessor
                            .frontmatter
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("active")
                            .to_owned(),
                    ),
                    previous: correction_snapshot(&plan.predecessor.frontmatter),
                    proposal: Some(trimmed.to_owned()),
                    ..CorrectionEvent::default()
                };
                let event_id = correction_id(&event);
                if records
                    .iter()
                    .any(|entry| entry.id == event_id && entry.kind == "applied")
                {
                    continue;
                }
                if count_applied_in(records, namespace, &at) >= CORRECTION_BURST_LIMIT {
                    return Err(Fault::service(
                        ServiceCode::RateLimited,
                        "correction burst limit exceeded",
                    ));
                }
                try_write_correction(&self.data_dir, &event).await?;
                records.push(event.into_record());
            }

            let sp = supersession_patch(&new_id, &plan.invalid_at, sup_cause);
            let mut patch = MemoryPatch::new();
            for (k, v) in sp.fields() {
                patch.set(k, v);
            }
            patch.set("updated", at.clone());
            self.storage
                .update_memory(&predecessor_id, &patch, &[])
                .await?;
            corpus.retain(|m| m.frontmatter.id() != Some(predecessor_id.as_str()));
            if let Some(old_hash_key) = by_hash
                .iter()
                .find(|(_, v)| *v == &predecessor_id)
                .map(|(k, _)| k.clone())
            {
                by_hash.remove(&old_hash_key);
            }
            superseded_ids.push(predecessor_id);
        }

        if sup_cause == SupersessionCause::Correction && !superseded_ids.is_empty() {
            append_audit_strict(
                &self.cfg.data_dir,
                &AuditEntry {
                    at: at.clone(),
                    actor: actor.clone(),
                    graph: namespace.to_owned(),
                    key: "memory.supersede".to_owned(),
                    from: serde_json::json!({ "supersededIds": superseded_ids }),
                    to: serde_json::json!({ "successorId": new_id }),
                },
            )
            .await?;
        }

        corpus.push(file);

        Ok(BatchOpResult::Written {
            id: new_id,
            superseded_ids,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn exec_batch_retract(
        &self,
        op: &BatchRetractOp,
        batch_session: Option<&str>,
        namespace: &str,
        actor: &Actor,
        corpus: &mut Vec<MemoryFile>,
        by_hash: &mut BTreeMap<String, String>,
        pending_corrections: &mut Option<Vec<CorrectionRecord>>,
    ) -> Result<BatchOpResult, Fault> {
        let at = self.now();
        let now_ms = parse_instant(&at).unwrap_or(f64::NAN);

        let Some(target) = self
            .storage
            .get_memory_for_update(&op.target_id, Some(namespace))
            .await?
        else {
            return Err(Fault::not_found(format!(
                "no such memory: {}",
                op.target_id
            )));
        };
        if target
            .frontmatter
            .get("namespace")
            .and_then(Value::as_str)
            != Some(namespace)
        {
            return Err(Fault::not_found(format!(
                "no such memory: {}",
                op.target_id
            )));
        }
        if !is_indexable(&target.frontmatter) {
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!("memory {} is not indexable", op.target_id),
            ));
        }

        let session_key = op
            .session_key
            .as_deref()
            .or(batch_session)
            .unwrap_or("direct");
        let trigger = op.trigger.as_deref().unwrap_or("batch");

        let event = CorrectionEvent {
            at: at.clone(),
            namespace: namespace.to_owned(),
            kind: "applied".to_owned(),
            trigger: trigger.to_owned(),
            polarity: Some("retract".to_owned()),
            confidence: Some(1.0),
            token_id: Some(actor.origin().token),
            session_key: Some(session_key.to_owned()),
            target_hint: Some(op.target_id.clone()),
            superseded_id: Some(op.target_id.clone()),
            target_key: supersession_key(&target.frontmatter, None),
            previous_status: Some(
                target
                    .frontmatter
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("active")
                    .to_owned(),
            ),
            previous: correction_snapshot(&target.frontmatter),
            reason: op.reason.clone(),
            ..CorrectionEvent::default()
        };
        let event_id = correction_id(&event);

        let records = match pending_corrections.as_mut() {
            Some(r) => r,
            None => {
                let loaded = read_corrections(&self.data_dir).await?;
                pending_corrections.insert(loaded)
            }
        };

        if records
            .iter()
            .any(|entry| entry.id == event_id && entry.kind == "applied")
        {
            return Ok(BatchOpResult::Retracted {
                id: op.target_id.clone(),
                replay: true,
            });
        }

        if !is_current(&target.frontmatter, now_ms) {
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!("memory {} is not current", op.target_id),
            ));
        }

        if count_applied_in(records, namespace, &at) >= CORRECTION_BURST_LIMIT {
            return Err(Fault::service(
                ServiceCode::RateLimited,
                "correction burst limit exceeded",
            ));
        }

        let rp = retraction_patch(at.clone(), op.cause, op.reason.clone());
        let mut patch = MemoryPatch::new();
        for (k, v) in rp.fields() {
            patch.set(k, v);
        }
        patch.set("updated", at.clone());

        self.storage
            .update_memory(&op.target_id, &patch, &[])
            .await?;

        corpus.retain(|m| m.frontmatter.id() != Some(op.target_id.as_str()));
        by_hash.remove(&compute_hash(&target.content));

        try_write_correction(&self.data_dir, &event).await?;
        records.push(event.into_record());

        append_audit_strict(
            &self.cfg.data_dir,
            &AuditEntry {
                at,
                actor: actor.clone(),
                graph: namespace.to_owned(),
                key: "memory.retract".to_owned(),
                from: serde_json::json!({
                    "id": op.target_id,
                    "status": target.frontmatter.get("status"),
                }),
                to: serde_json::json!({
                    "id": op.target_id,
                    "cause": op.cause.as_str(),
                    "reason": op.reason,
                }),
            },
        )
        .await?;

        Ok(BatchOpResult::Retracted {
            id: op.target_id.clone(),
            replay: false,
        })
    }
}

fn resolve_permits(
    write: Option<Permit<'_, Write>>,
    lifecycle: Option<Permit<'_, Lifecycle>>,
    req: &MutationBatchRequest,
) -> Result<(String, Actor), Fault> {
    if write.is_none() && lifecycle.is_none() {
        return Err(Fault::service(
            ServiceCode::Forbidden,
            "write or lifecycle permit required",
        ));
    }
    if let (Some(w), Some(l)) = (write, lifecycle)
        && w.graph() != l.graph()
    {
        return Err(Fault::bad_request(
            "write and lifecycle permits must name the same graph",
        ));
    }
    for op in &req.operations {
        match op {
            BatchMutation::Write(w) => {
                if write.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "write scope required",
                    ));
                }
                if matches!(
                    w.condition,
                    WriteCondition::SupersedeByKey {
                        cause: Some(SupersessionCause::Correction)
                    }
                ) && lifecycle.is_none()
                {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "lifecycle scope required for correction supersession",
                    ));
                }
            }
            BatchMutation::AddLinks(_)
            | BatchMutation::UpdateAttributes(_)
            | BatchMutation::AddNode(_)
            | BatchMutation::SetNode(_)
            | BatchMutation::CloseNode(_)
            | BatchMutation::AddEdge(_)
            | BatchMutation::SetEdge(_)
            | BatchMutation::CloseEdge(_) => {
                if write.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "write scope required",
                    ));
                }
            }
            BatchMutation::Retract(_) => {
                if lifecycle.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "lifecycle scope required for retraction",
                    ));
                }
            }
        }
    }
    let (graph, actor) = match (write, lifecycle) {
        (Some(w), _) => (w.graph().as_str().to_owned(), w.actor().clone()),
        (None, Some(l)) => (l.graph().as_str().to_owned(), l.actor().clone()),
        (None, None) => unreachable!(),
    };
    Ok((graph, actor))
}

fn check_verdict(verdict: ScrubVerdict) -> Result<(), Fault> {
    if verdict.store {
        return Ok(());
    }
    let reason = verdict.reason.unwrap_or_else(|| "refused".to_owned());
    Err(Fault::bad_request(format!("write refused: {reason}")))
}

fn screen_opt(value: Option<&str>, rules: &[NeverStoreRule]) -> Result<(), Fault> {
    if let Some(s) = value {
        check_verdict(screen_content(s, rules))?;
    }
    Ok(())
}

fn resolve_ref(ref_map: &BTreeMap<String, String>, id: &str) -> String {
    ref_map
        .get(id)
        .cloned()
        .unwrap_or_else(|| id.to_owned())
}

fn stamp_provenance(
    binding: &GraphOntology,
    actor: &Actor,
    provenance: &mut Map<String, Value>,
) {
    if !provenance.contains_key("actor")
        && let Ok(val) = serde_json::to_value(actor)
    {
        provenance.insert("actor".to_owned(), val);
    }
    match binding {
        GraphOntology::Pinned(r) => {
            provenance.insert("ontology_graph".to_owned(), Value::String(r.graph.clone()));
            provenance.insert("ontology_revision".to_owned(), Value::from(r.revision));
        }
        GraphOntology::Metamodel => {
            provenance.insert(
                "ontology_graph".to_owned(),
                Value::String(METAMODEL_GRAPH.to_owned()),
            );
            provenance.insert("ontology_revision".to_owned(), Value::from(0_i64));
        }
        GraphOntology::Unset | GraphOntology::None => {}
    }
}

fn validate_and_screen_batch(
    req: &MutationBatchRequest,
    policy: &IngestPolicy,
    vocab: &bfm_core::vocab::Vocabulary,
    schema: &OntologySchema,
) -> Result<(), Fault> {
    let rules = &policy.never_store;
    screen_opt(req.session_key.as_deref(), rules)?;

    for op in &req.operations {
        match op {
            BatchMutation::Write(w) => {
                if w.content.trim().is_empty() {
                    return Err(Fault::bad_request("content must not be empty"));
                }
                if !policy.vocab.accepts_category(w.category.trim()) {
                    return Err(Fault::bad_request(format!(
                        "category must be one of: {}",
                        policy.vocab.names().join(", ")
                    )));
                }
                if matches!(w.condition, WriteCondition::SupersedeByKey { .. })
                    && (w
                        .entity_ref
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty)
                        || w.structured_attributes
                            .as_ref()
                            .is_none_or(Vec::is_empty))
                {
                    return Err(Fault::bad_request(
                        "supersede-by-key requires entityRef and structuredAttributes",
                    ));
                }
                check_verdict(screen_content(&w.content, rules))?;
                for opt in [
                    w.subject.as_deref(),
                    w.session_key.as_deref(),
                    w.entity_ref.as_deref(),
                    w.valid_at.as_deref(),
                    w.observed_at.as_deref(),
                    w.workspace.as_deref(),
                    w.document_ref.as_deref(),
                    w.chunk_hash.as_deref(),
                ] {
                    screen_opt(opt, rules)?;
                }
                if let Some(attrs) = &w.structured_attributes {
                    for (k, v) in attrs {
                        check_verdict(screen_content(k, rules))?;
                        check_verdict(screen_content(v, rules))?;
                    }
                }
                if let Some(tags) = &w.tags {
                    for tag in tags {
                        check_verdict(screen_content(tag, rules))?;
                    }
                }
                for (ty, target) in &w.relations {
                    check_verdict(screen_content(ty, rules))?;
                    check_verdict(screen_content(target, rules))?;
                }
                if let Some(sources) = &w.sources {
                    check_verdict(screen_value(sources, rules))?;
                }
                if let Some(links) = &w.links {
                    check_verdict(screen_value(links, rules))?;
                    let _ = parse_links(links, vocab)?;
                }
                if let Some(agent) = &w.agent {
                    check_verdict(screen_content(&agent.kind, rules))?;
                    check_verdict(screen_content(&agent.id, rules))?;
                    screen_opt(agent.display_label.as_deref(), rules)?;
                }
            }
            BatchMutation::Retract(r) => {
                if !memory_id_shape(&r.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                if r.cause == SupersessionCause::Dependency {
                    return Err(Fault::bad_request(
                        "retraction cause cannot be dependency",
                    ));
                }
                screen_opt(r.reason.as_deref(), rules)?;
                screen_opt(r.session_key.as_deref(), rules)?;
                screen_opt(r.trigger.as_deref(), rules)?;
            }
            BatchMutation::AddLinks(l) => {
                if !memory_id_shape(&l.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                check_verdict(screen_value(&l.links, rules))?;
                let _ = parse_links(&l.links, vocab)?;
            }
            BatchMutation::UpdateAttributes(a) => {
                if !memory_id_shape(&a.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                check_verdict(screen_value(&a.patch, rules))?;
                let _ = parse_attribute_patch(&a.patch)?;
                if let Some(agent) = &a.agent {
                    check_verdict(screen_content(&agent.kind, rules))?;
                    check_verdict(screen_content(&agent.id, rules))?;
                    screen_opt(agent.display_label.as_deref(), rules)?;
                }
            }
            BatchMutation::AddNode(n) => {
                check_verdict(screen_content(&n.kind, rules))?;
                screen_opt(n.ref_id.as_deref(), rules)?;
                screen_opt(n.valid_at.as_deref(), rules)?;
                screen_opt(n.invalid_at.as_deref(), rules)?;
                check_verdict(screen_value(&Value::Object(n.properties.clone()), rules))?;
                check_verdict(screen_value(&Value::Object(n.provenance.clone()), rules))?;
                schema
                    .validate_node(&n.kind, &n.properties)
                    .map_err(Fault::bad_request)?;
            }
            BatchMutation::SetNode(n) => {
                if n.id.trim().is_empty() {
                    return Err(Fault::bad_request("node id must not be empty"));
                }
                check_verdict(screen_content(&n.kind, rules))?;
                screen_opt(n.valid_at.as_deref(), rules)?;
                screen_opt(n.invalid_at.as_deref(), rules)?;
                check_verdict(screen_value(&Value::Object(n.properties.clone()), rules))?;
                check_verdict(screen_value(&Value::Object(n.provenance.clone()), rules))?;
                schema
                    .validate_node(&n.kind, &n.properties)
                    .map_err(Fault::bad_request)?;
            }
            BatchMutation::CloseNode(c) => {
                if c.id.trim().is_empty() {
                    return Err(Fault::bad_request("node id must not be empty"));
                }
            }
            BatchMutation::AddEdge(e) => {
                if e.from.trim().is_empty() || e.to.trim().is_empty() {
                    return Err(Fault::bad_request("edge endpoints must not be empty"));
                }
                screen_edge_for_batch(&e.kind, &e.properties, rules)?;
                screen_opt(e.valid_at.as_deref(), rules)?;
                screen_opt(e.invalid_at.as_deref(), rules)?;
                check_verdict(screen_value(&Value::Object(e.provenance.clone()), rules))?;
            }
            BatchMutation::SetEdge(e) => {
                if e.id.trim().is_empty() || e.from.trim().is_empty() || e.to.trim().is_empty() {
                    return Err(Fault::bad_request(
                        "edge id and endpoints must not be empty",
                    ));
                }
                screen_edge_for_batch(&e.kind, &e.properties, rules)?;
                screen_opt(e.valid_at.as_deref(), rules)?;
                screen_opt(e.invalid_at.as_deref(), rules)?;
                check_verdict(screen_value(&Value::Object(e.provenance.clone()), rules))?;
            }
            BatchMutation::CloseEdge(c) => {
                if c.id.trim().is_empty() {
                    return Err(Fault::bad_request("edge id must not be empty"));
                }
            }
        }
    }
    Ok(())
}

/// Screens an arbitrary edge (`kind` + `properties` map) against never-store
/// rules and credential shapes.
pub fn screen_edge_for_batch(
    kind: &str,
    properties: &Map<String, Value>,
    never_store: &[NeverStoreRule],
) -> Result<(), Fault> {
    check_verdict(crate::sanitize::screen_edge_properties(
        kind,
        properties,
        never_store,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bfm_core::access::{
        Access, CatalogScopes, Grants, GraphName, Lifecycle, Permit, Scope, Scopes, Write,
    };
    use bfm_core::compat::Env;
    use bfm_core::temporal::{LifecycleKind, lifecycle_of};
    use bfm_core::types::SupersessionCause;
    use bfm_store::postgres::PostgresStorage;
    use bfm_store::testing::{TempDir, temp_dir};

    use super::*;
    use crate::audit::read_audit_tail;
    use crate::config::parse_config;
    use crate::embeddings::{EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space};
    use crate::http::TransportFuture;
    use crate::persist::{
        ExtractedFact, PersistDeps, PersistRequest, VectorFuture, VectorIndex, persist_facts,
    };
    use crate::sanitize::never_store_rule;
    use crate::service::{Clock, ServiceDeps};

    struct CountingEmbeddings {
        calls: AtomicUsize,
    }

    impl CountingEmbeddings {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl Embeddings for CountingEmbeddings {
        fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
            make_space("test-embed", 4.0, None).map_err(|e| EmbeddingError::malformed(e.to_string()))
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
            _opts: EmbedOpts,
        ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let vecs = texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect();
            Box::pin(async move { Ok(vecs) })
        }
    }

    struct EmptyVectors;

    impl VectorIndex for EmptyVectors {
        fn search<'a>(
            &'a self,
            _vector: &'a [f64],
            _limit: usize,
        ) -> VectorFuture<'a, Vec<(String, f64)>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn upsert<'a>(&'a self, _entries: &'a [(String, String, Vec<f64>)]) -> VectorFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    fn open_service(
        dir: &TempDir,
        embeddings: Option<Arc<dyn Embeddings>>,
        never_store: Vec<NeverStoreRule>,
    ) -> MemoryService<PostgresStorage> {
        let raw = serde_json::json!({"data_dir": dir.path()});
        let cfg =
            parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
        deps.embeddings = embeddings;
        deps.never_store = never_store;
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
    }

    fn write_permit<'a>(access: &'a Access, graph: &'a GraphName) -> Permit<'a, Write> {
        access.permit(graph).unwrap_or_else(|e| panic!("{e}"))
    }

    fn lifecycle_permit<'a>(access: &'a Access, graph: &'a GraphName) -> Permit<'a, Lifecycle> {
        access.permit(graph).unwrap_or_else(|e| panic!("{e}"))
    }

    fn fault_code(fault: &Fault) -> Option<ServiceCode> {
        match fault {
            Fault::Service(err) => Some(err.code),
            _ => None,
        }
    }

    #[tokio::test]
    async fn batch_is_one_transaction_returns_revision_and_rolls_back_on_failure() {
        let dir = temp_dir("bfm-batch-tx-");
        let svc = open_service(&dir, None, Vec::new());
        let access = Access::full("tester");
        let graph = GraphName::default();

        let rev_before = svc.storage.memory_revision().await.unwrap();

        // Batch with op 1 = valid write, op 2 = retract non-existent id -> must roll back op 1.
        let failing = MutationBatchRequest {
            idempotency_key: Some("tx-fail-1".to_owned()),
            session_key: Some("sess-1".to_owned()),
            operations: vec![
                BatchMutation::Write(BatchWriteOp::new("should roll back", "fact")),
                BatchMutation::Retract(BatchRetractOp::new(
                    "mem-000000000000000000000000",
                    SupersessionCause::Correction,
                )),
            ],
        };
        let err = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                Some(lifecycle_permit(&access, &graph)),
                &failing,
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&err), Some(ServiceCode::NotFound));

        // Op 1 was rolled back and revision did not advance.
        let all = svc.storage.read_all_memories(Some("default")).await.unwrap();
        assert!(all.is_empty(), "rolled back write must not persist");
        assert_eq!(svc.storage.memory_revision().await.unwrap(), rev_before);

        // Now run a valid batch with two writes -> commits atomically and advances revision.
        // Also reuse the same idempotency_key from the rolled-back batch to prove failed tx
        // did not record the idempotency marker.
        let ok_batch = MutationBatchRequest {
            idempotency_key: Some("tx-fail-1".to_owned()),
            session_key: Some("sess-1".to_owned()),
            operations: vec![
                BatchMutation::Write(BatchWriteOp::new("first atomic fact", "fact")),
                BatchMutation::Write(BatchWriteOp::new("second atomic fact", "fact")),
            ],
        };
        let outcome = svc
            .mutate_batch(Some(write_permit(&access, &graph)), None, &ok_batch)
            .await
            .unwrap();
        assert!(!outcome.idempotent_replay);
        assert!(outcome.revision.is_some());
        assert_ne!(outcome.revision, rev_before);
        assert_eq!(outcome.results.len(), 2);

        let all = svc.storage.read_all_memories(Some("default")).await.unwrap();
        assert_eq!(all.len(), 2);
        // Provenance stamped from Permit's Actor.
        assert_eq!(
            all[0]
                .frontmatter
                .get("actor")
                .and_then(|a| a.get("principal"))
                .and_then(Value::as_str),
            Some("tester")
        );
    }

    #[tokio::test]
    async fn batch_conditions_if_absent_by_hash_supersede_by_key_and_idempotency_key() {
        let dir = temp_dir("bfm-batch-cond-");
        let svc = open_service(&dir, None, Vec::new());
        let access = Access::full("tester");
        let graph = GraphName::default();

        // 1. Seed a memory with a supersession key and test idempotency replay.
        let mut w1 = BatchWriteOp::new("Alice prefers tea", "preference");
        w1.entity_ref = Some("user:alice".to_owned());
        w1.structured_attributes = Some(vec![("beverage".to_owned(), "tea".to_owned())]);
        w1.valid_at = Some("2026-05-01T00:00:00.000Z".to_owned());

        let batch1 = MutationBatchRequest {
            idempotency_key: Some("idem-key-1".to_owned()),
            session_key: None,
            operations: vec![BatchMutation::Write(w1.clone())],
        };
        let out1 = svc
            .mutate_batch(Some(write_permit(&access, &graph)), None, &batch1)
            .await
            .unwrap();
        assert!(!out1.idempotent_replay);
        let id1 = match &out1.results[0] {
            BatchOpResult::Written { id, .. } => id.clone(),
            other => panic!("expected Written, got {other:?}"),
        };

        // Replaying with the same idempotency_key returns the cached outcome without writing.
        let replay = svc
            .mutate_batch(Some(write_permit(&access, &graph)), None, &batch1)
            .await
            .unwrap();
        assert!(replay.idempotent_replay);
        assert_eq!(replay.revision, out1.revision);
        assert_eq!(replay.results, out1.results);

        // 2. IfAbsentByHash deduplicates against existing content.
        let mut w_dup = BatchWriteOp::new("Alice prefers tea", "preference");
        w_dup.condition = WriteCondition::IfAbsentByHash;
        let out_dup = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(w_dup)],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            out_dup.results,
            vec![BatchOpResult::Deduplicated {
                kept_id: id1.clone()
            }]
        );

        // 3. SupersedeByKey closes the predecessor inside the batch.
        let mut w2 = BatchWriteOp::new("Alice now prefers coffee", "preference");
        w2.entity_ref = Some("user:alice".to_owned());
        w2.structured_attributes = Some(vec![("beverage".to_owned(), "tea".to_owned())]);
        w2.valid_at = Some("2026-06-01T00:00:00.000Z".to_owned());
        w2.condition = WriteCondition::SupersedeByKey {
            cause: Some(SupersessionCause::Direct),
        };

        let out2 = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(w2)],
                },
            )
            .await
            .unwrap();
        let id2 = match &out2.results[0] {
            BatchOpResult::Written { id, superseded_ids } => {
                assert_eq!(superseded_ids, &vec![id1.clone()]);
                id.clone()
            }
            other => panic!("expected Written, got {other:?}"),
        };
        let old = svc
            .storage
            .get_memory_by_id(&id1, Some("default"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old.frontmatter.superseded_by(), Some(id2.as_str()));
        assert_eq!(
            old.frontmatter.supersession_cause(),
            Some(SupersessionCause::Direct)
        );
    }

    #[tokio::test]
    async fn batch_runs_deterministic_dedup_and_supersession_within_one_batch() {
        let dir = temp_dir("bfm-batch-intra-");
        let svc = open_service(&dir, None, Vec::new());
        let access = Access::full("tester");
        let graph = GraphName::default();

        let mut w1 = BatchWriteOp::new("Port is 8080", "fact");
        w1.entity_ref = Some("svc:api".to_owned());
        w1.structured_attributes = Some(vec![("port".to_owned(), "value".to_owned())]);
        w1.valid_at = Some("2026-05-01T00:00:00.000Z".to_owned());

        let w1_dup = BatchWriteOp::new("Port is 8080", "fact");

        let mut w2 = BatchWriteOp::new("Port is 9090", "fact");
        w2.entity_ref = Some("svc:api".to_owned());
        w2.structured_attributes = Some(vec![("port".to_owned(), "value".to_owned())]);
        w2.valid_at = Some("2026-06-01T00:00:00.000Z".to_owned());

        let out = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![
                        BatchMutation::Write(w1),
                        BatchMutation::Write(w1_dup),
                        BatchMutation::Write(w2),
                    ],
                },
            )
            .await
            .unwrap();

        let id1 = match &out.results[0] {
            BatchOpResult::Written { id, .. } => id.clone(),
            other => panic!("expected Written, got {other:?}"),
        };
        assert_eq!(
            out.results[1],
            BatchOpResult::Deduplicated {
                kept_id: id1.clone()
            }
        );
        match &out.results[2] {
            BatchOpResult::Written { superseded_ids, .. } => {
                assert_eq!(superseded_ids, &vec![id1]);
            }
            other => panic!("expected Written with supersession, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn retraction_is_a_primitive_requiring_lifecycle_permit_and_recording_audit() {
        let dir = temp_dir("bfm-batch-retract-");
        let svc = open_service(&dir, None, Vec::new());
        let access = Access::full("retractor");
        let graph = GraphName::default();

        let write_out = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(BatchWriteOp::new(
                        "temporary claim",
                        "fact",
                    ))],
                },
            )
            .await
            .unwrap();
        let target_id = match &write_out.results[0] {
            BatchOpResult::Written { id, .. } => id.clone(),
            other => panic!("expected Written, got {other:?}"),
        };

        // Retracting without Lifecycle permit fails with Forbidden.
        let mut retract_op = BatchRetractOp::new(&target_id, SupersessionCause::Correction);
        retract_op.reason = Some("claim was false".to_owned());
        let forbidden = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Retract(retract_op.clone())],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&forbidden), Some(ServiceCode::Forbidden));

        // Retracting with Lifecycle permit succeeds, sets Retracted lifecycle, and audits.
        let retract_out = svc
            .retract(lifecycle_permit(&access, &graph), &retract_op)
            .await
            .unwrap();
        assert_eq!(
            retract_out.results,
            vec![BatchOpResult::Retracted {
                id: target_id.clone(),
                replay: false
            }]
        );
        assert!(retract_out.revision.is_some());

        let stored = svc
            .storage
            .get_memory_by_id(&target_id, Some("default"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            lifecycle_of(&stored.frontmatter).map(|e| e.kind),
            Some(LifecycleKind::Retracted)
        );
        assert_eq!(
            stored
                .frontmatter
                .get("retractionReason")
                .and_then(Value::as_str),
            Some("claim was false")
        );
        assert_eq!(stored.frontmatter.superseded_by(), None);

        let audit = read_audit_tail(dir.path().to_str().unwrap(), 10)
            .await
            .unwrap();
        assert!(
            audit
                .iter()
                .any(|entry| entry.get("key").and_then(Value::as_str) == Some("memory.retract"))
        );

        // Write-only token cannot retract.
        let write_only = Access {
            actor: Actor {
                principal: "w".to_owned(),
                token: "t".to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(Scopes::default().with(Scope::Write), Vec::new()),
            catalog: CatalogScopes::default(),
            delegate: false,
        };
        assert!(write_only.permit::<Lifecycle>(&graph).is_err());
    }

    #[tokio::test]
    async fn credential_in_content_string_property_or_edge_is_refused_before_embedding() {
        let dir = temp_dir("bfm-batch-cred-");
        let emb = Arc::new(CountingEmbeddings::new());
        let rule = never_store_rule("project_codename_secret").unwrap();
        let svc = open_service(&dir, Some(emb.clone()), vec![rule]);
        let access = Access::full("tester");
        let graph = GraphName::default();

        // 1. Credential in content -> refused, 0 embedding calls.
        let err = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(BatchWriteOp::new(
                        "key is sk-abcdefghij0123456789xy",
                        "fact",
                    ))],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
        assert_eq!(emb.call_count(), 0);

        // 2. Credential in structuredAttributes -> refused, 0 embedding calls.
        let mut attr_cred = BatchWriteOp::new("clean content", "fact");
        attr_cred.structured_attributes = Some(vec![(
            "token".to_owned(),
            "sk-ant-abcdefghij0123456789xy".to_owned(),
        )]);
        let err = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(attr_cred)],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
        assert_eq!(emb.call_count(), 0);

        // 3. Never-store rule in edge/relation property -> refused, 0 embedding calls.
        let mut rel_rule = BatchWriteOp::new("clean content", "fact");
        rel_rule.relations = vec![("related".to_owned(), "project_codename_secret".to_owned())];
        let err = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: None,
                    operations: vec![BatchMutation::Write(rel_rule)],
                },
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
        assert_eq!(emb.call_count(), 0);

        // 4. persist_facts with CountingEmbeddings + EmptyVectors also refuses property credentials
        // before calling embed().
        let policy = svc.ingest_policy().unwrap();
        let now = || svc.now();
        let vectors = EmptyVectors;
        let mut fact = ExtractedFact {
            content: "clean content".to_owned(),
            category: "fact".to_owned(),
            subject: None,
            confidence: None,
            entity_ref: None,
            structured_attributes: Some(vec![(
                "secret".to_owned(),
                "AKIAIOSFODNN7EXAMPLE".to_owned(),
            )]),
            tags: None,
            when: None,
            valid_at: None,
            quote: None,
            relations: Vec::new(),
            links: Vec::new(),
        };
        let outcome = persist_facts(
            &PersistDeps {
                vocab: &policy.vocab,
                judge_fragment: None,
                storage: &*svc.storage,
                vectors: Some(&vectors),
                embeddings: Some(emb.as_ref()),
                never_store: policy.never_store.clone(),
                semantic_dedup_threshold: policy.semantic_dedup_threshold,
                importance_threshold: None,
                judge: None,
                now: &now,
            },
            &PersistRequest {
                facts: vec![fact.clone()],
                namespace: "default".to_owned(),
                namespaces: vec!["default".to_owned()],
                session_key: "s".to_owned(),
                source: "write".to_owned(),
                ..PersistRequest::default()
            },
            &mut |_| {},
        )
        .await
        .unwrap();
        assert_eq!(outcome.rejected.len(), 1);
        assert_eq!(outcome.rejected[0].reason, "credential");
        assert_eq!(emb.call_count(), 0);

        // Edge properties helper also refuses credentials.
        let mut props = Map::new();
        props.insert(
            "secret".to_owned(),
            Value::String("postgres://user:hunter2@host/db".to_owned()),
        );
        assert!(screen_edge_for_batch("related", &props, &policy.never_store).is_err());
        fact.structured_attributes = None;
        let _ = fact;
    }

    #[tokio::test]
    async fn correction_ledger_replay_and_burst_guards_hold_for_batch_callers() {
        let dir = temp_dir("bfm-batch-burst-");
        let svc = open_service(&dir, None, Vec::new());
        let access = Access::full("tester");
        let graph = GraphName::default();

        // Write 11 memories in one batch.
        let writes: Vec<BatchMutation> = (0..11)
            .map(|i| BatchMutation::Write(BatchWriteOp::new(&format!("fact number {i}"), "fact")))
            .collect();
        let written = svc
            .mutate_batch(
                Some(write_permit(&access, &graph)),
                None,
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: Some("sess-burst".to_owned()),
                    operations: writes,
                },
            )
            .await
            .unwrap();
        let ids: Vec<String> = written
            .results
            .into_iter()
            .map(|r| match r {
                BatchOpResult::Written { id, .. } => id,
                other => panic!("expected Written, got {other:?}"),
            })
            .collect();

        // Retract 10 of them (up to CORRECTION_BURST_LIMIT) -> succeeds.
        let ten_retracts: Vec<BatchMutation> = ids[..10]
            .iter()
            .map(|id| {
                BatchMutation::Retract(BatchRetractOp::new(id, SupersessionCause::Correction))
            })
            .collect();
        let out_10 = svc
            .mutate_batch(
                None,
                Some(lifecycle_permit(&access, &graph)),
                &MutationBatchRequest {
                    idempotency_key: None,
                    session_key: Some("sess-burst".to_owned()),
                    operations: ten_retracts,
                },
            )
            .await
            .unwrap();
        assert_eq!(out_10.results.len(), 10);

        // Replaying the first retraction is guarded as a replay (does not hit burst limit).
        let replay = svc
            .retract(
                lifecycle_permit(&access, &graph),
                &BatchRetractOp {
                    target_id: ids[0].clone(),
                    cause: SupersessionCause::Correction,
                    reason: None,
                    session_key: Some("sess-burst".to_owned()),
                    trigger: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            replay.results,
            vec![BatchOpResult::Retracted {
                id: ids[0].clone(),
                replay: true
            }]
        );

        // Retracting the 11th memory exceeds CORRECTION_BURST_LIMIT and fails with RateLimited.
        let burst_err = svc
            .retract(
                lifecycle_permit(&access, &graph),
                &BatchRetractOp::new(&ids[10], SupersessionCause::Correction),
            )
            .await
            .unwrap_err();
        assert_eq!(fault_code(&burst_err), Some(ServiceCode::RateLimited));

        // And the 11th memory remains current because the batch rolled back.
        let mem10 = svc
            .storage
            .get_memory_by_id(&ids[10], Some("default"))
            .await
            .unwrap()
            .unwrap();
        assert!(is_current(&mem10.frontmatter, 1_780_272_000_000.0));
    }
}

