"""Graph API response and shared models."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import AliasChoices, Field, JsonValue

from ._base import GraphModel

__all__ = [
    "ApplyBatchResponse",
    "CommunityEventRecord",
    "CommunityEvolutionResponse",
    "CommunityEvolutionRunRef",
    "CommunityLevelDetail",
    "CommunityLevelSummary",
    "CommunityMemberRecord",
    "CommunityOverlapRecord",
    "CommunityRunCancelled",
    "CommunityRunDeleted",
    "CommunityRunDetail",
    "CommunityRunLevelsResponse",
    "CommunityRunList",
    "CommunityRunMembersResponse",
    "CommunityRunRecord",
    "CommunitySummaryItem",
    "DiscoveredPath",
    "EdgeList",
    "GraphDeleted",
    "GraphEdgeRecord",
    "GraphInfo",
    "GraphList",
    "GraphNodeRecord",
    "GraphOntologyBinding",
    "GraphOntologyRef",
    "GraphPageRankResponse",
    "GraphPageRankScore",
    "GraphPathResponse",
    "GraphSearchHit",
    "GraphSearchResponse",
    "GraphSeedWeighted",
    "GraphTraversalHit",
    "GraphTraversalTelemetry",
    "GraphTraverseResponse",
    "HybridWeights",
    "NodeErased",
    "NodeList",
    "OntologyDocument",
    "OntologyImportOutcome",
    "ProjectionAnyTemporal",
    "ProjectionAsOfTemporal",
    "ProjectionDefinition",
    "ProjectionDefinitionInput",
    "ProjectionDeleted",
    "ProjectionList",
    "ProjectionRecord",
    "ProjectionSubgraphEdge",
    "ProjectionSubgraphNode",
    "ProjectionVersions",
    "ProjectionWithinTemporal",
    "PutVectorResponse",
    "ResolvedProjection",
    "TemporalConstraint",
    "VectorSearchResponse",
    "VectorSpace",
]


class GraphOntologyRef(GraphModel):
    """Pinned reference to an ontology graph and optional revision."""

    graph: str
    revision: int | None = Field(default=None, ge=0)


class GraphOntologyBinding(GraphModel):
    """The ontology binding recorded on a graph."""

    mode: Literal["unset", "none", "metamodel", "pinned"]
    graph: str | None = None
    revision: int | None = None


class GraphInfo(GraphModel):
    """Metadata and current revision for one graph."""

    name: str
    ontology: GraphOntologyBinding
    revision: int | None = None


class GraphList(GraphModel):
    """Catalog of graphs returned by ``graphs.list()``."""

    graphs: list[GraphInfo]


class GraphDeleted(GraphModel):
    """Confirmation of a dropped graph."""

    name: str
    deleted: bool


class GraphNodeRecord(GraphModel):
    """A versioned node record."""

    id: str
    type: str
    properties: dict[str, JsonValue] = Field(default_factory=dict)
    content: str | None = None
    valid_at: str | None = None
    invalid_at: str | None = None
    provenance: dict[str, JsonValue] = Field(default_factory=dict)


class NodeList(GraphModel):
    """Nodes returned by ``graphs.list_nodes()`` or ``graphs.query()``."""

    graph: str
    revision: int
    nodes: list[GraphNodeRecord]


class NodeErased(GraphModel):
    """Result of erasing a node."""

    id: str
    erased: bool


class GraphEdgeRecord(GraphModel):
    """A versioned edge record."""

    id: str
    type: str
    from_id: str = Field(
        validation_alias=AliasChoices("from_id", "from"),
        serialization_alias="from",
    )
    to: str
    properties: dict[str, JsonValue] = Field(default_factory=dict)
    valid_at: str | None = None
    invalid_at: str | None = None
    provenance: dict[str, JsonValue] = Field(default_factory=dict)


class EdgeList(GraphModel):
    """Edges returned by ``graphs.list_edges()``."""

    graph: str
    revision: int
    edges: list[GraphEdgeRecord]


class ApplyBatchResponse(GraphModel):
    """Result of executing an atomic batch of operations."""

    revision: int
    idempotent_replay: bool
    results: list[dict[str, JsonValue]]


class VectorSpace(GraphModel):
    """Embedding space descriptor for ``graphs.put_vector()``."""

    id: str
    model: str | None = None
    dimensions: int | None = Field(default=None, ge=1)
    revision: str | None = None


class PutVectorResponse(GraphModel):
    """Result of storing a vector on a node."""

    id: str
    space: str
    dimensions: int


class GraphSearchHit(GraphModel):
    """One ranked node hit from vector, lexical, or hybrid search."""

    id: str
    type: str
    score: float
    lexical_rank: int | None = None
    vector_rank: int | None = None
    node: GraphNodeRecord


class VectorSearchResponse(GraphModel):
    """Result of ``graphs.search_vectors()``."""

    graph: str
    revision: int
    space: str
    hits: list[GraphSearchHit]
    degraded: bool
    degraded_reason: str | None = None


class HybridWeights(GraphModel):
    """Weights for reciprocal-rank fusion in hybrid search."""

    lexical: float | None = Field(default=None, ge=0)
    vector: float | None = Field(default=None, ge=0)


class GraphSearchResponse(GraphModel):
    """Result of lexical or hybrid graph search."""

    graph: str
    revision: int
    space: str | None = None
    hits: list[GraphSearchHit]
    degraded: bool
    degraded_reason: str | None = None


def _empty_dict_list() -> list[dict[str, JsonValue]]:
    return []


class OntologyDocument(GraphModel):
    """JSON representation of an ontology graph."""

    name: str | None = None
    node_types: list[dict[str, JsonValue]] = Field(default_factory=_empty_dict_list)
    edge_types: list[dict[str, JsonValue]] = Field(default_factory=_empty_dict_list)


class OntologyImportOutcome(GraphModel):
    """Summary of an ontology import."""

    graph: str
    revision: int
    node_types: int
    edge_types: int


class ProjectionAnyTemporal(GraphModel):
    """Include all nodes and edges regardless of validity interval."""

    kind: Literal["any"] = "any"


class ProjectionAsOfTemporal(GraphModel):
    """Include nodes and edges valid at ``at``."""

    kind: Literal["as_of"] = "as_of"
    at: str


class ProjectionWithinTemporal(GraphModel):
    """Include nodes and edges whose validity interval overlaps ``[from_at, to]``."""

    kind: Literal["within"] = "within"
    from_at: str | None = Field(
        default=None,
        validation_alias=AliasChoices("from_at", "from"),
        serialization_alias="from",
    )
    to: str | None = None


TemporalConstraint = Annotated[
    ProjectionAnyTemporal | ProjectionAsOfTemporal | ProjectionWithinTemporal,
    Field(discriminator="kind"),
]


class ProjectionDefinitionInput(GraphModel):
    """Input projection definition for ``graphs.put_projection()``."""

    node_types: list[str] = Field(min_length=1)
    edge_types: dict[str, float] | None = None
    temporal: TemporalConstraint | None = None


class ProjectionDefinition(GraphModel):
    """Stored projection definition."""

    node_types: list[str]
    edge_types: dict[str, float]
    temporal: TemporalConstraint


class ProjectionRecord(GraphModel):
    """One stored version of a named projection."""

    name: str
    version: int
    definition: ProjectionDefinition
    deleted: bool | None = None
    created_at: str
    created_by: str | None = None


class ProjectionList(GraphModel):
    """Live projection definitions of a graph."""

    graph: str
    projections: list[ProjectionRecord]


class ProjectionDeleted(GraphModel):
    """Confirmation of retiring a projection."""

    name: str
    deleted: bool


class ProjectionVersions(GraphModel):
    """All stored versions of a projection, oldest first."""

    name: str
    versions: list[ProjectionRecord]


class ProjectionSubgraphNode(GraphModel):
    """Node included in a resolved projection."""

    id: str
    type: str


class ProjectionSubgraphEdge(GraphModel):
    """Weighted edge included in a resolved projection."""

    id: str
    type: str
    from_id: str = Field(
        validation_alias=AliasChoices("from_id", "from"),
        serialization_alias="from",
    )
    to: str
    weight: float


class ResolvedProjection(GraphModel):
    """Deterministic weighted subgraph produced by resolving a projection."""

    graph: str
    projection: str
    version: int
    revision: int
    digest: str
    nodes: list[ProjectionSubgraphNode]
    edges: list[ProjectionSubgraphEdge]


class GraphSeedWeighted(GraphModel):
    """Weighted seed input for graph traversal and PageRank."""

    id: str
    score: float | None = None


class GraphTraversalHit(GraphModel):
    """One node reached during best-first graph traversal."""

    id: str
    score: float
    hops: int
    via: str | None = None
    from_id: str | None = Field(
        default=None,
        validation_alias=AliasChoices("from_id", "from"),
        serialization_alias="from",
    )


class GraphTraversalTelemetry(GraphModel):
    """Counters describing how far traversal ran."""

    deepest_hop: int
    exhausted: bool
    nodes_visited: int
    edges_walked: int
    skipped_by_max_nodes: int
    capped_by_max_nodes: int
    stopped_by_max_edges: bool
    culled_by_score: list[int]
    evicted_by_beam: list[int]


class GraphTraverseResponse(GraphModel):
    """Result of ``graphs.traverse()``."""

    graph: str
    revision: int
    as_of: str
    hits: list[GraphTraversalHit]
    telemetry: GraphTraversalTelemetry


class DiscoveredPath(GraphModel):
    """Shortest path found between two nodes."""

    nodes: list[str]
    via: list[str]
    hops: int
    score: float


class GraphPathResponse(GraphModel):
    """Result of ``graphs.paths()``."""

    graph: str
    revision: int
    as_of: str
    found: bool
    path: DiscoveredPath | None = None
    reason: Literal["unreachable", "budget_spent"] | None = None


class GraphPageRankScore(GraphModel):
    """One node's Personalized PageRank score."""

    id: str
    score: float


