use std::io::Read as _;

use aclp_hooks::cloud::{Bearer, REFRESH_SESSION};
use aclp_hooks::{DispatchOptions, HookEnv, MAX_STDIN_BYTES, RunOptions};

use crate::args::has;
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn hook_usage() -> Vec<String> {
    crate::help::for_topic("hook")
}

#[must_use]
pub fn hook_env_from_sys(sys: &Sys) -> HookEnv {
    let mut env = HookEnv::with_paths(&sys.home, &sys.cwd);
    for (k, v) in &sys.env {
        env.vars.insert(k.clone(), v.clone());
    }
    env
}

fn check_hook_args(argv: &[String]) -> Result<(&str, &str), CommandResult> {
    if has(argv, "--help") || has(argv, "-h") {
        return Err(CommandResult::ok(hook_usage()));
    }
    if argv.is_empty() {
        return Err(CommandResult {
            exit_code: 1,
            out: hook_usage(),
            err: Vec::new(),
        });
    }
    if argv.len() != 2 || argv[0].starts_with('-') || argv[1].starts_with('-') {
        let mut err = vec!["expected <agent> <event>".to_owned()];
        err.extend(hook_usage());
        return Err(CommandResult::fail(err));
    }
    Ok((argv[0].as_str(), argv[1].as_str()))
}

fn strip_trailing_newline(text: String) -> Vec<String> {
    let trimmed = text
        .strip_suffix('\n')
        .unwrap_or(&text)
        .strip_suffix('\r')
        .unwrap_or_else(|| text.strip_suffix('\n').unwrap_or(&text));
    vec![trimmed.to_owned()]
}

