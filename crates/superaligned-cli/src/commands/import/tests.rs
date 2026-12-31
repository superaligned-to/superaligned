use superaligned_engine::core::compat::Env;

use super::*;
use crate::args::strs;
use crate::commands::test_cloud::{FakeCloud, bearer, sign_in, token_requests};
use crate::commands::test_http;

fn temp_sys(tag: &str) -> Sys {
    let dir = std::env::temp_dir().join(format!(
        "sa-import-{tag}-{}-{}",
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

fn build_sample_openclaw(root: &Path) -> PathBuf {
    let oc = root.join(".openclaw");
    let root_ws = oc.join("workspace");
    let extra_ws = root.join("custom-ws");
    std::fs::create_dir_all(root_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(extra_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/main/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/main/workspace")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/ops/sessions")).unwrap_or_else(|e| panic!("{e}"));

    std::fs::write(
        root_ws.join("MEMORY.md"),
        "Remember to deploy on Tuesdays.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(root_ws.join("USER.md"), "User prefers Rust over Python.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        root_ws.join("memory/2026-11-30.md"),
        "Migrated database to PostgreSQL 18.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(extra_ws.join("MEMORY.md"), "Ops runbook memory.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/main/workspace/MEMORY.md"),
        "Main agent specific memory.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let cfg = json!({
        "agents": {
            "list": [
                {"id": "ops", "workspace": extra_ws.display().to_string()}
            ]
        }
    });
    std::fs::write(oc.join("openclaw.json"), cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));

    let dm_session = [
        r#"{"type":"session","id":"dm1","chatType":"dm","key":"agent:main:dm:u1"}"#,
        r#"{"type":"message","message":{"role":"system","content":"system prompt ignored"}}"#,
        r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"How do we release?"}]}}"#,
        r#"{"type":"message","message":{"role":"assistant","content":[{"type":"tool_use","name":"bash"},{"type":"text","text":"Run cargo publish."}]}}"#,
        r#"{"type":"message","message":{"role":"toolResult","content":"ok"}}"#,
    ]
    .join("\n");
    std::fs::write(oc.join("agents/main/sessions/dm_chat.jsonl"), dm_session)
        .unwrap_or_else(|e| panic!("{e}"));

    let group_by_meta = [
        r#"{"type":"session","chatType":"group","key":"agent:main:telegram:group:999"}"#,
        r#"{"role":"user","content":"Hello group!"}"#,
        r#"{"role":"assistant","content":"Hi everyone!"}"#,
    ]
    .join("\n");
    std::fs::write(
        oc.join("agents/main/sessions/chat_999.jsonl"),
        group_by_meta,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let group_by_name = r#"{"event":"message","role":"user","content":"Group by name"}"#;
    std::fs::write(
        oc.join("agents/ops/sessions/telegram_group_42.jsonl"),
        group_by_name,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let ops_dm = r#"{"role":"user","content":"Restart gateway first"}"#;
    std::fs::write(oc.join("agents/ops/sessions/direct_1.jsonl"), ops_dm)
        .unwrap_or_else(|e| panic!("{e}"));

    oc
}

#[test]
fn openclaw_discovery_filters_agents_and_groups_and_formats_sessions() {
    let sys = temp_sys("discover");
    let oc = build_sample_openclaw(Path::new(&sys.home));

    let d = discover_openclaw(&oc, &sys.home, None, false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(d.skipped_groups, 2);
    let docs: Vec<&ImportItem> = d.items.iter().filter(|i| i.kind == ItemKind::Doc).collect();
    let sessions: Vec<&ImportItem> = d
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .collect();
    assert_eq!(docs.len(), 5, "{docs:?}");
    assert_eq!(sessions.len(), 2, "{sessions:?}");

    let main_dm = sessions
        .iter()
        .find(|s| s.session_key == "agent:main:dm:u1")
        .unwrap_or_else(|| panic!("missing main dm session"));
    assert_eq!(main_dm.turn_count, Some(2));
    assert_eq!(
        main_dm.text,
        "User: How do we release?\n\nAssistant: Run cargo publish."
    );

    let with_groups =
        discover_openclaw(&oc, &sys.home, None, true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(with_groups.skipped_groups, 0);
    let all_sessions = with_groups
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .count();
    assert_eq!(all_sessions, 4);

    let only_ops =
        discover_openclaw(&oc, &sys.home, Some("ops"), false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(only_ops.skipped_groups, 1);
    assert_eq!(
        only_ops
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Doc)
            .count(),
        1
    );
    assert_eq!(
        only_ops
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Session)
            .count(),
        1
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn dry_run_and_checkpoint_resume_and_reset_work_against_mock_server() {
    let sys = temp_sys("e2e");
    let oc = build_sample_openclaw(Path::new(&sys.home));
    let srv = test_http::serve(|req| {
        if req.starts_with("POST /v1/graphs/personal/apply ") {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.to_owned())
        }
    })
    .await;

    let dry = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "personal",
            "--url",
            &srv.url,
            "--dry-run",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    let dry_text = dry.out.join("\n");
    assert!(dry_text.contains("target graph: personal"), "{dry_text}");
    assert!(dry_text.contains("docs: 5"), "{dry_text}");
    assert!(dry_text.contains("sessions: 2"), "{dry_text}");
    assert!(dry_text.contains("skipped (group chats): 2"), "{dry_text}");
    assert!(srv.requests().is_empty());
    assert!(!checkpoint_path(&sys.home).exists());

    let first = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "personal",
            "--url",
            &srv.url,
            "--no-model",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(first.exit_code, 0, "{:?}", first.err);
    let first_text = first.out.join("\n");
    assert!(first_text.contains("imported docs: 5"), "{first_text}");
    assert!(first_text.contains("imported sessions: 2"), "{first_text}");
    assert!(
        first_text.contains("skipped (already imported): 0"),
        "{first_text}"
    );
    assert!(
        first_text.contains("skipped (group chats): 2"),
        "{first_text}"
    );
    assert_eq!(srv.requests().len(), 7);
    assert!(checkpoint_path(&sys.home).exists());

    let body_sample = srv.requests()[0].clone();
    assert!(body_sample.contains("\"op\":\"write\""), "{body_sample}");
    assert!(
        body_sample.contains("\"category\":\"fact\""),
        "{body_sample}"
    );
    assert!(
        body_sample.contains("\"condition\":\"if_absent_by_hash\""),
        "{body_sample}"
    );

    let second = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "personal",
            "--url",
            &srv.url,
            "--no-model",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(second.exit_code, 0, "{:?}", second.err);
    let second_text = second.out.join("\n");
    assert!(second_text.contains("imported docs: 0"), "{second_text}");
    assert!(
        second_text.contains("imported sessions: 0"),
        "{second_text}"
    );
    assert!(
        second_text.contains("skipped (already imported): 7"),
        "{second_text}"
    );
    assert_eq!(srv.requests().len(), 7);

    std::fs::write(
        oc.join("workspace/MEMORY.md"),
        "Updated memory content triggers re-import.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let changed = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "personal",
            "--url",
            &srv.url,
            "--no-model",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(changed.exit_code, 0, "{:?}", changed.err);
    let changed_text = changed.out.join("\n");
    assert!(changed_text.contains("imported docs: 1"), "{changed_text}");
    assert!(
        changed_text.contains("skipped (already imported): 6"),
        "{changed_text}"
    );
    assert_eq!(srv.requests().len(), 8);

    let reset = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "personal",
            "--url",
            &srv.url,
            "--no-model",
            "--reset-checkpoint",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(reset.exit_code, 0, "{:?}", reset.err);
    assert_eq!(srv.requests().len(), 15);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn generic_file_import_chunks_and_applies_and_rejects_openclaw_only_flags() {
    let sys = temp_sys("files");
    let note = Path::new(&sys.home).join("notes.md");
    std::fs::write(&note, "Paragraph one.\n\nParagraph two.").unwrap_or_else(|e| panic!("{e}"));
    let srv = test_http::serve(|req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        } else {
            (500, "err".to_owned())
        }
    })
    .await;

    let bad = run_import(
        &strs(&[&note.display().to_string(), "--include-groups"]),
        None,
        &sys,
    )
    .await;
    assert_eq!(bad.exit_code, 1);

    let ok = run_import(
        &strs(&[&note.display().to_string(), "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(ok.exit_code, 0, "{:?}", ok.err);
    assert_eq!(srv.requests().len(), 1);
    assert!(ok.out.join("\n").contains("imported docs: 1"));

    let chunks = chunk_text("First paragraph.\n\nSecond paragraph.", 20);
    assert_eq!(chunks, vec!["First paragraph.", "Second paragraph."]);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[cfg(unix)]
#[tokio::test]
async fn configured_llm_worker_invokes_superaligned_worker_import_with_session_key_and_workspace() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut sys = temp_sys("worker-exec");
    let root = PathBuf::from(&sys.home);
    let oc = root.join(".openclaw");
    std::fs::create_dir_all(oc.join("agents/main/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/main/sessions/dm_1.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:main:dm:1\",\"cwd\":\"/tmp/ws1\"}\n{\"role\":\"user\",\"content\":\"hello\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let sa_dir = root.join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\nprovider = \"openai\"\nllm_base_url = \"https://openrouter.ai/api/v1\"\nllm_model = \"openai/gpt-4.1-mini\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
    let log_file = root.join("worker-args.txt");
    let fake_worker = bin_dir.join("superaligned-worker");
    std::fs::write(
        &fake_worker,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
            log_file.display()
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::set_permissions(&fake_worker, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("{e}"));
    sys.env
        .insert("PATH".to_owned(), bin_dir.display().to_string());

    let res = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "work",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    assert!(
        res.out
            .join("\n")
            .contains("learn from the text with openai")
    );
    let recorded = std::fs::read_to_string(&log_file).unwrap_or_default();
    let argv: Vec<&str> = recorded.lines().collect();
    assert!(argv.contains(&"import"), "{argv:?}");
    assert!(argv.contains(&"--graph"), "{argv:?}");
    assert!(argv.contains(&"work"), "{argv:?}");
    assert!(argv.contains(&"--session-key"), "{argv:?}");
    assert!(argv.contains(&"agent:main:dm:1"), "{argv:?}");
    assert!(argv.contains(&"--workspace"), "{argv:?}");
    assert!(argv.contains(&"/tmp/ws1"), "{argv:?}");
    if let Some(tmp_arg) = argv.last() {
        assert!(
            !Path::new(tmp_arg).exists(),
            "temp file should be cleaned up"
        );
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn openclaw_agent_filter_inherits_default_workspaces_and_isolates_explicit_agents() {
    let sys = temp_sys("agent-inherit");
    let root = Path::new(&sys.home);
    let oc = root.join(".openclaw");
    let root_ws = oc.join("workspace");
    let default_ws = root.join("default-clawd");
    let case_ws = root.join("case-workspace");
    let isolated_ws = oc.join("agents/isolated/workspace");

    std::fs::create_dir_all(root_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(default_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(case_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(isolated_ws.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/main/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/case/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/helper/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(oc.join("agents/isolated/sessions")).unwrap_or_else(|e| panic!("{e}"));

    std::fs::write(root_ws.join("MEMORY.md"), "Root workspace memory.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(root_ws.join("USER.md"), "Root workspace user profile.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        default_ws.join("MEMORY.md"),
        "Configured default workspace memory.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        default_ws.join("memory/2026-12-01.md"),
        "Configured default daily note.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(case_ws.join("MEMORY.md"), "Case exclusive memory.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        isolated_ws.join("MEMORY.md"),
        "Isolated agent directory memory.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    std::fs::write(
        oc.join("agents/main/sessions/main_dm.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:main:dm:1\"}\n{\"role\":\"user\",\"content\":\"Main turn\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/case/sessions/case_dm.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:case:dm:1\"}\n{\"role\":\"user\",\"content\":\"Case turn\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/helper/sessions/helper_dm.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:helper:dm:1\"}\n{\"role\":\"user\",\"content\":\"Helper turn\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/isolated/sessions/iso_dm.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:isolated:dm:1\"}\n{\"role\":\"user\",\"content\":\"Isolated turn\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let cfg = json!({
        "agents": {
            "defaults": {
                "workspace": default_ws.display().to_string()
            },
            "list": [
                {"id": "case", "workspace": case_ws.display().to_string()},
                {"id": "helper"},
                {"id": "primary", "default": true}
            ]
        }
    });
    std::fs::write(oc.join("openclaw.json"), cfg.to_string()).unwrap_or_else(|e| panic!("{e}"));

    let expected_default_ws = canonical_string(&default_ws);
    let expected_case_ws = canonical_string(&case_ws);

    let main_only =
        discover_openclaw(&oc, &sys.home, Some("main"), false).unwrap_or_else(|e| panic!("{e}"));
    let main_docs: Vec<&ImportItem> = main_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Doc)
        .collect();
    let main_sessions: Vec<&ImportItem> = main_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .collect();
    assert_eq!(main_docs.len(), 4, "{main_docs:?}");
    assert!(
        main_docs
            .iter()
            .any(|d| d.text.contains("Root workspace memory.")),
        "{main_docs:?}"
    );
    assert!(
        main_docs
            .iter()
            .any(|d| d.text.contains("Configured default workspace memory.")),
        "{main_docs:?}"
    );
    assert!(
        main_docs
            .iter()
            .any(|d| d.text.contains("Configured default daily note.")),
        "{main_docs:?}"
    );
    assert!(
        main_docs
            .iter()
            .all(|d| !d.text.contains("Case exclusive memory.")),
        "{main_docs:?}"
    );
    assert!(
        main_docs
            .iter()
            .all(|d| d.session_key.starts_with("openclaw:doc:main:")),
        "{main_docs:?}"
    );
    assert_eq!(main_sessions.len(), 1, "{main_sessions:?}");
    assert_eq!(main_sessions[0].session_key, "agent:main:dm:1");
    assert_eq!(
        main_sessions[0].workspace.as_deref(),
        Some(expected_default_ws.as_str())
    );

    let case_only =
        discover_openclaw(&oc, &sys.home, Some("case"), false).unwrap_or_else(|e| panic!("{e}"));
    let case_docs: Vec<&ImportItem> = case_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Doc)
        .collect();
    let case_sessions: Vec<&ImportItem> = case_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .collect();
    assert_eq!(case_docs.len(), 1, "{case_docs:?}");
    assert_eq!(case_docs[0].text, "Case exclusive memory.");
    assert_eq!(
        case_docs[0].workspace.as_deref(),
        Some(expected_case_ws.as_str())
    );
    assert_eq!(case_sessions.len(), 1, "{case_sessions:?}");
    assert_eq!(case_sessions[0].session_key, "agent:case:dm:1");
    assert_eq!(
        case_sessions[0].workspace.as_deref(),
        Some(expected_case_ws.as_str())
    );

    let iso_only = discover_openclaw(&oc, &sys.home, Some("isolated"), false)
        .unwrap_or_else(|e| panic!("{e}"));
    let iso_docs: Vec<&ImportItem> = iso_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Doc)
        .collect();
    assert_eq!(iso_docs.len(), 1, "{iso_docs:?}");
    assert_eq!(iso_docs[0].text, "Isolated agent directory memory.");

    let helper_only =
        discover_openclaw(&oc, &sys.home, Some("helper"), false).unwrap_or_else(|e| panic!("{e}"));
    let helper_docs: Vec<&ImportItem> = helper_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Doc)
        .collect();
    let helper_sessions: Vec<&ImportItem> = helper_only
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .collect();
    assert_eq!(helper_docs.len(), 4, "{helper_docs:?}");
    assert!(
        helper_docs
            .iter()
            .any(|d| d.text.contains("Configured default workspace memory.")),
        "{helper_docs:?}"
    );
    assert!(
        helper_docs
            .iter()
            .all(|d| d.session_key.starts_with("openclaw:doc:helper:")),
        "{helper_docs:?}"
    );
    assert_eq!(helper_sessions.len(), 1, "{helper_sessions:?}");
    assert_eq!(helper_sessions[0].session_key, "agent:helper:dm:1");
    assert_eq!(
        helper_sessions[0].workspace.as_deref(),
        Some(expected_default_ws.as_str())
    );

    let primary_only =
        discover_openclaw(&oc, &sys.home, Some("primary"), false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(primary_only.items.len(), 4, "{:?}", primary_only.items);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn chunk_limit_is_16k_and_splits_cleanly_at_paragraph_boundaries() {
    assert_eq!(MAX_CHUNK_CHARS, 16_000);

    let medium = format!("{}\n\n{}", "a".repeat(6_000), "b".repeat(6_000));
    let medium_chunks = chunk_text(&medium, MAX_CHUNK_CHARS);
    assert_eq!(medium_chunks.len(), 1);
    assert_eq!(medium_chunks[0], medium);

    let p1 = "x".repeat(7_000);
    let p2 = "y".repeat(7_000);
    let p3 = "z".repeat(7_000);
    let large = format!("{p1}\n\n{p2}\n\n{p3}");
    let chunks = chunk_text(&large, MAX_CHUNK_CHARS);
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0], format!("{p1}\n\n{p2}"));
    assert_eq!(chunks[1], p3);
    assert!(chunks.iter().all(|c| c.chars().count() <= MAX_CHUNK_CHARS));

    let sys = temp_sys("chunk-16k");
    let big_file = Path::new(&sys.home).join("big.md");
    std::fs::write(&big_file, &large).unwrap_or_else(|e| panic!("{e}"));

    let srv = test_http::serve(|req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        } else {
            (404, "not found".to_owned())
        }
    })
    .await;

    let res = run_import(
        &strs(&[&big_file.display().to_string(), "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let reqs = srv.requests();
    assert_eq!(reqs.len(), 1);
    let body = reqs[0].split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let parsed: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
    let ops = parsed["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("missing operations array: {parsed}"));
    assert_eq!(ops.len(), 2);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn parse_import_args_validates_concurrency_flag() {
    let ok_space = parse_import_args(&strs(&["openclaw", "--concurrency", "4"]))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ok_space.concurrency, Some(4));

    let ok_eq = parse_import_args(&strs(&["notes.md", "--concurrency=6"]))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ok_eq.concurrency, Some(6));

    let zero = parse_import_args(&strs(&["openclaw", "--concurrency", "0"]));
    assert!(zero.is_err(), "zero concurrency must fail");

    let zero_eq = parse_import_args(&strs(&["openclaw", "--concurrency=0"]));
    assert!(zero_eq.is_err(), "zero concurrency must fail");

    let non_num = parse_import_args(&strs(&["openclaw", "--concurrency", "abc"]));
    assert!(non_num.is_err(), "non-numeric concurrency must fail");

    let neg = parse_import_args(&strs(&["openclaw", "--concurrency", "-2"]));
    assert!(neg.is_err(), "negative concurrency must fail");

    let missing = parse_import_args(&strs(&["openclaw", "--concurrency"]));
    assert!(missing.is_err(), "missing value must fail");
}

#[tokio::test]
async fn worker_toml_max_concurrency_and_cli_override_apply_in_dry_run() {
    let sys = temp_sys("worker-toml-conc");
    let root = Path::new(&sys.home);
    let sa_dir = root.join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\nprovider = \"passthrough\"\nmax_concurrency = 5\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let cfg = load_worker_config_summary(&sys.home).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.max_concurrency, Some(5));

    let mut file_args = Vec::new();
    for idx in 0..10 {
        let p = root.join(format!("doc_{idx}.md"));
        std::fs::write(&p, format!("Content for document {idx}.\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        file_args.push(p.display().to_string());
    }

    let mut dry_argv = file_args.clone();
    dry_argv.extend(strs(&["--url", "http://127.0.0.1:8787", "--dry-run"]));
    let dry_from_toml = run_import(&dry_argv, None, &sys).await;
    assert_eq!(dry_from_toml.exit_code, 0, "{:?}", dry_from_toml.err);
    let text = dry_from_toml.out.join("\n");
    assert!(
        text.contains("concurrency: 5 (max 5 for 10 pending item(s))"),
        "{text}"
    );

    let mut override_argv = file_args;
    override_argv.extend(strs(&[
        "--url",
        "http://127.0.0.1:8787",
        "--dry-run",
        "--concurrency",
        "2",
    ]));
    let dry_override = run_import(&override_argv, None, &sys).await;
    assert_eq!(dry_override.exit_code, 0, "{:?}", dry_override.err);
    let text2 = dry_override.out.join("\n");
    assert!(
        text2.contains("concurrency: 2 (max 2 for 10 pending item(s))"),
        "{text2}"
    );

    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\nprovider = \"passthrough\"\nconcurrency = 3\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let cfg_fallback = load_worker_config_summary(&sys.home).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg_fallback.max_concurrency, Some(3));

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn passthrough_import_runs_bounded_parallel_requests_and_checkpoints_cleanly() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let url = format!("http://127.0.0.1:{port}");

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let total_reqs = Arc::new(AtomicUsize::new(0));

    let srv_in_flight = Arc::clone(&in_flight);
    let srv_max = Arc::clone(&max_in_flight);
    let srv_total = Arc::clone(&total_reqs);
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let cur_in_flight = Arc::clone(&srv_in_flight);
            let cur_max = Arc::clone(&srv_max);
            let cur_total = Arc::clone(&srv_total);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut chunk).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf);
                    if let Some(i) = text.find("\r\n\r\n") {
                        let len = text[..i]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= i + 4 + len {
                            break;
                        }
                    }
                }
                let active = cur_in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                cur_max.fetch_max(active, Ordering::SeqCst);
                cur_total.fetch_add(1, Ordering::SeqCst);

                tokio::time::sleep(Duration::from_millis(80)).await;

                cur_in_flight.fetch_sub(1, Ordering::SeqCst);

                let body = r#"{"revision":1,"idempotent_replay":false,"results":[]}"#;
                let res = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(res.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let sys = temp_sys("parallel-import");
    let root = Path::new(&sys.home);
    let mut argv = Vec::new();
    for idx in 0..6 {
        let p = root.join(format!("note_{idx}.md"));
        std::fs::write(&p, format!("Parallel note {idx} content.\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        argv.push(p.display().to_string());
    }
    argv.extend(strs(&["--url", &url, "--no-model"]));

    let res = run_import(&argv, None, &sys).await;
    server_task.abort();

    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let out_text = res.out.join("\n");
    assert!(out_text.contains("concurrency: 3 (max 8)"), "{out_text}");
    assert!(out_text.contains("imported docs: 6"), "{out_text}");
    assert_eq!(total_reqs.load(Ordering::SeqCst), 6);

    let peak = max_in_flight.load(Ordering::SeqCst);
    assert!(
        peak > 1 && peak <= 3,
        "expected peak concurrency in 2..=3 for 6 pending docs, got {peak}"
    );

    let ckpt = load_checkpoint(&checkpoint_path(&sys.home)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ckpt.len(), 6, "all 6 docs should be checkpointed cleanly");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn parallel_import_handles_throttle_error_and_records_partial_checkpoint() {
    let sys = temp_sys("throttle-partial");
    let root = Path::new(&sys.home);
    let mut argv = Vec::new();
    for idx in 0..6 {
        let p = root.join(format!("item_{idx}.md"));
        std::fs::write(&p, format!("Payload item_{idx}\n")).unwrap_or_else(|e| panic!("{e}"));
        argv.push(p.display().to_string());
    }
    let srv = test_http::serve(|req| {
        if req.contains("Payload item_2") {
            (
                429,
                r#"{"error":{"message":"too many requests"}}"#.to_owned(),
            )
        } else {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        }
    })
    .await;
    argv.extend(strs(&["--url", &srv.url, "--no-model"]));

    let res = run_import(&argv, None, &sys).await;
    assert_eq!(res.exit_code, 1);
    let out_text = res.out.join("\n");
    assert!(out_text.contains("imported docs: 5"), "{out_text}");
    assert!(out_text.contains("failed: 1"), "{out_text}");
    assert_eq!(res.err.len(), 1, "{:?}", res.err);
    assert!(res.err[0].contains("item_2.md"), "{:?}", res.err);
    assert!(res.err[0].contains("HTTP 429"), "{:?}", res.err);

    let ckpt = load_checkpoint(&checkpoint_path(&sys.home)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ckpt.len(), 5);

    let _ = std::fs::remove_dir_all(&sys.home);
}

fn zstd(text: &str) -> Vec<u8> {
    ruzstd::encoding::compress_to_vec(text.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest)
}

fn cold_archive(session_id: &str, events: &[(i64, &str)]) -> Vec<u8> {
    let mut lines = vec![
        json!({"kind": "header", "version": 1, "sessionId": session_id, "generation": "g1"})
            .to_string(),
    ];
    for (seq, event) in events {
        lines.push(
            json!({"kind": "event", "row": {"seq": seq, "event_json": event, "created_at": 1}})
                .to_string(),
        );
    }
    zstd(&lines.join("\n"))
}

fn build_sqlite_openclaw(root: &Path) -> PathBuf {
    let oc = root.join(".openclaw");
    let agent = oc.join("agents/main");
    std::fs::create_dir_all(agent.join("agent")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(agent.join("sessions/cold")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        agent.join("sessions/stale.jsonl"),
        r#"{"role":"user","content":"Stale legacy transcript"}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let conn = rusqlite::Connection::open(agent.join("agent/openclaw-agent.sqlite"))
        .unwrap_or_else(|e| panic!("{e}"));
    conn.execute_batch(
        "CREATE TABLE session_windows (
           session_id TEXT NOT NULL PRIMARY KEY,
           session_key TEXT NOT NULL,
           session_scope TEXT NOT NULL DEFAULT 'conversation',
           created_at INTEGER NOT NULL,
           chat_type TEXT
         ) STRICT;
         CREATE TABLE transcript_events (
           session_id TEXT NOT NULL,
           seq INTEGER NOT NULL,
           event_json TEXT,
           created_at INTEGER NOT NULL,
           event_zstd BLOB,
           PRIMARY KEY (session_id, seq)
         ) STRICT;
         CREATE TABLE session_transcript_cold_archives (
           session_id TEXT NOT NULL PRIMARY KEY,
           archive_name TEXT NOT NULL UNIQUE,
           storage TEXT NOT NULL,
           archive_blob BLOB
         ) STRICT;
         CREATE TABLE session_transcript_cold_archive_chunks (
           session_id TEXT NOT NULL,
           chunk_index INTEGER NOT NULL,
           archive_name TEXT NOT NULL UNIQUE,
           archive_blob BLOB,
           PRIMARY KEY (session_id, chunk_index)
         ) STRICT, WITHOUT ROWID;
         INSERT INTO session_windows VALUES
           ('w-dm', 'agent:main:telegram:direct:42', 'conversation', 1, 'direct'),
           ('w-group', 'agent:main:telegram:group:-100', 'group', 2, 'group'),
           ('w-main', 'agent:main:main', 'conversation', 3, NULL);",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let header = r#"{"type":"session","id":"w-dm","cwd":"/srv/otto"}"#;
    let user = r#"{"type":"message","id":"e1","message":{"role":"user","content":[{"type":"text","text":"Which database do we use?"}]}}"#;
    let tool = r#"{"type":"message","id":"e2","message":{"role":"toolResult","content":"ok"}}"#;
    let answer = r#"{"type":"message","id":"e3","message":{"role":"assistant","content":[{"type":"text","text":"PostgreSQL 18."}]}}"#;
    let follow = r#"{"type":"message","id":"e4","message":{"role":"user","content":"Thanks"}}"#;
    let cold_name = format!("{}.jsonl.zst", "a".repeat(64));
    std::fs::write(
        agent.join("sessions/cold").join(&cold_name),
        cold_archive("w-dm", &[(1, header), (2, user)]),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    conn.execute(
        "INSERT INTO session_transcript_cold_archives VALUES ('w-dm', ?1, 'file', NULL)",
        rusqlite::params![cold_name],
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let insert = "INSERT INTO transcript_events (session_id, seq, event_json, created_at, event_zstd) VALUES (?1, ?2, ?3, 1, ?4)";
    for (sid, seq, json, blob) in [
        ("w-dm", 1, None, None),
        ("w-dm", 2, None, None),
        ("w-dm", 3, Some(tool), None),
        ("w-dm", 4, None, Some(zstd(answer))),
        ("w-dm", 5, Some(follow), None),
        (
            "w-group",
            1,
            Some(r#"{"type":"message","message":{"role":"user","content":"Hello group"}}"#),
            None,
        ),
    ] {
        conn.execute(insert, rusqlite::params![sid, seq, json, blob])
            .unwrap_or_else(|e| panic!("{e}"));
    }

    let first = r#"{"type":"message","message":{"role":"user","content":"Deploy on Tuesdays"}}"#;
    let second = r#"{"type":"message","message":{"role":"assistant","content":"Noted."}}"#;
    conn.execute(
        "INSERT INTO session_transcript_cold_archives VALUES ('w-main', ?1, 'sqlite', ?2)",
        rusqlite::params![format!("{}.jsonl.zst", "b".repeat(64)), vec![0_u8]],
    )
    .unwrap_or_else(|e| panic!("{e}"));
    for (idx, seq, event) in [(0, 1, first), (1, 2, second)] {
        conn.execute(
            "INSERT INTO session_transcript_cold_archive_chunks VALUES ('w-main', ?1, ?2, ?3)",
            rusqlite::params![
                idx,
                format!("{}.jsonl.zst", idx.to_string().repeat(64)),
                cold_archive("w-main", &[(seq, event)])
            ],
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    oc
}

#[tokio::test]
async fn openclaw_sqlite_sessions_import_hot_compressed_and_cold_events() {
    let sys = temp_sys("sqlite");
    let oc = build_sqlite_openclaw(Path::new(&sys.home));

    let d =
        discover_openclaw(&oc, &sys.home, Some("main"), false).unwrap_or_else(|e| panic!("{e}"));
    assert!(d.warnings.is_empty(), "{:?}", d.warnings);
    assert_eq!(d.skipped_groups, 1);
    let sessions: Vec<&ImportItem> = d
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Session)
        .collect();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let dm = sessions
        .iter()
        .find(|s| s.session_key == "agent:main:telegram:direct:42")
        .unwrap_or_else(|| panic!("missing dm session"));
    assert_eq!(dm.turn_count, Some(3));
    assert!(sessions.iter().all(|s| s.text.is_empty()));
    let text = |i: &ImportItem| item_text(i).unwrap_or_else(|e| panic!("{e}")).into_owned();
    assert_eq!(
        text(dm),
        "User: Which database do we use?\n\nAssistant: PostgreSQL 18.\n\nUser: Thanks"
    );
    assert_eq!(dm.workspace.as_deref(), Some("/srv/otto"));
    assert!(
        dm.display_path
            .replace('\\', "/")
            .ends_with("agent/openclaw-agent.sqlite#w-dm"),
        "{}",
        dm.display_path
    );
    let main = sessions
        .iter()
        .find(|s| s.session_key == "agent:main:main")
        .unwrap_or_else(|| panic!("missing main session"));
    assert_eq!(text(main), "User: Deploy on Tuesdays\n\nAssistant: Noted.");

    let srv = test_http::serve(|_| {
        (
            200,
            r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
        )
    })
    .await;
    let base = strs(&[
        "openclaw",
        "--dir",
        &oc.display().to_string(),
        "--agent",
        "main",
        "--graph",
        "personal",
        "--url",
        &srv.url,
    ]);
    let run = |extra: &[&str]| {
        let mut argv = base.clone();
        argv.extend(strs(extra));
        argv
    };

    let dry = run_import(&run(&["--dry-run"]), None, &sys).await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    let dry_text = dry.out.join("\n");
    assert!(dry_text.contains("sessions: 2"), "{dry_text}");
    assert!(dry_text.contains("skipped (group chats): 1"), "{dry_text}");

    let groups = run_import(&run(&["--dry-run", "--include-groups"]), None, &sys).await;
    let groups_text = groups.out.join("\n");
    assert!(groups_text.contains("sessions: 3"), "{groups_text}");
    assert!(srv.requests().is_empty());

    let first = run_import(&run(&["--no-model"]), None, &sys).await;
    assert_eq!(first.exit_code, 0, "{:?}", first.err);
    let sent = srv.requests().join("\n");
    assert!(sent.contains("PostgreSQL 18."), "{sent}");
    assert!(sent.contains("Deploy on Tuesdays"), "{sent}");
    assert!(
        first.out.join("\n").contains("imported sessions: 2"),
        "{:?}",
        first.out
    );
    let second = run_import(&run(&["--no-model"]), None, &sys).await;
    let second_text = second.out.join("\n");
    assert!(
        second_text.contains("imported sessions: 0"),
        "{second_text}"
    );
    assert!(
        second_text.contains("skipped (already imported): 2"),
        "{second_text}"
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[cfg(unix)]
#[tokio::test]
async fn worker_import_stops_after_provider_usage_limit() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut sys = temp_sys("worker-quota");
    let root = PathBuf::from(&sys.home);
    let sa_dir = root.join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\nprovider = \"codex\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
    let calls = root.join("calls.txt");
    let fake_worker = bin_dir.join("superaligned-worker");
    std::fs::write(
        &fake_worker,
        format!(
            "#!/bin/sh\necho x >> \"{}\"\necho \"codex exited with exit status: 1: You've hit your usage limit. Try again at 7:10 PM.\" >&2\nexit 1\n",
            calls.display()
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::set_permissions(&fake_worker, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("{e}"));
    sys.env
        .insert("PATH".to_owned(), bin_dir.display().to_string());

    let mut argv = Vec::new();
    for i in 0..6 {
        let p = root.join(format!("doc_{i}.md"));
        std::fs::write(&p, format!("Document {i}.\n")).unwrap_or_else(|e| panic!("{e}"));
        argv.push(p.display().to_string());
    }
    argv.extend(strs(&["--concurrency", "1"]));

    let res = run_import(&argv, None, &sys).await;
    assert_eq!(res.exit_code, 1, "{:?}", res.out);
    let n = std::fs::read_to_string(&calls)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(n, 1, "{:?}", res.err);
    let err = res.err.join("\n");
    assert!(err.contains("usage limit"), "{err}");
    assert!(err.contains("import stopped"), "{err}");
    assert!(err.contains("5 item(s) not attempted"), "{err}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn openclaw_db_merges_live_and_cold_events_in_seq_order() {
    let sys = temp_sys("sqlite-merge");
    let oc = build_sqlite_openclaw(Path::new(&sys.home));
    let agent = oc.join("agents/main");
    let db = agent.join("agent/openclaw-agent.sqlite");
    let cold = agent.join("sessions/cold");
    let conn = rusqlite::Connection::open(&db).unwrap_or_else(|e| panic!("{e}"));
    let put_cold = |sid: &str, ch: char, events: &[(i64, &str)]| {
        let name = format!("{}.jsonl.zst", ch.to_string().repeat(64));
        std::fs::write(cold.join(&name), cold_archive(sid, events))
            .unwrap_or_else(|e| panic!("{e}"));
        conn.execute(
            "INSERT INTO session_transcript_cold_archives VALUES (?1, ?2, 'file', NULL)",
            rusqlite::params![sid, name],
        )
        .unwrap_or_else(|e| panic!("{e}"));
    };
    put_cold("w-mix", 'd', &[(1, "c1"), (3, "c3"), (4, "c4"), (6, "c6")]);
    put_cold("w-cold", 'e', &[(1, "k1"), (2, "k2")]);
    conn.execute_batch(
        "INSERT INTO session_windows VALUES
           ('w-mix', 'agent:main:mix', 'conversation', 4, 'direct'),
           ('w-cold', 'agent:main:cold', 'conversation', 5, 'direct');",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    for (seq, json, blob) in [
        (1, Some("l1"), None),
        (2, None, Some(zstd("l2"))),
        (4, None, None),
        (5, Some("l5"), None),
    ] {
        conn.execute(
            "INSERT INTO transcript_events (session_id, seq, event_json, created_at, event_zstd) VALUES ('w-mix', ?1, ?2, 1, ?3)",
            rusqlite::params![seq, json, blob],
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    drop(conn);

    let collect = |id: &str| {
        let mut got = Vec::new();
        let mut warnings = Vec::new();
        let mut errors = Vec::new();
        openclaw_db::for_each_window(
            &db,
            &cold,
            Some(id),
            &mut warnings,
            &mut errors,
            |_, events| {
                got.extend(events);
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(errors.is_empty(), "{errors:?}");
        got
    };
    assert_eq!(collect("w-mix"), ["l1", "l2", "c3", "c4", "l5", "c6"]);
    assert_eq!(collect("w-cold"), ["k1", "k2"]);
}

#[tokio::test]
async fn openclaw_import_fails_when_a_session_or_database_cannot_be_read() {
    let sys = temp_sys("sqlite-bad");
    let oc = build_sqlite_openclaw(Path::new(&sys.home));
    let db = oc.join("agents/main/agent/openclaw-agent.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap_or_else(|e| panic!("{e}"));
    conn.execute_batch(
        "ALTER TABLE transcript_events RENAME TO strict_events;
         CREATE TABLE transcript_events (session_id TEXT, seq INTEGER, event_json TEXT, created_at INTEGER, event_zstd BLOB);
         INSERT INTO transcript_events SELECT * FROM strict_events;
         INSERT INTO transcript_events VALUES ('w-dm', 'bad', NULL, 1, NULL);",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    drop(conn);
    let broken = oc.join("agents/other/agent");
    std::fs::create_dir_all(&broken).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(broken.join("openclaw-agent.sqlite"), "not a database")
        .unwrap_or_else(|e| panic!("{e}"));

    let d = discover_openclaw(&oc, &sys.home, None, false).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(d.errors.len(), 2, "{:?}", d.errors);
    assert!(
        d.errors.iter().any(|e| e.contains("session w-dm")),
        "{:?}",
        d.errors
    );
    let keys: Vec<&str> = d.items.iter().map(|i| i.session_key.as_str()).collect();
    assert!(keys.contains(&"agent:main:main"), "{keys:?}");
    assert!(!keys.contains(&"agent:main:telegram:direct:42"), "{keys:?}");

    let argv = strs(&[
        "openclaw",
        "--dir",
        &oc.display().to_string(),
        "--graph",
        "personal",
        "--url",
        "http://127.0.0.1:9",
        "--dry-run",
    ]);
    let res = run_import(&argv, None, &sys).await;
    assert_eq!(res.exit_code, 1, "{:?}", res.out);
    assert_eq!(res.err.len(), 2, "{:?}", res.err);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn identical_files_at_different_paths_get_distinct_idempotency_keys() {
    let sys = temp_sys("idem-src");
    let a = Path::new(&sys.home).join("a.md");
    let b = Path::new(&sys.home).join("b.md");
    for p in [&a, &b] {
        std::fs::write(p, "Same paragraph.").unwrap_or_else(|e| panic!("{e}"));
    }
    let srv = test_http::serve(|_| {
        (
            200,
            r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
        )
    })
    .await;
    let res = run_import(
        &strs(&[
            &a.display().to_string(),
            &b.display().to_string(),
            "--url",
            &srv.url,
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let keys: BTreeSet<String> = srv
        .requests()
        .iter()
        .filter_map(|r| {
            let body = r.split("\r\n\r\n").nth(1)?;
            let v: Value = serde_json::from_str(body).ok()?;
            v["idempotency_key"].as_str().map(str::to_owned)
        })
        .collect();
    assert_eq!(keys.len(), 2, "{keys:?}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[cfg(unix)]
#[tokio::test]
async fn worker_import_transcripts_are_private_and_removed_on_failure() {
    use std::os::unix::fs::PermissionsExt as _;

    let mut sys = temp_sys("worker-private");
    let root = PathBuf::from(&sys.home);
    let oc = root.join(".openclaw");
    std::fs::create_dir_all(oc.join("agents/main/sessions")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        oc.join("agents/main/sessions/dm_1.jsonl"),
        "{\"type\":\"session\",\"key\":\"agent:main:dm:1\"}\n{\"role\":\"user\",\"content\":\"hello\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let sa_dir = root.join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("worker.toml"),
        "server_url = \"http://127.0.0.1:8787\"\nprovider = \"openai\"\nllm_base_url = \"https://openrouter.ai/api/v1\"\nllm_model = \"openai/gpt-4.1-mini\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
    let log = root.join("worker-file.txt");
    let fake = bin_dir.join("superaligned-worker");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nfor a; do last=$a; done\nprintf '%s\\n' \"$last\" > \"{l}\"\n/bin/ls -l \"$last\" >> \"{l}\"\nexit 1\n",
            l = log.display()
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
        .unwrap_or_else(|e| panic!("{e}"));
    sys.env
        .insert("PATH".to_owned(), bin_dir.display().to_string());

    let res = run_import(
        &strs(&[
            "openclaw",
            "--dir",
            &oc.display().to_string(),
            "--graph",
            "work",
        ]),
        None,
        &sys,
    )
    .await;
    assert_eq!(res.exit_code, 1, "{:?}", res.out);
    let recorded = std::fs::read_to_string(&log).unwrap_or_default();
    let mut lines = recorded.lines();
    let tmp = lines.next().unwrap_or_default();
    let listing = lines.next().unwrap_or_default();
    assert!(listing.starts_with("-rw-------"), "{recorded}");
    assert!(!Path::new(tmp).exists(), "{tmp}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn import_to_another_origin_sends_neither_the_cloud_token_nor_the_worker_key() {
    let (_, cloud) = FakeCloud::start().await;
    let own = test_http::serve(|_| (200, "{}".to_owned())).await;
    let other = test_http::serve(|_| (401, "{}".to_owned())).await;
    let sys = temp_sys("other-origin");
    let expires_at = aclp_hooks::cloud::now_secs() + 3000;
    sign_in(&sys.home, &cloud.url, "refresh-0", expires_at);
    let note = Path::new(&sys.home).join("note.md");
    std::fs::write(&note, "Deploy on Tuesdays.\n").unwrap_or_else(|e| panic!("{e}"));
    let note = note.display().to_string();
    let import = async |url: &str| {
        let argv = strs(&[&note, "--url", url, "--graph", "work"]);
        run_import(&argv, None, &sys).await.exit_code
    };

    assert_eq!(import(&other.url).await, 1);
    let worker = format!(
        "server_url = \"{}\"\ntoken = \"worker-key\"\nprovider = \"passthrough\"\n",
        own.url
    );
    let path = Path::new(&sys.home).join(".superaligned/worker.toml");
    std::fs::write(path, worker).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(import(&other.url).await, 1);
    assert_eq!(import(&own.url).await, 0);

    let sent = |stub: &test_http::Stub| -> Vec<String> {
        stub.requests().iter().map(|r| bearer(r)).collect()
    };
    assert_eq!(sent(&other), ["", ""]);
    assert_eq!(sent(&own), ["worker-key"]);
    assert!(token_requests(&cloud).is_empty());

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn parse_import_args_validates_claude_memory_source() {
    let ok =
        parse_import_args(&strs(&["claude-memory", "--dry-run"])).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ok.source, ImportSource::ClaudeMemory);
    assert!(ok.dry_run);

    let extra = parse_import_args(&strs(&["claude-memory", "extra"]));
    assert!(extra.is_err(), "extra arg must be rejected");

    let with_dir = parse_import_args(&strs(&["claude-memory", "--dir", "/tmp"]));
    assert!(with_dir.is_err(), "--dir must be rejected");

    let with_agent = parse_import_args(&strs(&["claude-memory", "--agent", "main"]));
    assert!(with_agent.is_err(), "--agent must be rejected");

    let with_groups = parse_import_args(&strs(&["claude-memory", "--include-groups"]));
    assert!(with_groups.is_err(), "--include-groups must be rejected");
}

#[tokio::test]
async fn claude_memory_import_maps_workspace_category_skips_index_and_checkpoints() {
    let sys = temp_sys("claude-memory");
    let projects = Path::new(&sys.home).join(".claude").join("projects");

    let proj_a = projects.join("-Users-alice-repos-sa-pgvector");
    let proj_a_mem = proj_a.join("memory");
    std::fs::create_dir_all(&proj_a_mem).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a.join("session-1.jsonl"),
        "{\"type\":\"user\",\"cwd\":\"/Users/alice/repos/sa-pgvector\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a_mem.join("MEMORY.md"),
        "# Memory Index\n\n- [User Role](user_role.md) — Staff engineer\n- [Testing](feedback_testing.md): No mocks\n* [Deploy](project_deploy.md) - Release notes\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a_mem.join("user_role.md"),
        "---\nname: User Role\ntype: user\n---\nPrefers concise Rust diffs without comments.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a_mem.join("feedback_testing.md"),
        "---\nmetadata:\n  type: feedback\n---\nNever mock Postgres in integration tests.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a_mem.join("project_deploy.md"),
        "---\ntype: project\n---\nEngine ships from feat/engine-v068.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let proj_b = projects.join("-Users-alice-notes");
    let proj_b_mem = proj_b.join("memory");
    std::fs::create_dir_all(&proj_b_mem).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_b_mem.join("MEMORY.md"),
        "# Notes\n- [Linear](ref_linear.md) — Issue tracker pointer\n- Always run cargo fmt before committing.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_b_mem.join("ref_linear.md"),
        "---\ntype: reference\n---\nBugs are tracked in Endurance board superaligned.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let srv = test_http::serve(|req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.to_owned())
        }
    })
    .await;

    let dry = run_import(
        &strs(&["claude-memory", "--dry-run", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
    assert!(dry.out.join("\n").contains("docs: 5"), "{:?}", dry.out);
    assert!(srv.requests().is_empty());

    let first = run_import(
        &strs(&["claude-memory", "--no-model", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(first.exit_code, 0, "{:?}", first.err);
    assert!(
        first.out.join("\n").contains("imported docs: 5"),
        "{:?}",
        first.out
    );

    let reqs = srv.requests();
    assert_eq!(reqs.len(), 5, "{reqs:?}");

    let mut writes: Vec<(String, String, String)> = Vec::new();
    for raw_req in &reqs {
        let body = raw_req.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let parsed: Value = serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"));
        let ops = parsed["operations"]
            .as_array()
            .unwrap_or_else(|| panic!("missing operations: {parsed}"));
        for op in ops {
            let content = op["content"].as_str().unwrap_or_default().to_owned();
            let category = op["category"].as_str().unwrap_or_default().to_owned();
            let workspace = op["workspace"].as_str().unwrap_or_default().to_owned();
            assert!(!content.contains("user_role.md"), "{content}");
            assert!(!content.contains("feedback_testing.md"), "{content}");
            assert!(!content.contains("project_deploy.md"), "{content}");
            assert!(!content.contains("ref_linear.md"), "{content}");
            writes.push((workspace, category, content));
        }
    }

    assert!(writes.iter().any(|(ws, cat, body)| {
        ws == "/Users/alice/repos/sa-pgvector"
            && cat == "preference"
            && body.contains("concise Rust diffs")
    }));
    assert!(writes.iter().any(|(ws, cat, body)| {
        ws == "/Users/alice/repos/sa-pgvector"
            && cat == "correction"
            && body.contains("Never mock Postgres")
    }));
    assert!(writes.iter().any(|(ws, cat, body)| {
        ws == "/Users/alice/repos/sa-pgvector"
            && cat == "decision"
            && body.contains("feat/engine-v068")
    }));
    assert!(writes.iter().any(|(ws, cat, body)| {
        ws == "/Users/alice/notes" && cat == "fact" && body.contains("Always run cargo fmt")
    }));
    assert!(writes.iter().any(|(ws, cat, body)| {
        ws == "/Users/alice/notes" && cat == "fact" && body.contains("Endurance board superaligned")
    }));

    let second = run_import(
        &strs(&["claude-memory", "--no-model", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(second.exit_code, 0, "{:?}", second.err);
    let second_text = second.out.join("\n");
    assert!(second_text.contains("imported docs: 0"), "{second_text}");
    assert!(
        second_text.contains("skipped (already imported): 5"),
        "{second_text}"
    );
    assert_eq!(srv.requests().len(), 5);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn dry_run_json_counts_by_workspace_and_live_json_streams_monotonic_ndjson() {
    let sys = temp_sys("json-progress");
    let root = Path::new(&sys.home);

    let projects = root.join(".claude").join("projects");
    let proj_a = projects.join("-Users-bob-app");
    let proj_b = projects.join("-Users-bob-lib");
    std::fs::create_dir_all(proj_a.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(proj_b.join("memory")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a.join("s1.jsonl"),
        "{\"type\":\"user\",\"cwd\":\"/Users/bob/app\"}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a.join("memory/one.md"),
        "---\ntype: project\n---\nApp decision one.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_a.join("memory/two.md"),
        "---\ntype: user\n---\nApp preference two.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        proj_b.join("memory/three.md"),
        "---\ntype: reference\n---\nLib reference three.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    std::fs::write(root.join("CLAUDE.md"), "# Project\nUse pnpm.\n")
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        root.join("AGENTS.md"),
        "# Agents\nKeep commits single-line.\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let srv = test_http::serve(|req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            (
                200,
                r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
            )
        } else {
            (404, r#"{"error":{"message":"not found"}}"#.to_owned())
        }
    })
    .await;

    let mut dry_buf = Vec::new();
    let dry_cm = run_import_with_progress(
        &strs(&["claude-memory", "--dry-run", "--json", "--url", &srv.url]),
        None,
        &sys,
        &mut dry_buf,
    )
    .await;
    assert_eq!(dry_cm.exit_code, 0, "{:?}", dry_cm.err);
    assert!(dry_buf.is_empty());
    assert!(srv.requests().is_empty());
    assert!(!checkpoint_path(&sys.home).exists());
    assert_eq!(dry_cm.out.len(), 1);
    let cm_json: Value = serde_json::from_str(&dry_cm.out[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cm_json["source"], "claude-memory");
    assert_eq!(cm_json["graph"], "default");
    assert_eq!(cm_json["total"], 3);
    assert_eq!(cm_json["pending"], 3);
    assert_eq!(cm_json["already_imported"], 0);
    assert_eq!(cm_json["skipped_groups"], 0);
    let cm_ws = cm_json["workspaces"]
        .as_array()
        .unwrap_or_else(|| panic!("missing workspaces: {cm_json}"));
    assert_eq!(cm_ws.len(), 2, "{cm_ws:?}");
    assert!(
        cm_ws
            .iter()
            .any(|w| w["workspace"] == "/Users/bob/app" && w["count"] == 2),
        "{cm_ws:?}"
    );
    assert!(
        cm_ws
            .iter()
            .any(|w| w["workspace"] == "/Users/bob/lib" && w["count"] == 1),
        "{cm_ws:?}"
    );

    let dry_claude_md = run_import(
        &strs(&["claude-md", "--dry-run", "--json", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(dry_claude_md.exit_code, 0, "{:?}", dry_claude_md.err);
    let cmd_json: Value =
        serde_json::from_str(&dry_claude_md.out[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cmd_json["source"], "claude-md");
    assert_eq!(cmd_json["total"], 1);
    assert_eq!(cmd_json["pending"], 1);
    assert_eq!(
        cmd_json["workspaces"][0]["workspace"],
        canonical_string(root)
    );
    assert_eq!(cmd_json["workspaces"][0]["count"], 1);

    let dry_agents_md = run_import(
        &strs(&["agents-md", "--dry-run", "--json", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(dry_agents_md.exit_code, 0, "{:?}", dry_agents_md.err);
    let amd_json: Value =
        serde_json::from_str(&dry_agents_md.out[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(amd_json["source"], "agents-md");
    assert_eq!(amd_json["total"], 1);
    assert_eq!(amd_json["pending"], 1);
    assert_eq!(amd_json["workspaces"][0]["count"], 1);

    let mut progress_buf: Vec<u8> = Vec::new();
    let live = run_import_with_progress(
        &strs(&["claude-memory", "--no-model", "--json", "--url", &srv.url]),
        None,
        &sys,
        &mut progress_buf,
    )
    .await;
    assert_eq!(live.exit_code, 0, "{:?}", live.err);
    assert_eq!(live.out.len(), 1);

    let stream = String::from_utf8(progress_buf).unwrap_or_else(|e| panic!("{e}"));
    let progress_lines: Vec<Value> = stream
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect();
    assert_eq!(progress_lines.len(), 3, "{progress_lines:?}");
    let mut prev_done = 0u64;
    for entry in &progress_lines {
        assert_eq!(entry["source"], "claude-memory");
        assert_eq!(entry["total"], 3);
        let done = entry["done"].as_u64().unwrap_or(0);
        assert!(
            done > prev_done,
            "done must be strictly increasing: {progress_lines:?}"
        );
        prev_done = done;
    }
    assert_eq!(prev_done, 3);

    let summary: Value = serde_json::from_str(&live.out[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(summary["source"], "claude-memory");
    assert_eq!(summary["graph"], "default");
    assert_eq!(summary["imported_docs"], 3);
    assert_eq!(summary["imported_sessions"], 0);
    assert_eq!(summary["already_imported"], 0);
    assert_eq!(summary["skipped_groups"], 0);
    assert_eq!(summary["failed"], 0);
    assert_eq!(summary["errors"], json!([]));

    let dry_after = run_import(
        &strs(&["claude-memory", "--dry-run", "--json", "--url", &srv.url]),
        None,
        &sys,
    )
    .await;
    assert_eq!(dry_after.exit_code, 0, "{:?}", dry_after.err);
    let after_json: Value =
        serde_json::from_str(&dry_after.out[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(after_json["total"], 3);
    assert_eq!(after_json["pending"], 0);
    assert_eq!(after_json["already_imported"], 3);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[test]
fn a_cloud_choice_without_the_worker_binary_never_stores_files_as_written() {
    let sys = temp_sys("cloud-no-worker");
    let toml = Path::new(&sys.home).join(".superaligned/worker.toml");
    std::fs::create_dir_all(toml.parent().unwrap_or(Path::new(&sys.home)))
        .unwrap_or_else(|e| panic!("{e}"));
    let mode = |provider: &str| {
        std::fs::write(&toml, format!("provider = \"{provider}\"\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        let cfg = crate::commands::worker::load_worker_config_summary_for(&sys)
            .unwrap_or_else(|e| panic!("{e}"));
        let args = parse_import_args(&strs(&["openclaw"])).unwrap_or_else(|e| panic!("{e}"));
        select_execution_mode(&args, None, Some(&cfg), &sys).map(|m| m.label())
    };
    assert!(mode("cloud").is_err_and(|e| e.contains("superaligned-worker")));
    assert!(mode("passthrough").is_ok_and(|label| label.contains("as it is")));
    let _ = std::fs::remove_dir_all(&sys.home);
}

#[derive(Default)]
struct FakeGraph {
    next: usize,
    active: std::collections::BTreeMap<String, String>,
    corrected: BTreeSet<String>,
    replays: std::collections::BTreeMap<String, Value>,
    refuse_retract: bool,
}

impl FakeGraph {
    fn apply(&mut self, body: &Value) -> (u16, String) {
        let key = body["idempotency_key"].as_str().map(str::to_owned);
        if let Some(reply) = key.as_ref().and_then(|k| self.replays.get(k)) {
            return (200, reply.to_string());
        }
        let mut results = Vec::new();
        for op in body["operations"].as_array().into_iter().flatten() {
            if op["op"] == "retract" {
                let id = op["target_id"].as_str().unwrap_or_default();
                if self.refuse_retract {
                    return (500, r#"{"error":{"message":"down"}}"#.to_owned());
                }
                if self.corrected.contains(id) {
                    return (
                        409,
                        r#"{"error":{"message":"already replaced"}}"#.to_owned(),
                    );
                }
                self.active.remove(id);
                results.push(serde_json::json!({"kind": "retracted", "id": id, "replay": false}));
                continue;
            }
            let content = op["content"].as_str().unwrap_or_default();
            if let Some((id, _)) = self.active.iter().find(|(_, c)| *c == content) {
                results.push(serde_json::json!({"kind": "deduplicated", "kept_id": id}));
                continue;
            }
            self.next += 1;
            let id = format!("mem-{}", self.next);
            self.active.insert(id.clone(), content.to_owned());
            results.push(serde_json::json!({"kind": "written", "id": id, "superseded_ids": []}));
        }
        let reply =
            serde_json::json!({"revision": 1, "idempotent_replay": false, "results": results});
        if let Some(key) = key {
            self.replays.insert(key, reply.clone());
        }
        (200, reply.to_string())
    }
}

#[tokio::test]
async fn importing_a_changed_document_retracts_only_the_text_it_no_longer_has() {
    use std::sync::{Arc, Mutex};

    let sys = temp_sys("reimport");
    let graph = Arc::new(Mutex::new(FakeGraph::default()));
    let on_server = Arc::clone(&graph);
    let srv = test_http::serve(move |req| {
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let body: Value = serde_json::from_str(body).unwrap_or_default();
        on_server
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .apply(&body)
    })
    .await;
    let doc = Path::new(&sys.home).join("phones.md");
    let copy = Path::new(&sys.home).join("copy.md");
    let import = async |path: &Path, text: &str| {
        std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
        run_import(
            &strs(&[&path.display().to_string(), "--url", &srv.url, "--no-model"]),
            None,
            &sys,
        )
        .await
    };
    let active = || -> Vec<String> {
        let mut texts: Vec<String> = graph
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .active
            .values()
            .cloned()
            .collect();
        texts.sort();
        texts
    };

    assert_eq!(import(&doc, "extension 4417").await.exit_code, 0);
    assert_eq!(import(&doc, "extension 9026").await.exit_code, 0);
    assert_eq!(active(), ["extension 9026"]);

    assert_eq!(import(&doc, "extension 4417").await.exit_code, 0);
    assert_eq!(active(), ["extension 4417"], "changing it back");

    assert_eq!(import(&copy, "extension 4417").await.exit_code, 0);
    assert_eq!(import(&doc, "extension 5000").await.exit_code, 0);
    assert_eq!(
        active(),
        ["extension 4417", "extension 5000"],
        "text that another document still has stays"
    );

    {
        let mut g = graph.lock().unwrap_or_else(|e| panic!("{e}"));
        let id = g
            .active
            .iter()
            .find(|(_, c)| *c == "extension 5000")
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        g.corrected.insert(id);
    }
    let res = import(&doc, "extension 6000").await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);

    graph
        .lock()
        .unwrap_or_else(|e| panic!("{e}"))
        .refuse_retract = true;
    let res = import(&doc, "extension 7000").await;
    assert_eq!(res.exit_code, 1);
    assert!(
        res.err.join("\n").contains("could not be retracted"),
        "{:?}",
        res.err
    );
    graph
        .lock()
        .unwrap_or_else(|e| panic!("{e}"))
        .refuse_retract = false;
    assert_eq!(import(&doc, "extension 7000").await.exit_code, 0);
    let texts = active();
    assert!(!texts.contains(&"extension 6000".to_owned()), "{texts:?}");
    assert!(texts.contains(&"extension 7000".to_owned()), "{texts:?}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn each_server_gets_its_own_import_and_keeps_its_own_ids() {
    let sys = temp_sys("two-servers");
    let server = async |name: &'static str| {
        test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            let text = body["operations"][0]["content"].as_str();
            let id = format!("{name}: {}", text.unwrap_or_default());
            (
                200,
                json!({ "results": [{ "kind": "written", "id": id }] }).to_string(),
            )
        })
        .await
    };
    let first = server("first").await;
    let second = server("second").await;
    let note = Path::new(&sys.home).join("note.md");
    let import = async |url: &str, text: &str| {
        std::fs::write(&note, text).unwrap_or_else(|e| panic!("{e}"));
        let argv = strs(&[&note.display().to_string(), "--url", url, "--no-model"]);
        let res = run_import(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        res.out.join("\n")
    };

    import(&first.url, "Deploy on Tuesdays.").await;
    let out = import(&second.url, "Deploy on Tuesdays.").await;
    assert!(out.contains("imported docs: 1"), "{out}");
    assert_eq!(second.requests().len(), 1);

    let out = import(&first.url, "Deploy on Tuesdays.").await;
    assert!(out.contains("skipped (already imported): 1"), "{out}");
    assert!(out.contains("--reset-checkpoint"), "{out}");
    assert_eq!(first.requests().len(), 1);

    import(&first.url, "Deploy on Mondays.").await;
    let sent = first.requests();
    assert_eq!(sent.len(), 3);
    assert!(
        sent[2].contains(r#""target_id":"first: Deploy on Tuesdays.""#),
        "{}",
        sent[2]
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn a_checkpoint_without_a_server_still_counts_as_imported() {
    let sys = temp_sys("old-checkpoint");
    let srv = test_http::serve(|_| (200, r#"{"results":[{"id":"new-id"}]}"#.to_owned())).await;
    let note = Path::new(&sys.home).join("note.md");
    std::fs::write(&note, "Deploy on Tuesdays.").unwrap_or_else(|e| panic!("{e}"));
    let entry = CheckpointEntry {
        sha256: sha256_hex("Deploy on Tuesdays."),
        graph: "default".to_owned(),
        imported_at: "2026-12-01T00:00:00Z".to_owned(),
        written: vec!["old-id".to_owned()],
        shared: Vec::new(),
    };
    let key = format!("file:{}", canonical_string(&note));
    let path = checkpoint_path(&sys.home);
    save_checkpoint(&path, &CheckpointMap::from([(key, entry)])).unwrap_or_else(|e| panic!("{e}"));
    let import = async |extra: &[&str]| {
        let note = note.display().to_string();
        let mut argv = strs(&[&note, "--url", &srv.url, "--no-model"]);
        argv.extend(strs(extra));
        let res = run_import(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        res.out.join("\n")
    };

    let out = import(&["--dry-run"]).await;
    assert!(out.contains("--reset-checkpoint"), "{out}");
    let out = import(&[]).await;
    assert!(out.contains("skipped (already imported): 1"), "{out}");
    assert!(srv.requests().is_empty());

    let out = import(&["--reset-checkpoint"]).await;
    assert!(out.contains("imported docs: 1"), "{out}");
    let sent = srv.requests();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].contains("old-id"), "{}", sent[1]);
    let saved = load_checkpoint(&path).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(saved.len(), 1);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn a_file_imported_under_one_cloud_address_counts_for_the_other() {
    let sys = temp_sys("cloud-addresses");
    let note = Path::new(&sys.home).join("note.md");
    std::fs::write(&note, "Deploy on Tuesdays.").unwrap_or_else(|e| panic!("{e}"));
    let entry = CheckpointEntry {
        sha256: sha256_hex("Deploy on Tuesdays."),
        graph: "default".to_owned(),
        imported_at: "2026-12-01T00:00:00Z".to_owned(),
        written: vec!["old-id".to_owned()],
        shared: Vec::new(),
    };
    let key = format!(
        "https://app.superaligned.to file:{}",
        canonical_string(&note)
    );
    save_checkpoint(
        &checkpoint_path(&sys.home),
        &CheckpointMap::from([(key, entry)]),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    for (url, skipped) in [
        ("https://app.superaligned.to", 1),
        ("https://platform.superaligned.to", 1),
        ("https://staging.superaligned.to", 0),
    ] {
        let note = note.display().to_string();
        let argv = strs(&[&note, "--url", url, "--no-model", "--dry-run"]);
        let res = run_import(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let line = format!("skipped (already imported): {skipped}");
        assert!(res.out.contains(&line), "{url}: {:?}", res.out);
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

const APP_CHAT: &str = "0b5e1f2a-1111-4222-8333-444455556666";
const APP_CODEX: &str = "019b6a3c-7d10-7e21-9a55-0c1d2e3f4a5b";
const APP_CLINE: &str = "1767042000123";
const APP_ANTIGRAVITY: &str = "5d2c8b7a-2222-4333-8444-9999aaaabbbb";
const OWN_CHAT: &str = "7c9d0e1f-5555-4666-8777-888899990000";

fn write_file(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
    }
    std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
}

fn list_app_sessions(sys: &Sys, text: &str) {
    write_file(&Path::new(&state_dir(&sys.home)).join("app-sessions"), text);
}

async fn dry_run_json(sys: &Sys, argv: &[&str]) -> Value {
    let mut argv = strs(argv);
    argv.extend(strs(&["--no-model", "--dry-run", "--json"]));
    let res = run_import(&argv, None, sys).await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    serde_json::from_str(&res.out[0]).unwrap_or_else(|e| panic!("{e}"))
}

#[tokio::test]
async fn session_files_of_app_chats_are_skipped_in_every_run() {
    let sys = temp_sys("app-files");
    let root = Path::new(&sys.home);
    list_app_sessions(
        &sys,
        &format!("{APP_CHAT}\n{APP_CODEX}\n{APP_CLINE}\n{APP_ANTIGRAVITY}\n"),
    );
    let codex = format!("rollout-2026-12-29T20-19-53-{APP_CODEX}.jsonl");
    let own_codex = format!("rollout-2026-12-29T20-19-53-{OWN_CHAT}.jsonl");
    let files = [
        (format!("{APP_CHAT}.jsonl"), "app chat"),
        (
            format!("{APP_CHAT}/subagents/agent-1.jsonl"),
            "app chat helper",
        ),
        (
            format!("{APP_CHAT}/subagents/workflows/wf_1/agent-1.jsonl"),
            "app chat workflow",
        ),
        (
            format!("brain/{APP_ANTIGRAVITY}/.system_generated/logs/transcript.jsonl"),
            "app chat antigravity",
        ),
        (codex, "app chat codex"),
        (
            format!("{APP_CLINE}/api_conversation_history.json"),
            "app chat cline",
        ),
        (format!("{OWN_CHAT}.jsonl"), "own chat"),
        (own_codex, "own chat codex"),
        ("notes.md".to_owned(), "own notes"),
    ];
    for (name, text) in &files {
        write_file(&root.join(name), text);
    }
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    let srv = test_http::serve(|_| {
        (
            200,
            r#"{"revision":1,"idempotent_replay":false,"results":[]}"#.to_owned(),
        )
    })
    .await;
    let run = async |extra: &[&str]| {
        let mut argv = strs(&names);
        argv.extend(strs(&["--url", &srv.url, "--no-model"]));
        argv.extend(strs(extra));
        let res = run_import(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        res.out
    };
    let has_line = |out: &[String], line: &str| {
        assert!(out.iter().any(|l| l == line), "{line}: {out:?}");
    };
    let skipped = "skipped (chats of Superaligned Desktop): 6";

    let dry = run(&["--dry-run"]).await;
    has_line(&dry, "docs: 3");
    has_line(&dry, skipped);
    let dry = dry_run_json(&sys, &names).await;
    assert_eq!(dry["total"], 3);
    assert_eq!(dry["pending"], 3);
    assert_eq!(dry["skipped_app_sessions"], 6);
    assert!(srv.requests().is_empty());

    let live = run(&["--json"]).await;
    let live: Value = serde_json::from_str(&live[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(live["imported_docs"], 3);
    assert_eq!(live["skipped_app_sessions"], 6);
    let sent = srv.requests();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|r| !r.contains("app chat")), "{sent:?}");

    let again = run(&[]).await;
    has_line(&again, "imported docs: 0");
    has_line(&again, "skipped (already imported): 3");
    has_line(&again, skipped);
    assert_eq!(srv.requests().len(), 3);

    let reset = run(&["--reset-checkpoint"]).await;
    has_line(&reset, "imported docs: 3");
    has_line(&reset, skipped);
    let sent = srv.requests();
    assert_eq!(sent.len(), 6);
    assert!(sent.iter().all(|r| !r.contains("app chat")), "{sent:?}");

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn listed_openclaw_chatgpt_and_claude_sessions_are_skipped() {
    let sys = temp_sys("app-sources");
    let root = Path::new(&sys.home);
    let files = build_sample_openclaw(&root.join("files"));
    let sqlite = build_sqlite_openclaw(&root.join("sqlite"));
    let chatgpt = root.join("chatgpt.json");
    let claude = root.join("claude.json");
    let gpt = |id: &str| {
        json!({"id": id, "title": id, "mapping": {"n": {"message": {
            "author": {"role": "user"}, "content": {"parts": ["hi"]}}}}})
    };
    let msg = json!([{"sender": "human", "text": "hi"}]);
    write_file(&chatgpt, &json!([gpt(APP_CHAT), gpt(OWN_CHAT)]).to_string());
    write_file(
        &claude,
        &json!([
            {"uuid": APP_CHAT, "name": APP_CHAT, "chat_messages": msg},
            {"uuid": OWN_CHAT, "name": OWN_CHAT, "chat_messages": msg}
        ])
        .to_string(),
    );
    let [files, sqlite, chatgpt, claude] =
        [&files, &sqlite, &chatgpt, &claude].map(|p| p.display().to_string());
    let cases: [(&[&str], u64); 4] = [
        (&["openclaw", "--dir", &files], 7),
        (&["openclaw", "--dir", &sqlite], 2),
        (&["chatgpt", &chatgpt], 2),
        (&["claude", &claude], 2),
    ];

    for (argv, total) in cases {
        let all = dry_run_json(&sys, argv).await;
        assert_eq!(all["total"], total, "{argv:?}");
        assert_eq!(all["skipped_app_sessions"], 0, "{argv:?}");
    }
    list_app_sessions(&sys, &format!("dm_chat\nw-dm\nMEMORY\n{APP_CHAT}\n"));
    for (argv, total) in cases {
        let rest = dry_run_json(&sys, argv).await;
        assert_eq!(rest["total"], total - 1, "{argv:?}");
        assert_eq!(rest["skipped_app_sessions"], 1, "{argv:?}");
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn only_a_readable_list_with_plain_ids_skips_sessions() {
    let sys = temp_sys("app-list");
    let root = Path::new(&sys.home);
    let long = "a".repeat(129);
    let names = [
        format!("{APP_CHAT}.jsonl"),
        format!("{APP_CODEX}.jsonl"),
        "a b.jsonl".to_owned(),
        "x.jsonl".to_owned(),
        format!("{long}.jsonl"),
    ];
    for name in &names {
        write_file(&root.join(name), name);
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let skipped = async || dry_run_json(&sys, &names).await["skipped_app_sessions"].clone();

    assert_eq!(skipped().await, 0);
    let mut argv = strs(&names);
    argv.extend(strs(&["--no-model", "--dry-run"]));
    let text = run_import(&argv, None, &sys).await.out.join("\n");
    assert!(!text.contains("Superaligned Desktop"), "{text}");

    let list = Path::new(&state_dir(&sys.home)).join("app-sessions");
    std::fs::create_dir_all(&list).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(skipped().await, 0);
    std::fs::remove_dir(&list).unwrap_or_else(|e| panic!("{e}"));

    list_app_sessions(&sys, &format!("../x\na b\n{long}\n\n"));
    assert_eq!(skipped().await, 0);

    let mut raw = format!("../x\r\n{APP_CHAT}\r\n\r\na b\r\n").into_bytes();
    raw.extend(b"\xff\xfe\n");
    raw.extend(APP_CODEX.as_bytes());
    std::fs::write(&list, raw).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(skipped().await, 2);

    let _ = std::fs::remove_dir_all(&sys.home);
}
