#![doc = include_str!("../README.md")]

mod client;
#[cfg(test)]
mod contract;
mod error;
pub mod graphs;
mod health;
mod ops;
mod recalls;
mod transport;

pub use client::{Client, ClientBuilder};
pub use error::{Error, ErrorKind};
pub use graphs::{
    BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult, BatchRetract, BatchSetEdge, BatchSetNode,
    BatchWrite, BatchWriteCondition, CommunityEvent, CommunityEventKind, CommunityEvolution,
    CommunityEvolutionResponse, CommunityEvolutionRun, CommunityLevel, CommunityLevelSummary,
    CommunityMember, CommunityMemberQuery, CommunityOverlap, CommunityRun, CommunityRunCancelled,
    CommunityRunDeleted, CommunityRunLevels, CommunityRunList, CommunityRunMembers,
    CommunityRunRecord, CommunitySummary, CreateGraph, DiscoveredPath, EdgeList, EdgeListQuery,
    GraphDeleted, GraphDirection, GraphEdgeRecord, GraphInfo, GraphList, GraphNodeRecord,
    GraphOntologyBinding, GraphOntologyInit, GraphPageRank, GraphPageRankResponse,
    GraphPageRankScore, GraphPath, GraphPathResponse, GraphSearchHit, GraphSearchResponse,
    GraphSeed, GraphTraversalHit, GraphTraversalTelemetry, GraphTraverse, GraphTraverseResponse,
    GraphView, Graphs, HybridSearch, HybridWeights, LexicalSearch, Link, LinkKind, MutateBatch,
    MutateBatchResponse, NodeErased, NodeList, NodeListQuery, NodeQuery, OntologyDocument,
    OntologyImportOutcome, ProjectionDefinition, ProjectionDeleted, ProjectionList,
    ProjectionRecord, ProjectionSubgraphEdge, ProjectionSubgraphNode, ProjectionVersions,
    PutVector, PutVectorResponse, QueryOrder, ResolvedProjection, Source, SupersessionCause,
    TemporalConstraint, VectorSearch, VectorSearchResponse, VectorSpace,
};
pub use health::Health;
pub use recalls::{
    IncludedMemory, Recall, RecallResult, RecallSettings, RecalledMemory, Recalls, ScoredId, Trace,
};
