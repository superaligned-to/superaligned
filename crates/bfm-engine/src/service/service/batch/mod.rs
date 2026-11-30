//! Atomic conditional apply batch with validation,
//! idempotency, deterministic dedup/supersession and retraction.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::core::access::{Actor, Lifecycle, Permit, Write};
use crate::core::content_hash::compute_hash;
use crate::core::graph::types::{Edge, Node};
use crate::core::importance::score_importance_in;
use crate::core::ontology::{GraphOntology, METAMODEL_GRAPH, OntologySchema, compile_ontology};
use crate::core::supersession::{
    plan_contradictions, plan_supersession, retraction_patch, supersession_key, supersession_patch,
};
use crate::core::temporal::{LifecycleKind, is_current, is_indexable, lifecycle_of, parse_instant};
use crate::core::types::{MemoryFile, MemoryLink, SupersessionCause};
use crate::core::vocab::EdgeRole;
use crate::core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    sealed_to_memory_write,
};
use crate::store::idempotency::{
    read_fingerprint_payload, record_fingerprint_payload, write_lock_path,
};
use crate::store::port::{MemoryPatch, StorageLike, StoreError};
use crate::store::registry::with_state_lock_result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::service::agent_identity::AgentIdentity;
use crate::service::fault::{Fault, ServiceCode};
use crate::service::provenance::{parse_attribute_patch, parse_links, parse_sources};

use super::ids::memory_id_shape;
use super::write::tag_of;
use super::{MemoryService, WritePolicy};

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

/// A single memory write inside a [`ApplyRequest`].
#[derive(Clone, Debug)]
pub struct BatchWriteOp {
    pub ref_id: Option<String>,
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
            ref_id: None,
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
}

