use aclp::events::{ContentBlock, InputSubmittedParams};
use aclp::{Client as AclpClient, ClientOptions, Server, ServerOptions};
use serde_json::json;
use superaligned::aclp::{
    ContextItem, ContextReply, RecallConfig, context_result_schema, recall_callbacks,
    recall_for_input,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::support::{Mock, Reply, client};

fn recall_body() -> serde_json::Value {
    json!({
        "context": "Use PostgreSQL for the project datastore.",
        "truncated": false,
        "includedMemories": [{"id": "mem-1"}],
        "omitted": [],
        "settings": {},
        "memories": [{"id": "mem-1", "content": "Use PostgreSQL for the project datastore."}]
    })
}

fn input_event(text: &str, structured: Option<serde_json::Value>) -> InputSubmittedParams {
    InputSubmittedParams {
        session_id: "s-aclp".to_owned(),
        run_id: None,
        agent_id: None,
        content: vec![ContentBlock::Text {
            text: text.to_owned(),
        }],
        structured_content: structured,
    }
}

#[tokio::test]
async fn recall_for_input_calls_default_and_named_graph_endpoints() {
    let mock = Mock::start(vec![
        Reply::json(200, &recall_body()),
        Reply::json(200, &recall_body()),
    ])
    .await;
    let c = client(&mock);

    let reply = recall_for_input(
        &c,
        &input_event("Which datastore do we use?", Some(json!({"repo": "atlas"}))),
        &RecallConfig::new(),
    )
    .await
    .expect("recall succeeds");

    assert_eq!(
        reply,
        ContextReply {
            context: vec![ContextItem::with_id(
                "mem-1",
                "Use PostgreSQL for the project datastore."
            )],
        }
    );

    let graph_reply = recall_for_input(
        &c,
        &input_event("ok", None),
        &RecallConfig::new()
            .graph("ops")
            .limit(3)
            .abstain(false)
            .skip_filler(false),
    )
    .await
    .expect("graph recall succeeds");
    assert_eq!(graph_reply.context.len(), 1);

    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].path, "/v1/recalls");
    assert_eq!(
        seen[0].json(),
        json!({
            "prompt": "Which datastore do we use?",
            "sessionKey": "s-aclp",
            "limit": 8,
            "withMemories": true,
            "workspace": "atlas",
            "abstain": true
        })
    );
    assert_eq!(seen[1].path, "/v1/graphs/ops/recalls");
    assert_eq!(
        seen[1].json(),
        json!({
            "prompt": "ok",
            "sessionKey": "s-aclp",
            "limit": 3,
            "withMemories": true
        })
    );
}

#[tokio::test]
async fn recall_for_input_skips_filler_prompts_without_http_requests() {
    let mock = Mock::start(vec![]).await;
    let reply = recall_for_input(
        &client(&mock),
        &input_event("okay thanks", None),
        &RecallConfig::new(),
    )
    .await
    .expect("filler skips cleanly");
    assert!(reply.context.is_empty());
    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn recall_callbacks_serves_requests_through_aclp_server() {
    let mock = Mock::start(vec![Reply::json(200, &recall_body())]).await;
    let callbacks = recall_callbacks(client(&mock), RecallConfig::new()).expect("callbacks build");
    let server = Server::new(callbacks, ServerOptions::new()).expect("server builds");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind listener");
    let url = format!("http://{}/aclp", listener.local_addr().expect("local addr"));
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(server.serve(listener, async {
        let _ = stopped.await;
    }));

    let aclp_client = AclpClient::new(ClientOptions::new(url)).expect("aclp client");
    let schema = context_result_schema().expect("context schema");
    let reply = aclp_client
        .request(&input_event("Which datastore do we use?", None), &schema)
        .await
        .expect("aclp request");

    assert_eq!(reply.context.len(), 1);
    assert_eq!(reply.context[0].id.as_deref(), Some("mem-1"));
    assert_eq!(
        reply.context[0].content,
        "Use PostgreSQL for the project datastore."
    );

    let _ = stop.send(());
    task.await.expect("server stops cleanly");
}
