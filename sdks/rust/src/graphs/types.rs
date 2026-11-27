use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

/// How a graph's ontology is initialized when creating a graph with [`CreateGraph`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum GraphOntologyInit {
    /// Use the server's configured default ontology.
    #[default]
    Default,
    /// Create an explicitly schemaless graph (`"none"`).
    None,
    /// Create an ontology graph governed by the fixed metamodel (`"metamodel"`).
    Metamodel,
    /// Pin the new graph to an existing ontology graph (optionally at a specific revision).
    Pinned {
        /// Name of the ontology graph to pin.
        graph: String,
        /// Optional ontology graph revision; defaults to its current revision when `None`.
        revision: Option<u64>,
    },
}

impl Serialize for GraphOntologyInit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct PinnedRef<'a> {
            graph: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            revision: Option<u64>,
        }
        match self {
            Self::Default => serializer.serialize_str("default"),
            Self::None => serializer.serialize_str("none"),
            Self::Metamodel => serializer.serialize_str("metamodel"),
            Self::Pinned { graph, revision } => PinnedRef {
                graph,
                revision: *revision,
            }
            .serialize(serializer),
        }
    }
}

/// Request to create a named graph via [`super::Graphs::create`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateGraph {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ontology: Option<GraphOntologyInit>,
}

impl CreateGraph {
    /// Create a graph named `name` with the server's default ontology binding.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ontology: None,
        }
    }

    /// Choose the ontology binding mode for the new graph.
    #[must_use]
    pub fn ontology(mut self, ontology: GraphOntologyInit) -> Self {
        self.ontology = Some(ontology);
        self
    }
}

/// The ontology binding recorded on a graph in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphOntologyBinding {
    /// Binding mode: `"unset"`, `"none"`, `"metamodel"`, or `"pinned"`.
    pub mode: String,
    /// Name of the pinned ontology graph, when `mode == "pinned"`.
    #[serde(default)]
    pub graph: Option<String>,
    /// Pinned ontology revision, when `mode == "pinned"`.
    #[serde(default)]
    pub revision: Option<i64>,
}

/// Metadata and current revision for one graph.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphInfo {
    /// Graph name.
    pub name: String,
    /// Ontology binding recorded on this graph.
    pub ontology: GraphOntologyBinding,
    /// Current revision, when returned by the endpoint.
    #[serde(default)]
    pub revision: Option<i64>,
}

/// Catalog listing returned by [`super::Graphs::list`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphList {
    /// Graphs registered in the catalog.
    pub graphs: Vec<GraphInfo>,
}

/// Confirmation returned by [`super::Graphs::delete`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphDeleted {
    /// Name of the deleted graph.
    pub name: String,
    /// Whether the graph was dropped.
    pub deleted: bool,
}

/// Point-in-time selector shared by node and edge reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphView {
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
}

impl GraphView {
    /// Read the latest graph state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Read as of a specific non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Filter validity windows as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

/// Filters for [`super::Graphs::list_nodes`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeListQuery {
    pub(crate) node_type: Option<String>,
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
    pub(crate) limit: Option<u64>,
}

impl NodeListQuery {
    /// Unfiltered node query.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restrict to nodes of this type.
    #[must_use]
    pub fn node_type(mut self, node_type: impl Into<String>) -> Self {
        self.node_type = Some(node_type.into());
        self
    }

    /// Read as of this non-negative revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Filter validity windows as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Cap the number of returned nodes.
    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// A versioned graph node record.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphNodeRecord {
    /// Node identifier.
    pub id: String,
    /// Node type name.
    #[serde(rename = "type")]
    pub kind: String,
    /// Structured node properties.
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    /// Text content for memory nodes, when present.
    #[serde(default)]
    pub content: Option<String>,
    /// Start of validity interval (ISO 8601), when bounded.
    #[serde(default)]
    pub valid_at: Option<String>,
    /// End of validity interval (ISO 8601), when closed.
    #[serde(default)]
    pub invalid_at: Option<String>,
    /// Provenance metadata recorded on this node version.
    #[serde(default)]
    pub provenance: BTreeMap<String, Value>,
}

