# pyright: basic
from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from tests.harness import json_reply, run

import bfm


def body_of(request: httpx.Request) -> dict[str, Any]:
    return json.loads(request.content)


GRAPH_INFO = {"name": "team", "ontology": {"mode": "metamodel"}, "revision": 3}
NODE = {
    "id": "n1",
    "type": "person",
    "properties": {"name": "Alice"},
    "content": "Alice works on Atlas",
    "provenance": {"actor": "tok-delegated"},
}
EDGE = {
    "id": "e1",
    "type": "works_on",
    "from": "n1",
    "to": "n2",
    "properties": {"since": "2025"},
    "provenance": {},
}


def test_on_behalf_of_header_and_validation(kind):
    _, seen = run(
        kind,
        json_reply({"ok": True}),
        lambda c: c.health(),
        bearer="root-secret",
        on_behalf_of="tok-client",
    )
    assert seen.last.headers["authorization"] == "Bearer root-secret"
    assert seen.last.headers["bfm-on-behalf-of"] == "tok-client"

    _, seen_override = run(
        kind,
        json_reply({"graphs": []}),
        lambda c: c.graphs.list(on_behalf_of="tok-override"),
        on_behalf_of="tok-client",
    )
    assert seen_override.last.headers["bfm-on-behalf-of"] == "tok-override"

    with pytest.raises(bfm.ConfigError):
        bfm.Client("http://bfm.test", on_behalf_of="")

    with pytest.raises(bfm.ConfigError):
        bfm.Client("http://bfm.test", on_behalf_of="bad token")

    with pytest.raises(bfm.InvalidRequestError):
        run(
            kind,
            json_reply({"ok": True}),
            lambda c: c.graphs.list(on_behalf_of="bad\ntoken"),
        )


def test_graphs_crud_and_url_encoding(kind):
    listed, seen_list = run(kind, json_reply({"graphs": [GRAPH_INFO]}), lambda c: c.graphs.list())
    assert seen_list.last.url.path == "/v1/graphs"
    assert listed.graphs[0].name == "team"

    created, seen_create = run(
        kind,
        json_reply(
            {"name": "work", "ontology": {"mode": "pinned", "graph": "ont", "revision": 2}},
            status=201,
        ),
        lambda c: c.graphs.create("work", ontology=bfm.GraphOntologyRef(graph="ont", revision=2)),
    )
    assert seen_create.last.method == "POST"
    assert body_of(seen_create.last) == {
        "name": "work",
        "ontology": {"graph": "ont", "revision": 2},
    }
    assert created.ontology.mode == "pinned"
    assert created.ontology.revision == 2

    fetched, seen_get = run(kind, json_reply(GRAPH_INFO), lambda c: c.graphs.get("my graph/1"))
    assert seen_get.last.url.raw_path == b"/v1/graphs/my%20graph%2F1"
    assert fetched.revision == 3

    deleted, seen_del = run(
        kind, json_reply({"name": "team", "deleted": True}), lambda c: c.graphs.delete("team")
    )
    assert seen_del.last.method == "DELETE"
    assert deleted.deleted is True