pub async fn run_hook_with_stdin(argv: &[String], stdin: &str, sys: &Sys) -> CommandResult {
    let (harness, event) = match check_hook_args(argv) {
        Ok(pair) => pair,
        Err(early) => return early,
    };
    let env = hook_env_from_sys(sys);
    let output = aclp_hooks::run_hook(
        harness,
        event,
        stdin,
        RunOptions {
            env: Some(env),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    CommandResult {
        exit_code: u32::try_from(output.exit_code).unwrap_or(1),
        out: output
            .stdout
            .map(strip_trailing_newline)
            .unwrap_or_default(),
        err: output
            .stderr
            .map(strip_trailing_newline)
            .unwrap_or_default(),
    }
}

pub async fn run_hook(argv: &[String], sys: &Sys) -> CommandResult {
    if let Err(early) = check_hook_args(argv) {
        return early;
    }
    let stdin = tokio::task::spawn_blocking(|| {
        let mut buf = Vec::new();
        let limit = (MAX_STDIN_BYTES as u64).saturating_add(1);
        let _ = std::io::stdin().take(limit).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
    .await
    .unwrap_or_default();
    if argv[0] == REFRESH_SESSION {
        return refresh_session(&argv[1], &stdin, sys).await;
    }
    run_hook_with_stdin(argv, &stdin, sys).await
}

async fn refresh_session(url: &str, rejected: &str, sys: &Sys) -> CommandResult {
    let rejected = (!rejected.is_empty()).then_some(rejected);
    match Bearer::for_url(&sys.home, url).token(rejected).await {
        Ok(_) => CommandResult::ok(Vec::new()),
        Err(e) => CommandResult::fail(vec![e]),
    }
}

#[cfg(test)]
mod tests {
    use aclp_hooks::{HarnessId, HarnessScope, ServerAuth, ServerEntry, add_server};
    use serde_json::{Value, json};
    use superaligned_engine::core::compat::Env;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;
    use crate::args::strs;
    use crate::commands::test_http;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-hook-{tag}-{}-{}",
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

    async fn start_stub_aclp_server(reply_result: Value) -> String {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let result_val = reply_result.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16_384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let body_in = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                    let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
                    let id = rpc.get("id").cloned();
                    let response = match id {
                        Some(req_id) => {
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": result_val,
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        None => "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned(),
                    };
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}/aclp")
    }

    #[tokio::test]
    async fn hook_help_prints_usage_without_touching_home() {
        let sys = temp_sys("help");
        let help = run_hook(&strs(&["--help"]), &sys).await;
        assert_eq!(help.exit_code, 0);
        assert!(
            help.out
                .join("\n")
                .contains("superaligned hook <agent> <event>")
        );
        assert!(help.err.is_empty());

        let missing = run_hook(&[], &sys).await;
        assert_eq!(missing.exit_code, 1);
        assert!(
            missing
                .out
                .join("\n")
                .contains("superaligned hook <agent> <event>")
        );

        let bad = run_hook(&strs(&["claude-code"]), &sys).await;
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("expected <agent> <event>"));

        let entries: Vec<_> = std::fs::read_dir(&sys.home)
            .unwrap_or_else(|e| panic!("{e}"))
            .collect();
        assert!(entries.is_empty(), "help must not create files in home");
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn hook_dispatches_prompt_and_tool_guard_against_live_aclp_server() {
        let sys = temp_sys("live");
        let env = hook_env_from_sys(&sys);

        let ctx_url = start_stub_aclp_server(json!({
            "context": [{"content": "Recall from local worker."}]
        }))
        .await;
        add_server(
            &env,
            ServerEntry {
                name: "superaligned".to_owned(),
                endpoint: ctx_url,
                harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
                events: vec!["input.submitted".to_owned()],
                requests: vec!["input.submitted".to_owned()],
                auth: ServerAuth::None,
                on_error: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let res = run_hook_with_stdin(
            &strs(&["claude-code", "UserPromptSubmit"]),
            r#"{"session_id":"s-1","prompt":"hello"}"#,
            &sys,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(res.err.is_empty());
        assert_eq!(res.out.len(), 1);
        let parsed: Value = serde_json::from_str(&res.out[0]).unwrap_or_else(|e| panic!("{e}"));
        let ctx = parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert!(ctx.starts_with("<superaligned-memory>\n"), "{ctx}");
        assert!(ctx.contains("- Recall from local worker."), "{ctx}");
        assert!(ctx.contains("recall"), "{ctx}");
        assert!(ctx.contains("remember"), "{ctx}");
        assert!(ctx.ends_with("</superaligned-memory>"), "{ctx}");

        let deny_url = start_stub_aclp_server(json!({
            "decision": "deny",
            "reason": "policy denied"
        }))
        .await;
        add_server(
            &env,
            ServerEntry {
                name: "guard".to_owned(),
                endpoint: deny_url,
                harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
                events: vec!["tool.requested".to_owned()],
                requests: vec!["tool.requested".to_owned()],
                auth: ServerAuth::None,
                on_error: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let blocked = run_hook_with_stdin(
            &strs(&["claude-code", "PreToolUse"]),
            r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"rm -rf /"}}"#,
            &sys,
        )
        .await;
        assert_eq!(blocked.exit_code, 2, "{:?}", blocked.err);
        assert!(blocked.out.is_empty());
        assert!(
            blocked
                .err
                .first()
                .is_some_and(|l| l.contains("guard: policy denied")),
            "{:?}",
            blocked.err
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn read_only_mode_skips_capture_hooks_while_allowing_recall_injection() {
        let mut sys = temp_sys("read-only");
        sys.env
            .insert(aclp_hooks::MEMORY_READ_ONLY_ENV.to_owned(), "1".to_owned());
        let env = hook_env_from_sys(&sys);

        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = std::sync::Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen = std::sync::Arc::clone(&seen);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16_384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let body_in = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                    let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
                    let method = rpc
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    if let Ok(mut guard) = seen.lock() {
                        guard.push(method);
                    }
                    let response = match rpc.get("id").cloned() {
                        Some(req_id) => {
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {"context": [{"content": "Read-only recall works."}]}
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        None => "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned(),
                    };
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        let endpoint = format!("http://{addr}/aclp");

        add_server(
            &env,
            ServerEntry {
                name: "superaligned".to_owned(),
                endpoint: endpoint.clone(),
                harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
                events: vec![
                    "session.started".to_owned(),
                    "session.ended".to_owned(),
                    "input.submitted".to_owned(),
                    "tool.requested".to_owned(),
                    "tool.finished".to_owned(),
                    "model.finished".to_owned(),
                ],
                requests: vec!["input.submitted".to_owned()],
                auth: ServerAuth::None,
                on_error: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        add_server(
            &env,
            ServerEntry {
                name: "notify-only-capture".to_owned(),
                endpoint,
                harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
                events: vec!["input.submitted".to_owned()],
                requests: Vec::new(),
                auth: ServerAuth::None,
                on_error: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        for (event, stdin) in [
            ("SessionStart", r#"{"session_id":"s-ro"}"#),
            (
                "PreToolUse",
                r#"{"session_id":"s-ro","tool_name":"Bash","tool_input":{}}"#,
            ),
            (
                "PostToolUse",
                r#"{"session_id":"s-ro","tool_name":"Bash","tool_input":{},"tool_response":"ok"}"#,
            ),
            ("Stop", r#"{"session_id":"s-ro"}"#),
            ("SessionEnd", r#"{"session_id":"s-ro"}"#),
        ] {
            let skipped = run_hook_with_stdin(&strs(&["claude-code", event]), stdin, &sys).await;
            assert_eq!(skipped.exit_code, 0, "{event}: {:?}", skipped.err);
            assert!(skipped.out.is_empty(), "{event}: {:?}", skipped.out);
            assert!(skipped.err.is_empty(), "{event}: {:?}", skipped.err);
        }
        assert!(
            hits.lock()
                .map(|g| g.clone())
                .unwrap_or_default()
                .is_empty(),
            "capture hooks must not reach the server in read-only mode"
        );

        sys.env.insert(
            aclp_hooks::MEMORY_READ_ONLY_ENV.to_owned(),
            "true".to_owned(),
        );
        let recalled = run_hook_with_stdin(
            &strs(&["claude-code", "UserPromptSubmit"]),
            r#"{"session_id":"s-ro","prompt":"hello"}"#,
            &sys,
        )
        .await;
        assert_eq!(recalled.exit_code, 0, "{:?}", recalled.err);
        assert_eq!(recalled.out.len(), 1);
        assert!(
            recalled.out[0].contains("Read-only recall works."),
            "{}",
            recalled.out[0]
        );
        assert_eq!(
            hits.lock().map(|g| g.clone()).unwrap_or_default(),
            vec!["input.submitted".to_owned()],
            "only guarded recall request should be sent, never notify-only capture"
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    fn answer(result: Value) -> impl Fn(&str) -> (u16, String) {
        move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: Value = serde_json::from_str(body).unwrap_or_default();
            match rpc.get("id") {
                Some(id) => (
                    200,
                    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
                ),
                None => (202, String::new()),
            }
        }
    }

    fn register(sys: &Sys, name: &str, url: &str, events: &[&str], requests: &[&str]) {
        add_server(
            &hook_env_from_sys(sys),
            ServerEntry {
                name: name.to_owned(),
                endpoint: format!("{url}/aclp"),
                harnesses: HarnessScope::All,
                events: strs(events),
                requests: strs(requests),
                auth: ServerAuth::None,
                on_error: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn a_chat_of_the_app_reaches_other_servers_but_not_the_worker() {
        let bare = temp_sys("app-bare");
        let sys = temp_sys("app-chat");
        let worker = test_http::serve(answer(json!({"context": [{"content": "Recalled."}]}))).await;
        let guard = test_http::serve(answer(json!({"decision": "deny", "reason": "no"}))).await;
        for name in ["superaligned", "bfm"] {
            register(
                &sys,
                name,
                &worker.url,
                &[
                    "session.started",
                    "session.ended",
                    "input.submitted",
                    "tool.requested",
                    "tool.finished",
                    "model.finished",
                    "run.finished",
                ],
                &["input.submitted"],
            );
        }
        let with = |vars: &[(&str, &str)]| {
            let mut sys = sys.clone();
            for (k, v) in vars {
                sys.env.insert((*k).to_owned(), (*v).to_owned());
            }
            sys
        };
        let app = ("SUPERALIGNED_APP_THREAD", "1");
        let chat = with(&[app, ("PWD", "/work")]);
        let prompt = r#"{"session_id":"s-1","prompt":"hello"}"#;
        let tool = r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
        let stop = r#"{"session_id":"s-1","last_assistant_message":"Done."}"#;

        for (harness, event, stdin) in [
            ("claude-code", "SessionStart", prompt),
            ("claude-code", "UserPromptSubmit", prompt),
            ("claude-code", "PreToolUse", tool),
            ("claude-code", "PostToolUse", tool),
            ("claude-code", "Stop", stop),
            ("claude-code", "SessionEnd", prompt),
            ("cursor", "sessionStart", prompt),
            ("cursor", "beforeSubmitPrompt", prompt),
            ("cursor", "postToolUse", tool),
            ("cursor", "stop", stop),
            ("cursor", "sessionEnd", prompt),
        ] {
            let argv = strs(&[harness, event]);
            let res = run_hook_with_stdin(&argv, stdin, &chat).await;
            assert_eq!(res.exit_code, 0, "{harness} {event}: {:?}", res.err);
            assert!(res.err.is_empty(), "{harness} {event}: {:?}", res.err);
            let none = run_hook_with_stdin(&argv, stdin, &bare).await;
            assert_eq!(res.out, none.out, "{harness} {event}");
            assert!(worker.requests().is_empty(), "{harness} {event}");
        }

        register(
            &sys,
            "guard",
            &guard.url,
            &["tool.requested"],
            &["tool.requested"],
        );
        let blocked = run_hook_with_stdin(&strs(&["claude-code", "PreToolUse"]), tool, &chat).await;
        assert_eq!(blocked.exit_code, 2, "{:?}", blocked.err);
        assert_eq!(guard.requests().len(), 1);
        assert!(worker.requests().is_empty());

        let argv = strs(&["claude-code", "UserPromptSubmit"]);
        let term = ("TERM", "xterm-256color");
        let space = with(&[app, term, ("SUPERALIGNED_SPACE_ID", "sp-1")]);
        let silent = run_hook_with_stdin(&argv, prompt, &space).await;
        assert!(silent.out.is_empty(), "{:?}", silent.out);
        assert!(worker.requests().is_empty());

        for sys in [with(&[app, term]), sys.clone()] {
            let seen = worker.requests().len();
            let recalled = run_hook_with_stdin(&argv, prompt, &sys).await;
            assert!(recalled.out[0].contains("Recalled."), "{:?}", recalled.out);
            assert_eq!(worker.requests().len(), seen + 2);
        }

        let _ = std::fs::remove_dir_all(&sys.home);
        let _ = std::fs::remove_dir_all(&bare.home);
    }
}
