# pyright: basic
from __future__ import annotations

import json
import re

import jsonschema
import pytest
from tests.harness import json_reply, run

import bfm

OPERATIONS: dict[str, str] = {
    "health": "health",
    "recalls.run": "recalls.run",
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
    "graphs.traverse": "graphs.traverse",
    "graphs.paths": "graphs.paths",
    "graphs.pagerank": "graphs.pagerank",
    "graphs.create_community_run": "graphs.communities.runs.create",
    "graphs.list_community_runs": "graphs.communities.runs.list",
    "graphs.get_community_run": "graphs.communities.runs.get",
    "graphs.delete_community_run": "graphs.communities.runs.delete",
    "graphs.cancel_community_run": "graphs.communities.runs.cancel",
    "graphs.community_run_levels": "graphs.communities.runs.levels",
    "graphs.community_run_members": "graphs.communities.runs.members",
    "graphs.community_evolution": "graphs.communities.evolution",
}

CALLS = {
    "health": lambda c: c.health(),
    "recalls.run": lambda c: c.recalls.run("p", trace=True, with_memories=True),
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
    "graphs.traverse": lambda c: c.graphs.traverse("team", ["n1"], max_hops=2),
    "graphs.paths": lambda c: c.graphs.paths("team", "n1", "n2", max_hops=4),
    "graphs.pagerank": lambda c: c.graphs.pagerank(
        "team", [bfm.GraphSeedWeighted(id="n1", score=1.0)]
    ),
    "graphs.create_community_run": lambda c: c.graphs.create_community_run(
        "team", projection="social", resolution=1.0, seed=42
    ),
    "graphs.list_community_runs": lambda c: c.graphs.list_community_runs("team", limit=5, offset=0),
    "graphs.get_community_run": lambda c: c.graphs.get_community_run("team", "r1"),
    "graphs.delete_community_run": lambda c: c.graphs.delete_community_run("team", "r1"),
    "graphs.cancel_community_run": lambda c: c.graphs.cancel_community_run("team", "r1"),
    "graphs.community_run_levels": lambda c: c.graphs.community_run_levels("team", "r1"),
    "graphs.community_run_members": lambda c: c.graphs.community_run_members(
        "team", "r1", level=0, community=1, node_id="n1", limit=5, offset=0
    ),
    "graphs.community_evolution": lambda c: c.graphs.community_evolution(
        "team", "r1", "r2", from_level=0, to_level=0
    ),
}

MODELS = {
    "health": bfm.Health,
    "recalls.run": bfm.RecallResult,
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
    "graphs.traverse": bfm.GraphTraverseResponse,
    "graphs.paths": bfm.GraphPathResponse,
    "graphs.pagerank": bfm.GraphPageRankResponse,
    "graphs.create_community_run": bfm.CommunityRunDetail,
    "graphs.list_community_runs": bfm.CommunityRunList,
    "graphs.get_community_run": bfm.CommunityRunDetail,
    "graphs.delete_community_run": bfm.CommunityRunDeleted,
    "graphs.cancel_community_run": bfm.CommunityRunCancelled,
    "graphs.community_run_levels": bfm.CommunityRunLevelsResponse,
    "graphs.community_run_members": bfm.CommunityRunMembersResponse,
    "graphs.community_evolution": bfm.CommunityEvolutionResponse,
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

    client = bfm.Client("http://bfm.test")
    found = {"health"}
    for group in ("recalls", "graphs"):
        for name in dir(getattr(client, group)):
            if not name.startswith("_") and name != "iter":
                found.add(f"{group}.{name}")
    client.close()
    assert found == set(OPERATIONS)
    assert set(CALLS) == set(OPERATIONS)


GRAPH_INFO = {"name": "team", "ontology": {"mode": "metamodel"}, "revision": 1}
NODE_REC = {"id": "n1", "type": "person", "properties": {}}
EDGE_REC = {"id": "e1", "type": "knows", "from": "n1", "to": "n2", "properties": {}}
PROJ_REC = {
    "name": "work",
    "version": 1,
    "definition": {"node_types": ["person"], "edge_types": {}, "temporal": {"kind": "any"}},
    "created_at": "2026-11-27T00:00:00Z",
}
RUN_REC = {
    "id": "r1",
    "graph": "team",
    "run_key": "k1",
    "revision": 1,
    "parameters": {"resolution": 1.0},
    "seed": 42,
    "node_count": 2,
    "edge_count": 1,
    "level_count": 1,
    "capped": False,
    "created_at": "2026-11-27T00:00:00Z",
}
RUN_DETAIL = {**RUN_REC, "levels": [{"level": 0, "community_count": 1, "modularity": 0.4}]}
RUN_SIDE = {"run_id": "r1", "revision": 1, "level": 0, "community_count": 1, "node_count": 2}

REPLIES = {
    "health": {"ok": True},
    "recalls.run": {
        "context": "c",
        "truncated": False,
        "includedMemories": [],
        "omitted": [],
        "degraded": False,
        "settings": {},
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
    "graphs.create_community_run": RUN_DETAIL,
    "graphs.list_community_runs": {"graph": "team", "runs": [RUN_REC]},
    "graphs.get_community_run": RUN_DETAIL,
    "graphs.delete_community_run": {"graph": "team", "id": "r1", "deleted": True},
    "graphs.cancel_community_run": {"graph": "team", "id": "r1", "cancelled": False},
    "graphs.community_run_levels": {
        "graph": "team",
        "run_id": "r1",
        "revision": 1,
        "levels": [
            {
                "level": 0,
                "community_count": 1,
                "modularity": 0.4,
                "communities": [{"community_id": 0, "size": 2}],
            }
        ],
    },
    "graphs.community_run_members": {
        "graph": "team",
        "run_id": "r1",
        "revision": 1,
        "level": 0,
        "members": [{"level": 0, "node_id": "n1", "community_id": 1}],
    },
    "graphs.community_evolution": {
        "graph": "team",
        "from": RUN_SIDE,
        "to": RUN_SIDE,
        "shared_node_count": 2,
        "added_nodes": [],
        "removed_nodes": [],
        "overlaps": [],
        "events": [
            {
                "kind": "continued",
                "from_communities": [0],
                "to_communities": [0],
                "shared_nodes": 2,
                "jaccard": 1.0,
            }
        ],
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
