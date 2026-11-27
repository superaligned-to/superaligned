use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Edge traversal direction for [`GraphTraverse`], [`GraphPath`], and [`GraphPageRank`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum GraphDirection {
    /// Follow outgoing edges (`from -> to`).
    Outgoing,
    /// Follow incoming edges (`to -> from`).
    Incoming,
    /// Follow edges in both directions.
    Both,
}

/// A seed node input for [`GraphTraverse`] and [`GraphPageRank`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum GraphSeed {
    /// Node id with default seed weight `1.0`.
    Id(String),
    /// Node id with an explicit seed weight.
    Weighted {
        /// Seed node id.
        id: String,
        /// Optional initial score (defaults to `1.0` when omitted).
        #[serde(skip_serializing_if = "Option::is_none")]
        score: Option<f64>,
    },
}

impl GraphSeed {
    /// Seed a node with default score `1.0`.
    pub fn id(id: impl Into<String>) -> Self {
        Self::Id(id.into())
    }

    /// Seed a node with an explicit initial score.
    pub fn weighted(id: impl Into<String>, score: f64) -> Self {
        Self::Weighted {
            id: id.into(),
            score: Some(score),
        }
    }
}

impl From<&str> for GraphSeed {
    fn from(id: &str) -> Self {
        Self::Id(id.to_owned())
    }
}

impl From<String> for GraphSeed {
    fn from(id: String) -> Self {
        Self::Id(id)
    }
}

/// Best-first traversal request for [`super::Graphs::traverse`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphTraverse {
    seeds: Vec<GraphSeed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_weights: Option<BTreeMap<String, f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<GraphDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    beam_width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hop_decay: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_edges: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
}

impl GraphTraverse {
    /// Start a traversal from `seeds`.
    pub fn new<I, S>(seeds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<GraphSeed>,
    {
        Self {
            seeds: seeds.into_iter().map(Into::into).collect(),
            edge_types: None,
            edge_weights: None,
            direction: None,
            max_hops: None,
            beam_width: None,
            min_score: None,
            hop_decay: None,
            max_nodes: None,
            max_edges: None,
            revision: None,
            as_of: None,
        }
    }

    /// Restrict traversal to these edge types.
    #[must_use]
    pub fn edge_types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.edge_types = Some(types.into_iter().map(Into::into).collect());
        self
    }

    /// Override the traversal weight for one edge type.
    #[must_use]
    pub fn edge_weight(mut self, edge_type: impl Into<String>, weight: f64) -> Self {
        self.edge_weights
            .get_or_insert_with(BTreeMap::new)
            .insert(edge_type.into(), weight);
        self
    }

    /// Set the edge traversal direction.
    #[must_use]
    pub fn direction(mut self, direction: GraphDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Cap maximum traversal hops.
    #[must_use]
    pub fn max_hops(mut self, max_hops: u32) -> Self {
        self.max_hops = Some(max_hops);
        self
    }

    /// Cap candidates kept per hop.
    #[must_use]
    pub fn beam_width(mut self, beam_width: u32) -> Self {
        self.beam_width = Some(beam_width);
        self
    }

    /// Drop hits below `min_score`.
    #[must_use]
    pub fn min_score(mut self, min_score: f64) -> Self {
        self.min_score = Some(min_score);
        self
    }

    /// Multiplicative score decay per hop.
    #[must_use]
    pub fn hop_decay(mut self, hop_decay: f64) -> Self {
        self.hop_decay = Some(hop_decay);
        self
    }

    /// Cap total visited nodes.
    #[must_use]
    pub fn max_nodes(mut self, max_nodes: u32) -> Self {
        self.max_nodes = Some(max_nodes);
        self
    }

    /// Cap total walked edges.
    #[must_use]
    pub fn max_edges(mut self, max_edges: u32) -> Self {
        self.max_edges = Some(max_edges);
        self
    }

    /// Traverse as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Traverse as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

/// One reached node in [`GraphTraverseResponse`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraversalHit {
    /// Node id.
    pub id: String,
    /// Traversal score.
    pub score: f64,
    /// Hop distance from a seed.
    pub hops: u32,
    /// Edge type used to reach this node, when `hops > 0`.
    #[serde(default)]
    pub via: Option<String>,
    /// Predecessor node id, when `hops > 0`.
    #[serde(default)]
    pub from: Option<String>,
}

/// Execution telemetry returned by [`super::Graphs::traverse`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraversalTelemetry {
    /// Deepest hop reached.
    pub deepest_hop: u32,
    /// Whether traversal exhausted the frontier before hitting caps.
    pub exhausted: bool,
    /// Total nodes visited.
    pub nodes_visited: u64,
    /// Total edges walked.
    pub edges_walked: u64,
    /// Neighbors skipped because `max_nodes` was reached.
    pub skipped_by_max_nodes: u64,
    /// Candidates dropped due to `max_nodes`.
    pub capped_by_max_nodes: u64,
    /// Whether `max_edges` stopped traversal.
    pub stopped_by_max_edges: bool,
    /// Per-hop counts culled by `min_score`.
    pub culled_by_score: Vec<u64>,
    /// Per-hop counts evicted by `beam_width`.
    pub evicted_by_beam: Vec<u64>,
}

/// Response from [`super::Graphs::traverse`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraverseResponse {
    /// Graph name.
    pub graph: String,
    /// Graph revision traversed.
    pub revision: i64,
    /// Effective ISO 8601 instant evaluated.
    pub as_of: String,
    /// Reached nodes ordered by score/hops.
    pub hits: Vec<GraphTraversalHit>,
    /// Traversal telemetry.
    pub telemetry: GraphTraversalTelemetry,
}

