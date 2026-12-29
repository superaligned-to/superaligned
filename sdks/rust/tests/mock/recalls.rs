use serde_json::json;
use superaligned::{
    Client, Correct, Entity, ErrorKind, Link, LinkEdge, LinkKind, NodeQuery, Recall, Remember,
    Retract, SupersessionCause, Update,
};

use crate::support::{Mock, Reply, client};

fn result_body() -> serde_json::Value {
    json!({
        "context": "## Relevant memories\n\n- Use PostgreSQL for primary application storage.",
        "truncated": false,
        "includedMemories": [{"id": "mem-c54d", "locator": "memories/a.md"}],
        "omitted": [],
        "seedCount": 1,
        "expandedCount": 0,
        "telemetry": {
            "tokensInjected": 18,
            "filteredByThreshold": 2,
            "filteredByWorkspace": 3,
            "filteredByArchived": 1,
            "filteredByBudget": 0
        },
        "settings": {"budgetTokens": 4000, "limit": 0, "maxHops": 3, "beamWidth": 16, "minScore": 0.08, "hopDecay": 0.75, "mmrLambda": 0.7, "minRelevance": 0.42, "strictWorkspace": true},
        "memories": [{"id": "mem-c54d", "content": "Use PostgreSQL for primary application storage."}]
    })
}

fn apply_ok() -> serde_json::Value {
    json!({"revision": 2, "idempotent_replay": false, "results": []})
}

#[tokio::test]
async fn recall_posts_the_prompt_and_decodes_the_packed_context() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let c = Client::new(&mock.url).unwrap();
    let res = c
        .recall(
            Recall::new("Which database do we use?")
                .trace(true)
                .with_memories(true),
        )
        .await
        .unwrap();
    assert!(res.context.contains("PostgreSQL"));
    assert!(!res.truncated);
    assert_eq!(res.included_memories[0].id, "mem-c54d");
    assert_eq!(
        res.memories.as_ref().unwrap()[0].content,
        "Use PostgreSQL for primary application storage."
    );
    assert_eq!(res.settings.budget_tokens, Some(4000));
    assert_eq!(res.settings.hop_decay, Some(0.75));
    assert_eq!(res.settings.min_relevance, Some(0.42));
    assert_eq!(res.settings.strict_workspace, Some(true));
    let telemetry = res.telemetry.unwrap();
    assert_eq!(telemetry.tokens_injected, 18);
    assert_eq!(telemetry.filtered_by_threshold, 2);
    assert_eq!(telemetry.filtered_by_workspace, 3);
    assert_eq!(telemetry.filtered_by_archived, 1);
    assert_eq!(telemetry.filtered_by_budget, 0);
    assert!(res.trace.is_none());
    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/recalls");
    assert!(seen.query_pairs().is_empty());
    assert_eq!(
        seen.json(),
        json!({"prompt": "Which database do we use?", "trace": true, "withMemories": true})
    );
}

#[tokio::test]
async fn every_option_reaches_the_wire_in_camel_case() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    client(&mock)
        .recall(
            Recall::new("p")
                .session_key("s1")
                .as_of("2026-11-01T00:00:00.000Z")
                .limit(5)
                .budget_tokens(2000)
                .max_hops(2)
                .beam_width(8)
                .max_nodes(100)
                .min_score(0.1)
                .hop_decay(0.5)
                .mmr_lambda(0.6)
                .min_relevance(0.35)
                .trace(false)
                .full_trace(true)
                .include_derived(true)
                .include_archived(true)
                .include_candidates(true)
                .exclude_same_session(true)
                .include_source(true)
                .include_context(false)
                .include_playbooks(false)
                .with_memories(false)
                .strict_workspace(false)
                .principal("entity:person:alice")
                .agent("cursor"),
        )
        .await
        .unwrap();
    assert_eq!(
        mock.only().json(),
        json!({
            "prompt": "p", "sessionKey": "s1", "asOf": "2026-11-01T00:00:00.000Z", "limit": 5,
            "budgetTokens": 2000, "maxHops": 2, "beamWidth": 8, "maxNodes": 100, "minScore": 0.1,
            "hopDecay": 0.5, "mmrLambda": 0.6, "minRelevance": 0.35, "trace": false,
            "fullTrace": true,
            "includeDerived": true, "includeArchived": true, "includeCandidates": true,
            "excludeSameSession": true,
            "includeSource": true, "includeContext": false, "includePlaybooks": false,
            "withMemories": false, "strictWorkspace": false, "principal": "entity:person:alice",
            "agent": "cursor"
        })
    );
}

