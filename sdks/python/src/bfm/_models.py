"""Response models and the paging type."""

from __future__ import annotations

from typing import Generic, Literal, TypeVar

from pydantic import Field, JsonValue

from ._base import WireModel

__all__ = [
    "Health",
    "HealthAlerts",
    "HealthProblem",
    "Importance",
    "IncludedMemory",
    "IngestItem",
    "IngestOutcome",
    "IngestResult",
    "MemoryAttributeEdit",
    "MemoryFile",
    "MemoryForgotten",
    "MemoryFrontmatter",
    "MemoryLink",
    "MemoryListItem",
    "MemorySearchItem",
    "MemorySource",
    "MemoryWritten",
    "Page",
    "RecallFeedbackResult",
    "RecallLogItem",
    "RecallResult",
    "RecallSettings",
    "RecallTrace",
    "RecalledMemory",
    "ScoredId",
    "StoredMemoryLink",
    "StoredMemorySource",
    "TurnResult",
]

T = TypeVar("T")


class HealthProblem(WireModel):
    """One recent operational problem."""

    at: str
    level: str
    message: str
    fields: dict[str, JsonValue] = {}


class HealthAlerts(WireModel):
    """Operational detail the server shows to callers that may see it."""

    problems: list[HealthProblem] = []
    providers: dict[str, JsonValue] = {}


class Health(WireModel):
    """Liveness and, where permitted, recent problems."""

    ok: bool
    alerts: HealthAlerts | None = None


class Importance(WireModel):
    """How much a memory matters and why."""

    score: float
    level: str
    reasons: list[str] = []


class MemoryWritten(WireModel):
    """The result of storing one memory."""

    id: str | None
    duplicate: bool


class MemoryListItem(WireModel):
    """One row of a memory listing."""

    id: str
    content: str
    title: str | None = None
    namespace: str | None = None
    kind: str | None = None
    category: str | None = None
    importance: float | Importance | None = None
    created: str | None = None


class MemorySearchItem(WireModel):
    """One memory found by a search."""

    id: str
    content: str
    category: str | None = None
    subject: str | None = None
    thread_id: str | None = None
    entity_ref: str | None = None
    namespace: str | None = None
    created: str | None = None
    observed_at: str | None = None
    source: str | None = None
    tags: list[str] = []
    importance: Importance | None = None


class MemorySource(WireModel):
    """One source of a memory; a written source needs a quote, an id or a url."""

    kind: str | None = None
    id: str | None = None
    url: str | None = None
    title: str | None = None
    author: str | None = None
    channel: str | None = None
    observed_at: str | None = None
    quote: str | None = Field(default=None, max_length=2000)
    turn_id: str | None = None


class MemoryLink(WireModel):
    """An edge from a memory to a stored memory; a ``relation`` link needs a label."""

    kind: Literal["supports", "contradicts", "elaborates", "corrects", "relation"]
    target_id: str
    label: str | None = Field(default=None, max_length=64)
    weight: float | None = Field(default=None, ge=0, le=1)


class StoredMemorySource(WireModel):
    """One source of a stored memory, as the server holds it."""

    kind: str | None = None
    id: str | None = None
    url: str | None = None
    title: str | None = None
    author: str | None = None
    channel: str | None = None
    observed_at: str | None = None
    quote: str | None = None
    turn_id: str | None = None
    session_key: str | None = None
    char_start: int | None = None
    char_end: int | None = None


class StoredMemoryLink(WireModel):
    """An edge of a stored memory; ``kind`` may be one this client does not know."""

    kind: str
    target_id: str
    label: str | None = None
    weight: float | None = None


class MemoryAttributeEdit(WireModel):
    """One patch of a memory's attributes and the values it replaced."""

    at: str
    set: dict[str, JsonValue]
    removed: list[str]
    previous: dict[str, JsonValue]
    agent: str | None = None


class MemoryFrontmatter(WireModel):
    """The metadata of one stored memory."""

    id: str | None = None
    category: str | None = None
    namespace: str | None = None
    created: str | None = None
    updated: str | None = None
    observed_at: str | None = None
    status: str | None = None
    source: str | None = None
    thread_id: str | None = None
    superseded_by: str | None = None
    structured_attributes: dict[str, JsonValue] = {}
    sources: list[StoredMemorySource] = []
    links: list[StoredMemoryLink] = []
    attribute_edits: list[MemoryAttributeEdit] = []
    importance: Importance | None = None


class MemoryFile(WireModel):
    """One stored memory with its metadata."""

    frontmatter: MemoryFrontmatter
    content: str
    locator: str | None = None
    id: str | None = None


class MemoryForgotten(WireModel):
    """The result of forgetting a memory."""

    forgotten: bool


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
    observe_events: list[str] = []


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


class RecallLogItem(WireModel):
    """One past recall."""

    at: str
    prompt: str
    selected_ids: list[str]
    seq: int | None = None
    token_id: str | None = None
    namespace: str | None = None
    context: str | None = None
    context_hash: str | None = None
    prompt_hash: str | None = None
    params: dict[str, JsonValue] | None = None
    seeds: list[JsonValue] | None = None
    walk: list[JsonValue] | None = None
    scores: dict[str, JsonValue] | None = None
    packed_tokens: int | None = None
    truncated: bool | None = None
    latency_ms: int | None = None


class RecallFeedbackResult(WireModel):
    """Which memory ids a feedback call accepted."""

    accepted: list[str]
    dropped: list[JsonValue]


class TurnResult(WireModel):
    """How many memories a recorded turn produced."""

    extracted: int


class IngestItem(WireModel):
    """One item to hand to the ingest queue.

    >>> IngestItem(source="ci", kind="event", payload={"text": "build 77 passed"}).kind
    'event'
    """

    source: str = Field(max_length=128)
    kind: Literal["turn", "document", "fact", "event"]
    payload: dict[str, JsonValue]
    external_id: str | None = Field(default=None, max_length=256)
    at: str | None = None
    session: str | None = None
    actor: str | None = None


class IngestOutcome(WireModel):
    """What happened to one ingested item."""

    index: int
    status: Literal["accepted", "duplicate", "rejected"]
    id: int | None = None
    reason: str | None = None


class IngestResult(WireModel):
    """The outcome of an ingest call: per item, and the queue state after it."""

    results: list[IngestOutcome]
    accepted: int
    duplicate: int
    rejected: int
    depth: int
    credit: int


class Page(WireModel, Generic[T]):
    """One page of results; pass ``next_cursor`` back to read the next page.

    >>> Page[str].model_validate({"items": ["a"], "nextCursor": None}).next_cursor is None
    True
    """

    items: list[T]
    next_cursor: str | None = None
    total: int | None = None
    limit: int | None = None
