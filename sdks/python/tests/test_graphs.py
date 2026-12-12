from __future__ import annotations

import json
from typing import Any

import httpx
import pytest
from tests.harness import json_reply, run

import superaligned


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
    assert seen.last.headers["superaligned-on-behalf-of"] == "tok-client"

    _, seen_override = run(
        kind,
        json_reply({"graphs": []}),
        lambda c: c.graphs.list(on_behalf_of="tok-override"),
        on_behalf_of="tok-client",
    )
    assert seen_override.last.headers["superaligned-on-behalf-of"] == "tok-override"

    with pytest.raises(superaligned.ConfigError):
        superaligned.Client("http://superaligned.test", on_behalf_of="")

    with pytest.raises(superaligned.ConfigError):
        superaligned.Client("http://superaligned.test", on_behalf_of="bad token")

    with pytest.raises(superaligned.InvalidRequestError):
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
        lambda c: c.graphs.create(
            "work", ontology=superaligned.GraphOntologyRef(graph="ont", revision=2)
        ),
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


@pytest.mark.parametrize("spec", ["founder", "onto_team@2"])
def test_graphs_create_accepts_profile_ontology_strings(kind, spec):
    created, seen = run(
        kind,
        json_reply({"name": "founders", "ontology": {"mode": "pinned", "graph": spec}}, status=201),
        lambda c: c.graphs.create("founders", ontology=spec),
    )
    assert body_of(seen.last) == {"name": "founders", "ontology": spec}
    assert created.ontology.mode == "pinned"


@pytest.mark.parametrize("bad_spec", ["", "   "])
def test_graphs_create_rejects_empty_ontology_string(kind, bad_spec):
    with pytest.raises(superaligned.InvalidRequestError):
        run(kind, json_reply({}), lambda c: c.graphs.create("founders", ontology=bad_spec))


def test_nodes_edges_and_as_of_parameters(kind):
    nodes, seen_nodes = run(
        kind,
        json_reply(
            {"graph": "team", "revision": 2, "nodes": [NODE], "has_more": True, "next_offset": 30}
        ),
        lambda c: c.graphs.list_nodes(
            "team",
            node_type="person",
            revision=2,
            as_of="2026-11-27T10:00:00Z",
            limit=25,
            offset=5,
        ),
    )
    assert dict(seen_nodes.last.url.params) == {
        "type": "person",
        "revision": "2",
        "as_of": "2026-11-27T10:00:00Z",
        "limit": "25",
        "offset": "5",
    }
    assert nodes.nodes[0].id == "n1"
    assert nodes.has_more is True
    assert nodes.next_offset == 30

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
        json_reply({"graph": "team", "revision": 2, "edges": [EDGE], "has_more": False}),
        lambda c: c.graphs.list_edges(
            "team",
            edge_type="works_on",
            from_node="n1",
            to_node="n2",
            revision=2,
            as_of="2026-11-27T10:00:00Z",
            limit=10,
            offset=2,
        ),
    )
    assert dict(seen_edges.last.url.params) == {
        "type": "works_on",
        "from": "n1",
        "to": "n2",
        "revision": "2",
        "as_of": "2026-11-27T10:00:00Z",
        "limit": "10",
        "offset": "2",
    }
    assert edges.edges[0].from_id == "n1"
    assert edges.has_more is False
    assert edges.next_offset is None

    edge, seen_edge = run(
        kind,
        json_reply(EDGE),
        lambda c: c.graphs.get_edge("team", "e1", as_of="2026-11-27T10:00:00Z"),
    )
    assert dict(seen_edge.last.url.params) == {"as_of": "2026-11-27T10:00:00Z"}
    assert edge.to == "n2"


