use aclp::events::{ObservedToolCall, Payload};
use serde_json::json;

use super::*;

fn tool(name: &str, outcome: ToolCompletion) -> ToolFinishedParams {
    ToolFinishedParams {
        session_id: "s".to_owned(),
        run_id: None,
        agent_id: None,
        call: ObservedToolCall {
            id: None,
            name: name.to_owned(),
            arguments: Some(json!({"file_path": "src/a.rs", "output": "private result"})),
        },
        outcome,
    }
}

fn item(id: &str, content: &str) -> ContextItem {
    ContextItem {
        id: id.to_owned(),
        content: content.to_owned(),
    }
}

#[test]
fn mutation_summary_keeps_safe_multiple_paths_without_tool_output() {
    let args = json!({"path": ["src/a.rs", "src/b.rs"], "output": "private result"});

    assert_eq!(
        summary("edit", Some(&args), None),
        "tool: edit\npath: src/a.rs\npath: src/b.rs"
    );
}

#[test]
fn only_mutating_tools_that_ran_are_captured() {
    let ok = tool_job(&tool("Write", ToolCompletion::Succeeded { output: None }));

    assert_eq!(
        ok.map(|j| (j.content, j.event)),
        Some((
            "tool: Write\nfile_path: src/a.rs\nstatus: success".to_owned(),
            "tool.completed"
        ))
    );

    let failed = ToolCompletion::Failed {
        error: None,
        output: Some(Payload {
            content: Vec::new(),
            structured_content: None,
        }),
    };

    assert!(
        tool_job(&tool("Bash", failed)).is_some_and(|j| j.content.ends_with("status: failure"))
    );
    assert!(tool_job(&tool("Read", ToolCompletion::Succeeded { output: None })).is_none());
    assert!(tool_job(&tool("Write", ToolCompletion::Denied { reason: None })).is_none());
    assert!(
        tool_job(&tool(
            "Write",
            ToolCompletion::Unknown {
                reason: None,
                output: None
            }
        ))
        .is_some_and(|j| !j.content.contains("status:"))
    );
}

#[test]
fn items_respect_the_count_and_byte_budgets() {
    let many: Vec<_> = (0..20).map(|i| item(&format!("m{i}"), "x")).collect();

    assert_eq!(build_items(many, MAX_ITEMS, MAX_BYTES).len(), MAX_ITEMS);

    let big = vec![item("a", &"x".repeat(5000)), item("b", &"y".repeat(5000))];

    let kept = build_items(big, MAX_ITEMS, MAX_BYTES);

    assert_eq!(
        kept.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
        ["a"]
    );

    let encoded = serde_json::to_vec(&ContextReply { context: kept }).map(|b| b.len());

    assert!(encoded.is_ok_and(|n| n <= MAX_BYTES + "{\"context\":}".len()));
    assert!(build_items(vec![item("", "x")], MAX_ITEMS, MAX_BYTES).is_empty());
}

#[test]
fn prompt_joins_text_blocks_and_skips_binary_content() {
    let params = InputSubmittedParams {
        session_id: "s".to_owned(),
        run_id: None,
        agent_id: None,
        content: vec![
            ContentBlock::Text {
                text: "first".to_owned(),
            },
            ContentBlock::Image {
                data: "AA==".to_owned(),
                mime_type: "image/png".to_owned(),
            },
            ContentBlock::Text {
                text: "second".to_owned(),
            },
        ],
        structured_content: None,
    };

    assert_eq!(prompt(&params), "first\nsecond");
}

#[test]
fn context_schema_accepts_replies_and_rejects_other_shapes() {
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    assert!(schema.is_valid(&json!({"context": [{"id": "m", "content": "c"}]})));
    assert!(schema.is_valid(&json!({"context": []})));
    assert!(!schema.is_valid(&json!({"context": [{"id": "", "content": "c"}]})));
    assert!(!schema.is_valid(&json!({"context": [{"id": "m"}]})));
    assert!(!schema.is_valid(&json!({"items": []})));
}

#[test]
fn the_published_fixture_is_the_compiled_schema() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/aclp/context-result.schema.json"
    ))
    .unwrap_or_else(|e| panic!("{e}"));

    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(&fixture, schema.schema());
}

fn finished(text: &str, calls: bool) -> ModelFinishedParams {
    serde_json::from_value(serde_json::json!({
        "sessionId": "s",
        "outcome": {
            "status": "succeeded",
            "output": {
                "content": [{ "type": "text", "text": text }],
                "calls": if calls {
                    serde_json::json!([{ "name": "read", "arguments": {} }])
                } else {
                    serde_json::Value::Null
                }
            }
        }
    }))
    .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn a_reply_is_captured_only_from_a_step_that_called_no_tools() {
    let job = reply_job(&finished("The policy fails open.", false));

    assert_eq!(
        job.map(|j| (j.role, j.content, j.event)),
        Some((
            "assistant",
            "The policy fails open.".to_owned(),
            "message.received"
        ))
    );
    assert!(reply_job(&finished("Let me look.", true)).is_none());
    assert!(reply_job(&finished("   ", false)).is_none());
}

#[test]
fn a_session_remembers_its_workspace_name_until_it_ends() {
    let sessions = Sessions::default();

    assert_eq!(sessions.workspace("s"), None);

    sessions.set_workspace("s", Workspace::from_ref("file:///w/atlas", None));

    assert_eq!(sessions.workspace("s").as_deref(), Some("atlas"));

    sessions.end("s");

    assert_eq!(sessions.workspace("s"), None);
}
