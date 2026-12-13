from __future__ import annotations

import asyncio
import builtins
import json
import sys
from dataclasses import dataclass
from types import SimpleNamespace
from typing import Any

import httpx
import pytest
from jsonschema import Draft7Validator

import superaligned
from superaligned.aclp import (
    CONTEXT_RESULT_SCHEMA,
    AclpMemoryConfig,
    CapturedTurn,
    FlushEvent,
    build_context_items,
    extract_model_reply,
    extract_prompt,
    extract_workspace,
    is_filler_prompt,
    make_aclp_callbacks,
    recall_for_input,
    recall_for_input_async,
    summarize_tool_finished,
)


def _recall_json(memories: list[dict[str, str]] | None = None, context: str = "") -> dict[str, Any]:
    body: dict[str, Any] = {
        "context": context,
        "truncated": False,
        "includedMemories": [{"id": m["id"]} for m in (memories or []) if m.get("id")],
        "omitted": [],
        "settings": {},
    }
    if memories is not None:
        body["memories"] = memories
    return body


def test_context_result_schema_is_valid_draft7():
    Draft7Validator.check_schema(CONTEXT_RESULT_SCHEMA)
    validator = Draft7Validator(CONTEXT_RESULT_SCHEMA)
    assert validator.is_valid({"context": []})
    assert validator.is_valid({"context": [{"id": "mem-1", "content": "fact"}]})
    assert validator.is_valid({"context": [{"content": "fact without id"}]})
    assert not validator.is_valid({"context": [{"id": "", "content": "empty id"}]})
    assert not validator.is_valid({"context": [{"content": "x", "extra": 1}]})
    assert not validator.is_valid({"context": [], "extra": True})


def test_prompt_workspace_filler_and_budget_helpers():
    assert (
        extract_prompt(
            {
                "sessionId": "s1",
                "content": [
                    {"type": "text", "text": "line one"},
                    {"type": "image", "data": "abc", "mimeType": "image/png"},
                    {"type": "text", "text": "line two"},
                ],
            }
        )
        == "line one\nline two"
    )
    assert extract_workspace({"repo": "atlas", "cwd": "/tmp/other"}) == "atlas"
    assert extract_workspace({"cwd": "/w/atlas/"}) == "atlas"
    assert extract_workspace({}) is None

    assert is_filler_prompt("   ")
    assert is_filler_prompt("<task-notification>done</task-notification>")
    assert is_filler_prompt("okay thanks please continue")
    assert not is_filler_prompt("Where does the amber renderer deploy?")

    many = [{"id": f"m{i}", "content": "ok"} for i in range(12)]
    assert len(build_context_items(many, max_items=4, max_bytes=8192)) == 4
    big = [{"id": "a", "content": "x" * 300}, {"id": "b", "content": "y" * 300}]
    assert len(build_context_items(big, max_items=8, max_bytes=400)) == 1
    assert build_context_items([{"id": "", "content": "anon"}]) == [{"content": "anon"}]
    mixed = [
        {"id": "big", "content": "x" * 9000},
        {"id": "p", "content": "User prefers pnpm."},
        {"id": "q", "content": "Uses biome."},
    ]
    assert build_context_items(mixed, max_items=8, max_bytes=4096) == [
        {"id": "p", "content": "User prefers pnpm."},
        {"id": "q", "content": "Uses biome."},
    ]

    assert (
        summarize_tool_finished(
            {
                "sessionId": "s1",
                "call": {"name": "Write", "arguments": {"file_path": "src/a.py", "content": "x"}},
                "outcome": {"status": "succeeded"},
            }
        )
        == "tool: Write\nfile_path: src/a.py\nstatus: success"
    )
    assert (
        summarize_tool_finished(
            {
                "sessionId": "s1",
                "call": {"name": "Read", "arguments": {"file_path": "src/a.py"}},
                "outcome": {"status": "succeeded"},
            }
        )
        is None
    )
    assert (
        extract_model_reply(
            {
                "sessionId": "s1",
                "outcome": {
                    "status": "succeeded",
                    "output": {"content": [{"type": "text", "text": "Done."}]},
                },
            }
        )
        == "Done."
    )


