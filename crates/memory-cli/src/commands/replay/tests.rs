use super::*;
use crate::args::strs;
use crate::commands::test_http::serve;
use memory_service::env_compat::env_of;

fn fixture(url: &str, prompts: &[&str]) -> (String, String) {
    let h = std::env::temp_dir().join(format!("nm-replay-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(h.join(".memory"));
    let _ = std::fs::write(
        h.join(".memory/harness.json"),
        format!(r#"{{"url":"{url}","namespace":"team"}}"#),
    );
    let proj = h.join("claude/p");
    let _ = std::fs::create_dir_all(&proj);
    let lines: Vec<String> = prompts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            format!(
                r#"{{"type":"user","sessionId":"s1","timestamp":"2026-11-10T10:00:0{i}Z","message":{{"content":"{p}"}}}}"#
            )
        })
        .collect();
    let _ = std::fs::write(proj.join("s1.jsonl"), lines.join("\n"));
    (
        h.to_string_lossy().into_owned(),
        h.join("claude").to_string_lossy().into_owned(),
    )
}

fn args(dir: &str, extra: &[&str]) -> Vec<String> {
    let mut a = vec![
        "--source",
        "claude",
        "--claude-dir",
        dir,
        "--since",
        "2026-11-10T00:00:00Z",
    ];
    a.extend_from_slice(extra);
    strs(&a)
}

fn queue_reply(hash: &str) -> String {
    format!(
        r#"{{"items":[{{"sessionKey":"s1","role":"user","hash":"{hash}","stage":"observed"}}],"nextCursor":null}}"#
    )
}

#[tokio::test]
async fn dry_run_counts_and_never_posts() {
    let hash = compute_hash("first prompt");
    let stub = serve(move |req| {
        if req.starts_with("GET /v1/ingest-queue") {
            (200, queue_reply(&hash))
        } else {
            (500, "{}".to_owned())
        }
    })
    .await;
    let (home, dir) = fixture(&stub.url, &["first prompt", "second prompt"]);
    let r = run_with(&args(&dir, &[]), &home, &env_of([])).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out
            .iter()
            .any(|l| l.contains("user=2 reply=0 tool=0 screened=0 queued=1 send=1"))
    );
    assert!(r.out.last().is_some_and(|l| l.contains("--apply")));
    let reqs = stub.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].contains("stage=observed") && reqs[0].contains("since=2026-11-09T23%3A00"));
}

#[tokio::test]
async fn apply_posts_the_unqueued_turns_with_observed_at_and_a_final_flush() {
    let hash = compute_hash("first prompt");
    let stub = serve(move |req| {
        if req.starts_with("GET /v1/ingest-queue") {
            (200, queue_reply(&hash))
        } else {
            (200, r#"{"extracted":2}"#.to_owned())
        }
    })
    .await;
    let (home, dir) = fixture(
        &stub.url,
        &["first prompt", "second prompt", "third prompt"],
    );
    let r = run_with(&args(&dir, &["--apply", "--json"]), &home, &env_of([])).await;
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    assert!(
        r.out[0].contains(r#""sent":{"sent":2,"failed":0,"extracted":4}"#),
        "{}",
        r.out[0]
    );
    let posts: Vec<String> = stub
        .requests()
        .into_iter()
        .filter(|q| q.starts_with("POST /v1/turns"))
        .collect();
    assert_eq!(posts.len(), 2);
    assert!(posts[0].contains(r#""observedAt":"2026-11-10T10:00:01Z""#));
    assert!(posts[0].contains(r#""flush":false"#));
    assert!(posts[1].contains(r#""flush":true"#));
}

#[tokio::test]
async fn bad_arguments() {
    let e = env_of([]);
    assert_eq!(
        run_with(&strs(&["--bogus"]), "/x", &e).await.err[0],
        "unknown option: --bogus"
    );
    assert_eq!(
        run_with(&[], "/x", &e).await.err[0],
        "--since <ISO instant> is required"
    );
}
