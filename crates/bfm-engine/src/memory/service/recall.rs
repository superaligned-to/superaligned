//! Recall: one engine ranking call for a prompt, packed into context and recorded.

use crate::core::access::{Permit, Read};
use crate::core::json::num;
use crate::core::source::MemorySource;
use crate::core::temporal::{iso_instant, parse_as_of_timestamp};
use crate::service::fault::Fault;
use crate::service::service::{MemoryService, RankIn, RankOut, Stages, require_text};
use crate::store::port::StorageLike;
use serde_json::Value;

use crate::memory::recall::{
    PackDeps, RecallRequest, RecallResult, SOURCE_RADIUS, abstain_below, cap_of, mmr_depth, pack,
    seed_width, weights,
};

use super::recall_json::recall_json;
use super::settings::{RecallOverrides, ResolvedSettings, graph_options_of, recall_settings};

const PROMPT_MIN_SIMILARITY: f64 = 0.55;

#[derive(Clone, Debug)]
pub struct RecallIn {
    pub prompt: Option<Value>,
    pub session_key: Option<Value>,
    /// Soft budget for setup and query embedding, in integer milliseconds.
    /// Kept raw so explicit nulls and invalid types cannot bypass validation.
    pub semantic_budget_ms: Option<Value>,

    pub overrides: RecallOverrides,
    pub as_of: Option<String>,
    pub abstain: bool,
    /// Return each packed memory's id and content with the result.
    pub with_memories: bool,
    /// The caller's repository or directory; its memories rank first on a tie.
    pub workspace: Option<String>,
}

impl RecallIn {
    #[must_use]
    pub fn new(prompt: &str) -> Self {
        Self {
            prompt: Some(Value::String(prompt.to_owned())),
            session_key: None,
            semantic_budget_ms: None,

            overrides: RecallOverrides::default(),
            as_of: None,
            abstain: false,
            with_memories: false,
            workspace: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecallOut {
    pub result: RecallResult,
    pub settings: ResolvedSettings,
    pub trace: bool,
    pub stages: Stages,
    /// The packed memories as `(id, content)`, in packed order, when asked.
    pub memories: Option<Vec<(String, String)>>,
    /// The best vector similarity (none when the vector stage gave no
    /// evidence) and the floor, when a prompt-time recall returned no context.
    pub abstained: Option<(Option<f64>, f64)>,
}

impl RecallOut {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut out = recall_json(&self.result, &self.settings, self.trace);
        if let (Some(list), Value::Object(fields)) = (&self.memories, &mut out) {
            let items = list
                .iter()
                .map(|(id, content)| {
                    Value::Object(
                        vec![
                            ("id".to_owned(), Value::String(id.clone())),
                            ("content".to_owned(), Value::String(content.clone())),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
                .collect();
            fields.insert("memories".to_owned(), Value::Array(items));
        }
        if let (Some((similarity, floor)), Value::Object(fields)) = (self.abstained, &mut out) {
            fields.insert(
                "abstained".to_owned(),
                Value::Object(
                    vec![
                        ("similarity".to_owned(), similarity.map_or(Value::Null, num)),
                        ("floor".to_owned(), num(floor)),
                    ]
                    .into_iter()
                    .collect(),
                ),
            );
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

/// Memory-style recall for a prompt: one engine ranking call, packed into
/// context, recorded as served.
pub async fn recall<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    p: Permit<'_, Read>,
    req: &RecallIn,
) -> Result<RecallOut, Fault> {
    let namespace = p.graph().as_str();
    let semantic_budget_ms = match req.semantic_budget_ms.as_ref() {
        None => None,
        Some(Value::Number(n))
            if n.as_f64()
                .is_some_and(|ms| ms.fract() == 0.0 && (1.0..=30_000.0).contains(&ms)) =>
        {
            Some(n.as_u64().unwrap_or(1))
        }
        Some(_) => {
            return Err(Fault::bad_request(
                "semanticBudgetMs must be an integer from 1 to 30000",
            ));
        }
    };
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
        mut ranking,
        proj,
        mut laps,
    } = svc
        .rank(
            p,
            &RankIn {
                prompt: prompt.clone(),
                as_of_ms,
                semantic_budget_ms,
                width: seed_width(limit, rreq.budget_tokens),
                depth: mmr_depth(limit, rreq.budget_tokens),
                include_derived: rreq.include_derived,
                graph: graph_options,
                weights: weights(settings.mmr_lambda, req.workspace.as_deref()),
                community_run_id: None,
                community_level: None,
                community_weight: None,
            },
        )
        .await?;
    let floor = (req.abstain && svc.embeddings().is_some()).then_some(PROMPT_MIN_SIMILARITY);
    if let Some(f) = floor {
        let near: std::collections::HashSet<String> = ranking
            .vector
            .iter()
            .filter(|h| h.score >= f)
            .map(|h| h.id.clone())
            .collect();
        ranking
            .picked
            .retain(|r| r.file.frontmatter.id().is_some_and(|id| near.contains(id)));
    }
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
    let mut result = pack(
        &PackDeps {
            source: &proj.snap,
            graph: Some(proj.graph()),
            graph_options: Some(graph_options),
            profile: None,
            aliases: Some(&proj.aliases),
            entities: Some(proj.entity_index()),
            vocab: svc.vocab(),
        },
        &rreq,
        ranking,
        sources.as_deref(),
    );
    laps.lap("assembly");
    let abstained = floor.and_then(|f| Some((abstain_below(result.trace.as_ref()?, f)?, f)));
    if abstained.is_some() {
        result.context.clear();
        result.included_memories.clear();
        result.truncated = false;
    }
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
                Some((m.id.clone(), file.content))
            })
            .collect()
    });
    Ok(RecallOut {
        result,
        settings,
        trace: req.overrides.trace,
        stages: laps.stages,
        memories,
        abstained,
    })
}