/// Result of listing or querying nodes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct NodeList {
    /// Graph name.
    pub graph: String,
    /// Revision the nodes were read at.
    pub revision: i64,
    /// Matching nodes.
    pub nodes: Vec<GraphNodeRecord>,
}

/// Result of erasing a node via [`super::Graphs::erase_node`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct NodeErased {
    /// Id of the erased node.
    pub id: String,
    /// Whether the node was erased.
    pub erased: bool,
}

/// Filters for [`super::Graphs::list_edges`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EdgeListQuery {
    pub(crate) edge_type: Option<String>,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
    pub(crate) limit: Option<u64>,
}

impl EdgeListQuery {
    /// Unfiltered edge query.
    pub fn new() -> Self {
        Self::default()
    }

    /// Restrict to edges of this type.
    #[must_use]
    pub fn edge_type(mut self, edge_type: impl Into<String>) -> Self {
        self.edge_type = Some(edge_type.into());
        self
    }

    /// Restrict to edges starting at this node id.
    #[must_use]
    pub fn from(mut self, from: impl Into<String>) -> Self {
        self.from = Some(from.into());
        self
    }

    /// Restrict to edges ending at this node id.
    #[must_use]
    pub fn to(mut self, to: impl Into<String>) -> Self {
        self.to = Some(to.into());
        self
    }

    /// Read as of this non-negative revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Filter validity windows as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Cap the number of returned edges.
    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// A versioned graph edge record.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphEdgeRecord {
    /// Edge identifier.
    pub id: String,
    /// Edge type name.
    #[serde(rename = "type")]
    pub kind: String,
    /// Source node id.
    pub from: String,
    /// Target node id.
    pub to: String,
    /// Structured edge properties.
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    /// Start of validity interval (ISO 8601), when bounded.
    #[serde(default)]
    pub valid_at: Option<String>,
    /// End of validity interval (ISO 8601), when closed.
    #[serde(default)]
    pub invalid_at: Option<String>,
    /// Provenance metadata recorded on this edge version.
    #[serde(default)]
    pub provenance: BTreeMap<String, Value>,
}

/// Result of listing edges via [`super::Graphs::list_edges`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct EdgeList {
    /// Graph name.
    pub graph: String,
    /// Revision the edges were read at.
    pub revision: i64,
    /// Matching edges.
    pub edges: Vec<GraphEdgeRecord>,
}

/// Embedding space metadata for [`PutVector`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VectorSpace {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

impl VectorSpace {
    /// Identify an embedding space by `id`.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            model: None,
            dimensions: None,
            revision: None,
        }
    }

    /// Embedding model name associated with this space.
    #[must_use]
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Vector dimensionality; defaults on the server to `vector.len()`.
    #[must_use]
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }

    /// Optional embedding model revision tag.
    #[must_use]
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }
}

/// Request to attach a caller-supplied vector to a node via [`super::Graphs::put_vector`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PutVector {
    space: VectorSpace,
    vector: Vec<f64>,
}

impl PutVector {
    /// Store `vector` in `space`.
    pub fn new(space: VectorSpace, vector: Vec<f64>) -> Self {
        Self { space, vector }
    }
}

/// Response from [`super::Graphs::put_vector`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct PutVectorResponse {
    /// Node id.
    pub id: String,
    /// Embedding space id.
    pub space: String,
    /// Vector dimensions stored.
    pub dimensions: u32,
}

/// Nearest-neighbor vector search request for [`super::Graphs::search_vectors`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VectorSearch {
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vector: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
}

