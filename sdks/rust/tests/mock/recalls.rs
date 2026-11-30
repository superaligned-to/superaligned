use bfm::{Client, ErrorKind, Recall};
use serde_json::json;

use crate::support::{Mock, Reply, client};

fn result_body() -> serde_json::Value {
    json!({
        "context": "## Relevant memories\n\n- Use PostgreSQL for the project datastore.",
        "truncated": false,
        "includedMemories": [{"id": "mem-c54d", "locator": "memories/a.md"}],
        "omitted": [],
        "degraded": false,
        "seedCount": 1,
        "expandedCount": 0,
        "settings": {"budgetTokens": 4000, "limit": 0, "maxHops": 3, "beamWidth": 16, "minScore": 0.08, "hopDecay": 0.75, "mmrLambda": 0.7},
        "memories": [{"id": "mem-c54d", "content": "Use PostgreSQL for the project datastore."}]
    })
}

#[tokio::test]
async fn run_posts_the_prompt_and_decodes_the_packed_context() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let c = Client::builder(&mock.url).build().unwrap();
    let res = c
        .recalls()
        .run(
            &Recall::new("Which datastore do we use?")
                .trace(true)
                .with_memories(true),
        )
        .await
        .unwrap();
    assert!(res.context.contains("PostgreSQL"));
    assert!(!res.truncated);
    assert!(!res.degraded);
    assert_eq!(res.included_memories[0].id, "mem-c54d");
    assert_eq!(
        res.memories.as_ref().unwrap()[0].content,
        "Use PostgreSQL for the project datastore."
    );
    assert_eq!(res.settings.budget_tokens, Some(4000));
    assert_eq!(res.settings.hop_decay, Some(0.75));
    assert!(res.trace.is_none());
    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/recalls");
    assert!(seen.query_pairs().is_empty());
    assert_eq!(
        seen.json(),
        json!({"prompt": "Which datastore do we use?", "trace": true, "withMemories": true})
    );
}

#[tokio::test]
async fn every_option_reaches_the_wire_in_camel_case() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    client(&mock)
        .recalls()
        .run(
            &Recall::new("p")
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
                .semantic_budget_ms(800)
                .trace(false)
                .include_derived(true)
                .include_source(true)
                .with_memories(false),
        )
        .await
        .unwrap();
    assert_eq!(
        mock.only().json(),
        json!({
            "prompt": "p", "sessionKey": "s1", "asOf": "2026-11-01T00:00:00.000Z", "limit": 5,
            "budgetTokens": 2000, "maxHops": 2, "beamWidth": 8, "maxNodes": 100, "minScore": 0.1,
            "hopDecay": 0.5, "mmrLambda": 0.6, "semanticBudgetMs": 800, "trace": false,
            "includeDerived": true, "includeSource": true, "withMemories": false
        })
    );
}

#[tokio::test]
async fn abstain_and_workspace_reach_the_wire_and_abstain_is_omitted_when_off() {
    let mock = Mock::start(vec![
        Reply::json(200, &result_body()),
        Reply::json(200, &result_body()),
    ])
    .await;
    let c = client(&mock);
    c.recalls()
        .run(&Recall::new("p").workspace("atlas").abstain(true))
        .await
        .unwrap();
    c.recalls()
        .run(&Recall::new("p").abstain(false))
        .await
        .unwrap();
    let seen = mock.seen();
    assert_eq!(
        seen[0].json(),
        json!({"prompt": "p", "workspace": "atlas", "abstain": true})
    );
    assert_eq!(seen[1].json(), json!({"prompt": "p"}));
}

#[tokio::test]
async fn a_trace_decodes_every_stage() {
    let mut body = result_body();
    body["trace"] = json!({
        "lexical": [{"id": "mem-1", "score": 0.9}],
        "vector": [],
        "merged": [{"id": "mem-1", "score": 0.9}],
        "walk": [{"id": "mem-2", "score": 0.5, "hops": 1}],
        "dropped": [{"id": "mem-3", "why": "floor"}],
        "ranked": [{"id": "mem-1", "score": 0.9}],
        "selected": [{"id": "mem-1", "score": 0.9}]
    });
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock)
        .recalls()
        .run(&Recall::new("p").trace(true))
        .await
        .unwrap();
    let trace = res.trace.unwrap();
    assert_eq!(trace.walk[0].hops, Some(1));
    assert_eq!(trace.selected[0].id, "mem-1");
    assert_eq!(trace.dropped.len(), 1);
}

#[tokio::test]
async fn an_empty_recall_is_a_normal_result() {
    let mut body = result_body();
    body["context"] = json!("");
    body["includedMemories"] = json!([]);
    body.as_object_mut().unwrap().remove("memories");
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock)
        .recalls()
        .run(&Recall::new("p"))
        .await
        .unwrap();
    assert!(res.context.is_empty());
    assert!(res.included_memories.is_empty());
    assert!(res.memories.is_none());
}

#[tokio::test]
async fn a_prompt_over_the_limit_is_refused_before_sending() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let err = client(&mock)
        .recalls()
        .run(&Recall::new("x".repeat(1_000_001)))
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
    let err = client(&mock)
        .recalls()
        .run(&Recall::new("my-private-prompt"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
    assert!(!err.to_string().contains("my-private-prompt"));
    assert!(!format!("{err:?}").contains("my-private-prompt"));
}