def test_recall_for_input_sync_default_graph_and_named_graph():
    seen: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(
            200,
            json=_recall_json([{"id": "mem-1", "content": "Use PostgreSQL."}]),
        )

    with superaligned.Client(
        "http://superaligned.test", httpx_transport=httpx.MockTransport(handler)
    ) as c:
        reply = recall_for_input(
            c,
            {
                "sessionId": "s1",
                "content": [{"type": "text", "text": "Which datastore do we use?"}],
                "structuredContent": {"repo": "atlas"},
            },
        )
        assert reply == {"context": [{"id": "mem-1", "content": "Use PostgreSQL."}]}
        assert seen[0].url.path == "/v1/recalls"
        assert json.loads(seen[0].content) == {
            "prompt": "Which datastore do we use?",
            "sessionKey": "s1",
            "limit": 8,
            "withMemories": True,
            "workspace": "atlas",
        }

        skipped = recall_for_input(
            c,
            {"sessionId": "s1", "content": [{"type": "text", "text": "okay thanks"}]},
        )
        assert skipped == {"context": []}
        assert len(seen) == 1

        graph_reply = recall_for_input(
            c,
            {"sessionId": "s1", "content": [{"type": "text", "text": "ok"}]},
            AclpMemoryConfig(graph="ops", limit=3, skip_filler=False),
        )
        assert graph_reply == {"context": [{"id": "mem-1", "content": "Use PostgreSQL."}]}
        assert seen[1].url.path == "/v1/graphs/ops/recalls"
        assert json.loads(seen[1].content) == {
            "prompt": "ok",
            "sessionKey": "s1",
            "limit": 3,
            "withMemories": True,
        }


def test_recall_for_input_async():
    seen: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        seen.append(request)
        return httpx.Response(
            200,
            json=_recall_json([{"id": "mem-2", "content": "Deploy behind copper gateway."}]),
        )

    async def main() -> dict[str, list[dict[str, str]]]:
        async with superaligned.AsyncClient(
            "http://superaligned.test", httpx_transport=httpx.MockTransport(handler)
        ) as c:
            return await recall_for_input_async(
                c,
                {
                    "sessionId": "s-async",
                    "content": [{"type": "text", "text": "Where does the renderer deploy?"}],
                },
                AclpMemoryConfig(graph="infra", limit=4),
            )

    reply = asyncio.run(main())
    assert reply == {"context": [{"id": "mem-2", "content": "Deploy behind copper gateway."}]}
    assert seen[0].url.path == "/v1/graphs/infra/recalls"


def test_make_aclp_callbacks_raises_clear_error_when_aclp_missing(monkeypatch):
    monkeypatch.delitem(sys.modules, "aclp", raising=False)
    real_import = builtins.__import__

    def fake_import(name, *args, **kwargs):
        if name == "aclp":
            raise ModuleNotFoundError("No module named 'aclp'")
        return real_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", fake_import)

    async def main() -> None:
        async with superaligned.AsyncClient("http://superaligned.test") as c:
            with pytest.raises(ImportError, match="superaligned-aclp"):
                make_aclp_callbacks(c)

    asyncio.run(main())


