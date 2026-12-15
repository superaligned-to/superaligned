from __future__ import annotations

from typing import Literal

from pydantic import AliasChoices, Field, JsonValue

from ._base import GraphModel, WireModel

__all__ = [
    "ApplyBatchResponse",
    "EdgeList",
    "EmitEventResponse",
    "GraphDeleted",
    "GraphEdgeRecord",
    "GraphEventRecord",
    "GraphGcResponse",
    "GraphInfo",
    "GraphList",
    "GraphNodeRecord",
    "GraphOntologyBinding",
    "GraphOntologyRef",
    "GraphSearchHit",
    "GraphSearchResponse",
    "GraphSeedWeighted",
    "GraphStats",
    "GraphTraversalHit",
    "GraphTraversalTelemetry",
    "GraphTraverseResponse",
    "ListEventsResponse",
    "NodeErased",
    "NodeList",
    "OntologyDocument",
    "OntologyImportOutcome",
]


class GraphOntologyRef(GraphModel):
    graph: str
    revision: int | None = Field(default=None, ge=0)


class GraphOntologyBinding(GraphModel):
    mode: Literal["unset", "none", "metamodel", "pinned"]
    graph: str | None = None
    revision: int | None = None


class GraphInfo(GraphModel):
    name: str
    ontology: GraphOntologyBinding
    revision: int | None = None


class GraphList(GraphModel):
    graphs: list[GraphInfo]


class GraphDeleted(GraphModel):
    name: str
    deleted: bool


class GraphStats(GraphModel):
    graph: str
    revision: int = Field(ge=0)
    ontology: GraphOntologyBinding
    nodes: int = Field(ge=0)
    edges: int = Field(ge=0)
    untyped_nodes: int = Field(ge=0)
    node_types: dict[str, int]
    edge_types: dict[str, int]
    agents: dict[str, int] = Field(default_factory=dict)


class GraphGcResponse(GraphModel):
    graph: str
    dry_run: bool
    revision: int = Field(ge=0)
    orphan_turns_pruned: int = Field(ge=0)
    co_occurs_edges_removed: int = Field(ge=0)
    duplicate_nodes_merged: int = Field(ge=0)
    prefixed_nodes_normalized: int = Field(ge=0)
    edges_rewired: int = Field(ge=0)
    edges_deduplicated: int = Field(ge=0)
    memories_promoted: int = Field(default=0, ge=0)
    empty_memories_closed: int = Field(default=0, ge=0)


class GraphNodeRecord(GraphModel):
    id: str
    type: str
    properties: dict[str, JsonValue] = Field(default_factory=dict)
    content: str | None = None
    valid_at: str | None = None
    invalid_at: str | None = None
    provenance: dict[str, JsonValue] = Field(default_factory=dict)


class NodeList(GraphModel):
    graph: str
    revision: int
    nodes: list[GraphNodeRecord]
    has_more: bool | None = None
    next_offset: int | None = Field(default=None, ge=0)


class NodeErased(GraphModel):
    id: str
    erased: bool


class GraphEdgeRecord(GraphModel):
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
    graph: str
    revision: int
    edges: list[GraphEdgeRecord]
    has_more: bool | None = None
    next_offset: int | None = Field(default=None, ge=0)


class ApplyBatchResponse(GraphModel):
    revision: int
    idempotent_replay: bool
    results: list[dict[str, JsonValue]]


class GraphSearchHit(GraphModel):
    id: str
    type: str
    score: float
    lexical_rank: int | None = None
    node: GraphNodeRecord


class GraphSearchResponse(GraphModel):
    graph: str
    revision: int
    hits: list[GraphSearchHit]
    has_more: bool | None = None
    next_offset: int | None = Field(default=None, ge=0)


def _empty_dict_list() -> list[dict[str, JsonValue]]:
    return []


class OntologyDocument(GraphModel):
    name: str | None = None
    node_types: list[dict[str, JsonValue]] = Field(default_factory=_empty_dict_list)
    edge_types: list[dict[str, JsonValue]] = Field(default_factory=_empty_dict_list)
    channels: list[dict[str, JsonValue]] | None = None
    rules: list[dict[str, JsonValue]] | None = None
    lifecycle_rules: list[dict[str, JsonValue]] | None = None
    signals: list[dict[str, JsonValue]] | None = None


class OntologyImportOutcome(GraphModel):
    graph: str
    revision: int
    node_types: int
    edge_types: int


class GraphSeedWeighted(GraphModel):
    id: str
    score: float | None = None


class GraphTraversalHit(GraphModel):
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
    graph: str
    revision: int
    as_of: str
    hits: list[GraphTraversalHit]
    telemetry: GraphTraversalTelemetry


class GraphEventRecord(WireModel):
    id: int = Field(ge=1)
    at: str
    kind: str
    actor: str
    agent: str | None = None
    session_key: str | None = None
    workspace: str | None = None
    targets: list[str] = Field(default_factory=list)
    payload: dict[str, JsonValue] = Field(default_factory=dict)


class EmitEventResponse(WireModel):
    event: GraphEventRecord
    updated_nodes: list[str] = Field(default_factory=list)


def _empty_events_list() -> list[GraphEventRecord]:
    return []


class ListEventsResponse(WireModel):
    graph: str
    events: list[GraphEventRecord] = Field(default_factory=_empty_events_list)
    next_cursor: int = Field(ge=0)
