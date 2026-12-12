from __future__ import annotations

import asyncio
import time

import httpx
import pytest

import superaligned


def test_sync_client_enforces_an_overall_deadline():
    def slow(request: httpx.Request) -> httpx.Response:
        time.sleep(0.4)
        return httpx.Response(200, json={"ok": True})

    mock = httpx.MockTransport(slow)
    with (
        superaligned.Client("http://superaligned.test", timeout=0.1, httpx_transport=mock) as c,
        pytest.raises(superaligned.SuperalignedTimeoutError),
    ):
        c.health()


def test_async_client_enforces_an_overall_deadline():
    async def slow(request: httpx.Request) -> httpx.Response:
        await asyncio.sleep(2)
        return httpx.Response(200, json={"ok": True})

    async def main() -> None:
        async with superaligned.AsyncClient(
            "http://superaligned.test", timeout=0.1, httpx_transport=httpx.MockTransport(slow)
        ) as c:
            with pytest.raises(superaligned.SuperalignedTimeoutError):
                await c.health()

    asyncio.run(main())


def test_a_per_call_timeout_overrides_the_client_default():
    async def slow(request: httpx.Request) -> httpx.Response:
        await asyncio.sleep(2)
        return httpx.Response(200, json={"ok": True})

    async def main() -> None:
        async with superaligned.AsyncClient(
            "http://superaligned.test", timeout=30, httpx_transport=httpx.MockTransport(slow)
        ) as c:
            with pytest.raises(superaligned.SuperalignedTimeoutError):
                await c.health(timeout=0.1)

    asyncio.run(main())


def test_cancellation_is_not_swallowed():
    started = asyncio.Event()

    async def never(request: httpx.Request) -> httpx.Response:
        started.set()
        await asyncio.sleep(60)
        return httpx.Response(200, json={"ok": True})

    async def main() -> None:
        async with superaligned.AsyncClient(
            "http://superaligned.test", httpx_transport=httpx.MockTransport(never)
        ) as c:
            task = asyncio.create_task(c.health())
            await started.wait()
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task

    asyncio.run(main())


def test_concurrent_calls_share_one_client():
    async def ok(request: httpx.Request) -> httpx.Response:
        await asyncio.sleep(0.01)
        return httpx.Response(200, json={"ok": True})

    async def main() -> list[bool]:
        async with superaligned.AsyncClient(
            "http://superaligned.test", httpx_transport=httpx.MockTransport(ok)
        ) as c:
            async with asyncio.TaskGroup() as group:
                tasks = [group.create_task(c.health()) for _ in range(20)]
            return [t.result().ok for t in tasks]

    assert asyncio.run(main()) == [True] * 20
