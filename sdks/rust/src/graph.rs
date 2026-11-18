use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// The memory graph, from [`Client::graph`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Graph {
    /// The namespace the graph was read for.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The namespaces whose memories it covers.
    #[serde(default)]
    pub namespaces: Vec<String>,
    /// A digest of the nodes and edges; it changes when the graph does.
    pub version: String,
    /// The earliest memory creation time, as an ISO 8601 instant.
    #[serde(default)]
    pub earliest: Option<String>,
    /// The instant the graph was read as of, when one was asked for.
    #[serde(default)]
    pub as_of: Option<String>,
    /// Memories and the entities that join them.
    pub nodes: Vec<GraphNode>,
    /// The links between nodes.
    pub edges: Vec<GraphEdge>,
}

/// A memory or an entity in a [`Graph`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct GraphNode {
    /// The memory id, or `entity:<ref>` for an entity.
    pub id: String,
    /// `memory` or `entity`.
    pub kind: String,
    /// The declared kind of an entity, such as `project` or `person`.
    #[serde(default)]
    pub subtype: Option<String>,
    /// How much the node weighs in recall.
    pub importance: f64,
    /// The namespace the node lives in.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The memory text; entities have none.
    #[serde(default)]
    pub content: Option<String>,
    /// The memory category; entities have none.
    #[serde(default)]
    pub category: Option<String>,
    /// When the fact starts to hold, as an ISO 8601 instant.
    #[serde(default)]
    pub valid_at: Option<String>,
    /// When the fact stops holding, as an ISO 8601 instant.
    #[serde(default)]
    pub invalid_at: Option<String>,
    /// The memory's attributes, when the graph was read with them and it has any.
    #[serde(default)]
    pub structured_attributes: BTreeMap<String, Value>,
}

/// A link between two [`GraphNode`]s.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphEdge {
    /// The id of the node the link starts at.
    pub from: String,
    /// The id of the node the link ends at.
    pub to: String,
    /// What links them, such as `about` (a memory to its entity), `relation` or `supersedes`.
    pub kind: String,
    /// The relation's name; only on a `relation` link.
    #[serde(default)]
    pub label: Option<String>,
    /// The weight a written link gave the edge, else the weight of its kind.
    pub weight: f64,
    /// How sure the server is that the link exists.
    pub confidence: f64,
}

impl Client {
    /// Read the memory graph, or the graph as it was believed at `as_of`, an ISO 8601 instant.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn graph(&self, as_of: Option<&str>) -> Result<Graph, Error> {
        let query = as_of
            .map(|t| vec![("asOf", t.to_owned())])
            .unwrap_or_default();
        self.send(Call::new(ops::GRAPH).query(query)).await
    }

    /// Read the graph like [`Client::graph`], with each memory node carrying its attributes.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn graph_with_attributes(&self, as_of: Option<&str>) -> Result<Graph, Error> {
        let mut query: Vec<_> = as_of.map(|t| ("asOf", t.to_owned())).into_iter().collect();
        query.push(("attributes", "true".to_owned()));
        self.send(Call::new(ops::GRAPH).query(query)).await
    }
}
