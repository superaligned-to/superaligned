from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from tests.harness import json_reply, run

import superaligned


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
    client = superaligned.Client("http://superaligned.test", bearer="s3cret")
    assert "s3cret" not in repr(client)
    client.close()


RECALL_REPLY = {
    "context": "## Relevant memories\n\n- Use PostgreSQL.",
    "truncated": False,
    "includedMemories": [{"id": "mem-1"}],
    "omitted": [],
    "telemetry": {
        "tokensInjected": 12,
        "filteredByThreshold": 1,
        "filteredByWorkspace": 2,
        "filteredByArchived": 0,
        "filteredByBudget": 0,
    },
    "settings": {"budgetTokens": 4000, "minRelevance": 0.42, "strictWorkspace": True},
    "memories": [{"id": "mem-1", "content": "Use PostgreSQL."}],
    "trace": {"lexical": [{"id": "mem-1", "score": 0.9}]},
}


def test_recall_sends_the_prompt_and_decodes_the_context(kind):
    result, seen = run(
        kind,
        json_reply(RECALL_REPLY),
        lambda c: c.recall(
            "Which database?",
            trace=True,
            with_memories=True,
            limit=3,
            min_relevance=0.35,
            include_archived=True,
            include_candidates=True,
            strict_workspace=False,
            principal="entity:person:alice",
        ),
    )
    assert seen.last.method == "POST"
    assert seen.last.url.path == "/v1/recalls"
    assert body_of(seen.last) == {
        "prompt": "Which database?",
        "trace": True,
        "withMemories": True,
        "limit": 3,
        "minRelevance": 0.35,
        "includeArchived": True,
        "includeCandidates": True,
        "strictWorkspace": False,
        "principal": "entity:person:alice",
    }
    assert result.context.startswith("## Relevant memories")
    assert [m.id for m in result.included_memories] == ["mem-1"]
    assert result.memories[0].content == "Use PostgreSQL."
    assert result.trace.lexical[0].score == 0.9
    assert result.settings.budget_tokens == 4000
    assert result.settings.min_relevance == 0.42
    assert result.settings.strict_workspace is True
    assert result.telemetry == superaligned.RecallTelemetry(
        tokens_injected=12,
        filtered_by_threshold=1,
        filtered_by_workspace=2,
        filtered_by_archived=0,
        filtered_by_budget=0,
    )


def test_invalid_arguments_fail_before_anything_is_sent(kind):
    with pytest.raises(superaligned.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.recall("p", limit=-1))
    with pytest.raises(superaligned.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.graphs.apply("default", []))
    with pytest.raises(superaligned.InvalidRequestError):
        run(
            kind,
            json_reply({}),
            lambda c: c.remember("x", if_absent=True, supersede_by_key=True),
        )


def test_a_request_over_the_size_limit_is_refused_before_sending(kind):
    seen_requests: list[object] = []

    def call(client):
        return client.recall("x" * 1_000_001)

    with pytest.raises(superaligned.TooLargeError) as info:
        run(kind, lambda request: seen_requests.append(request) or httpx.Response(200), call)
    assert info.value.request_sent is False
    assert seen_requests == []


