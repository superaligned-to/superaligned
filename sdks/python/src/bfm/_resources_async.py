"""Resource groups: the methods of the client, written once for the async client."""

from __future__ import annotations

from collections.abc import AsyncIterator, Sequence
from typing import Literal, Protocol, TypeVar
from urllib.parse import quote

from ._core import Call, build_call, query_of
from ._models import (
    IngestItem,
    IngestResult,
    MemoryFile,
    MemoryForgotten,
    MemoryListItem,
    MemorySearchItem,
    MemoryWritten,
    Page,
    RecallFeedbackResult,
    RecallLogItem,
    RecallResult,
    TurnResult,
)
from ._requests import IngestBatch, MemoryWrite, RecallFeedback, RecallRequest, TurnRequest, body

T = TypeVar("T")

_INGEST_OK = frozenset({202, 207, 422})


class _AsyncCaller(Protocol):
    async def call(self, call: Call[T], *, namespace: str | None, timeout: float | None) -> T: ...


class AsyncNamespaces:
    """The namespaces the caller can use."""

    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def list(
        self, *, limit: int | None = None, cursor: str | None = None, timeout: float | None = None
    ) -> Page[str]:
        """Read one page of namespace names."""
        call = build_call(
            "GET",
            "/v1/namespaces",
            Page[str].model_validate_json,
            query=query_of(limit=limit, cursor=cursor),
            scoped=False,
        )
        return await self._c.call(call, namespace=None, timeout=timeout)

    async def iter(
        self, *, page_size: int | None = None, timeout: float | None = None
    ) -> AsyncIterator[str]:
        """Yield every namespace name, page by page."""
        cursor: str | None = None
        while True:
            page = await self.list(limit=page_size, cursor=cursor, timeout=timeout)
            for item in page.items:
                yield item
            if page.next_cursor is None:
                return
            cursor = page.next_cursor


