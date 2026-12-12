use std::sync::{Arc, PoisonError};

use crate::core::access::{Permit, Read};
use crate::core::graph::traverse::TraversalOptions;
use crate::core::rank::{
    RankDeps, RankRequest, Ranking, Weights, rank_seeded, seed_stage, vector_seed_rejection,
};
use crate::core::search::bm25::is_acknowledgement_prompt;
use crate::core::source::MemorySource;

use crate::store::port::StorageLike;

use crate::service::fault::Fault;

use super::projection::Projection;
use super::recorder::Served;
use super::search::ArmedSearch;
use super::{MemoryService, MsFn};

pub type Stages = Vec<(&'static str, f64)>;

pub struct Laps {
    mono: MsFn,
    at: f64,
    pub stages: Stages,
}

impl Laps {
    fn new(mono: &MsFn) -> Self {
        Self {
            mono: mono.clone(),
            at: mono(),
            stages: Vec::new(),
        }
    }

    pub fn lap(&mut self, name: &'static str) {
        let now = (self.mono)();
        self.stages.push((name, now - self.at));
        self.at = now;
    }
}

#[derive(Clone, Debug)]
pub struct RankIn {
    pub prompt: String,
    pub as_of_ms: Option<f64>,
    pub width: i64,
    pub depth: i64,
    pub include_derived: bool,
    pub include_archived: bool,
    pub include_candidates: bool,
    pub workspace: Option<String>,
    pub strict_workspace: bool,
    pub min_relevance: f64,
    pub principal: Option<String>,
    pub graph: TraversalOptions,
    pub weights: Weights,
}

pub struct RankOut {
    pub ranking: Ranking,
    pub proj: Arc<Projection>,
    pub laps: Laps,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn rank(&self, p: Permit<'_, Read>, req: &RankIn) -> Result<RankOut, Fault> {
        let namespace = p.graph().as_str();
        let mut laps = Laps::new(&self.clock.mono_ms);
        let filter_candidates =
            self.learning.effective_candidate_filtering() && !req.include_candidates;
        let suppress_contradictions = self.learning.effective_contradiction_suppression();
        let mut weights = req.weights.clone();
        weights.type_decay = self.learning.effective_type_decay();
        laps.lap("context");
        let proj = self.projections.get(&*self.storage, namespace).await?;
        laps.lap("projection");
        let in_openclaw_group = req
            .workspace
            .as_deref()
            .is_some_and(|w| w.trim().to_ascii_lowercase().starts_with("openclaw:group:"));
        let effective_principal = req
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                (!in_openclaw_group)
                    .then(|| proj.principal.clone())
                    .flatten()
            });
        let rreq = RankRequest {
            prompt: req.prompt.clone(),
            namespace: namespace.to_owned(),
            as_of_ms: req.as_of_ms,
            width: req.width,
            depth: req.depth,
            include_derived: req.include_derived,
            include_archived: req.include_archived,
            filter_candidates,
            suppress_contradictions,
            workspace: req.workspace.clone(),
            strict_workspace: req.strict_workspace,
            min_relevance: req.min_relevance,
            principal: effective_principal,
            graph: Some(req.graph),
            weights,
        };
        let now_ms = (self.clock.wall_ms)();
        let mut seeded = {
            let mut search =
                ArmedSearch::new(&proj.snap).primed(proj.ns.clone(), proj.bm25.clone());
            let mut deps = RankDeps {
                source: &proj.snap,
                search: &mut search,
                now_ms,
                graph: Some(proj.graph()),
                aliases: Some(&proj.aliases),
                scope_index: Some(proj.scope_index()),
            };
            seed_stage(&mut deps, &rreq).map_err(|e| Fault::internal(e.message))?
        };

        let should_embed = self.embeddings.is_enabled()
            && !(rreq.min_relevance > 0.0 && is_acknowledgement_prompt(&rreq.prompt));
        if should_embed {
            let loaded_ok = self
                .embeddings
                .ensure_loaded(namespace, &*self.storage)
                .await;
            let index = self.embeddings.index_for(namespace);
            let has_vectors = loaded_ok.is_ok()
                && !index
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_empty();
            if has_vectors {
                let embed_started = std::time::Instant::now();
                match self.embeddings.embed_query(&rreq.prompt).await {
                    Ok(query_unit) => {
                        let scope = proj.scope_index();
                        let aliases = Some(&proj.aliases);
                        let target_ws = rreq
                            .strict_workspace
                            .then_some(rreq.workspace.as_deref())
                            .flatten()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let as_of_ms = seeded.as_of_ms;
                        let allow = |id: &str| -> bool {
                            let Some(file) = proj.snap.get_memory_by_id(id) else {
                                return false;
                            };
                            vector_seed_rejection(
                                &file,
                                as_of_ms,
                                rreq.include_archived,
                                rreq.filter_candidates,
                                target_ws,
                                scope,
                                aliases,
                            )
                            .is_none()
                        };
                        let vec_limit = usize::try_from(rreq.width.max(1))
                            .unwrap_or(16)
                            .saturating_mul(2);
                        let min_cos = if rreq.min_relevance > 0.0 {
                            self.embeddings.min_cosine()
                        } else {
                            0.0
                        };
                        let guard = index.read().unwrap_or_else(PoisonError::into_inner);
                        seeded.vector =
                            guard.search_cosine_min(&query_unit, vec_limit, min_cos, Some(&allow));
                        for lex in &seeded.lexical {
                            if let Some(cos) = guard.cosine_with_id(&lex.id, &query_unit) {
                                seeded.lexical_cosines.insert(lex.id.clone(), cos);
                            }
                        }
                        seeded.min_cosine = min_cos;
                        seeded.vector_used = true;
                        seeded.vector_degraded = false;
                    }
                    Err(err) => {
                        let elapsed_ms = (embed_started.elapsed().as_secs_f64() * 1000.0 * 100.0)
                            .round()
                            / 100.0;
                        crate::core::log::warn(
                            "embeddings",
                            "query embedding failed; falling back to BM25",
                            &[
                                ("graph", serde_json::Value::String(namespace.to_owned())),
                                ("elapsed_ms", crate::core::json::num(elapsed_ms)),
                                (
                                    "timeout_ms",
                                    serde_json::Value::from(
                                        self.embeddings.config().effective_timeout_ms(),
                                    ),
                                ),
                                ("error", serde_json::Value::String(err)),
                            ],
                        );
                        seeded.vector_used = false;
                        seeded.vector_degraded = true;
                    }
                }
            } else {
                seeded.vector_used = false;
                seeded.vector_degraded = true;
            }
        }
        laps.lap("seed");

        let ranking = {
            let mut search =
                ArmedSearch::new(&proj.snap).primed(proj.ns.clone(), proj.bm25.clone());
            let deps = RankDeps {
                source: &proj.snap,
                search: &mut search,
                now_ms,
                graph: Some(proj.graph()),
                aliases: Some(&proj.aliases),
                scope_index: Some(proj.scope_index()),
            };
            let ranking = rank_seeded(&deps, &rreq, seeded);
            laps.lap("rank");
            ranking
        };
        Ok(RankOut {
            ranking,
            proj,
            laps,
        })
    }

    pub fn record_recall(&self, accessed: String, ids: Vec<String>) {
        self.recorder.record(Served { ids, at: accessed });
    }
}