def test_nodes_edges_and_as_of_parameters(kind):
    nodes, seen_nodes = run(
        kind,
        json_reply({"graph": "team", "revision": 2, "nodes": [NODE]}),
        lambda c: c.graphs.list_nodes(
            "team",
            node_type="person",
            revision=2,
            as_of="2026-11-27T10:00:00Z",
            limit=25,
        ),
    )
    assert dict(seen_nodes.last.url.params) == {
        "type": "person",
        "revision": "2",
        "as_of": "2026-11-27T10:00:00Z",
        "limit": "25",
    }
    assert nodes.nodes[0].id == "n1"

    node, seen_node = run(
        kind,
        json_reply(NODE),
        lambda c: c.graphs.get_node("team", "n/1", revision=2, as_of="2026-11-27T10:00:00Z"),
    )
    assert seen_node.last.url.raw_path.startswith(b"/v1/graphs/team/nodes/n%2F1")
    assert dict(seen_node.last.url.params) == {"revision": "2", "as_of": "2026-11-27T10:00:00Z"}
    assert node.provenance == {"actor": "tok-delegated"}

    erased, seen_erase = run(
        kind, json_reply({"id": "n1", "erased": True}), lambda c: c.graphs.erase_node("team", "n1")
    )
    assert seen_erase.last.method == "DELETE"
    assert erased.erased is True

    edges, seen_edges = run(
        kind,
        json_reply({"graph": "team", "revision": 2, "edges": [EDGE]}),
        lambda c: c.graphs.list_edges(
            "team",
            edge_type="works_on",
            from_node="n1",
            to_node="n2",
            revision=2,
            as_of="2026-11-27T10:00:00Z",
            limit=10,
        ),
    )
    assert dict(seen_edges.last.url.params) == {
        "type": "works_on",
        "from": "n1",
        "to": "n2",
        "revision": "2",
        "as_of": "2026-11-27T10:00:00Z",
        "limit": "10",
    }
    assert edges.edges[0].from_id == "n1"

    edge, seen_edge = run(
        kind,
        json_reply(EDGE),
        lambda c: c.graphs.get_edge("team", "e1", as_of="2026-11-27T10:00:00Z"),
    )
    assert dict(seen_edge.last.url.params) == {"as_of": "2026-11-27T10:00:00Z"}
    assert edge.to == "n2"


def test_mutate_vectors_search_and_query(kind):
    mut, seen_mut = run(
        kind,
        json_reply({"revision": 4, "idempotent_replay": False, "results": [{"id": "n1"}]}),
        lambda c: c.graphs.mutate(
            "team",
            [{"op": "upsert_node", "type": "person", "id": "n1"}],
            idempotency_key="idem-1",
            session_key="sess-1",
        ),
    )
    assert body_of(seen_mut.last) == {
        "idempotency_key": "idem-1",
        "session_key": "sess-1",
        "operations": [{"op": "upsert_node", "type": "person", "id": "n1"}],
    }
    assert mut.revision == 4

    pv, seen_pv = run(
        kind,
        json_reply({"id": "n1", "space": "default", "dimensions": 3}),
        lambda c: c.graphs.put_vector(
            "team", "n1", bfm.VectorSpace(id="default", dimensions=3), [1.0, 0.0, 0.5]
        ),
    )
    assert seen_pv.last.method == "PUT"
    assert pv.dimensions == 3

    vs, seen_vs = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "revision": 4,
                "space": "default",
                "hits": [{"id": "n1", "type": "person", "score": 0.99, "node": NODE}],
                "degraded": False,
            }
        ),
        lambda c: c.graphs.search_vectors(
            "team",
            space="default",
            vector=[1.0, 0.0, 0.5],
            revision=4,
            as_of="2026-11-27T10:00:00Z",
            limit=5,
            timeout_ms=250,
        ),
    )
    assert body_of(seen_vs.last)["revision"] == 4
    assert body_of(seen_vs.last)["as_of"] == "2026-11-27T10:00:00Z"
    assert vs.hits[0].score == pytest.approx(0.99)

    lex, seen_lex = run(
        kind,
        json_reply({"graph": "team", "revision": 4, "hits": [], "degraded": False}),
        lambda c: c.graphs.search_lexical("team", "Atlas", revision=4, limit=10),
    )
    assert body_of(seen_lex.last) == {"text": "Atlas", "revision": 4, "limit": 10}
    assert lex.degraded is False

    hyb, seen_hyb = run(
        kind,
        json_reply({"graph": "team", "revision": 4, "hits": [], "degraded": False}),
        lambda c: c.graphs.search_hybrid(
            "team",
            "Atlas",
            space="default",
            vector=[1.0, 0.0, 0.5],
            weights=bfm.HybridWeights(lexical=0.4, vector=0.6),
            as_of="2026-11-27T10:00:00Z",
            limit=5,
        ),
    )
    assert body_of(seen_hyb.last)["weights"] == {"lexical": 0.4, "vector": 0.6}
    assert hyb.revision == 4

    queried, seen_q = run(
        kind,
        json_reply({"graph": "team", "revision": 4, "nodes": [NODE]}),
        lambda c: c.graphs.query(
            "team",
            node_type="person",
            where={"name": "Alice"},
            order_by="name",
            order="asc",
            revision=4,
            as_of="2026-11-27T10:00:00Z",
            limit=20,
        ),
    )
    assert body_of(seen_q.last)["type"] == "person"
    assert body_of(seen_q.last)["where"] == {"name": "Alice"}
    assert queried.nodes[0].id == "n1"


