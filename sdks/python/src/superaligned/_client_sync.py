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
from ._graphs_sync import Graphs
from ._models import Health
from ._resources_sync import (
    Recalls,
)
from ._transport_sync import HttpxTransport, Transport

T = TypeVar("T")


class Client:
    def __init__(
        self,
        base_url: str,
        *,
        bearer: str | None = None,
        on_behalf_of: str | None = None,
        timeout: float = DEFAULT_TIMEOUT,
        httpx_transport: httpx.BaseTransport | None = None,
    ) -> None:
        self._cfg = settings(base_url, bearer, timeout, on_behalf_of=on_behalf_of)
        self._transport: Transport = HttpxTransport(httpx_transport)
        self.recalls = Recalls(self)
        self.graphs = Graphs(self)

    def health(
        self,
        *,
        timeout: float | None = None,
        on_behalf_of: str | None = None,
    ) -> Health:
        call = build_call(
            "GET", "/v1/health", Health.model_validate_json, on_behalf_of=on_behalf_of
        )
        return self.call(call, timeout=timeout)

    def call(self, call: Call[T], *, timeout: float | None) -> T:
        request = make_request(self._cfg, call)
        limit = self._cfg.timeout if timeout is None else timeout
        response = self._transport.send(request, limit)
        return decode(call, response)

    def close(self) -> None:
        self._transport.close()

    def __enter__(self) -> Client:
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        tb: TracebackType | None,
    ) -> None:
        self.close()

    def __repr__(self) -> str:
        return f"Client({self._cfg!r})"