impl VectorSearch {
    /// Search by embedding `text` with the server's configured embedding driver.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: Some(text.into()),
            space: None,
            vector: None,
            as_of: None,
            revision: None,
            limit: None,
            timeout_ms: None,
        }
    }

    /// Search using a caller-supplied embedding `vector` in `space`.
    pub fn vector(space: impl Into<String>, vector: Vec<f64>) -> Self {
        Self {
            text: None,
            space: Some(space.into()),
            vector: Some(vector),
            as_of: None,
            revision: None,
            limit: None,
            timeout_ms: None,
        }
    }

    /// Filter visible nodes as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Search as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Cap the number of returned hits (1..=1000).
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Server-side timeout in milliseconds (1..=30000).
    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// One hit returned by vector, lexical, or hybrid search.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphSearchHit {
    /// Node id.
    pub id: String,
    /// Node type.
    #[serde(rename = "type")]
    pub kind: String,
    /// Similarity or fused rank score.
    pub score: f64,
    /// 1-based lexical rank, when lexical search contributed.
    #[serde(default)]
    pub lexical_rank: Option<u32>,
    /// 1-based vector rank, when vector search contributed.
    #[serde(default)]
    pub vector_rank: Option<u32>,
    /// Full visible node record.
    pub node: GraphNodeRecord,
}

/// Result of [`super::Graphs::search_vectors`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct VectorSearchResponse {
    /// Graph name.
    pub graph: String,
    /// Revision searched.
    pub revision: i64,
    /// Vector space id used.
    pub space: String,
    /// Ranked hits.
    pub hits: Vec<GraphSearchHit>,
    /// Whether search degraded (e.g. embedding timeout or unavailability).
    pub degraded: bool,
    /// Reason for degradation, when `degraded == true`.
    #[serde(default)]
    pub degraded_reason: Option<String>,
}

/// Lexical BM25 search request for [`super::Graphs::search_lexical`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LexicalSearch {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
}

impl LexicalSearch {
    /// Search visible nodes matching `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            as_of: None,
            revision: None,
            limit: None,
            timeout_ms: None,
        }
    }

    /// Filter visible nodes as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Search as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Cap the number of returned hits (1..=1000).
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Server-side timeout in milliseconds (1..=30000).
    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// Relative weights for [`HybridSearch`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct HybridWeights {
    /// Weight for BM25 lexical ranks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical: Option<f64>,
    /// Weight for vector similarity ranks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<f64>,
}

impl HybridWeights {
    /// Empty weights (server defaults apply).
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the lexical branch weight.
    #[must_use]
    pub fn lexical(mut self, lexical: f64) -> Self {
        self.lexical = Some(lexical);
        self
    }

    /// Set the vector branch weight.
    #[must_use]
    pub fn vector(mut self, vector: f64) -> Self {
        self.vector = Some(vector);
        self
    }
}

/// Hybrid lexical + vector search request for [`super::Graphs::search_hybrid`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HybridSearch {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vector: Option<Vec<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weights: Option<HybridWeights>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
}

impl HybridSearch {
    /// Hybrid search using `text` for both BM25 and embedding lookup.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            space: None,
            vector: None,
            weights: None,
            as_of: None,
            revision: None,
            limit: None,
            timeout_ms: None,
        }
    }

    /// Supply a pre-computed query embedding vector in `space` alongside `text`.
    #[must_use]
    pub fn vector(mut self, space: impl Into<String>, vector: Vec<f64>) -> Self {
        self.space = Some(space.into());
        self.vector = Some(vector);
        self
    }

    /// Override reciprocal-rank fusion weights.
    #[must_use]
    pub fn weights(mut self, weights: HybridWeights) -> Self {
        self.weights = Some(weights);
        self
    }

    /// Filter visible nodes as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Search as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Cap the number of returned hits (1..=1000).
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Server-side timeout in milliseconds (1..=30000).
    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// Result of [`super::Graphs::search_lexical`] or [`super::Graphs::search_hybrid`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphSearchResponse {
    /// Graph name.
    pub graph: String,
    /// Revision searched.
    pub revision: i64,
    /// Vector space id, when vector search ran.
    #[serde(default)]
    pub space: Option<String>,
    /// Ranked hits.
    pub hits: Vec<GraphSearchHit>,
    /// Whether part of search degraded (for instance embeddings unavailable).
    pub degraded: bool,
    /// Reason for degradation, when `degraded == true`.
    #[serde(default)]
    pub degraded_reason: Option<String>,
}

