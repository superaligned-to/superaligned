use std::collections::BTreeMap;

use serde_json::{Value, json};
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::temp_dir;

const CASES: &str = include_str!("../../../../fixtures/hook-recall/cases.json");

async fn post(port: u16, target: &str, body: &Value) -> Value {
    let host = format!("127.0.0.1:{port}");
    let spec = json!({
        "method": "POST",
        "target": target,
        "headers": [["Host", "{host}"], ["Content-Type", "application/json"]],
        "body": body.to_string(),
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    assert_eq!(res.status, 200, "{target}: {}", res.body);
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}"))
}

fn shape(answer: &Value, names: &BTreeMap<String, String>) -> Value {
    let ids = |list: &Value| -> Vec<(String, Value)> {
        list.as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                let id = e["id"].as_str().unwrap_or_default();
                let name = names.get(id).map_or(id, String::as_str);
                (name.to_owned(), e["reason"].clone())
            })
            .collect()
    };
    let trace: BTreeMap<&String, Value> = answer["trace"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| match v {
            Value::Array(_) => (k, json!(ids(v))),
            count => (k, count.clone()),
        })
        .collect();
    json!({
        "memories": ids(&answer["memories"]),
        "trace": trace,
        "telemetry": answer["telemetry"],
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn hook_requests_get_the_recorded_compact_answer_and_debug_tools_the_full_one() {
    let cases: Value = serde_json::from_str(CASES).unwrap_or_else(|e| panic!("{e}"));
    let dir = temp_dir("hook-recall-");
    let raw = json!({"database_url": dir.database_url(), "listen_address": "127.0.0.1"});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let opts = BootOpts {
        port: Some(0),
        ..BootOpts::default()
    };
    let live = boot(cfg, opts).await.unwrap_or_else(|e| panic!("{e}"));
    let port = live.port();

    let seed = &cases["seed"];
    let applied = post(
        port,
        "/v1/graphs/default/apply",
        &json!({"operations": seed}),
    )
    .await;
    let names: BTreeMap<String, String> = applied["results"]
        .as_array()
        .into_iter()
        .flatten()
        .zip(seed.as_array().into_iter().flatten())
        .filter_map(|(res, op)| {
            Some((
                res["id"].as_str()?.to_owned(),
                op["ref_id"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let recorded = BTreeMap::new();

    for kind in ["prompt", "tool"] {
        let case = &cases[kind];
        let mut req = case["request"].clone();
        let compact = post(port, "/v1/graphs/default/recalls", &req).await;
        assert_eq!(
            shape(&compact, &names),
            shape(&case["compact"], &recorded),
            "{kind}"
        );

        req["fullTrace"] = json!(true);
        let full = post(port, "/v1/graphs/default/recalls", &req).await;
        assert_eq!(
            shape(&full, &names),
            shape(&case["full"], &recorded),
            "{kind}"
        );
    }

    let call = post(
        port,
        "/mcp",
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "recall", "arguments": {
                "prompt": cases["prompt"]["request"]["prompt"],
                "workspace": "billing",
                "withMemories": true,
                "includeContext": false,
                "trace": true
            }}
        }),
    )
    .await;
    let text = call["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{call}"));
    let answer: Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"));
    assert_eq!(
        shape(&answer, &names)["trace"],
        shape(&cases["prompt"]["full"], &recorded)["trace"]
    );
}