/// Shortest-path request for [`super::Graphs::paths`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphPath {
    from: String,
    to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_weights: Option<BTreeMap<String, f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<GraphDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_hops: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_edges: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
}

impl GraphPath {
    /// Find the shortest path from `from` to `to`.
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            edge_types: None,
            edge_weights: None,
            direction: None,
            max_hops: None,
            max_nodes: None,
            max_edges: None,
            revision: None,
            as_of: None,
        }
    }

    /// Restrict path search to these edge types.
    #[must_use]
    pub fn edge_types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.edge_types = Some(types.into_iter().map(Into::into).collect());
        self
    }

    /// Override edge weight for one edge type.
    #[must_use]
    pub fn edge_weight(mut self, edge_type: impl Into<String>, weight: f64) -> Self {
        self.edge_weights
            .get_or_insert_with(BTreeMap::new)
            .insert(edge_type.into(), weight);
        self
    }

    /// Set the edge traversal direction.
    #[must_use]
    pub fn direction(mut self, direction: GraphDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Cap maximum path length in hops.
    #[must_use]
    pub fn max_hops(mut self, max_hops: u32) -> Self {
        self.max_hops = Some(max_hops);
        self
    }

    /// Cap visited nodes.
    #[must_use]
    pub fn max_nodes(mut self, max_nodes: u32) -> Self {
        self.max_nodes = Some(max_nodes);
        self
    }

    /// Cap walked edges.
    #[must_use]
    pub fn max_edges(mut self, max_edges: u32) -> Self {
        self.max_edges = Some(max_edges);
        self
    }

    /// Search as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Search as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

/// Discovered shortest path between two nodes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct DiscoveredPath {
    /// Ordered node ids from source to target.
    pub nodes: Vec<String>,
    /// Edge types along each hop.
    pub via: Vec<String>,
    /// Hop count (`via.len()`).
    pub hops: u32,
    /// Path weight product score.
    pub score: f64,
}

/// Response from [`super::Graphs::paths`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphPathResponse {
    /// Graph name.
    pub graph: String,
    /// Graph revision evaluated.
    pub revision: i64,
    /// Effective ISO 8601 instant evaluated.
    pub as_of: String,
    /// Whether a path was found.
    pub found: bool,
    /// Discovered path when `found == true`.
    #[serde(default)]
    pub path: Option<DiscoveredPath>,
    /// Reason no path was found (`"unreachable"` or `"budget_spent"`).
    #[serde(default)]
    pub reason: Option<String>,
}

/// Personalized PageRank request for [`super::Graphs::pagerank`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphPageRank {
    seeds: Vec<GraphSeed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edge_weights: Option<BTreeMap<String, f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    direction: Option<GraphDirection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    damping: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tolerance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_iters: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_edges: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
}

impl GraphPageRank {
    /// Compute Personalized PageRank from `seeds`.
    pub fn new<I, S>(seeds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<GraphSeed>,
    {
        Self {
            seeds: seeds.into_iter().map(Into::into).collect(),
            edge_types: None,
            edge_weights: None,
            direction: None,
            damping: None,
            tolerance: None,
            max_iters: None,
            max_nodes: None,
            max_edges: None,
            limit: None,
            revision: None,
            as_of: None,
        }
    }

    /// Restrict walk to these edge types.
    #[must_use]
    pub fn edge_types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.edge_types = Some(types.into_iter().map(Into::into).collect());
        self
    }

    /// Override edge weight for one edge type.
    #[must_use]
    pub fn edge_weight(mut self, edge_type: impl Into<String>, weight: f64) -> Self {
        self.edge_weights
            .get_or_insert_with(BTreeMap::new)
            .insert(edge_type.into(), weight);
        self
    }

    /// Set the edge traversal direction.
    #[must_use]
    pub fn direction(mut self, direction: GraphDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    /// Damping factor (default `0.85`).
    #[must_use]
    pub fn damping(mut self, damping: f64) -> Self {
        self.damping = Some(damping);
        self
    }

    /// Convergence tolerance.
    #[must_use]
    pub fn tolerance(mut self, tolerance: f64) -> Self {
        self.tolerance = Some(tolerance);
        self
    }

    /// Maximum power iterations.
    #[must_use]
    pub fn max_iters(mut self, max_iters: u32) -> Self {
        self.max_iters = Some(max_iters);
        self
    }

    /// Cap subgraph nodes loaded.
    #[must_use]
    pub fn max_nodes(mut self, max_nodes: u32) -> Self {
        self.max_nodes = Some(max_nodes);
        self
    }

    /// Cap subgraph edges loaded.
    #[must_use]
    pub fn max_edges(mut self, max_edges: u32) -> Self {
        self.max_edges = Some(max_edges);
        self
    }

    /// Cap number of returned scores.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Evaluate as of this non-negative graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Evaluate as of this ISO 8601 instant.
    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

/// One node's Personalized PageRank score.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphPageRankScore {
    /// Node id.
    pub id: String,
    /// Normalized PageRank score.
    pub score: f64,
}

/// Response from [`super::Graphs::pagerank`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphPageRankResponse {
    /// Graph name.
    pub graph: String,
    /// Graph revision evaluated.
    pub revision: i64,
    /// Effective ISO 8601 instant evaluated.
    pub as_of: String,
    /// Power iterations performed.
    pub iterations: u32,
    /// Whether power iteration converged within tolerance.
    pub converged: bool,
    /// Ranked node scores.
    pub scores: Vec<GraphPageRankScore>,
}
