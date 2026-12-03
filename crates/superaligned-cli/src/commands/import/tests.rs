use bfm_engine::core::compat::Env;

use super::*;
use crate::args::strs;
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
            "--passthrough",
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
            "--passthrough",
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
            "--passthrough",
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
            "--passthrough",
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
async fn configured_llm_worker_invokes_bfm_worker_import_with_session_key_and_workspace() {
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
    let fake_worker = bin_dir.join("bfm-worker");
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
            .contains("worker LLM extraction (openai)")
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
