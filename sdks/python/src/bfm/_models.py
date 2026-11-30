"""Response models."""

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
    """Liveness."""

    ok: bool


class ScoredId(WireModel):
    """A memory id and the score recall gave it."""

    id: str
    score: float
    hops: int | None = None


class RecallTrace(WireModel):
    """The candidates recall considered, when the request asked for a trace."""

    lexical: list[ScoredId] = []
    vector: list[ScoredId] = []
    merged: list[ScoredId] = []
    walk: list[ScoredId] = []
    dropped: list[JsonValue] = []
    ranked: list[ScoredId] = []
    selected: list[ScoredId] = []


class IncludedMemory(WireModel):
    """A memory packed into the recalled context."""

    id: str
    locator: str | None = None


class RecalledMemory(WireModel):
    """A packed memory with its text, returned when ``with_memories`` is set."""

    id: str
    content: str


class RecallSettings(WireModel):
    """The settings a recall ran with."""

    budget_tokens: int | None = None
    limit: int | None = None
    max_hops: int | None = None
    beam_width: int | None = None
    min_score: float | None = None
    hop_decay: float | None = None
    mmr_lambda: float | None = None


class RecallResult(WireModel):
    """Memory context packed for a prompt.

    ``context`` is Markdown that fits in a prompt as it is.
    """

    context: str
    truncated: bool
    included_memories: list[IncludedMemory]
    omitted: list[JsonValue]
    degraded: bool
    settings: RecallSettings
    seed_count: int | None = None
    expanded_count: int | None = None
    trace: RecallTrace | None = None
    memories: list[RecalledMemory] | None = None
