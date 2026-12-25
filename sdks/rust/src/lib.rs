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
    BatchRetract, BatchSetEdge, BatchSetNode, BatchWrite, BatchWriteCondition, BindGraphSchema,
    CreateGraph, EdgeList, EdgeListQuery, EmitEvent, EmitEventResponse, GraphDeleted,
    GraphDirection, GraphEdgeRecord, GraphEventRecord, GraphGc, GraphGcResponse, GraphInfo,
    GraphList, GraphNodeRecord, GraphSchemaBinding, GraphSchemaInit, GraphSchemaTarget,
    GraphSearchHit, GraphSearchResponse, GraphSeed, GraphStats, GraphTraversalHit,
    GraphTraversalTelemetry, GraphTraverse, GraphTraverseResponse, GraphView, Graphs,
    LexicalSearch, Link, LinkKind, ListEventsQuery, ListEventsResponse, NodeErased, NodeList,
    NodeListQuery, NodeQuery, QueryOrder, SchemaDocument, SchemaImportOutcome, Source,
    SupersessionCause, UpdateGraph,
};
#[expect(deprecated, reason = "the old names stay available")]
pub use graphs::{
    BindGraphOntology, GraphOntologyBinding, GraphOntologyInit, GraphOntologyTarget,
    OntologyDocument, OntologyImportOutcome,
};
pub use health::Health;
pub use recalls::{
    IncludedMemory, Recall, RecallResult, RecallSettings, RecallTelemetry, RecalledMemory,
    RecalledPlaybook, RecalledRelation, ScoredId, Trace,
};
pub use verbs::{Correct, Entity, LinkEdge, Remember, Retract, Update};
