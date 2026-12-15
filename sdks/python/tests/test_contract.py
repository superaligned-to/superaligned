from __future__ import annotations

import inspect
import json
import re

import jsonschema
import pytest
from tests.conftest import ROOT
from tests.harness import json_reply, run

import superaligned

OPERATIONS: dict[str, str] = {
    "health": "health",
    "recall": "recalls.run",
    "graphs.list": "graphs.list",
    "graphs.create": "graphs.create",
    "graphs.get": "graphs.get",
    "graphs.delete": "graphs.delete",
    "graphs.stats": "graphs.stats",
    "graphs.gc": "graphs.gc",
    "graphs.list_nodes": "graphs.nodes.list",
    "graphs.get_node": "graphs.nodes.get",
    "graphs.erase_node": "graphs.nodes.erase",
    "graphs.list_edges": "graphs.edges.list",
    "graphs.get_edge": "graphs.edges.get",
    "graphs.apply": "graphs.apply",
    "graphs.search_lexical": "graphs.search.lexical",
    "graphs.query": "graphs.query",
    "graphs.export_ontology": "graphs.ontology.export",
    "graphs.bind_ontology": "graphs.ontology.bind",
    "graphs.import_ontology": "graphs.ontology.import",
    "graphs.traverse": "graphs.traverse",
    "graphs.recall": "graphs.recall",
    "graphs.emit_event": "graphs.events.emit",
    "graphs.list_events": "graphs.events.list",
}

CALLS = {
    "health": lambda c: c.health(),
    "recall": lambda c: c.recall("p", trace=True, with_memories=True),
    "graphs.list": lambda c: c.graphs.list(),
    "graphs.create": lambda c: c.graphs.create("team"),
    "graphs.get": lambda c: c.graphs.get("team"),
    "graphs.delete": lambda c: c.graphs.delete("team"),
    "graphs.stats": lambda c: c.graphs.stats("team"),
    "graphs.gc": lambda c: c.graphs.gc("team", dry_run=True),
    "graphs.list_nodes": lambda c: c.graphs.list_nodes("team", limit=10),
    "graphs.get_node": lambda c: c.graphs.get_node("team", "n1"),
    "graphs.erase_node": lambda c: c.graphs.erase_node("team", "n1"),
    "graphs.list_edges": lambda c: c.graphs.list_edges("team", limit=10),
    "graphs.get_edge": lambda c: c.graphs.get_edge("team", "e1"),
    "graphs.apply": lambda c: c.graphs.apply(
        "team", [{"op": "upsert_node", "type": "person", "id": "n1"}]
    ),
    "graphs.search_lexical": lambda c: c.graphs.search_lexical("team", "alice", limit=5),
    "graphs.query": lambda c: c.graphs.query("team", node_type="person", limit=5),
    "graphs.export_ontology": lambda c: c.graphs.export_ontology("team"),
    "graphs.bind_ontology": lambda c: c.graphs.bind_ontology(
        "team", superaligned.GraphOntologyRef(graph="onto_team", revision=2)
    ),
    "graphs.import_ontology": lambda c: c.graphs.import_ontology(
        "team", superaligned.OntologyDocument(node_types=[{"name": "person"}])
    ),
    "graphs.traverse": lambda c: c.graphs.traverse("team", ["n1"], max_hops=2),
    "graphs.recall": lambda c: c.graphs.recall("team", "p", trace=True, with_memories=True),
    "graphs.emit_event": lambda c: c.graphs.emit_event(
        "team", "playbook.succeeded", targets=["n1"], agent="codex"
    ),
    "graphs.list_events": lambda c: c.graphs.list_events(
        "team", after=0, kind=["playbook.succeeded"], limit=10
    ),
}