def test_apply_search_and_query(kind):
    mut, seen_mut = run(
        kind,
        json_reply({"revision": 4, "idempotent_replay": False, "results": [{"id": "n1"}]}),
        lambda c: c.graphs.apply(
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

    lex, seen_lex = run(
        kind,
        json_reply(
            {"graph": "team", "revision": 4, "hits": [], "has_more": True, "next_offset": 12}
        ),
        lambda c: c.graphs.search_lexical("team", "Atlas", revision=4, limit=10, offset=2),
    )
    assert body_of(seen_lex.last) == {"text": "Atlas", "revision": 4, "limit": 10, "offset": 2}
    assert lex.revision == 4
    assert lex.hits == []
    assert lex.has_more is True
    assert lex.next_offset == 12

    queried, seen_q = run(
        kind,
        json_reply({"graph": "team", "revision": 4, "nodes": [NODE], "has_more": False}),
        lambda c: c.graphs.query(
            "team",
            node_type="person",
            where={"name": "Alice"},
            order_by="name",
            order="asc",
            revision=4,
            as_of="2026-11-27T10:00:00Z",
            limit=20,
            offset=4,
        ),
    )
    assert body_of(seen_q.last)["type"] == "person"
    assert body_of(seen_q.last)["where"] == {"name": "Alice"}
    assert body_of(seen_q.last)["offset"] == 4
    assert queried.nodes[0].id == "n1"
    assert queried.has_more is False
    assert queried.next_offset is None


def test_ontology_export_and_import_json(kind):
    doc, seen_exp = run(
        kind,
        json_reply({"name": "team", "node_types": [], "edge_types": []}),
        lambda c: c.graphs.export_ontology("team", revision=2),
    )
    assert seen_exp.last.headers["accept"] == "application/json"
    assert dict(seen_exp.last.url.params) == {"revision": "2"}
    assert doc.name == "team"

    onto = {"node_types": [{"name": "person"}], "edge_types": []}
    imp, seen_imp = run(
        kind,
        json_reply({"graph": "team", "revision": 5, "node_types": 1, "edge_types": 0}),
        lambda c: c.graphs.import_ontology("team", onto),
    )
    assert dict(seen_imp.last.url.params) == {}
    assert body_of(seen_imp.last) == onto
    assert imp.revision == 5

    bound, seen_bind = run(
        kind,
        json_reply(
            {
                "name": "team",
                "ontology": {"mode": "pinned", "graph": "onto_team", "revision": 2},
                "revision": 5,
            }
        ),
        lambda c: c.graphs.bind_ontology(
            "team/a", superaligned.GraphOntologyRef(graph="onto_team", revision=2)
        ),
    )
    assert seen_bind.last.method == "PUT"
    assert seen_bind.last.url.raw_path == b"/v1/graphs/team%2Fa/ontology"
    assert body_of(seen_bind.last) == {"ontology": {"graph": "onto_team", "revision": 2}}
    assert bound.ontology.mode == "pinned"
    assert bound.ontology.graph == "onto_team"
    assert bound.ontology.revision == 2

    unbound, seen_unbind = run(
        kind,
        json_reply({"name": "team", "ontology": {"mode": "none"}, "revision": 5}),
        lambda c: c.graphs.bind_ontology("team", "none"),
    )
    assert seen_unbind.last.method == "PUT"
    assert body_of(seen_unbind.last) == {"ontology": "none"}
    assert unbound.ontology.mode == "none"

    with pytest.raises(superaligned.InvalidRequestError):
        run(
            kind,
            json_reply({}),
            lambda c: c.graphs.bind_ontology("team", {"graph": "o", "revision": -1}),
        )


def test_traverse(kind):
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
            ["n1", superaligned.GraphSeedWeighted(id="n2", score=0.5)],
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


def test_graphs_recall(kind):
    out, seen = run(
        kind,
        json_reply(
            {
                "context": "## Relevant memories\n\n- Use PG18.",
                "truncated": False,
                "includedMemories": [{"id": "mem-1"}],
                "omitted": [],
                "seedCount": 1,
                "expandedCount": 0,
                "settings": {"limit": 5},
                "memories": [{"id": "mem-1", "content": "Use PG18."}],
            }
        ),
        lambda c: c.graphs.recall(
            "my graph/1",
            "Which datastore?",
            with_memories=True,
            limit=5,
            include_candidates=True,
            principal="entity:person:alice",
        ),
    )
    assert seen.last.method == "POST"
    assert seen.last.url.raw_path == b"/v1/graphs/my%20graph%2F1/recalls"
    assert body_of(seen.last) == {
        "prompt": "Which datastore?",
        "withMemories": True,
        "limit": 5,
        "includeCandidates": True,
        "principal": "entity:person:alice",
    }
    assert out.included_memories[0].id == "mem-1"
    assert out.memories is not None
    assert out.memories[0].content == "Use PG18."


def test_graphs_stats(kind):
    stats, seen = run(
        kind,
        json_reply(
            {
                "graph": "my graph/1",
                "revision": 42,
                "ontology": {"mode": "pinned", "graph": "ontology_default", "revision": 3},
                "nodes": 105,
                "edges": 340,
                "untyped_nodes": 5,
                "node_types": {"": 5, "decision": 20, "fact": 80},
                "edge_types": {"about": 200, "co_occurs": 140},
            }
        ),
        lambda c: c.graphs.stats("my graph/1"),
    )
    assert seen.last.method == "GET"
    assert seen.last.url.raw_path == b"/v1/graphs/my%20graph%2F1/stats"
    assert stats.graph == "my graph/1"
    assert stats.revision == 42
    assert stats.ontology.mode == "pinned"
    assert stats.ontology.graph == "ontology_default"
    assert stats.ontology.revision == 3
    assert stats.nodes == 105
    assert stats.edges == 340
    assert stats.untyped_nodes == 5
    assert stats.node_types == {"": 5, "decision": 20, "fact": 80}
    assert stats.edge_types == {"about": 200, "co_occurs": 140}


def test_graphs_gc(kind):
    preview, seen_preview = run(
        kind,
        json_reply(
            {
                "graph": "my graph/1",
                "dry_run": True,
                "revision": 42,
                "orphan_turns_pruned": 12,
                "co_occurs_edges_removed": 85,
                "duplicate_nodes_merged": 3,
                "prefixed_nodes_normalized": 1,
                "edges_rewired": 7,
                "edges_deduplicated": 2,
                "memories_promoted": 4,
                "empty_memories_closed": 9,
            }
        ),
        lambda c: c.graphs.gc("my graph/1", dry_run=True),
    )
    assert seen_preview.last.method == "POST"
    assert seen_preview.last.url.raw_path == b"/v1/graphs/my%20graph%2F1/gc"
    assert body_of(seen_preview.last) == {"dry_run": True}
    assert preview.graph == "my graph/1"
    assert preview.dry_run is True
    assert preview.revision == 42
    assert preview.orphan_turns_pruned == 12
    assert preview.co_occurs_edges_removed == 85
    assert preview.duplicate_nodes_merged == 3
    assert preview.prefixed_nodes_normalized == 1
    assert preview.edges_rewired == 7
    assert preview.edges_deduplicated == 2
    assert preview.memories_promoted == 4
    assert preview.empty_memories_closed == 9

    applied, seen_applied = run(
        kind,
        json_reply(
            {
                "graph": "my graph/1",
                "dry_run": False,
                "revision": 43,
                "orphan_turns_pruned": 0,
                "co_occurs_edges_removed": 0,
                "duplicate_nodes_merged": 0,
                "prefixed_nodes_normalized": 0,
                "edges_rewired": 0,
                "edges_deduplicated": 0,
                "memories_promoted": 0,
                "empty_memories_closed": 0,
            }
        ),
        lambda c: c.graphs.gc("my graph/1"),
    )
    assert seen_applied.last.method == "POST"
    assert seen_applied.last.url.raw_path == b"/v1/graphs/my%20graph%2F1/gc"
    assert body_of(seen_applied.last) == {}
    assert applied.dry_run is False
    assert applied.revision == 43
