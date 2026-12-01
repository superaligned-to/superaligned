"""Graph API response and shared models."""

from __future__ import annotations

from typing import Literal

from pydantic import AliasChoices, Field, JsonValue

from ._base import GraphModel

__all__ = [
    "ApplyBatchResponse",
    "EdgeList",
    "GraphDeleted",
    "GraphEdgeRecord",
    "GraphInfo",
    "GraphList",
    "GraphNodeRecord",
    "GraphOntologyBinding",
    "GraphOntologyRef",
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
    "PutVectorResponse",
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


class GraphSeedWeighted(GraphModel):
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
