//! Graph-scoped API (`/v1/graphs` and `/v1/graphs/{graph}/...`).

mod algo;
mod mutate;
mod projections;
mod types;

pub use algo::{
    DiscoveredPath, GraphDirection, GraphPageRank, GraphPageRankResponse, GraphPageRankScore,
    GraphPath, GraphPathResponse, GraphSeed, GraphTraversalHit, GraphTraversalTelemetry,
    GraphTraverse, GraphTraverseResponse,
};
pub use mutate::{
    BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult, BatchRetract, BatchSetEdge, BatchSetNode,
    BatchWrite, BatchWriteCondition, MutateBatch, MutateBatchResponse, SupersessionCause,
};
pub use projections::{
    ProjectionDefinition, ProjectionDeleted, ProjectionList, ProjectionRecord,
    ProjectionSubgraphEdge, ProjectionSubgraphNode, ProjectionVersions, ResolvedProjection,
    TemporalConstraint,
};
pub use types::{
    AliasEntry, AliasEntryInput, AliasLogResponse, AliasVerdict, CommitAliasesResponse,
    CreateGraph, EdgeList, EdgeListQuery, ExtractionSnapshotResponse, GraphDeleted,
    GraphEdgeRecord, GraphInfo, GraphList, GraphNodeRecord, GraphOntologyBinding,
    GraphOntologyInit, GraphSearchHit, GraphSearchResponse, GraphView, HybridSearch, HybridWeights,
    LexicalSearch, NodeErased, NodeList, NodeListQuery, NodeQuery, OntologyDocument,
    OntologyImport, OntologyImportOutcome, ProvenanceCandidate, ProvenanceSearch,
    ProvenanceSearchResponse, PutVector, PutVectorResponse, QueryOrder, RecordSourceTurn,
    RecordSourceTurnResponse, RecurrenceBumpResponse, RecurrenceCounters, SnapshotEntity,
    SnapshotMemory, SourceTurn, SourceTurnListResponse, SourceTurnQuery, VectorSearch,
    VectorSearchResponse, VectorSpace,
};

use serde::Serialize;

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// Graph-scoped operations of a [`Client`], from [`Client::graphs`].
#[derive(Debug, Clone, Copy)]
pub struct Graphs<'a> {
    client: &'a Client,
}

impl Client {
    /// Graph-scoped operations: graph catalog, nodes, edges, atomic batch mutations,
    /// search, structured query, ontology import/export, projections, aliases,
    /// source turns, traversal, shortest paths, and Personalized PageRank.
    pub fn graphs(&self) -> Graphs<'_> {
        Graphs { client: self }
    }
}

#[derive(Serialize)]
struct CommitAliasesBody<'a> {
    entries: &'a [AliasEntryInput],
}

#[derive(Serialize)]
struct BumpRecurrenceBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<&'a str>,
}

#[derive(Serialize)]
struct PutProjectionBody<'a> {
    definition: &'a ProjectionDefinition,
}

