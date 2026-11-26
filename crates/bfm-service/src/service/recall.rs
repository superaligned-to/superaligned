//! Recall: retrieve, rank and budget the memories for a prompt.

use std::collections::HashMap;

use bfm_core::access::AccessContext;
use bfm_core::json::num;
use bfm_core::rank::{RankDeps, RankRequest, rank_seeded, seed_stage};
use bfm_core::recall::{
    PackDeps, RecallRequest, RecallResult, Surface, TurnSeeds, abstain_below, cap_of, mmr_depth,
    pack, seed_width, weights,
};
use bfm_core::search::port::SearchHit;
use bfm_core::source::MemorySource;
use bfm_core::temporal::{iso_instant, parse_as_of_timestamp};
use bfm_ctxpack::estimate_tokens;
use serde_json::Value;

use bfm_store::port::StorageLike;

use crate::fault::Fault;
use crate::recall::log::{RecallInput, RecallParams, RecordedWalk};

use super::agent::{RecallOverrides, ResolvedSettings, graph_options_of, recall_settings};
use super::recall_json::recall_json;

use super::recorder::Served;
use super::vectors::{ArmedSearch, EXCEEDED, arm_one, arm_with_turns};
use super::{MemoryService, MsFn, require_text};

const PROMPT_MIN_SIMILARITY: f64 = 0.55;