/// Sort direction for [`NodeQuery`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum QueryOrder {
    /// Ascending order.
    Asc,
    /// Descending order.
    Desc,
}

/// Structured query over visible nodes for [`super::Graphs::query`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct NodeQuery {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    node_type: Option<String>,
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    where_filter: Option<BTreeMap<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<QueryOrder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
}

impl NodeQuery {
    /// An empty structured query returning visible nodes up to the server default limit.
    pub fn new() -> Self {
        Self::default()
    }

    /// Filter by node type.
    #[must_use]
    pub fn node_type(mut self, node_type: impl Into<String>) -> Self {
        self.node_type = Some(node_type.into());
        self
    }

    /// Add one property filter entry (e.g. `("name", json!("Ada"))` or `("age", json!({"$gte": 30}))`).
    #[must_use]
    pub fn filter(mut self, property: impl Into<String>, condition: Value) -> Self {
        self.where_filter
            .get_or_insert_with(BTreeMap::new)
            .insert(property.into(), condition);
        self
    }

    /// Replace the entire `where` filter map.
    #[must_use]
    pub fn where_map(mut self, filters: BTreeMap<String, Value>) -> Self {
        self.where_filter = Some(filters);
        self
    }

    /// Order results by this property path.
    #[must_use]
    pub fn order_by(mut self, property: impl Into<String>) -> Self {
        self.order_by = Some(property.into());
        self
    }

    /// Sort direction when `order_by` is set.
    #[must_use]
    pub fn order(mut self, order: QueryOrder) -> Self {
        self.order = Some(order);
        self
    }

    /// Filter visible nodes as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    /// Query as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Cap the number of returned nodes (1..=1000).
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Server-side timeout in milliseconds (1..=30000).
    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// JSON representation of an ontology exported or imported via [`super::Graphs::export_ontology`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OntologyDocument {
    /// Optional ontology name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Declared node types.
    #[serde(default)]
    pub node_types: Vec<Value>,
    /// Declared edge types.
    #[serde(default)]
    pub edge_types: Vec<Value>,
    /// Any additional ontology metadata fields preserved across round-trips.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Request body for [`super::Graphs::import_ontology`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum OntologyImport {
    /// A JSON ontology document.
    Document(OntologyDocument),
    /// An explicit payload envelope (`{"format": "json"|"toml", "payload": "..."}`).
    Payload {
        /// `"json"` or `"toml"`.
        format: String,
        /// Raw JSON or profile TOML document text.
        payload: String,
    },
}

impl OntologyImport {
    /// Import a structured [`OntologyDocument`].
    pub fn document(doc: OntologyDocument) -> Self {
        Self::Document(doc)
    }

    /// Import an ontology serialized as JSON text.
    pub fn json_payload(payload: impl Into<String>) -> Self {
        Self::Payload {
            format: "json".to_owned(),
            payload: payload.into(),
        }
    }

    /// Import an ontology in profile TOML format.
    pub fn toml(payload: impl Into<String>) -> Self {
        Self::Payload {
            format: "toml".to_owned(),
            payload: payload.into(),
        }
    }
}

/// Result of [`super::Graphs::import_ontology`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct OntologyImportOutcome {
    /// Target ontology graph name.
    pub graph: String,
    /// Graph revision after the import.
    pub revision: i64,
    /// Number of node types compiled from the ontology.
    pub node_types: u64,
    /// Number of edge types compiled from the ontology.
    pub edge_types: u64,
}

/// Whether two entity references name the same entity or distinct ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum AliasVerdict {
    /// Both names refer to the same entity.
    Same,
    /// The names refer to distinct entities.
    Distinct,
}

/// Input entry for [`super::Graphs::commit_aliases`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AliasEntryInput {
    from: String,
    to: String,
    verdict: AliasVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl AliasEntryInput {
    /// Construct an alias decision linking `from` and `to`.
    pub fn new(from: impl Into<String>, to: impl Into<String>, verdict: AliasVerdict) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            verdict,
            at: None,
            reason: None,
        }
    }

    /// Timestamp of the decision (ISO 8601); defaults to server time when omitted.
    #[must_use]
    pub fn at(mut self, at: impl Into<String>) -> Self {
        self.at = Some(at.into());
        self
    }

    /// Optional explanation for the decision.
    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

