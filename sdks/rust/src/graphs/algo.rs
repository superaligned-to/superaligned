use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum GraphDirection {
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum GraphSeed {
    Id(String),
    Weighted {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        score: Option<f64>,
    },
}

impl GraphSeed {
    pub fn id(id: impl Into<String>) -> Self {
        Self::Id(id.into())
    }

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

    #[must_use]
    pub fn edge_types<I, S>(mut self, types: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.edge_types = Some(types.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn edge_weight(mut self, edge_type: impl Into<String>, weight: f64) -> Self {
        self.edge_weights
            .get_or_insert_with(BTreeMap::new)
            .insert(edge_type.into(), weight);
        self
    }

    #[must_use]
    pub fn direction(mut self, direction: GraphDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    #[must_use]
    pub fn max_hops(mut self, max_hops: u32) -> Self {
        self.max_hops = Some(max_hops);
        self
    }

    #[must_use]
    pub fn beam_width(mut self, beam_width: u32) -> Self {
        self.beam_width = Some(beam_width);
        self
    }

    #[must_use]
    pub fn min_score(mut self, min_score: f64) -> Self {
        self.min_score = Some(min_score);
        self
    }

    #[must_use]
    pub fn hop_decay(mut self, hop_decay: f64) -> Self {
        self.hop_decay = Some(hop_decay);
        self
    }

    #[must_use]
    pub fn max_nodes(mut self, max_nodes: u32) -> Self {
        self.max_nodes = Some(max_nodes);
        self
    }

    #[must_use]
    pub fn max_edges(mut self, max_edges: u32) -> Self {
        self.max_edges = Some(max_edges);
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

impl From<&str> for GraphTraverse {
    fn from(seed: &str) -> Self {
        Self::new([seed])
    }
}

impl From<String> for GraphTraverse {
    fn from(seed: String) -> Self {
        Self::new([seed])
    }
}

impl From<&GraphTraverse> for GraphTraverse {
    fn from(req: &GraphTraverse) -> Self {
        req.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraversalHit {
    pub id: String,
    pub score: f64,
    pub hops: u32,
    #[serde(default)]
    pub via: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraversalTelemetry {
    pub deepest_hop: u32,
    pub exhausted: bool,
    pub nodes_visited: u64,
    pub edges_walked: u64,
    pub skipped_by_max_nodes: u64,
    pub capped_by_max_nodes: u64,
    pub stopped_by_max_edges: bool,
    pub culled_by_score: Vec<u64>,
    pub evicted_by_beam: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphTraverseResponse {
    pub graph: String,
    pub revision: i64,
    pub as_of: String,
    pub hits: Vec<GraphTraversalHit>,
    pub telemetry: GraphTraversalTelemetry,
}
