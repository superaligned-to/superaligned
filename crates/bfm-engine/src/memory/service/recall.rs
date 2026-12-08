use crate::core::access::{Permit, Read};
use crate::core::json::num;
use crate::core::source::MemorySource;
use crate::core::temporal::{iso_instant, parse_as_of_timestamp};
use crate::service::fault::Fault;
use crate::service::service::{MemoryService, RankIn, RankOut, Stages, require_text};
use crate::store::port::StorageLike;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::memory::recall::{
    PackDeps, RecallRequest, RecallResult, RecalledRelation, SOURCE_RADIUS, cap_of, mmr_depth,
    pack, seed_width, weights,
};

use super::recall_json::recall_json;
use super::settings::{RecallOverrides, ResolvedSettings, graph_options_of, recall_settings};

#[derive(Clone, Debug)]
pub struct RecallIn {
    pub prompt: Option<Value>,
    pub session_key: Option<Value>,

    pub overrides: RecallOverrides,
    pub as_of: Option<String>,
    pub with_memories: bool,
    pub workspace: Option<String>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<RecalledRelation>,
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
    if !mem.relations.is_empty() {
        fields.insert(
            "relations".to_owned(),
            Value::Array(mem.relations.iter().map(relation_json).collect()),
        );
    }
    Value::Object(fields)
}

#[derive(Clone, Debug)]
pub struct RecallOut {
    pub result: RecallResult,
    pub settings: ResolvedSettings,
    pub trace: bool,
    pub stages: Stages,
    pub memories: Option<Vec<RecalledMemory>>,
}

impl RecallOut {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut out = recall_json(&self.result, &self.settings, self.trace);
        if let (Some(list), Value::Object(fields)) = (&self.memories, &mut out) {
            let items = list.iter().map(recalled_memory_json).collect();
            fields.insert("memories".to_owned(), Value::Array(items));
        }
        if let (true, Value::Object(fields)) = (self.trace, &mut out) {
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
    let prompt = req
        .prompt
        .as_ref()
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let settings = recall_settings(&req.overrides);
    let as_of_ms = match &req.as_of {
        None => None,
        Some(raw) => Some(parse_as_of_timestamp(Some(raw)).map_err(|e| Fault::range(e.message()))?),
    };
    let limit = cap_of(settings.limit as i64);
    let rreq = RecallRequest {
        prompt: prompt.clone(),
        namespace: namespace.to_owned(),
        as_of_ms,
        limit,
        budget_chars: (settings.budget_tokens * 4.0) as i64,
        budget_tokens: settings.budget_tokens as i64,
        trace: true,
        count_access: None,
        include_derived: req.overrides.include_derived,
        workspace: req.workspace.clone(),
    };
    let graph_options = graph_options_of(&settings, req.overrides.max_nodes);
    let RankOut {
        ranking,
        proj,
        mut laps,
    } = svc
        .rank(
            p,
            &RankIn {
                prompt: prompt.clone(),
                as_of_ms,
                width: seed_width(limit, rreq.budget_tokens),
                depth: mmr_depth(limit, rreq.budget_tokens),
                include_derived: rreq.include_derived,
                graph: graph_options,
                weights: weights(settings.mmr_lambda, req.workspace.as_deref()),
            },
        )
        .await?;
    let sources = if req.overrides.include_source.unwrap_or(true) {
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
    let result = pack(
        &PackDeps {
            source: &proj.snap,
            graph: Some(proj.graph()),
            graph_options: Some(graph_options),
            aliases: Some(&proj.aliases),
            entities: Some(proj.entity_index()),
            vocab: svc.vocab(),
        },
        &rreq,
        ranking,
        sources.as_deref(),
    );
    laps.lap("assembly");
    let accessed = iso_instant((svc.clock().wall_ms)()).unwrap_or_default();
    svc.record_recall(
        accessed,
        result
            .included_memories
            .iter()
            .map(|m| m.id.clone())
            .collect(),
    );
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
                    relations: result.relations.get(&m.id).cloned().unwrap_or_default(),
                })
            })
            .collect()
    });
    Ok(RecallOut {
        result,
        settings,
        trace: req.overrides.trace,
        stages: laps.stages,
        memories,
    })
}