/// Stored alias decision entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct AliasEntry {
    /// Candidate alias name or entity ref.
    pub from: String,
    /// Canonical target name or entity ref.
    pub to: String,
    /// Decision verdict.
    pub verdict: AliasVerdict,
    /// ISO 8601 timestamp when recorded.
    pub at: String,
    /// Optional decision reason.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Response from [`super::Graphs::list_aliases`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct AliasLogResponse {
    /// Graph name.
    pub graph: String,
    /// Alias decisions recorded in order.
    pub entries: Vec<AliasEntry>,
}

/// Response from [`super::Graphs::commit_aliases`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommitAliasesResponse {
    /// Graph name.
    pub graph: String,
    /// Number of entries appended.
    pub committed: u64,
    /// Committed entries (with server-assigned timestamps if omitted).
    pub entries: Vec<AliasEntry>,
}

/// Request to record a conversation source turn via [`super::Graphs::record_source_turn`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordSourceTurn {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observation_id: Option<String>,
    session_key: String,
    role: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

impl RecordSourceTurn {
    /// Record a source turn with an explicit turn `id`.
    pub fn with_id(
        id: impl Into<String>,
        session_key: impl Into<String>,
        role: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            id: Some(id.into()),
            observation_id: None,
            session_key: session_key.into(),
            role: role.into(),
            text: text.into(),
            at: None,
        }
    }

    /// Record a source turn whose turn id is derived from `observation_id`.
    pub fn with_observation_id(
        observation_id: impl Into<String>,
        session_key: impl Into<String>,
        role: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            observation_id: Some(observation_id.into()),
            session_key: session_key.into(),
            role: role.into(),
            text: text.into(),
            at: None,
        }
    }

    /// Optional explicit turn timestamp (ISO 8601).
    #[must_use]
    pub fn at(mut self, at: impl Into<String>) -> Self {
        self.at = Some(at.into());
        self
    }
}

/// Stored conversation source turn.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct SourceTurn {
    /// Turn id.
    pub id: String,
    /// Graph/namespace name.
    pub namespace: String,
    /// Session key the turn belongs to.
    #[serde(rename = "sessionKey")]
    pub session_key: String,
    /// Position of the turn within the session.
    pub pos: i64,
    /// Speaker role (e.g. `"user"` or `"assistant"`).
    pub role: String,
    /// ISO 8601 timestamp.
    pub at: String,
    /// Turn text.
    pub text: String,
}

/// Response from [`super::Graphs::record_source_turn`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct RecordSourceTurnResponse {
    /// Graph name.
    pub graph: String,
    /// Whether a new turn was stored.
    pub stored: bool,
    /// Whether the turn already existed.
    pub duplicate: bool,
    /// Whether the turn was filtered out (for example by never-store rules).
    pub filtered: bool,
    /// The stored turn, or `None` when filtered.
    pub turn: Option<SourceTurn>,
}

/// Query filters for [`super::Graphs::list_source_turns`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceTurnQuery {
    pub(crate) ids: Option<Vec<String>>,
    pub(crate) session_key: Option<String>,
    pub(crate) limit: Option<u32>,
}

impl SourceTurnQuery {
    /// Unfiltered source-turn query.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fetch turns matching these turn ids.
    #[must_use]
    pub fn ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.ids = Some(ids.into_iter().map(Into::into).collect());
        self
    }

    /// Filter turns belonging to this session key.
    #[must_use]
    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    /// Cap the number of returned turns.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Response from [`super::Graphs::list_source_turns`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct SourceTurnListResponse {
    /// Graph name.
    pub graph: String,
    /// Found source turns.
    pub turns: Vec<SourceTurn>,
    /// Requested turn ids that were not found.
    pub missing: Vec<String>,
}

