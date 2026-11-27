"""The asynchronous client."""

from __future__ import annotations

from types import TracebackType
from typing import TypeVar

import httpx

from ._core import (
    DEFAULT_TIMEOUT,
    Call,
    build_call,
    decode,
    make_request,
    settings,
)
from ._graphs_async import AsyncGraphs
from ._models import Health
from ._resources_async import (
    AsyncIngest,
    AsyncMemories,
    AsyncRecalls,
    AsyncTurns,
)
from ._transport_async import AsyncTransport, HttpxAsyncTransport

T = TypeVar("T")


class AsyncClient:
    """Talk to a BFM server from asyncio code.

    One client owns one connection pool. Use it as a context manager, or close it
    when you are done. It is safe to share between tasks. It never retries,
    follows redirects, logs or reads the environment.

    ``bearer`` is sent only when set and is hidden from ``repr``. ``on_behalf_of``
    sends ``BFM-On-Behalf-Of`` for delegating service tokens. ``timeout`` is the
    overall limit of one call in seconds. ``httpx_transport`` is for tests and
    custom networking.
    """

    def __init__(
        self,
        base_url: str,
        *,
        bearer: str | None = None,
        on_behalf_of: str | None = None,
        timeout: float = DEFAULT_TIMEOUT,
        httpx_transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self._cfg = settings(base_url, bearer, timeout, on_behalf_of=on_behalf_of)
        self._transport: AsyncTransport = HttpxAsyncTransport(httpx_transport)
        self.memories = AsyncMemories(self)
        self.recalls = AsyncRecalls(self)
        self.turns = AsyncTurns(self)
        self.ingest = AsyncIngest(self)
        self.graphs = AsyncGraphs(self)

    async def health(
        self,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> Health:
        """Check that the server is up."""
        call = build_call(
            "GET", "/v1/health", Health.model_validate_json, on_behalf_of=on_behalf_of
        )
        return await self.call(call, timeout=timeout)

    async def call(self, call: Call[T], *, timeout: float | None) -> T:
        request = make_request(self._cfg, call)
        limit = self._cfg.timeout if timeout is None else timeout
        response = await self._transport.send(request, limit)
        return decode(call, response)

    async def aclose(self) -> None:
        """Close the connection pool."""
        await self._transport.aclose()

    async def __aenter__(self) -> AsyncClient:
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> None:
        await self.aclose()

    def __repr__(self) -> str:
        return f"AsyncClient({self._cfg!r})"
