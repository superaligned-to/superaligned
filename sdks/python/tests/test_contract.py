# pyright: basic
from __future__ import annotations

import hashlib
import json
import re

import jsonschema
import pytest
from tests.conftest import ROOT
from tests.harness import json_reply, run

import bfm

OPERATIONS: dict[str, str] = {
    "health": "health",
    "memories.write": "memories.write",
    "memories.list": "memories.list",
    "memories.search": "memories.list",
    "memories.get": "memories.get",
    "memories.update": "memories.update",
    "memories.link": "memories.link",
    "memories.forget": "memories.forget",
    "recalls.run": "recalls.run",
    "recalls.list": "recalls.list",
    "recalls.feedback": "recalls.feedback",
    "turns.send": "turns.send",
    "ingest.send": "ingest.send",
}

CALLS = {
    "health": lambda c: c.health(),
    "memories.write": lambda c: c.memories.write("x", "fact"),
    "memories.list": lambda c: c.memories.list(limit=1),
    "memories.search": lambda c: c.memories.search("x", limit=1),
    "memories.get": lambda c: c.memories.get("mem-1"),
    "memories.update": lambda c: c.memories.update("mem-1", {"owner": "platform", "draft": None}),
    "memories.link": lambda c: c.memories.link(
        "mem-1", [bfm.MemoryLink(kind="supports", target_id="mem-c54d686ee84cb4196aa70fc8")]
    ),
    "memories.forget": lambda c: c.memories.forget("mem-1"),
    "recalls.run": lambda c: c.recalls.run("p", trace=True, with_memories=True),
    "recalls.list": lambda c: c.recalls.list(limit=1, summary=True),
    "recalls.feedback": lambda c: c.recalls.feedback(["mem-1"], "used"),
    "turns.send": lambda c: c.turns.send("s", "user", "hi"),
    "ingest.send": lambda c: c.ingest.send(bfm.IngestItem(source="s", kind="event", payload={})),
}

MODELS = {
    "health": bfm.Health,
    "memories.write": bfm.MemoryWritten,
    "memories.get": bfm.MemoryFile,
    "memories.update": bfm.MemoryFile,
    "memories.link": bfm.MemoryFile,
    "memories.forget": bfm.MemoryForgotten,
    "recalls.run": bfm.RecallResult,
    "recalls.feedback": bfm.RecallFeedbackResult,
    "turns.send": bfm.TurnResult,
    "ingest.send": bfm.IngestResult,
}


def operations(doc):
    out = {}
    for path, item in doc["paths"].items():
        for method, op in item.items():
            if isinstance(op, dict) and "operationId" in op:
                out[op["operationId"]] = (method.upper(), path, op)
    return out


def validator(doc, schema):
    wrapped = (
        {"$ref": schema["$ref"], "components": doc["components"]}
        if "$ref" in schema
        else {**schema, "components": doc["components"]}
    )
    return jsonschema.Draft202012Validator(wrapped)


def template_matches(template: str, path: str) -> bool:
    pattern = re.sub(
        r"\{[^}]+\}", r"[^/]+", re.escape(template).replace(r"\{", "{").replace(r"\}", "}")
    )
    return re.fullmatch(pattern, path) is not None


def test_the_pinned_contract_matches_its_recorded_hash():
    pin = json.loads((ROOT / "contracts" / "bfm.json").read_text())
    digest = hashlib.sha256((ROOT / "contracts" / "openapi.json").read_bytes()).hexdigest()
    assert digest == pin["sha256"]


def test_every_public_method_maps_to_an_operation_and_back(openapi):
    ops = operations(openapi)
    assert set(OPERATIONS.values()) <= set(ops)

    client = bfm.Client("http://bfm.test")
    found = {"health"}
    for group in ("memories", "recalls", "turns", "ingest"):
        for name in dir(getattr(client, group)):
            if not name.startswith("_") and name != "iter":
                found.add(f"{group}.{name}")
    client.close()
    assert found == set(OPERATIONS)
    assert set(CALLS) == set(OPERATIONS)


PAGE = {"items": [], "nextCursor": None}

REPLIES = {
    "health": {"ok": True},
    "memories.write": {"id": "mem-1", "duplicate": False},
    "memories.list": PAGE,
    "memories.search": {"items": [], "total": 0, "limit": 1, "nextCursor": None},
    "memories.get": {"frontmatter": {}, "content": "x"},
    "memories.update": {"frontmatter": {}, "content": "x"},
    "memories.link": {"frontmatter": {}, "content": "x"},
    "memories.forget": {"forgotten": True},
    "recalls.run": {
        "context": "c",
        "truncated": False,
        "includedMemories": [],
        "omitted": [],
        "degraded": False,
        "settings": {},
    },
    "recalls.list": PAGE,
    "recalls.feedback": {"accepted": [], "dropped": []},
    "turns.send": {"extracted": 0},
    "ingest.send": {
        "results": [],
        "accepted": 0,
        "duplicate": 0,
        "rejected": 0,
        "depth": 0,
        "credit": 1,
    },
}


@pytest.mark.parametrize("name", sorted(OPERATIONS))
def test_each_method_sends_what_the_document_describes(openapi, name):
    method, template, op = operations(openapi)[OPERATIONS[name]]
    status = 202 if name == "ingest.send" else 200
    _, seen = run("sync", json_reply(REPLIES[name], status), CALLS[name])

    request = seen.last
    assert request.method == method
    assert template_matches(template, request.url.path)

    declared = {p["name"] for p in op.get("parameters", []) if "name" in p}
    assert set(request.url.params) <= declared

    if "requestBody" in op:
        schema = op["requestBody"]["content"]["application/json"]["schema"]
        validator(openapi, schema).validate(json.loads(request.content))


@pytest.mark.parametrize("name", sorted(MODELS))
def test_documented_examples_validate_and_decode(openapi, name):
    method, _, op = operations(openapi)[OPERATIONS[name]]
    content = op["responses"]["202" if name == "ingest.send" else "200"]["content"][
        "application/json"
    ]
    if "example" in content:
        validator(openapi, content["schema"]).validate(content["example"])
        MODELS[name].model_validate(content["example"])
    if "requestBody" in op:
        body = op["requestBody"]["content"]["application/json"]
        if "example" in body:
            validator(openapi, body["schema"]).validate(body["example"])


def test_the_error_envelope_codes_are_all_handled(openapi):
    codes = openapi["components"]["schemas"]["Error"]["properties"]["error"]["properties"]["code"][
        "enum"
    ]
    for code in codes:
        status = {"cursor_invalid": 400}.get(code, 500)
        reply = json_reply({"error": {"code": code, "message": "m"}}, status)
        with pytest.raises(bfm.BfmError) as info:
            run("sync", reply, lambda c: c.health())
        assert info.value.code == code
        assert type(info.value) is not bfm.BfmError