#[tokio::test]
async fn workspace_reaches_the_wire_and_is_omitted_when_unset() {
    let mock = Mock::start(vec![
        Reply::json(200, &result_body()),
        Reply::json(200, &result_body()),
    ])
    .await;
    let c = client(&mock);
    c.recall(Recall::new("p").workspace("backend"))
        .await
        .unwrap();
    c.recall("p").await.unwrap();
    let seen = mock.seen();
    assert_eq!(
        seen[0].json(),
        json!({"prompt": "p", "workspace": "backend"})
    );
    assert_eq!(seen[1].json(), json!({"prompt": "p"}));
}

#[tokio::test]
async fn with_graph_routes_recall_and_verbs_to_named_graph() {
    let mock = Mock::start(vec![
        Reply::json(200, &result_body()),
        Reply::json(200, &apply_ok()),
    ])
    .await;
    let scoped = client(&mock).with_graph("work");
    scoped.recall("Which database do we use?").await.unwrap();
    scoped.remember("Use PostgreSQL 18.").await.unwrap();
    let seen = mock.seen();
    assert_eq!(seen[0].path, "/v1/graphs/work/recalls");
    assert_eq!(seen[1].path, "/v1/graphs/work/apply");
}

#[tokio::test]
async fn a_trace_decodes_every_stage() {
    let mut body = result_body();
    body["trace"] = json!({
        "lexical": [{"id": "mem-1", "score": 0.9}],
        "merged": [{"id": "mem-1", "score": 0.9}],
        "walk": [{"id": "mem-2", "score": 0.5, "hops": 1}],
        "dropped": [{"id": "mem-3", "why": "floor"}],
        "ranked": [{"id": "mem-1", "score": 0.9}],
        "selected": [{"id": "mem-1", "score": 0.9}]
    });
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock)
        .recall(Recall::new("p").trace(true))
        .await
        .unwrap();
    let trace = res.trace.unwrap();
    assert_eq!(trace.walk[0].hops, Some(1));
    assert_eq!(trace.selected[0].id, "mem-1");
    assert_eq!(trace.dropped.len(), 1);
}

#[tokio::test]
async fn a_compressed_recall_is_asked_for_and_decoded() {
    let mock = Mock::start(vec![Reply::json(200, &result_body()).gzip()]).await;
    let res = client(&mock).recall("p").await.unwrap();
    assert_eq!(res.included_memories[0].id, "mem-c54d");
    assert_eq!(mock.only().header("accept-encoding"), Some("gzip"));
}

#[tokio::test]
async fn an_empty_recall_is_a_normal_result() {
    let mut body = result_body();
    body["context"] = json!("");
    body["includedMemories"] = json!([]);
    body.as_object_mut().unwrap().remove("memories");
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock).recall("p").await.unwrap();
    assert!(res.context.is_empty());
    assert!(res.included_memories.is_empty());
    assert!(res.memories.is_none());
}

#[tokio::test]
async fn a_prompt_over_the_limit_is_refused_before_sending() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let err = client(&mock)
        .recall(Recall::new("x".repeat(1_000_001)))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooLarge);
    assert!(!err.request_sent());
    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn a_refused_recall_keeps_the_prompt_out_of_the_message() {
    let mock = Mock::start(vec![Reply::error(
        400,
        "invalid_request",
        "bad prompt: my-private-prompt",
    )])
    .await;
    let err = client(&mock).recall("my-private-prompt").await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
    assert!(!err.to_string().contains("my-private-prompt"));
    assert!(!format!("{err:?}").contains("my-private-prompt"));
}

