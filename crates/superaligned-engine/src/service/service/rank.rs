use std::sync::{Arc, LazyLock};
use std::time::Instant;

use tokio::sync::Semaphore;

use crate::core::access::{Permit, Read};
use crate::core::graph::traverse::TraversalOptions;
use crate::core::rank::{
    Admission, RankDeps, RankRequest, Ranking, SavedTurns, Weights, rank_seeded, seed_admitted,
};
use crate::core::search::bm25::is_acknowledgement_prompt;
use crate::core::search::vector::VectorHit;

use crate::store::port::{RecallEventRecord, StorageLike};

use crate::service::fault::Fault;

use super::projection::Projection;
use super::recorder::Served;
use super::search::ArmedSearch;
use super::{MemoryService, MsFn};

pub type Stages = Vec<(&'static str, f64)>;

const ENTITY_VECTOR_LIMIT: usize = 8;
const BELOW_FLOOR_KEEP: usize = 4;

static SEEDING: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(std::thread::available_parallelism().map_or(1, usize::from)));

fn floor_hits(hits: Vec<VectorHit>, min_cosine: f64, limit: usize) -> Vec<VectorHit> {
    if hits.iter().any(|hit| hit.cosine >= min_cosine) {
        return hits
            .into_iter()
            .filter(|hit| hit.cosine >= min_cosine)
            .collect();
    }
    hits.into_iter().take(limit.min(BELOW_FLOOR_KEEP)).collect()
}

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
    pub saved_turns: SavedTurns,
    pub graph: TraversalOptions,
    pub weights: Weights,
    pub vectors_until: Instant,
}

fn admission<'a>(proj: &'a Projection, rreq: &'a RankRequest, now_ms: f64) -> Admission<'a> {
    Admission::new(
        &proj.admission,
        rreq,
        now_ms,
        proj.scope_index(),
        Some(&proj.aliases),
    )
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
        let should_embed = self.embeddings.is_enabled()
            && !(req.min_relevance > 0.0 && is_acknowledgement_prompt(&req.prompt));
        let model = self.embeddings.model_identity();
        laps.lap("context");
        let embedding = async {
            if !should_embed || !self.storage.has_embeddings(&model).await.unwrap_or(false) {
                return Ok::<_, Fault>(None);
            }
            let started = Instant::now();
            let query = self
                .queries
                .embed(&self.embeddings, &req.prompt, req.vectors_until)
                .await;
            Ok(Some((started, query)))
        };
        let seeding = async {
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
                saved_turns: req.saved_turns,
                graph: Some(req.graph),
                weights,
            };
            let wall_ms = Arc::clone(&self.clock.wall_ms);
            let turn = SEEDING
                .acquire()
                .await
                .map_err(|e| Fault::internal(e.to_string()))?;
            tokio::task::spawn_blocking(move || {
                let _turn = turn;
                let now_ms = wall_ms();
                let admission = admission(&proj, &rreq, now_ms);
                let mut search =
                    ArmedSearch::new(&proj.snap).primed(proj.ns.clone(), proj.bm25.clone());
                let seeded = seed_admitted(&mut search, &rreq, &admission)
                    .map_err(|e| Fault::internal(e.message))?;
                let allowed = if should_embed {
                    admission.vector_ids()
                } else {
                    Vec::new()
                };
                drop((search, admission));
                Ok((proj, rreq, now_ms, seeded, allowed))
            })
            .await
            .map_err(|e| Fault::internal(e.to_string()))?
        };
        let (embedded, (proj, rreq, now_ms, mut seeded, allowed)) =
            tokio::try_join!(embedding, seeding)?;

        if should_embed && embedded.is_none() {
            seeded.vector_used = false;
            seeded.vector_degraded = true;
        }
        if let Some((started, embedded)) = embedded {
            let searched = match embedded {
                Ok(query) => {
                    let limit = usize::try_from(rreq.width.max(1))
                        .unwrap_or(16)
                        .saturating_mul(2);
                    let lexical_ids: Vec<String> =
                        seeded.lexical.iter().map(|hit| hit.id.clone()).collect();
                    let min_cos = if rreq.min_relevance > 0.0 {
                        self.embeddings.min_cosine()
                    } else {
                        0.0
                    };
                    tokio::try_join!(
                        self.storage
                            .nearest_embeddings(&model, &query, &allowed, limit),
                        self.storage.embedding_cosines(&model, &query, &lexical_ids),
                        self.storage
                            .nearest_entity_embeddings(&model, &query, ENTITY_VECTOR_LIMIT),
                    )
                    .map(|found| (found, min_cos, limit))
                    .map_err(|e| e.to_string())
                }
                Err(err) => Err(err),
            };
            match searched {
                Ok(((nearest, cosines, entities), min_cos, limit)) => {
                    seeded.vector = admission(&proj, &rreq, now_ms)
                        .confirmed(&proj.snap, floor_hits(nearest, min_cos, limit));
                    seeded.lexical_cosines = cosines
                        .into_iter()
                        .map(|hit| (hit.id, hit.cosine))
                        .collect();
                    seeded.entity_vector = entities;
                    seeded.min_cosine = min_cos;
                    seeded.vector_used = true;
                    seeded.vector_degraded = false;
                }
                Err(err) => {
                    let elapsed_ms =
                        (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
                    crate::core::log::warn(
                        "embeddings",
                        "vector search failed; falling back to BM25",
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
        self.recorder.record(Served {
            ids,
            at: accessed,
            event: None,
        });
    }

    pub fn record_recall_event(
        &self,
        accessed: String,
        ids: Vec<String>,
        event: RecallEventRecord,
    ) {
        self.recorder.record(Served {
            ids,
            at: accessed,
            event: Some(event),
        });
    }
}
