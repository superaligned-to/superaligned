"""The asynchronous HTTP seam: one small interface and its httpx implementation."""

from __future__ import annotations

import asyncio
from typing import Protocol

import httpx

from ._core import Request, Response
from ._httpx_errors import MAX_RESPONSE_BYTES, failure_of, too_large


class AsyncTransport(Protocol):
    async def send(self, request: Request, timeout: float) -> Response: ...

    async def aclose(self) -> None: ...


class HttpxAsyncTransport:
    def __init__(self, transport: httpx.AsyncBaseTransport | None = None) -> None:
        self._http = httpx.AsyncClient(
            transport=transport,
            follow_redirects=False,
            trust_env=False,
        )

    async def send(self, request: Request, timeout: float) -> Response:
        try:
            async with (
                asyncio.timeout(timeout),
                self._http.stream(
                    request.method,
                    request.url,
                    params=list(request.query),
                    headers=list(request.headers),
                    content=request.body,
                    timeout=httpx.Timeout(timeout),
                ) as res,
            ):
                chunks: list[bytes] = []
                size = 0
                async for chunk in res.aiter_bytes():
                    size += len(chunk)
                    if size > MAX_RESPONSE_BYTES:
                        raise too_large(request)
                    chunks.append(chunk)
                return Response(res.status_code, tuple(res.headers.items()), b"".join(chunks))
        except (httpx.HTTPError, TimeoutError) as err:
            raise failure_of(err, request) from err

    async def aclose(self) -> None:
        await self._http.aclose()
