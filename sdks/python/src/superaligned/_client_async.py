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
    AsyncRecalls,
)
from ._transport_async import AsyncTransport, HttpxAsyncTransport

T = TypeVar("T")


class AsyncClient:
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
        self.recalls = AsyncRecalls(self)
        self.graphs = AsyncGraphs(self)

    async def health(
        self,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> Health:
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