def test_ontology_export_toml_and_import(kind):
    toml_doc, seen_toml = run(
        kind,
        httpx.Response(200, text='name = "team"\n'),
        lambda c: c.graphs.export_ontology("team", format="toml", revision=2),
    )
    assert seen_toml.last.headers["accept"] == "application/toml, application/json"
    assert dict(seen_toml.last.url.params) == {"format": "toml", "revision": "2"}
    assert isinstance(toml_doc, str)
    assert 'name = "team"' in toml_doc

    with pytest.raises(bfm.DecodeError):
        run(
            kind,
            httpx.Response(200, content=b"\xff\xfe"),
            lambda c: c.graphs.export_ontology("team", format="toml"),
        )

    imp, seen_imp = run(
        kind,
        json_reply({"graph": "team", "revision": 5, "node_types": 1, "edge_types": 0}),
        lambda c: c.graphs.import_ontology(
            "team", "[[node_type]]\nname = 'person'\n", format="toml"
        ),
    )
    assert dict(seen_imp.last.url.params) == {"format": "toml"}
    assert body_of(seen_imp.last) == {
        "format": "toml",
        "payload": "[[node_type]]\nname = 'person'\n",
    }
    assert imp.revision == 5


def test_projections_aliases_source_turns_and_worker_routes(kind):
    proj_payload = {
        "name": "active",
        "version": 1,
        "definition": {
            "node_types": ["person"],
            "edge_types": {"works_on": 1.5},
            "temporal": {"kind": "within", "from": "2025-01-01T00:00:00Z"},
        },
        "created_at": "2026-11-27T00:00:00Z",
    }
    put_res, seen_put = run(
        kind,
        json_reply(proj_payload, status=201),
        lambda c: c.graphs.put_projection(
            "team",
            "active",
            bfm.ProjectionDefinitionInput(
                node_types=["person"],
                edge_types={"works_on": 1.5},
                temporal=bfm.ProjectionWithinTemporal(from_at="2025-01-01T00:00:00Z"),
            ),
        ),
    )
    assert body_of(seen_put.last)["definition"]["temporal"] == {
        "kind": "within",
        "from": "2025-01-01T00:00:00Z",
    }
    assert put_res.version == 1

    resolved, seen_res = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "projection": "active",
                "version": 1,
                "revision": 3,
                "digest": "sha256:abc",
                "nodes": [{"id": "n1", "type": "person"}],
                "edges": [
                    {"id": "e1", "type": "works_on", "from": "n1", "to": "n2", "weight": 1.5}
                ],
            }
        ),
        lambda c: c.graphs.resolve_projection("team", "active", version=1, revision=3),
    )
    assert dict(seen_res.last.url.params) == {"version": "1", "revision": "3"}
    assert resolved.edges[0].from_id == "n1"

    _, seen_aliases = run(
        kind,
        json_reply({"graph": "team", "committed": 1, "entries": []}),
        lambda c: c.graphs.commit_aliases(
            "team", [bfm.AliasEntryInput(from_ref="alice", to="n1", verdict="same", reason="ok")]
        ),
    )
    assert body_of(seen_aliases.last)["entries"] == [
        {"from": "alice", "to": "n1", "verdict": "same", "reason": "ok"}
    ]

    turns, seen_turns = run(
        kind,
        json_reply({"graph": "team", "turns": [], "missing": ["t2"]}),
        lambda c: c.graphs.list_source_turns("team", ids=["t1", "t2"], session_key="s1", limit=10),
    )
    assert dict(seen_turns.last.url.params) == {"ids": "t1,t2", "session_key": "s1", "limit": "10"}
    assert turns.missing == ["t2"]

    snap, _ = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "revision": 4,
                "asOf": "2026-11-27T10:00:00Z",
                "asOfMs": 1700000000000.0,
                "corpus": [],
                "entities": [
                    {
                        "id": "n1",
                        "slug": "alice",
                        "importance": 0.9,
                        "validAt": "2026-01-01T00:00:00Z",
                        "degree": 2,
                    }
                ],
                "aliases": [],
            }
        ),
        lambda c: c.graphs.extraction_snapshot("team", include_superseded=True),
    )
    assert snap.as_of == "2026-11-27T10:00:00Z"
    assert snap.entities[0].valid_at == "2026-01-01T00:00:00Z"


