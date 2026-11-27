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
    "graphs.list": "graphs.list",
    "graphs.create": "graphs.create",
    "graphs.get": "graphs.get",
    "graphs.delete": "graphs.delete",
    "graphs.list_nodes": "graphs.nodes.list",
    "graphs.get_node": "graphs.nodes.get",
    "graphs.erase_node": "graphs.nodes.erase",
    "graphs.list_edges": "graphs.edges.list",
    "graphs.get_edge": "graphs.edges.get",
    "graphs.mutate": "graphs.mutate",
    "graphs.put_vector": "graphs.nodes.putVector",
    "graphs.search_vectors": "graphs.vectors.search",
    "graphs.search_lexical": "graphs.search.lexical",
    "graphs.search_hybrid": "graphs.search.hybrid",
    "graphs.query": "graphs.query",
    "graphs.export_ontology": "graphs.ontology.export",
    "graphs.import_ontology": "graphs.ontology.import",
    "graphs.list_projections": "graphs.projections.list",
    "graphs.put_projection": "graphs.projections.put",
    "graphs.get_projection": "graphs.projections.get",
    "graphs.delete_projection": "graphs.projections.delete",
    "graphs.projection_versions": "graphs.projections.versions",
    "graphs.resolve_projection": "graphs.projections.resolve",
    "graphs.list_aliases": "graphs.aliases.list",
    "graphs.commit_aliases": "graphs.aliases.commit",
    "graphs.record_source_turn": "graphs.sourceTurns.record",
    "graphs.list_source_turns": "graphs.sourceTurns.list",
    "graphs.get_source_turn": "graphs.sourceTurns.get",
    "graphs.bump_recurrence": "graphs.nodes.bumpRecurrence",
    "graphs.correction_candidates": "graphs.corrections.candidates",
    "graphs.extraction_snapshot": "graphs.extraction.snapshot",
    "graphs.traverse": "graphs.traverse",
    "graphs.paths": "graphs.paths",
    "graphs.pagerank": "graphs.pagerank",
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
    "graphs.list": lambda c: c.graphs.list(),
    "graphs.create": lambda c: c.graphs.create("team"),
    "graphs.get": lambda c: c.graphs.get("team"),
    "graphs.delete": lambda c: c.graphs.delete("team"),
    "graphs.list_nodes": lambda c: c.graphs.list_nodes("team", limit=10),
    "graphs.get_node": lambda c: c.graphs.get_node("team", "n1"),
    "graphs.erase_node": lambda c: c.graphs.erase_node("team", "n1"),
    "graphs.list_edges": lambda c: c.graphs.list_edges("team", limit=10),
    "graphs.get_edge": lambda c: c.graphs.get_edge("team", "e1"),
    "graphs.mutate": lambda c: c.graphs.mutate(
        "team", [{"op": "upsert_node", "type": "person", "id": "n1"}]
    ),
    "graphs.put_vector": lambda c: c.graphs.put_vector(
        "team", "n1", bfm.VectorSpace(id="default"), [1.0, 0.0]
    ),
    "graphs.search_vectors": lambda c: c.graphs.search_vectors(
        "team", space="default", vector=[1.0, 0.0], limit=5
    ),
    "graphs.search_lexical": lambda c: c.graphs.search_lexical("team", "alice", limit=5),
    "graphs.search_hybrid": lambda c: c.graphs.search_hybrid("team", "alice", limit=5),
    "graphs.query": lambda c: c.graphs.query("team", node_type="person", limit=5),
    "graphs.export_ontology": lambda c: c.graphs.export_ontology("team"),
    "graphs.import_ontology": lambda c: c.graphs.import_ontology(
        "team", bfm.OntologyDocument(node_types=[{"name": "person"}])
    ),
    "graphs.list_projections": lambda c: c.graphs.list_projections("team"),
    "graphs.put_projection": lambda c: c.graphs.put_projection(
        "team",
        "work",
        bfm.ProjectionDefinitionInput(
            node_types=["person"],
            edge_types={"works_on": 1.0},
            temporal=bfm.ProjectionAnyTemporal(),
        ),
    ),
    "graphs.get_projection": lambda c: c.graphs.get_projection("team", "work"),
    "graphs.delete_projection": lambda c: c.graphs.delete_projection("team", "work"),
    "graphs.projection_versions": lambda c: c.graphs.projection_versions("team", "work"),
    "graphs.resolve_projection": lambda c: c.graphs.resolve_projection("team", "work"),
    "graphs.list_aliases": lambda c: c.graphs.list_aliases("team"),
    "graphs.commit_aliases": lambda c: c.graphs.commit_aliases(
        "team", [bfm.AliasEntryInput(from_ref="e1", to="e2", verdict="same")]
    ),
    "graphs.record_source_turn": lambda c: c.graphs.record_source_turn("team", "s1", "user", "hi"),
    "graphs.list_source_turns": lambda c: c.graphs.list_source_turns("team", session_key="s1"),
    "graphs.get_source_turn": lambda c: c.graphs.get_source_turn("team", "t1"),
    "graphs.bump_recurrence": lambda c: c.graphs.bump_recurrence("team", "m1"),
    "graphs.correction_candidates": lambda c: c.graphs.correction_candidates("team", "alice"),
    "graphs.extraction_snapshot": lambda c: c.graphs.extraction_snapshot("team"),
    "graphs.traverse": lambda c: c.graphs.traverse("team", ["n1"], max_hops=2),
    "graphs.paths": lambda c: c.graphs.paths("team", "n1", "n2", max_hops=4),
    "graphs.pagerank": lambda c: c.graphs.pagerank(
        "team", [bfm.GraphSeedWeighted(id="n1", score=1.0)]
    ),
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
    "graphs.list": bfm.GraphList,
    "graphs.create": bfm.GraphInfo,
    "graphs.get": bfm.GraphInfo,
    "graphs.delete": bfm.GraphDeleted,
    "graphs.list_nodes": bfm.NodeList,
    "graphs.get_node": bfm.GraphNodeRecord,
    "graphs.erase_node": bfm.NodeErased,
    "graphs.list_edges": bfm.EdgeList,
    "graphs.get_edge": bfm.GraphEdgeRecord,
    "graphs.mutate": bfm.MutateBatchResponse,
    "graphs.put_vector": bfm.PutVectorResponse,
    "graphs.search_vectors": bfm.VectorSearchResponse,
    "graphs.search_lexical": bfm.GraphSearchResponse,
    "graphs.search_hybrid": bfm.GraphSearchResponse,
    "graphs.query": bfm.NodeList,
    "graphs.export_ontology": bfm.OntologyDocument,
    "graphs.import_ontology": bfm.OntologyImportOutcome,
    "graphs.list_projections": bfm.ProjectionList,
    "graphs.put_projection": bfm.ProjectionRecord,
    "graphs.get_projection": bfm.ProjectionRecord,
    "graphs.delete_projection": bfm.ProjectionDeleted,
    "graphs.projection_versions": bfm.ProjectionVersions,
    "graphs.resolve_projection": bfm.ResolvedProjection,
    "graphs.list_aliases": bfm.AliasLogResponse,
    "graphs.commit_aliases": bfm.CommitAliasesResponse,
    "graphs.record_source_turn": bfm.RecordSourceTurnResponse,
    "graphs.list_source_turns": bfm.SourceTurnListResponse,
    "graphs.get_source_turn": bfm.SourceTurn,
    "graphs.bump_recurrence": bfm.RecurrenceBumpResponse,
    "graphs.correction_candidates": bfm.ProvenanceSearchResponse,
    "graphs.extraction_snapshot": bfm.ExtractionSnapshotResponse,
    "graphs.traverse": bfm.GraphTraverseResponse,
    "graphs.paths": bfm.GraphPathResponse,
    "graphs.pagerank": bfm.GraphPageRankResponse,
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
    graph_ops = {op_id for op_id, (_, path, _) in ops.items() if path.startswith("/v1/graphs")}
    assert graph_ops <= set(OPERATIONS.values())

    client = bfm.Client("http://bfm.test")
    found = {"health"}
    for group in ("memories", "recalls", "turns", "ingest", "graphs"):
        for name in dir(getattr(client, group)):
            if not name.startswith("_") and name != "iter":
                found.add(f"{group}.{name}")
    client.close()
    assert found == set(OPERATIONS)
    assert set(CALLS) == set(OPERATIONS)