pub(super) type Stages = Vec<(&'static str, f64)>;

struct Laps {
    mono: MsFn,
    at: f64,
    stages: Stages,
}

impl Laps {
    fn new(mono: &MsFn) -> Self {
        Self {
            mono: mono.clone(),
            at: mono(),
            stages: Vec::new(),
        }
    }

    fn lap(&mut self, name: &'static str) {
        let now = (self.mono)();
        self.stages.push((name, now - self.at));
        self.at = now;
    }

    fn overlapped(&mut self, parts: &[(&'static str, f64)]) {
        self.stages.extend_from_slice(parts);
        self.at = (self.mono)();
    }
}

#[derive(Clone, Debug)]
pub struct RecallIn {
    pub prompt: Option<Value>,
    pub session_key: Option<Value>,
    /// Soft budget for setup and query embedding, in integer milliseconds.
    /// Kept raw so explicit nulls and invalid types cannot bypass validation.
    pub semantic_budget_ms: Option<Value>,

    pub overrides: RecallOverrides,
    pub as_of: Option<String>,
    pub surface: Option<Surface>,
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
            surface: None,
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
    /// The best vector similarity and the floor, when a prompt-time recall
    /// found nothing close enough and returned no context.
    pub abstained: Option<(f64, f64)>,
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
                        ("similarity".to_owned(), num(similarity)),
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

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn recall(
        &self,
        context: &AccessContext<'_>,
        req: &RecallIn,
    ) -> Result<RecallOut, Fault> {
        let entered = tokio::time::Instant::now();
        let semantic_deadline = match req.semantic_budget_ms.as_ref() {
            None => None,
            Some(Value::Number(n))
                if n.as_f64()
                    .is_some_and(|ms| ms.fract() == 0.0 && (1.0..=30_000.0).contains(&ms)) =>
            {
                Some(entered + std::time::Duration::from_millis(n.as_u64().unwrap_or(1)))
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
        let mut laps = Laps::new(&self.clock.mono_ms);
        let settings = recall_settings(&req.overrides);
        let started = (self.clock.mono_ms)();
        let as_of_ms = match &req.as_of {
            None => None,
            Some(raw) => {
                Some(parse_as_of_timestamp(Some(raw)).map_err(|e| Fault::range(e.message()))?)
            }
        };
        let limit = cap_of(settings.limit as i64);
        let rreq = RecallRequest {
            prompt: prompt.clone(),
            namespace: context.write_namespace.to_owned(),
            namespaces: Some(context.read_namespaces.to_vec()),
            as_of_ms,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: req.overrides.bind,
            count_access: None,
            include_derived: req.overrides.include_derived,
            workspace: req.workspace.clone(),
        };
        laps.lap("context");
        let width = seed_width(limit, settings.budget_tokens as i64);
        let include_source = req.overrides.include_source.unwrap_or(true);
        let turn_idx = if include_source {
            self.turn_index(context.read_namespaces).await
        } else {
            None
        };
        let with_turns = turn_idx.is_some();
        let embed = {
            let warming = self.embeddings.is_some() && self.is_warming();
            let (dir, emb, mono) = (
                self.data_dir.clone(),
                self.embeddings.clone(),
                self.clock.mono_ms.clone(),
            );
            let (write, read, text) = (
                context.write_namespace.to_owned(),
                context.read_namespaces.to_vec(),
                prompt.clone(),
            );
            tokio::spawn(async move {
                let at = mono();
                if let (false, true, Some(emb)) = (warming, with_turns, emb.as_deref()) {
                    let (vectors, turns) =
                        arm_with_turns(&dir, emb, &write, &read, &text, width, semantic_deadline)
                            .await;
                    return (vectors, turns.ok(), mono() - at);
                }
                let vectors = if warming {
                    HashMap::from([(text, Err(super::warm::WARMING.to_owned()))])
                } else {
                    arm_one(
                        &dir,
                        emb.as_deref(),
                        &write,
                        Some(&read),
                        &text,
                        width,
                        semantic_deadline,
                    )
                    .await
                };
                (vectors, None, mono() - at)
            })
        };
        let at = (self.clock.mono_ms)();
        let proj = self
            .projections
            .get(&*self.storage, &self.data_dir, context.read_namespaces)
            .await?;
        let late = semantic_deadline.is_some_and(|d| tokio::time::Instant::now() >= d);
        let lexical = proj.bm25.search(&prompt, width);
        let prep_ms = (self.clock.mono_ms)() - at;
        let (mut vectors, turn_vectors, embed_ms) = embed.await.unwrap_or_else(|e| {
            let failed = format!("query embedding failed: {e}");
            (HashMap::from([(prompt.clone(), Err(failed))]), None, 0.0)
        });
        let warming = matches!(vectors.get(&prompt), Some(Err(e)) if e == super::warm::WARMING);
        if late && self.embeddings.is_some() && !warming {
            vectors = HashMap::from([(prompt.clone(), Err(EXCEEDED.to_owned()))]);
        }
        laps.overlapped(&[("projection", prep_ms), ("vectors", embed_ms)]);
        let now_ms = (self.clock.wall_ms)();
        let turn_seeds = turn_idx.as_ref().map(|idx| TurnSeeds {
            turns: &idx.turns,
            lexical: idx
                .bm25
                .search(&prompt, width)
                .into_iter()
                .map(|(id, score)| SearchHit { id, score })
                .collect(),
            vector: turn_vectors.unwrap_or_default(),
        });
        let graph_options = graph_options_of(&settings, req.overrides.max_nodes);
        let mut result = {
            let mut search = ArmedSearch::new(&proj.snap, vectors)
                .primed(proj.key.clone(), proj.bm25.clone())
                .with_lexical(&proj.key, &prompt, width, lexical);
            let rank_req = RankRequest {
                prompt: prompt.clone(),
                namespace: context.write_namespace.to_owned(),
                namespaces: Some(context.read_namespaces.to_vec()),
                as_of_ms,
                width,
                depth: mmr_depth(limit, settings.budget_tokens as i64),
                include_derived: req.overrides.include_derived,
                graph: Some(graph_options),
                weights: weights(settings.mmr_lambda, req.workspace.as_deref()),
            };
            let mut deps = RankDeps {
                source: &proj.snap,
                search: &mut search,
                now_ms,
                graph: Some(proj.graph()),
                aliases: Some(&proj.aliases),
            };
            let seeded =
                seed_stage(&mut deps, &rank_req).map_err(|e| Fault::internal(e.message))?;
            laps.lap("seed");
            let ranking = rank_seeded(&deps, &rank_req, seeded);
            pack(
                &PackDeps {
                    source: &proj.snap,
                    graph: Some(proj.graph()),
                    graph_options: Some(graph_options),
                    profile: None,
                    aliases: Some(&proj.aliases),
                    entities: Some(proj.entity_index()),
                    vocab: &self.vocab,
                },
                &rreq,
                ranking,
                turn_seeds.as_ref(),
            )
        };
        laps.lap("assembly");
        let turn_vector = turn_seeds
            .as_ref()
            .map_or(&[][..], |seeds| seeds.vector.as_slice());
        let abstained = matches!(req.surface, Some(Surface::Hook | Surface::Aclp))
            .then_some(PROMPT_MIN_SIMILARITY)
            .and_then(|floor| {
                let best = abstain_below(result.trace.as_ref()?, turn_vector, floor)?;
                Some((best, floor))
            });
        if abstained.is_some() {
            result.context.clear();
            result.included_memories.clear();
            result.truncated = false;
        }
        let accessed = iso_instant((self.clock.wall_ms)()).unwrap_or_default();
        let accessed_ids: Vec<_> = result
            .included_memories
            .iter()
            .map(|memory| memory.id.clone())
            .collect();
        let session_key = req
            .session_key
            .as_ref()
            .and_then(Value::as_str)
            .map(str::to_owned);
        let latency = ((self.clock.mono_ms)() - started).ceil();
        let policy = self.ingest_policy()?;
        let trace = result.trace.clone();
        let input = RecallInput {
            at: self.now(),
            token_id: context.token_id.to_owned(),
            namespace: context.write_namespace.to_owned(),
            session_key,
            context: Some(result.context.clone()),
            prompt,
            params: RecallParams {
                budget_tokens: settings.budget_tokens,
                limit: settings.limit,
                max_hops: settings.max_hops,
                beam_width: settings.beam_width,
                min_score: settings.min_score,
                hop_decay: settings.hop_decay,
                mmr_lambda: settings.mmr_lambda,
            },
            seeds: trace.as_ref().map(|t| t.merged.clone()).unwrap_or_default(),
            selected_ids: result
                .included_memories
                .iter()
                .map(|m| m.id.clone())
                .collect(),
            walk: Some(
                trace
                    .as_ref()
                    .map(|t| {
                        t.walk
                            .iter()
                            .map(|w| RecordedWalk {
                                id: w.id.clone(),
                                score: w.score,
                                hops: w.hops as f64,
                                from: w.from.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            ranked: trace
                .as_ref()
                .map(|t| t.ranked.iter().map(|r| (r.id.clone(), r.score)).collect())
                .unwrap_or_default(),
            packed_tokens: estimate_tokens(&result.context) as f64,
            truncated: result.truncated,
            latency_ms: latency,
            never_store: policy.never_store,
        };
        bfm_core::metrics::observe(
            "bfm_recall_duration_seconds",
            &[],
            entered.elapsed().as_secs_f64(),
        );
        if abstained.is_some() {
            bfm_core::metrics::add("bfm_recall_abstained_total", &[], 1.0);
        }
        bfm_core::metrics::add("bfm_recall_packed_tokens_total", &[], input.packed_tokens);
        self.recorder.record(Served {
            ids: accessed_ids,
            at: accessed,
            input,
        });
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
}
