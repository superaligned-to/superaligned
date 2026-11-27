#![doc = include_str!("../README.md")]

mod client;
#[cfg(test)]
mod contract;
mod error;
mod graph;
pub mod graphs;
mod health;
mod ingest;
mod memories;
mod ops;
mod page;
mod recalls;
mod transport;
mod turns;

pub use client::{Client, ClientBuilder};
pub use error::{Error, ErrorKind};
pub use graph::{Graph, GraphEdge, GraphNode};
pub use graphs::{
    AliasEntry, AliasEntryInput, AliasLogResponse, AliasVerdict, BatchAddEdge, BatchAddNode,
    BatchOp, BatchOpResult, BatchRetract, BatchSetEdge, BatchSetNode, BatchWrite,
    BatchWriteCondition, CommitAliasesResponse, CreateGraph, DiscoveredPath, EdgeList,
    EdgeListQuery, ExtractionSnapshotResponse, GraphDeleted, GraphDirection, GraphEdgeRecord,
    GraphInfo, GraphList, GraphNodeRecord, GraphOntologyBinding, GraphOntologyInit, GraphPageRank,
    GraphPageRankResponse, GraphPageRankScore, GraphPath, GraphPathResponse, GraphSearchHit,
    GraphSearchResponse, GraphSeed, GraphTraversalHit, GraphTraversalTelemetry, GraphTraverse,
    GraphTraverseResponse, GraphView, Graphs, HybridSearch, HybridWeights, LexicalSearch,
    MutateBatch, MutateBatchResponse, NodeErased, NodeList, NodeListQuery, NodeQuery,
    OntologyDocument, OntologyImport, OntologyImportOutcome, ProjectionDefinition,
    ProjectionDeleted, ProjectionList, ProjectionRecord, ProjectionSubgraphEdge,
    ProjectionSubgraphNode, ProjectionVersions, ProvenanceCandidate, ProvenanceSearch,
    ProvenanceSearchResponse, PutVector, PutVectorResponse, QueryOrder, RecordSourceTurn,
    RecordSourceTurnResponse, RecurrenceBumpResponse, RecurrenceCounters, ResolvedProjection,
    SnapshotEntity, SnapshotMemory, SourceTurn, SourceTurnListResponse, SourceTurnQuery,
    SupersessionCause, TemporalConstraint, VectorSearch, VectorSearchResponse, VectorSpace,
};
pub use health::{Alerts, Health, Problem};
pub use ingest::{Ingest, IngestResult, Item, ItemResult, ItemStatus, Kind};
pub use memories::{
    AttributeEdit, AttributesPatch, Frontmatter, Importance, Link, LinkKind, Memories, MemoryFile,
    MemoryListItem, MemoryQuery, MemorySearchItem, Search, SearchOrder, Source, StoredLink,
    StoredSource, Write, Written,
};
pub use page::{Page, Paging};
pub use recalls::{
    Feedback, FeedbackResult, IncludedMemory, Recall, RecallLogItem, RecallQuery, RecallResult,
    RecallSettings, RecalledMemory, Recalls, ScoredId, Surface, Trace, Verdict,
};
pub use turns::{Role, Turn, TurnResult, Turns};
