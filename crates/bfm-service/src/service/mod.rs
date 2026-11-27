//! The memory service: its dependencies, clock and the id checks, split by use case.

mod admin_reads;
mod agent;
mod batch;
mod clock;
mod communities;
mod deps;
mod graph;
pub mod graph_ops;
mod graph_projections;
mod graphs;
mod ids;
mod ops;
mod policy;
pub mod projection;
mod queue_admin;
mod rank;
mod read;
mod recorder;
mod scoped;
mod settings;
mod sources;
mod vectors;
mod warm;
mod worker_ops;
mod write;

pub use crate::fault::{Fault, ServiceCode};
pub use admin_reads::{IngestLogIn, RecallLogIn};
pub use agent::{OBSERVE_EVENTS, clamp};
pub use batch::{
    BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp, BatchCloseNodeOp,
    BatchMutation, BatchOpResult, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp,
    BatchUpdateAttributesOp, BatchWriteOp, MutationBatchOutcome, MutationBatchRequest,
    WriteCondition, screen_edge_for_batch,
};
pub use clock::{Clock, MsFn, NowFn};
pub use communities::{
    CommunityEvolutionOutcome, CommunityEvolutionRequest, CommunityLevelDetail,
    CommunityMembersOutcome, CommunityMembersRequest, CommunityQuotas, CommunityRunOutcome,
    CommunityRunRequest, CommunitySummary, EvolutionRunRef,
};
pub use deps::{LogSink, MemoryService, ServiceDeps};
pub use graph_ops::{
    GraphPageRankOutcome, GraphPageRankRequest, GraphPageRankScore, GraphPathOutcome,
    GraphPathReason, GraphPathRequest, GraphTraverseOutcome, GraphTraverseRequest,
};
pub use graph_projections::ResolvedProjection;
pub use graphs::{GraphServices, OntologyImportOutcome, default_ontology_graph_name};
pub use ids::{assert_safe_id, memory_id_shape, require_text};
pub(crate) use ops::FeedbackWindows;
pub use ops::{ConfirmRequest, PurgeRequest};
pub use policy::IngestPolicy;
pub(crate) use policy::{PolicyReader, SEMANTIC_DEDUP_THRESHOLD};
pub use queue_admin::IngestQueueIn;
pub use rank::{Laps, RankIn, RankOut, Stages, TurnHits};
pub use read::{
    CommunityQueryMember, CommunityQuerySummary, CountRequest, ListRequest, NodeQuery,
    NodeQueryOutcome, NodeView,
};
pub(crate) use settings::Eff;
pub use sources::{RecordTurnInput, RecordTurnOutcome, SourceTurnLookup, TurnIndex};
pub use vectors::{
    ArmedSearch, CommunityRetrieval, HybridQuery, Probe, Ranked, Ranking, VectorHalf, arm_one,
    node_vectors, snapshot,
};
pub use worker_ops::{
    ExtractionSnapshot, ProvenanceSearchRequest, ProvenanceSearchResult, SnapshotEntity,
    SnapshotMemory,
};
pub(crate) use write::ensure_screened;
pub use write::{WriteRequest, Written, tag_of};
