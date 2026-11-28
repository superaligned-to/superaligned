//! Ranking: seed, traverse and rank the memories for a prompt in one call.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::access::{Permit, Read};
use crate::core::graph::traverse::TraversalOptions;
use crate::core::rank::{RankDeps, RankRequest, Ranking, Weights, rank_seeded, seed_stage};
use crate::core::search::port::SearchHit;

use crate::store::port::StorageLike;

use crate::service::fault::Fault;
use crate::service::recall::log::RecallInput;

use super::projection::Projection;
use super::recorder::Served;
use super::sources::TurnIndex;
use super::vectors::{ArmedSearch, EXCEEDED, arm_one, arm_with_turns};
use super::{MemoryService, MsFn};

pub type Stages = Vec<(&'static str, f64)>;

/// The stages one request ran and the milliseconds each took.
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

    /// Closes the stage that ran since the last lap under `name`.
    pub fn lap(&mut self, name: &'static str) {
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
pub struct RankIn {
    pub prompt: String,
    /// The instant the run is pinned to; the service clock when absent.
    pub as_of_ms: Option<f64>,
    /// Soft budget for setup and query embedding, in milliseconds.
    pub semantic_budget_ms: Option<u64>,
    /// How many candidates the seed search draws.
    pub width: i64,
    /// How many candidates diversification keeps.
    pub depth: i64,
    pub include_derived: bool,
    /// Seed the read set's source turns beside its memories.
    pub with_turns: bool,
    pub graph: TraversalOptions,
    pub weights: Weights,
    /// Optional derived community run id to boost candidates sharing a community
    /// with top seeds.
    pub community_run_id: Option<String>,
    /// Hierarchy level within `community_run_id` (defaults to `0`).
    pub community_level: Option<i32>,
    /// Optional weight boosting candidates that share a community with top seeds.
    pub community_weight: Option<f64>,
}

/// The read set's source turns and the hits the prompt drew from them.
pub struct TurnHits {
    pub index: Arc<TurnIndex>,
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
}

pub struct RankOut {
    pub ranking: Ranking,
    /// The read projection the ranking ran over.
    pub proj: Arc<Projection>,
    pub turns: Option<TurnHits>,
    pub laps: Laps,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// The engine's ranking call: seed, merge, traverse, boost and diversify
    /// the read set's memories for a prompt, under the request's weights.
    pub async fn rank(&self, p: Permit<'_, Read>, req: &RankIn) -> Result<RankOut, Fault> {
        if let Some(w) = req.community_weight
            && (!w.is_finite() || w < 0.0)
        {
            return Err(Fault::range(
                "community_weight must be a finite non-negative number",
            ));
        }
        if req.community_weight.is_some_and(|w| w > 0.0) && req.community_run_id.is_none() {
            return Err(Fault::range("community_weight requires community_run_id"));
        }
        let community_map = match req.community_run_id.as_deref() {
            Some(run_id) => {
                self.check_graph(p)?;
                Some(
                    self.load_community_map(run_id, req.community_level.unwrap_or(0))
                        .await?,
                )
            }
            None => None,
        };
        let namespace = p.graph().as_str();
        let read = [namespace.to_owned()];
        let semantic_deadline = req
            .semantic_budget_ms
            .map(|ms| tokio::time::Instant::now() + std::time::Duration::from_millis(ms));
        let mut laps = Laps::new(&self.clock.mono_ms);
        let rreq = RankRequest {
            prompt: req.prompt.clone(),
            namespace: namespace.to_owned(),
            namespaces: Some(read.to_vec()),
            as_of_ms: req.as_of_ms,
            width: req.width,
            depth: req.depth,
            include_derived: req.include_derived,
            graph: Some(req.graph),
            weights: req.weights.clone(),
            community_weight: req.community_weight,
        };
        laps.lap("context");
        let width = req.width;
        let turn_idx = if req.with_turns {
            self.turn_index(&read).await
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
            let text = req.prompt.clone();
            tokio::spawn(async move {
                let at = mono();
                if let (false, true, Some(emb)) = (warming, with_turns, emb.as_deref()) {
                    let (vectors, turns) =
                        arm_with_turns(&dir, emb, &text, width, semantic_deadline).await;
                    return (vectors, turns.ok(), mono() - at);
                }
                let vectors = if warming {
                    HashMap::from([(text, Err(super::warm::WARMING.to_owned()))])
                } else {
                    arm_one(&dir, emb.as_deref(), &text, width, semantic_deadline).await
                };
                (vectors, None, mono() - at)
            })
        };
        let at = (self.clock.mono_ms)();
        let proj = self
            .projections
            .get(&*self.storage, &self.data_dir, &read)
            .await?;
        let late = semantic_deadline.is_some_and(|d| tokio::time::Instant::now() >= d);
        let lexical = proj.bm25.search(&req.prompt, width);
        let prep_ms = (self.clock.mono_ms)() - at;
        let (mut vectors, turn_vectors, embed_ms) = embed.await.unwrap_or_else(|e| {
            let failed = format!("query embedding failed: {e}");
            (
                HashMap::from([(req.prompt.clone(), Err(failed))]),
                None,
                0.0,
            )
        });
        let warming = matches!(vectors.get(&req.prompt), Some(Err(e)) if e == super::warm::WARMING);
        if late && self.embeddings.is_some() && !warming {
            vectors = HashMap::from([(req.prompt.clone(), Err(EXCEEDED.to_owned()))]);
        }
        laps.overlapped(&[("projection", prep_ms), ("vectors", embed_ms)]);
        let now_ms = (self.clock.wall_ms)();
        let turns = turn_idx.map(|index| TurnHits {
            lexical: index
                .bm25
                .search(&req.prompt, width)
                .into_iter()
                .map(|(id, score)| SearchHit { id, score })
                .collect(),
            vector: turn_vectors.unwrap_or_default(),
            index,
        });
        let ranking = {
            let mut search = ArmedSearch::new(&proj.snap, vectors)
                .primed(proj.key.clone(), proj.bm25.clone())
                .with_lexical(&proj.key, &req.prompt, width, lexical);
            let mut deps = RankDeps {
                source: &proj.snap,
                search: &mut search,
                now_ms,
                graph: Some(proj.graph()),
                aliases: Some(&proj.aliases),
                communities: community_map.as_ref(),
            };
            let seeded = seed_stage(&mut deps, &rreq).map_err(|e| Fault::internal(e.message))?;
            laps.lap("seed");
            rank_seeded(&deps, &rreq, seeded)
        };
        Ok(RankOut {
            ranking,
            proj,
            turns,
            laps,
        })
    }

    /// Queues the record of what a recall served: access for the selected ids
    /// at `accessed`, then the log line. A full queue costs the record, never
    /// the answer.
    pub fn record_recall(&self, accessed: String, input: RecallInput) {
        self.recorder.record(Served {
            ids: input.selected_ids.clone(),
            at: accessed,
            input,
        });
    }
}
