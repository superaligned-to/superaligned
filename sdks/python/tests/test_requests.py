# pyright: basic
from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from tests.harness import collect, json_reply, run

import bfm


def body_of(request: httpx.Request) -> dict[str, Any]:
    return json.loads(request.content)


def test_health_sends_no_credentials(kind):
    result, seen = run(kind, json_reply({"ok": True}), lambda c: c.health())
    assert result.ok is True
    assert seen.last.method == "GET"
    assert seen.last.url.path == "/v1/health"
    assert "authorization" not in seen.last.headers


def test_bearer_is_sent_and_hidden_from_repr(kind):
    _, seen = run(kind, json_reply({"ok": True}), lambda c: c.health(), bearer="s3cret")
    assert seen.last.headers["authorization"] == "Bearer s3cret"
    client = bfm.Client("http://bfm.test", bearer="s3cret")
    assert "s3cret" not in repr(client)
    client.close()


def test_memory_write_encodes_camel_case_and_drops_unset_fields(kind):
    result, seen = run(
        kind,
        json_reply({"id": "mem-1", "duplicate": False}),
        lambda c: c.memories.write(
            "Use PostgreSQL.", "decision", entity_ref="datastore", idempotency_key="k1"
        ),
    )
    assert result.id == "mem-1"
    assert seen.last.method == "POST"
    assert body_of(seen.last) == {
        "content": "Use PostgreSQL.",
        "category": "decision",
        "entityRef": "datastore",
        "idempotencyKey": "k1",
    }


def test_memory_write_sends_sources_and_links(kind):
    _, seen = run(
        kind,
        json_reply({"id": "mem-2", "duplicate": False}),
        lambda c: c.memories.write(
            "Use PostgreSQL 18.",
            "decision",
            sources=[bfm.MemorySource(kind="slack", id="C1/p1", quote="go with 18", turn_id="t1")],
            links=[
                bfm.MemoryLink(kind="corrects", target_id="mem-1"),
                bfm.MemoryLink(kind="relation", target_id="mem-0", label="rests_on", weight=0.5),
            ],
        ),
    )
    assert body_of(seen.last) == {
        "content": "Use PostgreSQL 18.",
        "category": "decision",
        "sources": [{"kind": "slack", "id": "C1/p1", "quote": "go with 18", "turnId": "t1"}],
        "links": [
            {"kind": "corrects", "targetId": "mem-1"},
            {"kind": "relation", "targetId": "mem-0", "label": "rests_on", "weight": 0.5},
        ],
    }
    with pytest.raises(bfm.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.memories.write("x", "fact", links=[{"kind": "x"}]))


def test_memory_update_patches_the_attributes_and_decodes_the_file(kind):
    reply = {
        "id": "mem/1",
        "frontmatter": {
            "id": "mem/1",
            "status": "superseded",
            "supersededBy": "mem-2",
            "structuredAttributes": {"owner": "platform"},
            "sources": [{"kind": "slack", "quote": "q", "sessionKey": "s1"}],
            "links": [{"kind": "relation", "targetId": "mem-0", "label": "rests_on"}],
            "attributeEdits": [
                {
                    "at": "2026-11-17T10:00:00.000Z",
                    "set": {"owner": "platform"},
                    "removed": ["draft"],
                    "previous": {"draft": "yes"},
                }
            ],
        },
        "content": "x",
    }
    got, seen = run(
        kind,
        json_reply(reply),
        lambda c: c.memories.update("mem/1", {"owner": "platform", "draft": None}),
    )
    assert seen.last.method == "PATCH"
    assert seen.last.url.raw_path.decode() == "/v1/memories/mem%2F1"
    assert seen.last.headers["content-type"] == "application/json"
    assert body_of(seen.last) == {"structuredAttributes": {"owner": "platform", "draft": None}}
    assert got.frontmatter.superseded_by == "mem-2"
    assert got.frontmatter.structured_attributes == {"owner": "platform"}
    assert got.frontmatter.sources[0].quote == "q"
    assert got.frontmatter.links[0].target_id == "mem-0"
    assert got.frontmatter.attribute_edits[0].removed == ["draft"]
    with pytest.raises(bfm.InvalidRequestError):
        run(kind, json_reply(reply), lambda c: c.memories.update("mem-1", {}))


