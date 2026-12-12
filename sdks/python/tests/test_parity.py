from __future__ import annotations

import inspect
from typing import Any

from hypothesis import given
from hypothesis import strategies as st

import superaligned
from superaligned._requests import RecallRequest, body

TOP_VERBS = (
    "health",
    "recall",
    "remember",
    "search",
    "get",
    "get_edge",
    "list",
    "list_edges",
    "update",
    "correct",
    "retract",
    "forget",
    "link",
    "neighbors",
    "create_entity",
    "close_entity",
    "batch",
)


def public_methods(client: Any) -> dict[str, Any]:
    out: dict[str, Any] = {name: getattr(client, name) for name in TOP_VERBS}
    for name in dir(client.graphs):
        if not name.startswith("_"):
            out[f"graphs.{name}"] = getattr(client.graphs, name)
    return out


def shape(method: Any) -> tuple[list[tuple[str, str, str]], str]:
    sig = inspect.signature(method)
    params = [(p.name, p.kind.name, repr(p.default)) for p in sig.parameters.values()]
    return params, str(sig.return_annotation)


def test_the_sync_and_async_clients_expose_the_same_methods():
    sync = superaligned.Client("http://superaligned.test")
    asynchronous = superaligned.AsyncClient("http://superaligned.test")
    left, right = public_methods(sync), public_methods(asynchronous)
    assert left.keys() == right.keys()
    for name in left:
        assert shape(left[name]) == shape(right[name]), name
        assert inspect.iscoroutinefunction(right[name]) is True, name
        assert inspect.iscoroutinefunction(left[name]) is False, name
    sync.close()


@given(
    prompt=st.text(min_size=1),
    limit=st.none() | st.integers(min_value=0, max_value=10_000),
    trace=st.none() | st.booleans(),
    with_memories=st.none() | st.booleans(),
    session_key=st.none() | st.text(min_size=1),
    min_relevance=st.none() | st.floats(min_value=0.0, max_value=1.0, allow_nan=False),
    include_archived=st.none() | st.booleans(),
    include_candidates=st.none() | st.booleans(),
    strict_workspace=st.none() | st.booleans(),
    principal=st.none() | st.text(min_size=1),
)
def test_recall_bodies_round_trip_and_leave_unset_fields_out(
    prompt,
    limit,
    trace,
    with_memories,
    session_key,
    min_relevance,
    include_archived,
    include_candidates,
    strict_workspace,
    principal,
):
    model = body(
        RecallRequest,
        prompt=prompt,
        limit=limit,
        trace=trace,
        with_memories=with_memories,
        session_key=session_key,
        min_relevance=min_relevance,
        include_archived=include_archived,
        include_candidates=include_candidates,
        strict_workspace=strict_workspace,
        principal=principal,
    )
    wire = model.model_dump(by_alias=True, exclude_none=True)
    assert wire["prompt"] == prompt
    assert set(wire) <= {
        "prompt",
        "limit",
        "trace",
        "withMemories",
        "sessionKey",
        "minRelevance",
        "includeArchived",
        "includeCandidates",
        "strictWorkspace",
        "principal",
    }
    assert ("limit" in wire) is (limit is not None)
    assert ("minRelevance" in wire) is (min_relevance is not None)
    assert ("includeArchived" in wire) is (include_archived is not None)
    assert ("includeCandidates" in wire) is (include_candidates is not None)
    assert ("strictWorkspace" in wire) is (strict_workspace is not None)
    assert ("principal" in wire) is (principal is not None)
    assert RecallRequest.model_validate(wire) == model
