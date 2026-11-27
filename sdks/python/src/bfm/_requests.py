"""Request bodies, validated before anything is sent."""

from __future__ import annotations

from typing import Literal, TypeVar

from pydantic import BaseModel, Field, ValidationError

from ._base import WireModel
from ._errors import InvalidRequestError
from ._models import IngestItem, MemoryLink, MemorySource

M = TypeVar("M", bound=BaseModel)


class MemoryWrite(WireModel):
    content: str
    category: str
    subject: str | None = None
    session_key: str | None = None
    entity_ref: str | None = None
    structured_attributes: dict[str, str] | None = None
    sources: list[MemorySource] | None = Field(default=None, max_length=20)
    links: list[MemoryLink] | None = Field(default=None, max_length=50)
    idempotency_key: str | None = None


class MemoryAttributesPatch(WireModel):
    structured_attributes: dict[str, str | None] = Field(min_length=1, max_length=64)


class MemoryLinksAdd(WireModel):
    links: list[MemoryLink] = Field(max_length=50)


class RecallRequest(WireModel):
    prompt: str
    session_key: str | None = None
    as_of: str | None = None
    limit: int | None = Field(default=None, ge=0)
    budget_tokens: int | None = Field(default=None, ge=1)
    max_hops: int | None = Field(default=None, ge=0)
    beam_width: int | None = Field(default=None, ge=1)
    max_nodes: int | None = Field(default=None, ge=1)
    min_score: float | None = None
    hop_decay: float | None = None
    mmr_lambda: float | None = None
    semantic_budget_ms: int | None = Field(default=None, ge=1, le=30000)
    trace: bool | None = None
    bind: bool | None = None
    include_derived: bool | None = None
    include_source: bool | None = None
    with_memories: bool | None = None
    surface: Literal["hook"] | None = None


class RecallFeedback(WireModel):
    memory_ids: list[str] = Field(min_length=1, max_length=50)
    verdict: Literal["used", "irrelevant", "wrong"]
    session_key: str | None = None


class TurnRequest(WireModel):
    session_key: str
    role: Literal["user", "assistant"]
    content: str
    flush: bool | None = None
    observed_at: str | None = None
    turn_id: str | None = None


class IngestBatch(WireModel):
    items: list[IngestItem] = Field(min_length=1)


def body(model: type[M], **fields: object) -> M:
    try:
        return model.model_validate(fields)
    except ValidationError as err:
        raise InvalidRequestError("the arguments are invalid", details=None) from err
