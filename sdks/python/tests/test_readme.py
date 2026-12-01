# pyright: basic
from __future__ import annotations

import re
import runpy

import httpx
import pytest
from tests.conftest import ROOT

import superaligned

README = (ROOT / "README.md").read_text()
FENCES = re.findall(r"```python\n(.*?)```", README, flags=re.S)

RECALL = {
    "context": "## Relevant memories\n\n- Use PostgreSQL for the project datastore.",
    "truncated": False,
    "includedMemories": [{"id": "mem-1"}],
    "omitted": [],
    "settings": {},
    "memories": [{"id": "mem-1", "content": "Use PostgreSQL for the project datastore."}],
}


def server(request: httpx.Request) -> httpx.Response:
    route = (request.method, request.url.path)
    if route == ("POST", "/v1/graphs/default/apply"):
        written = {"type": "written", "id": "mem-1", "superseded_ids": []}
        reply = {"revision": 1, "idempotent_replay": False, "results": [written]}
        return httpx.Response(200, json=reply)
    if route == ("POST", "/v1/recalls"):
        return httpx.Response(200, json=RECALL)
    if request.url.path.startswith("/v1/graphs/default/nodes/"):
        error = {"error": {"code": "not_found", "message": "no such node"}}
        return httpx.Response(404, json=error)
    return httpx.Response(500)


@pytest.fixture
def mocked(monkeypatch):
    mock = httpx.MockTransport(server)
    for name in ("Client", "AsyncClient"):
        original = getattr(superaligned, name)

        def build(*args, _original=original, **kwargs):
            return _original(*args, httpx_transport=mock, **kwargs)

        monkeypatch.setattr(superaligned, name, build)


def test_the_recall_fences_are_the_example_files():
    assert FENCES[0] == (ROOT / "examples" / "recall.py").read_text()
    assert FENCES[1] == (ROOT / "examples" / "recall_async.py").read_text()


@pytest.mark.parametrize("index", range(len(FENCES)))
def test_every_readme_python_block_runs(mocked, tmp_path, capsys, index):
    script = tmp_path / f"block{index}.py"
    script.write_text(FENCES[index])
    runpy.run_path(str(script), run_name="__main__")
    out = capsys.readouterr().out
    assert out.strip()