MODELS = {
    "health": superaligned.Health,
    "recall": superaligned.RecallResult,
    "graphs.list": superaligned.GraphList,
    "graphs.create": superaligned.GraphInfo,
    "graphs.get": superaligned.GraphInfo,
    "graphs.delete": superaligned.GraphDeleted,
    "graphs.stats": superaligned.GraphStats,
    "graphs.gc": superaligned.GraphGcResponse,
    "graphs.list_nodes": superaligned.NodeList,
    "graphs.get_node": superaligned.GraphNodeRecord,
    "graphs.erase_node": superaligned.NodeErased,
    "graphs.list_edges": superaligned.EdgeList,
    "graphs.get_edge": superaligned.GraphEdgeRecord,
    "graphs.apply": superaligned.ApplyBatchResponse,
    "graphs.search_lexical": superaligned.GraphSearchResponse,
    "graphs.query": superaligned.NodeList,
    "graphs.export_ontology": superaligned.OntologyDocument,
    "graphs.bind_ontology": superaligned.GraphInfo,
    "graphs.import_ontology": superaligned.OntologyImportOutcome,
    "graphs.traverse": superaligned.GraphTraverseResponse,
    "graphs.recall": superaligned.RecallResult,
    "graphs.emit_event": superaligned.EmitEventResponse,
    "graphs.list_events": superaligned.ListEventsResponse,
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


def test_every_public_method_maps_to_an_operation_and_back(openapi):
    ops = operations(openapi)
    assert set(OPERATIONS.values()) <= set(ops)
    graph_ops = {op_id for op_id, (_, path, _) in ops.items() if path.startswith("/v1/graphs")}
    assert graph_ops <= set(OPERATIONS.values())

    client = superaligned.Client("http://superaligned.test")
    found = {"health", "recall"}
    for name in dir(client.graphs):
        if not name.startswith("_"):
            found.add(f"graphs.{name}")
    client.close()
    assert found == set(OPERATIONS)
    assert set(CALLS) == set(OPERATIONS)


GRAPH_INFO = {"name": "team", "ontology": {"mode": "metamodel"}, "revision": 1}
NODE_REC = {"id": "n1", "type": "person", "properties": {}}
EDGE_REC = {"id": "e1", "type": "knows", "from": "n1", "to": "n2", "properties": {}}

REPLIES = {
    "health": {"ok": True},
    "recall": {
        "context": "c",
        "truncated": False,
        "includedMemories": [],
        "omitted": [],
        "settings": {},
    },
    "graphs.list": {"graphs": [GRAPH_INFO]},
    "graphs.create": GRAPH_INFO,
    "graphs.get": GRAPH_INFO,
    "graphs.delete": {"name": "team", "deleted": True},
    "graphs.stats": {
        "graph": "team",
        "revision": 1,
        "ontology": {"mode": "metamodel"},
        "nodes": 3,
        "edges": 1,
        "untyped_nodes": 0,
        "node_types": {"person": 3},
        "edge_types": {"knows": 1},
    },
    "graphs.gc": {
        "graph": "team",
        "dry_run": True,
        "revision": 1,
        "orphan_turns_pruned": 2,
        "co_occurs_edges_removed": 5,
        "duplicate_nodes_merged": 1,
        "prefixed_nodes_normalized": 0,
        "edges_rewired": 1,
        "edges_deduplicated": 0,
        "memories_promoted": 0,
        "empty_memories_closed": 0,
    },
    "graphs.list_nodes": {"graph": "team", "revision": 1, "nodes": [NODE_REC]},
    "graphs.get_node": NODE_REC,
    "graphs.erase_node": {"id": "n1", "erased": True},
    "graphs.list_edges": {"graph": "team", "revision": 1, "edges": [EDGE_REC]},
    "graphs.get_edge": EDGE_REC,
    "graphs.apply": {"revision": 1, "idempotent_replay": False, "results": []},
    "graphs.search_lexical": {"graph": "team", "revision": 1, "hits": []},
    "graphs.query": {"graph": "team", "revision": 1, "nodes": [NODE_REC]},
    "graphs.export_ontology": {"name": "team", "node_types": [], "edge_types": []},
    "graphs.bind_ontology": GRAPH_INFO,
    "graphs.import_ontology": {"graph": "team", "revision": 1, "node_types": 1, "edge_types": 0},
    "graphs.traverse": {
        "graph": "team",
        "revision": 1,
        "as_of": "2026-11-27T00:00:00Z",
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
    },
    "graphs.recall": {
        "context": "c",
        "truncated": False,
        "includedMemories": [],
        "omitted": [],
        "settings": {},
    },
    "graphs.emit_event": {
        "event": {
            "id": 1,
            "at": "2026-12-15T12:00:00Z",
            "kind": "playbook.succeeded",
            "actor": "local",
            "targets": ["n1"],
            "payload": {},
        },
        "updatedNodes": ["n1"],
    },
    "graphs.list_events": {
        "graph": "team",
        "events": [
            {
                "id": 1,
                "at": "2026-12-15T12:00:00Z",
                "kind": "playbook.succeeded",
                "actor": "local",
                "targets": ["n1"],
                "payload": {},
            }
        ],
        "nextCursor": 1,
    },
}


@pytest.mark.parametrize("name", sorted(OPERATIONS))
def test_each_method_sends_what_the_document_describes(openapi, name):
    method, template, op = operations(openapi)[OPERATIONS[name]]
    status = {"graphs.create": 201}.get(name, 200)
    _, seen = run("sync", json_reply(REPLIES[name], status), CALLS[name])

    request = seen.last
    assert request.method == method
    assert template_matches(template, request.url.path)

    declared = {p["name"] for p in op.get("parameters", []) if "name" in p}
    assert set(request.url.params) <= declared

    if "requestBody" in op:
        schema = op["requestBody"]["content"]["application/json"]["schema"]
        validator(openapi, schema).validate(json.loads(request.content))


def operations_with_examples() -> list[str]:
    doc = json.loads((ROOT / "contracts" / "openapi.json").read_text())
    ops = operations(doc)
    selected: list[str] = []
    for name in sorted(MODELS):
        _, _, op = ops[OPERATIONS[name]]
        resp_key = next((k for k in ("202", "201", "200") if k in op["responses"]), "200")
        has_resp = "example" in op["responses"][resp_key]["content"]["application/json"]
        has_req = (
            "requestBody" in op and "example" in op["requestBody"]["content"]["application/json"]
        )
        if has_resp or has_req:
            selected.append(name)
    assert selected
    return selected


@pytest.mark.parametrize("name", operations_with_examples())
def test_documented_examples_validate_and_decode(openapi, name):
    _, _, op = operations(openapi)[OPERATIONS[name]]
    resp_key = next((k for k in ("202", "201", "200") if k in op["responses"]), "200")
    content = op["responses"][resp_key]["content"]["application/json"]
    validated = 0
    if "example" in content:
        validator(openapi, content["schema"]).validate(content["example"])
        MODELS[name].model_validate(content["example"])
        validated += 1
    if "requestBody" in op:
        body = op["requestBody"]["content"]["application/json"]
        if "example" in body:
            validator(openapi, body["schema"]).validate(body["example"])
            validated += 1
    assert validated > 0


def test_the_error_envelope_codes_are_all_handled(openapi):
    codes = openapi["components"]["schemas"]["Error"]["properties"]["error"]["properties"]["code"][
        "enum"
    ]
    for code in codes:
        status = {"cursor_invalid": 400}.get(code, 500)
        reply = json_reply({"error": {"code": code, "message": "m"}}, status)
        with pytest.raises(superaligned.SuperalignedError) as info:
            run("sync", reply, lambda c: c.health())
        assert info.value.code == code
        assert type(info.value) is not superaligned.SuperalignedError


def test_recalled_memory_decodes_minimal_and_enriched_fields():
    minimal = superaligned.RecalledMemory.model_validate({"id": "m1", "content": "hi"})
    assert minimal.id == "m1"
    assert minimal.category is None
    assert minimal.entity_ref is None
    assert minimal.workspace is None
    assert minimal.relations == []

    enriched = superaligned.RecalledMemory.model_validate(
        {
            "id": "m2",
            "content": "uses postgres",
            "category": "decision",
            "entityRef": "repository:backend",
            "workspace": "chat:ops",
            "relations": [{"edge": "depends_on", "target": "m1", "targetLabel": "storage layer"}],
        }
    )
    assert enriched.category == "decision"
    assert enriched.entity_ref == "repository:backend"
    assert enriched.workspace == "chat:ops"
    assert enriched.relations == [
        superaligned.RecalledRelation(edge="depends_on", target="m1", target_label="storage layer")
    ]


def test_recalled_playbook_decodes_active_and_stale_fields():
    pb = superaligned.RecalledPlaybook.model_validate(
        {
            "id": "pb-1",
            "nodeType": "playbook",
            "name": "Deploy Prod",
            "lifecycle": "stale",
            "staleReason": "Dependency changed",
            "context": "[PLAYBOOK: Deploy Prod | STALE]",
        }
    )
    assert pb.id == "pb-1"
    assert pb.node_type == "playbook"
    assert pb.name == "Deploy Prod"
    assert pb.lifecycle == "stale"
    assert pb.stale_reason == "Dependency changed"
    assert pb.context == "[PLAYBOOK: Deploy Prod | STALE]"


def test_recall_request_covers_all_openapi_properties(openapi):
    props = openapi["components"]["schemas"]["RecallRequest"]["properties"]
    expected_snake = {re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", key).lower() for key in props}
    client = superaligned.Client("http://superaligned.test")
    try:
        recalls_params = set(inspect.signature(client.recall).parameters)
        graphs_params = set(inspect.signature(client.graphs.recall).parameters)
    finally:
        client.close()
    assert expected_snake <= recalls_params
    assert expected_snake <= graphs_params
