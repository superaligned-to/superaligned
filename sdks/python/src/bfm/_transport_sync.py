"""The synchronous HTTP seam: one small interface and its httpx implementation."""

from __future__ import annotations

import time
from typing import Protocol

import httpx

from ._core import Request, Response
from ._httpx_errors import MAX_RESPONSE_BYTES, failure_of, too_large


class Transport(Protocol):
    def send(self, request: Request, timeout: float) -> Response: ...

    def close(self) -> None: ...


class HttpxTransport:
    def __init__(self, transport: httpx.BaseTransport | None = None) -> None:
        self._http = httpx.Client(
            transport=transport,
            follow_redirects=False,
            trust_env=False,
        )

    def send(self, request: Request, timeout: float) -> Response:
        deadline = time.monotonic() + timeout
        try:
            with self._http.stream(
                request.method,
                request.url,
                params=list(request.query),
                headers=list(request.headers),
                content=request.body,
                timeout=httpx.Timeout(timeout),
            ) as res:
                chunks: list[bytes] = []
                size = 0
                for chunk in res.iter_bytes():
                    if time.monotonic() > deadline:
                        raise TimeoutError
                    size += len(chunk)
                    if size > MAX_RESPONSE_BYTES:
                        raise too_large(request)
                    chunks.append(chunk)
                return Response(res.status_code, tuple(res.headers.items()), b"".join(chunks))
        except (httpx.HTTPError, TimeoutError) as err:
            raise failure_of(err, request) from err

    def close(self) -> None:
        self._http.close()
