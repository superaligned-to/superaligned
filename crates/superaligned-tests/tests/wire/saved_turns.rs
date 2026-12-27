#![recursion_limit = "256"]

use serde_json::{Value, json};
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

const RULE: &str = "we never run migrations before 6pm, checkout breaks";
const QUESTION: &str = "it's 2pm, can I run the migration now?";

async fn start() -> (Booted, TempDir) {
    let dir = temp_dir("saved-turns-");
    let raw = json!({"database_url": dir.database_url(), "listen_address": "127.0.0.1"});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let opts = BootOpts {
        port: Some(0),
        ..BootOpts::default()
    };
    let live = boot(cfg, opts).await.unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

async fn post(port: u16, target: &str, body: Value) -> Value {
    let host = format!("127.0.0.1:{port}");
    let spec = json!({
        "method": "POST",
        "target": target,
        "headers": [["Host", "{host}"], ["Content-Type", "application/json"]],
        "body": body.to_string(),
    });
    let res = parse(&exchange(port, wire(&spec, &host)).await, &host);
    assert_eq!(res.status, 200, "{target}: {}", res.body);
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}: {}", res.body))
}

async fn remember(port: u16, content: &str) {
    let op = json!({"op": "write", "content": content, "category": "fact", "origin": "explicit"});
    post(
        port,
        "/v1/graphs/default/apply",
        json!({"operations": [op]}),
    )
    .await;
}

async fn save_turns(port: u16, session: &str, turns: &[&str]) {
    let ops: Vec<Value> = turns
        .iter()
        .enumerate()
        .map(|(at, content)| {
            json!({
                "op": "write",
                "content": content,
                "category": "fact",
                "session_key": session,
                "observed_at": format!("2026-12-01T10:00:{at:02}Z"),
                "condition": "if_absent_by_hash",
            })
        })
        .collect();
    let body = json!({"operations": ops, "session_key": session, "agent": "codex"});
    post(port, "/v1/graphs/default/apply", body).await;
}

async fn recall(port: u16, prompt: &str) -> Vec<String> {
    let body = json!({"prompt": prompt, "withMemories": true, "includeContext": false});
    let out = post(port, "/v1/graphs/default/recalls", body).await;
    out["memories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["content"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn saved_questions_never_hide_a_memory_or_come_ahead_of_it() {
    let (live, _dir) = start().await;
    let port = live.port();
    remember(port, RULE).await;
    assert_eq!(recall(port, QUESTION).await, [RULE]);
    for (session, asked) in [
        ("s1", QUESTION),
        ("s2", "it's 3pm, can I run the migration now?"),
        ("s3", "should I run the migration now or later?"),
        ("s4", "it's 2pm, can I run the migration now"),
    ] {
        save_turns(port, session, &[asked]).await;
        assert_eq!(recall(port, QUESTION).await, [RULE], "after {asked}");
    }
    for (session, said) in [
        ("s5", "should I start the migration this afternoon"),
        ("s6", "hey can i run that migration before lunch"),
        ("s7", "tell me if the migration can run now"),
    ] {
        save_turns(port, session, &[said]).await;
        let found = recall(port, QUESTION).await;
        assert_eq!(
            found.first().map(String::as_str),
            Some(RULE),
            "after {said}"
        );
    }

    let hits = post(
        port,
        "/v1/graphs/default/search/lexical",
        json!({"text": QUESTION, "limit": 20}),
    )
    .await;
    assert!(hits.to_string().contains(QUESTION), "{hits}");
    live.stop().await;
}

#[tokio::test]
async fn a_statement_in_a_saved_turn_is_found_ahead_of_the_questions_about_it() {
    let (live, _dir) = start().await;
    let port = live.port();
    let stated = "we never deploy on Fridays";
    let asked = "can you remember that invoices go out on the first Monday?";
    save_turns(port, "s1", &[stated, "Noted.", asked]).await;
    save_turns(
        port,
        "s2",
        &["can I deploy on Friday?", "can we deploy this Friday?"],
    )
    .await;
    assert_eq!(recall(port, "can I deploy on Friday?").await, [stated]);
    assert_eq!(recall(port, stated).await[0], stated);
    assert_eq!(recall(port, "when do invoices go out?").await, [asked]);
    live.stop().await;
}