class AsyncMemories:
    """Store, find and forget memories."""

    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def write(
        self,
        content: str,
        category: str,
        *,
        subject: str | None = None,
        session_key: str | None = None,
        entity_ref: str | None = None,
        structured_attributes: dict[str, str] | None = None,
        idempotency_key: str | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> MemoryWritten:
        """Store one memory directly, bypassing extraction."""
        payload = body(
            MemoryWrite,
            content=content,
            category=category,
            subject=subject,
            session_key=session_key,
            entity_ref=entity_ref,
            structured_attributes=structured_attributes,
            idempotency_key=idempotency_key,
        )
        call = build_call("POST", "/v1/memories", MemoryWritten.model_validate_json, body=payload)
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def list(
        self,
        *,
        search: str | None = None,
        entity_ref: str | None = None,
        limit: int | None = None,
        cursor: str | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> Page[MemoryListItem]:
        """Read one page of memories, newest first."""
        call = build_call(
            "GET",
            "/v1/memories",
            Page[MemoryListItem].model_validate_json,
            query=query_of(search=search, entityRef=entity_ref, limit=limit, cursor=cursor),
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def iter(
        self,
        *,
        search: str | None = None,
        entity_ref: str | None = None,
        page_size: int | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> AsyncIterator[MemoryListItem]:
        """Yield every memory, page by page."""
        cursor: str | None = None
        while True:
            page = await self.list(
                search=search,
                entity_ref=entity_ref,
                limit=page_size,
                cursor=cursor,
                namespace=namespace,
                timeout=timeout,
            )
            for item in page.items:
                yield item
            if page.next_cursor is None:
                return
            cursor = page.next_cursor

    async def search(
        self,
        q: str,
        *,
        category: str | None = None,
        subject: str | None = None,
        thread_id: str | None = None,
        entity_ref: str | None = None,
        since: str | None = None,
        until: str | None = None,
        sort: Literal["relevance", "recent"] | None = None,
        verbose: bool | None = None,
        limit: int | None = None,
        cursor: str | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> Page[MemorySearchItem]:
        """Search memories by text."""
        call = build_call(
            "GET",
            "/v1/memories",
            Page[MemorySearchItem].model_validate_json,
            query=query_of(
                q=q,
                category=category,
                subject=subject,
                threadId=thread_id,
                entityRef=entity_ref,
                since=since,
                until=until,
                sort=sort,
                verbose=verbose,
                limit=limit,
                cursor=cursor,
            ),
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def get(
        self, memory_id: str, *, namespace: str | None = None, timeout: float | None = None
    ) -> MemoryFile:
        """Fetch one memory by id."""
        call = build_call(
            "GET", f"/v1/memories/{quote(memory_id, safe='')}", MemoryFile.model_validate_json
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def forget(
        self, memory_id: str, *, namespace: str | None = None, timeout: float | None = None
    ) -> MemoryForgotten:
        """Mark one memory forgotten."""
        call = build_call(
            "DELETE",
            f"/v1/memories/{quote(memory_id, safe='')}",
            MemoryForgotten.model_validate_json,
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)


class AsyncRecalls:
    """Recall packed memory context for a prompt."""

    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def run(
        self,
        prompt: str,
        *,
        session_key: str | None = None,
        as_of: str | None = None,
        limit: int | None = None,
        budget_tokens: int | None = None,
        max_hops: int | None = None,
        beam_width: int | None = None,
        max_nodes: int | None = None,
        min_score: float | None = None,
        hop_decay: float | None = None,
        mmr_lambda: float | None = None,
        semantic_budget_ms: int | None = None,
        trace: bool | None = None,
        bind: bool | None = None,
        include_derived: bool | None = None,
        include_source: bool | None = None,
        with_memories: bool | None = None,
        surface: Literal["hook"] | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> RecallResult:
        """Recall the memories that matter for ``prompt``.

        ``RecallResult.context`` is Markdown that fits in a prompt as it is.
        Set ``with_memories`` to also get each packed memory's id and text.
        """
        payload = body(
            RecallRequest,
            prompt=prompt,
            session_key=session_key,
            as_of=as_of,
            limit=limit,
            budget_tokens=budget_tokens,
            max_hops=max_hops,
            beam_width=beam_width,
            max_nodes=max_nodes,
            min_score=min_score,
            hop_decay=hop_decay,
            mmr_lambda=mmr_lambda,
            semantic_budget_ms=semantic_budget_ms,
            trace=trace,
            bind=bind,
            include_derived=include_derived,
            include_source=include_source,
            with_memories=with_memories,
            surface=surface,
        )
        call = build_call("POST", "/v1/recalls", RecallResult.model_validate_json, body=payload)
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def list(
        self,
        *,
        since: str | None = None,
        until: str | None = None,
        limit: int | None = None,
        cursor: str | None = None,
        summary: bool = False,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> Page[RecallLogItem]:
        """Read one page of past recalls, newest first."""
        call = build_call(
            "GET",
            "/v1/recalls",
            Page[RecallLogItem].model_validate_json,
            query=query_of(
                since=since,
                until=until,
                limit=limit,
                cursor=cursor,
                view="summary" if summary else None,
            ),
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)

    async def iter(
        self,
        *,
        since: str | None = None,
        until: str | None = None,
        page_size: int | None = None,
        summary: bool = False,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> AsyncIterator[RecallLogItem]:
        """Yield every past recall, page by page."""
        cursor: str | None = None
        while True:
            page = await self.list(
                since=since,
                until=until,
                limit=page_size,
                cursor=cursor,
                summary=summary,
                namespace=namespace,
                timeout=timeout,
            )
            for item in page.items:
                yield item
            if page.next_cursor is None:
                return
            cursor = page.next_cursor

    async def feedback(
        self,
        memory_ids: Sequence[str],
        verdict: Literal["used", "irrelevant", "wrong"],
        *,
        session_key: str | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> RecallFeedbackResult:
        """Record whether a recall helped, per memory."""
        payload = body(
            RecallFeedback,
            memory_ids=list(memory_ids),
            verdict=verdict,
            session_key=session_key,
        )
        call = build_call(
            "POST", "/v1/recalls/feedback", RecallFeedbackResult.model_validate_json, body=payload
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)


class AsyncTurns:
    """Record conversation turns."""

    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def send(
        self,
        session_key: str,
        role: Literal["user", "assistant"],
        content: str,
        *,
        flush: bool | None = None,
        observed_at: str | None = None,
        turn_id: str | None = None,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> TurnResult:
        """Record one turn and wait for the count of memories it produced."""
        payload = body(
            TurnRequest,
            session_key=session_key,
            role=role,
            content=content,
            flush=flush,
            observed_at=observed_at,
            turn_id=turn_id,
        )
        call = build_call("POST", "/v1/turns", TurnResult.model_validate_json, body=payload)
        return await self._c.call(call, namespace=namespace, timeout=timeout)


class AsyncIngest:
    """Hand items to the ingest queue."""

    def __init__(self, caller: _AsyncCaller) -> None:
        self._c = caller

    async def send(
        self,
        items: IngestItem | Sequence[IngestItem],
        *,
        namespace: str | None = None,
        timeout: float | None = None,
    ) -> IngestResult:
        """Queue one item or a batch and return at once.

        The result holds one outcome per item. A batch with rejected items still
        returns normally; read ``IngestResult.results`` for the reasons.
        """
        batch = [items] if isinstance(items, IngestItem) else list(items)
        payload = body(IngestBatch, items=batch)
        call = build_call(
            "POST", "/v1/ingest", IngestResult.model_validate_json, body=payload, ok=_INGEST_OK
        )
        return await self._c.call(call, namespace=namespace, timeout=timeout)
