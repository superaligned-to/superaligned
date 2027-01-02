use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

use crate::core::access::{Permit, Read};
use crate::core::code_anchor::{CodeAnchors, code_anchors};
use crate::core::json::num;
use crate::core::rank::{DroppedCandidate, Ranked, Ranking, SAVED_TURN, SavedTurns, diversify};
use crate::core::source::MemorySource;
use crate::core::temporal::{iso_instant, parse_as_of_timestamp};
use crate::core::types::MemoryFile;
use crate::service::embeddings::RECALL_WAIT;
use crate::service::fault::Fault;
use crate::service::service::{
    MemoryService, RankIn, RankOut, Stages, TASK_SLOT_EVERY, combine_query_with_task, require_text,
};
use crate::store::port::{RecallEventRecord, StorageLike};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::memory::ctxpack::estimate_tokens;
use crate::memory::recall::{
    PackDeps, RecallRequest, RecallResult, RecalledRelation, SOURCE_RADIUS, admits_role,
    admits_task_scope, cap_of, channels::plan_channels, mmr_depth, pack, pack_without_context,
    seed_width, weights, written_in_session,
};

use super::recall_json::recall_json;
use super::settings::{
    RecallOverrides, ResolvedSettings, TaskContextMode, TraceDetail, graph_options_of,
    recall_settings,
};

#[derive(Clone, Debug)]
pub struct RecallIn {
    pub prompt: Option<Value>,
    pub session_key: Option<Value>,

    pub overrides: RecallOverrides,
    pub as_of: Option<String>,
    pub with_memories: bool,
    pub workspace: Option<String>,
    pub principal: Option<String>,
    pub agent: Option<String>,
    pub agent_id: Option<String>,
}