fn push_view_query(
    query: &mut Vec<(&'static str, String)>,
    revision: Option<u64>,
    as_of: Option<&str>,
) {
    if let Some(rev) = revision {
        query.push(("revision", rev.to_string()));
    }
    if let Some(instant) = as_of {
        query.push(("as_of", instant.to_owned()));
    }
}

impl Graphs<'_> {
    /// List graphs registered in the catalog (`GET /v1/graphs`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list(&self) -> Result<GraphList, Error> {
        self.client.send(Call::new(ops::GRAPHS_LIST)).await
    }

    /// Create a graph (`POST /v1/graphs`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn create(&self, req: &CreateGraph) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_CREATE).accepting(&[201]).json(req)?)
            .await
    }

    /// Inspect a graph and its current revision (`GET /v1/graphs/{graph}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get(&self, graph: &str) -> Result<GraphInfo, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_GET).param(graph))
            .await
    }

    /// Drop a graph and its schema (`DELETE /v1/graphs/{graph}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn delete(&self, graph: &str) -> Result<GraphDeleted, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_DELETE).param(graph))
            .await
    }

    /// List nodes in `graph`, optionally filtered by type, limit, revision, or `as_of`
    /// (`GET /v1/graphs/{graph}/nodes`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_nodes(&self, graph: &str, filter: &NodeListQuery) -> Result<NodeList, Error> {
        let mut query = Vec::new();
        if let Some(node_type) = &filter.node_type {
            query.push(("type", node_type.clone()));
        }
        push_view_query(&mut query, filter.revision, filter.as_of.as_deref());
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        self.client
            .send(Call::new(ops::GRAPHS_NODES_LIST).param(graph).query(query))
            .await
    }

    /// Read one node in `graph`, optionally as of a revision or instant
    /// (`GET /v1/graphs/{graph}/nodes/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get_node(
        &self,
        graph: &str,
        id: &str,
        view: &GraphView,
    ) -> Result<GraphNodeRecord, Error> {
        let mut query = Vec::new();
        push_view_query(&mut query, view.revision, view.as_of.as_deref());
        self.client
            .send(
                Call::new(ops::GRAPHS_NODES_GET)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    /// Erase a node across all versions, vectors, and derived rows
    /// (`DELETE /v1/graphs/{graph}/nodes/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn erase_node(&self, graph: &str, id: &str) -> Result<NodeErased, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_NODES_ERASE).param(graph).param(id))
            .await
    }

    /// List edges in `graph`, optionally filtered by type, endpoints, limit, revision, or `as_of`
    /// (`GET /v1/graphs/{graph}/edges`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_edges(&self, graph: &str, filter: &EdgeListQuery) -> Result<EdgeList, Error> {
        let mut query = Vec::new();
        if let Some(edge_type) = &filter.edge_type {
            query.push(("type", edge_type.clone()));
        }
        if let Some(from) = &filter.from {
            query.push(("from", from.clone()));
        }
        if let Some(to) = &filter.to {
            query.push(("to", to.clone()));
        }
        push_view_query(&mut query, filter.revision, filter.as_of.as_deref());
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        self.client
            .send(Call::new(ops::GRAPHS_EDGES_LIST).param(graph).query(query))
            .await
    }

    /// Read one edge in `graph`, optionally as of a revision or instant
    /// (`GET /v1/graphs/{graph}/edges/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get_edge(
        &self,
        graph: &str,
        id: &str,
        view: &GraphView,
    ) -> Result<GraphEdgeRecord, Error> {
        let mut query = Vec::new();
        push_view_query(&mut query, view.revision, view.as_of.as_deref());
        self.client
            .send(
                Call::new(ops::GRAPHS_EDGES_GET)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    /// Execute an atomic batch of graph mutations (`POST /v1/graphs/{graph}/mutate`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails, exceeds the 1 MB body limit, or
    /// the server refuses it.
    pub async fn mutate(
        &self,
        graph: &str,
        batch: &MutateBatch,
    ) -> Result<MutateBatchResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_MUTATE).param(graph).json(batch)?)
            .await
    }

    /// Store a caller-supplied vector for a node (`PUT /v1/graphs/{graph}/nodes/{id}/vectors`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn put_vector(
        &self,
        graph: &str,
        id: &str,
        req: &PutVector,
    ) -> Result<PutVectorResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_NODES_PUT_VECTOR)
                    .param(graph)
                    .param(id)
                    .json(req)?,
            )
            .await
    }

    /// Search nearest visible nodes by text or caller-supplied vector
    /// (`POST /v1/graphs/{graph}/vectors/search`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn search_vectors(
        &self,
        graph: &str,
        req: &VectorSearch,
    ) -> Result<VectorSearchResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_VECTORS_SEARCH)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// BM25 lexical search over visible nodes (`POST /v1/graphs/{graph}/search/lexical`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn search_lexical(
        &self,
        graph: &str,
        req: &LexicalSearch,
    ) -> Result<GraphSearchResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SEARCH_LEXICAL)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// Hybrid BM25 and vector search merged by reciprocal-rank fusion
    /// (`POST /v1/graphs/{graph}/search/hybrid`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn search_hybrid(
        &self,
        graph: &str,
        req: &HybridSearch,
    ) -> Result<GraphSearchResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SEARCH_HYBRID)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// Structured query over visible nodes by type and property filters
    /// (`POST /v1/graphs/{graph}/query`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn query(&self, graph: &str, req: &NodeQuery) -> Result<NodeList, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_QUERY).param(graph).json(req)?)
            .await
    }

    /// Export a graph's ontology as JSON (`GET /v1/graphs/{graph}/ontology`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn export_ontology(
        &self,
        graph: &str,
        revision: Option<u64>,
    ) -> Result<OntologyDocument, Error> {
        let mut query = vec![("format", "json".to_owned())];
        if let Some(rev) = revision {
            query.push(("revision", rev.to_string()));
        }
        self.client
            .send(
                Call::new(ops::GRAPHS_ONTOLOGY_EXPORT)
                    .param(graph)
                    .query(query),
            )
            .await
    }

    /// Export a graph's ontology as profile TOML (`GET /v1/graphs/{graph}/ontology?format=toml`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn export_ontology_toml(
        &self,
        graph: &str,
        revision: Option<u64>,
    ) -> Result<String, Error> {
        let mut query = vec![("format", "toml".to_owned())];
        if let Some(rev) = revision {
            query.push(("revision", rev.to_string()));
        }
        self.client
            .send_text(
                Call::new(ops::GRAPHS_ONTOLOGY_EXPORT)
                    .param(graph)
                    .query(query),
                "application/toml, application/json",
            )
            .await
    }

    /// Import an ontology document (JSON or profile TOML) into an ontology graph
    /// (`POST /v1/graphs/{graph}/ontology/import`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn import_ontology(
        &self,
        graph: &str,
        req: &OntologyImport,
    ) -> Result<OntologyImportOutcome, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_ONTOLOGY_IMPORT)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// List live projection definitions of `graph` (`GET /v1/graphs/{graph}/projections`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_projections(&self, graph: &str) -> Result<ProjectionList, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_PROJECTIONS_LIST).param(graph))
            .await
    }

    /// Create or store a new version of a named projection definition
    /// (`PUT /v1/graphs/{graph}/projections/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn put_projection(
        &self,
        graph: &str,
        id: &str,
        definition: &ProjectionDefinition,
    ) -> Result<ProjectionRecord, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_PROJECTIONS_PUT)
                    .param(graph)
                    .param(id)
                    .accepting(&[200, 201])
                    .json(&PutProjectionBody { definition })?,
            )
            .await
    }

    /// Read the live version or a numbered version of a projection definition
    /// (`GET /v1/graphs/{graph}/projections/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get_projection(
        &self,
        graph: &str,
        id: &str,
        version: Option<u64>,
    ) -> Result<ProjectionRecord, Error> {
        let query = version
            .map(|v| vec![("version", v.to_string())])
            .unwrap_or_default();
        self.client
            .send(
                Call::new(ops::GRAPHS_PROJECTIONS_GET)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    /// Retire a projection definition while keeping its numbered versions readable
    /// (`DELETE /v1/graphs/{graph}/projections/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn delete_projection(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<ProjectionDeleted, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_PROJECTIONS_DELETE)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// List all stored versions of a projection definition, oldest first
    /// (`GET /v1/graphs/{graph}/projections/{id}/versions`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn projection_versions(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<ProjectionVersions, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_PROJECTIONS_VERSIONS)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Resolve a projection at a graph revision into a deterministic weighted subgraph
    /// (`GET /v1/graphs/{graph}/projections/{id}/resolve`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn resolve_projection(
        &self,
        graph: &str,
        id: &str,
        version: Option<u64>,
        revision: Option<u64>,
    ) -> Result<ResolvedProjection, Error> {
        let mut query = Vec::new();
        if let Some(v) = version {
            query.push(("version", v.to_string()));
        }
        if let Some(rev) = revision {
            query.push(("revision", rev.to_string()));
        }
        self.client
            .send(
                Call::new(ops::GRAPHS_PROJECTIONS_RESOLVE)
                    .param(graph)
                    .param(id)
                    .query(query),
            )
            .await
    }

    /// Read the entity alias decision log for `graph` (`GET /v1/graphs/{graph}/aliases`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_aliases(&self, graph: &str) -> Result<AliasLogResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_ALIASES_LIST).param(graph))
            .await
    }

    /// Append entity alias decisions to `graph`'s alias log (`POST /v1/graphs/{graph}/aliases`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn commit_aliases(
        &self,
        graph: &str,
        entries: &[AliasEntryInput],
    ) -> Result<CommitAliasesResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_ALIASES_COMMIT)
                    .param(graph)
                    .json(&CommitAliasesBody { entries })?,
            )
            .await
    }

    /// Record a conversation source turn in `graph` (`POST /v1/graphs/{graph}/source-turns`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn record_source_turn(
        &self,
        graph: &str,
        req: &RecordSourceTurn,
    ) -> Result<RecordSourceTurnResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SOURCE_TURNS_RECORD)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// Look up source turns in `graph` by id or session (`GET /v1/graphs/{graph}/source-turns`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_source_turns(
        &self,
        graph: &str,
        filter: &SourceTurnQuery,
    ) -> Result<SourceTurnListResponse, Error> {
        let mut query = Vec::new();
        if let Some(ids) = &filter.ids {
            query.push(("ids", ids.join(",")));
        }
        if let Some(session_key) = &filter.session_key {
            query.push(("session_key", session_key.clone()));
        }
        if let Some(limit) = filter.limit {
            query.push(("limit", limit.to_string()));
        }
        self.client
            .send(
                Call::new(ops::GRAPHS_SOURCE_TURNS_LIST)
                    .param(graph)
                    .query(query),
            )
            .await
    }

    /// Read a single source turn from `graph` (`GET /v1/graphs/{graph}/source-turns/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get_source_turn(&self, graph: &str, id: &str) -> Result<SourceTurn, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_SOURCE_TURNS_GET)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Increment the recurrence counter of a current memory node
    /// (`POST /v1/graphs/{graph}/nodes/{id}/recurrence`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn bump_recurrence(
        &self,
        graph: &str,
        id: &str,
        at: Option<&str>,
    ) -> Result<RecurrenceBumpResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_NODES_BUMP_RECURRENCE)
                    .param(graph)
                    .param(id)
                    .json(&BumpRecurrenceBody { at })?,
            )
            .await
    }

    /// Scored lexical and vector candidate search filtered by provenance session
    /// (`POST /v1/graphs/{graph}/corrections/candidates`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn correction_candidates(
        &self,
        graph: &str,
        req: &ProvenanceSearch,
    ) -> Result<ProvenanceSearchResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_CORRECTIONS_CANDIDATES)
                    .param(graph)
                    .json(req)?,
            )
            .await
    }

    /// Read the stored memory corpus, canonical entities, and alias log for extraction lookup
    /// (`GET /v1/graphs/{graph}/extraction/snapshot`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn extraction_snapshot(
        &self,
        graph: &str,
        include_superseded: Option<bool>,
    ) -> Result<ExtractionSnapshotResponse, Error> {
        let query = include_superseded
            .map(|flag| vec![("include_superseded", flag.to_string())])
            .unwrap_or_default();
        self.client
            .send(
                Call::new(ops::GRAPHS_EXTRACTION_SNAPSHOT)
                    .param(graph)
                    .query(query),
            )
            .await
    }

    /// Best-first traversal from seed nodes (`POST /v1/graphs/{graph}/traverse`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn traverse(
        &self,
        graph: &str,
        req: &GraphTraverse,
    ) -> Result<GraphTraverseResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_TRAVERSE).param(graph).json(req)?)
            .await
    }

    /// Find the shortest path between two nodes (`POST /v1/graphs/{graph}/paths`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn paths(&self, graph: &str, req: &GraphPath) -> Result<GraphPathResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_PATHS).param(graph).json(req)?)
            .await
    }

    /// Compute Personalized PageRank scores from seed nodes (`POST /v1/graphs/{graph}/pagerank`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn pagerank(
        &self,
        graph: &str,
        req: &GraphPageRank,
    ) -> Result<GraphPageRankResponse, Error> {
        self.client
            .send(Call::new(ops::GRAPHS_PAGERANK).param(graph).json(req)?)
            .await
    }
}
