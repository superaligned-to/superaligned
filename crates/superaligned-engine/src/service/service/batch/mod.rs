use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use crate::core::access::{Actor, Lifecycle, Permit, Write};
use crate::core::brief::is_task_brief;
use crate::core::content_hash::{compute_hash, sha256_hex};
use crate::core::entity_alias::normalize_entity;
use crate::core::entity_type::{classify_entity_subtype_in, normalize_entity_name_for_type};
use crate::core::graph::types::{Edge, Node, SUPERSEDES};
use crate::core::importance::score_importance_in;
use crate::core::ontology::{
    CompositeSchema, FoldOp, GraphOntology, METAMODEL_GRAPH, MutationTrigger, OntologySchema,
    SignalSpec, compile_ontology,
};
use crate::core::rank::canonical_workspace;
use crate::core::supersession::{
    SINGLE_VALUE, has_standing_to_replace, plan_contradictions, plan_explicit_replacement,
    plan_supersession, retraction_patch, space_tags, spaces_of, supersession_key,
    supersession_patch,
};
use crate::core::telemetry;
use crate::core::telemetry::otlp::{AttrValue, SpanKind};
use crate::core::temporal::{
    LifecycleKind, is_current, is_indexable, is_interval_valid_as_of, iso_instant, lifecycle_of,
    parse_instant,
};
use crate::core::types::{
    MemoryFile, MemoryFrontmatter, MemoryLink, MemoryOrigin, MemoryStatus, SupersessionCause,
};
use crate::core::vocab::EdgeRole;
use crate::core::write_envelope::{
    EnvelopeContext, MemoryWriteInput, TASK_TTL_MS, compose_memory_envelope_in, has_task_tag,
    sealed_to_memory_write,
};
use crate::store::port::{BatchReads, LockedWork, MemoryPatch, StorageLike, StoreError};
use crate::store::postgres::{DERIVED, fresh_id};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::service::fault::{Fault, ServiceCode};
use crate::service::provenance::{parse_attribute_patch, parse_links_with_refs, parse_sources};

use super::ids::memory_id_shape;
use super::playbooks::{fold_inc_props, node_label, upsert_key};
use super::rules::{CapturedMutation, close_rule_edge_types};
use super::{MemoryService, WritePolicy};
use corpus::{Corpus, same_opt_instant};

pub const MAX_BATCH_OPS: usize = 2_000;
pub const MAX_DEDUP_FIELDS: usize = 16;
pub const MAX_DEDUP_FIELD_NAME_LEN: usize = 128;