impl RecallIn {
    #[must_use]
    pub fn new(prompt: &str) -> Self {
        Self {
            prompt: Some(Value::String(prompt.to_owned())),
            session_key: None,

            overrides: RecallOverrides::default(),
            as_of: None,
            with_memories: false,
            workspace: None,
            principal: None,
            agent: None,
            agent_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecalledMemory {
    pub id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<RecalledRelation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

fn relation_json(rel: &RecalledRelation) -> Value {
    let mut fields = Map::new();
    fields.insert("edge".to_owned(), Value::String(rel.edge.clone()));
    fields.insert("target".to_owned(), Value::String(rel.target.clone()));
    if let Some(label) = &rel.target_label {
        fields.insert("targetLabel".to_owned(), Value::String(label.clone()));
    }
    Value::Object(fields)
}

fn recalled_memory_json(mem: &RecalledMemory) -> Value {
    let mut fields = Map::new();
    fields.insert("id".to_owned(), Value::String(mem.id.clone()));
    fields.insert("content".to_owned(), Value::String(mem.content.clone()));
    if let Some(category) = &mem.category {
        fields.insert("category".to_owned(), Value::String(category.clone()));
    }
    if let Some(entity_ref) = &mem.entity_ref {
        fields.insert("entityRef".to_owned(), Value::String(entity_ref.clone()));
    }
    if let Some(workspace) = &mem.workspace {
        fields.insert("workspace".to_owned(), Value::String(workspace.clone()));
    }
    if let Some(scope) = &mem.scope {
        fields.insert("scope".to_owned(), Value::String(scope.clone()));
    }
    if let Some(thread_id) = &mem.thread_id {
        fields.insert("threadId".to_owned(), Value::String(thread_id.clone()));
    }
    if !mem.source_sessions.is_empty() {
        fields.insert(
            "sourceSessions".to_owned(),
            Value::Array(
                mem.source_sessions
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if let Some(agent) = &mem.agent {
        fields.insert("agent".to_owned(), Value::String(agent.clone()));
    }
    if !mem.tags.is_empty() {
        fields.insert(
            "tags".to_owned(),
            Value::Array(mem.tags.iter().cloned().map(Value::String).collect()),
        );
    }
    if !mem.relations.is_empty() {
        fields.insert(
            "relations".to_owned(),
            Value::Array(mem.relations.iter().map(relation_json).collect()),
        );
    }
    for (k, v) in [
        ("codePaths", &mem.code_paths),
        ("codeSymbols", &mem.code_symbols),
    ] {
        if !v.is_empty() {
            fields.insert(
                k.to_owned(),
                Value::Array(v.iter().cloned().map(Value::String).collect()),
            );
        }
    }
    if mem.pinned {
        fields.insert("pinned".to_owned(), Value::Bool(true));
    }
    Value::Object(fields)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecalledPlaybook {
    pub id: String,
    pub node_type: String,
    pub name: String,
    pub lifecycle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    pub context: String,
}

fn recalled_playbook_json(pb: &RecalledPlaybook) -> Value {
    let mut fields = Map::new();
    fields.insert("id".to_owned(), Value::String(pb.id.clone()));
    fields.insert("nodeType".to_owned(), Value::String(pb.node_type.clone()));
    fields.insert("name".to_owned(), Value::String(pb.name.clone()));
    fields.insert("lifecycle".to_owned(), Value::String(pb.lifecycle.clone()));
    if let Some(reason) = &pb.stale_reason {
        fields.insert("staleReason".to_owned(), Value::String(reason.clone()));
    }
    fields.insert("context".to_owned(), Value::String(pb.context.clone()));
    Value::Object(fields)
}

#[derive(Clone, Debug)]
pub struct RecallOut {
    pub result: RecallResult,
    pub settings: ResolvedSettings,
    pub trace: TraceDetail,
    pub stages: Stages,
    pub memories: Option<Vec<RecalledMemory>>,
    pub playbooks: Option<Vec<RecalledPlaybook>>,
    pub same_session_ids: Vec<String>,
}

impl RecallOut {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut out = recall_json(&self.result, &self.settings, self.trace);
        if let (Some(list), Value::Object(fields)) = (&self.memories, &mut out) {
            let items = list.iter().map(recalled_memory_json).collect();
            fields.insert("memories".to_owned(), Value::Array(items));
        }
        if let (Some(list), Value::Object(fields)) = (&self.playbooks, &mut out)
            && !list.is_empty()
        {
            let items = list.iter().map(recalled_playbook_json).collect();
            fields.insert("playbooks".to_owned(), Value::Array(items));
        }
        if let (false, Value::Object(fields)) = (self.same_session_ids.is_empty(), &mut out) {
            let ids = self
                .same_session_ids
                .iter()
                .cloned()
                .map(Value::String)
                .collect();
            fields.insert("sameSessionIds".to_owned(), Value::Array(ids));
        }
        if self.trace != TraceDetail::Off
            && let Value::Object(fields) = &mut out
        {
            let stages = self
                .stages
                .iter()
                .map(|(name, ms)| ((*name).to_owned(), num(*ms)))
                .collect();
            fields.insert("stagesMs".to_owned(), Value::Object(stages));
        }
        out
    }
}

fn scope_role_rejection(
    file: &MemoryFile,
    session_key: Option<&str>,
    agent_id: Option<&str>,
) -> Option<&'static str> {
    if !admits_task_scope(file, session_key) {
        return Some("task_scope");
    }
    if !admits_role(file, agent_id) {
        return Some("role_scope");
    }
    None
}

fn filter_ranking_scope_and_role(
    ranking: &mut Ranking,
    session_key: Option<&str>,
    agent_id: Option<&str>,
    mmr_lambda: f64,
    depth: i64,
) {
    let mut dropped_ids: HashSet<String> = HashSet::new();
    let before_picked = ranking.picked.len();
    for list in [&mut ranking.ranked, &mut ranking.picked] {
        list.retain(|r| {
            let Some(reason) = scope_role_rejection(&r.file, session_key, agent_id) else {
                return true;
            };
            if let Some(id) = r.file.frontmatter.id()
                && dropped_ids.insert(id.to_owned())
            {
                ranking.dropped.push(DroppedCandidate {
                    id: id.to_owned(),
                    reason: reason.to_owned(),
                });
            }
            false
        });
    }
    if ranking.picked.len() < before_picked && ranking.ranked.len() > ranking.picked.len() {
        ranking.picked = diversify(&ranking.ranked, mmr_lambda, depth);
    }
}

fn drop_same_session(ranking: &mut Ranking, session: &str) -> Vec<String> {
    let mut gone: BTreeSet<String> = BTreeSet::new();
    for list in [&mut ranking.ranked, &mut ranking.picked] {
        list.retain(|r| {
            if !written_in_session(&r.file, session) {
                return true;
            }
            if let Some(id) = r.file.frontmatter.id() {
                gone.insert(id.to_owned());
            }
            false
        });
    }
    ranking
        .dropped
        .extend(gone.iter().map(|id| DroppedCandidate {
            id: id.clone(),
            reason: "same_session".to_owned(),
        }));
    gone.into_iter().collect()
}

fn add_task_ranking(own: &mut Ranking, task: Ranking, limit: Option<i64>) {
    let id_of = |r: &Ranked| r.file.frontmatter.id().unwrap_or_default().to_owned();
    let picked: HashSet<String> = own.picked.iter().map(id_of).collect();
    let contradicted: HashSet<&str> = own
        .dropped
        .iter()
        .filter(|d| d.reason == "contradicted")
        .map(|d| d.id.as_str())
        .collect();
    let mut added: Vec<Ranked> = task
        .picked
        .into_iter()
        .filter(|r| {
            let id = id_of(r);
            !picked.contains(&id) && !contradicted.contains(id.as_str())
        })
        .collect();
    if let Some(limit) = limit.and_then(|n| usize::try_from(n).ok()) {
        let share = added.len().min(limit / TASK_SLOT_EVERY);
        own.picked.truncate(limit - share);
        added.truncate(limit - own.picked.len());
    }
    let mut ranked: HashSet<String> = own.ranked.iter().map(id_of).collect();
    own.ranked
        .extend(added.iter().filter(|r| ranked.insert(id_of(r))).cloned());
    own.picked.extend(added);

    for (hits, more) in [
        (&mut own.lexical, task.lexical),
        (&mut own.merged, task.merged),
    ] {
        let known: HashSet<String> = hits.iter().map(|h| h.id.clone()).collect();
        hits.extend(more.into_iter().filter(|h| !known.contains(&h.id)));
    }
    own.walk.extend(task.walk);
    own.expanded_count = own.expanded_count.max(task.expanded_count);
    let mut settled = ranked;
    own.dropped.extend(task.dropped);
    own.dropped.retain(|d| settled.insert(d.id.clone()));
}

async fn rank_statements<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    rank_in: &RankIn,
) -> Result<RankOut, Fault> {
    let mut out = svc.rank(p, rank_in).await?;
    let ranking = &out.ranking;
    let saved = |id: &str| out.proj.admission.is_saved_turn(id);
    if !ranking.lexical.iter().any(|hit| saved(&hit.id))
        && !ranking.dropped.iter().any(|d| saved(&d.id))
        && !ranking
            .picked
            .iter()
            .any(|r| r.file.frontmatter.id().is_some_and(saved))
    {
        return Ok(out);
    }
    let remembered = RankIn {
        saved_turns: SavedTurns::Hide,
        ..rank_in.clone()
    };
    let mut first = svc.rank(p, &remembered).await?.ranking;
    if !first.picked.is_empty() {
        first.ranked.truncate(1);
        first.picked.truncate(1);
        add_task_ranking(&mut first, out.ranking, None);
        out.ranking = first;
    }
    Ok(out)
}

pub async fn recall<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    req: &RecallIn,
) -> Result<RecallOut, Fault> {
    let namespace = p.graph().as_str();
    let missing = Value::Null;
    require_text("prompt", req.prompt.as_ref().unwrap_or(&missing))?;
    if let Some(key) = &req.session_key {
        require_text("sessionKey", key)?;
    }
    let raw_prompt = req
        .prompt
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or_default();
    let session_key_trimmed = req
        .session_key
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let actor = p.actor().origin().principal;
    let now_ms = (svc.clock().wall_ms)();
    if req.overrides.task_context == Some(TaskContextMode::Record)
        && let Some(session) = session_key_trimmed
    {
        svc.task_context().note(
            &actor,
            session,
            req.workspace.as_deref(),
            raw_prompt,
            now_ms,
        );
    }
    let task_prompt = (req.overrides.task_context == Some(TaskContextMode::Use))
        .then(|| {
            svc.task_context().prompt_for(
                &actor,
                session_key_trimmed,
                req.workspace.as_deref(),
                now_ms,
            )
        })
        .flatten()
        .map(|task| combine_query_with_task(raw_prompt, &task))
        .filter(|combined| combined != raw_prompt);
    let settings = recall_settings(&req.overrides);
    let as_of_ms = match &req.as_of {
        None => None,
        Some(raw) => Some(parse_as_of_timestamp(raw).map_err(|e| Fault::range(e.message()))?),
    };
    let limit = cap_of(settings.limit as i64);
    let rreq = RecallRequest {
        prompt: raw_prompt.to_owned(),
        namespace: namespace.to_owned(),
        as_of_ms,
        limit,
        budget_chars: (settings.budget_tokens * 4.0) as i64,
        budget_tokens: settings.budget_tokens as i64,
        trace: req.overrides.trace,
        include_derived: req.overrides.include_derived,
        include_archived: req.overrides.include_archived,
        workspace: req.workspace.clone(),
        strict_workspace: settings.strict_workspace,
        min_relevance: settings.min_relevance,
        principal: req.principal.clone(),
    };
    let graph_options = graph_options_of(&settings, req.overrides.max_nodes);
    let rank_in = RankIn {
        prompt: raw_prompt.to_owned(),
        as_of_ms,
        width: seed_width(limit, rreq.budget_tokens),
        depth: mmr_depth(limit, rreq.budget_tokens),
        include_derived: rreq.include_derived,
        include_archived: rreq.include_archived,
        include_candidates: req.overrides.include_candidates,
        workspace: rreq.workspace.clone(),
        strict_workspace: rreq.strict_workspace,
        min_relevance: rreq.min_relevance,
        principal: rreq.principal.clone(),
        saved_turns: SavedTurns::HideQuestions,
        graph: graph_options,
        weights: weights(settings.mmr_lambda, req.workspace.as_deref()),
        vectors_until: Instant::now() + RECALL_WAIT,
    };
    let task_rank_in = task_prompt.as_ref().map(|prompt| RankIn {
        prompt: prompt.clone(),
        ..rank_in.clone()
    });
    let (ranked, task_ranked) = tokio::try_join!(rank_statements(svc, p, &rank_in), async {
        match &task_rank_in {
            Some(task) => rank_statements(svc, p, task).await.map(Some),
            None => Ok(None),
        }
    })?;
    let RankOut {
        mut ranking,
        proj,
        mut laps,
    } = ranked;
    if let Some(task) = task_ranked {
        add_task_ranking(&mut ranking, task.ranking, limit);
    }
    let agent_id_trimmed = req
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let depth = mmr_depth(limit, rreq.budget_tokens);
    let own_session = session_key_trimmed.filter(|_| req.overrides.exclude_same_session);
    let mut same_session_ids =
        own_session.map_or_else(Vec::new, |session| drop_same_session(&mut ranking, session));
    filter_ranking_scope_and_role(
        &mut ranking,
        session_key_trimmed,
        agent_id_trimmed,
        settings.mmr_lambda,
        depth,
    );
    if ranking.picked.is_empty() && ranking.dropped.iter().any(|d| d.reason == SAVED_TURN) {
        let everything = RankIn {
            saved_turns: SavedTurns::Keep,
            ..rank_in
        };
        ranking = svc.rank(p, &everything).await?.ranking;
        if let Some(session) = own_session {
            same_session_ids = drop_same_session(&mut ranking, session);
        }
        filter_ranking_scope_and_role(
            &mut ranking,
            session_key_trimmed,
            agent_id_trimmed,
            settings.mmr_lambda,
            depth,
        );
    }
    let include_context = req.overrides.include_context.unwrap_or(true);
    let sources = if include_context && req.overrides.include_source.unwrap_or(true) {
        let ids: Vec<String> = ranking
            .ranked
            .iter()
            .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
            .collect();
        Some(svc.storage.source_nodes(&ids, SOURCE_RADIUS).await?)
    } else {
        None
    };
    laps.lap("sources");
    let has_flat_memories = !ranking.picked.is_empty();
    let planned_channels = plan_channels(
        proj.channels(),
        &rreq,
        task_prompt.as_deref(),
        Some(&proj.aliases),
        req.overrides.include_playbooks,
        req.overrides.channels.as_deref(),
        req.overrides.context_tags.as_ref(),
        has_flat_memories,
    );
    let mut pack_req = rreq.clone();
    if !planned_channels.selected.is_empty() {
        pack_req.budget_chars = rreq
            .budget_chars
            .saturating_sub(i64::try_from(planned_channels.reserved_chars).unwrap_or(i64::MAX))
            .max(0);
        pack_req.budget_tokens = rreq
            .budget_tokens
            .saturating_sub(i64::try_from(planned_channels.reserved_tokens).unwrap_or(i64::MAX))
            .max(0);
    }
    let mut result = {
        let scope_role_admit = |file: &MemoryFile| {
            scope_role_rejection(file, session_key_trimmed, agent_id_trimmed).is_none()
        };
        let pack_deps = PackDeps {
            source: &proj.snap,
            graph: Some(proj.graph()),
            aliases: Some(&proj.aliases),
            entities: include_context.then(|| proj.entity_index()),
            scope_index: Some(proj.scope_index()),
            vocab: svc.vocab(),
            admit: Some(&scope_role_admit),
        };
        if include_context {
            pack(&pack_deps, &pack_req, ranking, sources.as_deref())
        } else {
            pack_without_context(&pack_deps, &pack_req, ranking)
        }
    };
    if planned_channels.truncated {
        result.truncated = true;
    }
    result.telemetry.filtered_by_ratio_gate = planned_channels.ratio_gated;
    if !planned_channels.selected.is_empty() {
        result.playbook_ids = planned_channels
            .selected
            .iter()
            .filter(|sel| sel.is_composite)
            .map(|sel| sel.item.root.id.clone())
            .collect();
        if include_context {
            result.context = if result.context.is_empty() {
                planned_channels.context_block.clone()
            } else {
                format!(
                    "{}\n\n---\n\n{}",
                    planned_channels.context_block, result.context
                )
            };
            result.telemetry.tokens_injected = estimate_tokens(&result.context);
        } else {
            result.telemetry.tokens_injected = result
                .telemetry
                .tokens_injected
                .saturating_add(estimate_tokens(&planned_channels.context_block));
        }
    }
    laps.lap("assembly");
    let accessed = iso_instant((svc.clock().wall_ms)()).unwrap_or_default();
    let memory_ids: Vec<String> = result
        .included_memories
        .iter()
        .map(|m| m.id.clone())
        .collect();
    let event = RecallEventRecord {
        at_iso: accessed.clone(),
        actor: p.actor().origin().principal.clone(),
        agent: req
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        session_key: req
            .session_key
            .as_ref()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        workspace: req
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        memory_ids: memory_ids.clone(),
        playbook_ids: result.playbook_ids.clone(),
        telemetry: serde_json::to_value(result.telemetry).ok(),
    };
    svc.record_recall_event(accessed, memory_ids, event);
    laps.lap("queue");
    let memories = req.with_memories.then(|| {
        result
            .included_memories
            .iter()
            .filter_map(|m| {
                let file = proj.snap.get_memory_by_id(&m.id)?;
                let field = |k: &str| {
                    file.frontmatter
                        .get(k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                };
                let kept = file
                    .frontmatter
                    .get("structuredAttributes")
                    .and_then(|a| a.get("anchorsKept"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let anchors = if kept {
                    CodeAnchors::default()
                } else {
                    code_anchors(&file.content)
                };
                Some(RecalledMemory {
                    id: m.id.clone(),
                    content: file.content,
                    category: file
                        .frontmatter
                        .category_name()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    entity_ref: field("entityRef"),
                    workspace: field("workspace"),
                    scope: field("scope"),
                    thread_id: field("threadId"),
                    source_sessions: {
                        let mut seen = HashSet::new();
                        file.frontmatter
                            .get("sources")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|src| src.get("sessionKey").and_then(Value::as_str))
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && seen.insert((*s).to_owned()))
                            .map(str::to_owned)
                            .collect()
                    },
                    agent: field("agent"),
                    tags: file
                        .frontmatter
                        .get("tags")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    relations: result.relations.get(&m.id).cloned().unwrap_or_default(),
                    code_paths: anchors.paths,
                    code_symbols: anchors.symbols,
                    pinned: file.frontmatter.get("pinned") == Some(&Value::Bool(true)),
                })
            })
            .collect()
    });
    let composite_selected: Vec<_> = planned_channels
        .selected
        .iter()
        .filter(|sel| sel.is_composite)
        .collect();
    let playbooks = (req.with_memories && !composite_selected.is_empty()).then(|| {
        composite_selected
            .iter()
            .map(|sel| RecalledPlaybook {
                id: sel.item.root.id.clone(),
                node_type: sel.item.root.kind.clone(),
                name: sel.item.name.clone(),
                lifecycle: sel.item.lifecycle.clone(),
                stale_reason: sel.item.stale_reason.clone(),
                context: if include_context {
                    sel.block.clone()
                } else {
                    sel.item.rendered_block.clone()
                },
            })
            .collect()
    });
    Ok(RecallOut {
        result,
        settings,
        trace: if !req.overrides.trace {
            TraceDetail::Off
        } else if req.with_memories && !include_context && !req.overrides.full_trace {
            TraceDetail::Compact
        } else {
            TraceDetail::Full
        },
        stages: laps.stages,
        memories,
        playbooks,
        same_session_ids,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::*;
    use crate::core::access::{Access, GraphName};
    use crate::core::compat::Env;
    use crate::core::entity_alias::AliasEntry;
    use crate::core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite, SourceNode};
    use crate::service::config::parse_config;
    use crate::service::service::ServiceDeps;
    use crate::store::port::{LockedWork, MemoryPatch, StoreError};

    struct MockRecallStorage {
        memories: Vec<MemoryFile>,
        source_calls: AtomicUsize,
        accessed: Mutex<Vec<String>>,
    }

    impl MockRecallStorage {
        fn new(memories: Vec<MemoryFile>) -> Self {
            Self {
                memories,
                source_calls: AtomicUsize::new(0),
                accessed: Mutex::new(Vec::new()),
            }
        }
    }

    impl StorageLike for MockRecallStorage {
        async fn aliases(&self, _namespace: &str) -> Result<Vec<AliasEntry>, StoreError> {
            Ok(Vec::new())
        }

        async fn idem_get(&self, _fp: &str) -> Result<Option<String>, StoreError> {
            Ok(None)
        }

        async fn idem_put(&self, _fp: &str, _body: &str) -> Result<(), StoreError> {
            Ok(())
        }

        fn with_lock<'a, T: Send + 'a>(
            &'a self,
            _key: &'a str,
            work: LockedWork<'a, T>,
        ) -> LockedWork<'a, T> {
            work
        }

        async fn write_memory(&self, _write: MemoryWrite) -> Result<PathBuf, StoreError> {
            Ok(PathBuf::new())
        }

        async fn get_memory_by_id(
            &self,
            id: &str,
            _namespace: Option<&str>,
        ) -> Result<Option<MemoryFile>, StoreError> {
            Ok(self
                .memories
                .iter()
                .find(|m| m.frontmatter.id() == Some(id))
                .cloned())
        }

        async fn read_all_memories(
            &self,
            namespace: Option<&str>,
        ) -> Result<Vec<MemoryFile>, StoreError> {
            Ok(self
                .memories
                .iter()
                .filter(|m| {
                    namespace.is_none_or(|ns| {
                        m.frontmatter.get("namespace").and_then(Value::as_str) == Some(ns)
                    })
                })
                .cloned()
                .collect())
        }

        async fn update_memory(
            &self,
            _id: &str,
            _patch: &MemoryPatch,
            _clear: &[&str],
        ) -> Result<Option<MemoryFile>, StoreError> {
            Ok(None)
        }

        async fn record_access(&self, id: &str, _at_iso: &str) -> Result<(), StoreError> {
            self.accessed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(id.to_owned());
            Ok(())
        }

        async fn record_recurrence(&self, _id: &str, _at_iso: &str) -> Result<(), StoreError> {
            Ok(())
        }

        async fn source_nodes(
            &self,
            _ids: &[String],
            _radius: i64,
        ) -> Result<Vec<SourceNode>, StoreError> {
            self.source_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    fn make_mem(id: &str, content: &str, extra: &[(&str, Value)]) -> MemoryFile {
        let mut fm = MemoryFrontmatter::new(
            id,
            "fact",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "default",
        );
        for (k, v) in extra {
            fm.set(*k, v.clone());
        }
        MemoryFile {
            locator: format!("default/memories/2026-03-01/{id}.md"),
            frontmatter: fm,
            content: content.to_owned(),
        }
    }

    #[tokio::test]
    async fn include_context_false_returns_empty_context_with_memories_relations_and_rank_stage() {
        let links = serde_json::json!([{"kind": "supports", "targetId": "m2"}]);
        let storage = Arc::new(MockRecallStorage::new(vec![
            make_mem(
                "m1",
                "staging cluster runs on port 3000",
                &[
                    ("entityRef", Value::String("svc-staging".to_owned())),
                    ("links", links),
                ],
            ),
            make_mem(
                "m2",
                "staging cluster uses postgres 16",
                &[("entityRef", Value::String("svc-staging".to_owned()))],
            ),
            make_mem(
                "m3",
                "owned by platform reliability engineering",
                &[("entityRef", Value::String("svc-staging".to_owned()))],
            ),
        ]));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();

        let mut req = RecallIn::new("staging cluster port");
        req.with_memories = true;
        req.overrides.include_context = Some(false);
        req.overrides.trace = true;

        let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let out = recall(&svc, permit, &req)
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(out.result.context, "");
        assert_eq!(storage.source_calls.load(Ordering::SeqCst), 0);
        let memories = out
            .memories
            .as_ref()
            .unwrap_or_else(|| panic!("expected memories"));
        assert!(!memories.is_empty());
        let m1 = memories
            .iter()
            .find(|m| m.id == "m1")
            .unwrap_or_else(|| panic!("expected m1 in memories"));
        assert_eq!(m1.content, "staging cluster runs on port 3000");
        assert!(
            m1.relations
                .iter()
                .any(|r| r.edge == "supports" && r.target == "m2"),
            "{:?}",
            m1.relations
        );

        let stage_names: Vec<&str> = out.stages.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            stage_names,
            [
                "context",
                "projection",
                "seed",
                "rank",
                "sources",
                "assembly",
                "queue"
            ]
        );
        let json = out.to_json();
        assert_eq!(json["context"], Value::String(String::new()));
        assert!(json["stagesMs"].get("rank").is_some(), "{json}");

        assert!(svc.drain_records(Duration::from_secs(5)).await);
        let accessed = storage
            .accessed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(accessed.contains(&"m1".to_owned()), "{accessed:?}");

        let mut with_ctx_req = RecallIn::new("staging cluster port");
        with_ctx_req.with_memories = true;
        with_ctx_req.overrides.limit = Some(1.0);
        with_ctx_req.overrides.trace = true;
        let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
        let with_ctx = recall(&svc, permit, &with_ctx_req)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(with_ctx.result.context.contains("## Active schema"));
        assert!(with_ctx.result.context.contains("## Relevant memories"));
        assert!(with_ctx.result.context.contains("### svc-staging"));
        assert_eq!(storage.source_calls.load(Ordering::SeqCst), 1);
        assert!(with_ctx.to_json()["stagesMs"].get("rank").is_some());
    }

    #[tokio::test]
    async fn service_recall_exposes_telemetry_settings_and_smart_retrieval_toggles() {
        let storage = Arc::new(MockRecallStorage::new(vec![
            make_mem(
                "ws-a",
                "postgres connection pool runs on port 5432",
                &[("workspace", Value::String("superaligned".to_owned()))],
            ),
            make_mem(
                "ws-b",
                "postgres connection pool runs on port 5433",
                &[("workspace", Value::String("orbit".to_owned()))],
            ),
            make_mem(
                "retired-a",
                "postgres connection pool legacy port 5431",
                &[
                    ("workspace", Value::String("superaligned".to_owned())),
                    ("status", Value::String("retired".to_owned())),
                ],
            ),
        ]));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();

        let mut scoped_req = RecallIn::new("postgres connection pool port");
        scoped_req.workspace = Some("superaligned".to_owned());
        scoped_req.with_memories = true;
        let scoped = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &scoped_req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let scoped_json = scoped.to_json();
        assert_eq!(scoped_json["settings"]["minRelevance"], num(0.42));
        assert_eq!(
            scoped_json["settings"]["strictWorkspace"],
            Value::Bool(true)
        );
        assert_eq!(scoped_json["telemetry"]["filteredByWorkspace"], num(1.0));
        assert_eq!(scoped_json["telemetry"]["filteredByArchived"], num(1.0));
        assert!(
            scoped_json["telemetry"]["tokensInjected"]
                .as_f64()
                .unwrap_or(0.0)
                > 0.0
        );
        let scoped_ids: Vec<&str> = scoped
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(scoped_ids, ["ws-a"]);

        let mut no_ctx_req = scoped_req.clone();
        no_ctx_req.overrides.include_context = Some(false);
        let no_ctx = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &no_ctx_req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(no_ctx.result.context, "");
        assert!(no_ctx.result.telemetry.tokens_injected > 0);

        let mut relaxed_req = RecallIn::new("postgres connection pool port");
        relaxed_req.workspace = Some("superaligned".to_owned());
        relaxed_req.overrides.strict_workspace = Some(false);
        relaxed_req.overrides.include_archived = true;
        relaxed_req.overrides.min_relevance = Some(0.0);
        let relaxed = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &relaxed_req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let relaxed_json = relaxed.to_json();
        assert_eq!(relaxed_json["settings"]["minRelevance"], num(0.0));
        assert_eq!(
            relaxed_json["settings"]["strictWorkspace"],
            Value::Bool(false)
        );
        let mut relaxed_ids: Vec<&str> = relaxed
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        relaxed_ids.sort_unstable();
        assert_eq!(relaxed_ids, ["retired-a", "ws-a", "ws-b"]);

        let ack = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &RecallIn::new("ok thanks"),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ack.result.context, "");
        assert!(ack.result.included_memories.is_empty());
        assert_eq!(ack.result.telemetry.tokens_injected, 0);

        let mut zero_limit = RecallIn::new("postgres connection pool port");
        zero_limit.workspace = Some("superaligned".to_owned());
        zero_limit.overrides.strict_workspace = Some(false);
        zero_limit.overrides.min_relevance = Some(0.0);
        zero_limit.overrides.limit = Some(0.0);
        let all = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &zero_limit,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(all.settings.limit, 0.0);
        assert!(
            all.result.included_memories.len() >= 2,
            "limit: 0 must be unlimited, got {:?}",
            all.result.included_memories
        );
    }

    #[tokio::test]
    async fn structured_recall_trace_keeps_only_scores_and_low_relevance_drops() {
        type Edit = fn(&mut RecallIn);
        let ws = |name: &str| ("workspace", Value::String(name.to_owned()));
        let storage = Arc::new(MockRecallStorage::new(vec![
            make_mem(
                "near",
                "postgres connection pool runs on port 5432",
                &[ws("superaligned")],
            ),
            make_mem(
                "weak",
                "the postgres mascot is a blue elephant drawn for the annual community conference",
                &[ws("superaligned")],
            ),
            make_mem(
                "elsewhere",
                "postgres connection pool runs on port 5433",
                &[ws("orbit")],
            ),
        ]));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();
        let ask = async |edit: Edit| {
            let mut req = RecallIn::new("postgres connection pool port");
            req.workspace = Some("superaligned".to_owned());
            req.with_memories = true;
            req.overrides.include_context = Some(false);
            req.overrides.trace = true;
            edit(&mut req);
            let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
            recall(&svc, permit, &req)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        };

        let mut out = ask(|_| {}).await;
        assert_eq!(out.trace, TraceDetail::Compact);
        let compact = out.to_json();
        out.trace = TraceDetail::Full;
        let full = out.to_json();
        let weak = serde_json::json!({"id": "weak", "reason": "below_relevance_threshold"});
        let elsewhere = serde_json::json!({"id": "elsewhere", "reason": "workspace_scope"});
        assert_eq!(
            full["trace"]["dropped"],
            Value::Array(vec![elsewhere, weak.clone()])
        );
        assert_eq!(full["trace"]["selected"][0]["id"], "near");
        assert_eq!(full["trace"]["selected"][0]["matchedWords"], num(4.0));
        assert_eq!(
            compact["trace"],
            serde_json::json!({
                "queryWords": full["trace"]["queryWords"],
                "dropped": [weak],
                "selected": full["trace"]["selected"]
            })
        );
        assert_eq!(compact["memories"], full["memories"]);
        assert_eq!(compact["telemetry"], full["telemetry"]);
        assert_eq!(compact["telemetry"]["filteredByWorkspace"], num(1.0));

        let edits: [(Edit, TraceDetail); 4] = [
            (|req| req.overrides.full_trace = true, TraceDetail::Full),
            (
                |req| req.overrides.include_context = None,
                TraceDetail::Full,
            ),
            (|req| req.with_memories = false, TraceDetail::Full),
            (
                |req| {
                    req.overrides.trace = false;
                    req.overrides.full_trace = true;
                },
                TraceDetail::Off,
            ),
        ];
        for (edit, detail) in edits {
            assert_eq!(ask(edit).await.trace, detail);
        }
    }

    #[tokio::test]
    async fn exclude_same_session_drops_memories_written_by_the_calling_session() {
        let storage = Arc::new(MockRecallStorage::new(vec![
            make_mem(
                "thread-echo",
                "staging cluster runs on port 3000",
                &[("threadId", Value::String("sess-a".to_owned()))],
            ),
            make_mem(
                "source-echo",
                "staging cluster port is pinned in compose",
                &[(
                    "sources",
                    serde_json::json!([{"sessionKey": "sess-a", "observedAt": "2026-03-01T00:00:00.000Z"}]),
                )],
            ),
            make_mem(
                "other",
                "staging cluster port moved to 3001",
                &[("threadId", Value::String("sess-b".to_owned()))],
            ),
        ]));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();
        let ids = |out: &RecallOut| -> Vec<String> {
            let mut ids: Vec<String> = out
                .memories
                .iter()
                .flatten()
                .map(|m| m.id.clone())
                .collect();
            ids.sort_unstable();
            ids
        };

        let mut req = RecallIn::new("staging cluster port");
        req.session_key = Some(Value::String("sess-a".to_owned()));
        req.with_memories = true;
        req.overrides.include_context = Some(false);
        req.overrides.min_relevance = Some(0.0);
        req.overrides.trace = true;
        let kept = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&kept), ["other", "source-echo", "thread-echo"]);
        assert!(kept.to_json().get("sameSessionIds").is_none());

        req.overrides.exclude_same_session = true;
        let out = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&out), ["other"]);
        let mut dropped: Vec<&str> = out
            .result
            .trace
            .as_ref()
            .map(|t| {
                t.dropped
                    .iter()
                    .filter(|d| d.reason == "same_session")
                    .map(|d| d.id.as_str())
                    .collect()
            })
            .unwrap_or_default();
        dropped.sort_unstable();
        assert_eq!(dropped, ["source-echo", "thread-echo"]);
        assert_eq!(out.same_session_ids, ["source-echo", "thread-echo"]);
        assert_eq!(
            out.to_json()["sameSessionIds"],
            serde_json::json!(["source-echo", "thread-echo"])
        );

        req.session_key = Some(Value::String("sess-b".to_owned()));
        let other = recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&other), ["source-echo", "thread-echo"]);
        assert_eq!(other.same_session_ids, ["other"]);
    }

    #[tokio::test]
    async fn a_task_prompt_adds_memories_and_never_hides_one_the_question_finds() {
        let mut memories = vec![
            make_mem("pnpm", "We use pnpm here, not npm.", &[]),
            make_mem("push", "Please don't force push again.", &[]),
            make_mem("port", "The api runs on port 4000.", &[]),
        ];
        for idx in 0..6 {
            memories.push(make_mem(
                &format!("palette-{idx}"),
                &format!("palette tokens for theme {idx}"),
                &[],
            ));
        }
        let storage = Arc::new(MockRecallStorage::new(memories));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();
        let ask = async |mode: TaskContextMode, prompt: &str, limit: Option<f64>| {
            let mut req = RecallIn::new(prompt);
            req.session_key = Some(Value::String("mine".to_owned()));
            req.overrides.task_context = Some(mode);
            req.overrides.limit = limit;
            let permit = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));
            recall(&svc, permit, &req)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .result
                .included_memories
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        let question = "should I use npm or pnpm?";

        ask(
            TaskContextMode::Record,
            "rewrite the billing email template with a friendlier tone and shorter paragraphs",
            None,
        )
        .await;
        assert_eq!(ask(TaskContextMode::Use, question, None).await, ["pnpm"]);

        ask(TaskContextMode::Record, "force push again", None).await;
        assert_eq!(
            ask(TaskContextMode::Use, "npm", None).await,
            ["pnpm", "push"]
        );
        assert_eq!(ask(TaskContextMode::Use, "npm", Some(1.0)).await, ["pnpm"]);

        let own = ask(TaskContextMode::Use, "palette tokens", Some(4.0)).await;
        assert_eq!(own.len(), 4);
        assert!(own.iter().all(|id| id.starts_with("palette-")), "{own:?}");
        let shared = ask(TaskContextMode::Use, "palette tokens", Some(5.0)).await;
        assert_eq!(shared.len(), 5);
        assert_eq!(shared[..4], own);
        assert_eq!(shared[4], "push");
    }

    #[tokio::test]
    async fn task_scope_and_role_tags_isolate_across_hits_neighbors_entities_and_saved_turns() {
        let storage = Arc::new(MockRecallStorage::new(vec![
            make_mem(
                "task-a",
                "staging migration deploy window is card END-1",
                &[
                    ("scope", Value::String("task".to_owned())),
                    ("threadId", Value::String("sess-a".to_owned())),
                    ("entityRef", Value::String("svc-staging".to_owned())),
                ],
            ),
            make_mem(
                "task-src",
                "staging migration deploy checklist from source session",
                &[
                    ("scope", Value::String("task".to_owned())),
                    ("sources", serde_json::json!([{"sessionKey": "sess-src"}])),
                    ("entityRef", Value::String("svc-staging".to_owned())),
                ],
            ),
            make_mem(
                "role-rev",
                "staging migration deploy reviewer checklist read only",
                &[
                    ("tags", serde_json::json!(["role:reviewer"])),
                    ("entityRef", Value::String("svc-staging".to_owned())),
                    (
                        "links",
                        serde_json::json!([{"kind": "supports", "targetId": "task-a"}]),
                    ),
                ],
            ),
            make_mem(
                "shared",
                "staging migration deploy uses postgres",
                &[
                    ("entityRef", Value::String("svc-staging".to_owned())),
                    (
                        "links",
                        serde_json::json!([{"kind": "supports", "targetId": "task-a"}]),
                    ),
                ],
            ),
        ]));
        let cfg =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::default();

        let run = async |session: Option<&str>, agent_id: Option<&str>, agent: Option<&str>| {
            let mut req = RecallIn::new("staging migration deploy");
            req.session_key = session.map(|s| Value::String(s.to_owned()));
            req.agent_id = agent_id.map(str::to_owned);
            req.agent = agent.map(str::to_owned);
            req.with_memories = true;
            req.overrides.include_context = Some(true);
            recall(
                &svc,
                access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
                &req,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
        };

        let missing_session = run(None, None, Some("reviewer")).await;
        let missing_ids: Vec<&str> = missing_session
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(missing_ids.contains(&"shared"), "{missing_ids:?}");
        assert!(!missing_ids.contains(&"task-a"), "{missing_ids:?}");
        assert!(!missing_ids.contains(&"task-src"), "{missing_ids:?}");
        assert!(!missing_ids.contains(&"role-rev"), "{missing_ids:?}");
        assert!(!missing_session.result.context.contains("END-1"));
        assert!(
            !missing_session
                .result
                .context
                .contains("reviewer checklist")
        );

        let other_session = run(Some("sess-b"), Some("builder"), Some("claude-code")).await;
        let other_ids: Vec<&str> = other_session
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(other_ids.contains(&"shared"), "{other_ids:?}");
        assert!(!other_ids.contains(&"task-a"), "{other_ids:?}");
        assert!(!other_ids.contains(&"task-src"), "{other_ids:?}");
        assert!(!other_ids.contains(&"role-rev"), "{other_ids:?}");

        let origin_a = run(Some("sess-a"), Some("Reviewer"), Some("claude-code")).await;
        let origin_ids: Vec<&str> = origin_a
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(origin_ids.contains(&"task-a"), "{origin_ids:?}");
        assert!(origin_ids.contains(&"role-rev"), "{origin_ids:?}");
        assert!(!origin_ids.contains(&"task-src"), "{origin_ids:?}");
        let json = origin_a.to_json();
        let task_mem = json["memories"]
            .as_array()
            .and_then(|arr| arr.iter().find(|m| m["id"] == "task-a"))
            .unwrap_or_else(|| panic!("expected task-a in JSON: {json}"));
        assert_eq!(task_mem["scope"], "task");
        assert_eq!(task_mem["threadId"], "sess-a");

        let origin_src = run(Some("sess-src"), None, None).await;
        let src_ids: Vec<&str> = origin_src
            .result
            .included_memories
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(src_ids.contains(&"task-src"), "{src_ids:?}");
        assert!(!src_ids.contains(&"task-a"), "{src_ids:?}");
        let src_json = origin_src.to_json();
        let src_mem = src_json["memories"]
            .as_array()
            .and_then(|arr| arr.iter().find(|m| m["id"] == "task-src"))
            .unwrap_or_else(|| panic!("expected task-src in JSON: {src_json}"));
        assert_eq!(src_mem["scope"], "task");
        assert_eq!(src_mem["sourceSessions"], serde_json::json!(["sess-src"]));

        let saved_turn_storage = Arc::new(MockRecallStorage::new(vec![make_mem(
            "saved-task",
            "User asked: deploy migration hotfix END-99?",
            &[
                ("category", Value::String("episode".to_owned())),
                ("origin", Value::String("conversation".to_owned())),
                ("scope", Value::String("task".to_owned())),
                ("threadId", Value::String("sess-a".to_owned())),
                (
                    "structuredAttributes",
                    serde_json::json!({"role": "user", "raw": true}),
                ),
            ],
        )]));
        let cfg2 =
            parse_config(&Value::Object(Map::new()), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let svc2 = MemoryService::open(ServiceDeps::new(cfg2, Arc::clone(&saved_turn_storage)))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut ask_other = RecallIn::new("deploy migration hotfix END-99");
        ask_other.session_key = Some(Value::String("sess-b".to_owned()));
        let leaked = recall(
            &svc2,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &ask_other,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            leaked.result.included_memories.is_empty(),
            "saved-turn fallback must not leak task memory: {:?}",
            leaked.result.included_memories
        );
    }

    #[test]
    fn admits_role_handles_utf8_tags_empty_role_and_caller_prefix() {
        let utf8 = make_mem(
            "m-utf8",
            "multibyte tags",
            &[("tags", serde_json::json!(["日本語", "ab🚀c"]))],
        );
        assert!(admits_role(&utf8, None));
        assert!(admits_role(&utf8, Some("reviewer")));

        let empty_role = make_mem(
            "m-empty",
            "malformed empty role",
            &[("tags", serde_json::json!(["role:"]))],
        );
        assert!(admits_role(&empty_role, None));

        let reviewer = make_mem(
            "m-rev",
            "reviewer only",
            &[("tags", serde_json::json!(["ROLE:reviewer"]))],
        );
        assert!(admits_role(&reviewer, Some("role:reviewer")));
        assert!(admits_role(&reviewer, Some("ROLE:Reviewer")));
        assert!(!admits_role(&reviewer, Some("role:builder")));
        assert!(!admits_role(&reviewer, Some("role:")));
    }
}
