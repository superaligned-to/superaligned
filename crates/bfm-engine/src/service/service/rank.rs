use std::sync::Arc;

use crate::core::access::{Permit, Read};
use crate::core::graph::traverse::TraversalOptions;
use crate::core::rank::{RankDeps, RankRequest, Ranking, Weights, rank_seeded, seed_stage};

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
    pub workspace: Option<String>,
    pub strict_workspace: bool,
    pub min_relevance: f64,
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
        let rreq = RankRequest {
            prompt: req.prompt.clone(),
            namespace: namespace.to_owned(),
            as_of_ms: req.as_of_ms,
            width: req.width,
            depth: req.depth,
            include_derived: req.include_derived,
            include_archived: req.include_archived,
            workspace: req.workspace.clone(),
            strict_workspace: req.strict_workspace,
            min_relevance: req.min_relevance,
            graph: Some(req.graph),
            weights: req.weights.clone(),
        };
        laps.lap("context");
        let proj = self.projections.get(&*self.storage, namespace).await?;
        laps.lap("projection");
        let now_ms = (self.clock.wall_ms)();
        let ranking = {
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
            let seeded = seed_stage(&mut deps, &rreq).map_err(|e| Fault::internal(e.message))?;
            laps.lap("seed");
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