def test_make_aclp_callbacks_wires_events_with_stub_aclp(monkeypatch):
    @dataclass(frozen=True)
    class FakeResultSchema:
        schema: dict[str, object]

    @dataclass(frozen=True)
    class FakeCallback:
        handle: Any
        result: Any = None

    fake_aclp = SimpleNamespace(ResultSchema=FakeResultSchema, Callback=FakeCallback)
    monkeypatch.setitem(sys.modules, "aclp", fake_aclp)

    captured: list[CapturedTurn] = []
    flushes: list[FlushEvent] = []

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json=_recall_json([{"id": "mem-7", "content": "Use Postgres 18."}]),
        )

    async def main() -> None:
        async with superaligned.AsyncClient(
            "http://superaligned.test", httpx_transport=httpx.MockTransport(handler)
        ) as c:
            callbacks = make_aclp_callbacks(
                c,
                on_capture=lambda turn, _ctx: captured.append(turn),
                on_flush=lambda event, _ctx: flushes.append(event),
            )
            assert set(callbacks) == {
                "input.submitted",
                "tool.finished",
                "model.finished",
                "session.ended",
                "context.compaction.requested",
            }
            input_cb = callbacks["input.submitted"]
            assert isinstance(input_cb, FakeCallback)
            assert input_cb.result == FakeResultSchema(CONTEXT_RESULT_SCHEMA)

            reply = await input_cb.handle(
                {
                    "sessionId": "s9",
                    "content": [{"type": "text", "text": "Which Postgres version?"}],
                    "structuredContent": {"repo": "atlas"},
                },
                None,
            )
            assert reply == {"context": [{"id": "mem-7", "content": "Use Postgres 18."}]}

            tool_cb = callbacks["tool.finished"]
            model_cb = callbacks["model.finished"]
            compact_cb = callbacks["context.compaction.requested"]
            ended_cb = callbacks["session.ended"]
            assert isinstance(tool_cb, FakeCallback)
            assert isinstance(model_cb, FakeCallback)
            assert isinstance(compact_cb, FakeCallback)
            assert isinstance(ended_cb, FakeCallback)

            await tool_cb.handle(
                {
                    "sessionId": "s9",
                    "call": {"name": "Edit", "arguments": {"path": "app.py"}},
                    "outcome": {"status": "succeeded"},
                },
                None,
            )
            await model_cb.handle(
                {
                    "sessionId": "s9",
                    "outcome": {
                        "status": "succeeded",
                        "output": {"content": [{"type": "text", "text": "Edited app.py."}]},
                    },
                },
                None,
            )
            await compact_cb.handle({"sessionId": "s9"}, None)
            await ended_cb.handle({"sessionId": "s9"}, None)

    asyncio.run(main())
    assert captured == [
        CapturedTurn(
            session_id="s9",
            role="user",
            content="Which Postgres version?",
            event="input.submitted",
            workspace="atlas",
        ),
        CapturedTurn(
            session_id="s9",
            role="assistant",
            content="tool: Edit\npath: app.py\nstatus: success",
            event="tool.finished",
        ),
        CapturedTurn(
            session_id="s9",
            role="assistant",
            content="Edited app.py.",
            event="model.finished",
        ),
    ]
    assert flushes == [
        FlushEvent(session_id="s9", reason="context.compaction.requested"),
        FlushEvent(session_id="s9", reason="session.ended"),
    ]


def test_make_aclp_callbacks_integrates_with_real_aclp_when_installed():
    aclp = pytest.importorskip("aclp")

    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            json=_recall_json([{"id": "mem-1", "content": "Use PostgreSQL."}]),
        )

    async def main() -> dict[str, Any]:
        async with superaligned.AsyncClient(
            "http://superaligned.test", httpx_transport=httpx.MockTransport(handler)
        ) as c:
            callbacks = make_aclp_callbacks(c)
            app = aclp.create_app(callbacks)
            body = json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": "req-1",
                    "method": "input.submitted",
                    "params": {
                        "sessionId": "s-real",
                        "content": [{"type": "text", "text": "Which datastore do we use?"}],
                    },
                }
            ).encode()
            scope = {
                "type": "http",
                "method": "POST",
                "path": "/aclp",
                "raw_path": b"/aclp",
                "headers": [
                    (b"host", b"127.0.0.1:8787"),
                    (b"content-type", b"application/json"),
                ],
                "client": ("127.0.0.1", 50000),
                "server": ("127.0.0.1", 8787),
            }
            chunks = [{"type": "http.request", "body": body, "more_body": False}]
            sent: list[dict[str, Any]] = []

            async def receive() -> dict[str, Any]:
                if chunks:
                    return chunks.pop()
                return {"type": "http.disconnect"}

            async def send(msg: dict[str, Any]) -> None:
                sent.append(msg)

            await app(scope, receive, send)
            assert sent[0]["status"] == 200
            return json.loads(sent[1]["body"])

    rpc = asyncio.run(main())
    assert rpc == {
        "jsonrpc": "2.0",
        "id": "req-1",
        "result": {"context": [{"id": "mem-1", "content": "Use PostgreSQL."}]},
    }
