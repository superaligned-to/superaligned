# pyright: basic
from __future__ import annotations

import inspect
import subprocess
import sys
from typing import Any

from hypothesis import given
from hypothesis import strategies as st
from tests.conftest import ROOT

import bfm
from bfm._requests import RecallRequest, body

GROUPS = ("namespaces", "memories", "recalls", "turns", "ingest")


def public_methods(client: Any) -> dict[str, Any]:
    out: dict[str, Any] = {"health": client.health}
    for group in GROUPS:
        target = getattr(client, group)
        for name in dir(target):
            if not name.startswith("_"):
                out[f"{group}.{name}"] = getattr(target, name)
    return out


def shape(method: Any) -> tuple[list[tuple[str, str, str]], str]:
    sig = inspect.signature(method)
    params = [(p.name, p.kind.name, repr(p.default)) for p in sig.parameters.values()]
    return params, str(sig.return_annotation).replace("AsyncIterator", "Iterator")


def test_the_sync_and_async_clients_expose_the_same_methods():
    sync = bfm.Client("http://bfm.test")
    asynchronous = bfm.AsyncClient("http://bfm.test")
    left, right = public_methods(sync), public_methods(asynchronous)
    assert left.keys() == right.keys()
    for name in left:
        assert shape(left[name]) == shape(right[name]), name
        is_stream = name.endswith(".iter")
        assert inspect.iscoroutinefunction(right[name]) is (not is_stream), name
        assert inspect.iscoroutinefunction(left[name]) is False, name
        assert inspect.isasyncgenfunction(right[name]) is is_stream, name
        assert inspect.isgeneratorfunction(left[name]) is is_stream, name
    sync.close()


def test_the_generated_sync_modules_are_up_to_date():
    done = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "unasync.py"), "--check"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr


@given(
    prompt=st.text(min_size=1),
    limit=st.none() | st.integers(min_value=0, max_value=10_000),
    trace=st.none() | st.booleans(),
    with_memories=st.none() | st.booleans(),
    session_key=st.none() | st.text(min_size=1),
)
def test_recall_bodies_round_trip_and_leave_unset_fields_out(
    prompt, limit, trace, with_memories, session_key
):
    model = body(
        RecallRequest,
        prompt=prompt,
        limit=limit,
        trace=trace,
        with_memories=with_memories,
        session_key=session_key,
    )
    wire = model.model_dump(by_alias=True, exclude_none=True)
    assert wire["prompt"] == prompt
    assert set(wire) <= {"prompt", "limit", "trace", "withMemories", "sessionKey"}
    assert ("limit" in wire) is (limit is not None)
    assert RecallRequest.model_validate(wire) == model
