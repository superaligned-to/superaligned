from __future__ import annotations

import ssl
import time
from collections.abc import Iterable
from contextvars import ContextVar
from typing import Protocol

import httpcore
import httpx

from ._core import Request, Response
from ._httpx_errors import MAX_RESPONSE_BYTES, failure_of, too_large

_SocketOption = (
    tuple[int, int, int] | tuple[int, int, bytes | bytearray] | tuple[int, int, None, int]
)

_deadline: ContextVar[float | None] = ContextVar("superaligned_deadline", default=None)


def _left(timeout: float | None, exc: type[httpcore.TimeoutException]) -> float | None:
    end = _deadline.get()
    if end is None:
        return timeout
    rest = end - time.monotonic()
    if rest <= 0:
        raise exc("the call timed out")
    return rest if timeout is None else min(timeout, rest)


class _Stream(httpcore.NetworkStream):
    def __init__(self, inner: httpcore.NetworkStream) -> None:
        self._inner = inner

    def read(self, max_bytes: int, timeout: float | None = None) -> bytes:
        return self._inner.read(max_bytes, _left(timeout, httpcore.ReadTimeout))

    def write(self, buffer: bytes, timeout: float | None = None) -> None:
        self._inner.write(buffer, _left(timeout, httpcore.WriteTimeout))

    def close(self) -> None:
        self._inner.close()

    def start_tls(
        self,
        ssl_context: ssl.SSLContext,
        server_hostname: str | None = None,
        timeout: float | None = None,
    ) -> httpcore.NetworkStream:
        left = _left(timeout, httpcore.ConnectTimeout)
        return _Stream(self._inner.start_tls(ssl_context, server_hostname, left))

    def get_extra_info(self, info: str) -> object:
        return self._inner.get_extra_info(info)


class _Backend(httpcore.NetworkBackend):
    def __init__(self) -> None:
        self._inner = httpcore.SyncBackend()

    def connect_tcp(
        self,
        host: str,
        port: int,
        timeout: float | None = None,
        local_address: str | None = None,
        socket_options: Iterable[_SocketOption] | None = None,
    ) -> httpcore.NetworkStream:
        left = _left(timeout, httpcore.ConnectTimeout)
        return _Stream(self._inner.connect_tcp(host, port, left, local_address, socket_options))


class _DeadlineTransport(httpx.HTTPTransport):
    def __init__(self) -> None:
        super().__init__(trust_env=False)
        self._pool = httpcore.ConnectionPool(
            ssl_context=httpx.create_ssl_context(trust_env=False),
            max_connections=100,
            max_keepalive_connections=20,
            keepalive_expiry=5.0,
            network_backend=_Backend(),
        )


class Transport(Protocol):
    def send(self, request: Request, timeout: float) -> Response: ...

    def close(self) -> None: ...


class HttpxTransport:
    def __init__(self, transport: httpx.BaseTransport | None = None) -> None:
        self._http = httpx.Client(
            transport=transport or _DeadlineTransport(),
            follow_redirects=False,
            trust_env=False,
        )

    def send(self, request: Request, timeout: float) -> Response:
        deadline = time.monotonic() + timeout
        token = _deadline.set(deadline)
        started = False
        try:
            with self._http.stream(
                request.method,
                request.url,
                params=list(request.query),
                headers=list(request.headers),
                content=request.body,
                timeout=httpx.Timeout(timeout),
            ) as res:
                started = True
                chunks: list[bytes] = []
                size = 0
                for chunk in res.iter_bytes():
                    size += len(chunk)
                    if size > MAX_RESPONSE_BYTES:
                        raise too_large(request)
                    chunks.append(chunk)
                if time.monotonic() > deadline:
                    raise TimeoutError
                return Response(res.status_code, tuple(res.headers.items()), b"".join(chunks))
        except (httpx.HTTPError, TimeoutError) as err:
            raise failure_of(err, request, started) from err
        finally:
            _deadline.reset(token)

    def close(self) -> None:
        self._http.close()