def test_memory_link_posts_the_links_and_decodes_the_file(kind):
    reply = {
        "frontmatter": {"id": "mem/1", "links": [{"kind": "supports", "targetId": "mem-2"}]},
        "content": "x",
    }
    links = [
        bfm.MemoryLink(kind="supports", target_id="mem-2"),
        {"kind": "relation", "targetId": "mem-3", "label": "rests_on", "weight": 0.5},
    ]
    got, seen = run(kind, json_reply(reply), lambda c: c.memories.link("mem/1", links))
    assert seen.last.method == "POST"
    assert seen.last.url.raw_path.decode() == "/v1/memories/mem%2F1/links"
    assert body_of(seen.last) == {
        "links": [
            {"kind": "supports", "targetId": "mem-2"},
            {"kind": "relation", "targetId": "mem-3", "label": "rests_on", "weight": 0.5},
        ]
    }
    assert got.frontmatter.links[0].target_id == "mem-2"
    with pytest.raises(bfm.InvalidRequestError):
        run(kind, json_reply(reply), lambda c: c.memories.link("mem-1", [{"kind": "x"}]))


def test_memory_get_decodes_stored_sources_and_links_wider_than_a_write_accepts(kind):
    reply = {
        "frontmatter": {
            "sources": [
                {
                    "sessionKey": "s1",
                    "observedAt": "2026-11-17T10:00:00.000Z",
                    "quote": "q" * 5000,
                    "charStart": 4,
                    "charEnd": 5004,
                    "later": True,
                }
            ],
            "links": [
                {"kind": "derived_from", "targetId": "mem-0", "label": "l" * 100, "weight": 3}
            ],
        },
        "content": "x",
    }
    got, _ = run(kind, json_reply(reply), lambda c: c.memories.get("mem-1"))
    source = got.frontmatter.sources[0]
    assert len(source.quote) == 5000
    assert (source.session_key, source.char_start, source.char_end) == ("s1", 4, 5004)
    assert got.frontmatter.links[0].kind == "derived_from"


def test_memory_list_search_get_and_forget_routes(kind):
    page = {"items": [{"id": "mem-1", "content": "x"}], "nextCursor": None, "total": 1}
    _, seen = run(
        kind,
        json_reply(page),
        lambda c: c.memories.list(search="sql", entity_ref="db", limit=5, cursor="c1"),
    )
    assert dict(seen.last.url.params) == {
        "search": "sql",
        "entityRef": "db",
        "limit": "5",
        "cursor": "c1",
    }

    found, seen = run(
        kind,
        json_reply(
            {
                "items": [{"id": "mem-1", "content": "x"}],
                "total": 1,
                "limit": 10,
                "nextCursor": None,
            }
        ),
        lambda c: c.memories.search("sql", since="2026-01-01T00:00:00Z", verbose=True),
    )
    assert found.items[0].id == "mem-1"
    assert dict(seen.last.url.params) == {
        "q": "sql",
        "since": "2026-01-01T00:00:00Z",
        "verbose": "true",
    }

    got, seen = run(
        kind,
        json_reply({"frontmatter": {"id": "mem-1"}, "content": "x"}),
        lambda c: c.memories.get("mem/1"),
    )
    assert got.content == "x"
    assert seen.last.url.raw_path.decode().startswith("/v1/memories/mem%2F1")

    gone, seen = run(kind, json_reply({"forgotten": True}), lambda c: c.memories.forget("mem-1"))
    assert gone.forgotten is True
    assert seen.last.method == "DELETE"
    assert seen.last.headers["content-type"] == "application/json"


RECALL_REPLY = {
    "context": "## Relevant memories\n\n- Use PostgreSQL.",
    "truncated": False,
    "includedMemories": [{"id": "mem-1"}],
    "omitted": [],
    "degraded": False,
    "settings": {"budgetTokens": 4000},
    "memories": [{"id": "mem-1", "content": "Use PostgreSQL."}],
    "trace": {"lexical": [{"id": "mem-1", "score": 0.9}]},
}