class GraphPageRankResponse(GraphModel):
    """Result of ``graphs.pagerank()``."""

    graph: str
    revision: int
    as_of: str
    iterations: int
    converged: bool
    scores: list[GraphPageRankScore]


class CommunityLevelSummary(GraphModel):
    """One hierarchy level of a community run."""

    level: int
    community_count: int
    modularity: float


class CommunityRunRecord(GraphModel):
    """A stored community run."""

    id: str
    graph: str
    run_key: str
    revision: int
    projection: str | None = None
    projection_version: int | None = None
    parameters: dict[str, JsonValue]
    seed: int
    node_count: int
    edge_count: int
    level_count: int
    capped: bool
    created_at: str
    created_by: str | None = None


class CommunityRunDetail(CommunityRunRecord):
    """A community run with its level summaries."""

    cached: bool | None = None
    levels: list[CommunityLevelSummary]


class CommunityRunList(GraphModel):
    """Stored community runs of a graph."""

    graph: str
    runs: list[CommunityRunRecord]


class CommunityRunDeleted(GraphModel):
    """Result of ``graphs.delete_community_run()``."""

    graph: str
    id: str
    deleted: bool


class CommunityRunCancelled(GraphModel):
    """Result of ``graphs.cancel_community_run()``."""

    graph: str
    id: str
    cancelled: bool