/// Recurrence counter state on a memory node.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct RecurrenceCounters {
    /// Total recurrence count.
    pub count: i64,
    /// First observed timestamp, when present.
    #[serde(default, rename = "firstSeen")]
    pub first_seen: Option<String>,
    /// Last observed timestamp, when present.
    #[serde(default, rename = "lastSeen")]
    pub last_seen: Option<String>,
    /// Additional counter fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Response from [`super::Graphs::bump_recurrence`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct RecurrenceBumpResponse {
    /// Memory node id.
    pub id: String,
    /// Updated recurrence counters.
    pub recurrence: RecurrenceCounters,
}

/// Request for [`super::Graphs::correction_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvenanceSearch {
    query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sessions: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exclude_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
}

impl ProvenanceSearch {
    /// Search for correction candidates matching `query`.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            sessions: None,
            exclude_ids: None,
            limit: None,
            as_of: None,
        }
    }

    /// Restrict candidates to these provenance sessions.
    #[must_use]
    pub fn sessions<I, S>(mut self, sessions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.sessions = Some(sessions.into_iter().map(Into::into).collect());
        self
    }

    /// Exclude specific node ids from candidates.
    #[must_use]
    pub fn exclude_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.exclude_ids = Some(ids.into_iter().map(Into::into).collect());
        self
    }

    /// Cap the number of candidates (1..=100).
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Search as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

/// One candidate returned by [`super::Graphs::correction_candidates`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProvenanceCandidate {
    /// Node id.
    pub id: String,
    /// Candidate similarity/relevance score.
    pub score: f64,
    /// Storage locator.
    pub locator: String,
    /// Memory content.
    pub content: String,
    /// Frontmatter properties.
    #[serde(default)]
    pub frontmatter: BTreeMap<String, Value>,
}

/// Response from [`super::Graphs::correction_candidates`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProvenanceSearchResponse {
    /// Graph name.
    pub graph: String,
    /// Whether vector search was unavailable and lexical fallback ran.
    pub degraded: bool,
    /// Reason for degradation, when `degraded == true`.
    #[serde(default)]
    pub degraded_reason: Option<String>,
    /// Ranked correction candidates.
    pub candidates: Vec<ProvenanceCandidate>,
}

/// A memory entry included in an [`ExtractionSnapshotResponse`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct SnapshotMemory {
    /// Memory node id.
    pub id: String,
    /// Storage locator.
    pub locator: String,
    /// Memory frontmatter.
    #[serde(default)]
    pub frontmatter: BTreeMap<String, Value>,
    /// Memory text.
    pub content: String,
}

/// A canonical entity entry included in an [`ExtractionSnapshotResponse`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct SnapshotEntity {
    /// Entity node id.
    pub id: String,
    /// Canonical entity slug.
    pub slug: String,
    /// Entity subtype, when known.
    #[serde(default)]
    pub subtype: Option<String>,
    /// Entity importance score.
    pub importance: f64,
    /// Validity start timestamp, when set.
    #[serde(default, rename = "validAt")]
    pub valid_at: Option<String>,
    /// Validity end timestamp, when set.
    #[serde(default, rename = "invalidAt")]
    pub invalid_at: Option<String>,
    /// Number of incident edges.
    pub degree: i64,
}

/// Corpus, entity, and alias snapshot returned by [`super::Graphs::extraction_snapshot`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ExtractionSnapshotResponse {
    /// Graph name.
    pub graph: String,
    /// Graph revision when available.
    #[serde(default)]
    pub revision: Option<i64>,
    /// Snapshot timestamp (ISO 8601).
    #[serde(rename = "asOf")]
    pub as_of: String,
    /// Snapshot timestamp in epoch milliseconds.
    #[serde(rename = "asOfMs")]
    pub as_of_ms: f64,
    /// Stored memories in the snapshot.
    pub corpus: Vec<SnapshotMemory>,
    /// Canonical entities in the snapshot.
    pub entities: Vec<SnapshotEntity>,
    /// Alias log entries in the snapshot.
    pub aliases: Vec<AliasEntry>,
}
