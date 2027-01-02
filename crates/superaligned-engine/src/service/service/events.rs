use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::access::{Actor, Permit, Read, Write};
use crate::core::content_hash::sha256_hex;
use crate::core::graph::types::{Edge, Node};
use crate::core::importance::score_importance_in;
use crate::core::ontology::{FoldAttachTarget, FoldOp, GraphOntology, PropertyType, SignalSpec};
use crate::core::write_envelope::{
    EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in, sealed_to_memory_write,
};
use crate::service::fault::Fault;
use crate::store::port::{
    GraphEventQuery, GraphEventRecord, GraphEventWrite, INJECTION_EVENT_KIND, StorageLike,
    StoreError, USED_EVENT_KIND, USEFULNESS_EVENT_KIND, UsageField,
};

use super::MemoryService;
use super::playbooks::{prop_i64, prop_str};

const DEFAULT_EVENTS_LIMIT: usize = 100;
const MAX_EVENTS_LIMIT: usize = 200;
const PATCH_ITEM_APPEND_SEP: &str = " | ";
const MAX_PATCH_ITEM_APPEND_ENTRIES: usize = 5;
const MAX_JOINS: usize = 32;

#[derive(Default)]
struct UsageBumps {
    delivered: Vec<String>,
    judged: Vec<String>,
    used: Vec<String>,
    misleading: Vec<String>,
}

impl UsageBumps {
    fn into_ids(self) -> Vec<String> {
        [self.delivered, self.judged, self.used, self.misleading].concat()
    }
}

pub(crate) struct EmitEventEffects {
    pub(crate) wrote_memory: bool,
    pub(crate) usage_changed: Vec<String>,
}

fn expand_usage_ids(raw: &str, out: &mut Vec<String>) {
    if let Some(rest) = raw.strip_prefix("curated:") {
        for part in rest.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
    } else {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_owned());
        }
    }
}

fn parse_usage_verdict(raw: &str) -> Result<Option<UsageField>, Fault> {
    match raw {
        "used" => Ok(Some(UsageField::Used)),
        "unused" => Ok(None),
        "misleading" => Ok(Some(UsageField::Misleading)),
        _ => Err(Fault::bad_request(format!(
            "unknown verdict {raw:?}: expected \"used\", \"unused\", or \"misleading\""
        ))),
    }
}

fn plan_usage_bumps(kind: &str, targets: &[String], payload: &Value) -> Result<UsageBumps, Fault> {
    let mut bumps = UsageBumps::default();
    if kind == INJECTION_EVENT_KIND {
        if payload.get("holdout").and_then(Value::as_bool) == Some(true) {
            return Ok(bumps);
        }
        if !targets.is_empty() {
            for target in targets {
                expand_usage_ids(target, &mut bumps.delivered);
            }
        } else if let Some(items) = payload.get("items").and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    expand_usage_ids(id, &mut bumps.delivered);
                }
            }
        }
        return Ok(bumps);
    }
    if kind == USEFULNESS_EVENT_KIND {
        match payload.get("items") {
            None | Some(Value::Null) => return Ok(bumps),
            Some(Value::Array(items)) => {
                for item in items {
                    let Some(verdict) = item.get("verdict").and_then(Value::as_str) else {
                        return Err(Fault::bad_request("memory.usefulness item missing verdict"));
                    };
                    let extra = parse_usage_verdict(verdict)?;
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        let mut expanded = Vec::new();
                        expand_usage_ids(id, &mut expanded);
                        bumps.judged.extend(expanded.iter().cloned());
                        match extra {
                            Some(UsageField::Used) => bumps.used.extend(expanded),
                            Some(UsageField::Misleading) => bumps.misleading.extend(expanded),
                            Some(UsageField::Delivered | UsageField::Judged) | None => {}
                        }
                    }
                }
                return Ok(bumps);
            }
            Some(_) => {
                return Err(Fault::bad_request(
                    "memory.usefulness payload.items must be an array",
                ));
            }
        }
    }
    if kind == USED_EVENT_KIND {
        let Some(verdict) = payload.get("verdict").and_then(Value::as_str) else {
            return Err(Fault::bad_request(
                "memory.used requires payload.verdict (\"used\", \"unused\", or \"misleading\")",
            ));
        };
        let extra = parse_usage_verdict(verdict)?;
        for target in targets {
            let mut expanded = Vec::new();
            expand_usage_ids(target, &mut expanded);
            bumps.judged.extend(expanded.iter().cloned());
            match extra {
                Some(UsageField::Used) => bumps.used.extend(expanded),
                Some(UsageField::Misleading) => bumps.misleading.extend(expanded),
                Some(UsageField::Delivered | UsageField::Judged) | None => {}
            }
        }
    }
    Ok(bumps)
}

