use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Temporal validity filter for a graph projection definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TemporalConstraint {
    /// Include all nodes and edges regardless of validity window.
    Any,
    /// Include nodes and edges valid at the ISO 8601 instant `at`.
    AsOf {
        /// ISO 8601 timestamp.
        at: String,
    },
    /// Include nodes and edges whose validity interval overlaps `[from, to]`.
    Within {
        /// Optional lower bound (ISO 8601).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        /// Optional upper bound (ISO 8601).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
}

/// Definition of a named projection stored on a graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectionDefinition {
    /// Included node types (must be non-empty).
    pub node_types: Vec<String>,
    /// Included edge types mapped to their projection weight.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub edge_types: BTreeMap<String, f64>,
    /// Temporal constraint applied when resolving the projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temporal: Option<TemporalConstraint>,
}

impl ProjectionDefinition {
    /// Start a projection definition covering `node_types`.
    pub fn new<I, S>(node_types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            node_types: node_types.into_iter().map(Into::into).collect(),
            edge_types: BTreeMap::new(),
            temporal: None,
        }
    }

    /// Include `edge_type` with weight `weight`.
    #[must_use]
    pub fn edge_type(mut self, edge_type: impl Into<String>, weight: f64) -> Self {
        self.edge_types.insert(edge_type.into(), weight);
        self
    }

    /// Apply a [`TemporalConstraint`] when resolving this projection.
    #[must_use]
    pub fn temporal(mut self, temporal: TemporalConstraint) -> Self {
        self.temporal = Some(temporal);
        self
    }
}

/// One stored version of a projection definition.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionRecord {
    /// Projection name.
    pub name: String,
    /// Monotonic version number (1-based).
    pub version: i64,
    /// Projection definition.
    pub definition: ProjectionDefinition,
    /// `true` when retired via [`super::Graphs::delete_projection`].
    #[serde(default)]
    pub deleted: Option<bool>,
    /// Creation timestamp (ISO 8601).
    pub created_at: String,
    /// Actor that stored this version, when recorded.
    #[serde(default)]
    pub created_by: Option<String>,
}

/// Live projections of one graph returned by [`super::Graphs::list_projections`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionList {
    /// Graph name.
    pub graph: String,
    /// Live projection records.
    pub projections: Vec<ProjectionRecord>,
}

/// Confirmation returned by [`super::Graphs::delete_projection`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionDeleted {
    /// Projection name.
    pub name: String,
    /// Whether the projection was retired.
    pub deleted: bool,
}

/// Full version history returned by [`super::Graphs::projection_versions`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionVersions {
    /// Projection name.
    pub name: String,
    /// Stored versions, oldest first.
    pub versions: Vec<ProjectionRecord>,
}

/// Node in a resolved projection subgraph.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionSubgraphNode {
    /// Node id.
    pub id: String,
    /// Node type.
    #[serde(rename = "type")]
    pub kind: String,
}

/// Weighted edge in a resolved projection subgraph.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ProjectionSubgraphEdge {
    /// Edge id.
    pub id: String,
    /// Edge type.
    #[serde(rename = "type")]
    pub kind: String,
    /// Source node id.
    pub from: String,
    /// Target node id.
    pub to: String,
    /// Weight assigned by the projection definition.
    pub weight: f64,
}

/// Deterministic weighted subgraph returned by [`super::Graphs::resolve_projection`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct ResolvedProjection {
    /// Graph name.
    pub graph: String,
    /// Projection name.
    pub projection: String,
    /// Projection version resolved.
    pub version: i64,
    /// Graph revision resolved against.
    pub revision: i64,
    /// Deterministic digest of the resolved subgraph.
    pub digest: String,
    /// Nodes included in the subgraph.
    pub nodes: Vec<ProjectionSubgraphNode>,
    /// Edges included in the subgraph.
    pub edges: Vec<ProjectionSubgraphEdge>,
}
