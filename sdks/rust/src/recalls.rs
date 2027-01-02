use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recall {
    prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hop_decay: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mmr_lambda: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_relevance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    full_trace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_derived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_candidates: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exclude_same_session: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_source: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_context: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    include_playbooks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    with_memories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    strict_workspace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    principal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_tags: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task_context: Option<String>,
}

impl Recall {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            session_key: None,
            as_of: None,
            limit: None,
            budget_tokens: None,
            max_hops: None,
            beam_width: None,
            max_nodes: None,
            min_score: None,
            hop_decay: None,
            mmr_lambda: None,
            min_relevance: None,
            trace: None,
            full_trace: None,
            include_derived: None,
            include_archived: None,
            include_candidates: None,
            exclude_same_session: None,
            include_source: None,
            include_context: None,
            include_playbooks: None,
            with_memories: None,
            workspace: None,
            strict_workspace: None,
            principal: None,
            agent: None,
            agent_id: None,
            channels: None,
            context_tags: None,
            task_context: None,
        }
    }

    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn budget_tokens(mut self, tokens: u32) -> Self {
        self.budget_tokens = Some(tokens);
        self
    }

    #[must_use]
    pub fn max_hops(mut self, hops: u32) -> Self {
        self.max_hops = Some(hops);
        self
    }

    #[must_use]
    pub fn beam_width(mut self, width: u32) -> Self {
        self.beam_width = Some(width);
        self
    }

    #[must_use]
    pub fn max_nodes(mut self, nodes: u32) -> Self {
        self.max_nodes = Some(nodes);
        self
    }

    #[must_use]
    pub fn min_score(mut self, score: f64) -> Self {
        self.min_score = Some(score);
        self
    }

    #[must_use]
    pub fn hop_decay(mut self, decay: f64) -> Self {
        self.hop_decay = Some(decay);
        self
    }

    #[must_use]
    pub fn mmr_lambda(mut self, lambda: f64) -> Self {
        self.mmr_lambda = Some(lambda);
        self
    }

    #[must_use]
    pub fn min_relevance(mut self, threshold: f64) -> Self {
        self.min_relevance = Some(threshold);
        self
    }

    #[must_use]
    pub fn trace(mut self, on: bool) -> Self {
        self.trace = Some(on);
        self
    }

    #[must_use]
    pub fn full_trace(mut self, on: bool) -> Self {
        self.full_trace = Some(on);
        self
    }

    #[must_use]
    pub fn include_derived(mut self, on: bool) -> Self {
        self.include_derived = Some(on);
        self
    }

    #[must_use]
    pub fn include_archived(mut self, on: bool) -> Self {
        self.include_archived = Some(on);
        self
    }

    #[must_use]
    pub fn include_candidates(mut self, on: bool) -> Self {
        self.include_candidates = Some(on);
        self
    }

    #[must_use]
    pub fn exclude_same_session(mut self, on: bool) -> Self {
        self.exclude_same_session = Some(on);
        self
    }

    #[must_use]
    pub fn include_source(mut self, on: bool) -> Self {
        self.include_source = Some(on);
        self
    }

    #[must_use]
    pub fn include_context(mut self, on: bool) -> Self {
        self.include_context = Some(on);
        self
    }

    #[must_use]
    pub fn include_playbooks(mut self, on: bool) -> Self {
        self.include_playbooks = Some(on);
        self
    }

    #[must_use]
    pub fn with_memories(mut self, on: bool) -> Self {
        self.with_memories = Some(on);
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn strict_workspace(mut self, on: bool) -> Self {
        self.strict_workspace = Some(on);
        self
    }

    #[must_use]
    pub fn principal(mut self, principal: impl Into<String>) -> Self {
        self.principal = Some(principal.into());
        self
    }

    #[must_use]
    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    #[must_use]
    pub fn agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    #[must_use]
    pub fn channels(mut self, channels: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.channels = Some(channels.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn context_tags(mut self, tags: BTreeMap<String, String>) -> Self {
        self.context_tags = Some(tags);
        self
    }

    #[must_use]
    pub fn context_tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.context_tags
            .get_or_insert_with(BTreeMap::new)
            .insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn task_context(mut self, mode: impl Into<String>) -> Self {
        self.task_context = Some(mode.into());
        self
    }
}

impl From<&str> for Recall {
    fn from(prompt: &str) -> Self {
        Self::new(prompt)
    }
}

impl From<String> for Recall {
    fn from(prompt: String) -> Self {
        Self::new(prompt)
    }
}

impl From<&Recall> for Recall {
    fn from(recall: &Recall) -> Self {
        recall.clone()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallTelemetry {
    #[serde(default)]
    pub tokens_injected: u32,
    #[serde(default)]
    pub filtered_by_threshold: u32,
    #[serde(default)]
    pub filtered_by_workspace: u32,
    #[serde(default)]
    pub filtered_by_archived: u32,
    #[serde(default)]
    pub filtered_by_budget: u32,
    #[serde(default)]
    pub filtered_by_similarity: u32,
    #[serde(default)]
    pub vector_used: bool,
    #[serde(default)]
    pub vector_degraded: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallResult {
    pub context: String,
    pub truncated: bool,
    pub included_memories: Vec<IncludedMemory>,
    pub omitted: Vec<Value>,
    #[serde(default)]
    pub playbook_ids: Vec<String>,
    #[serde(default)]
    pub same_session_ids: Vec<String>,
    #[serde(default)]
    pub seed_count: Option<u32>,
    #[serde(default)]
    pub expanded_count: Option<u32>,
    #[serde(default)]
    pub telemetry: Option<RecallTelemetry>,
    #[serde(default)]
    pub trace: Option<Trace>,
    pub settings: RecallSettings,
    #[serde(default)]
    pub memories: Option<Vec<RecalledMemory>>,
    #[serde(default)]
    pub playbooks: Vec<RecalledPlaybook>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct IncludedMemory {
    pub id: String,
    #[serde(default)]
    pub locator: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecalledRelation {
    pub edge: String,
    pub target: String,
    #[serde(default)]
    pub target_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecalledMemory {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub entity_ref: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub source_sessions: Vec<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub relations: Vec<RecalledRelation>,
    #[serde(default)]
    pub code_paths: Vec<String>,
    #[serde(default)]
    pub code_symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecalledPlaybook {
    pub id: String,
    pub node_type: String,
    pub name: String,
    pub lifecycle: String,
    #[serde(default)]
    pub stale_reason: Option<String>,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ScoredId {
    pub id: String,
    pub score: f64,
    #[serde(default)]
    pub hops: Option<u32>,
    #[serde(default, rename = "matchedWords")]
    pub matched_words: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[non_exhaustive]
pub struct Trace {
    #[serde(default, rename = "queryWords")]
    pub query_words: Option<u32>,
    #[serde(default)]
    pub lexical: Vec<ScoredId>,
    #[serde(default)]
    pub merged: Vec<ScoredId>,
    #[serde(default)]
    pub walk: Vec<ScoredId>,
    #[serde(default)]
    pub dropped: Vec<Value>,
    #[serde(default)]
    pub ranked: Vec<ScoredId>,
    #[serde(default)]
    pub selected: Vec<ScoredId>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct RecallSettings {
    #[serde(default)]
    pub budget_tokens: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub max_hops: Option<u32>,
    #[serde(default)]
    pub beam_width: Option<u32>,
    #[serde(default)]
    pub min_score: Option<f64>,
    #[serde(default)]
    pub hop_decay: Option<f64>,
    #[serde(default)]
    pub mmr_lambda: Option<f64>,
    #[serde(default)]
    pub min_relevance: Option<f64>,
    #[serde(default)]
    pub strict_workspace: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recalled_memory_decodes_minimal_and_enriched_payloads() {
        let minimal: RecalledMemory =
            serde_json::from_value(serde_json::json!({ "id": "m1", "content": "hi" }))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(minimal.id, "m1");
        assert_eq!(minimal.category, None);
        assert_eq!(minimal.entity_ref, None);
        assert_eq!(minimal.workspace, None);
        assert!(minimal.tags.is_empty());
        assert!(minimal.relations.is_empty());

        let enriched: RecalledMemory = serde_json::from_value(serde_json::json!({
            "id": "m2",
            "content": "uses postgres",
            "category": "decision",
            "entityRef": "repository:backend",
            "workspace": "chat:ops",
            "tags": ["role:reviewer"],
            "relations": [
                { "edge": "depends_on", "target": "m1", "targetLabel": "storage layer" }
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(enriched.category.as_deref(), Some("decision"));
        assert_eq!(enriched.entity_ref.as_deref(), Some("repository:backend"));
        assert_eq!(enriched.workspace.as_deref(), Some("chat:ops"));
        assert_eq!(enriched.tags, vec!["role:reviewer".to_owned()]);
        assert_eq!(enriched.relations.len(), 1);
        assert_eq!(enriched.relations[0].edge, "depends_on");
        assert_eq!(enriched.relations[0].target, "m1");
        assert_eq!(
            enriched.relations[0].target_label.as_deref(),
            Some("storage layer")
        );

        let pb: RecalledPlaybook = serde_json::from_value(serde_json::json!({
            "id": "pb-1",
            "nodeType": "playbook",
            "name": "Deploy Prod",
            "lifecycle": "stale",
            "staleReason": "Dependency changed",
            "context": "[PLAYBOOK: Deploy Prod | STALE]"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(pb.id, "pb-1");
        assert_eq!(pb.node_type, "playbook");
        assert_eq!(pb.name, "Deploy Prod");
        assert_eq!(pb.lifecycle, "stale");
        assert_eq!(pb.stale_reason.as_deref(), Some("Dependency changed"));
        assert_eq!(pb.context, "[PLAYBOOK: Deploy Prod | STALE]");
        assert!(!minimal.pinned);
        assert!(!enriched.pinned);

        let pinned: RecalledMemory = serde_json::from_value(serde_json::json!({
            "id": "m3",
            "content": "always keep",
            "pinned": true
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(pinned.pinned);
    }
}