#[tokio::test]
async fn elemental_verbs_emit_expected_graph_operations() {
    let mock = Mock::start(vec![
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &json!({"id": "mem-1", "erased": true})),
        Reply::json(
            200,
            &json!({"graph": "default", "revision": 2, "hits": []}),
        ),
        Reply::json(
            200,
            &json!({"graph": "default", "revision": 2, "nodes": []}),
        ),
        Reply::json(
            200,
            &json!({
                "graph": "default",
                "revision": 2,
                "as_of": "2026-12-10T00:00:00Z",
                "hits": [],
                "telemetry": {
                    "deepest_hop": 0, "exhausted": true, "nodes_visited": 1, "edges_walked": 0,
                    "skipped_by_max_nodes": 0, "capped_by_max_nodes": 0, "stopped_by_max_edges": false,
                    "culled_by_score": [], "evicted_by_beam": []
                }
            }),
        ),
    ])
    .await;

    let c = client(&mock);
    c.remember(
        Remember::new("Use PostgreSQL 18.")
            .kind("decision")
            .about("service:api")
            .workspace("backend")
            .relation("depends_on", "ent-1")
            .if_absent()
            .idempotency_key("k-rem"),
    )
    .await
    .unwrap();
    c.correct(
        "mem-old",
        Correct::new("Use PostgreSQL 18 with read replicas.").reason("scaled reads"),
    )
    .await
    .unwrap();
    c.update(
        "mem-1",
        &Update::new()
            .attr("owner", "platform")
            .link(Link::new(LinkKind::Supports, "mem-2"))
            .confirm(true),
    )
    .await
    .unwrap();
    c.retract_with(
        "mem-1",
        &Retract::new()
            .cause(SupersessionCause::Direct)
            .reason("outdated"),
    )
    .await
    .unwrap();
    c.link_with(&LinkEdge::new("mem-1", "depends_on", "mem-2"))
        .await
        .unwrap();
    c.create_entity_with(&Entity::new("service", "billing-api").attr("owner", "platform"))
        .await
        .unwrap();
    c.close_entity("ent-1").await.unwrap();
    c.forget("mem-1").await.unwrap();
    c.search("PostgreSQL").await.unwrap();
    c.list(&NodeQuery::new().about("service:api").workspace("backend"))
        .await
        .unwrap();
    c.neighbors("mem-1").await.unwrap();

    let seen = mock.seen();
    assert_eq!(seen[0].path, "/v1/graphs/default/apply");
    assert_eq!(seen[0].json()["operations"][0]["op"], "write");
    assert_eq!(seen[0].json()["operations"][0]["ref_id"], "m1");
    assert_eq!(
        seen[0].json()["operations"][0]["condition"],
        "if_absent_by_hash"
    );
    assert_eq!(seen[0].json()["operations"][1]["op"], "add_edge");
    assert_eq!(seen[0].json()["operations"][1]["from"], "m1");

    assert_eq!(
        seen[1].json()["operations"][0]["supersedes"],
        json!(["mem-old"])
    );
    assert_eq!(seen[1].json()["operations"][1]["type"], "corrects");
    assert_eq!(seen[1].json()["operations"][1]["to"], "mem-old");

    assert_eq!(seen[2].json()["operations"][0]["op"], "update_attributes");
    assert_eq!(seen[2].json()["operations"][1]["op"], "add_links");
    assert_eq!(seen[2].json()["operations"][2]["op"], "update_lifecycle");
    assert_eq!(seen[2].json()["operations"][2]["confirm"], true);

    assert_eq!(seen[3].json()["operations"][0]["op"], "retract");
    assert_eq!(seen[3].json()["operations"][0]["reason"], "outdated");

    assert_eq!(seen[4].json()["operations"][0]["op"], "add_edge");
    assert_eq!(seen[5].json()["operations"][0]["op"], "add_node");
    assert_eq!(
        seen[5].json()["operations"][0]["properties"]["name"],
        "billing-api"
    );
    assert_eq!(seen[6].json()["operations"][0]["op"], "close_node");
    assert_eq!(seen[7].method, "DELETE");
    assert_eq!(seen[7].path, "/v1/graphs/default/nodes/mem-1");
    assert_eq!(seen[8].path, "/v1/graphs/default/search/lexical");
    assert_eq!(seen[9].path, "/v1/graphs/default/query");
    assert_eq!(seen[9].json()["where"]["entityRef"], "service:api");
    assert_eq!(seen[10].path, "/v1/graphs/default/traverse");
    assert_eq!(seen[10].json()["seeds"], json!(["mem-1"]));
}

#[tokio::test]
async fn remember_states_a_procedure_and_keeps_an_origin_or_status_that_is_given() {
    let mock = Mock::start(vec![
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
        Reply::json(200, &apply_ok()),
    ])
    .await;
    let c = client(&mock);
    let procedure = || Remember::new("Deploy with blue-green.").kind("procedure");
    for req in [
        procedure(),
        procedure().origin("inferred"),
        procedure().status("candidate"),
        Remember::new("Use PostgreSQL 18."),
    ] {
        c.remember(req).await.unwrap_or_else(|e| panic!("{e}"));
    }
    let sent: Vec<_> = mock
        .seen()
        .iter()
        .map(|req| req.json()["operations"][0]["origin"].clone())
        .collect();
    assert_eq!(
        sent,
        [
            json!("explicit"),
            json!("inferred"),
            json!(null),
            json!(null)
        ]
    );
}
