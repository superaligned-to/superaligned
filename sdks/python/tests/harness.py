# pyright: basic
from __future__ import annotations

import asyncio
import inspect
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any

import httpx

import bfm

Reply = httpx.Response | Callable[[httpx.Request], httpx.Response]


@dataclass
class Seen:
    requests: list[httpx.Request] = field(default_factory=list)

    @property
    def last(self) -> httpx.Request:
        return self.requests[-1]


def json_reply(payload: object, status: int = 200, headers: dict[str, str] | None = None) -> Reply:
    return httpx.Response(status, json=payload, headers=headers)


def run(
    kind: str,
    reply: Reply,
    call: Callable[[Any], Any],
    *,
    bearer: str | None = None,
    on_behalf_of: str | None = None,
    timeout: float = 5.0,
) -> tuple[Any, Seen]:
    seen = Seen()

    def handler(request: httpx.Request) -> httpx.Response:
        seen.requests.append(request)
        return reply(request) if callable(reply) else reply

    mock = httpx.MockTransport(handler)
    if kind == "sync":
        with bfm.Client(
            "http://bfm.test",
            bearer=bearer,
            on_behalf_of=on_behalf_of,
            timeout=timeout,
            httpx_transport=mock,
        ) as client:
            result = call(client)
            assert not inspect.isawaitable(result)
            return result, seen

    async def main() -> Any:
        async with bfm.AsyncClient(
            "http://bfm.test",
            bearer=bearer,
            on_behalf_of=on_behalf_of,
            timeout=timeout,
            httpx_transport=mock,
        ) as client:
            out = call(client)
            assert inspect.isawaitable(out)
            return await out

    return asyncio.run(main()), seen


def collect(
    kind: str, reply: Reply, call: Callable[[Any], Any], **opts: Any
) -> tuple[list[Any], Seen]:
    def gather(client: Any) -> Any:
        stream = call(client)
        if kind == "sync":
            return list(stream)

        async def drain() -> list[Any]:
            return [item async for item in stream]

        return drain()

    return run(kind, reply, gather, **opts)