def test_recall_run_sends_the_prompt_and_decodes_the_context(kind):
    result, seen = run(
        kind,
        json_reply(RECALL_REPLY),
        lambda c: c.recalls.run("Which datastore?", trace=True, with_memories=True, limit=3),
    )
    assert seen.last.method == "POST"
    assert seen.last.url.path == "/v1/recalls"
    assert body_of(seen.last) == {
        "prompt": "Which datastore?",
        "trace": True,
        "withMemories": True,
        "limit": 3,
    }
    assert result.context.startswith("## Relevant memories")
    assert [m.id for m in result.included_memories] == ["mem-1"]
    assert result.memories[0].content == "Use PostgreSQL."
    assert result.trace.lexical[0].score == 0.9
    assert result.settings.budget_tokens == 4000


def test_recall_list_and_feedback(kind):
    page = {
        "items": [{"at": "2026-11-12T10:00:00Z", "prompt": "p", "selectedIds": ["mem-1"]}],
        "nextCursor": None,
    }
    result, seen = run(kind, json_reply(page), lambda c: c.recalls.list(summary=True, limit=2))
    assert result.items[0].selected_ids == ["mem-1"]
    assert dict(seen.last.url.params) == {"view": "summary", "limit": "2"}

    fb, seen = run(
        kind,
        json_reply({"accepted": ["mem-1"], "dropped": []}),
        lambda c: c.recalls.feedback(["mem-1"], "used", session_key="s1"),
    )
    assert fb.accepted == ["mem-1"]
    assert body_of(seen.last) == {"memoryIds": ["mem-1"], "verdict": "used", "sessionKey": "s1"}


def test_turns_send(kind):
    result, seen = run(
        kind,
        json_reply({"extracted": 2}),
        lambda c: c.turns.send("s1", "user", "We chose sqlite.", turn_id="t1"),
    )
    assert result.extracted == 2
    assert body_of(seen.last) == {
        "sessionKey": "s1",
        "role": "user",
        "content": "We chose sqlite.",
        "turnId": "t1",
    }


INGEST_OK = {
    "results": [{"index": 0, "status": "accepted", "id": 41}],
    "accepted": 1,
    "duplicate": 0,
    "rejected": 0,
    "depth": 1,
    "credit": 499,
}


def test_ingest_wraps_one_item_in_a_batch(kind):
    item = bfm.IngestItem(source="ci", kind="event", external_id="b77", payload={"text": "passed"})
    result, seen = run(kind, json_reply(INGEST_OK, 202), lambda c: c.ingest.send(item))
    assert result.accepted == 1
    assert body_of(seen.last) == {
        "items": [
            {"source": "ci", "kind": "event", "externalId": "b77", "payload": {"text": "passed"}}
        ]
    }
    _, seen = run(kind, json_reply(INGEST_OK, 202), lambda c: c.ingest.send([item, item]))
    assert len(body_of(seen.last)["items"]) == 2


@pytest.mark.parametrize("status", [207, 422])
def test_ingest_returns_partial_and_full_rejections_as_results(kind, status):
    reply = {
        "results": [{"index": 0, "status": "rejected", "reason": "kind_invalid"}],
        "accepted": 0,
        "duplicate": 0,
        "rejected": 1,
        "depth": 0,
        "credit": 500,
    }
    item = bfm.IngestItem(source="ci", kind="event", payload={})
    result, _ = run(kind, json_reply(reply, status), lambda c: c.ingest.send(item))
    assert result.results[0].reason == "kind_invalid"


def test_iter_helpers_follow_cursors(kind):
    pages = {
        None: {"items": [{"id": "mem-1", "content": "a"}], "nextCursor": "c2"},
        "c2": {"items": [{"id": "mem-2", "content": "b"}], "nextCursor": None},
    }

    def reply(request: httpx.Request) -> httpx.Response:
        return httpx.Response(200, json=pages[request.url.params.get("cursor")])

    items, seen = collect(kind, reply, lambda c: c.memories.iter(page_size=1))
    assert [m.id for m in items] == ["mem-1", "mem-2"]
    assert len(seen.requests) == 2


