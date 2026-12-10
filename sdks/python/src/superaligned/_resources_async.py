from __future__ import annotations

from typing import Protocol, TypeVar

from ._core import Call, build_call
from ._models import (
    RecallResult,
)
from ._requests import (
    RecallRequest,
    body,
)

T = TypeVar("T")


class _AsyncCaller(Protocol):
    async def call(self, call: Call[T], *, timeout: float | None) -> T: ...


class AsyncRecalls:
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
        min_relevance: float | None = None,
        trace: bool | None = None,
        include_derived: bool | None = None,
        include_archived: bool | None = None,
        include_candidates: bool | None = None,
        include_source: bool | None = None,
        include_context: bool | None = None,
        with_memories: bool | None = None,
        workspace: str | None = None,
        strict_workspace: bool | None = None,
        principal: str | None = None,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> RecallResult:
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
            min_relevance=min_relevance,
            trace=trace,
            include_derived=include_derived,
            include_archived=include_archived,
            include_candidates=include_candidates,
            include_source=include_source,
            include_context=include_context,
            with_memories=with_memories,
            workspace=workspace,
            strict_workspace=strict_workspace,
            principal=principal,
        )
        call = build_call(
            "POST",
            "/v1/recalls",
            RecallResult.model_validate_json,
            body=payload,
            on_behalf_of=on_behalf_of,
        )
        return await self._c.call(call, timeout=timeout)