fn merge_appended_string(existing: &str, addition: &str) -> Option<String> {
    let addition = addition.trim();
    if addition.is_empty() {
        return None;
    }
    let mut entries: Vec<&str> = existing
        .split(PATCH_ITEM_APPEND_SEP)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();
    if entries
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(addition))
    {
        return None;
    }
    entries.push(addition);
    if entries.len() > MAX_PATCH_ITEM_APPEND_ENTRIES {
        let drop_count = entries.len() - MAX_PATCH_ITEM_APPEND_ENTRIES;
        entries.drain(..drop_count);
    }
    let merged = entries.join(PATCH_ITEM_APPEND_SEP);
    if merged == existing {
        None
    } else {
        Some(merged)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmitEventRequest {
    pub kind: String,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmitEventResponse {
    pub event: GraphEventRecord,
    pub updated_nodes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListEventsQuery {
    pub after: Option<i64>,
    pub since: Option<f64>,
    pub kinds: Vec<String>,
    pub workspace: Option<String>,
    pub target: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListEventsResponse {
    pub graph: String,
    pub events: Vec<GraphEventRecord>,
    pub next_cursor: i64,
}

pub(crate) struct FoldContext<'a> {
    pub now_iso: &'a str,
    pub actor: &'a Actor,
    pub agent: Option<&'a str>,
    pub session_key: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub item_id: Option<&'a str>,
    pub payload: &'a Value,
    pub namespace: &'a str,
}

pub(crate) fn payload_field_value(payload: &Value, path: &str) -> Option<Value> {
    let mut cur = payload;
    for part in path.split('.') {
        if part.is_empty() {
            return None;
        }
        cur = cur.as_object()?.get(part)?;
    }
    match cur {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(Value::String(trimmed.to_owned()))
            }
        }
        other => Some(other.clone()),
    }
}

fn payload_mark_stale_disabled(payload: &Value) -> bool {
    payload
        .get("markStale")
        .or_else(|| payload.get("mark_stale"))
        .and_then(Value::as_bool)
        == Some(false)
}

fn resolve_event_expr(expr: &str, ctx: &FoldContext<'_>) -> Option<Value> {
    match expr {
        "$now" => Some(Value::String(ctx.now_iso.to_owned())),
        "$agent" => ctx.agent.map(|a| Value::String(a.to_owned())),
        "$actor" => Some(Value::String(ctx.actor.origin().principal.clone())),
        "$note" => payload_field_value(ctx.payload, "note"),
        "$stale_note" => {
            if payload_mark_stale_disabled(ctx.payload) {
                None
            } else {
                payload_field_value(ctx.payload, "note")
            }
        }
        other => {
            if let Some(rest) = other.strip_prefix("$payload.") {
                payload_field_value(ctx.payload, rest)
            } else {
                Some(Value::String(other.to_owned()))
            }
        }
    }
}

fn resolve_set_value(raw: &Value, ctx: &FoldContext<'_>) -> Option<Value> {
    match raw {
        Value::String(s) if s.starts_with('$') => resolve_event_expr(s, ctx),
        other => Some(other.clone()),
    }
}

fn stamp_node_provenance(
    binding: &GraphOntology,
    actor: &Actor,
    agent: Option<&str>,
    now_iso: &str,
    provenance: &mut Map<String, Value>,
) {
    provenance.insert(
        "actor".to_owned(),
        Value::String(actor.origin().principal.clone()),
    );
    if !actor.origin().token.is_empty() {
        provenance.insert(
            "token".to_owned(),
            Value::String(actor.origin().token.clone()),
        );
    }
    if let Some(a) = agent {
        provenance.insert("agent".to_owned(), Value::String(a.to_owned()));
    }
    provenance
        .entry("created_at".to_owned())
        .or_insert_with(|| Value::String(now_iso.to_owned()));
    provenance.insert("updated_at".to_owned(), Value::String(now_iso.to_owned()));
    match binding {
        GraphOntology::Pinned(r) => {
            provenance.insert("ontology_graph".to_owned(), Value::String(r.graph.clone()));
            provenance.insert("ontology_revision".to_owned(), Value::from(r.revision));
        }
        GraphOntology::Metamodel => {
            provenance.insert(
                "ontology_graph".to_owned(),
                Value::String(crate::core::ontology::METAMODEL_GRAPH.to_owned()),
            );
            provenance.insert("ontology_revision".to_owned(), Value::from(0));
        }
        GraphOntology::None | GraphOntology::Unset => {}
    }
}

fn pick_guard_category(vocab: &crate::core::vocab::Vocabulary) -> String {
    for preferred in ["gotcha", "warning", "principle", "correction"] {
        if vocab.accepts_category(preferred) {
            return preferred.to_owned();
        }
    }
    vocab.fallback().to_owned()
}

fn build_attached_node_props(
    schema: &crate::core::ontology::OntologySchema,
    node_type: &str,
    val: &Value,
    root_workspace: Option<&str>,
) -> Map<String, Value> {
    let mut props = match val {
        Value::Object(map) => map.clone(),
        Value::String(text) => {
            let mut m = Map::new();
            let declared = schema.effective_node_props(node_type);
            let mut placed = false;
            if let Some(defs) = declared {
                for key in ["description", "content", "text", "summary", "rule", "name"] {
                    if defs.contains_key(key) {
                        m.insert(key.to_owned(), Value::String(text.clone()));
                        placed = true;
                    }
                }
                for (prop_name, def) in defs {
                    if def.required
                        && def.value_type == PropertyType::String
                        && !m.contains_key(prop_name)
                    {
                        m.insert(prop_name.clone(), Value::String(text.clone()));
                        placed = true;
                    }
                }
            }
            if !placed {
                m.insert("name".to_owned(), Value::String(text.clone()));
                m.insert("description".to_owned(), Value::String(text.clone()));
            }
            m
        }
        other => {
            let mut m = Map::new();
            m.insert("value".to_owned(), other.clone());
            m
        }
    };
    if let Some(ws) = root_workspace
        && !props.contains_key("workspace")
    {
        let allow_ws = schema.is_schemaless()
            || schema
                .effective_node_props(node_type)
                .is_some_and(|defs| defs.contains_key("workspace"));
        if allow_ws {
            props.insert("workspace".to_owned(), Value::String(ws.to_owned()));
        }
    }
    props
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn emit_event(
        &self,
        permit: Permit<'_, Write>,
        req: &EmitEventRequest,
    ) -> Result<EmitEventResponse, Fault> {
        self.check_graph(permit)?;
        let kind = req.kind.trim();
        if kind.is_empty() {
            return Err(Fault::bad_request("kind must be a non-empty string"));
        }
        let payload = match &req.payload {
            Value::Null => Value::Object(Map::new()),
            Value::Object(_) => req.payload.clone(),
            _ => return Err(Fault::bad_request("payload must be a JSON object")),
        };
        let mut seen = BTreeSet::new();
        let targets: Vec<String> = req
            .targets
            .iter()
            .map(|t| t.trim())
            .filter(|t| !t.is_empty())
            .filter(|t| seen.insert((*t).to_owned()))
            .map(str::to_owned)
            .collect();
        let item_id = req
            .item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let agent = req
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let session_key = req
            .session_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let workspace = req
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let namespace = self.graph().as_str().to_owned();
        let actor = permit.actor().clone();
        let lock = format!("write:{}", sha256_hex(&namespace));
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);
        let clean_req = EmitEventRequest {
            kind: kind.to_owned(),
            targets,
            item_id,
            agent,
            session_key,
            workspace,
            payload,
        };

        let res = self
            .storage
            .with_lock(
                &lock,
                Box::pin(async {
                    match self
                        .emit_event_tx(&clean_req, &namespace, &actor, None)
                        .await
                    {
                        Ok(out) => Ok(out),
                        Err(fault) => {
                            let msg = fault.to_string();
                            if let Ok(mut guard) = held_fault.lock() {
                                *guard = Some(fault);
                            }
                            Err(StoreError::message(msg))
                        }
                    }
                }),
            )
            .await;

        let (resp, effects) = match res {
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

        self.projections
            .mark_stale(&namespace, effects.usage_changed);
        if effects.wrote_memory {
            self.reindex(&namespace);
        }

        Ok(resp)
    }

    pub(crate) async fn emit_event_tx(
        &self,
        req: &EmitEventRequest,
        namespace: &str,
        actor: &Actor,
        fallback_signal: Option<&SignalSpec>,
    ) -> Result<(EmitEventResponse, EmitEventEffects), Fault> {
        let usage_bumps = plan_usage_bumps(&req.kind, &req.targets, &req.payload)?;
        let now_iso = self.now();
        let mut signals: Vec<&SignalSpec> = self
            .ontology
            .schema
            .signals()
            .iter()
            .filter(|sig| sig.kind == req.kind)
            .collect();
        if signals.is_empty()
            && let Some(fb) = fallback_signal
        {
            signals.push(fb);
        }

        let mut targets = req.targets.clone();
        let mut item_id = req.item_id.clone();
        if !signals.is_empty() {
            for id in &mut targets {
                *id = self.kept_after_joins(id).await?;
            }
            let mut seen = BTreeSet::new();
            targets.retain(|id| seen.insert(id.clone()));
            if let Some(id) = &mut item_id {
                *id = self.kept_after_joins(id).await?;
            }
            if targets != req.targets
                && let Some(id) = &item_id
                && self.storage.node_by_id(id, None).await?.is_none()
            {
                item_id = None;
            }
        }
        let item_lost = req.item_id.is_some() && item_id.is_none();

        let ctx = FoldContext {
            now_iso: &now_iso,
            actor,
            agent: req.agent.as_deref(),
            session_key: req.session_key.as_deref(),
            workspace: req.workspace.as_deref(),
            item_id: item_id.as_deref(),
            payload: &req.payload,
            namespace,
        };

        let mut updated_ids: Vec<String> = Vec::new();
        let mut updated_set: BTreeSet<String> = BTreeSet::new();
        let mut wrote_memory = false;

        if !signals.is_empty() && !targets.is_empty() {
            let loaded = self.storage.nodes_by_ids(&targets).await?;
            let mut nodes_by_id: HashMap<String, Node> =
                loaded.into_iter().map(|n| (n.id.clone(), n)).collect();
            let mut item_cache: Option<Node> = None;
            let mut nodes_to_save: Vec<Node> = Vec::new();

            for target_id in &targets {
                let Some(mut node) = nodes_by_id.remove(target_id) else {
                    continue;
                };
                let applicable: Vec<&SignalSpec> = signals
                    .iter()
                    .copied()
                    .filter(|sig| {
                        sig.target_types.is_empty()
                            || sig.target_types.iter().any(|t| t == &node.kind)
                    })
                    .collect();
                if applicable.is_empty() {
                    continue;
                }

                let mut node_modified = false;
                let mut session_counts = Map::new();
                let root_ws = prop_str(&node.properties, "workspace")
                    .or_else(|| ctx.workspace.map(str::to_owned));

                for sig in applicable {
                    for op in &sig.ops {
                        match op {
                            FoldOp::Inc {
                                prop,
                                delta,
                                per_session,
                            } => {
                                let next = prop_i64(&node.properties, prop).saturating_add(*delta);
                                node.properties.insert(prop.clone(), Value::from(next));
                                node_modified = true;
                                if *per_session {
                                    let n = prop_i64(&session_counts, prop).saturating_add(*delta);
                                    session_counts.insert(prop.clone(), Value::from(n));
                                }
                            }
                            FoldOp::Set {
                                prop,
                                value,
                                when_present,
                            } => {
                                if let Some(cond) = when_present
                                    && resolve_event_expr(cond, &ctx).is_none()
                                {
                                    continue;
                                }
                                if let Some(resolved) = resolve_set_value(value, &ctx) {
                                    node.properties.insert(prop.clone(), resolved);
                                    node_modified = true;
                                }
                            }
                            FoldOp::Clear { prop } => {
                                if node.properties.remove(prop).is_some() {
                                    node_modified = true;
                                }
                            }
                            FoldOp::Ewma {
                                prop,
                                target,
                                alpha,
                                default,
                            } => {
                                let cur = node
                                    .properties
                                    .get(prop)
                                    .and_then(Value::as_f64)
                                    .unwrap_or(*default);
                                let next = (1.0 - *alpha) * cur + *alpha * *target;
                                let finite = if next.is_finite() { next } else { *target };
                                node.properties.insert(prop.clone(), Value::from(finite));
                                node_modified = true;
                            }
                            FoldOp::PatchItem {
                                prop,
                                payload_field,
                                append,
                            } => {
                                let Some(val) = payload_field_value(ctx.payload, payload_field)
                                else {
                                    continue;
                                };
                                if item_lost {
                                    continue;
                                }
                                let Some(iid) = ctx.item_id else {
                                    return Err(Fault::bad_request(format!(
                                        "itemId is required to patch item property {prop:?}"
                                    )));
                                };
                                let mut item = if let Some(cached) =
                                    item_cache.as_ref().filter(|n| n.id == iid)
                                {
                                    cached.clone()
                                } else {
                                    self.storage.node_by_id(iid, None).await?.ok_or_else(|| {
                                        Fault::not_found(format!("item node {iid} not found"))
                                    })?
                                };
                                let next_val = if *append {
                                    match (item.properties.get(prop), &val) {
                                        (
                                            Some(Value::String(existing)),
                                            Value::String(addition),
                                        ) if !existing.trim().is_empty() => {
                                            let Some(merged) =
                                                merge_appended_string(existing, addition)
                                            else {
                                                item_cache = Some(item);
                                                continue;
                                            };
                                            Value::String(merged)
                                        }
                                        _ => val,
                                    }
                                } else {
                                    val
                                };
                                item.properties.insert(prop.clone(), next_val);
                                item.provenance.insert(
                                    "updated_at".to_owned(),
                                    Value::String(now_iso.clone()),
                                );
                                self.ontology
                                    .schema
                                    .validate_node(&item.kind, &item.properties)
                                    .map_err(Fault::bad_request)?;
                                self.storage.set_node(&item).await?;
                                if updated_set.insert(item.id.clone()) {
                                    updated_ids.push(item.id.clone());
                                }
                                item_cache = Some(item);
                            }
                            FoldOp::AttachEdge {
                                edge,
                                node_type,
                                content_field,
                                target,
                            } => {
                                let Some(val) = payload_field_value(ctx.payload, content_field)
                                else {
                                    continue;
                                };

                                let (new_id, new_kind) = match node_type.as_deref() {
                                    None => {
                                        let Some(content) =
                                            val.as_str().map(str::trim).filter(|s| !s.is_empty())
                                        else {
                                            return Err(Fault::bad_request(format!(
                                                "payload.{content_field} must be a non-empty string"
                                            )));
                                        };
                                        let category = pick_guard_category(&self.vocab);
                                        let mem_id = self
                                            .write_signal_memory(
                                                content,
                                                &category,
                                                &req.kind,
                                                root_ws.clone(),
                                                &node.id,
                                                &ctx,
                                            )
                                            .await?;
                                        wrote_memory = true;
                                        (mem_id, category)
                                    }
                                    Some(nt) if self.vocab.accepts_category(nt) => {
                                        let Some(content) =
                                            val.as_str().map(str::trim).filter(|s| !s.is_empty())
                                        else {
                                            return Err(Fault::bad_request(format!(
                                                "payload.{content_field} must be a non-empty string"
                                            )));
                                        };
                                        let mem_id = self
                                            .write_signal_memory(
                                                content,
                                                nt,
                                                &req.kind,
                                                root_ws.clone(),
                                                &node.id,
                                                &ctx,
                                            )
                                            .await?;
                                        wrote_memory = true;
                                        (mem_id, nt.to_owned())
                                    }
                                    Some(nt) => {
                                        let props = build_attached_node_props(
                                            &self.ontology.schema,
                                            nt,
                                            &val,
                                            root_ws.as_deref(),
                                        );
                                        self.ontology
                                            .schema
                                            .validate_node(nt, &props)
                                            .map_err(Fault::bad_request)?;
                                        let mut provenance = Map::new();
                                        stamp_node_provenance(
                                            &self.ontology_binding,
                                            ctx.actor,
                                            ctx.agent,
                                            ctx.now_iso,
                                            &mut provenance,
                                        );
                                        let added = self
                                            .storage
                                            .add_node(Node {
                                                id: String::new(),
                                                kind: nt.to_owned(),
                                                properties: props,
                                                content: None,
                                                valid_at: None,
                                                invalid_at: None,
                                                provenance,
                                            })
                                            .await?;
                                        (added.id, added.kind)
                                    }
                                };

                                let (src_id, src_kind) = match (target, ctx.item_id) {
                                    (FoldAttachTarget::Item, Some(iid)) => {
                                        let item = if let Some(cached) =
                                            item_cache.as_ref().filter(|n| n.id == iid)
                                        {
                                            cached.clone()
                                        } else {
                                            let fetched = self
                                                .storage
                                                .node_by_id(iid, None)
                                                .await?
                                                .ok_or_else(|| {
                                                    Fault::not_found(format!(
                                                        "item node {iid} not found"
                                                    ))
                                                })?;
                                            item_cache = Some(fetched.clone());
                                            fetched
                                        };
                                        (item.id, item.kind)
                                    }
                                    _ => (node.id.clone(), node.kind.clone()),
                                };

                                let resolved_edge = if node_type.is_none()
                                    && self
                                        .ontology
                                        .schema
                                        .validate_edge(edge, &src_kind, &new_kind, &Map::new())
                                        .is_err()
                                {
                                    self.ontology
                                        .schema
                                        .composite_spec()
                                        .and_then(|comp| {
                                            comp.guard_edges.into_iter().find(|ek| {
                                                self.ontology
                                                    .schema
                                                    .validate_edge(
                                                        ek,
                                                        &src_kind,
                                                        &new_kind,
                                                        &Map::new(),
                                                    )
                                                    .is_ok()
                                            })
                                        })
                                        .unwrap_or_else(|| edge.clone())
                                } else {
                                    edge.clone()
                                };

                                self.ontology
                                    .schema
                                    .validate_edge(
                                        &resolved_edge,
                                        &src_kind,
                                        &new_kind,
                                        &Map::new(),
                                    )
                                    .map_err(Fault::bad_request)?;
                                let mut provenance = Map::new();
                                stamp_node_provenance(
                                    &self.ontology_binding,
                                    ctx.actor,
                                    ctx.agent,
                                    ctx.now_iso,
                                    &mut provenance,
                                );
                                self.storage
                                    .add_edge(Edge {
                                        id: String::new(),
                                        kind: resolved_edge,
                                        from: src_id,
                                        to: new_id,
                                        properties: Map::new(),
                                        valid_at: None,
                                        invalid_at: None,
                                        provenance,
                                    })
                                    .await?;
                            }
                        }
                    }
                }

                if !session_counts.is_empty() {
                    self.replace_session_counts(&mut node, session_counts, &ctx)
                        .await?;
                }

                if node_modified {
                    node.provenance
                        .insert("updated_at".to_owned(), Value::String(now_iso.clone()));
                    self.ontology
                        .schema
                        .validate_node(&node.kind, &node.properties)
                        .map_err(Fault::bad_request)?;
                    if updated_set.insert(node.id.clone()) {
                        updated_ids.push(node.id.clone());
                    }
                    nodes_to_save.push(node);
                }
            }

            if !nodes_to_save.is_empty() {
                self.storage.set_nodes_batch(&nodes_to_save).await?;
            }
        }

        let event = self
            .storage
            .record_graph_event(&GraphEventWrite {
                at_iso: now_iso,
                kind: req.kind.clone(),
                actor: actor.origin().principal.clone(),
                agent: req.agent.clone(),
                session_key: req.session_key.clone(),
                workspace: req.workspace.clone(),
                targets,
                payload: req.payload.clone(),
            })
            .await?;

        if !usage_bumps.delivered.is_empty() {
            self.storage
                .bump_usage(&usage_bumps.delivered, UsageField::Delivered)
                .await?;
        }
        if !usage_bumps.judged.is_empty() {
            self.storage
                .bump_usage(&usage_bumps.judged, UsageField::Judged)
                .await?;
        }
        if !usage_bumps.used.is_empty() {
            self.storage
                .bump_usage(&usage_bumps.used, UsageField::Used)
                .await?;
        }
        if !usage_bumps.misleading.is_empty() {
            self.storage
                .bump_usage(&usage_bumps.misleading, UsageField::Misleading)
                .await?;
        }

        Ok((
            EmitEventResponse {
                event,
                updated_nodes: updated_ids,
            },
            EmitEventEffects {
                wrote_memory,
                usage_changed: usage_bumps.into_ids(),
            },
        ))
    }

    async fn replace_session_counts(
        &self,
        node: &mut Node,
        counts: Map<String, Value>,
        ctx: &FoldContext<'_>,
    ) -> Result<(), Fault> {
        let Some(session) = ctx
            .session_key
            .filter(|s| s.strip_prefix("playbook:") != Some(node.id.as_str()))
        else {
            return Ok(());
        };
        let key = |id: &str| {
            format!(
                "{}\u{0}session_counts\u{0}{}\u{0}{session}\u{0}{id}",
                ctx.namespace,
                ctx.actor.origin().principal,
            )
        };
        let mut ids = self.joined_into(&node.id).await?;
        ids.push(node.id.clone());
        for id in ids {
            let key = key(&id);
            let Some(prev) = self
                .storage
                .idem_get(&key)
                .await?
                .and_then(|raw| serde_json::from_str::<Map<String, Value>>(&raw).ok())
            else {
                continue;
            };
            for prop in prev.keys() {
                let cur = prop_i64(&node.properties, prop);
                let back = prop_i64(&prev, prop).min(cur.max(0));
                node.properties
                    .insert(prop.clone(), Value::from(cur.saturating_sub(back)));
            }
            self.storage.idem_put(&key, "{}").await?;
        }
        self.storage
            .idem_put(&key(&node.id), &Value::Object(counts).to_string())
            .await?;
        Ok(())
    }

    fn join_key(&self, link: &str, id: &str) -> String {
        format!("{}\u{0}{link}\u{0}{id}", self.graph().as_str())
    }

    async fn joined_into(&self, id: &str) -> Result<Vec<String>, Fault> {
        let raw = self.storage.idem_get(&self.join_key("joined", id)).await?;
        Ok(raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    pub(crate) async fn kept_after_joins(&self, id: &str) -> Result<String, Fault> {
        let asked = [id.to_owned()];
        let mut last = id.to_owned();
        for _ in 0..MAX_JOINS {
            let Some(kept) = self.storage.idem_get(&self.join_key("kept", &last)).await? else {
                break;
            };
            last = kept;
        }
        if last != id && self.storage.latest_nodes_by_ids(&asked).await?.is_empty() {
            return Ok(id.to_owned());
        }
        Ok(last)
    }

    pub(crate) async fn record_join(&self, kept: &str, gone: &str) -> Result<(), Fault> {
        let mut joined = self.joined_into(kept).await?;
        joined.extend(self.joined_into(gone).await?);
        joined.push(gone.to_owned());
        self.storage
            .idem_put(
                &self.join_key("joined", kept),
                &Value::from(joined).to_string(),
            )
            .await?;
        self.storage
            .idem_put(&self.join_key("kept", gone), kept)
            .await?;
        Ok(())
    }

    async fn write_signal_memory(
        &self,
        content: &str,
        category: &str,
        signal_kind: &str,
        workspace: Option<String>,
        target_id: &str,
        ctx: &FoldContext<'_>,
    ) -> Result<String, Fault> {
        let importance = score_importance_in(content, category, &self.vocab, &[]);
        let session_key = ctx
            .session_key
            .map(str::to_owned)
            .unwrap_or_else(|| format!("event:{signal_kind}:{target_id}"));
        let source = if signal_kind.starts_with("playbook.") {
            "playbook_report".to_owned()
        } else {
            format!("event:{signal_kind}")
        };
        let mut envelope = compose_memory_envelope_in(
            &MemoryWriteInput {
                content: content.to_owned(),
                category: category.to_owned(),
                source,
                namespace: ctx.namespace.to_owned(),
                workspace,
                importance: Some(importance),
                agent: ctx.agent.map(str::to_owned),
                actor: Some(ctx.actor.clone()),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: ctx.now_iso.to_owned(),
                session_key,
            },
            &self.vocab,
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

        self.storage
            .write_memory(sealed_to_memory_write(&envelope))
            .await?;
        Ok(envelope.frontmatter.id().unwrap_or_default().to_owned())
    }

    pub async fn list_events(
        &self,
        permit: Permit<'_, Read>,
        query: &ListEventsQuery,
    ) -> Result<ListEventsResponse, Fault> {
        self.check_graph(permit)?;
        let after_id = query.after.unwrap_or(0);
        if after_id < 0 {
            return Err(Fault::bad_request(format!(
                "after must be non-negative, got {after_id}"
            )));
        }
        let limit = query
            .limit
            .unwrap_or(DEFAULT_EVENTS_LIMIT)
            .clamp(1, MAX_EVENTS_LIMIT);
        let kinds: Vec<String> = query
            .kinds
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
            .collect();
        let workspace = query
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let target_id = query
            .target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let events = self
            .storage
            .list_graph_events(&GraphEventQuery {
                reader: permit.actor().origin().principal,
                after_id,
                since: query.since,
                kinds,
                workspace,
                target_id,
                limit,
            })
            .await?;
        let next_cursor = events.last().map_or(after_id, |ev| ev.id);
        Ok(ListEventsResponse {
            graph: self.graph().as_str().to_owned(),
            events,
            next_cursor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::merge_appended_string;

    #[test]
    fn merge_appended_string_appends_dedupes_and_caps_at_five() {
        assert_eq!(
            merge_appended_string("Recovery A", "Recovery B"),
            Some("Recovery A | Recovery B".to_owned())
        );
        assert_eq!(
            merge_appended_string("Recovery A | Recovery B", "  recovery b  "),
            None
        );
        assert_eq!(merge_appended_string("Recovery A", "   "), None);
        assert_eq!(
            merge_appended_string("R1 | R2 | R3 | R4 | R5", "R6"),
            Some("R2 | R3 | R4 | R5 | R6".to_owned())
        );
        assert_eq!(merge_appended_string("R1 | R2 | R3 | R4 | R5", "r1"), None);
        assert_eq!(
            merge_appended_string("R2 | R3 | R4 | R5 | R6", "R1"),
            Some("R3 | R4 | R5 | R6 | R1".to_owned())
        );
    }
}
