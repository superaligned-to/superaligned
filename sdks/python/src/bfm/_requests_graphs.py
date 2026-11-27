"""Graph API request bodies, validated before anything is sent."""

from __future__ import annotations

from typing import Literal

from pydantic import Field, JsonValue

from ._base import GraphModel
from ._models_graphs import (
    AliasEntryInput,
    GraphOntologyRef,
    GraphSeedWeighted,
    HybridWeights,
    ProjectionDefinitionInput,
    VectorSpace,
)


class CreateGraphRequest(GraphModel):
    name: str
    ontology: Literal["default", "none", "metamodel"] | GraphOntologyRef | None = None


class MutateBatchRequest(GraphModel):
    idempotency_key: str | None = None
    session_key: str | None = None
    operations: list[dict[str, JsonValue]] = Field(min_length=1)


class PutVectorRequest(GraphModel):
    space: VectorSpace
    vector: list[float] = Field(min_length=1)


class VectorSearchRequest(GraphModel):
    text: str | None = None
    space: str | None = None
    vector: list[float] | None = None
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class LexicalSearchRequest(GraphModel):
    text: str
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class HybridSearchRequest(GraphModel):
    text: str
    space: str | None = None
    vector: list[float] | None = None
    weights: HybridWeights | None = None
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class NodeQueryRequest(GraphModel):
    node_type: str | None = Field(default=None, alias="type")
    where: dict[str, JsonValue] | None = None
    order_by: str | None = None
    order: Literal["asc", "desc"] | None = None
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class OntologyImportBody(GraphModel):
    pass


class PutProjectionRequest(GraphModel):
    definition: ProjectionDefinitionInput


class CommitAliasesRequest(GraphModel):
    entries: list[AliasEntryInput]


class RecordSourceTurnRequest(GraphModel):
    id: str | None = None
    observation_id: str | None = None
    session_key: str
    role: str
    text: str
    at: str | None = None


class BumpRecurrenceRequest(GraphModel):
    at: str | None = None


class ProvenanceSearchRequest(GraphModel):
    query: str
    sessions: list[str] | None = None
    exclude_ids: list[str] | None = None
    limit: int | None = Field(default=None, ge=1, le=100)
    as_of: str | None = None


class GraphTraverseRequest(GraphModel):
    seeds: list[str | GraphSeedWeighted] = Field(min_length=1)
    edge_types: list[str] | None = None
    edge_weights: dict[str, float] | None = None
    direction: Literal["outgoing", "incoming", "both"] | None = None
    max_hops: int | None = Field(default=None, ge=0)
    beam_width: int | None = Field(default=None, ge=1)
    min_score: float | None = Field(default=None, ge=0)
    hop_decay: float | None = None
    max_nodes: int | None = Field(default=None, ge=1)
    max_edges: int | None = Field(default=None, ge=1)
    revision: int | None = Field(default=None, ge=0)
    as_of: str | None = None


class GraphPathRequest(GraphModel):
    from_node: str = Field(alias="from")
    to: str
    edge_types: list[str] | None = None
    edge_weights: dict[str, float] | None = None
    direction: Literal["outgoing", "incoming", "both"] | None = None
    max_hops: int | None = Field(default=None, ge=0)
    max_nodes: int | None = Field(default=None, ge=1)
    max_edges: int | None = Field(default=None, ge=1)
    revision: int | None = Field(default=None, ge=0)
    as_of: str | None = None


class GraphPageRankRequest(GraphModel):
    seeds: list[str | GraphSeedWeighted] = Field(min_length=1)
    edge_types: list[str] | None = None
    edge_weights: dict[str, float] | None = None
    direction: Literal["outgoing", "incoming", "both"] | None = None
    damping: float | None = None
    tolerance: float | None = None
    max_iters: int | None = Field(default=None, ge=0)
    max_nodes: int | None = Field(default=None, ge=1)
    max_edges: int | None = Field(default=None, ge=1)
    limit: int | None = Field(default=None, ge=1)
    revision: int | None = Field(default=None, ge=0)
    as_of: str | None = None