const OUTCOME_PROPS: [&str; 4] = [
    "success_count",
    "failure_count",
    "last_verified_at",
    "last_agent",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WriteCondition {
    #[default]
    Always,
    IfAbsentByHash,
    SupersedeByKey {
        cause: Option<SupersessionCause>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NodeCondition {
    #[default]
    Always,
    IfAbsentByName,
    IfAbsentByFields {
        fields: Vec<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EdgeCondition {
    #[default]
    Always,
    IfAbsent,
}

#[derive(Clone, Debug)]
pub struct BatchWriteOp {
    pub ref_id: Option<String>,
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub session_key: Option<String>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub structured_attribute_bools: Vec<(String, bool)>,
    pub tags: Option<Vec<String>>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub observed_at: Option<String>,
    pub recorded_at: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub confidence: Option<f64>,
    pub pinned: Option<bool>,
    pub agent: Option<String>,
    pub workspace: Option<String>,
    pub document_ref: Option<String>,
    pub chunk_hash: Option<String>,
    pub sources: Option<Value>,
    pub links: Option<Value>,
    pub relations: Vec<(String, String)>,
    pub condition: WriteCondition,
    pub origin: Option<MemoryOrigin>,
    pub status: Option<MemoryStatus>,
    pub scope: Option<String>,
    pub corroborations: Option<Vec<String>>,
    pub derived_from: Option<Vec<String>>,
    pub consolidated: bool,
    pub supersedes: Vec<String>,
    pub supersession_cause: Option<SupersessionCause>,
    pub retraction_reason: Option<String>,
    pub provenance: Map<String, Value>,
    pub extra_properties: Map<String, Value>,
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
            structured_attribute_bools: Vec::new(),
            tags: None,
            valid_at: None,
            invalid_at: None,
            observed_at: None,
            recorded_at: None,
            created_at: None,
            updated_at: None,
            confidence: None,
            pinned: None,
            agent: None,
            workspace: None,
            document_ref: None,
            chunk_hash: None,
            sources: None,
            links: None,
            relations: Vec::new(),
            condition: WriteCondition::Always,
            origin: None,
            status: None,
            scope: None,
            corroborations: None,
            derived_from: None,
            consolidated: false,
            supersedes: Vec::new(),
            supersession_cause: None,
            retraction_reason: None,
            provenance: Map::new(),
            extra_properties: Map::new(),
        }
    }
}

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

#[derive(Clone, Debug)]
pub struct BatchAddLinksOp {
    pub target_id: String,
    pub links: Value,
}

#[derive(Clone, Debug)]
pub struct BatchUpdateAttributesOp {
    pub target_id: String,
    pub patch: Value,
}

#[derive(Clone, Debug, Default)]
pub struct BatchAddNodeOp {
    pub ref_id: Option<String>,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
    pub condition: NodeCondition,
}

#[derive(Clone, Debug, Default)]
pub struct BatchSetNodeOp {
    pub id: String,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

#[derive(Clone, Debug)]
pub struct BatchCloseNodeOp {
    pub id: String,
}

#[derive(Clone, Debug, Default)]
pub struct BatchAddEdgeOp {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
    pub condition: EdgeCondition,
}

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

#[derive(Clone, Debug)]
pub struct BatchCloseEdgeOp {
    pub id: String,
}

#[derive(Clone, Debug, Default)]
pub struct BatchUpdateLifecycleOp {
    pub target_id: String,
    pub status: Option<MemoryStatus>,
    pub origin: Option<MemoryOrigin>,
    pub corroborate_session: Option<String>,
    pub confirm: bool,
    pub pinned: Option<bool>,
    pub superseded_by: Option<String>,
    pub invalid_at: Option<String>,
    pub cause: Option<SupersessionCause>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "BatchWriteOp is stored inline in the public BatchOp enum"
)]
pub enum BatchOp {
    Write(BatchWriteOp),
    Retract(BatchRetractOp),
    AddLinks(BatchAddLinksOp),
    UpdateAttributes(BatchUpdateAttributesOp),
    UpdateLifecycle(BatchUpdateLifecycleOp),
    AddNode(BatchAddNodeOp),
    SetNode(BatchSetNodeOp),
    CloseNode(BatchCloseNodeOp),
    AddEdge(BatchAddEdgeOp),
    SetEdge(BatchSetEdgeOp),
    CloseEdge(BatchCloseEdgeOp),
}

impl BatchOp {
    const fn metric_name(&self) -> &'static str {
        match self {
            Self::Write(_) => "write",
            Self::Retract(_) => "retract",
            Self::AddLinks(_) => "add_links",
            Self::UpdateAttributes(_) => "update_attributes",
            Self::UpdateLifecycle(_) => "update_lifecycle",
            Self::AddNode(_) => "add_node",
            Self::SetNode(_) => "set_node",
            Self::CloseNode(_) => "close_node",
            Self::AddEdge(_) => "add_edge",
            Self::SetEdge(_) => "set_edge",
            Self::CloseEdge(_) => "close_edge",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ApplyRequest {
    pub idempotency_key: Option<String>,
    pub session_key: Option<String>,
    pub agent: Option<String>,
    pub operations: Vec<BatchOp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BatchOpResult {
    Written {
        id: String,
        superseded_ids: Vec<String>,
    },
    Deduplicated {
        kept_id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        superseded_ids: Vec<String>,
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
    LifecycleUpdated {
        id: String,
        status: String,
        corroborations: usize,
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
    Rejected {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub revision: Option<String>,
    pub idempotent_replay: bool,
    pub results: Vec<BatchOpResult>,
}

#[derive(Serialize, Deserialize)]
struct StoredOutcome {
    #[serde(flatten)]
    outcome: ApplyOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_hash: Option<String>,
}

#[derive(Clone, Copy)]
struct ReplayKey<'a> {
    fingerprint: &'a str,
    request_hash: Option<&'a str>,
}

impl ReplayKey<'_> {
    fn payload(&self, outcome: &ApplyOutcome) -> Result<String, serde_json::Error> {
        serde_json::to_string(&StoredOutcome {
            outcome: outcome.clone(),
            request_hash: self.request_hash.map(str::to_owned),
        })
    }
}

fn batch_fingerprint(namespace: &str, key: &str) -> String {
    format!("{namespace}\u{0}batch\u{0}{key}")
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn apply_batch(
        &self,
        write: Option<Permit<'_, Write>>,
        lifecycle: Option<Permit<'_, Lifecycle>>,
        req: &ApplyRequest,
    ) -> Result<ApplyOutcome, Fault> {
        self.apply_request(write, lifecycle, req, None).await
    }

    pub async fn answered(
        &self,
        write: Permit<'_, Write>,
        key: &str,
        request_hash: &str,
    ) -> Result<Option<ApplyOutcome>, Fault> {
        self.check_graph(write)?;
        self.stored_outcome(ReplayKey {
            fingerprint: &batch_fingerprint(write.graph().as_str(), key.trim()),
            request_hash: Some(request_hash),
        })
        .await
    }

    pub async fn apply_request(
        &self,
        write: Option<Permit<'_, Write>>,
        lifecycle: Option<Permit<'_, Lifecycle>>,
        req: &ApplyRequest,
        request_hash: Option<&str>,
    ) -> Result<ApplyOutcome, Fault> {
        if let Some(w) = write {
            self.check_graph(w)?;
        }
        if let Some(l) = lifecycle {
            self.check_graph(l)?;
        }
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
            .map(|k| batch_fingerprint(&namespace, k));
        let replay_key = fingerprint.as_deref().map(|fingerprint| ReplayKey {
            fingerprint,
            request_hash,
        });

        let lock = format!("write:{}", sha256_hex(&namespace));
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);
        let op_names: Vec<&'static str> = req.operations.iter().map(BatchOp::metric_name).collect();
        let run = || -> LockedWork<'_, (ApplyOutcome, bool)> {
            Box::pin(async {
                if let Ok(mut guard) = held_fault.lock() {
                    *guard = None;
                }
                match self
                    .execute_batch_tx(req, &namespace, &actor, &policy, replay_key)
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
        };

        let tx_outcome = telemetry::in_span_with_outcome(
            "memory.apply_batch",
            SpanKind::Internal,
            vec![
                (
                    "superaligned.graph".to_owned(),
                    AttrValue::Str(self.graph().as_str().to_owned()),
                ),
                (
                    "superaligned.batch.op_count".to_owned(),
                    AttrValue::Int(req.operations.len() as i64),
                ),
            ],
            |(outcome, _)| {
                vec![
                    (
                        "superaligned.batch.idempotent_replay".to_owned(),
                        AttrValue::Bool(outcome.idempotent_replay),
                    ),
                    (
                        "superaligned.batch.result_count".to_owned(),
                        AttrValue::Int(outcome.results.len() as i64),
                    ),
                ]
            },
            async {
                match self.storage.with_batch(&lock, run()).await? {
                    Some(pair) => Ok(pair),
                    None => self.storage.with_lock(&lock, run()).await,
                }
            },
        )
        .await;

        let (mut outcome, changed) = match tx_outcome {
            Ok(pair) => {
                for op in &op_names {
                    telemetry::record_batch_op(op, "ok");
                }
                pair
            }
            Err(store_err) => {
                for op in &op_names {
                    telemetry::record_batch_op(op, "error");
                }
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

        if let Some(key) = &replay_key
            && let Ok(payload) = key.payload(&outcome)
        {
            let _ = self.storage.idem_put(key.fingerprint, &payload).await;
        }

        if changed {
            self.reindex(&namespace);
        }

        Ok(outcome)
    }

    async fn stored_outcome(&self, key: ReplayKey<'_>) -> Result<Option<ApplyOutcome>, Fault> {
        let Some(raw) = self.storage.idem_get(key.fingerprint).await? else {
            return Ok(None);
        };
        let Ok(stored) = serde_json::from_str::<StoredOutcome>(&raw) else {
            return Ok(Some(ApplyOutcome {
                revision: self.storage.memory_revision().await?,
                idempotent_replay: true,
                results: Vec::new(),
            }));
        };
        if let (Some(held), Some(sent)) = (stored.request_hash.as_deref(), key.request_hash)
            && held != sent
        {
            return Err(Fault::service(
                ServiceCode::Conflict,
                "idempotency_key was already used with a different request body; use a new idempotency_key, or update the superaligned CLI if it chose the key",
            ));
        }
        let mut cached = stored.outcome;
        cached.idempotent_replay = true;
        Ok(Some(cached))
    }

    async fn execute_batch_tx(
        &self,
        req: &ApplyRequest,
        namespace: &str,
        actor: &Actor,
        policy: &WritePolicy,
        replay_key: Option<ReplayKey<'_>>,
    ) -> Result<(ApplyOutcome, bool), Fault> {
        if let Some(key) = replay_key
            && let Some(stored) = self.stored_outcome(key).await?
        {
            return Ok((stored, false));
        }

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

        self.storage
            .prefetch(&batch_reads(&req.operations, namespace))
            .await?;
        let mut cache = BatchLookupCache::default();
        cache
            .load_edges(&*self.storage, &absent_edges(&req.operations))
            .await?;
        let now_iso = self.now();
        let now_ms = parse_instant(&now_iso).unwrap_or(f64::NAN);
        let mut corpus = Corpus::new(namespace, now_ms);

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
        let mut rejected_refs: HashSet<String> = HashSet::new();
        let mut touched_node_kinds: Vec<String> = Vec::new();
        let composite_spec = self.ontology.schema.composite_spec();
        let reactive_rules = self.ontology.schema.rules();
        let has_rules = !reactive_rules.is_empty();
        let has_edge_added_rule = reactive_rules
            .iter()
            .any(|r| r.on.contains(&MutationTrigger::EdgeAdded));
        let close_edge_types = close_rule_edge_types(reactive_rules);
        let mut pre_captured_by_dst: HashMap<String, Vec<Edge>> = HashMap::new();
        let mut captured_mutations: Vec<CapturedMutation> = Vec::new();
        let mut closed_ids: HashSet<String> = HashSet::new();

        let mut results = Vec::with_capacity(req.operations.len());
        let mut any_changed = false;

        for op in &req.operations {
            match op {
                BatchOp::Write(write_op) => {
                    let (res, changed) = self
                        .exec_batch_write(
                            write_op,
                            req.session_key.as_deref(),
                            req.agent.as_deref(),
                            &ref_map,
                            &rejected_refs,
                            namespace,
                            actor,
                            policy,
                            &mut corpus,
                        )
                        .await?;
                    any_changed |= changed;
                    if has_rules
                        && let BatchOpResult::Written { superseded_ids, .. }
                        | BatchOpResult::Deduplicated { superseded_ids, .. } = &res
                    {
                        for sup_id in superseded_ids {
                            captured_mutations.push(CapturedMutation {
                                trigger: MutationTrigger::NodeSuperseded,
                                node_id: sup_id.clone(),
                                label: None,
                            });
                        }
                    }
                    let id = match &res {
                        BatchOpResult::Written { id, .. } => {
                            live_nodes.insert(id.clone(), write_op.category.clone());
                            if write_op.links.is_some() {
                                cache.invalidate_edges_from(id);
                            }
                            Some(id)
                        }
                        BatchOpResult::Deduplicated { kept_id, .. } => {
                            if let Some(cat) = corpus.category_of(kept_id) {
                                live_nodes.insert(kept_id.clone(), cat.to_owned());
                            }
                            Some(kept_id)
                        }
                        BatchOpResult::Rejected { .. } => {
                            if let Some(ref_id) = &write_op.ref_id {
                                let bare = bare_ref(ref_id);
                                if !bare.is_empty() {
                                    rejected_refs.insert(bare.to_owned());
                                }
                            }
                            None
                        }
                        _ => None,
                    };
                    if let (Some(ref_id), Some(id)) = (&write_op.ref_id, id) {
                        let bare = bare_ref(ref_id);
                        if !bare.is_empty() {
                            rejected_refs.remove(bare);
                            ref_map.insert(bare.to_owned(), id.clone());
                        }
                    }
                    results.push(res);
                }
                BatchOp::Retract(retract_op) => {
                    if is_rejected_ref(&rejected_refs, &retract_op.target_id) {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let res = self
                        .exec_batch_retract(retract_op, &ref_map, namespace, &mut corpus)
                        .await?;
                    if let BatchOpResult::Retracted { id, replay: false } = &res {
                        any_changed = true;
                        if has_rules {
                            captured_mutations.push(CapturedMutation {
                                trigger: MutationTrigger::NodeRetracted,
                                node_id: id.clone(),
                                label: None,
                            });
                        }
                    }
                    results.push(res);
                }
                BatchOp::UpdateLifecycle(lc_op) => {
                    if is_rejected_ref(&rejected_refs, &lc_op.target_id)
                        || lc_op
                            .superseded_by
                            .as_deref()
                            .is_some_and(|id| is_rejected_ref(&rejected_refs, id))
                    {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let res = self
                        .exec_batch_update_lifecycle(lc_op, &ref_map, namespace, &mut corpus)
                        .await?;
                    if let BatchOpResult::LifecycleUpdated {
                        id,
                        status,
                        changed: true,
                        ..
                    } = &res
                    {
                        any_changed = true;
                        if has_rules && lc_op.status.is_some() {
                            let trig = match status.as_str() {
                                "superseded" => Some(MutationTrigger::NodeSuperseded),
                                "archived" | "forgotten" | "retired" => {
                                    Some(MutationTrigger::NodeRetracted)
                                }
                                _ => None,
                            };
                            if let Some(trigger) = trig {
                                captured_mutations.push(CapturedMutation {
                                    trigger,
                                    node_id: id.clone(),
                                    label: None,
                                });
                            }
                        }
                    }
                    results.push(res);
                }
                BatchOp::AddLinks(links_op) => {
                    if is_rejected_ref(&rejected_refs, &links_op.target_id) {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let target_id = resolve_ref(&ref_map, &links_op.target_id);
                    let target = self
                        .storage
                        .get_memory_for_update(&target_id, Some(namespace))
                        .await?;
                    if target
                        .as_ref()
                        .and_then(|f| f.frontmatter.get("namespace").and_then(Value::as_str))
                        != Some(namespace)
                    {
                        return Err(Fault::not_found(format!("no such memory: {target_id}")));
                    }
                    let known_refs: BTreeSet<&str> = ref_map
                        .keys()
                        .chain(rejected_refs.iter())
                        .map(String::as_str)
                        .collect();
                    let parsed =
                        parse_links_with_refs(&links_op.links, &self.vocab, Some(&known_refs))?;
                    let mut parsed: Vec<MemoryLink> = parsed
                        .into_iter()
                        .filter(|l| !is_rejected_ref(&rejected_refs, &l.target_id))
                        .collect();
                    for link in &mut parsed {
                        link.target_id = resolve_ref(&ref_map, &link.target_id);
                    }
                    if parsed.is_empty() {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    for (i, link) in parsed.iter().enumerate() {
                        if link.target_id == target_id {
                            return Err(Fault::bad_request(format!(
                                "links[{i}].targetId names the memory itself"
                            )));
                        }
                        self.link_target(i, link, namespace).await?;
                    }
                    let (at, _) = corpus.stamp(self.now(), 0.0);
                    let (_, changed) = self.append_links(&target_id, &parsed, &at).await?;
                    if changed {
                        cache.invalidate_edges_from(&target_id);
                        any_changed = true;
                    }
                    results.push(BatchOpResult::LinksAdded {
                        id: target_id,
                        changed,
                    });
                }
                BatchOp::UpdateAttributes(attr_op) => {
                    if is_rejected_ref(&rejected_refs, &attr_op.target_id) {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let target_id = resolve_ref(&ref_map, &attr_op.target_id);
                    let target = self
                        .storage
                        .get_memory_for_update(&target_id, Some(namespace))
                        .await?;
                    if target
                        .as_ref()
                        .and_then(|f| f.frontmatter.get("namespace").and_then(Value::as_str))
                        != Some(namespace)
                    {
                        return Err(Fault::not_found(format!("no such memory: {target_id}")));
                    }
                    let patch = parse_attribute_patch(&attr_op.patch)?;
                    if let Some(f) = &target {
                        corpus.pin(f);
                    }
                    let (at, _) = corpus.stamp(self.now(), 0.0);
                    let (_, changed) = self.patch_attributes(&target_id, &patch, &at).await?;
                    if changed {
                        any_changed = true;
                    }
                    results.push(BatchOpResult::AttributesUpdated {
                        id: target_id,
                        changed,
                    });
                }
                BatchOp::AddNode(node_op) => {
                    let mut properties = normalize_entity_properties(
                        &self.ontology.vocab,
                        &node_op.kind,
                        &node_op.properties,
                    );
                    let is_composite_root = composite_spec
                        .as_ref()
                        .is_some_and(|spec| spec.is_root_type(&node_op.kind));
                    let is_channel_root = self
                        .ontology
                        .schema
                        .channels()
                        .iter()
                        .any(|c| c.root_types.iter().any(|t| t == &node_op.kind));
                    if is_composite_root
                        && !properties.contains_key("last_agent")
                        && let Some(agent) = req
                            .agent
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        properties.insert("last_agent".to_owned(), Value::String(agent.to_owned()));
                    }
                    self.ontology
                        .schema
                        .validate_node(&node_op.kind, &properties)
                        .map_err(Fault::bad_request)?;
                    let valid_at = canonical_opt_instant(node_op.valid_at.as_deref());
                    let invalid_at = canonical_opt_instant(node_op.invalid_at.as_deref());
                    let dedup_target = match &node_op.condition {
                        NodeCondition::Always => None,
                        NodeCondition::IfAbsentByName => {
                            self.find_existing_node_by_name(
                                &mut cache,
                                &node_op.kind,
                                &properties,
                                valid_at.as_deref(),
                                invalid_at.as_deref(),
                            )
                            .await?
                        }
                        NodeCondition::IfAbsentByFields { fields } => {
                            self.find_existing_node_by_fields(
                                &mut cache,
                                &node_op.kind,
                                &properties,
                                fields,
                            )
                            .await?
                        }
                    };
                    if let Some(existing) = dedup_target {
                        let kept_id = existing.id.clone();
                        live_nodes.insert(kept_id.clone(), existing.kind);
                        if let Some(ref_id) = &node_op.ref_id {
                            let bare = bare_ref(ref_id);
                            if !bare.is_empty() {
                                rejected_refs.remove(bare);
                                ref_map.insert(bare.to_owned(), kept_id.clone());
                            }
                        }
                        results.push(BatchOpResult::Deduplicated {
                            kept_id,
                            superseded_ids: Vec::new(),
                        });
                        continue;
                    }
                    let mut provenance = node_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let upsert_target = if is_composite_root {
                        self.find_cached_upsert_target(&mut cache, &node_op.kind, &properties)
                            .await?
                    } else {
                        None
                    };
                    if let Some(existing) = upsert_target {
                        let counters = fold_inc_props(self.ontology.schema.signals());
                        let mut merged = existing.properties.clone();
                        for (k, v) in properties {
                            if !(counters.contains(&k) && merged.contains_key(&k)) {
                                merged.insert(k, v);
                            }
                        }
                        let mut merged_prov = existing.provenance.clone();
                        for (k, v) in provenance {
                            if k != "created_at" {
                                merged_prov.insert(k, v);
                            }
                        }
                        stamp_provenance(&self.ontology_binding, actor, &mut merged_prov);
                        merged_prov.insert("updated_at".to_owned(), Value::String(now_iso.clone()));
                        if let Some(spec) = &composite_spec
                            && attaches_entry(req, spec, node_op.ref_id.as_deref())
                        {
                            for sid in self.exclusive_playbook_steps(spec, &existing.id).await? {
                                if self.storage.close_node(&sid).await? {
                                    live_nodes.remove(&sid);
                                    cache.on_node_closed(&sid);
                                    closed_ids.insert(sid);
                                }
                            }
                        }
                        let id = existing.id.clone();
                        let prev_kind = existing.kind.clone();
                        let updated_node = Node {
                            kind: node_op.kind.clone(),
                            properties: merged,
                            provenance: merged_prov,
                            ..existing
                        };
                        self.storage.set_node(&updated_node).await?;
                        cache.on_node_updated(Some(&prev_kind), &updated_node);
                        live_nodes.insert(id.clone(), node_op.kind.clone());
                        if let Some(ref_id) = &node_op.ref_id {
                            let bare = bare_ref(ref_id);
                            if !bare.is_empty() {
                                rejected_refs.remove(bare);
                                ref_map.insert(bare.to_owned(), id.clone());
                            }
                        }
                        any_changed = true;
                        results.push(BatchOpResult::NodeAdded {
                            id,
                            ref_id: node_op.ref_id.clone(),
                        });
                        continue;
                    }
                    if is_composite_root || is_channel_root {
                        provenance
                            .entry("created_at".to_owned())
                            .or_insert_with(|| Value::String(now_iso.clone()));
                        provenance
                            .entry("updated_at".to_owned())
                            .or_insert_with(|| Value::String(now_iso.clone()));
                        if let Some(agent) = req
                            .agent
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            provenance
                                .entry("agent".to_owned())
                                .or_insert_with(|| Value::String(agent.to_owned()));
                        }
                    }
                    let added = self
                        .storage
                        .add_node(Node {
                            id: String::new(),
                            kind: node_op.kind.clone(),
                            properties,
                            content: None,
                            valid_at,
                            invalid_at,
                            provenance,
                        })
                        .await?;
                    cache.on_node_added(&added);
                    live_nodes.insert(added.id.clone(), added.kind.clone());
                    if let Some(ref_id) = &node_op.ref_id {
                        let bare = bare_ref(ref_id);
                        if !bare.is_empty() {
                            rejected_refs.remove(bare);
                            ref_map.insert(bare.to_owned(), added.id.clone());
                        }
                    }
                    any_changed = true;
                    results.push(BatchOpResult::NodeAdded {
                        id: added.id,
                        ref_id: node_op.ref_id.clone(),
                    });
                }
                BatchOp::SetNode(node_op) => {
                    if is_rejected_ref(&rejected_refs, &node_op.id) {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let resolved_id = resolve_ref(&ref_map, &node_op.id);
                    if has_memory_ops {
                        corpus.pin_id(&*self.storage, &resolved_id).await?;
                    }
                    let mut properties = normalize_entity_properties(
                        &self.ontology.vocab,
                        &node_op.kind,
                        &node_op.properties,
                    );
                    self.ontology
                        .schema
                        .validate_node(&node_op.kind, &properties)
                        .map_err(Fault::bad_request)?;
                    self.load_kinds(&mut live_nodes, &mut seen, &[&resolved_id])
                        .await?;
                    let left_out = left_out_outcomes(
                        self.ontology.schema.signals(),
                        &node_op.kind,
                        &properties,
                    );
                    if !left_out.is_empty()
                        && let Some(held) = self.storage.node_by_id(&resolved_id, None).await?
                    {
                        for prop in left_out {
                            if let Some(val) = held.properties.get(prop) {
                                properties.insert(prop.to_owned(), val.clone());
                            }
                        }
                    }
                    let mut provenance = node_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    if composite_spec
                        .as_ref()
                        .is_some_and(|spec| spec.is_root_type(&node_op.kind))
                        || self
                            .ontology
                            .schema
                            .channels()
                            .iter()
                            .any(|c| c.root_types.iter().any(|t| t == &node_op.kind))
                    {
                        provenance
                            .entry("updated_at".to_owned())
                            .or_insert_with(|| Value::String(now_iso.clone()));
                    }
                    let prev_kind = live_nodes.get(&resolved_id).cloned();
                    let updated_node = Node {
                        id: resolved_id.clone(),
                        kind: node_op.kind.clone(),
                        properties,
                        content: None,
                        valid_at: canonical_opt_instant(node_op.valid_at.as_deref()),
                        invalid_at: canonical_opt_instant(node_op.invalid_at.as_deref()),
                        provenance,
                    };
                    let changed = self.storage.set_node(&updated_node).await?;
                    if changed {
                        cache.on_node_updated(prev_kind.as_deref(), &updated_node);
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
                    if is_rejected_ref(&rejected_refs, &close_op.id) {
                        results.push(task_brief_rejected());
                        continue;
                    }
                    let resolved_id = resolve_ref(&ref_map, &close_op.id);
                    if has_memory_ops {
                        corpus.pin_id(&*self.storage, &resolved_id).await?;
                    }
                    let pre_close = if !close_edge_types.is_empty() {
                        let incoming = self
                            .storage
                            .edges_to_types(std::slice::from_ref(&resolved_id), &close_edge_types)
                            .await?;
                        let label = if incoming.is_empty() {
                            None
                        } else {
                            self.storage
                                .node_by_id(&resolved_id, None)
                                .await?
                                .map(|n| node_label(&n))
                        };
                        Some((incoming, label))
                    } else {
                        None
                    };
                    let closed = self.storage.close_node(&resolved_id).await?;
                    if closed {
                        live_nodes.remove(&resolved_id);
                        cache.on_node_closed(&resolved_id);
                        closed_ids.insert(resolved_id.clone());
                        if let Some((incoming, label)) = pre_close {
                            if !incoming.is_empty() {
                                pre_captured_by_dst
                                    .entry(resolved_id.clone())
                                    .or_default()
                                    .extend(incoming);
                            }
                            captured_mutations.push(CapturedMutation {
                                trigger: MutationTrigger::NodeClosed,
                                node_id: resolved_id.clone(),
                                label,
                            });
                        }
                        any_changed = true;
                    }
                    results.push(BatchOpResult::NodeClosed {
                        id: resolved_id,
                        closed,
                    });
                }
                BatchOp::AddEdge(edge_op) => {
                    if is_rejected_ref(&rejected_refs, &edge_op.from)
                        || is_rejected_ref(&rejected_refs, &edge_op.to)
                    {
                        results.push(task_brief_rejected());
                        continue;
                    }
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
                    let valid_at = canonical_opt_instant(edge_op.valid_at.as_deref());
                    let invalid_at = canonical_opt_instant(edge_op.invalid_at.as_deref());
                    if edge_op.condition == EdgeCondition::IfAbsent {
                        let existing = cache
                            .edges_of(&*self.storage, &from_id, &edge_op.kind)
                            .await?
                            .iter()
                            .filter(|e| {
                                !e.provenance.contains_key(DERIVED)
                                    && e.to == to_id
                                    && e.properties == edge_op.properties
                                    && same_opt_instant(e.valid_at.as_deref(), valid_at.as_deref())
                                    && same_opt_instant(
                                        e.invalid_at.as_deref(),
                                        invalid_at.as_deref(),
                                    )
                            })
                            .min_by(|a, b| a.id.cmp(&b.id))
                            .map(|e| e.id.clone());
                        if let Some(kept_id) = existing {
                            results.push(BatchOpResult::Deduplicated {
                                kept_id,
                                superseded_ids: Vec::new(),
                            });
                            continue;
                        }
                    }
                    let mut provenance = edge_op.provenance.clone();
                    stamp_provenance(&self.ontology_binding, actor, &mut provenance);
                    let is_supersedes = edge_op.kind == SUPERSEDES;
                    let target_for_rule = to_id.clone();
                    let added = self
                        .storage
                        .add_edge(Edge {
                            id: String::new(),
                            kind: edge_op.kind.clone(),
                            from: from_id,
                            to: to_id,
                            properties: edge_op.properties.clone(),
                            valid_at,
                            invalid_at,
                            provenance,
                        })
                        .await?;
                    cache.on_edge_added(&added);
                    if has_rules && is_supersedes {
                        captured_mutations.push(CapturedMutation {
                            trigger: MutationTrigger::NodeSuperseded,
                            node_id: target_for_rule.clone(),
                            label: None,
                        });
                    }
                    if has_edge_added_rule {
                        captured_mutations.push(CapturedMutation {
                            trigger: MutationTrigger::EdgeAdded,
                            node_id: target_for_rule,
                            label: None,
                        });
                    }
                    any_changed = true;
                    results.push(BatchOpResult::EdgeAdded { id: added.id });
                }
                BatchOp::SetEdge(edge_op) => {
                    if is_rejected_ref(&rejected_refs, &edge_op.from)
                        || is_rejected_ref(&rejected_refs, &edge_op.to)
                    {
                        results.push(task_brief_rejected());
                        continue;
                    }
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
                    let updated_edge = Edge {
                        id: edge_op.id.clone(),
                        kind: edge_op.kind.clone(),
                        from: from_id,
                        to: to_id,
                        properties: edge_op.properties.clone(),
                        valid_at: canonical_opt_instant(edge_op.valid_at.as_deref()),
                        invalid_at: canonical_opt_instant(edge_op.invalid_at.as_deref()),
                        provenance,
                    };
                    let changed = self.storage.set_edge(&updated_edge).await?;
                    if changed {
                        cache.on_edge_updated(&updated_edge);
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
                        cache.on_edge_closed(&close_op.id);
                        any_changed = true;
                    }
                    results.push(BatchOpResult::EdgeClosed {
                        id: close_op.id.clone(),
                        closed,
                    });
                }
            }
        }

        if has_rules && !captured_mutations.is_empty() {
            let updated_by_rules = self
                .execute_reactive_rules_tx(
                    reactive_rules,
                    &captured_mutations,
                    &pre_captured_by_dst,
                    &closed_ids,
                    &now_iso,
                )
                .await?;
            if updated_by_rules > 0 {
                any_changed = true;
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
        if let Some(key) = replay_key {
            let payload = key
                .payload(&outcome)
                .map_err(|e| Fault::internal(e.to_string()))?;
            self.storage.idem_put(key.fingerprint, &payload).await?;
        }
        self.wait_past(corpus.last_ms(), req.operations.len())
            .await?;

        Ok((outcome, any_changed))
    }

    async fn wait_past(&self, last_ms: f64, ops: usize) -> Result<(), Fault> {
        if last_ms > (self.clock.wall_ms)() {
            self.storage.flush_batch().await?;
            let ahead_ms = last_ms + 1.0 - (self.clock.wall_ms)();
            if ahead_ms > 0.0 {
                let wait = Duration::from_secs_f64(ahead_ms / 1000.0);
                tokio::time::sleep(wait.min(Duration::from_millis(ops as u64))).await;
            }
        }
        Ok(())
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

    #[expect(
        clippy::too_many_arguments,
        reason = "batch write execution takes borrowed request, actor, policy, and mutable corpus context"
    )]
    async fn exec_batch_write(
        &self,
        op: &BatchWriteOp,
        batch_session: Option<&str>,
        batch_agent: Option<&str>,
        ref_map: &BTreeMap<String, String>,
        rejected_refs: &HashSet<String>,
        namespace: &str,
        actor: &Actor,
        policy: &WritePolicy,
        corpus: &mut Corpus<'_>,
    ) -> Result<(BatchOpResult, bool), Fault> {
        if rejects_task_brief(op) {
            return Ok((task_brief_rejected(), false));
        }
        let trimmed = op.content.trim();
        let hash = compute_hash(trimmed);
        let given_created = op
            .created_at
            .as_deref()
            .or_else(|| op.provenance.get("created_at").and_then(Value::as_str))
            .or(op.recorded_at.as_deref())
            .or_else(|| op.provenance.get("recorded_at").and_then(Value::as_str))
            .and_then(canonical_instant);
        let gap_ms = if given_created.is_some() { 0.0 } else { 1.0 };
        let (at, now_ms) = corpus.stamp(self.now(), gap_ms);
        let effective_created = given_created.unwrap_or_else(|| at.clone());
        let effective_updated = op
            .updated_at
            .as_deref()
            .or_else(|| op.provenance.get("updated_at").and_then(Value::as_str))
            .and_then(canonical_instant);
        let effective_recorded_at = op
            .recorded_at
            .as_deref()
            .or_else(|| op.provenance.get("recorded_at").and_then(Value::as_str))
            .and_then(canonical_instant);
        let canonical_valid_at = canonical_opt_instant(op.valid_at.as_deref());
        let explicit_invalid_at = canonical_opt_instant(op.invalid_at.as_deref());
        let canonical_observed_at = canonical_opt_instant(op.observed_at.as_deref());
        let is_task_scoped = op
            .scope
            .as_deref()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("task"))
            || op.tags.as_deref().is_some_and(has_task_tag);
        let effective_invalid_at = match &explicit_invalid_at {
            Some(inv) => Some(inv.clone()),
            None if is_task_scoped => {
                parse_instant(&effective_created).and_then(|ms| iso_instant(ms + TASK_TTL_MS))
            }
            None => None,
        };
        let incoming_is_current = is_interval_valid_as_of(
            canonical_valid_at.as_deref().or(Some(&effective_created)),
            effective_invalid_at.as_deref(),
            now_ms,
        );

        let origin = op.origin.or_else(|| {
            (op.status.is_none()
                && !op.consolidated
                && op.category.trim().eq_ignore_ascii_case("procedure"))
            .then_some(MemoryOrigin::Inferred)
        });
        let named: Vec<String> = op
            .supersedes
            .iter()
            .filter(|raw| !is_rejected_ref(rejected_refs, raw))
            .map(|raw| resolve_ref(ref_map, raw.trim()))
            .collect();
        let old = self.corrected(op, &named, namespace, now_ms).await?;
        let mut tags = op.tags.clone().unwrap_or_default();
        if space_tags(tags.iter().map(String::as_str)).is_empty() {
            let kept = old.iter().flat_map(|old| spaces_of(&old.frontmatter));
            tags.extend(kept.map(str::to_owned));
        }
        let retraction_reason = op
            .retraction_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        corpus.load_hash(&*self.storage, &hash).await?;
        let merges_duplicates = op.consolidated && !op.supersedes.is_empty();
        if !merges_duplicates
            && matches!(
                op.condition,
                WriteCondition::Always | WriteCondition::IfAbsentByHash
            )
        {
            let spaces = space_tags(tags.iter().map(String::as_str));
            let found = if incoming_is_current {
                corpus.kept(&hash, &spaces).cloned()
            } else if op.condition == WriteCondition::IfAbsentByHash {
                corpus.kept_window(
                    &hash,
                    &spaces,
                    canonical_valid_at.as_deref(),
                    effective_invalid_at.as_deref(),
                )
            } else {
                None
            };
            if let Some(kept_id) = found {
                self.storage.record_recurrence(&kept_id, &at).await?;
                let mut said = MemoryFrontmatter::new(
                    kept_id.clone(),
                    &op.category,
                    at.clone(),
                    at.clone(),
                    "write",
                    namespace,
                );
                said.set("tags", tags);
                if origin == Some(MemoryOrigin::Inferred) {
                    said.set("origin", MemoryOrigin::Inferred.as_str());
                    said.set("status", MemoryStatus::Candidate.as_str());
                }
                if let Some(status) = op.status {
                    said.set("status", status.as_str());
                }
                let lasts_as_stated = said.origin() != Some(MemoryOrigin::Inferred)
                    && said.status().is_none_or(|s| s == MemoryStatus::Active)
                    && effective_invalid_at.is_none();
                let confirmed = lasts_as_stated && self.confirm_kept(&kept_id, &at, corpus).await?;
                let mut superseded_ids = Vec::new();
                self.retire_named(
                    &named,
                    &Replacement {
                        by: &said,
                        cause: named_cause(op),
                        reason: retraction_reason,
                        invalid_at: canonical_valid_at.as_deref().unwrap_or(&at),
                        at: &at,
                        now_ms,
                        exact: false,
                    },
                    namespace,
                    corpus,
                    &mut superseded_ids,
                )
                .await?;
                let changed = confirmed || !superseded_ids.is_empty();
                return Ok((
                    BatchOpResult::Deduplicated {
                        kept_id,
                        superseded_ids,
                    },
                    changed,
                ));
            }
        }

        let effective_source = op
            .provenance
            .get("source")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("write")
            .to_owned();
        let effective_agent = op
            .agent
            .as_deref()
            .or_else(|| op.provenance.get("agent").and_then(Value::as_str))
            .or(batch_agent)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let session_key = op
            .session_key
            .as_deref()
            .or(batch_session)
            .unwrap_or("direct");
        let raw_sources = op
            .sources
            .as_ref()
            .or_else(|| op.provenance.get("sources").filter(|v| !v.is_null()));
        let sources = match raw_sources {
            Some(raw) => Some(parse_sources(raw, session_key, &effective_created)?),
            None => None,
        };
        let known_refs: BTreeSet<&str> = ref_map
            .keys()
            .chain(rejected_refs.iter())
            .map(String::as_str)
            .collect();
        let mut links = match &op.links {
            Some(raw) => parse_links_with_refs(raw, &policy.vocab, Some(&known_refs))?,
            None => Vec::new(),
        };
        links.retain(|link| !is_rejected_ref(rejected_refs, &link.target_id));
        for link in &mut links {
            link.target_id = resolve_ref(ref_map, &link.target_id);
        }
        for (i, link) in links.iter().enumerate() {
            self.link_target(i, link, namespace).await?;
        }
        let derived_from = op
            .derived_from
            .as_ref()
            .map(|ids| {
                ids.iter()
                    .filter(|id| !is_rejected_ref(rejected_refs, id))
                    .map(|id| resolve_ref(ref_map, id))
                    .collect::<Vec<_>>()
            })
            .filter(|ids| !ids.is_empty());

        let mut id_seed = format!("{namespace}\u{0}{at}\u{0}{trimmed}");
        if op.consolidated {
            id_seed.push_str("\u{0}consolidated");
            if let Some(df) = &derived_from {
                for src in df {
                    id_seed.push('\u{0}');
                    id_seed.push_str(src);
                }
            }
        }
        let mut memory_id = format!("mem-{}", &compute_hash(&id_seed)[..24]);
        if corpus.has_id(&memory_id) || !self.storage.id_is_free(&memory_id).await? {
            memory_id = format!("mem-{}", &fresh_id().replace('-', "")[8..]);
        }

        let importance = score_importance_in(
            trimmed,
            &op.category,
            &policy.vocab,
            op.tags.as_deref().unwrap_or(&[]),
        );

        let wide = op.scope.as_deref().is_some_and(|s| {
            ["user", "org"]
                .iter()
                .any(|w| s.trim().eq_ignore_ascii_case(w))
        });
        let old = old.filter(|_| !wide && op.workspace.is_none() && op.entity_ref.is_none());
        let kept = |k: &str| old.as_ref()?.frontmatter.get(k)?.as_str();
        let entity_ref = op.entity_ref.as_deref().or_else(|| kept("entityRef"));
        let workspace = op.workspace.as_deref().or_else(|| kept("workspace"));
        let scope = op
            .scope
            .as_deref()
            .or_else(|| kept("scope").filter(|s| ["user", "org"].contains(s)));

        let mut envelope = compose_memory_envelope_in(
            &MemoryWriteInput {
                id: Some(memory_id),
                content: trimmed.to_owned(),
                category: op.category.clone(),
                source: effective_source,
                namespace: namespace.to_owned(),
                subject: op.subject.clone(),
                confidence: op.confidence,
                tags: Some(tags),
                valid_at: canonical_valid_at.clone(),
                invalid_at: explicit_invalid_at,
                observed_at: canonical_observed_at,
                entity_ref: entity_ref.map(normalize_entity).filter(|s| !s.is_empty()),
                document_ref: op.document_ref.clone(),
                chunk_hash: op.chunk_hash.clone(),
                workspace: workspace.map(str::to_owned),
                structured_attributes: op.structured_attributes.clone(),
                importance: Some(importance),
                sources,
                links: if links.is_empty() {
                    None
                } else {
                    Some(std::mem::take(&mut links))
                },
                derived_from,
                agent: effective_agent,
                actor: Some(actor.clone()),
                origin,
                status: op.status,
                scope: scope.map(str::to_owned),
                corroborations: op.corroborations.clone(),
                consolidated: op.consolidated,
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: effective_created,
                session_key: session_key.to_owned(),
            },
            &policy.vocab,
        )
        .map_err(|e| Fault::bad_request(e.message))?;

        if !op.structured_attribute_bools.is_empty() {
            let mut attrs = match envelope.frontmatter.get("structuredAttributes") {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            for (k, b) in &op.structured_attribute_bools {
                attrs.insert(k.clone(), Value::Bool(*b));
            }
            envelope
                .frontmatter
                .set("structuredAttributes", Value::Object(attrs));
        }

        for (k, v) in &op.extra_properties {
            if !is_reserved_memory_property(k) && !v.is_null() {
                envelope.frontmatter.set(k.clone(), v.clone());
            }
        }
        if let Some(updated) = effective_updated {
            envelope.frontmatter.set("updated", updated);
        }
        if let Some(recorded_at) = effective_recorded_at {
            envelope.frontmatter.set("recorded_at", recorded_at);
        }
        if let Some(pinned) = op.pinned {
            envelope.frontmatter.set("pinned", pinned);
        }

        if matches!(op.condition, WriteCondition::SupersedeByKey { .. })
            && envelope.frontmatter.origin() != Some(MemoryOrigin::Inferred)
            && envelope.frontmatter.invalid_at().is_none()
        {
            envelope.frontmatter.set(SINGLE_VALUE, Value::Bool(true));
        }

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
                                    ("target".to_owned(), Value::String(normalize_entity(target))),
                                ]
                                .into_iter()
                                .collect(),
                            )
                        })
                        .collect(),
                ),
            );
        }

        corpus
            .load_claims(&*self.storage, &envelope.frontmatter)
            .await?;
        if !merges_duplicates && let Some(def) = policy.vocab.edge_for(EdgeRole::Contradiction) {
            let contradictions = plan_contradictions(&envelope.frontmatter, &corpus.files);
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
            WriteCondition::Always | WriteCondition::IfAbsentByHash => named_cause(op),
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

        let plans = match op.condition {
            _ if merges_duplicates => Vec::new(),
            WriteCondition::SupersedeByKey { .. } => {
                plan_explicit_replacement(&envelope.frontmatter, &corpus.files)
            }
            WriteCondition::Always | WriteCondition::IfAbsentByHash => {
                plan_supersession(&envelope.frontmatter, &corpus.files)
            }
        };
        let mut superseded_ids = Vec::with_capacity(plans.len() + named.len());

        for plan in plans {
            let Some(predecessor_id) = plan.predecessor.frontmatter.id().map(str::to_owned) else {
                continue;
            };
            if superseded_ids.contains(&predecessor_id) {
                continue;
            }
            let sp = supersession_patch(&new_id, &plan.invalid_at, sup_cause);
            let mut patch = MemoryPatch::new();
            for (k, v) in sp.fields() {
                patch.set(k, v);
            }
            if let Some(reason) = retraction_reason {
                patch.set("retractionReason", reason.to_owned());
            }
            patch.set("updated", at.clone());
            self.storage
                .update_memory(&predecessor_id, &patch, &[])
                .await?;
            corpus.supersede(&*self.storage, &plan.predecessor).await?;
            superseded_ids.push(predecessor_id);
        }

        self.retire_named(
            &named,
            &Replacement {
                by: &envelope.frontmatter,
                cause: sup_cause,
                reason: retraction_reason,
                invalid_at: canonical_valid_at.as_deref().unwrap_or(&at),
                at: &at,
                now_ms,
                exact: merges_duplicates,
            },
            namespace,
            corpus,
            &mut superseded_ids,
        )
        .await?;

        corpus.wrote(hash, file);

        Ok((
            BatchOpResult::Written {
                id: new_id,
                superseded_ids,
            },
            true,
        ))
    }

    async fn confirm_kept(
        &self,
        id: &str,
        at: &str,
        corpus: &mut Corpus<'_>,
    ) -> Result<bool, Fault> {
        let Some(kept) = corpus.current(id).filter(|kept| {
            matches!(
                kept.frontmatter.status(),
                Some(MemoryStatus::Candidate | MemoryStatus::Dormant)
            )
        }) else {
            return Ok(false);
        };
        let mut patch = MemoryPatch::new();
        confirm(&kept.frontmatter, at, &mut patch);
        patch.set("status", MemoryStatus::Active.as_str());
        patch.set("updated", at);
        self.storage.update_memory(id, &patch, &[]).await?;
        corpus.patch(id, &patch);
        Ok(true)
    }

    async fn retire_named(
        &self,
        named: &[String],
        new: &Replacement<'_>,
        namespace: &str,
        corpus: &mut Corpus<'_>,
        superseded_ids: &mut Vec<String>,
    ) -> Result<(), Fault> {
        let new_id = new.by.id().unwrap_or_default();
        for named_id in named {
            if named_id.is_empty() || named_id == new_id || superseded_ids.contains(named_id) {
                continue;
            }
            let Some(file) = self
                .storage
                .get_memory_for_update(named_id, Some(namespace))
                .await?
            else {
                return Err(Fault::not_found(format!("no such memory: {named_id}")));
            };
            if file.frontmatter.get("namespace").and_then(Value::as_str) != Some(namespace) {
                return Err(Fault::not_found(format!("no such memory: {named_id}")));
            }
            let (target, left_space) = if new.exact {
                (file, false)
            } else {
                let spaces = spaces_of(new.by);
                self.newest_replacement(file, Some(&spaces), namespace, new.now_ms)
                    .await?
            };
            let target_id = target.frontmatter.id().unwrap_or(named_id).to_owned();
            if !is_indexable(&target.frontmatter)
                || target_id == new_id
                || (target_id != *named_id
                    && (!(left_space || is_current(&target.frontmatter, new.now_ms))
                        || !has_standing_to_replace(new.by, &target.frontmatter)
                        || superseded_ids.contains(&target_id)))
            {
                continue;
            }
            let sp = supersession_patch(new_id, new.invalid_at, new.cause);
            let mut patch = MemoryPatch::new();
            for (k, v) in sp.fields() {
                patch.set(k, v);
            }
            if let Some(reason) = new.reason {
                patch.set("retractionReason", reason);
            }
            patch.set("updated", new.at);
            self.storage.update_memory(&target_id, &patch, &[]).await?;
            corpus.supersede(&*self.storage, &target).await?;
            superseded_ids.push(target_id);
        }
        Ok(())
    }

    async fn corrected(
        &self,
        op: &BatchWriteOp,
        named: &[String],
        namespace: &str,
        now_ms: f64,
    ) -> Result<Option<MemoryFile>, Fault> {
        let [old] = named else {
            return Ok(None);
        };
        if op.consolidated || named_cause(op) != SupersessionCause::Correction {
            return Ok(None);
        }
        let Some(file) = self
            .storage
            .get_memory_for_update(old, Some(namespace))
            .await?
        else {
            return Ok(None);
        };
        let given = space_tags(op.tags.iter().flatten().map(String::as_str));
        let spaces = Some(&given).filter(|spaces| !spaces.is_empty());
        let (newest, _) = self
            .newest_replacement(file, spaces, namespace, now_ms)
            .await?;
        Ok(Some(newest))
    }

    async fn newest_replacement(
        &self,
        named: MemoryFile,
        spaces: Option<&BTreeSet<&str>>,
        namespace: &str,
        now_ms: f64,
    ) -> Result<(MemoryFile, bool), Fault> {
        let first = named.clone();
        let own = spaces_of(&first.frontmatter);
        let mut newest = named;
        let mut seen = HashSet::new();
        while !is_current(&newest.frontmatter, now_ms) {
            let Some(next) = lifecycle_of(&newest.frontmatter).and_then(|e| e.successor_id) else {
                break;
            };
            if !seen.insert(next.clone()) {
                break;
            }
            let Some(file) = self
                .storage
                .get_memory_for_update(&next, Some(namespace))
                .await?
            else {
                break;
            };
            let found = spaces_of(&file.frontmatter);
            if found != own && spaces != Some(&found) {
                return Ok((newest, true));
            }
            newest = file;
        }
        Ok((newest, false))
    }

    async fn exec_batch_update_lifecycle(
        &self,
        op: &BatchUpdateLifecycleOp,
        ref_map: &BTreeMap<String, String>,
        namespace: &str,
        corpus: &mut Corpus<'_>,
    ) -> Result<BatchOpResult, Fault> {
        let target_id = resolve_ref(ref_map, &op.target_id);
        let Some(target) = self
            .storage
            .get_memory_for_update(&target_id, Some(namespace))
            .await?
        else {
            return Err(Fault::not_found(format!("no such memory: {target_id}")));
        };
        if target.frontmatter.get("namespace").and_then(Value::as_str) != Some(namespace) {
            return Err(Fault::not_found(format!("no such memory: {target_id}")));
        }
        if !is_indexable(&target.frontmatter) {
            return Err(Fault::bad_request(format!(
                "memory {target_id} is archived or forgotten"
            )));
        }

        let (at, _) = corpus.stamp(self.now(), 0.0);
        let mut patch = MemoryPatch::new();
        let mut changed = false;

        let current_status = target.frontmatter.status().unwrap_or(MemoryStatus::Active);
        let mut next_status = current_status;
        let mut corroborations = target.frontmatter.corroborations();

        if let Some(session) = op
            .corroborate_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !corroborations.iter().any(|s| s == session)
        {
            corroborations.push(session.to_owned());
            corroborations.sort();
            corroborations.dedup();
            patch.set(
                "corroborations",
                Value::Array(corroborations.iter().cloned().map(Value::String).collect()),
            );
            patch.set(
                "corroborationCount",
                Value::from(corroborations.len() as u64),
            );
            patch.set("lastCorroboratedAt", at.clone());
            changed = true;
            let threshold = usize::try_from(self.learning.corroboration_threshold).unwrap_or(2);
            if next_status == MemoryStatus::Candidate && corroborations.len() >= threshold {
                next_status = MemoryStatus::Active;
            }
        }

        if op.confirm {
            if next_status == MemoryStatus::Candidate || next_status == MemoryStatus::Dormant {
                next_status = MemoryStatus::Active;
            }
            confirm(&target.frontmatter, &at, &mut patch);
            changed = true;
        }

        if let Some(origin) = op.origin
            && target.frontmatter.origin() != Some(origin)
        {
            patch.set("origin", origin.as_str());
            changed = true;
        }

        if let Some(pinned) = op.pinned
            && pinned != (target.frontmatter.get("pinned") == Some(&Value::Bool(true)))
        {
            patch.set("pinned", pinned);
            changed = true;
        }

        if let Some(explicit_status) = op.status {
            next_status = explicit_status;
        }

        if next_status != current_status {
            patch.set("status", next_status.as_str());
            changed = true;
        }

        let canonical_lc_invalid_at = canonical_opt_instant(op.invalid_at.as_deref());
        let supersedes = op.status == Some(MemoryStatus::Superseded);
        if supersedes {
            let sup_by = op
                .superseded_by
                .as_deref()
                .map(|id| resolve_ref(ref_map, id))
                .filter(|s| !s.is_empty());
            let inv = canonical_lc_invalid_at.unwrap_or_else(|| at.clone());
            if let Some(by) = sup_by {
                patch.set("supersededBy", by);
            }
            patch.set("supersededAt", inv.clone());
            patch.set("invalid_at", inv);
            patch.set(
                "supersessionCause",
                op.cause.unwrap_or(SupersessionCause::Direct).as_str(),
            );
            if let Some(reason) = &op.reason {
                patch.set("retractionReason", reason.clone());
            }
            changed = true;
        } else if let Some(inv) = canonical_lc_invalid_at {
            patch.set("invalid_at", inv);
            changed = true;
        }

        if changed {
            patch.set("updated", at);
            self.storage.update_memory(&target_id, &patch, &[]).await?;
            if supersedes {
                corpus.supersede(&*self.storage, &target).await?;
            }
        }

        Ok(BatchOpResult::LifecycleUpdated {
            id: target_id,
            status: next_status.as_str().to_owned(),
            corroborations: corroborations.len(),
            changed,
        })
    }

    async fn exec_batch_retract(
        &self,
        op: &BatchRetractOp,
        ref_map: &BTreeMap<String, String>,
        namespace: &str,
        corpus: &mut Corpus<'_>,
    ) -> Result<BatchOpResult, Fault> {
        let target_id = resolve_ref(ref_map, &op.target_id);
        let (at, now_ms) = corpus.stamp(self.now(), 0.0);

        let Some(target) = self
            .storage
            .get_memory_for_update(&target_id, Some(namespace))
            .await?
        else {
            return Err(Fault::not_found(format!("no such memory: {target_id}")));
        };
        if target.frontmatter.get("namespace").and_then(Value::as_str) != Some(namespace) {
            return Err(Fault::not_found(format!("no such memory: {target_id}")));
        }
        if !is_indexable(&target.frontmatter) {
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!("memory {target_id} is not indexable"),
            ));
        }

        if !is_current(&target.frontmatter, now_ms) {
            if lifecycle_of(&target.frontmatter).map(|e| e.kind) == Some(LifecycleKind::Retracted) {
                return Ok(BatchOpResult::Retracted {
                    id: target_id,
                    replay: true,
                });
            }
            let (newest, _) = self
                .newest_replacement(target, None, namespace, now_ms)
                .await?;
            let msg = match newest.frontmatter.id() {
                Some(id) if id != target_id => {
                    format!("memory {target_id} was already replaced by {id}")
                }
                _ => format!("memory {target_id} is not current"),
            };
            return Err(Fault::service(ServiceCode::Conflict, msg));
        }

        let rp = retraction_patch(at.clone(), op.cause, op.reason.clone());
        let mut patch = MemoryPatch::new();
        for (k, v) in rp.fields() {
            patch.set(k, v);
        }
        patch.set("updated", at.clone());

        self.storage.update_memory(&target_id, &patch, &[]).await?;

        corpus.retract(&*self.storage, &target).await?;

        Ok(BatchOpResult::Retracted {
            id: target_id,
            replay: false,
        })
    }

    pub async fn require_playbook_steps(
        &self,
        permit: Permit<'_, Write>,
        req: &ApplyRequest,
    ) -> Result<(), Fault> {
        self.check_graph(permit)?;
        let Some(spec) = self.ontology.schema.composite_spec() else {
            return Ok(());
        };
        let Some(entry) = spec.entry_edges.first() else {
            return Ok(());
        };
        let mut cache = BatchLookupCache::default();
        for op in &req.operations {
            let BatchOp::AddNode(node) = op else {
                continue;
            };
            if !spec.is_root_type(&node.kind) || attaches_entry(req, &spec, node.ref_id.as_deref())
            {
                continue;
            }
            let props =
                normalize_entity_properties(&self.ontology.vocab, &node.kind, &node.properties);
            let matched = match &node.condition {
                NodeCondition::Always => None,
                NodeCondition::IfAbsentByName => {
                    self.find_existing_node_by_name(
                        &mut cache,
                        &node.kind,
                        &props,
                        node.valid_at.as_deref(),
                        node.invalid_at.as_deref(),
                    )
                    .await?
                }
                NodeCondition::IfAbsentByFields { fields } => {
                    self.find_existing_node_by_fields(&mut cache, &node.kind, &props, fields)
                        .await?
                }
            };
            let held = match matched {
                Some(held) => Some(held),
                None => {
                    self.find_cached_upsert_target(&mut cache, &node.kind, &props)
                        .await?
                }
            };
            if let Some(held) = held
                && self.is_playbook(&held.id).await?
            {
                continue;
            }
            let item = spec.item_types.first().map_or("step", String::as_str);
            return Err(Fault::bad_request(format!(
                "a new {} needs its steps: in this batch, give it a ref_id, add its {item} nodes, and add a {entry} edge from it to the first {item}",
                node.kind
            )));
        }
        Ok(())
    }

    async fn find_cached_upsert_target(
        &self,
        cache: &mut BatchLookupCache,
        kind: &str,
        props: &Map<String, Value>,
    ) -> Result<Option<Node>, Fault> {
        let Some(keys) = self
            .ontology
            .schema
            .node_types()
            .get(kind)
            .map(|nt| &nt.upsert_by)
            .filter(|keys| !keys.is_empty())
        else {
            return Ok(None);
        };
        let Some(want) = upsert_key(keys, props) else {
            return Ok(None);
        };
        let nodes = cache.nodes_of_kind(&*self.storage, kind).await?;
        Ok(nodes
            .iter()
            .filter(|n| {
                n.kind == kind
                    && !n.provenance.contains_key(DERIVED)
                    && upsert_key(keys, &n.properties).as_ref() == Some(&want)
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned())
    }

    async fn find_existing_node_by_name(
        &self,
        cache: &mut BatchLookupCache,
        kind: &str,
        properties: &Map<String, Value>,
        valid_at: Option<&str>,
        invalid_at: Option<&str>,
    ) -> Result<Option<Node>, Fault> {
        let has_upsert_by = self
            .ontology
            .schema
            .node_types()
            .get(kind)
            .is_some_and(|nt| !nt.upsert_by.is_empty());
        if has_upsert_by {
            return self
                .find_cached_upsert_target(cache, kind, properties)
                .await;
        }
        let nodes = cache.nodes_of_kind(&*self.storage, kind).await?;
        if let Some(raw_name) = properties
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let want = normalized_node_name(&self.ontology.vocab, kind, raw_name);
            return Ok(nodes
                .iter()
                .filter(|n| {
                    n.kind == kind
                        && !n.provenance.contains_key(DERIVED)
                        && n.properties
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_some_and(|existing_name| {
                                normalized_node_name(&self.ontology.vocab, kind, existing_name)
                                    == want
                            })
                })
                .min_by(|a, b| a.id.cmp(&b.id))
                .cloned());
        }
        let want_dedup = field_dedup_value(
            &self.ontology.vocab,
            kind,
            "dedup_key",
            properties.get("dedup_key"),
        );
        if want_dedup != FieldMatchVal::Missing {
            return Ok(nodes
                .iter()
                .filter(|n| {
                    n.kind == kind
                        && !n.provenance.contains_key(DERIVED)
                        && field_dedup_value(
                            &self.ontology.vocab,
                            kind,
                            "dedup_key",
                            n.properties.get("dedup_key"),
                        ) == want_dedup
                })
                .min_by(|a, b| a.id.cmp(&b.id))
                .cloned());
        }
        Ok(nodes
            .iter()
            .filter(|n| {
                n.kind == kind
                    && !n.provenance.contains_key(DERIVED)
                    && n.properties == *properties
                    && same_opt_instant(n.valid_at.as_deref(), valid_at)
                    && same_opt_instant(n.invalid_at.as_deref(), invalid_at)
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned())
    }

    async fn find_existing_node_by_fields(
        &self,
        cache: &mut BatchLookupCache,
        kind: &str,
        properties: &Map<String, Value>,
        fields: &[String],
    ) -> Result<Option<Node>, Fault> {
        let want: Vec<FieldMatchVal> = fields
            .iter()
            .map(|f| field_dedup_value(&self.ontology.vocab, kind, f, properties.get(f)))
            .collect();
        let nodes = cache.nodes_of_kind(&*self.storage, kind).await?;
        Ok(nodes
            .iter()
            .filter(|n| {
                n.kind == kind
                    && !n.provenance.contains_key(DERIVED)
                    && fields.iter().zip(want.iter()).all(|(f, expected)| {
                        field_dedup_value(&self.ontology.vocab, kind, f, n.properties.get(f))
                            == *expected
                    })
            })
            .min_by(|a, b| a.id.cmp(&b.id))
            .cloned())
    }
}

struct Replacement<'a> {
    by: &'a MemoryFrontmatter,
    cause: SupersessionCause,
    reason: Option<&'a str>,
    invalid_at: &'a str,
    at: &'a str,
    now_ms: f64,
    exact: bool,
}

#[derive(Default)]
struct BatchLookupCache {
    nodes_by_kind: HashMap<String, Vec<Node>>,
    edges_by_src_kind: HashMap<(String, String), Vec<Edge>>,
}

impl BatchLookupCache {
    async fn nodes_of_kind<S: StorageLike>(
        &mut self,
        storage: &S,
        kind: &str,
    ) -> Result<&[Node], StoreError> {
        if !self.nodes_by_kind.contains_key(kind) {
            let loaded = storage.nodes_by_types(&[kind.to_owned()]).await?;
            self.nodes_by_kind.insert(kind.to_owned(), loaded);
        }
        Ok(self
            .nodes_by_kind
            .get(kind)
            .map(Vec::as_slice)
            .unwrap_or(&[]))
    }

    fn on_node_added(&mut self, node: &Node) {
        if let Some(list) = self.nodes_by_kind.get_mut(&node.kind) {
            list.push(node.clone());
        }
    }

    fn on_node_updated(&mut self, prev_kind: Option<&str>, node: &Node) {
        if let Some(pk) = prev_kind
            && pk != node.kind
            && let Some(old_list) = self.nodes_by_kind.get_mut(pk)
        {
            old_list.retain(|n| n.id != node.id);
        }
        if let Some(list) = self.nodes_by_kind.get_mut(&node.kind) {
            if let Some(slot) = list.iter_mut().find(|n| n.id == node.id) {
                *slot = node.clone();
            } else {
                list.push(node.clone());
            }
        }
    }

    fn on_node_closed(&mut self, id: &str) {
        for list in self.nodes_by_kind.values_mut() {
            list.retain(|n| n.id != id);
        }
        self.edges_by_src_kind.retain(|(src, _), _| src != id);
        for list in self.edges_by_src_kind.values_mut() {
            list.retain(|e| e.to != id);
        }
    }

    async fn edges_of<S: StorageLike>(
        &mut self,
        storage: &S,
        from: &str,
        kind: &str,
    ) -> Result<&[Edge], StoreError> {
        let key = (from.to_owned(), kind.to_owned());
        if !self.edges_by_src_kind.contains_key(&key) {
            let loaded = storage
                .edges_from_types(&[from.to_owned()], &[kind.to_owned()])
                .await?;
            self.edges_by_src_kind.insert(key.clone(), loaded);
        }
        Ok(self
            .edges_by_src_kind
            .get(&key)
            .map(Vec::as_slice)
            .unwrap_or(&[]))
    }

    async fn load_edges<S: StorageLike>(
        &mut self,
        storage: &S,
        keys: &BTreeSet<(String, String)>,
    ) -> Result<(), StoreError> {
        let srcs: BTreeSet<&String> = keys.iter().map(|(src, _)| src).collect();
        let kinds: BTreeSet<&String> = keys.iter().map(|(_, kind)| kind).collect();
        if srcs.is_empty() {
            return Ok(());
        }
        let loaded = storage
            .edges_from_types(
                &srcs.into_iter().cloned().collect::<Vec<_>>(),
                &kinds.into_iter().cloned().collect::<Vec<_>>(),
            )
            .await?;
        for key in keys {
            self.edges_by_src_kind.insert(key.clone(), Vec::new());
        }
        for edge in loaded {
            if let Some(list) = self
                .edges_by_src_kind
                .get_mut(&(edge.from.clone(), edge.kind.clone()))
            {
                list.push(edge);
            }
        }
        Ok(())
    }

    fn on_edge_added(&mut self, edge: &Edge) {
        if let Some(list) = self
            .edges_by_src_kind
            .get_mut(&(edge.from.clone(), edge.kind.clone()))
        {
            list.push(edge.clone());
        }
    }

    fn on_edge_updated(&mut self, edge: &Edge) {
        for list in self.edges_by_src_kind.values_mut() {
            list.retain(|e| e.id != edge.id);
        }
        if let Some(list) = self
            .edges_by_src_kind
            .get_mut(&(edge.from.clone(), edge.kind.clone()))
        {
            list.push(edge.clone());
        }
    }

    fn on_edge_closed(&mut self, id: &str) {
        for list in self.edges_by_src_kind.values_mut() {
            list.retain(|e| e.id != id);
        }
    }

    fn invalidate_edges_from(&mut self, from: &str) {
        self.edges_by_src_kind.retain(|(src, _), _| src != from);
    }
}

fn link_targets(links: Option<&Value>) -> impl Iterator<Item = &str> {
    links
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|link| link.get("targetId")?.as_str())
}

fn batch_reads(ops: &[BatchOp], namespace: &str) -> BatchReads {
    let mut hashes: BTreeSet<String> = BTreeSet::new();
    let mut entities: BTreeSet<String> = BTreeSet::new();
    let mut read: BTreeSet<&str> = BTreeSet::new();
    let mut updated: BTreeSet<&str> = BTreeSet::new();
    let has_memory_ops = ops
        .iter()
        .any(|op| matches!(op, BatchOp::Write(_) | BatchOp::Retract(_)));
    for op in ops {
        match op {
            BatchOp::Write(op) if !rejects_task_brief(op) => {
                hashes.insert(compute_hash(op.content.trim()));
                if op
                    .structured_attributes
                    .as_ref()
                    .is_some_and(|a| !a.is_empty())
                    || !op.structured_attribute_bools.is_empty()
                {
                    entities.extend(op.entity_ref.as_deref().map(normalize_entity));
                }
                read.extend(link_targets(op.links.as_ref()));
                updated.extend(op.supersedes.iter().map(|id| id.trim()));
            }
            BatchOp::Retract(op) => {
                updated.insert(&op.target_id);
            }
            BatchOp::UpdateLifecycle(op) => {
                updated.insert(&op.target_id);
            }
            BatchOp::UpdateAttributes(op) => {
                updated.insert(&op.target_id);
            }
            BatchOp::AddLinks(op) => {
                updated.insert(&op.target_id);
                read.extend(link_targets(Some(&op.links)));
            }
            BatchOp::SetNode(op) if has_memory_ops => {
                read.insert(&op.id);
            }
            BatchOp::CloseNode(op) if has_memory_ops => {
                read.insert(&op.id);
            }
            _ => {}
        }
    }
    let ids = |set: BTreeSet<&str>| -> Vec<String> {
        set.into_iter()
            .filter(|id| memory_id_shape(id))
            .map(str::to_owned)
            .collect()
    };
    entities.remove("");
    BatchReads {
        namespace: namespace.to_owned(),
        hashes: hashes.into_iter().collect(),
        entities: entities.into_iter().collect(),
        read: ids(read),
        updated: ids(updated),
    }
}

fn absent_edges(ops: &[BatchOp]) -> BTreeSet<(String, String)> {
    ops.iter()
        .filter_map(|op| match op {
            BatchOp::AddEdge(op) if op.condition == EdgeCondition::IfAbsent => {
                Some((op.from.clone(), op.kind.clone()))
            }
            _ => None,
        })
        .collect()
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
            BatchOp::UpdateLifecycle(lc) => {
                if write.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "write scope required",
                    ));
                }
                let needs_lifecycle = matches!(
                    lc.status,
                    Some(
                        MemoryStatus::Superseded
                            | MemoryStatus::Retired
                            | MemoryStatus::Archived
                            | MemoryStatus::Forgotten
                    )
                ) || lc.invalid_at.is_some();
                if needs_lifecycle && lifecycle.is_none() {
                    return Err(Fault::service(
                        ServiceCode::Forbidden,
                        "lifecycle scope required for lifecycle closure",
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

fn left_out_outcomes(
    signals: &[SignalSpec],
    kind: &str,
    sent: &Map<String, Value>,
) -> Vec<&'static str> {
    let ops: Vec<&FoldOp> = signals
        .iter()
        .filter(|s| s.kind.starts_with("playbook."))
        .filter(|s| s.target_types.is_empty() || s.target_types.iter().any(|t| t == kind))
        .flat_map(|s| &s.ops)
        .collect();
    OUTCOME_PROPS
        .into_iter()
        .filter(|p| !sent.contains_key(*p))
        .filter(|p| {
            ops.iter().any(
                |op| matches!(op, FoldOp::Inc { prop, .. } | FoldOp::Set { prop, .. } if prop == p),
            )
        })
        .collect()
}

fn attaches_entry(req: &ApplyRequest, spec: &CompositeSchema, ref_id: Option<&str>) -> bool {
    let Some(bare) = ref_id
        .map(|r| r.strip_prefix('$').unwrap_or(r))
        .filter(|r| !r.is_empty())
    else {
        return false;
    };
    req.operations.iter().any(|op| {
        matches!(op, BatchOp::AddEdge(e)
            if spec.is_entry_edge(&e.kind) && e.from.strip_prefix('$').unwrap_or(&e.from) == bare)
    })
}

fn resolve_ref(ref_map: &BTreeMap<String, String>, id: &str) -> String {
    ref_map
        .get(id)
        .or_else(|| id.strip_prefix('$').and_then(|bare| ref_map.get(bare)))
        .cloned()
        .unwrap_or_else(|| id.to_owned())
}

fn stamp_provenance(binding: &GraphOntology, actor: &Actor, provenance: &mut Map<String, Value>) {
    provenance.remove(DERIVED);
    provenance.remove("field");
    for key in ["created_at", "updated_at", "recorded_at"] {
        if let Some(canonical) = provenance
            .get(key)
            .and_then(Value::as_str)
            .and_then(canonical_instant)
        {
            provenance.insert(key.to_owned(), Value::String(canonical));
        }
    }
    if let Ok(val) = serde_json::to_value(actor) {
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
        GraphOntology::Unset | GraphOntology::None => {
            provenance.remove("ontology_graph");
            provenance.remove("ontology_revision");
        }
    }
}

fn normalize_entity_properties(
    vocab: &crate::core::vocab::Vocabulary,
    kind: &str,
    properties: &Map<String, Value>,
) -> Map<String, Value> {
    if vocab.entity(kind).is_none() {
        return properties.clone();
    }
    let mut out = properties.clone();
    if let Some(raw) = out.get("name").and_then(Value::as_str) {
        let normalized = normalize_entity_name_for_type(vocab, kind, raw);
        if normalized != raw {
            out.insert("name".to_owned(), Value::String(normalized.to_owned()));
        }
    }
    out
}

fn is_memory_category(
    vocab: &crate::core::vocab::Vocabulary,
    schema: &OntologySchema,
    kind: &str,
) -> bool {
    let kind = kind.trim();
    vocab.knows(kind)
        || schema
            .node_types()
            .get(kind)
            .is_some_and(|nt| nt.kind.as_deref() == Some("category"))
}

fn reject_memory_category_node_op(
    op: &str,
    kind: &str,
    properties: &Map<String, Value>,
    vocab: &crate::core::vocab::Vocabulary,
    schema: &OntologySchema,
) -> Result<(), Fault> {
    if !is_memory_category(vocab, schema, kind) {
        return Ok(());
    }
    let has_prop_content = properties
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if has_prop_content {
        return Err(Fault::bad_request(format!(
            "{op} cannot target memory category {kind:?} with properties.content; use op \"write\" with category {kind:?} and top-level \"content\""
        )));
    }
    Err(Fault::bad_request(format!(
        "{op} cannot target memory category {kind:?}; memories require top-level \"content\" via op \"write\" with category {kind:?}"
    )))
}

fn validate_entity_ref_typed(
    vocab: &crate::core::vocab::Vocabulary,
    label: &str,
    raw: &str,
) -> Result<(), Fault> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if classify_entity_subtype_in(vocab, trimmed).is_none() && vocab.fallback_entity().is_none() {
        return Err(Fault::bad_request(format!(
            "{label} {trimmed:?} requires an explicit entity type prefix because this schema declares no fallback entity type"
        )));
    }
    Ok(())
}

fn validate_batch(
    req: &ApplyRequest,
    policy: &WritePolicy,
    vocab: &crate::core::vocab::Vocabulary,
    schema: &OntologySchema,
) -> Result<(), Fault> {
    if req.operations.len() > MAX_BATCH_OPS {
        return Err(Fault::bad_request(format!(
            "operations must contain at most {MAX_BATCH_OPS} entries"
        )));
    }
    let mut cited_turn_refs: BTreeSet<&str> = BTreeSet::new();
    let mut has_added_turns = false;
    for op in &req.operations {
        match op {
            BatchOp::AddEdge(e) if e.kind == "source" => {
                cited_turn_refs.insert(e.to.strip_prefix('$').unwrap_or(e.to.as_str()));
            }
            BatchOp::AddNode(n) if n.kind == "turn" => {
                has_added_turns = true;
            }
            _ => {}
        }
    }
    if has_added_turns {
        let mut cited_sessions: BTreeSet<&str> = BTreeSet::new();
        for op in &req.operations {
            if let BatchOp::AddNode(n) = op
                && n.kind == "turn"
                && n.ref_id
                    .as_deref()
                    .is_some_and(|r| cited_turn_refs.contains(r.strip_prefix('$').unwrap_or(r)))
                && let Some(session) = n
                    .properties
                    .get("session")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                cited_sessions.insert(session);
            }
        }
        for op in &req.operations {
            if let BatchOp::AddNode(n) = op
                && n.kind == "turn"
            {
                let directly_cited = n
                    .ref_id
                    .as_deref()
                    .is_some_and(|r| cited_turn_refs.contains(r.strip_prefix('$').unwrap_or(r)));
                let same_cited_session = n
                    .properties
                    .get("session")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|s| cited_sessions.contains(s));
                if !directly_cited && !same_cited_session {
                    return Err(Fault::bad_request(
                        "uncited turn nodes cannot be written without a source edge",
                    ));
                }
            }
        }
    }

    let mut write_refs: BTreeSet<&str> = BTreeSet::new();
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
                check_validity(w.valid_at.as_deref(), w.invalid_at.as_deref())?;
                check_instant("observed_at", w.observed_at.as_deref())?;
                check_instant("recorded_at", w.recorded_at.as_deref())?;
                check_instant("created_at", w.created_at.as_deref())?;
                check_instant("updated_at", w.updated_at.as_deref())?;
                check_provenance_timestamps(&w.provenance)?;
                if let Some(conf) = w.confidence
                    && (!conf.is_finite() || !(0.0..=1.0).contains(&conf))
                {
                    return Err(Fault::bad_request(
                        "confidence is invalid: not a finite number in [0, 1]",
                    ));
                }
                if schema.enforces_types() {
                    if let Some(raw_ref) = &w.entity_ref {
                        validate_entity_ref_typed(vocab, "entityRef", raw_ref)?;
                    }
                    for (_, target) in &w.relations {
                        validate_entity_ref_typed(vocab, "relation target", target)?;
                    }
                }
                if let Some(links) = &w.links {
                    let _ = parse_links_with_refs(links, vocab, Some(&write_refs))?;
                }
                if let Some(ref_id) = &w.ref_id {
                    let bare = bare_ref(ref_id);
                    if !bare.is_empty() {
                        write_refs.insert(bare);
                    }
                }
            }
            BatchOp::Retract(r) => {
                if !memory_id_shape(&r.target_id) && !write_refs.contains(bare_ref(&r.target_id)) {
                    return Err(Fault::bad_request(
                        "target_id must match mem-<hex> or canonical UUID",
                    ));
                }
                if r.cause == SupersessionCause::Dependency {
                    return Err(Fault::bad_request("retraction cause cannot be dependency"));
                }
            }
            BatchOp::AddLinks(l) => {
                if !memory_id_shape(&l.target_id) && !write_refs.contains(bare_ref(&l.target_id)) {
                    return Err(Fault::bad_request(
                        "target_id must match mem-<hex> or canonical UUID",
                    ));
                }
                let _ = parse_links_with_refs(&l.links, vocab, Some(&write_refs))?;
            }
            BatchOp::UpdateAttributes(a) => {
                if !memory_id_shape(&a.target_id) && !write_refs.contains(bare_ref(&a.target_id)) {
                    return Err(Fault::bad_request(
                        "target_id must match mem-<hex> or canonical UUID",
                    ));
                }
                let _ = parse_attribute_patch(&a.patch)?;
            }
            BatchOp::UpdateLifecycle(lc) => {
                if lc.target_id.trim().is_empty() {
                    return Err(Fault::bad_request("target_id must not be empty"));
                }
                if lc.status.is_none()
                    && lc.origin.is_none()
                    && lc.corroborate_session.is_none()
                    && !lc.confirm
                    && lc.pinned.is_none()
                    && lc.invalid_at.is_none()
                {
                    return Err(Fault::bad_request(
                        "update_lifecycle requires at least one of status, origin, corroborate_session, confirm, pinned, or invalid_at",
                    ));
                }
                check_instant("invalid_at", lc.invalid_at.as_deref())?;
            }
            BatchOp::AddNode(n) => {
                check_validity(n.valid_at.as_deref(), n.invalid_at.as_deref())?;
                check_provenance_timestamps(&n.provenance)?;
                if let NodeCondition::IfAbsentByFields { fields } = &n.condition {
                    if fields.is_empty()
                        || fields.len() > MAX_DEDUP_FIELDS
                        || fields.iter().any(|f| {
                            let trimmed = f.trim();
                            trimmed.is_empty() || trimmed.chars().count() > MAX_DEDUP_FIELD_NAME_LEN
                        })
                    {
                        return Err(Fault::bad_request(format!(
                            "if_absent_by_fields requires 1 to {MAX_DEDUP_FIELDS} non-empty field names of at most {MAX_DEDUP_FIELD_NAME_LEN} characters"
                        )));
                    }
                    let has_value = fields.iter().any(|f| match n.properties.get(f) {
                        None | Some(Value::Null) => false,
                        Some(Value::String(s)) => !s.trim().is_empty(),
                        Some(_) => true,
                    });
                    if !has_value {
                        return Err(Fault::bad_request(
                            "if_absent_by_fields requires at least one non-empty matching property on the node",
                        ));
                    }
                }
                reject_memory_category_node_op("add_node", &n.kind, &n.properties, vocab, schema)?;
                let properties = normalize_entity_properties(vocab, &n.kind, &n.properties);
                schema
                    .validate_node(&n.kind, &properties)
                    .map_err(Fault::bad_request)?;
            }
            BatchOp::SetNode(n) => {
                if n.id.trim().is_empty() {
                    return Err(Fault::bad_request("node id must not be empty"));
                }
                check_validity(n.valid_at.as_deref(), n.invalid_at.as_deref())?;
                check_provenance_timestamps(&n.provenance)?;
                reject_memory_category_node_op("set_node", &n.kind, &n.properties, vocab, schema)?;
                let properties = normalize_entity_properties(vocab, &n.kind, &n.properties);
                schema
                    .validate_node(&n.kind, &properties)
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
                check_validity(e.valid_at.as_deref(), e.invalid_at.as_deref())?;
                check_provenance_timestamps(&e.provenance)?;
            }
            BatchOp::SetEdge(e) => {
                if e.id.trim().is_empty() || e.from.trim().is_empty() || e.to.trim().is_empty() {
                    return Err(Fault::bad_request(
                        "edge id and endpoints must not be empty",
                    ));
                }
                check_validity(e.valid_at.as_deref(), e.invalid_at.as_deref())?;
                check_provenance_timestamps(&e.provenance)?;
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

fn canonical_instant(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let utc = if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        parsed.with_timezone(&chrono::Utc)
    } else {
        let date = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").ok()?;
        let midnight = date.and_hms_opt(0, 0, 0)?;
        chrono::TimeZone::from_utc_datetime(&chrono::Utc, &midnight)
    };
    let year = chrono::Datelike::year(&utc);
    if !(1..=9999).contains(&year) {
        return None;
    }
    iso_instant(utc.timestamp_millis() as f64)
}

fn canonical_opt_instant(raw: Option<&str>) -> Option<String> {
    raw.and_then(canonical_instant)
}

fn check_instant(field: &str, value: Option<&str>) -> Result<(), Fault> {
    match value {
        Some(v) if canonical_instant(v).is_none() => Err(Fault::bad_request(format!(
            "{field} must be a parseable ISO 8601 timestamp with year in 0001..=9999"
        ))),
        _ => Ok(()),
    }
}

fn check_provenance_timestamps(prov: &Map<String, Value>) -> Result<(), Fault> {
    for key in ["created_at", "updated_at", "recorded_at"] {
        match prov.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => {
                if canonical_instant(s).is_none() {
                    return Err(Fault::bad_request(format!(
                        "provenance.{key} must be a parseable ISO 8601 timestamp with year in 0001..=9999"
                    )));
                }
            }
            Some(_) => {
                return Err(Fault::bad_request(format!(
                    "provenance.{key} must be an ISO 8601 timestamp string"
                )));
            }
        }
    }
    Ok(())
}

fn check_validity(valid_at: Option<&str>, invalid_at: Option<&str>) -> Result<(), Fault> {
    check_instant("valid_at", valid_at)?;
    check_instant("invalid_at", invalid_at)?;
    if let (Some(v), Some(inv)) = (valid_at, invalid_at)
        && let (Some(vm), Some(im)) = (parse_instant(v), parse_instant(inv))
        && im <= vm
    {
        return Err(Fault::bad_request(
            "invalid_at must be strictly after valid_at",
        ));
    }
    Ok(())
}

fn is_reserved_memory_property(key: &str) -> bool {
    matches!(
        key,
        "id" | "category"
            | "content"
            | "contentHash"
            | "namespace"
            | "actor"
            | "ontology_graph"
            | "ontology_revision"
            | "source"
            | "sources"
            | "valid_at"
            | "invalid_at"
            | "created"
            | "created_at"
            | "updated"
            | "updated_at"
            | "observedAt"
            | "recorded_at"
            | "status"
            | "origin"
            | "scope"
            | "subject"
            | "confidence"
            | "tags"
            | "entityRef"
            | "workspace"
            | "documentRef"
            | "chunkHash"
            | "threadId"
            | "agent"
            | "structuredAttributes"
            | "links"
            | "derivedFrom"
            | "corroborations"
            | "corroborationCount"
            | "consolidated"
            | "relations"
            | "supersededBy"
            | "supersededAt"
            | "supersessionCause"
            | "retractedAt"
            | "retractionReason"
            | "importance"
            | "accessCount"
            | "lastAccessed"
            | "recurrence"
            | "usage"
            | "archived"
            | "archivedAt"
            | "forgottenAt"
            | "confirmedAt"
            | "lastCorroboratedAt"
            | "attributeEdits"
            | "supersedes"
            | "entityStatus"
            | "entityArchived"
            | "pinned"
            | "deleted"
            | "derived"
            | "provenance"
    )
}

fn normalized_node_name(vocab: &crate::core::vocab::Vocabulary, kind: &str, raw: &str) -> String {
    let candidate = if vocab.entity(kind).is_some() {
        normalize_entity_name_for_type(vocab, kind, raw)
    } else {
        raw
    };
    candidate
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(PartialEq)]
enum FieldMatchVal {
    Missing,
    Text(String),
    Json(Value),
}

fn field_dedup_value(
    vocab: &crate::core::vocab::Vocabulary,
    kind: &str,
    field: &str,
    val: Option<&Value>,
) -> FieldMatchVal {
    match val {
        None | Some(Value::Null) => FieldMatchVal::Missing,
        Some(Value::String(s)) => {
            let norm = if field == "workspace" {
                canonical_workspace(s, None)
            } else if field == "name" {
                normalized_node_name(vocab, kind, s)
            } else {
                s.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            };
            if norm.is_empty() {
                FieldMatchVal::Missing
            } else {
                FieldMatchVal::Text(norm)
            }
        }
        Some(other) => FieldMatchVal::Json(other.clone()),
    }
}

const TASK_BRIEF_REASON: &str = "task_brief";

fn bare_ref(id: &str) -> &str {
    id.strip_prefix('$').unwrap_or(id)
}

fn is_rejected_ref(rejected_refs: &HashSet<String>, id: &str) -> bool {
    let bare = bare_ref(id.trim());
    !bare.is_empty() && rejected_refs.contains(bare)
}

fn task_brief_rejected() -> BatchOpResult {
    BatchOpResult::Rejected {
        reason: TASK_BRIEF_REASON.to_owned(),
    }
}

fn named_cause(op: &BatchWriteOp) -> SupersessionCause {
    op.supersession_cause.unwrap_or_else(|| {
        if op.category == "correction" {
            SupersessionCause::Correction
        } else {
            SupersessionCause::Direct
        }
    })
}

fn confirm(fm: &MemoryFrontmatter, at: &str, patch: &mut MemoryPatch) {
    if fm.origin() != Some(MemoryOrigin::Explicit) {
        patch.set("origin", MemoryOrigin::Explicit.as_str());
    }
    patch.set("confirmedAt", at);
    if let Some(Value::Object(attrs)) = fm.get("structuredAttributes")
        && attrs.contains_key("dormantReason")
    {
        let mut attrs = attrs.clone();
        if attrs
            .remove("dormantReason")
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|r| r.starts_with("stale:"))
        {
            attrs.insert("anchorsKept".to_owned(), Value::Bool(true));
        }
        patch.set("structuredAttributes", Value::Object(attrs));
    }
}

fn rejects_task_brief(op: &BatchWriteOp) -> bool {
    let rule = ["principle", "preference", "correction", "constraint"]
        .iter()
        .any(|c| op.category.trim().eq_ignore_ascii_case(c));
    let role = op.tags.iter().flatten().any(|t| {
        t.trim()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("role:"))
    });
    let task_scoped = op
        .scope
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("task"))
        || op
            .tags
            .as_deref()
            .is_some_and(crate::core::write_envelope::has_task_tag);
    rule && !role && !task_scoped && is_task_brief(&op.content)
}

mod corpus;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod tests;
