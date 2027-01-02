use superaligned_engine::core::compat::Env;

use super::*;
use crate::args::strs;
use crate::commands::test_http;

fn temp_sys(tag: &str) -> Sys {
    let dir = std::env::temp_dir().join(format!(
        "sa-worker-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let h = dir.to_string_lossy().into_owned();
    Sys {
        home: h.clone(),
        cwd: h,
        env: Env::new(),
    }
}

fn port_of(url: &str) -> u16 {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.port())
        .unwrap_or(0)
}

#[tokio::test]
async fn status_handles_missing_config_and_live_healthz_with_spool_counts() {
    let sys = temp_sys("status");
    let missing = run_worker(&strs(&["status"]), None, &sys).await;
    assert_eq!(missing.exit_code, 0, "{:?}", missing.err);
    let text = missing.out.join("\n");
    assert!(text.contains("(missing)"), "{text}");
    assert!(
        text.contains(PASSTHROUGH_WARNING) || text.contains("worker: running"),
        "{text}"
    );

    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\ndefault_graph = \"default\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let passthrough = run_worker(&strs(&["status"]), None, &sys).await;
    assert_eq!(passthrough.exit_code, 0, "{:?}", passthrough.err);
    let pt_text = passthrough.out.join("\n");
    assert!(pt_text.contains(PASSTHROUGH_WARNING), "{pt_text}");

    let worker_srv = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                json!({
                    "ok": true,
                    "version": "0.2.1",
                    "provider": "openai",
                    "model": "openai/gpt-4.1-mini",
                    "default_graph": "work",
                    "spool_sessions": 1,
                    "spool_turns": 2,
                    "failed_turns": 1
                })
                .to_string(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let port = port_of(&worker_srv.url);

    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = {port}\naclp_token = \"tok-a\"\nprovider = \"openai\"\nllm_base_url = \"https://openrouter.ai/api/v1\"\nllm_model = \"openai/gpt-4.1-mini\"\nllm_api_key = \"sk-secret\"\ndefault_graph = \"work\"\n\n[workspace_graphs]\n\"/tmp/a\" = \"work\"\n\n[agent_graphs]\n\"main\" = \"personal\"\n\"ops\" = \"work\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        spool_dir.join("spool.jsonl"),
        "{\"session\":\"s1\",\"id\":\"1\",\"role\":\"user\",\"content\":\"hi\",\"at\":\"2026-12-01T00:00:00Z\"}\n{\"session\":\"s1\",\"id\":\"2\",\"role\":\"assistant\",\"content\":\"yo\",\"at\":\"2026-12-01T00:00:01Z\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        spool_dir.join("failed.jsonl"),
        "{\"session\":\"s2\",\"id\":\"3\",\"role\":\"user\",\"content\":\"err\",\"at\":\"2026-12-01T00:00:02Z\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let status = run_worker(&strs(&["status"]), None, &sys).await;
    assert_eq!(status.exit_code, 0, "{:?}", status.err);
    let out = status.out.join("\n");
    assert!(out.contains("worker: running (version 0.2.1)"), "{out}");
    assert!(
        out.contains("provider: openai (model: openai/gpt-4.1-mini)"),
        "{out}"
    );
    assert!(out.contains("default graph: work"), "{out}");
    assert!(out.contains("graphs by project: 1, by agent: 2"), "{out}");
    assert!(out.contains("waiting: 1 session(s), 2 turn(s)"), "{out}");
    assert!(
        out.contains("failed: 1 failed turn(s) across 1 session(s)"),
        "{out}"
    );
    assert!(!out.contains("sk-secret"), "{out}");
    assert!(!out.contains("tok-a"), "{out}");
    assert!(worker_srv.requests().iter().any(|r| {
        r.to_ascii_lowercase()
            .contains("authorization: bearer tok-a")
    }));

    let status_json = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(status_json.exit_code, 0, "{:?}", status_json.err);
    let doc: Value =
        serde_json::from_str(&status_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["daemon"], "running");
    assert_eq!(doc["provider"], "openai");
    assert_eq!(doc["spool_sessions"], 1);
    assert_eq!(doc["spool_turns"], 2);
    assert_eq!(doc["failed_turns"], 1);
    assert_eq!(doc["workspace_routes"], 1);
    assert_eq!(doc["agent_routes"], 2);
    assert!(!status_json.out.join("\n").contains("sk-secret"));

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn failed_recalls_are_shown_only_when_there_are_some() {
    let sys = temp_sys("recall-failures");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    for (count, shown) in [(json!(124), true), (json!(0), false), (Value::Null, false)] {
        let mut health = json!({"ok": true, "version": "0.6.38", "provider": "openai"});
        if !count.is_null() {
            health["recall_failures"] = count.clone();
        }
        let worker = test_http::serve(move |req| {
            if req.starts_with("GET /healthz ") {
                (200, health.to_string())
            } else {
                (404, "{}".to_owned())
            }
        })
        .await;
        std::fs::write(
            sa_dir.join("worker.toml"),
            format!(
                "server_url = \"http://127.0.0.1:1\"\naclp_port = {}\n",
                port_of(&worker.url)
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let status = run_worker(&strs(&["status"]), None, &sys)
            .await
            .out
            .join("\n");
        assert!(status.contains("worker: running"), "{status}");
        assert_eq!(
            status.contains("failed recalls: 124 in the last 24 hours"),
            shown,
            "{status}"
        );
        assert_eq!(status.contains("failed recalls"), shown, "{status}");
        let as_json = run_worker(&strs(&["status", "--json"]), None, &sys).await;
        let doc: Value =
            serde_json::from_str(&as_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(doc["recall_failures"], count);
        let doctor = doctor_report_in(&sys.home, &sys.env).await.join("\n");
        assert_eq!(
            doctor.contains("worker: warning: 124 recall(s) failed in the last 24 hours"),
            shown,
            "{doctor}"
        );
        assert_eq!(doctor.contains("recall(s) failed"), shown, "{doctor}");
    }
    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn setup_preserves_existing_routing_tables_and_tokens() {
    let sys = temp_sys("setup");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let wpath = sa_dir.join("worker.toml");
    std::fs::write(
        &wpath,
        "server_url = \"http://127.0.0.1:9999\"\ntoken = \"srv-tok\"\naclp_port = 9788\naclp_listen_address = \"127.0.0.1\"\naclp_token = \"aclp-tok\"\ndefault_graph = \"default\"\n\n[workspace_graphs]\n\"/Users/me/work\" = \"work\"\n\n[agent_graphs]\n\"bot\" = \"ops\"\n\n[graph_instructions]\nwork = \"extract decisions\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let res = run_worker(
        &strs(&[
            "setup",
            "--provider",
            "openai",
            "--llm-base-url",
            "https://openrouter.ai/api/v1",
            "--llm-model",
            "openai/gpt-4.1-mini",
            "--llm-api-key",
            "sk-or-123",
            "--default-graph",
            "work",
            "--allow-dm-in-groups",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    assert!(!res.out.join("\n").contains("sk-or-123"));
    assert!(res.out.join("\n").contains("superaligned start --again"));

    let raw = std::fs::read_to_string(&wpath).unwrap_or_default();
    assert!(
        raw.contains("server_url = \"http://127.0.0.1:9999\""),
        "{raw}"
    );
    assert!(raw.contains("token = \"srv-tok\""), "{raw}");
    assert!(raw.contains("aclp_port = 9788"), "{raw}");
    assert!(raw.contains("aclp_token = \"aclp-tok\""), "{raw}");
    assert!(raw.contains("provider = \"openai\""), "{raw}");
    assert!(raw.contains("llm_model = \"openai/gpt-4.1-mini\""), "{raw}");
    assert!(raw.contains("default_graph = \"work\""), "{raw}");
    assert!(raw.contains("allow_dm_in_groups = true"), "{raw}");
    assert!(raw.contains("[workspace_graphs]"), "{raw}");
    assert!(raw.contains("[agent_graphs]"), "{raw}");
    assert!(raw.contains("[graph_instructions]"), "{raw}");

    let off = run_worker(&strs(&["setup", "--allow-dm-in-groups=false"]), None, &sys).await;
    assert_eq!(off.exit_code, 0, "{:?}", off.err);
    let raw2 = std::fs::read_to_string(&wpath).unwrap_or_default();
    assert!(raw2.contains("allow_dm_in_groups = false"), "{raw2}");
    assert!(raw2.contains("provider = \"openai\""), "{raw2}");

    let bak = format!(
        "{}.memory-bak",
        crate::harness::aclp::worker_config_path(&sys.home).display()
    );
    assert!(!Path::new(&bak).exists());
    let moved = run_worker(&strs(&["setup", "--provider", "codex"]), None, &sys).await;
    assert_eq!(moved.exit_code, 0, "{:?}", moved.err);
    assert_eq!(std::fs::read_to_string(&bak).ok(), Some(raw2));
    let out = moved.out.join("\n");
    assert!(out.contains(&bak), "{out}");
    assert!(!out.contains("sk-or-123"), "{out}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn check_verifies_server_worker_readyz_and_openai_provider() {
    let sys = temp_sys("check");
    let server = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                r#"{"status":"ok","product":"superaligned"}"#.to_owned(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let llm = test_http::serve(|req| {
        if req.starts_with("GET /v1/models ") {
            (200, r#"{"data":[]}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let worker = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                r#"{"ok":true,"version":"0.2.1","provider":"openai"}"#.to_owned(),
            )
        } else if req.starts_with("GET /readyz ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"{}\"\naclp_port = {}\nprovider = \"openai\"\nllm_base_url = \"{}/v1\"\nllm_model = \"gpt-4.1-mini\"\ndefault_graph = \"default\"\n",
            server.url,
            port_of(&worker.url),
            llm.url
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let ok = run_worker(&strs(&["check"]), None, &sys).await;
    assert_eq!(ok.exit_code, 0, "out={:?} err={:?}", ok.out, ok.err);
    let text = ok.out.join("\n");
    assert!(text.contains("server: reachable"), "{text}");
    assert!(text.contains("worker healthz: ok"), "{text}");
    assert!(text.contains("worker readyz: ready"), "{text}");
    assert!(text.contains("provider: openai reachable"), "{text}");

    let unready = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else if req.starts_with("GET /readyz ") {
            (503, r#"{"ok":false,"error":"engine down"}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"{}\"\naclp_port = {}\nprovider = \"openai\"\nllm_base_url = \"{}/v1\"\nllm_model = \"gpt-4.1-mini\"\n",
            server.url,
            port_of(&unready.url),
            llm.url
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let fail = run_worker(&strs(&["check"]), None, &sys).await;
    assert_eq!(fail.exit_code, 1);
    assert!(
        fail.err.iter().any(|l| l.contains("engine down")),
        "{:?}",
        fail.err
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn logs_and_retry_operate_on_log_file_and_failed_spool() {
    let sys = temp_sys("logs-retry");
    let missing_logs = run_worker(&strs(&["logs"]), None, &sys).await;
    assert_eq!(missing_logs.exit_code, 0);
    assert!(missing_logs.out[0].contains("no worker log found"));

    let log_file = worker_log_path(&sys.home);
    if let Some(p) = Path::new(&log_file).parent() {
        std::fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
    }
    let all_lines: Vec<String> = (1..=65).map(|i| format!("line{i}")).collect();
    std::fs::write(&log_file, format!("{}\n", all_lines.join("\n")))
        .unwrap_or_else(|e| panic!("{e}"));
    let default_tail = run_worker(&strs(&["logs"]), None, &sys).await;
    assert_eq!(default_tail.exit_code, 0, "{:?}", default_tail.err);
    assert_eq!(default_tail.out.len(), 50);
    assert_eq!(default_tail.out.first().map(String::as_str), Some("line16"));
    assert_eq!(default_tail.out.last().map(String::as_str), Some("line65"));

    let tail = run_worker(&strs(&["logs", "--lines", "2"]), None, &sys).await;
    assert_eq!(tail.exit_code, 0, "{:?}", tail.err);
    assert_eq!(tail.out, vec!["line64", "line65"]);

    let full = run_worker(&strs(&["logs", "--all"]), None, &sys).await;
    assert_eq!(full.exit_code, 0, "{:?}", full.err);
    assert_eq!(full.out, all_lines);

    let empty_retry = run_worker(&strs(&["retry"]), None, &sys).await;
    assert_eq!(empty_retry.exit_code, 0);
    assert_eq!(empty_retry.out, vec!["no failed turns to retry"]);

    let spool_dir = Path::new(&sys.home).join(".superaligned").join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        Path::new(&sys.home)
            .join(".superaligned")
            .join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let dup_line = r#"{"session":"s1","id":"t1","role":"user","content":"already","at":"2026-12-01T00:00:00Z"}"#;
    let new_line1 = r#"{"session":"s1","id":"t2","role":"user","content":"retry1","at":"2026-12-01T00:00:01Z"}"#;
    let new_line2 = r#"{"session":"s2","retries":3,"id":"t3","role":"assistant","content":"retry2","at":"2026-12-01T00:00:02Z"}"#;
    std::fs::write(spool_dir.join("spool.jsonl"), format!("{dup_line}\n"))
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        spool_dir.join("failed.jsonl"),
        format!("{dup_line}\n{new_line1}\n{new_line1}\n{new_line2}\n"),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let retried = run_worker(&strs(&["retry"]), None, &sys).await;
    assert_eq!(retried.exit_code, 0, "{:?}", retried.err);
    let out = retried.out.join("\n");
    assert!(
        out.contains("re-queued 2 turn(s) across 2 session(s)"),
        "{out}"
    );
    assert!(out.contains("skipped 2 duplicate turn(s)"), "{out}");
    assert!(out.contains("hint: "), "{out}");

    let spool_after = std::fs::read_to_string(spool_dir.join("spool.jsonl")).unwrap_or_default();
    assert_eq!(spool_after.lines().count(), 3, "{spool_after}");
    assert!(spool_after.contains("retry2"), "{spool_after}");
    assert!(!spool_after.contains("retries"), "{spool_after}");
    let failed_after = std::fs::read_to_string(spool_dir.join("failed.jsonl")).unwrap_or_default();
    assert!(failed_after.is_empty(), "{failed_after}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn retry_asks_the_running_worker_to_requeue_and_leaves_files_alone() {
    let sys = temp_sys("retry-live");
    let worker = test_http::serve(|req| {
        if req.starts_with("POST /retry ") && req.contains("Bearer live-aclp-token") {
            (200, r#"{"turns":2,"sessions":1,"duplicates":1}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = {}\naclp_token = \"live-aclp-token\"\n",
            port_of(&worker.url)
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let failed = r#"{"session":"s1","id":"t2","role":"user","content":"retry1","at":"2026-12-01T00:00:01Z"}"#;
    std::fs::write(spool_dir.join("failed.jsonl"), format!("{failed}\n"))
        .unwrap_or_else(|e| panic!("{e}"));

    let retried = run_worker(&strs(&["retry"]), None, &sys).await;
    assert_eq!(retried.exit_code, 0, "{:?}", retried.err);
    assert_eq!(
        retried.out,
        vec![
            "re-queued 2 turn(s) across 1 session(s) in the running worker",
            "skipped 1 duplicate turn(s)"
        ]
    );
    assert_eq!(worker.requests().len(), 1);
    assert!(!spool_dir.join("spool.jsonl").exists());
    assert_eq!(
        std::fs::read_to_string(spool_dir.join("failed.jsonl")).unwrap_or_default(),
        format!("{failed}\n")
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[cfg(unix)]
#[tokio::test]
async fn retry_without_a_running_worker_writes_a_private_spool() {
    let sys = temp_sys("retry-private");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(sa_dir.join("worker.toml"), "aclp_port = 1\n").unwrap_or_else(|e| panic!("{e}"));
    let failed = r#"{"session":"s1","id":"t2","role":"user","content":"retry1","at":"2026-12-01T00:00:01Z"}"#;
    std::fs::write(spool_dir.join("failed.jsonl"), failed).unwrap_or_else(|e| panic!("{e}"));

    let retried = run_worker(&strs(&["retry"]), None, &sys).await;
    assert_eq!(retried.exit_code, 0, "{:?}", retried.err);
    let spool = spool_dir.join("spool.jsonl");
    assert_eq!(crate::platform::mode(&spool), Some(0o600));

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn retry_leaves_files_alone_when_a_running_worker_refuses_or_is_slow() {
    let sys = temp_sys("retry-refused");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    let failed = "{\"session\":\"s1\",\"id\":\"t2\",\"role\":\"user\",\"content\":\"retry1\",\"at\":\"2026-12-01T00:00:01Z\"}\n";
    std::fs::write(spool_dir.join("failed.jsonl"), failed).unwrap_or_else(|e| panic!("{e}"));
    let retry = async |port: u16| {
        let cfg = format!("server_url = \"http://127.0.0.1:8787\"\naclp_port = {port}\n");
        std::fs::write(sa_dir.join("worker.toml"), cfg).unwrap_or_else(|e| panic!("{e}"));
        let res = run_worker(&strs(&["retry"]), None, &sys).await;
        assert_eq!(res.exit_code, 1, "{:?}", res.out);
        assert!(!spool_dir.join("spool.jsonl").exists());
        assert_eq!(
            std::fs::read_to_string(spool_dir.join("failed.jsonl")).unwrap_or_default(),
            failed
        );
        res.err.join("\n")
    };

    for status in [401, 403, 404, 500] {
        let worker = test_http::serve(move |_| (status, "{}".to_owned())).await;
        let err = retry(port_of(&worker.url)).await;
        assert!(err.contains(&format!("HTTP {status}")), "{err}");
        assert!(err.contains("start --again"), "{err}");
        assert!(err.contains("stop the worker"), "{err}");
    }

    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let port = silent.local_addr().map_or(0, |a| a.port());
    let err = retry(port).await;
    assert!(err.contains("may still finish"), "{err}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_waits_longer_than_windows_needs_to_refuse_a_connection() {
    let sys = temp_sys("retry-late");
    let worker = test_http::serve(|_| {
        std::thread::sleep(std::time::Duration::from_millis(2500));
        (200, r#"{"turns":1,"sessions":1,"duplicates":0}"#.to_owned())
    })
    .await;
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    let cfg = format!("aclp_port = {}\n", port_of(&worker.url));
    std::fs::write(sa_dir.join("worker.toml"), cfg).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(spool_dir.join("failed.jsonl"), "{}\n").unwrap_or_else(|e| panic!("{e}"));

    let retried = run_worker(&strs(&["retry"]), None, &sys).await;
    assert_eq!(retried.exit_code, 0, "{:?}", retried.err);
    assert!(
        retried.out[0].contains("in the running worker"),
        "{:?}",
        retried.out
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn doctor_report_surfaces_health_passthrough_and_failed_spool_warnings() {
    let sys = temp_sys("doctor");
    let missing = doctor_report(&sys.home).await;
    assert!(missing[0].contains("no config"), "{missing:?}");

    let worker = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                r#"{"ok":true,"version":"0.2.1","provider":"passthrough"}"#.to_owned(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = {}\nprovider = \"passthrough\"\n",
            port_of(&worker.url)
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        spool_dir.join("failed.jsonl"),
        "{\"session\":\"s1\",\"id\":\"t1\",\"role\":\"user\",\"content\":\"x\",\"at\":\"2026-12-01T00:00:00Z\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let lines = doctor_report(&sys.home).await;
    let joined = lines.join("\n");
    assert!(joined.contains("worker: healthy v0.2.1"), "{joined}");
    assert!(
        joined.contains(&format!(
            "worker: warning: superaligned-worker v0.2.1 does not match superaligned v{}",
            env!("CARGO_PKG_VERSION")
        )),
        "{joined}"
    );
    assert!(joined.contains("superaligned config learning"), "{joined}");
    assert!(joined.contains("failed: 1 session(s)"), "{joined}");
    assert!(joined.contains("superaligned doctor --retry"), "{joined}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn ignored_memories_surface_offline_in_worker_status_and_doctor() {
    let sys = temp_sys("ignored-memories");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let state_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&state_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"passthrough\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let now = chrono::Utc::now().timestamp();
    let payload = serde_json::json!({
        "items": {
            "m-noise": {
                "injected_count": 25,
                "used_count": 0,
                "cooldown_started_at": now,
                "label": "unused global rule",
                "workspace": "billing",
                "pinned": false
            },
            "m-pin": {
                "injected_count": 50,
                "used_count": 0,
                "cooldown_started_at": now,
                "label": "pinned rule",
                "workspace": null,
                "pinned": true
            }
        }
    });
    std::fs::write(
        state_dir.join("usefulness.json"),
        serde_json::to_string(&payload).unwrap_or_else(|e| panic!("{e}")),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let verbose = run_worker(&["status".to_owned(), "--verbose".to_owned()], None, &sys).await;
    assert_eq!(verbose.exit_code, 0, "{:?}", verbose.err);
    let verbose_text = verbose.out.join("\n");
    assert!(verbose_text.contains("ignored memories:"), "{verbose_text}");
    assert!(verbose_text.contains("m-noise"), "{verbose_text}");
    assert!(verbose_text.contains("25x injected"), "{verbose_text}");
    assert!(!verbose_text.contains("m-pin"), "{verbose_text}");

    let as_json = run_worker(&["status".to_owned(), "--json".to_owned()], None, &sys).await;
    assert_eq!(as_json.exit_code, 0, "{:?}", as_json.err);
    let doc: serde_json::Value =
        serde_json::from_str(&as_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    let items = doc["ignored_memories"]
        .as_array()
        .unwrap_or_else(|| panic!("expected ignored_memories: {doc}"));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "m-noise");
    assert_eq!(items[0]["cooling_down"], true);

    let doc_lines = doctor_report_in(&sys.home, &sys.env).await;
    assert!(
        doc_lines
            .iter()
            .any(|l| l.contains("chronically ignored memory")),
        "{doc_lines:?}"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn version_mismatch_warning_fires_only_when_versions_differ() {
    assert_eq!(
        diagnostics::version_mismatch_warning("0.5.5", "v0.5.5"),
        None
    );
    let warn = diagnostics::version_mismatch_warning("0.3.2", "0.5.5").unwrap_or_default();
    assert!(
        warn.contains("v0.3.2 does not match superaligned v0.5.5"),
        "{warn}"
    );
}

#[test]
fn superaligned_env_vars_override_worker_toml_and_legacy_fallbacks() {
    let sys = temp_sys("env-overrides");
    let mut env = Env::new();
    env.insert(
        "SUPERALIGNED_URL".to_owned(),
        "http://127.0.0.1:18787".to_owned(),
    );
    env.insert("SUPERALIGNED_TOKEN".to_owned(), "srv-env".to_owned());
    env.insert("SUPERALIGNED_WORKER_TOKEN".to_owned(), "wk-env".to_owned());
    env.insert("SUPERALIGNED_GRAPH".to_owned(), "eng".to_owned());

    let summary = load_worker_config_summary_in(&sys.home, &env).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(summary.server_url, "http://127.0.0.1:18787");
    assert_eq!(summary.token.stored().as_deref(), Some("srv-env"));
    assert_eq!(summary.aclp_token.as_deref(), Some("wk-env"));
    assert_eq!(summary.default_graph, "eng");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn status_and_doctor_flag_routed_graphs_worker_log_errors_and_missing_hooks() {
    let sys = temp_sys("diagnostics");
    let server = test_http::serve(|req| {
        if !req
            .to_ascii_lowercase()
            .contains("authorization: bearer srv-tok-42")
        {
            return (401, r#"{"error":"unauthorized"}"#.to_owned());
        }
        if req.starts_with("GET /v1/graphs/missing_graph/stats ") {
            (
                404,
                r#"{"error":"graph missing_graph does not exist"}"#.to_owned(),
            )
        } else if req.starts_with("GET /v1/graphs/empty_graph/stats ") {
            (
                200,
                json!({
                    "graph": "empty_graph",
                    "revision": 0,
                    "nodes": 0,
                    "edges": 0
                })
                .to_string(),
            )
        } else if req.starts_with("GET /v1/graphs/active_graph/stats ") {
            (
                200,
                json!({
                    "graph": "active_graph",
                    "revision": 5,
                    "nodes": 12,
                    "edges": 8
                })
                .to_string(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;

    let worker_srv = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                r#"{"ok":true,"version":"0.2.1","provider":"openai","model":"gpt-4.1-mini"}"#
                    .to_owned(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;

    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"{}\"\ntoken = \"srv-tok-42\"\naclp_port = {}\nprovider = \"openai\"\nllm_base_url = \"https://openrouter.ai/api/v1\"\nllm_model = \"gpt-4.1-mini\"\ndefault_graph = \"active_graph\"\n\n[workspaces]\n\"/tmp/one\" = \"missing_graph\"\n\n[workspace_graphs]\n\"/tmp/two\" = \"empty_graph\"\n\"/tmp/three\" = \"\"\n\n[agent_graphs]\n\"main\" = \"active_graph\"\n",
            server.url,
            port_of(&worker_srv.url)
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let ag_cfg = Path::new(&sys.home).join(".gemini").join("config");
    std::fs::create_dir_all(&ag_cfg).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        ag_cfg.join("mcp_config.json"),
        r#"{"mcpServers":{"superaligned":{"disabled":false,"serverUrl":"http://127.0.0.1:8787/mcp"}}}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let log_file = worker_log_path(&sys.home);
    if let Some(parent) = Path::new(&log_file).parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(
        &log_file,
        concat!(
            "superaligned-worker listening on 127.0.0.1:8788\n",
            "superaligned-worker started with provider openai\n",
            "superaligned-worker ready (connection ok)\n",
            "flushed 4 turns for session s0\n",
            "superaligned-worker: session s1: parse extraction JSON: expected value\n",
            "superaligned-worker: session s2: upstream returned status 502 bad gateway\n",
            "superaligned-worker: session s3: request timed out after 30s\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let status = run_worker(&strs(&["status"]), None, &sys).await;
    assert_eq!(status.exit_code, 0, "{:?}", status.err);
    let human = status.out.join("\n");
    assert!(
        human.contains("routed graph 'active_graph': 12 node(s), 8 edge(s) (rev 5)"),
        "{human}"
    );
    assert!(
        !human.contains("warning: routed graph 'active_graph'"),
        "{human}"
    );
    assert!(
        human.contains("warning: routed graph 'missing_graph' does not exist on server"),
        "{human}"
    );
    assert!(
        human.contains("warning: routed graph 'empty_graph' has 0 nodes (zero writes recorded)"),
        "{human}"
    );
    assert!(
        human.contains(
            "has 3 recent error(s); last: superaligned-worker: session s3: request timed out after 30s"
        ),
        "{human}"
    );
    assert!(
        human.contains(
            "warning: antigravity has the tools but no hooks (run: superaligned connect antigravity)"
        ),
        "{human}"
    );

    let status_json = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(status_json.exit_code, 0, "{:?}", status_json.err);
    let doc: Value =
        serde_json::from_str(&status_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["log_errors"], 3);
    assert_eq!(
        doc["last_log_error"],
        "superaligned-worker: session s3: request timed out after 30s"
    );
    assert_eq!(doc["missing_aclp_hooks"], json!(["antigravity"]));
    assert_eq!(
        doc["routed_graphs"],
        json!([
            {
                "graph": "active_graph",
                "state": "active",
                "nodes": 12,
                "edges": 8,
                "revision": 5
            },
            {
                "graph": "empty_graph",
                "state": "empty"
            },
            {
                "graph": "missing_graph",
                "state": "missing"
            }
        ])
    );

    let doctor = doctor_report_in(&sys.home, &sys.env).await;
    let doc_text = doctor.join("\n");
    assert!(
        doc_text.contains("worker: warning: routed graph 'missing_graph' does not exist on server"),
        "{doc_text}"
    );
    assert!(
        doc_text.contains(
            "worker: warning: routed graph 'empty_graph' has 0 nodes (zero writes recorded)"
        ),
        "{doc_text}"
    );
    assert!(
        !doc_text.contains("worker: warning: routed graph 'active_graph'"),
        "{doc_text}"
    );
    assert!(
        doc_text.contains(
            "has 3 recent error(s); last: superaligned-worker: session s3: request timed out after 30s"
        ),
        "{doc_text}"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn inspect_worker_log_counts_only_errors_since_the_last_worker_start() {
    let sys = temp_sys("log-since-start");
    let state_dir = Path::new(&sys.home).join(".superaligned").join("worker");
    let primary = worker_log_path(&sys.home);
    if let Some(parent) = Path::new(&primary).parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(
        &primary,
        concat!(
            "superaligned-worker: session s1: error: codex exited with exit status: 1: \n",
            "superaligned-worker: session s1: gave up after 3 attempts; turns kept in failed.jsonl\n",
            "superaligned-worker: started v0.5.6 pid 41 on 127.0.0.1:8788\n",
            "superaligned-worker: session s2: request timed out after 30s\n",
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let summary = inspect_worker_log(&sys.home, &state_dir.to_string_lossy());
    assert_eq!(summary.error_count, 1);
    assert_eq!(
        summary.last_error.as_deref(),
        Some("superaligned-worker: session s2: request timed out after 30s")
    );

    std::fs::write(
        &primary,
        "superaligned-worker: session s1: gave up after 3 attempts; turns kept in failed.jsonl\nsuperaligned-worker: started v0.5.7 pid 42 on 127.0.0.1:8788\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let clean = inspect_worker_log(&sys.home, &state_dir.to_string_lossy());
    assert_eq!(clean.error_count, 0);

    std::fs::write(
        &primary,
        concat!(
            "superaligned-worker: started v0.6.53 pid 43 on 127.0.0.1:8788\n",
            "2026-12-30T10:00:00.000Z superaligned-worker: session s1: error: codex exited with exit status: 1\n",
            "2026-12-30T10:05:00.000Z superaligned-worker: started v0.6.54 pid 44 on 127.0.0.1:8788\n",
            "2026-12-30T10:06:00.000Z superaligned-worker: session s3: request timed out after 30s\n",
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let timed = inspect_worker_log(&sys.home, &state_dir.to_string_lossy());
    assert_eq!(timed.error_count, 1);
    assert_eq!(
        timed.last_error.as_deref(),
        Some(
            "2026-12-30T10:06:00.000Z superaligned-worker: session s3: request timed out after 30s"
        )
    );
    assert_eq!(diagnostics::worker_log_warning(&clean, true), None);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn inspect_worker_log_falls_back_to_state_dir_and_routed_graphs_handles_unavailable() {
    let sys = temp_sys("fallback-log");
    let state_dir = Path::new(&sys.home).join(".superaligned").join("worker");
    std::fs::create_dir_all(&state_dir).unwrap_or_else(|e| panic!("{e}"));

    let primary = worker_log_path(&sys.home);
    if let Some(parent) = Path::new(&primary).parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(
        &primary,
        "superaligned-worker listening on 127.0.0.1:8788\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        state_dir.join("worker.log"),
        "superaligned-worker: session s9: failed to write batch (connection refused)\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let summary = inspect_worker_log(&sys.home, &state_dir.to_string_lossy());
    assert_eq!(summary.error_count, 1);
    assert_eq!(
        summary.last_error.as_deref(),
        Some("superaligned-worker: session s9: failed to write batch (connection refused)")
    );
    assert_eq!(
        summary.path.as_deref(),
        Some(state_dir.join("worker.log").to_string_lossy().as_ref())
    );

    let auth_fail_srv = test_http::serve(|_| (401, r#"{"error":"unauthorized"}"#.to_owned())).await;
    let unavail =
        inspect_routed_graphs(&auth_fail_srv.url, &Bearer::None, &["work".to_owned()]).await;
    assert_eq!(
        unavail,
        Some(vec![RoutedGraphStatus {
            graph: "work".to_owned(),
            state: RoutedGraphState::Unavailable {
                reason: "HTTP 401".to_owned()
            }
        }])
    );

    let empty_probe = inspect_routed_graphs("http://127.0.0.1:1", &Bearer::None, &[]).await;
    assert_eq!(empty_probe, None);

    let unreachable = inspect_routed_graphs(
        "http://127.0.0.1:1",
        &Bearer::None,
        &["a".to_owned(), "b".to_owned()],
    )
    .await;
    assert_eq!(unreachable, None);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[cfg(unix)]
fn test_exit_status(code: i32) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(code << 8)
}

#[cfg(windows)]
fn test_exit_status(code: i32) -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(u32::try_from(code).unwrap_or(1))
}

#[test]
fn worker_check_failure_strips_duplicate_prefix_and_falls_back_cleanly() {
    assert_eq!(
        format_worker_check_failure(
            test_exit_status(1),
            b"failed: opencode exited with exit status: 1: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash\n",
            b"provider: opencode CLI, model varco/deepseek-v4.1-flash\n",
        ),
        "superaligned-worker check failed: opencode exited with exit status: 1: provider.no-route: Model unavailable: varco/deepseek-v4.1-flash"
    );
    assert_eq!(
        format_worker_check_failure(test_exit_status(1), b"", b"provider failed on stdout\n"),
        "superaligned-worker check failed: provider failed on stdout"
    );
    let blank = format_worker_check_failure(test_exit_status(1), b"   \n", b"");
    assert!(
        blank.starts_with("superaligned-worker check failed: exited with "),
        "{blank}"
    );
}

#[tokio::test]
async fn status_displays_live_features_and_curator_metrics_and_redacts_api_keys() {
    let sys = temp_sys("status-features");
    let worker_srv = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                json!({
                    "ok": true,
                    "version": "0.3.2",
                    "provider": "openai",
                    "model": "gpt-4.1-mini",
                    "default_graph": "default",
                    "spool_sessions": 0,
                    "spool_turns": 0,
                    "failed_turns": 0,
                    "features": {
                        "curator": "async",
                        "mid_turn_injection": true,
                        "session_dedup": true,
                        "strict_workspace": false,
                        "min_relevance": 0.5,
                        "inject_max_items": 5,
                        "inject_max_tokens": 750
                    },
                    "curator": {
                        "mode": "async",
                        "runs": 14,
                        "queued": 9,
                        "delivered": 7,
                        "dropped_ungrounded": 2,
                        "dropped_dedup": 1,
                        "errors": 1,
                        "timeouts": 0
                    }
                })
                .to_string(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let port = port_of(&worker_srv.url);
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let curator_secret = "sk-curator-live-secret-555";
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"http://127.0.0.1:1\"\naclp_port = {port}\nprovider = \"openai\"\nllm_base_url = \"https://api.openai.com/v1\"\nllm_model = \"gpt-4.1-mini\"\nllm_api_key = \"sk-primary-555\"\n\n[curator]\nmode = \"async\"\nbase_url = \"https://curator.example.com/v1\"\nmodel = \"gpt-4.1-nano\"\napi_key = \"{curator_secret}\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let status = run_worker(&strs(&["status"]), None, &sys).await;
    assert_eq!(status.exit_code, 0, "{:?}", status.err);
    let human = status.out.join("\n");
    assert!(
        human.contains(
            "added to sessions: max 5 memories, max 750 tokens, no-repeats: on, during-work: on, session-instructions: on, session-rules: on, this-project-only: off, match-strength: 0.5"
        ),
        "{human}"
    );
    assert!(
        human.contains(
            "helper model: async (model: gpt-4.1-nano) - runs: 14, queued: 9, delivered: 7, dropped as unproven: 2, errors: 1"
        ),
        "{human}"
    );
    assert!(!human.contains(curator_secret), "{human}");
    assert!(!human.contains("sk-primary-555"), "{human}");

    let status_json = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(status_json.exit_code, 0, "{:?}", status_json.err);
    let raw_json = status_json.out.join("\n");
    assert!(!raw_json.contains(curator_secret), "{raw_json}");
    assert!(!raw_json.contains("sk-primary-555"), "{raw_json}");
    let doc: Value = serde_json::from_str(&raw_json).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["features"]["curator"], "async");
    assert_eq!(doc["features"]["inject_max_items"], 5);
    assert_eq!(doc["features"]["inject_max_tokens"], 750);
    assert_eq!(doc["features"]["strict_workspace"], false);
    assert_eq!(doc["features"]["min_relevance"], 0.5);
    assert_eq!(doc["curator"]["mode"], "async");
    assert_eq!(doc["curator"]["model"], "gpt-4.1-nano");
    assert_eq!(doc["curator"]["api_key_set"], true);
    assert_eq!(doc["curator"]["metrics"]["runs"], 14);
    assert_eq!(doc["curator"]["metrics"]["queued"], 9);
    assert_eq!(doc["curator"]["metrics"]["delivered"], 7);
    assert_eq!(doc["curator"]["metrics"]["dropped_ungrounded"], 2);
    assert_eq!(doc["curator"]["metrics"]["errors"], 1);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn setup_accepts_feature_and_curator_flags_validates_and_preserves_tables() {
    let sys = temp_sys("setup-features");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let wpath = sa_dir.join("worker.toml");
    std::fs::write(
        &wpath,
        "server_url = \"http://127.0.0.1:9999\"\naclp_port = 1\naclp_token = \"tok-keep\"\ndefault_graph = \"default\"\n\n[workspaces]\n\"/tmp/proj\" = \"work\"\n\n[agent_graphs]\n\"ops\" = \"work\"\n\n[graphs.work]\ninstructions = \"keep these instructions\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let missing_prereqs = run_worker(&strs(&["setup", "--curator", "async"]), None, &sys).await;
    assert_eq!(missing_prereqs.exit_code, 1);
    let before_raw = std::fs::read_to_string(&wpath).unwrap_or_default();
    assert!(!before_raw.contains("[curator]"), "{before_raw}");

    let bad_url = run_worker(
        &strs(&[
            "setup",
            "--curator-base-url",
            "https://user:my_secret_pwd_99@example.com/v1",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(bad_url.exit_code, 1);
    assert!(!bad_url.err.join("\n").contains("my_secret_pwd_99"));

    let bad_rel = run_worker(&strs(&["setup", "--min-relevance", "1.5"]), None, &sys).await;
    assert_eq!(bad_rel.exit_code, 1);

    let curator_key = "sk-setup-curator-secret-999";
    let res = run_worker(
        &strs(&[
            "setup",
            "--curator",
            "on",
            "--curator-base-url",
            "https://openrouter.ai/api/v1",
            "--curator-model",
            "openai/gpt-4.1-nano",
            "--curator-api-key",
            curator_key,
            "--curator-timeout-ms",
            "6000",
            "--inject-max-items",
            "6",
            "--inject-max-tokens",
            "800",
            "--min-relevance",
            "0.48",
            "--mid-turn-injection=false",
            "--session-dedup=false",
            "--strict-workspace=false",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let stdout = res.out.join("\n");
    assert!(!stdout.contains(curator_key), "{stdout}");
    assert!(stdout.contains("curator.api_key: (set)"), "{stdout}");

    let raw = std::fs::read_to_string(&wpath).unwrap_or_default();
    let doc =
        superaligned_engine::core::toml_json::parse(&raw).unwrap_or_else(|e| panic!("{e}\n{raw}"));
    assert_eq!(doc["aclp_token"], "tok-keep");
    assert_eq!(doc["workspaces"]["/tmp/proj"], "work");
    assert_eq!(doc["agent_graphs"]["ops"], "work");
    assert_eq!(
        doc["graphs"]["work"]["instructions"],
        "keep these instructions"
    );
    assert_eq!(doc["inject_max_items"], 6);
    assert_eq!(doc["inject_max_tokens"], 800);
    assert_eq!(doc["min_relevance"], 0.48);
    assert_eq!(doc["mid_turn_injection"], false);
    assert_eq!(doc["session_dedup"], false);
    assert_eq!(doc["strict_workspace"], false);
    assert_eq!(doc["curator"]["mode"], "async");
    assert_eq!(doc["curator"]["base_url"], "https://openrouter.ai/api/v1");
    assert_eq!(doc["curator"]["model"], "openai/gpt-4.1-nano");
    assert_eq!(doc["curator"]["api_key"], curator_key);
    assert_eq!(doc["curator"]["timeout_ms"], 6000);

    let switch_provider = run_worker(
        &strs(&["setup", "--provider", "claude-code", "--mid-turn-injection"]),
        None,
        &sys,
    )
    .await;
    assert_eq!(switch_provider.exit_code, 0, "{:?}", switch_provider.err);
    let raw2 = std::fs::read_to_string(&wpath).unwrap_or_default();
    let doc2 = superaligned_engine::core::toml_json::parse(&raw2)
        .unwrap_or_else(|e| panic!("{e}\n{raw2}"));
    assert_eq!(doc2["provider"], "claude-code");
    assert_eq!(doc2["mid_turn_injection"], true);
    assert_eq!(doc2["inject_max_items"], 6);
    assert_eq!(doc2["curator"]["mode"], "async");
    assert_eq!(doc2["curator"]["model"], "openai/gpt-4.1-nano");
    assert_eq!(doc2["workspaces"]["/tmp/proj"], "work");
    assert_eq!(
        doc2["graphs"]["work"]["instructions"],
        "keep these instructions"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn setup_takes_the_names_of_the_settings_and_the_old_ones() {
    let pairs = [
        ("--helper-model", "--curator", "on"),
        (
            "--helper-model-base-url",
            "--curator-base-url",
            "https://models.example/v1",
        ),
        ("--helper-model-name", "--curator-model", "small"),
        ("--helper-model-api-key", "--curator-api-key", "sk-1"),
        ("--helper-model-timeout-ms", "--curator-timeout-ms", "6000"),
        ("--this-project-only", "--strict-workspace", "false"),
        ("--during-work", "--mid-turn-injection", "false"),
        ("--no-repeats", "--session-dedup", "false"),
        ("--match-strength", "--min-relevance", "0.48"),
    ];
    let written = async |tag: &str, args: Vec<String>| {
        let sys = temp_sys(tag);
        let argv = [strs(&["setup", "--provider", "claude-code"]), args].concat();
        let res = run_worker(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let path = Path::new(&sys.home).join(".superaligned/worker.toml");
        let raw = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{e}"));
        let _ = std::fs::remove_dir_all(&sys.home);
        raw
    };
    let new = pairs.iter().flat_map(|(name, _, v)| strs(&[name, v]));
    let old = pairs.iter().map(|(_, name, v)| format!("{name}={v}"));
    let raw = written("setup-new-names", new.collect()).await;
    assert_eq!(written("setup-old-names", old.collect()).await, raw);
    let doc = superaligned_engine::core::toml_json::parse(&raw).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        doc["curator"],
        json!({
            "mode": "async",
            "base_url": "https://models.example/v1",
            "model": "small",
            "api_key": "sk-1",
            "timeout_ms": 6000
        })
    );
    assert_eq!(doc["strict_workspace"], false);
    assert_eq!(doc["mid_turn_injection"], false);
    assert_eq!(doc["session_dedup"], false);
    assert_eq!(doc["min_relevance"], 0.48);

    let help = worker_setup_usage().join("\n");
    for (new, old, _) in pairs {
        assert!(help.contains(&format!("{new} ")), "{new}: {help}");
        assert!(!help.contains(&format!("{old} ")), "{old}: {help}");
    }
}

#[tokio::test]
async fn setup_blocks_unbootable_async_curator_on_provider_switch_and_rejects_zero_options() {
    let sys = temp_sys("setup-curator-guard");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let wpath = sa_dir.join("worker.toml");
    let original = "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"openai\"\nllm_base_url = \"https://api.openai.com/v1\"\nllm_model = \"gpt-4.1-mini\"\n\n[curator]\nmode = \"async\"\n";
    std::fs::write(&wpath, original).unwrap_or_else(|e| panic!("{e}"));

    let blocked = run_worker(&strs(&["setup", "--provider", "claude-code"]), None, &sys).await;
    assert_eq!(blocked.exit_code, 1);
    let err = blocked.err.join("\n");
    assert!(err.contains("--helper-model off"), "{err}");
    assert!(err.contains("--helper-model-base-url"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&wpath).unwrap_or_default(),
        original
    );

    let disable_ok = run_worker(
        &strs(&["setup", "--provider", "claude-code", "--curator", "off"]),
        None,
        &sys,
    )
    .await;
    assert_eq!(disable_ok.exit_code, 0, "{:?}", disable_ok.err);
    let raw_off = std::fs::read_to_string(&wpath).unwrap_or_default();
    let doc_off =
        superaligned_engine::core::toml_json::parse(&raw_off).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc_off["provider"], "claude-code");
    assert_eq!(doc_off["curator"]["mode"], "off");

    std::fs::write(&wpath, original).unwrap_or_else(|e| panic!("{e}"));
    let explicit_ok = run_worker(
        &strs(&[
            "setup",
            "--provider",
            "claude-code",
            "--curator-base-url",
            "https://curator.example.com/v1",
            "--curator-model",
            "gpt-4.1-nano",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(explicit_ok.exit_code, 0, "{:?}", explicit_ok.err);
    let raw_exp = std::fs::read_to_string(&wpath).unwrap_or_default();
    let doc_exp =
        superaligned_engine::core::toml_json::parse(&raw_exp).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc_exp["provider"], "claude-code");
    assert_eq!(doc_exp["curator"]["mode"], "async");
    assert_eq!(
        doc_exp["curator"]["base_url"],
        "https://curator.example.com/v1"
    );
    assert_eq!(doc_exp["curator"]["model"], "gpt-4.1-nano");

    let bad_cases = [
        WorkerFeatureOptions {
            curator_mode: Some("bogus".to_owned()),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            inject_max_items: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            inject_max_tokens: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            curator_timeout_ms: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            curator_max_items: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            curator_max_tokens: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            curator_ttl_secs: Some(0),
            ..WorkerFeatureOptions::default()
        },
        WorkerFeatureOptions {
            curator_candidate_limit: Some(0),
            ..WorkerFeatureOptions::default()
        },
    ];
    for opts in &bad_cases {
        let res = write_worker_config_preserving_with_options(
            &sys.home, 8787, None, None, None, None, opts,
        );
        assert!(res.is_err(), "expected validation failure for {opts:?}");
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn check_honors_worker_config_env_empty_path_and_404_models() {
    let mut sys = temp_sys("check-env");
    let server = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                r#"{"status":"ok","product":"superaligned"}"#.to_owned(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let worker = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (200, r#"{"ok":true,"provider":"passthrough"}"#.to_owned())
        } else if req.starts_with("GET /readyz ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;

    let custom_cfg = Path::new(&sys.home).join("custom-worker.toml");
    std::fs::write(
        &custom_cfg,
        format!(
            "server_url = \"{}\"\naclp_port = {}\nprovider = \"passthrough\"\ndefault_graph = \"default\"\n",
            server.url,
            port_of(&worker.url),
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    sys.env.insert(
        "SUPERALIGNED_WORKER_CONFIG".to_owned(),
        custom_cfg.to_string_lossy().into_owned(),
    );
    let custom_res = run_worker(&strs(&["check"]), None, &sys).await;
    let custom_err = custom_res.err.join("\n");
    assert!(!custom_err.contains("unknown provider"), "{custom_err}");
    assert!(!custom_err.contains("missing"), "{custom_err}");
    assert!(
        custom_res
            .out
            .join("\n")
            .contains(&custom_cfg.to_string_lossy().into_owned()),
        "{:?}",
        custom_res.out
    );

    std::fs::write(
        &custom_cfg,
        format!(
            "server_url = \"{}\"\naclp_port = {}\nprovider = \"chatgpt\"\ndefault_graph = \"default\"\n",
            server.url,
            port_of(&worker.url),
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let chatgpt_err = run_worker(&strs(&["check"]), None, &sys)
        .await
        .err
        .join("\n");
    assert!(
        chatgpt_err.contains("unknown provider \"chatgpt\""),
        "{chatgpt_err}"
    );

    let llm_no_models = test_http::serve(|req| {
        if req.starts_with("GET /v1/models ") {
            (403, r#"{"error":"forbidden"}"#.to_owned())
        } else if req.starts_with("POST /v1/chat/completions ") {
            (200, r#"{"choices":[]}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let env_only_sys = {
        let mut s = temp_sys("check-env-only");
        s.env.insert("PATH".to_owned(), String::new());
        s.env
            .insert("SUPERALIGNED_URL".to_owned(), server.url.clone());
        s.env
            .insert("SUPERALIGNED_PROVIDER".to_owned(), "openai".to_owned());
        s.env.insert(
            "SUPERALIGNED_LLM_BASE_URL".to_owned(),
            format!("{}/v1", llm_no_models.url),
        );
        s.env.insert(
            "SUPERALIGNED_LLM_MODEL".to_owned(),
            "gpt-4.1-mini".to_owned(),
        );
        s
    };
    let loaded_env_only = load_worker_config_summary_for(&env_only_sys)
        .unwrap_or_else(|e| panic!("summary failed: {e}"));
    assert_eq!(loaded_env_only.provider, "openai");
    assert_eq!(
        loaded_env_only.llm_base_url.as_deref(),
        Some(format!("{}/v1", llm_no_models.url).as_str())
    );
    assert_eq!(loaded_env_only.llm_model.as_deref(), Some("gpt-4.1-mini"));

    let mut direct_out = Vec::new();
    let mut direct_err = Vec::new();
    check_provider_directly(
        &loaded_env_only,
        &env_only_sys,
        &mut direct_out,
        &mut direct_err,
    )
    .await;
    assert!(direct_err.is_empty(), "{direct_err:?}");
    assert!(
        direct_out
            .iter()
            .any(|l| l.contains("provider: openai reachable")),
        "{direct_out:?}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let local_bin = Path::new(&env_only_sys.home).join(".local").join("bin");
        std::fs::create_dir_all(&local_bin).unwrap_or_else(|e| panic!("{e}"));
        let stub = local_bin.join("superaligned-worker");
        std::fs::write(&stub, "#!/bin/sh\necho 'stub-worker check ok'\n")
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let found = find_worker_binary(
            "/nonexistent/superaligned",
            &platform::cli_search_path(&env_only_sys.home, &env_only_sys.env),
        );
        assert_eq!(
            found.as_deref(),
            Some(stub.to_string_lossy().into_owned().as_str())
        );
        let env_check = run_worker(&strs(&["check"]), None, &env_only_sys).await;
        assert!(
            env_check
                .out
                .iter()
                .any(|l| l.contains("stub-worker check ok")),
            "out={:?} err={:?}",
            env_check.out,
            env_check.err
        );
    }

    let _ = std::fs::remove_dir_all(&sys.home);
    let _ = std::fs::remove_dir_all(&env_only_sys.home);
}

#[test]
fn worker_summary_ignores_inactive_cloud_profile() {
    let sys = temp_sys("summary-inactive");
    let mut profile = crate::cloud::CloudProfile {
        url: "https://platform.superaligned.to".to_owned(),
        token: "tok".to_owned(),
        active: true,
        ..crate::cloud::CloudProfile::default()
    };
    crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
    let cloud = load_worker_config_summary_for(&sys).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cloud.server_url, "https://platform.superaligned.to");
    assert_eq!(cloud.token.stored().as_deref(), Some("tok"));

    profile.active = false;
    crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
    let local = load_worker_config_summary_for(&sys).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(local.server_url, DEFAULT_SERVER_URL);
    assert_eq!(local.token, Bearer::None);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn worker_status_json_exposes_provider_fields_without_leaking_api_key() {
    let sys = temp_sys("status-json-fields");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let secret = "sk-ant-super-secret-value-999";
    std::fs::write(
        sa_dir.join("worker.toml"),
        format!(
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"anthropic\"\nllm_base_url = \"https://user:pass@api.anthropic.com\"\nllm_model = \"claude-sonnet-4-6\"\nllm_api_key = \"{secret}\"\nharness_bin = \"/custom/bin/claude\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let res = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let body = res.out.join("\n");
    assert!(!body.contains(secret), "leaked api key: {body}");
    assert!(!body.contains("user:pass"), "leaked url creds: {body}");
    let doc: serde_json::Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["provider"], "anthropic");
    assert_eq!(doc["model"], "claude-sonnet-4-6");
    assert_eq!(doc["llm_model"], "claude-sonnet-4-6");
    assert_eq!(doc["llm_base_url"], "https://api.anthropic.com/");
    assert_eq!(doc["api_key_set"], true);
    assert_eq!(doc["harness_bin"], "/custom/bin/claude");

    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"codex\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let res2 = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(res2.exit_code, 0, "{:?}", res2.err);
    let doc2: serde_json::Value =
        serde_json::from_str(&res2.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc2["provider"], "codex");
    assert_eq!(doc2["api_key_set"], false);
    assert!(doc2["llm_base_url"].is_null());
    assert!(doc2["harness_bin"].is_null());

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn worker_check_direct_anthropic_models_fallback_and_401_redaction() {
    use crate::commands::test_http::serve;

    let secret = "sk-ant-check-secret-42";
    let stub_ok = serve(|req| {
        if req.starts_with("GET /v1/models ")
            && req
                .to_ascii_lowercase()
                .contains("x-api-key: sk-ant-check-secret-42")
            && req
                .to_ascii_lowercase()
                .contains("anthropic-version: 2023-06-01")
        {
            return (
                200,
                json!({"data": [{"id": "claude-haiku-4-5"}]}).to_string(),
            );
        }
        (
            401,
            json!({"error": {"message": "invalid x-api-key sk-ant-check-secret-42"}}).to_string(),
        )
    })
    .await;

    let mut cfg = WorkerConfigSummary {
        path: PathBuf::from("/tmp/worker.toml"),
        exists: true,
        server_url: DEFAULT_SERVER_URL.to_owned(),
        token: Bearer::None,
        provider: "anthropic".to_owned(),
        llm_base_url: Some(stub_ok.url.clone()),
        llm_model: Some("claude-haiku-4-5".to_owned()),
        llm_api_key: Some(secret.to_owned()),
        harness_bin: None,
        aclp_port: 8788,
        aclp_listen_address: DEFAULT_ACLP_LISTEN.to_owned(),
        aclp_token: None,
        state_dir: PathBuf::from("/tmp/state"),
        idle_flush_ms: DEFAULT_IDLE_FLUSH_MS,
        default_graph: DEFAULT_GRAPH.to_owned(),
        allow_dm_in_groups: false,
        workspace_routes: 0,
        workspace_graphs: BTreeMap::new(),
        agent_routes: 0,
        routed_graphs: Vec::new(),
        graph_instructions: 0,
        max_concurrency: None,
    };
    let sys = temp_sys("anth-check");

    let (mut out1, mut err1) = (Vec::new(), Vec::new());
    check_provider_directly(&cfg, &sys, &mut out1, &mut err1).await;
    assert!(err1.is_empty(), "{err1:?}");
    let ok_msg = out1.join("\n");
    assert!(ok_msg.contains("anthropic"), "{ok_msg}");
    assert!(ok_msg.contains("claude-haiku-4-5"), "{ok_msg}");

    let stub_fallback = serve(|req| {
        if req.starts_with("GET /v1/models ") {
            return (404, json!({"error": "not found"}).to_string());
        }
        if req.starts_with("POST /v1/messages ")
            && req
                .to_ascii_lowercase()
                .contains("x-api-key: sk-ant-check-secret-42")
        {
            return (
                200,
                json!({"id": "msg_1", "type": "message", "content": [{"type": "text", "text": "ok"}]})
                    .to_string(),
            );
        }
        (500, "{}".to_owned())
    })
    .await;
    cfg.llm_base_url = Some(stub_fallback.url.clone());
    let (mut out2, mut err2) = (Vec::new(), Vec::new());
    check_provider_directly(&cfg, &sys, &mut out2, &mut err2).await;
    assert!(err2.is_empty(), "{err2:?}");
    let fb_msg = out2.join("\n");
    assert!(fb_msg.contains("anthropic"), "{fb_msg}");

    let stub_401 = serve(|_| {
        (
            401,
            json!({"error": {"message": "bad key sk-ant-check-secret-42"}}).to_string(),
        )
    })
    .await;
    cfg.llm_base_url = Some(stub_401.url.clone());
    let (mut out3, mut err3) = (Vec::new(), Vec::new());
    check_provider_directly(&cfg, &sys, &mut out3, &mut err3).await;
    assert!(!err3.is_empty(), "expected 401 failure, out={out3:?}");
    let err = err3.join("\n");
    assert!(err.contains("401"), "{err}");
    assert!(!err.contains(secret), "leaked secret in error: {err}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn check_warns_when_a_routed_graph_is_starved_by_the_default_graph() {
    let sys = temp_sys("starved");
    let server = test_http::serve(|req| {
        let stats = |nodes: u64| {
            (
                200,
                json!({"graph": "g", "revision": 1, "nodes": nodes, "edges": 0}).to_string(),
            )
        };
        let nodes = |n: usize| {
            let list: Vec<Value> = (0..n).map(|i| json!({"id": format!("n{i}")})).collect();
            (
                200,
                json!({"graph": "default", "revision": 1, "nodes": list}).to_string(),
            )
        };
        if req.starts_with("GET /healthz ") {
            (200, r#"{"status":"ok"}"#.to_owned())
        } else if req.starts_with("GET /v1/graphs/acme/stats ") {
            stats(3)
        } else if req.starts_with("GET /v1/graphs/beta/stats ") {
            stats(500)
        } else if req.starts_with("GET /v1/graphs/gamma/stats ") {
            stats(2)
        } else if req.starts_with("POST /v1/graphs/default/query ") {
            if req.contains(r#""workspace":"acme""#) || req.contains(r#""workspace":"beta""#) {
                nodes(50)
            } else {
                nodes(0)
            }
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let worker = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") || req.starts_with("GET /readyz ") {
            (200, r#"{"ok":true}"#.to_owned())
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let write = |routes: &str| {
        std::fs::write(
            sa_dir.join("worker.toml"),
            format!(
                "server_url = \"{}\"\naclp_port = {}\nprovider = \"passthrough\"\ndefault_graph = \"default\"\n\n[workspaces]\n{routes}",
                server.url,
                port_of(&worker.url),
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    };

    write(
        "\"/r/acme\" = \"acme\"\n\"/r/beta\" = \"beta\"\n\"/r/gamma\" = \"gamma\"\n\"/r/home\" = \"default\"\n",
    );
    let res = run_worker(&strs(&["check"]), None, &sys).await;
    let text = res.out.join("\n");
    assert!(
        text.contains(
            "warning: workspace 'acme' routes to graph 'acme' (3 node(s)) while default graph 'default' holds 50 node(s) for it"
        ),
        "{text}"
    );
    assert_eq!(text.matches("warning: workspace").count(), 1, "{text}");

    write("\"/r/beta\" = \"beta\"\n\"/r/gamma\" = \"gamma\"\n");
    let res = run_worker(&strs(&["check"]), None, &sys).await;
    let text = res.out.join("\n");
    assert!(text.contains("server: reachable"), "{text}");
    assert!(!text.contains("warning: workspace"), "{text}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn spool_health_flags_backlog_over_50_and_stall_over_one_hour() {
    let sys = temp_sys("spool-health");
    let state = Path::new(&sys.home).join("state");
    std::fs::create_dir_all(&state).unwrap_or_else(|e| panic!("{e}"));
    let now = chrono::DateTime::parse_from_rfc3339("2027-01-02T12:00:00Z")
        .unwrap_or_else(|e| panic!("{e}"))
        .to_utc();

    let fifty: String = (0..50)
        .map(|i| {
            format!(
                r#"{{"session":"s{i}","id":"t{i}","role":"user","content":"hi","at":"2027-01-02T11:30:00Z"}}"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(state.join("spool.jsonl"), format!("{fifty}\n"))
        .unwrap_or_else(|e| panic!("{e}"));
    let ok = inspect_spool_health(&state, now);
    assert_eq!(ok.waiting_sessions, 50);
    assert!(!ok.backlog);
    assert!(!ok.stalled);
    assert!(spool_warnings(&ok, true).is_empty());

    let fifty_one = format!(
        "{fifty}\n{}\n",
        r#"{"session":"s50","id":"t50","role":"user","content":"hi","at":"2027-01-02T09:00:00Z"}"#
    );
    std::fs::write(state.join("spool.jsonl"), fifty_one).unwrap_or_else(|e| panic!("{e}"));
    let bad = inspect_spool_health(&state, now);
    assert_eq!(bad.waiting_sessions, 51);
    assert!(bad.backlog);
    assert!(bad.stalled);
    let warns = spool_warnings(&bad, true).join("\n");
    assert!(
        warns.contains("worker: warning: learning queue backlog has 51 waiting session(s)"),
        "{warns}"
    );
    assert!(
        warns.contains("worker: warning: learning queue stalled for 180m"),
        "{warns}"
    );

    std::fs::write(
        state.join("learning.json"),
        r#"{"last_learned_at":"2027-01-02T11:45:00Z"}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let draining = inspect_spool_health(&state, now);
    assert!(draining.backlog);
    assert!(
        !draining.stalled,
        "recent last_learned_at means worker is draining: {draining:?}"
    );

    std::fs::write(
        state.join("learning.json"),
        r#"{"last_learned_at":"2027-01-02T10:00:00Z"}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let stalled_after_learn = inspect_spool_health(&state, now);
    assert!(stalled_after_learn.stalled);
    assert_eq!(stalled_after_learn.stalled_secs, Some(7200));

    let cloud_only = inspect_spool_health_for(&state, now, true, None);
    assert_eq!(cloud_only.waiting_sessions, 0);
    assert!(!cloud_only.backlog);
    assert!(!cloud_only.stalled);

    let cloud_recent = inspect_spool_health_for(&state, now, false, Some("2027-01-02T11:50:00Z"));
    assert!(cloud_recent.backlog);
    assert!(!cloud_recent.stalled);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn worker_log_and_doctor_report_embeddings_fallback_and_queue_warnings() {
    let sys = temp_sys("embeddings-warn");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    let spool_dir = sa_dir.join("worker");
    std::fs::create_dir_all(&spool_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:1\"\naclp_port = 1\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let log_file = worker_log_path(&sys.home);
    if let Some(parent) = Path::new(&log_file).parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(
        &log_file,
        concat!(
            "superaligned-worker: embeddings backend unreachable; using BM25\n",
            "superaligned: embeddings backend slow or unreachable; recall is keyword-only (BM25)\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let summary = inspect_worker_log(&sys.home, &spool_dir.to_string_lossy());
    assert_eq!(summary.embeddings_warning_count, 2, "{summary:?}");
    let warn = diagnostics::worker_embeddings_warning(&summary, true).unwrap_or_default();
    assert!(
        warn.contains("has 2 embeddings fallback warning(s)")
            && warn.contains("keyword-only (BM25)"),
        "{warn}"
    );

    let old_ts = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339();
    let lines: String = (0..52)
        .map(|i| {
            format!(
                r#"{{"session":"q{i}","id":"t{i}","role":"user","content":"x","at":"{old_ts}"}}"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(spool_dir.join("spool.jsonl"), format!("{lines}\n"))
        .unwrap_or_else(|e| panic!("{e}"));

    let report = doctor_report_in(&sys.home, &sys.env).await.join("\n");
    assert!(
        report.contains("learning queue backlog has 52 waiting session(s)"),
        "{report}"
    );
    assert!(report.contains("learning queue stalled"), "{report}");
    assert!(
        report.contains("embeddings fallback warning(s)"),
        "{report}"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}