def test_invalid_arguments_fail_before_anything_is_sent(kind):
    with pytest.raises(bfm.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.recalls.run("p", limit=-1))
    with pytest.raises(bfm.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.recalls.feedback([], "used"))


def test_a_request_over_the_size_limit_is_refused_before_sending(kind):
    seen_requests: list[object] = []

    def call(client):
        return client.memories.write("x" * 1_000_001, "fact")

    with pytest.raises(bfm.TooLargeError) as info:
        run(kind, lambda request: seen_requests.append(request) or httpx.Response(200), call)
    assert info.value.request_sent is False
    assert seen_requests == []


@pytest.mark.parametrize(
    ("status", "code", "cls"),
    [
        (400, "invalid_request", bfm.InvalidRequestError),
        (400, "cursor_invalid", bfm.CursorInvalidError),
        (401, "unauthenticated", bfm.UnauthenticatedError),
        (403, "forbidden", bfm.ForbiddenError),
        (404, "not_found", bfm.NotFoundError),
        (409, "conflict", bfm.ConflictError),
        (413, "too_large", bfm.TooLargeError),
        (429, "rate_limited", bfm.RateLimitedError),
        (503, "unavailable", bfm.UnavailableError),
        (500, "internal", bfm.InternalError),
    ],
)
def test_server_errors_map_to_their_class(kind, status, code, cls):
    reply = json_reply({"error": {"code": code, "message": "the secret prompt text"}}, status)
    with pytest.raises(cls) as info:
        run(kind, reply, lambda c: c.health())
    err = info.value
    assert err.status == status
    assert err.code == code
    assert err.message == "the secret prompt text"
    assert "secret" not in str(err)


def test_rate_limit_carries_retry_after(kind):
    reply = json_reply(
        {"error": {"code": "rate_limited", "message": "slow"}}, 429, {"retry-after": "30"}
    )
    with pytest.raises(bfm.RateLimitedError) as info:
        run(
            kind,
            reply,
            lambda c: c.ingest.send(bfm.IngestItem(source="a", kind="event", payload={})),
        )
    assert info.value.retry_after == 30.0


def test_unstructured_failures_still_raise_the_base_family(kind):
    with pytest.raises(bfm.InternalError):
        run(kind, httpx.Response(502, text="<html>bad gateway</html>"), lambda c: c.health())
    with pytest.raises(bfm.BfmError) as info:
        run(kind, httpx.Response(418, text="teapot"), lambda c: c.health())
    assert type(info.value) is bfm.BfmError


def test_a_response_that_does_not_match_raises_decode_error(kind):
    with pytest.raises(bfm.DecodeError):
        run(kind, json_reply({"unexpected": True}), lambda c: c.recalls.run("p"))
    with pytest.raises(bfm.DecodeError):
        run(kind, httpx.Response(200, text="not json"), lambda c: c.health())


def test_redirects_are_not_followed(kind):
    reply = httpx.Response(302, headers={"location": "http://elsewhere.test/"})
    with pytest.raises(bfm.BfmError) as info:
        result, seen = run(kind, reply, lambda c: c.health())
    assert info.value.status == 302


def test_transport_failures_say_whether_the_request_left(kind):
    def refuse(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("refused", request=request)

    with pytest.raises(bfm.TransportError) as info:
        run(kind, refuse, lambda c: c.health())
    assert info.value.request_sent is False

    def drop(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadError("dropped", request=request)

    with pytest.raises(bfm.TransportError) as info:
        run(kind, drop, lambda c: c.health())
    assert info.value.request_sent is True


def test_an_httpx_timeout_becomes_a_client_timeout(kind):
    def slow(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("slow", request=request)

    with pytest.raises(bfm.BfmTimeoutError):
        run(kind, slow, lambda c: c.health())


@pytest.mark.parametrize(
    "bad",
    [
        {"base_url": "ftp://bfm.test"},
        {"base_url": "bfm.test"},
        {"base_url": "http://bfm.test", "timeout": 0},
        {"base_url": "http://bfm.test", "bearer": ""},
    ],
)
def test_invalid_configuration_is_rejected_at_construction(bad):
    for factory in (bfm.Client, bfm.AsyncClient):
        with pytest.raises(bfm.ConfigError):
            factory(**bad)