class CommunitySummaryItem(GraphModel):
    """One community of a hierarchy level and its parent one level up."""

    community_id: int
    size: int
    parent_community_id: int | None = None


class CommunityLevelDetail(GraphModel):
    """One hierarchy level with its communities."""

    level: int
    community_count: int
    modularity: float
    communities: list[CommunitySummaryItem]


class CommunityRunLevelsResponse(GraphModel):
    """Result of ``graphs.community_run_levels()``."""

    graph: str
    run_id: str
    revision: int
    levels: list[CommunityLevelDetail]


class CommunityMemberRecord(GraphModel):
    """One node's membership at one level."""

    level: int
    node_id: str
    community_id: int


class CommunityRunMembersResponse(GraphModel):
    """Result of ``graphs.community_run_members()``."""

    graph: str
    run_id: str
    revision: int
    level: int | None = None
    members: list[CommunityMemberRecord]


class CommunityEvolutionRunRef(GraphModel):
    """One side of an evolution comparison."""

    run_id: str
    revision: int
    level: int
    community_count: int
    node_count: int


class CommunityOverlapRecord(GraphModel):
    """Shared membership between one community of each run."""

    from_community: int
    to_community: int
    shared_nodes: int
    from_size: int
    to_size: int
    jaccard: float


class CommunityEventRecord(GraphModel):
    """One structural change between two runs."""

    kind: Literal["continued", "split", "merged", "born", "dissolved"]
    from_communities: list[int]
    to_communities: list[int]
    shared_nodes: int
    jaccard: float


class CommunityEvolutionResponse(GraphModel):
    """Result of ``graphs.community_evolution()``."""

    graph: str
    from_run: CommunityEvolutionRunRef = Field(alias="from")
    to: CommunityEvolutionRunRef
    shared_node_count: int
    added_nodes: list[str]
    removed_nodes: list[str]
    overlaps: list[CommunityOverlapRecord]
    events: list[CommunityEventRecord]