impl BatchRetractOp {
    #[must_use]
    pub fn new(target_id: impl Into<String>, cause: SupersessionCause) -> Self {
        Self {
            target_id: target_id.into(),
            cause,
            reason: None,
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

/// One operation inside an [`ApplyRequest`].
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum BatchOp {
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

/// An atomic batch of conditional operations against one graph/namespace.
#[derive(Clone, Debug, Default)]
pub struct ApplyRequest {
    pub idempotency_key: Option<String>,
    pub session_key: Option<String>,
    pub operations: Vec<BatchOp>,
}

/// Per-operation outcome inside [`ApplyOutcome`].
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

/// Result of executing a [`ApplyRequest`] atomically.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub revision: Option<String>,
    pub idempotent_replay: bool,
    pub results: Vec<BatchOpResult>,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Executes an atomic conditional apply batch in a single transaction
    /// under the namespace advisory lock, returning the new store revision.
    pub async fn apply_batch(
        &self,
        write: Option<Permit<'_, Write>>,
        lifecycle: Option<Permit<'_, Lifecycle>>,
        req: &ApplyRequest,
    ) -> Result<ApplyOutcome, Fault> {
        let (namespace, actor) = resolve_permits(write, lifecycle, req)?;
        if req.operations.is_empty() {
            return Err(Fault::bad_request("operations must not be empty"));
        }

        let policy = self.write_policy();
        validate_batch(req, &policy, &self.vocab, &self.ontology.schema)?;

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
    ) -> Result<ApplyOutcome, Fault> {
        self.apply_batch(
            None,
            Some(p),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchOp::Retract(op.clone())],
            },
        )
        .await
    }

    async fn execute_batch_tx(
        &self,
        req: &ApplyRequest,
        namespace: &str,
        actor: &Actor,
        policy: &WritePolicy,
        fingerprint: Option<&str>,
    ) -> Result<(ApplyOutcome, bool), Fault> {
        if let Some(fp) = fingerprint
            && let Some(raw) = read_fingerprint_payload(&self.data_dir, fp).await?
        {
            if let Ok(mut cached) = serde_json::from_str::<ApplyOutcome>(&raw) {
                cached.idempotent_replay = true;
                return Ok((cached, false));
            }
            return Ok((
                ApplyOutcome {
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
            .any(|op| matches!(op, BatchOp::Write(_) | BatchOp::Retract(_)));
        let has_graph_ops = req.operations.iter().any(|op| {
            matches!(
                op,
                BatchOp::AddNode(_)
                    | BatchOp::SetNode(_)
                    | BatchOp::CloseNode(_)
                    | BatchOp::AddEdge(_)
                    | BatchOp::SetEdge(_)
                    | BatchOp::CloseEdge(_)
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

        let mut live_nodes: BTreeMap<String, String> = BTreeMap::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        if has_graph_ops {
            let ids: Vec<&String> = req
                .operations
                .iter()
                .flat_map(|op| match op {
                    BatchOp::SetNode(n) => vec![&n.id],
                    BatchOp::AddEdge(e) => vec![&e.from, &e.to],
                    BatchOp::SetEdge(e) => vec![&e.from, &e.to],
                    _ => Vec::new(),
                })
                .collect();
            self.load_kinds(&mut live_nodes, &mut seen, &ids).await?;
        }
        let mut ref_map: BTreeMap<String, String> = BTreeMap::new();
        let mut touched_node_kinds: Vec<String> = Vec::new();

        let mut results = Vec::with_capacity(req.operations.len());
        let mut any_changed = false;

        for op in &req.operations {
            match op {
                BatchOp::Write(write_op) => {
                    let res = self
                        .exec_batch_write(
                            write_op,
                            req.session_key.as_deref(),
                            namespace,
                            actor,
                            policy,
                            &mut corpus,
                            &mut by_hash,
                        )
                        .await?;
                    let id = match &res {
                        BatchOpResult::Written { id, .. } => {
                            any_changed = true;
                            live_nodes.insert(id.clone(), write_op.category.clone());
                            Some(id)
                        }
                        BatchOpResult::Deduplicated { kept_id } => Some(kept_id),
                        _ => None,
                    };
                    if let (Some(ref_id), Some(id)) = (&write_op.ref_id, id) {
                        ref_map.insert(ref_id.clone(), id.clone());
                    }
                    results.push(res);
                }
                BatchOp::Retract(retract_op) => {
                    let res = self
                        .exec_batch_retract(retract_op, namespace, &mut corpus, &mut by_hash)
                        .await?;
                    if matches!(res, BatchOpResult::Retracted { replay: false, .. }) {
                        any_changed = true;
                    }
                    results.push(res);
                }
                BatchOp::AddLinks(links_op) => {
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
                BatchOp::UpdateAttributes(attr_op) => {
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
                        .patch_attributes(
                            &attr_op.target_id,
                            &patch,
                            tag_of(attr_op.agent.as_ref()),
                        )
                        .await?;
                    if changed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::AttributesUpdated {
                        id: attr_op.target_id.clone(),
                        changed,
                    });
                }
                BatchOp::AddNode(node_op) => {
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
                BatchOp::SetNode(node_op) => {
                    let resolved_id = resolve_ref(&ref_map, &node_op.id);
                    self.ontology
                        .schema
                        .validate_node(&node_op.kind, &node_op.properties)
                        .map_err(Fault::bad_request)?;
                    self.load_kinds(&mut live_nodes, &mut seen, &[&resolved_id])
                        .await?;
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
                BatchOp::CloseNode(close_op) => {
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
                BatchOp::AddEdge(edge_op) => {
                    let from_id = resolve_ref(&ref_map, &edge_op.from);
                    let to_id = resolve_ref(&ref_map, &edge_op.to);
                    self.load_kinds(&mut live_nodes, &mut seen, &[&from_id, &to_id])
                        .await?;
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
                BatchOp::SetEdge(edge_op) => {
                    let from_id = resolve_ref(&ref_map, &edge_op.from);
                    let to_id = resolve_ref(&ref_map, &edge_op.to);
                    self.load_kinds(&mut live_nodes, &mut seen, &[&from_id, &to_id])
                        .await?;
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
                BatchOp::CloseEdge(close_op) => {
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
            let edges = self.storage.edges_touching(&touched_node_kinds).await?;
            let ends: Vec<&String> = edges.iter().flat_map(|e| [&e.from, &e.to]).collect();
            self.load_kinds(&mut live_nodes, &mut seen, &ends).await?;
            for edge in &edges {
                if let (Some(fk), Some(tk)) = (live_nodes.get(&edge.from), live_nodes.get(&edge.to))
                {
                    self.ontology
                        .schema
                        .validate_edge(&edge.kind, fk, tk, &edge.properties)
                        .map_err(Fault::bad_request)?;
                }
            }
        }

        let outcome = ApplyOutcome {
            revision: None,
            idempotent_replay: false,
            results,
        };
        if let Some(fp) = fingerprint {
            let payload =
                serde_json::to_string(&outcome).map_err(|e| Fault::internal(e.to_string()))?;
            record_fingerprint_payload(&self.data_dir, fp, &payload).await?;
        }

        Ok((outcome, any_changed))
    }

    async fn load_kinds(
        &self,
        live: &mut BTreeMap<String, String>,
        seen: &mut BTreeSet<String>,
        ids: &[&String],
    ) -> Result<(), Fault> {
        let miss: Vec<String> = ids
            .iter()
            .filter(|id| !seen.contains(**id) && !live.contains_key(**id))
            .map(|id| (*id).clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if miss.is_empty() {
            return Ok(());
        }
        live.extend(self.storage.node_kinds(&miss).await?);
        seen.extend(miss);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn exec_batch_write(
        &self,
        op: &BatchWriteOp,
        batch_session: Option<&str>,
        namespace: &str,
        actor: &Actor,
        policy: &WritePolicy,
        corpus: &mut Vec<MemoryFile>,
        by_hash: &mut BTreeMap<String, String>,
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
                        && let Ok(val) = serde_json::to_value(MemoryLink::new(&def.name, target_id))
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
        namespace: &str,
        corpus: &mut Vec<MemoryFile>,
        by_hash: &mut BTreeMap<String, String>,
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
        if target.frontmatter.get("namespace").and_then(Value::as_str) != Some(namespace) {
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

        if !is_current(&target.frontmatter, now_ms) {
            if lifecycle_of(&target.frontmatter).map(|e| e.kind) == Some(LifecycleKind::Retracted) {
                return Ok(BatchOpResult::Retracted {
                    id: op.target_id.clone(),
                    replay: true,
                });
            }
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!("memory {} is not current", op.target_id),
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

        Ok(BatchOpResult::Retracted {
            id: op.target_id.clone(),
            replay: false,
        })
    }
}

fn resolve_permits(
    write: Option<Permit<'_, Write>>,
    lifecycle: Option<Permit<'_, Lifecycle>>,
    req: &ApplyRequest,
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
            BatchOp::Write(w) => {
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
            BatchOp::AddLinks(_)
            | BatchOp::UpdateAttributes(_)
            | BatchOp::AddNode(_)
            | BatchOp::SetNode(_)
            | BatchOp::CloseNode(_)
            | BatchOp::AddEdge(_)
            | BatchOp::SetEdge(_)
            | BatchOp::CloseEdge(_) => {
                if write.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "write scope required",
                    ));
                }
            }
            BatchOp::Retract(_) => {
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

fn resolve_ref(ref_map: &BTreeMap<String, String>, id: &str) -> String {
    ref_map.get(id).cloned().unwrap_or_else(|| id.to_owned())
}

fn stamp_provenance(binding: &GraphOntology, actor: &Actor, provenance: &mut Map<String, Value>) {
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

fn validate_batch(
    req: &ApplyRequest,
    policy: &WritePolicy,
    vocab: &crate::core::vocab::Vocabulary,
    schema: &OntologySchema,
) -> Result<(), Fault> {
    for op in &req.operations {
        match op {
            BatchOp::Write(w) => {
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
                        || w.structured_attributes.as_ref().is_none_or(Vec::is_empty))
                {
                    return Err(Fault::bad_request(
                        "supersede-by-key requires entityRef and structuredAttributes",
                    ));
                }
                if let Some(links) = &w.links {
                    let _ = parse_links(links, vocab)?;
                }
            }
            BatchOp::Retract(r) => {
                if !memory_id_shape(&r.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                if r.cause == SupersessionCause::Dependency {
                    return Err(Fault::bad_request("retraction cause cannot be dependency"));
                }
            }
            BatchOp::AddLinks(l) => {
                if !memory_id_shape(&l.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                let _ = parse_links(&l.links, vocab)?;
            }
            BatchOp::UpdateAttributes(a) => {
                if !memory_id_shape(&a.target_id) {
                    return Err(Fault::bad_request("target_id must match mem-<hex>"));
                }
                let _ = parse_attribute_patch(&a.patch)?;
            }
            BatchOp::AddNode(n) => {
                schema
                    .validate_node(&n.kind, &n.properties)
                    .map_err(Fault::bad_request)?;
            }
            BatchOp::SetNode(n) => {
                if n.id.trim().is_empty() {
                    return Err(Fault::bad_request("node id must not be empty"));
                }
                schema
                    .validate_node(&n.kind, &n.properties)
                    .map_err(Fault::bad_request)?;
            }
            BatchOp::CloseNode(c) => {
                if c.id.trim().is_empty() {
                    return Err(Fault::bad_request("node id must not be empty"));
                }
            }
            BatchOp::AddEdge(e) => {
                if e.from.trim().is_empty() || e.to.trim().is_empty() {
                    return Err(Fault::bad_request("edge endpoints must not be empty"));
                }
            }
            BatchOp::SetEdge(e) => {
                if e.id.trim().is_empty() || e.from.trim().is_empty() || e.to.trim().is_empty() {
                    return Err(Fault::bad_request(
                        "edge id and endpoints must not be empty",
                    ));
                }
            }
            BatchOp::CloseEdge(c) => {
                if c.id.trim().is_empty() {
                    return Err(Fault::bad_request("edge id must not be empty"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