def test_graph_algorithms_traverse_paths_and_pagerank(kind):
    trav, seen_trav = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "revision": 4,
                "as_of": "2026-11-27T10:00:00Z",
                "hits": [{"id": "n2", "score": 0.8, "hops": 1, "via": "works_on", "from": "n1"}],
                "telemetry": {
                    "deepest_hop": 1,
                    "exhausted": True,
                    "nodes_visited": 2,
                    "edges_walked": 1,
                    "skipped_by_max_nodes": 0,
                    "capped_by_max_nodes": 0,
                    "stopped_by_max_edges": False,
                    "culled_by_score": [0, 0],
                    "evicted_by_beam": [0, 0],
                },
            }
        ),
        lambda c: c.graphs.traverse(
            "team",
            ["n1", bfm.GraphSeedWeighted(id="n2", score=0.5)],
            edge_types=["works_on"],
            edge_weights={"works_on": 0.8},
            direction="both",
            max_hops=3,
            beam_width=16,
            min_score=0.1,
            hop_decay=0.8,
            max_nodes=50,
            max_edges=100,
            revision=4,
            as_of="2026-11-27T10:00:00Z",
        ),
    )
    assert body_of(seen_trav.last)["direction"] == "both"
    assert trav.hits[0].from_id == "n1"

    path_res, seen_path = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "revision": 4,
                "as_of": "2026-11-27T10:00:00Z",
                "found": True,
                "path": {"nodes": ["n1", "n2"], "via": ["works_on"], "hops": 1, "score": 0.9},
            }
        ),
        lambda c: c.graphs.paths("team", "n1", "n2", max_hops=4, revision=4),
    )
    assert body_of(seen_path.last) == {"from": "n1", "to": "n2", "max_hops": 4, "revision": 4}
    assert path_res.found is True
    assert path_res.path is not None
    assert path_res.path.nodes == ["n1", "n2"]

    pr, seen_pr = run(
        kind,
        json_reply(
            {
                "graph": "team",
                "revision": 4,
                "as_of": "2026-11-27T10:00:00Z",
                "iterations": 8,
                "converged": True,
                "scores": [{"id": "n1", "score": 0.65}],
            }
        ),
        lambda c: c.graphs.pagerank(
            "team",
            [bfm.GraphSeedWeighted(id="n1", score=1.0)],
            damping=0.85,
            limit=5,
            as_of="2026-11-27T10:00:00Z",
        ),
    )
    assert body_of(seen_pr.last)["damping"] == pytest.approx(0.85)
    assert pr.converged is True
    assert pr.scores[0].score == pytest.approx(0.65)
