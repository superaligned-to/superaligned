use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::Graphs;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// A community detection run to start or look up, for [`Graphs::create_community_run`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct CommunityRun {
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    projection_version: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_iterations: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_nodes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_edges: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
}

impl CommunityRun {
    /// A run over the whole graph at its current revision with server defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Pin the run to a graph revision.
    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    /// Run over a named projection instead of the whole graph.
    #[must_use]
    pub fn projection(mut self, projection: impl Into<String>) -> Self {
        self.projection = Some(projection.into());
        self
    }

    /// Pin the projection to a numbered version.
    #[must_use]
    pub fn projection_version(mut self, version: u64) -> Self {
        self.projection_version = Some(version);
        self
    }

    /// Leiden resolution; higher values yield smaller communities.
    #[must_use]
    pub fn resolution(mut self, resolution: f64) -> Self {
        self.resolution = Some(resolution);
        self
    }

    /// Cap the refinement iterations.
    #[must_use]
    pub fn max_iterations(mut self, n: u64) -> Self {
        self.max_iterations = Some(n);
        self
    }

    /// Cap the nodes the run may load.
    #[must_use]
    pub fn max_nodes(mut self, n: u64) -> Self {
        self.max_nodes = Some(n);
        self
    }

    /// Cap the edges the run may load.
    #[must_use]
    pub fn max_edges(mut self, n: u64) -> Self {
        self.max_edges = Some(n);
        self
    }

    /// Seed of the deterministic run.
    #[must_use]
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }
}

/// One hierarchy level of a community run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityLevelSummary {
    /// Level number, 0 being the finest.
    pub level: i64,
    /// Communities at this level.
    pub community_count: i64,
    /// Modularity of the partition at this level.
    pub modularity: f64,
}

/// A stored community run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunRecord {
    /// Run id.
    pub id: String,
    /// Graph name.
    pub graph: String,
    /// Key of the run's inputs; equal inputs share a key.
    pub run_key: String,
    /// Graph revision the run is pinned to.
    pub revision: i64,
    /// Projection the run was computed over, when one was named.
    #[serde(default)]
    pub projection: Option<String>,
    /// Projection version resolved.
    #[serde(default)]
    pub projection_version: Option<i64>,
    /// Parameters the run used.
    pub parameters: Map<String, Value>,
    /// Seed the run used.
    pub seed: i64,
    /// Nodes loaded.
    pub node_count: i64,
    /// Edges loaded.
    pub edge_count: i64,
    /// Hierarchy levels produced.
    pub level_count: i64,
    /// Whether a node or edge cap cut the input.
    pub capped: bool,
    /// Creation timestamp (ISO 8601).
    pub created_at: String,
    /// Actor that started the run, when recorded.
    #[serde(default)]
    pub created_by: Option<String>,
    /// `true` when [`Graphs::create_community_run`] answered from a stored run.
    #[serde(default)]
    pub cached: Option<bool>,
    /// Level summaries; empty in [`Graphs::list_community_runs`].
    #[serde(default)]
    pub levels: Vec<CommunityLevelSummary>,
}

/// Stored runs of one graph returned by [`Graphs::list_community_runs`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunList {
    /// Graph name.
    pub graph: String,
    /// Stored runs.
    pub runs: Vec<CommunityRunRecord>,
}

/// Confirmation returned by [`Graphs::delete_community_run`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunDeleted {
    /// Graph name.
    pub graph: String,
    /// Run id.
    pub id: String,
    /// Whether the run was deleted.
    pub deleted: bool,
}

/// Confirmation returned by [`Graphs::cancel_community_run`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunCancelled {
    /// Graph name.
    pub graph: String,
    /// Run id.
    pub id: String,
    /// Whether an in-flight run was signalled.
    pub cancelled: bool,
}

/// One community of a hierarchy level.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunitySummary {
    /// Community id within its level.
    pub community_id: i64,
    /// Member count.
    pub size: i64,
    /// The community it belongs to one level up.
    #[serde(default)]
    pub parent_community_id: Option<i64>,
}

