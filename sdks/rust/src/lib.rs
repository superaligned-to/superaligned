#![doc = include_str!("../README.md")]

#[cfg(feature = "aclp")]
pub mod aclp;
mod client;
#[cfg(test)]
mod contract;
mod error;
pub mod graphs;
mod health;
mod ops;
mod recalls;
mod transport;
mod verbs;

pub use client::{Client, ClientBuilder, TokenFuture, TokenSource};
pub use error::{Error, ErrorKind};
pub use graphs::{
    ApplyBatch, ApplyBatchResponse, BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult,
    BatchRetract, BatchSetEdge, BatchSetNode, BatchWrite, BatchWriteCondition, BindGraphOntology,
    CreateGraph, EdgeList, EdgeListQuery, EmitEvent, EmitEventResponse, GraphDeleted,
    GraphDirection, GraphEdgeRecord, GraphEventRecord, GraphGc, GraphGcResponse, GraphInfo,
    GraphList, GraphNodeRecord, GraphOntologyBinding, GraphOntologyInit, GraphOntologyTarget,
    GraphSearchHit, GraphSearchResponse, GraphSeed, GraphStats, GraphTraversalHit,
    GraphTraversalTelemetry, GraphTraverse, GraphTraverseResponse, GraphView, Graphs,
    LexicalSearch, Link, LinkKind, ListEventsQuery, ListEventsResponse, NodeErased, NodeList,
    NodeListQuery, NodeQuery, OntologyDocument, OntologyImportOutcome, QueryOrder, Source,
    SupersessionCause, UpdateGraph,
};
pub use health::Health;
pub use recalls::{
    IncludedMemory, Recall, RecallResult, RecallSettings, RecallTelemetry, RecalledMemory,
    RecalledPlaybook, RecalledRelation, ScoredId, Trace,
};
pub use verbs::{Correct, Entity, LinkEdge, Remember, Retract, Update};