@pytest.mark.parametrize(
    ("status", "code", "cls"),
    [
        (400, "invalid_request", superaligned.InvalidRequestError),
        (400, "cursor_invalid", superaligned.CursorInvalidError),
        (401, "unauthenticated", superaligned.UnauthenticatedError),
        (403, "forbidden", superaligned.ForbiddenError),
        (404, "not_found", superaligned.NotFoundError),
        (409, "conflict", superaligned.ConflictError),
        (413, "too_large", superaligned.TooLargeError),
        (429, "rate_limited", superaligned.RateLimitedError),
        (503, "unavailable", superaligned.UnavailableError),
        (500, "internal", superaligned.InternalError),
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
    with pytest.raises(superaligned.RateLimitedError) as info:
        run(kind, reply, lambda c: c.recall("p"))
    assert info.value.retry_after == 30.0


def test_unstructured_failures_still_raise_the_base_family(kind):
    with pytest.raises(superaligned.InternalError):
        run(kind, httpx.Response(502, text="<html>bad gateway</html>"), lambda c: c.health())
    with pytest.raises(superaligned.SuperalignedError) as info:
        run(kind, httpx.Response(418, text="teapot"), lambda c: c.health())
    assert type(info.value) is superaligned.SuperalignedError


def test_a_response_that_does_not_match_raises_decode_error(kind):
    with pytest.raises(superaligned.DecodeError):
        run(kind, json_reply({"unexpected": True}), lambda c: c.recall("p"))
    with pytest.raises(superaligned.DecodeError):
        run(kind, httpx.Response(200, text="not json"), lambda c: c.health())


def test_redirects_are_not_followed(kind):
    reply = httpx.Response(302, headers={"location": "http://elsewhere.test/"})
    with pytest.raises(superaligned.SuperalignedError) as info:
        result, seen = run(kind, reply, lambda c: c.health())
    assert info.value.status == 302


def test_transport_failures_say_whether_the_request_left(kind):
    def refuse(request: httpx.Request) -> httpx.Response:
        raise httpx.ConnectError("refused", request=request)

    with pytest.raises(superaligned.TransportError) as info:
        run(kind, refuse, lambda c: c.health())
    assert info.value.request_sent is False

    def drop(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadError("dropped", request=request)

    with pytest.raises(superaligned.TransportError) as info:
        run(kind, drop, lambda c: c.health())
    assert info.value.request_sent is True


def test_an_httpx_timeout_becomes_a_client_timeout(kind):
    def slow(request: httpx.Request) -> httpx.Response:
        raise httpx.ReadTimeout("slow", request=request)

    with pytest.raises(superaligned.SuperalignedTimeoutError):
        run(kind, slow, lambda c: c.health())


@pytest.mark.parametrize(
    "bad",
    [
        {"base_url": "ftp://superaligned.test"},
        {"base_url": "superaligned.test"},
        {"base_url": "http://superaligned.test", "timeout": 0},
        {"base_url": "http://superaligned.test", "bearer": ""},
        {"base_url": "http://superaligned.test", "graph": "  "},
        {"base_url": "http://superaligned.test", "graph": 123},
        {"base_url": "http://superaligned.test", "timeout": -1},
        {"base_url": "http://superaligned.test", "timeout": float("nan")},
        {"base_url": "http://superaligned.test", "timeout": float("inf")},
        {"base_url": "http://superaligned.test", "timeout": True},
        {"base_url": "http://superaligned.test", "timeout": "5"},
        {"base_url": "http://superaligned.test", "timeout": None},
    ],
)
def test_invalid_configuration_is_rejected_at_construction(bad):
    for factory in (superaligned.Client, superaligned.AsyncClient):
        with pytest.raises(superaligned.ConfigError):
            factory(**bad)


@pytest.mark.parametrize("bad", [0, -1, float("nan"), float("inf"), True, "5"])
def test_an_invalid_per_call_timeout_is_refused_before_sending(kind, bad):
    with pytest.raises(superaligned.InvalidRequestError) as info:
        run(kind, json_reply({"ok": True}), lambda c: c.health(timeout=bad))
    assert info.value.request_sent is False


@pytest.mark.parametrize("graph", ["", "  "])
def test_a_blank_per_call_graph_is_refused_before_sending(kind, graph):
    seen_requests: list[object] = []

    def reply(request: httpx.Request) -> httpx.Response:
        seen_requests.append(request)
        return httpx.Response(200)

    for call in (lambda c: c.recall("q", graph=graph), lambda c: c.graphs.stats(graph)):
        with pytest.raises(superaligned.InvalidRequestError) as info:
            run(kind, reply, call)
        assert info.value.request_sent is False
    assert seen_requests == []


@pytest.mark.parametrize("value", ["nan", "inf", "-5", "1e400", "soon"])
def test_an_unusable_retry_after_is_dropped(kind, value):
    reply = json_reply({"error": {"code": "rate_limited"}}, 429, {"retry-after": value})
    with pytest.raises(superaligned.RateLimitedError) as info:
        run(kind, reply, lambda c: c.health())
    assert info.value.retry_after is None


def test_elemental_verbs_and_with_graph_emit_expected_requests(kind):
    apply_ok = {"revision": 2, "idempotent_replay": False, "results": []}
    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.with_graph("work").remember(
            "Use PostgreSQL 18.",
            type="decision",
            about="service:api",
            workspace="backend",
            relations=[{"type": "depends_on", "target": "ent-1"}],
            if_absent=True,
            idempotency_key="k-rem",
        ),
    )
    assert seen.last.url.path == "/v1/graphs/work/apply"
    assert body_of(seen.last) == {
        "idempotency_key": "k-rem",
        "operations": [
            {
                "op": "write",
                "ref_id": "m1",
                "content": "Use PostgreSQL 18.",
                "category": "decision",
                "entity_ref": "service:api",
                "workspace": "backend",
                "condition": "if_absent_by_hash",
            },
            {"op": "add_edge", "type": "depends_on", "from": "m1", "to": "ent-1"},
        ],
    }

    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.correct(
            "mem-old",
            "Use PostgreSQL 18 with replicas.",
            reason="scaled",
        ),
    )
    assert seen.last.url.path == "/v1/graphs/default/apply"
    assert body_of(seen.last)["operations"][0]["supersedes"] == ["mem-old"]
    assert body_of(seen.last)["operations"][1] == {
        "op": "add_edge",
        "type": "corrects",
        "from": "c1",
        "to": "mem-old",
    }

    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.update("mem-1", attrs={"owner": "platform"}, confirm=True),
    )
    assert body_of(seen.last)["operations"] == [
        {"op": "update_attributes", "target_id": "mem-1", "patch": {"owner": "platform"}},
        {"op": "update_lifecycle", "target_id": "mem-1", "confirm": True},
    ]

    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.retract("mem-1", cause="direct", reason="outdated"),
    )
    assert body_of(seen.last)["operations"] == [
        {"op": "retract", "target_id": "mem-1", "cause": "direct", "reason": "outdated"}
    ]

    _, seen = run(kind, json_reply({"id": "mem-1", "erased": True}), lambda c: c.forget("mem-1"))
    assert seen.last.method == "DELETE"
    assert seen.last.url.path == "/v1/graphs/default/nodes/mem-1"

    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.link("mem-1", "supports", "mem-2"),
    )
    assert body_of(seen.last)["operations"] == [
        {"op": "add_edge", "type": "supports", "from": "mem-1", "to": "mem-2"}
    ]

    _, seen = run(
        kind,
        json_reply(apply_ok),
        lambda c: c.create_entity("service", "billing-api", attrs={"owner": "platform"}),
    )
    assert body_of(seen.last)["operations"] == [
        {
            "op": "add_node",
            "ref_id": "e1",
            "type": "service",
            "properties": {"owner": "platform", "name": "billing-api"},
        }
    ]

    _, seen = run(kind, json_reply(apply_ok), lambda c: c.close_entity("ent-1"))
    assert body_of(seen.last)["operations"] == [{"op": "close_node", "id": "ent-1"}]

    _, seen = run(
        kind,
        json_reply({"graph": "default", "revision": 2, "hits": []}),
        lambda c: c.search("PostgreSQL", limit=5),
    )
    assert seen.last.url.path == "/v1/graphs/default/search/lexical"

    _, seen = run(
        kind,
        json_reply({"graph": "default", "revision": 2, "nodes": []}),
        lambda c: c.list(about="service:api", workspace="backend", limit=5),
    )
    assert seen.last.url.path == "/v1/graphs/default/query"
    assert body_of(seen.last)["where"] == {"entityRef": "service:api", "workspace": "backend"}

    _, seen = run(
        kind,
        json_reply(
            {
                "graph": "default",
                "revision": 2,
                "as_of": "2026-12-10T00:00:00Z",
                "hits": [],
                "telemetry": {
                    "deepest_hop": 0,
                    "exhausted": True,
                    "nodes_visited": 1,
                    "edges_walked": 0,
                    "skipped_by_max_nodes": 0,
                    "capped_by_max_nodes": 0,
                    "stopped_by_max_edges": False,
                    "culled_by_score": [],
                    "evicted_by_beam": [],
                },
            }
        ),
        lambda c: c.neighbors("mem-1", max_hops=2),
    )
    assert seen.last.url.path == "/v1/graphs/default/traverse"
    assert body_of(seen.last) == {"seeds": ["mem-1"], "max_hops": 2}