/// One hierarchy level with its communities.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityLevel {
    /// Level number, 0 being the finest.
    pub level: i64,
    /// Communities at this level.
    pub community_count: i64,
    /// Modularity of the partition at this level.
    pub modularity: f64,
    /// The communities and their parents.
    pub communities: Vec<CommunitySummary>,
}

/// Hierarchy of a run returned by [`Graphs::community_run_levels`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunLevels {
    /// Graph name.
    pub graph: String,
    /// Run id.
    pub run_id: String,
    /// Graph revision the run is pinned to.
    pub revision: i64,
    /// Levels, finest first.
    pub levels: Vec<CommunityLevel>,
}

/// Filter for [`Graphs::community_run_members`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommunityMemberQuery {
    level: Option<u64>,
    community: Option<u64>,
    node_id: Option<String>,
    limit: Option<u64>,
    offset: Option<u64>,
}

impl CommunityMemberQuery {
    /// Every membership of the run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only this hierarchy level.
    #[must_use]
    pub fn level(mut self, level: u64) -> Self {
        self.level = Some(level);
        self
    }

    /// Only this community.
    #[must_use]
    pub fn community(mut self, community: u64) -> Self {
        self.community = Some(community);
        self
    }

    /// Only this node.
    #[must_use]
    pub fn node_id(mut self, id: impl Into<String>) -> Self {
        self.node_id = Some(id.into());
        self
    }

    /// Page size.
    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Rows to skip.
    #[must_use]
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut q = Vec::new();
        if let Some(v) = self.level {
            q.push(("level", v.to_string()));
        }
        if let Some(v) = self.community {
            q.push(("community", v.to_string()));
        }
        if let Some(v) = &self.node_id {
            q.push(("node_id", v.clone()));
        }
        push_page(&mut q, self.limit, self.offset);
        q
    }
}

/// One node's membership at one level.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunityMember {
    /// Level number.
    pub level: i64,
    /// Node id.
    pub node_id: String,
    /// Community the node belongs to at that level.
    pub community_id: i64,
}

/// Memberships returned by [`Graphs::community_run_members`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunityRunMembers {
    /// Graph name.
    pub graph: String,
    /// Run id.
    pub run_id: String,
    /// Graph revision the run is pinned to.
    pub revision: i64,
    /// The level filtered on, when one was given.
    #[serde(default)]
    pub level: Option<i64>,
    /// Matching memberships.
    pub members: Vec<CommunityMember>,
}

/// The two runs to compare in [`Graphs::community_evolution`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommunityEvolution {
    from: String,
    to: String,
    from_level: Option<u64>,
    to_level: Option<u64>,
}

impl CommunityEvolution {
    /// Compare run `from` with the later run `to`.
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            from_level: None,
            to_level: None,
        }
    }

    /// Level of `from` to compare.
    #[must_use]
    pub fn from_level(mut self, level: u64) -> Self {
        self.from_level = Some(level);
        self
    }

    /// Level of `to` to compare.
    #[must_use]
    pub fn to_level(mut self, level: u64) -> Self {
        self.to_level = Some(level);
        self
    }

    fn query(&self) -> Vec<(&'static str, String)> {
        let mut q = vec![("from", self.from.clone()), ("to", self.to.clone())];
        if let Some(v) = self.from_level {
            q.push(("from_level", v.to_string()));
        }
        if let Some(v) = self.to_level {
            q.push(("to_level", v.to_string()));
        }
        q
    }
}

/// One side of an evolution comparison.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct CommunityEvolutionRun {
    /// Run id.
    pub run_id: String,
    /// Graph revision the run is pinned to.
    pub revision: i64,
    /// Level compared.
    pub level: i64,
    /// Communities at that level.
    pub community_count: i64,
    /// Nodes in the run.
    pub node_count: i64,
}

/// Shared membership between one community of each run.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityOverlap {
    /// Community in the earlier run.
    pub from_community: i64,
    /// Community in the later run.
    pub to_community: i64,
    /// Nodes in both.
    pub shared_nodes: i64,
    /// Size of the earlier community.
    pub from_size: i64,
    /// Size of the later community.
    pub to_size: i64,
    /// Jaccard similarity of the two memberships.
    pub jaccard: f64,
}

