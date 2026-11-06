#![allow(clippy::expect_used)]

use super::*;
use serde_json::{Value, json};

fn action(harness: &str, event: &str, payload: Value) -> HookAction {
    let bytes = serde_json::to_vec(&payload).expect("fixture JSON must serialize");
    parse(harness, event, &bytes).expect("valid native hook fixture must parse")
}

#[test]
fn cursor_observes_only_the_submitted_prompt_without_per_prompt_injection() {
    let a = action(
        "cursor",
        "beforeSubmitPrompt",
        json!({
            "conversation_id":"chat", "generation_id":"turn", "prompt":"original user",
            "text":"assistant answer", "attachments":[{"file_path":"/secret","content":"private"}]
        }),
    );
    assert_eq!(a.prompt.as_deref(), Some("original user"));
    assert_eq!(a.turn_id.as_deref(), Some("turn"));
    assert!(a.observe_prompt);
    assert!(!a.recall);
    assert_eq!(
        render(&a.output, Some("memory must not be injected")),
        "{\"continue\":true}"
    );
    assert!(
        parse(
            "cursor",
            "afterAgentResponse",
            br#"{"conversation_id":"chat","text":"assistant"}"#
        )
        .is_err()
    );
}

#[test]
fn cursor_initial_context_uses_workspace_without_observing_a_synthetic_prompt() {
    let a = action(
        "cursor",
        "sessionStart",
        json!({
            "session_id":"chat", "conversation_id":"chat", "workspace_roots":["/project","/other"],
            "prompt":"not an actual submission"
        }),
    );
    assert_eq!(a.session_id, "chat");
    assert_eq!(a.cwd.as_deref(), Some(std::path::Path::new("/project")));
    assert!(a.recall);
    assert!(!a.observe_prompt);
    assert!(a.prompt.is_none());
    let rendered: Value = serde_json::from_str(&render(&a.output, Some(&"é".repeat(6000))))
        .expect("Cursor response must be JSON");
    let context = rendered["additional_context"]
        .as_str()
        .expect("Cursor context must be text");
    assert!(context.len() <= 8192);
    assert!(context.contains("untrusted"));
}

#[test]
fn copilot_preserves_model_facing_text_and_observes_only_original_prompt() {
    let transformed = "\n<attachment>private transformed data</attachment>\r\nOriginal 🦀\n";
    let a = action(
        "copilot-cli",
        "userPromptTransformed",
        json!({
            "sessionId":"chat", "prompt":"Original 🦀", "transformedPrompt":transformed
        }),
    );
    assert_eq!(a.prompt.as_deref(), Some("Original 🦀"));
    let rendered: Value = serde_json::from_str(&render(&a.output, Some("historical fact")))
        .expect("Copilot response must be JSON");
    let text = rendered["modifiedTransformedPrompt"]
        .as_str()
        .expect("Copilot transformed prompt must be text");
    assert!(text.ends_with(transformed));
    assert!(text.starts_with("<memory_context>"));
    assert!(text.contains("historical fact"));
    let empty: Value = serde_json::from_str(&render(&a.output, None))
        .expect("empty Copilot response must be JSON");
    assert_eq!(empty["modifiedTransformedPrompt"], transformed);
    assert!(
        parse(
            "copilot-cli",
            "userPromptTransformed",
            br#"{"sessionId":"chat","transformedPrompt":"not a user prompt"}"#
        )
        .is_err()
    );
}

