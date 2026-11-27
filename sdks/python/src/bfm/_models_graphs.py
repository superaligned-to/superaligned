"""Graph API response and shared models."""

from __future__ import annotations

from typing import Annotated, Literal

from pydantic import AliasChoices, Field, JsonValue

from ._base import GraphModel

__all__ = [
    "AliasEntry",
    "AliasEntryInput",
    "AliasLogResponse",
    "CommitAliasesResponse",
    "DiscoveredPath",
    "EdgeList",
    "ExtractionSnapshotResponse",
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
    "MutateBatchResponse",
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
    "ProvenanceCandidate",
    "ProvenanceSearchResponse",
    "PutVectorResponse",
    "RecordSourceTurnResponse",
    "RecurrenceBumpResponse",
    "RecurrenceCounters",
    "ResolvedProjection",
    "SnapshotEntity",
    "SnapshotMemory",
    "SourceTurn",
    "SourceTurnListResponse",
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


class MutateBatchResponse(GraphModel):
    """Result of executing an atomic mutation batch."""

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


class AliasEntryInput(GraphModel):
    """Input alias decision for ``graphs.commit_aliases()``."""

    from_ref: str = Field(
        validation_alias=AliasChoices("from_ref", "from"),
        serialization_alias="from",
    )
    to: str
    verdict: Literal["same", "distinct"]
    at: str | None = None
    reason: str | None = None


class AliasEntry(GraphModel):
    """Stored alias decision entry."""

    from_ref: str = Field(
        validation_alias=AliasChoices("from_ref", "from"),
        serialization_alias="from",
    )
    to: str
    verdict: Literal["same", "distinct"]
    at: str
    reason: str | None = None


class AliasLogResponse(GraphModel):
    """Alias decision log for a graph."""

    graph: str
    entries: list[AliasEntry]


class CommitAliasesResponse(GraphModel):
    """Result of committing alias decisions."""

    graph: str
    committed: int
    entries: list[AliasEntry]


class SourceTurn(GraphModel):
    """Stored conversation source turn."""

    id: str
    namespace: str
    session_key: str = Field(
        validation_alias=AliasChoices("session_key", "sessionKey"),
        serialization_alias="sessionKey",
    )
    pos: int
    role: str
    at: str
    text: str


class RecordSourceTurnResponse(GraphModel):
    """Result of recording a source turn."""

    graph: str
    stored: bool
    duplicate: bool
    filtered: bool
    turn: SourceTurn | None = None


class SourceTurnListResponse(GraphModel):
    """Source turns returned by ``graphs.list_source_turns()``."""

    graph: str
    turns: list[SourceTurn]
    missing: list[str]


class RecurrenceCounters(GraphModel):
    """Recurrence counters on a memory node."""

    count: int
    first_seen: str | None = Field(
        default=None,
        validation_alias=AliasChoices("first_seen", "firstSeen"),
        serialization_alias="firstSeen",
    )
    last_seen: str | None = Field(
        default=None,
        validation_alias=AliasChoices("last_seen", "lastSeen"),
        serialization_alias="lastSeen",
    )


class RecurrenceBumpResponse(GraphModel):
    """Result of bumping a memory node's recurrence counter."""

    id: str
    recurrence: RecurrenceCounters


class ProvenanceCandidate(GraphModel):
    """One correction candidate returned by ``graphs.correction_candidates()``."""

    id: str
    score: float
    locator: str
    content: str
    frontmatter: dict[str, JsonValue] = Field(default_factory=dict)


class ProvenanceSearchResponse(GraphModel):
    """Result of searching correction candidates."""

    graph: str
    degraded: bool
    degraded_reason: str | None = None
    candidates: list[ProvenanceCandidate]


class SnapshotMemory(GraphModel):
    """A stored memory in an extraction snapshot."""

    id: str
    locator: str
    frontmatter: dict[str, JsonValue] = Field(default_factory=dict)
    content: str


class SnapshotEntity(GraphModel):
    """A canonical entity in an extraction snapshot."""

    id: str
    slug: str
    subtype: str | None = None
    importance: float
    valid_at: str | None = Field(
        default=None,
        validation_alias=AliasChoices("valid_at", "validAt"),
        serialization_alias="validAt",
    )
    invalid_at: str | None = Field(
        default=None,
        validation_alias=AliasChoices("invalid_at", "invalidAt"),
        serialization_alias="invalidAt",
    )
    degree: int


class ExtractionSnapshotResponse(GraphModel):
    """Corpus, canonical entities, and alias log snapshot for extraction."""

    graph: str
    revision: int | None = None
    as_of: str = Field(
        validation_alias=AliasChoices("as_of", "asOf"),
        serialization_alias="asOf",
    )
    as_of_ms: float = Field(
        validation_alias=AliasChoices("as_of_ms", "asOfMs"),
        serialization_alias="asOfMs",
    )
    corpus: list[SnapshotMemory]
    entities: list[SnapshotEntity]
    aliases: list[AliasEntry]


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