/// What happened to a community between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum CommunityEventKind {
    /// One community carried on as one.
    Continued,
    /// One community became several.
    Split,
    /// Several communities became one.
    Merged,
    /// A community with no predecessor.
    Born,
    /// A community with no successor.
    Dissolved,
}

/// One structural change between two runs.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityEvent {
    /// What happened.
    pub kind: CommunityEventKind,
    /// Communities of the earlier run involved.
    pub from_communities: Vec<i64>,
    /// Communities of the later run involved.
    pub to_communities: Vec<i64>,
    /// Nodes they share.
    pub shared_nodes: i64,
    /// Jaccard similarity of the two sides.
    pub jaccard: f64,
}

/// Comparison returned by [`Graphs::community_evolution`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct CommunityEvolutionResponse {
    /// Graph name.
    pub graph: String,
    /// The earlier run.
    pub from: CommunityEvolutionRun,
    /// The later run.
    pub to: CommunityEvolutionRun,
    /// Nodes present in both runs.
    pub shared_node_count: i64,
    /// Nodes only in the later run.
    pub added_nodes: Vec<String>,
    /// Nodes only in the earlier run.
    pub removed_nodes: Vec<String>,
    /// Pairwise overlaps.
    pub overlaps: Vec<CommunityOverlap>,
    /// Structural changes.
    pub events: Vec<CommunityEvent>,
}

fn push_page(q: &mut Vec<(&'static str, String)>, limit: Option<u64>, offset: Option<u64>) {
    if let Some(v) = limit {
        q.push(("limit", v.to_string()));
    }
    if let Some(v) = offset {
        q.push(("offset", v.to_string()));
    }
}

impl Graphs<'_> {
    /// Run community detection pinned to a graph revision, or return the stored run
    /// with the same inputs (`POST /v1/graphs/{graph}/communities/runs`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn create_community_run(
        &self,
        graph: &str,
        run: &CommunityRun,
    ) -> Result<CommunityRunRecord, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_CREATE)
                    .param(graph)
                    .accepting(&[200, 201])
                    .json(run)?,
            )
            .await
    }

    /// List stored community runs of `graph` (`GET /v1/graphs/{graph}/communities/runs`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn list_community_runs(
        &self,
        graph: &str,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> Result<CommunityRunList, Error> {
        let mut query = Vec::new();
        push_page(&mut query, limit, offset);
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_LIST)
                    .param(graph)
                    .query(query),
            )
            .await
    }

    /// Read a stored run with its level summaries
    /// (`GET /v1/graphs/{graph}/communities/runs/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn get_community_run(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<CommunityRunRecord, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_GET)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Delete a stored run with its levels and memberships
    /// (`DELETE /v1/graphs/{graph}/communities/runs/{id}`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn delete_community_run(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<CommunityRunDeleted, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_DELETE)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Ask an in-flight run to stop
    /// (`POST /v1/graphs/{graph}/communities/runs/{id}/cancel`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn cancel_community_run(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<CommunityRunCancelled, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_CANCEL)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Read the hierarchy levels of a stored run and each community's parent
    /// (`GET /v1/graphs/{graph}/communities/runs/{id}/levels`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn community_run_levels(
        &self,
        graph: &str,
        id: &str,
    ) -> Result<CommunityRunLevels, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_LEVELS)
                    .param(graph)
                    .param(id),
            )
            .await
    }

    /// Read node memberships of a stored run
    /// (`GET /v1/graphs/{graph}/communities/runs/{id}/members`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn community_run_members(
        &self,
        graph: &str,
        id: &str,
        query: &CommunityMemberQuery,
    ) -> Result<CommunityRunMembers, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_RUNS_MEMBERS)
                    .param(graph)
                    .param(id)
                    .query(query.query()),
            )
            .await
    }

    /// Compare the community structure of two stored runs
    /// (`GET /v1/graphs/{graph}/communities/evolution`).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn community_evolution(
        &self,
        graph: &str,
        evolution: &CommunityEvolution,
    ) -> Result<CommunityEvolutionResponse, Error> {
        self.client
            .send(
                Call::new(ops::GRAPHS_COMMUNITIES_EVOLUTION)
                    .param(graph)
                    .query(evolution.query()),
            )
            .await
    }
}