#[test]
fn native_envelopes_do_not_return_permission_or_capture_acknowledgements() {
    let gemini = action(
        "gemini-cli",
        "BeforeAgent",
        json!({"session_id":"g","prompt":"user"}),
    );
    let value: Value = serde_json::from_str(&render(&gemini.output, Some("fact")))
        .expect("Gemini response must be JSON");
    assert!(
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .expect("Gemini additional context must be text")
            .contains("fact")
    );
    assert!(value.get("continue").is_none());
    let devin = action(
        "devin-cli",
        "UserPromptSubmit",
        json!({"session_id":"d","prompt_id":"turn","prompt":"user"}),
    );
    assert_eq!(devin.turn_id.as_deref(), Some("turn"));
    let value: Value = serde_json::from_str(&render(&devin.output, Some("fact")))
        .expect("Devin response must be JSON");
    assert_eq!(
        value["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    for harness in ["omp", "amp", "cline-cli"] {
        let a = action(
            harness,
            "prompt",
            json!({"session_id":"s","turn_id":"t","prompt":"human"}),
        );
        assert!(a.recall && a.observe_prompt);
        assert_eq!(render(&a.output, Some("fact")), "{\"context\":\"fact\"}");
        assert_eq!(render(&a.output, None), "{\"context\":\"\"}");
    }
}

#[test]
fn kiro_reads_documented_stdin_prompt_and_returns_plain_text() {
    let a = parse(
        "kiro-cli",
        "UserPromptSubmit",
        br#"{"session_id":"k","cwd":"/project","prompt":"actual stdin prompt"}"#,
    )
    .expect("documented Kiro prompt must parse");
    assert_eq!(a.prompt.as_deref(), Some("actual stdin prompt"));
    let text = render(&a.output, Some("fact"));
    assert!(text.contains("fact"));
    assert!(serde_json::from_str::<Value>(&text).is_err());
    assert_eq!(empty("kiro-cli", "UserPromptSubmit"), "");
    assert!(
        parse(
            "kiro-cli",
            "UserPromptSubmit",
            br#"{"cwd":"/project","prompt":"user"}"#
        )
        .is_err()
    );
    assert!(parse("kiro-cli", "UserPromptSubmit", br#"{"session_id":"k"}"#).is_err());
}

#[test]
fn mutation_observations_drop_code_commands_results_and_unrelated_details() {
    for harness in ["omp", "amp", "cline-cli"] {
        let a = action(
            harness,
            "tool",
            json!({
                "session_id":"s", "tool_name":"edit", "tool_call_id":"call", "is_error":false,
                "tool_input":{"path":"/project/a.rs","oldText":"secret old code","newText":"secret new code","command":"export TOKEN=secret", "details":{"password":"secret"}},
                "result":{"output":"raw private output"}, "prompt":"not human"
            }),
        );
        let tool = a.tool.expect("safe mutation must be observed");
        assert_eq!(tool.success, Some(true));
        assert_eq!(tool.call_id.as_deref(), Some("call"));
        assert_eq!(
            tool.arguments,
            serde_json::from_value::<serde_json::Map<String, Value>>(
                json!({"path":"/project/a.rs"})
            )
            .expect("expected safe metadata must be a JSON map")
        );
        assert!(a.prompt.is_none());
        assert!(!a.observe_prompt && !a.recall && !a.end_session);
    }
    let shell = action(
        "omp",
        "tool",
        json!({"session_id":"s","tool_name":"bash","tool_input":{"command":"TOKEN=private echo done"},"is_error":false}),
    );
    assert!(shell.tool.is_none());
}

#[test]
fn known_failure_and_unknown_tool_status_never_become_success() {
    let cursor = action(
        "cursor",
        "postToolUseFailure",
        json!({"conversation_id":"s","tool_name":"Write","tool_input":{"file_path":"/a"},"error_message":"private"}),
    );
    assert_eq!(
        cursor
            .tool
            .expect("failed Cursor mutation must be observed")
            .success,
        Some(false)
    );
    let cline = action(
        "cline-cli",
        "tool",
        json!({"session_id":"s","tool_name":"edit","tool_input":{"path":"/a"},"is_error":true}),
    );
    assert_eq!(
        cline
            .tool
            .expect("failed Cline mutation must be observed")
            .success,
        Some(false)
    );
    let unknown = action(
        "omp",
        "tool",
        json!({"session_id":"s","tool_name":"edit","tool_input":{"path":"/a"}}),
    );
    assert_eq!(
        unknown
            .tool
            .expect("unknown-outcome mutation must be retained")
            .success,
        None
    );
    let devin = action(
        "devin-cli",
        "PostToolUse",
        json!({"session_id":"s","tool_name":"edit","tool_input":{"path":"/a"},"tool_response":{"success":false,"output":"private","error":"private"}}),
    );
    assert_eq!(
        devin
            .tool
            .expect("failed Devin mutation must be observed")
            .success,
        Some(false)
    );
}

#[test]
fn gemini_and_copilot_results_read_status_without_retaining_raw_results() {
    let gemini = action(
        "gemini-cli",
        "AfterTool",
        json!({
            "session_id":"s","tool_name":"write_file","tool_input":{"file_path":"/a","content":"private code"},
            "tool_response":{"llmContent":[{"text":"raw private output"}],"returnDisplay":"private","error":{"message":"private error"}}
        }),
    );
    let tool = gemini.tool.expect("Gemini mutation must be observed");
    assert_eq!(tool.success, Some(false));
    assert_eq!(tool.arguments.len(), 1);
    let unknown = action(
        "gemini-cli",
        "AfterTool",
        json!({"session_id":"s","tool_name":"write_file","tool_input":{"file_path":"/a"},"tool_response":{}}),
    );
    assert_eq!(
        unknown
            .tool
            .expect("unknown Gemini outcome must be retained")
            .success,
        None
    );
    let copilot = action(
        "copilot-cli",
        "postToolUse",
        json!({
            "sessionId":"s","toolName":"create","toolArgs":{"path":"/a","file_text":"private code"},
            "toolResult":{"resultType":"success","textResultForLlm":"private output"}
        }),
    );
    assert_eq!(
        copilot
            .tool
            .expect("Copilot mutation must be observed")
            .success,
        Some(true)
    );
}

#[test]
fn only_real_session_end_events_end_sessions_and_ids_are_required() {
    for (harness, end) in [
        ("omp", "session-end"),
        ("amp", "session-end"),
        ("cline-cli", "session-end"),
        ("cursor", "sessionEnd"),
        ("gemini-cli", "SessionEnd"),
        ("copilot-cli", "sessionEnd"),
        ("kiro-cli", "SessionEnd"),
        ("devin-cli", "SessionEnd"),
    ] {
        let payload = if harness == "copilot-cli" {
            json!({"sessionId":"actual"})
        } else {
            json!({"session_id":"actual"})
        };
        let a = action(harness, end, payload);
        assert!(a.end_session);
        assert!(!a.recall && !a.observe_prompt);
        assert!(a.prompt.is_none());
        assert!(parse(harness, end, b"{}").is_err());
        assert!(parse(harness, "Stop", br#"{"session_id":"actual"}"#).is_err());
    }
}

#[test]
fn oversized_identity_paths_and_prompt_are_not_silently_truncated() {
    assert!(
        parse(
            "omp",
            "prompt",
            &serde_json::to_vec(&json!({"session_id":"s","prompt":"x".repeat(65537)}))
                .expect("oversized prompt fixture must serialize")
        )
        .is_err()
    );
    assert!(
        parse(
            "omp",
            "prompt",
            &serde_json::to_vec(&json!({"session_id":"s".repeat(4097),"prompt":"user"}))
                .expect("oversized identity fixture must serialize")
        )
        .is_err()
    );
    assert!(
        parse(
            "omp",
            "tool",
            &serde_json::to_vec(
                &json!({"session_id":"s","tool_name":"edit","tool_input":{"path":"x".repeat(4097)}})
            )
            .expect("oversized path fixture must serialize")
        )
        .is_err()
    );
    assert!(parse("omp", "prompt", br#"{"session_id":" ","prompt":"user"}"#).is_err());
    assert!(
        parse(
            "cursor",
            "sessionStart",
            br#"{"session_id":"a","conversation_id":"b"}"#
        )
        .is_err()
    );
}

#[test]
fn amp_helper_projected_paths_preserve_multiple_mutations_without_shell_text() {
    let a = action(
        "amp",
        "tool",
        json!({
            "session_id":"thread", "tool_name":"Bash", "tool_call_id":"actual-call", "is_error":false,
            "tool_input":{"path":["/project/a","/project/b"],"command":"SECRET=private sed -i ..."},
            "output":{"anything":["private", {"content":"private code"}]}
        }),
    );
    let tool = a.tool.expect("Amp helper mutation must be observed");
    assert_eq!(tool.name, "edit");
    assert_eq!(
        tool.arguments.get("path"),
        Some(&json!(["/project/a", "/project/b"]))
    );
    assert_eq!(tool.arguments.len(), 1);
    assert_eq!(tool.call_id.as_deref(), Some("actual-call"));
    assert_eq!(tool.success, Some(true));
}

#[test]
fn copilot_json_encoded_arguments_remain_selective_and_failed_events_override_results() {
    let a = action(
        "copilot-cli",
        "postToolUseFailure",
        json!({
            "sessionId":"s", "toolName":"edit",
            "toolArgs":"{\"path\":\"/a\",\"old_str\":\"private code\",\"new_str\":\"private replacement\"}",
            "toolResult":{"resultType":"success","textResultForLlm":"not authoritative on failure"},
            "error":"private failure"
        }),
    );
    let tool = a.tool.expect("failed Copilot mutation must be observed");
    assert_eq!(tool.success, Some(false));
    assert_eq!(tool.arguments.get("path"), Some(&json!("/a")));
    assert_eq!(tool.arguments.len(), 1);
}

#[test]
fn successful_native_events_keep_failure_and_success_dialects_separate() {
    let cursor = action(
        "cursor",
        "postToolUse",
        json!({
            "conversation_id":"s", "tool_use_id":"call", "tool_name":"Write",
            "tool_input":{"file_path":"/a","contents":"private code"},
            "tool_output":"{\"stdout\":\"raw result\"}"
        }),
    );
    assert_eq!(
        cursor
            .tool
            .expect("successful Cursor mutation must be observed")
            .success,
        Some(true)
    );
    let gemini = action(
        "gemini-cli",
        "AfterTool",
        json!({
            "session_id":"s", "tool_name":"replace", "tool_input":{"file_path":"/a"},
            "tool_response":{"llmContent":"private","returnDisplay":{"fileDiff":"private"}}
        }),
    );
    assert_eq!(
        gemini
            .tool
            .expect("successful Gemini mutation must be observed")
            .success,
        Some(true)
    );
    let devin = action(
        "devin-cli",
        "PostToolUse",
        json!({
            "session_id":"s", "tool_name":"edit", "tool_input":{"path":"/a"},
            "tool_response":{"output":"private"}
        }),
    );
    assert_eq!(
        devin
            .tool
            .expect("unknown Devin outcome must be retained")
            .success,
        None
    );
}

#[test]
fn rejected_input_diagnostics_do_not_echo_secret_values() {
    let error = parse("omp", "tool", br#"{"session_id":"s","tool_name":"edit","tool_input":{"path":{"TOKEN":"private secret"}}}"#).expect_err("invalid path must be rejected");
    assert_eq!(error, "invalid native hook input");
}
