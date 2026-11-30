//! The memory service: its dependencies, clock and the id checks, split by use case.

mod agent;
mod batch;
mod clock;
mod communities;
mod deps;
pub mod graph_ops;
mod graph_projections;
mod graphs;
mod ids;
mod ops;
mod policy;
pub mod projection;
mod rank;
mod read;
mod recorder;
mod settings;
mod vectors;
mod warm;
mod write;

pub use crate::service::fault::{Fault, ServiceCode};
pub use agent::clamp;
pub use batch::{
    BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp, BatchCloseNodeOp,
    BatchMutation, BatchOpResult, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp,
    BatchUpdateAttributesOp, BatchWriteOp, MutationBatchOutcome, MutationBatchRequest,
    WriteCondition,
};
pub use clock::{Clock, MsFn, NowFn};
pub use communities::{
    CommunityEvolutionOutcome, CommunityEvolutionRequest, CommunityLevelDetail,
    CommunityMembersOutcome, CommunityMembersRequest, CommunityQuotas, CommunityRunOutcome,
    CommunityRunRequest, CommunitySummary, EvolutionRunRef,
};
pub use deps::{MemoryService, ServiceDeps};
pub use graph_ops::{
    GraphPageRankOutcome, GraphPageRankRequest, GraphPageRankScore, GraphPathOutcome,
    GraphPathReason, GraphPathRequest, GraphTraverseOutcome, GraphTraverseRequest,
};
pub use graph_projections::ResolvedProjection;
pub use graphs::{GraphServices, OntologyImportOutcome};
pub use ids::{assert_safe_id, memory_id_shape, require_text};
pub(crate) use policy::SEMANTIC_DEDUP_THRESHOLD;
pub use policy::WritePolicy;
pub use rank::{Laps, RankIn, RankOut, Stages};
pub use read::{
    CommunityQueryMember, CommunityQuerySummary, CountRequest, ListRequest, NodeQuery,
    NodeQueryOutcome, NodeView,
};
pub(crate) use settings::Eff;
pub use vectors::{
    ArmedSearch, CommunityRetrieval, HybridQuery, Probe, Ranked, Ranking, VectorHalf, arm_one,
    snapshot,
};
pub use write::tag_of;