PAGE = {"items": [], "nextCursor": None}
GRAPH_INFO = {"name": "team", "ontology": {"mode": "metamodel"}, "revision": 1}
NODE_REC = {"id": "n1", "type": "person", "properties": {}}
EDGE_REC = {"id": "e1", "type": "knows", "from": "n1", "to": "n2", "properties": {}}
PROJ_REC = {
    "name": "work",
    "version": 1,
    "definition": {"node_types": ["person"], "edge_types": {}, "temporal": {"kind": "any"}},
    "created_at": "2026-11-27T00:00:00Z",
}
SOURCE_TURN = {
    "id": "t1",
    "namespace": "team",
    "sessionKey": "s1",
    "pos": 0,
    "role": "user",
    "at": "2026-11-27T00:00:00Z",
    "text": "hi",
}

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
    "graphs.list": {"graphs": [GRAPH_INFO]},
    "graphs.create": GRAPH_INFO,
    "graphs.get": GRAPH_INFO,
    "graphs.delete": {"name": "team", "deleted": True},
    "graphs.list_nodes": {"graph": "team", "revision": 1, "nodes": [NODE_REC]},
    "graphs.get_node": NODE_REC,
    "graphs.erase_node": {"id": "n1", "erased": True},
    "graphs.list_edges": {"graph": "team", "revision": 1, "edges": [EDGE_REC]},
    "graphs.get_edge": EDGE_REC,
    "graphs.mutate": {"revision": 1, "idempotent_replay": False, "results": []},
    "graphs.put_vector": {"id": "n1", "space": "default", "dimensions": 2},
    "graphs.search_vectors": {
        "graph": "team",
        "revision": 1,
        "space": "default",
        "hits": [],
        "degraded": False,
    },
    "graphs.search_lexical": {"graph": "team", "revision": 1, "hits": [], "degraded": False},
    "graphs.search_hybrid": {"graph": "team", "revision": 1, "hits": [], "degraded": False},
    "graphs.query": {"graph": "team", "revision": 1, "nodes": [NODE_REC]},
    "graphs.export_ontology": {"name": "team", "node_types": [], "edge_types": []},
    "graphs.import_ontology": {"graph": "team", "revision": 1, "node_types": 1, "edge_types": 0},
    "graphs.list_projections": {"graph": "team", "projections": [PROJ_REC]},
    "graphs.put_projection": PROJ_REC,
    "graphs.get_projection": PROJ_REC,
    "graphs.delete_projection": {"name": "work", "deleted": True},
    "graphs.projection_versions": {"name": "work", "versions": [PROJ_REC]},
    "graphs.resolve_projection": {
        "graph": "team",
        "projection": "work",
        "version": 1,
        "revision": 1,
        "digest": "abc",
        "nodes": [],
        "edges": [],
    },
    "graphs.list_aliases": {"graph": "team", "entries": []},
    "graphs.commit_aliases": {"graph": "team", "committed": 1, "entries": []},
    "graphs.record_source_turn": {
        "graph": "team",
        "stored": True,
        "duplicate": False,
        "filtered": False,
        "turn": SOURCE_TURN,
    },
    "graphs.list_source_turns": {"graph": "team", "turns": [SOURCE_TURN], "missing": []},
    "graphs.get_source_turn": SOURCE_TURN,
    "graphs.bump_recurrence": {"id": "m1", "recurrence": {"count": 1}},
    "graphs.correction_candidates": {"graph": "team", "degraded": False, "candidates": []},
    "graphs.extraction_snapshot": {
        "graph": "team",
        "asOf": "2026-11-27T00:00:00Z",
        "asOfMs": 1700000000000.0,
        "corpus": [],
        "entities": [],
        "aliases": [],
    },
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
    "graphs.paths": {
        "graph": "team",
        "revision": 1,
        "as_of": "2026-11-27T00:00:00Z",
        "found": False,
        "reason": "unreachable",
    },
    "graphs.pagerank": {
        "graph": "team",
        "revision": 1,
        "as_of": "2026-11-27T00:00:00Z",
        "iterations": 1,
        "converged": True,
        "scores": [],
    },
}


@pytest.mark.parametrize("name", sorted(OPERATIONS))
def test_each_method_sends_what_the_document_describes(openapi, name):
    method, template, op = operations(openapi)[OPERATIONS[name]]
    status = {"ingest.send": 202, "graphs.create": 201}.get(name, 200)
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
    resp_key = next((k for k in ("202", "201", "200") if k in op["responses"]), "200")
    content = op["responses"][resp_key]["content"]["application/json"]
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
