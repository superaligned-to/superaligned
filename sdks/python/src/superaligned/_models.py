from __future__ import annotations

from pydantic import JsonValue

from ._base import WireModel

__all__ = [
    "Health",
    "IncludedMemory",
    "RecallResult",
    "RecallSettings",
    "RecallTrace",
    "RecalledMemory",
    "ScoredId",
]


class Health(WireModel):
    ok: bool


class ScoredId(WireModel):
    id: str
    score: float
    hops: int | None = None


class RecallTrace(WireModel):
    lexical: list[ScoredId] = []
    merged: list[ScoredId] = []
    walk: list[ScoredId] = []
    dropped: list[JsonValue] = []
    ranked: list[ScoredId] = []
    selected: list[ScoredId] = []


class IncludedMemory(WireModel):
    id: str
    locator: str | None = None


class RecalledMemory(WireModel):
    id: str
    content: str


class RecallSettings(WireModel):
    budget_tokens: int | None = None
    limit: int | None = None
    max_hops: int | None = None
    beam_width: int | None = None
    min_score: float | None = None
    hop_decay: float | None = None
    mmr_lambda: float | None = None


class RecallResult(WireModel):
    context: str
    truncated: bool
    included_memories: list[IncludedMemory]
    omitted: list[JsonValue]
    settings: RecallSettings
    seed_count: int | None = None
    expanded_count: int | None = None
    trace: RecallTrace | None = None
    memories: list[RecalledMemory] | None = None
