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
    ApplyBatch, ApplyBatchResponse, BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult,
    BatchRetract, BatchSetEdge, BatchSetNode, BatchWrite, BatchWriteCondition, CreateGraph,
    EdgeList, EdgeListQuery, GraphDeleted, GraphDirection, GraphEdgeRecord, GraphInfo, GraphList,
    GraphNodeRecord, GraphOntologyBinding, GraphOntologyInit, GraphSearchHit, GraphSearchResponse,
    GraphSeed, GraphTraversalHit, GraphTraversalTelemetry, GraphTraverse, GraphTraverseResponse,
    GraphView, Graphs, HybridSearch, HybridWeights, LexicalSearch, Link, LinkKind, NodeErased,
    NodeList, NodeListQuery, NodeQuery, OntologyDocument, OntologyImportOutcome, PutVector,
    PutVectorResponse, QueryOrder, Source, SupersessionCause, VectorSearch, VectorSearchResponse,
    VectorSpace,
};
pub use health::Health;
pub use recalls::{
    IncludedMemory, Recall, RecallResult, RecallSettings, RecalledMemory, Recalls, ScoredId, Trace,
};
