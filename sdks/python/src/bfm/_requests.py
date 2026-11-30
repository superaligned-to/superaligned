"""Request bodies, validated before anything is sent."""

from __future__ import annotations

from typing import TypeVar

from pydantic import BaseModel, Field, ValidationError

from ._base import WireModel
from ._errors import InvalidRequestError

M = TypeVar("M", bound=BaseModel)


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
    include_derived: bool | None = None
    include_source: bool | None = None
    with_memories: bool | None = None
    abstain: bool | None = None


def body(model: type[M], **fields: object) -> M:
    try:
        return model.model_validate(fields)
    except ValidationError as err:
        raise InvalidRequestError("the arguments are invalid", details=None) from err
