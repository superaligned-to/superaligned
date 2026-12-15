from __future__ import annotations

from typing import Annotated, Literal

from pydantic import Field, JsonValue, field_validator

from ._base import GraphModel, WireModel
from ._models_graphs import (
    GraphOntologyRef,
    GraphSeedWeighted,
)


class CreateGraphRequest(GraphModel):
    name: str
    ontology: Annotated[str, Field(min_length=1)] | GraphOntologyRef | None = None

    @field_validator("ontology")
    @classmethod
    def _non_empty_ontology(
        cls, value: str | GraphOntologyRef | None
    ) -> str | GraphOntologyRef | None:
        if isinstance(value, str) and not value.strip():
            raise ValueError("ontology must not be empty")
        return value


class BindGraphOntologyRequest(GraphModel):
    ontology: str | GraphOntologyRef


class GraphGcRequest(GraphModel):
    dry_run: bool | None = None


class ApplyBatchRequest(GraphModel):
    idempotency_key: str | None = None
    session_key: str | None = None
    agent: str | None = None
    operations: list[dict[str, JsonValue]] = Field(min_length=1)


class LexicalSearchRequest(GraphModel):
    text: str
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    offset: int | None = Field(default=None, ge=0, le=1_000_000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class NodeQueryRequest(GraphModel):
    node_type: str | None = Field(default=None, alias="type")
    where: dict[str, JsonValue] | None = None
    order_by: str | None = None
    order: Literal["asc", "desc"] | None = None
    as_of: str | None = None
    revision: int | None = Field(default=None, ge=0)
    limit: int | None = Field(default=None, ge=1, le=1000)
    offset: int | None = Field(default=None, ge=0, le=1_000_000)
    timeout_ms: int | None = Field(default=None, ge=1, le=30000)


class OntologyImportBody(GraphModel):
    pass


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


class EmitEventRequest(WireModel):
    kind: str
    targets: list[str] | None = None
    target_id: str | None = None
    item_id: str | None = None
    agent: str | None = None
    session_key: str | None = None
    workspace: str | None = None
    payload: dict[str, JsonValue] | None = None
