use std::path::PathBuf;

use aclp::events::{
    ContentBlock, ContextCompactionRequestedParams, Failure, InputSubmittedParams,
    ObservedToolCall, ProposedToolCall, RunCompletion, RunFinishedParams, SessionEndedParams,
    SessionStartedParams, ToolCompletion, ToolFinishedParams, ToolRequestedParams,
};
use serde_json::{Map, Value};

use crate::adapters::Adapter;
use crate::adapters::command::{
    extract_assistant_text, extract_workspace_structured, model_finished_text_with, non_empty_str,
    output_payload, plugin_render, workspace_changed_message,
};
use crate::adapters::plugins::opencode_plugin_file;
use crate::edits::MANAGED;
use crate::error::HookError;
use crate::files::write_atomic;
use crate::paths::HookEnv;
use crate::types::{
    AclpEvent, Edit, FileEdit, HarnessId, HookMessage, HookOutput, HookRuntime, Outcome, Plan,
    PlanOptions, Scope, Support,
};

const OPENCODE_EVENTS: &[&str] = &[
    "session.started",
    "prompt",
    "tool.before",
    "tool.after",
    "message.updated",
    "session.idle",
    "session.compacting",
    "session.deleted",
];

pub struct OpencodeAdapter;

pub static OPENCODE: OpencodeAdapter = OpencodeAdapter;

fn opencode_config_dir(env: &HookEnv) -> PathBuf {
    env.env_path("OPENCODE_CONFIG_DIR", env.xdg_config_dir().join("opencode"))
}

fn user_plugin_path(env: &HookEnv) -> PathBuf {
    opencode_config_dir(env).join("plugins").join("aclp.js")
}

pub fn refresh_opencode_plugin(env: &HookEnv) -> Result<Option<PathBuf>, HookError> {
    let path = user_plugin_path(env);
    let Ok(old) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    if !old.lines().next().is_some_and(|l| l.contains(MANAGED)) {
        return Ok(None);
    }
    let Some(hook_argv) = old
        .lines()
        .find_map(|l| l.strip_prefix("const HOOK_ARGV = ")?.strip_suffix(';'))
        .and_then(|argv| serde_json::from_str(argv).ok())
    else {
        return Ok(None);
    };
    let new = opencode_plugin_file(&HookRuntime {
        hook_argv,
        ..HookRuntime::superaligned("superaligned")
    });
    if new == old {
        return Ok(None);
    }
    write_atomic(&path, &new, 0o644)?;
    Ok(Some(path))
}

impl Adapter for OpencodeAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Opencode
    }

    fn name(&self) -> &'static str {
        "OpenCode"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        OPENCODE_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        opencode_config_dir(env).exists() || env.home.join(".opencode").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".opencode").join("plugins").join("aclp.js"),
            Scope::User => user_plugin_path(env),
        };
        Plan {
            harness: HarnessId::Opencode,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: opencode_plugin_file(&opts.runtime),
                executable: false,
            })],
            notes: vec![
                "OpenCode loads plugins at startup; restart it after installing. Token usage is not exposed to plugins.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let Some(obj) = payload.as_object() else {
            return Vec::new();
        };
        let Some(session_id) = non_empty_str(obj.get("sessionID"))
            .or_else(|| non_empty_str(obj.get("sessionId")))
            .or_else(|| {
                obj.get("info")
                    .and_then(Value::as_object)
                    .and_then(|info| non_empty_str(info.get("sessionID")))
            })
        else {
            return Vec::new();
        };
        let tool = non_empty_str(obj.get("tool"));
        let call_id = non_empty_str(obj.get("id"));
        match event {
            "session.started" => {
                let mut msgs = Vec::with_capacity(2);
                let structured = extract_workspace_structured(payload, env);
                if let Some(ws) = workspace_changed_message(&session_id, None, structured.as_ref())
                {
                    msgs.push(ws);
                }
                msgs.push(HookMessage::new(
                    AclpEvent::SessionStarted(SessionStartedParams {
                        session_id,
                        run_id: None,
                        agent_id: None,
                        reason: None,
                        parent_session_id: None,
                    }),
                    false,
                ));
                msgs
            }
            "session.compacting" => {
                let reason =
                    non_empty_str(obj.get("reason")).or_else(|| non_empty_str(obj.get("trigger")));
                vec![HookMessage::new(
                    AclpEvent::ContextCompactionRequested(ContextCompactionRequestedParams {
                        session_id,
                        run_id: None,
                        agent_id: None,
                        reason,
                    }),
                    false,
                )]
            }
            "session.deleted" => vec![HookMessage::new(
                AclpEvent::SessionEnded(SessionEndedParams {
                    session_id,
                    run_id: None,
                    agent_id: None,
                    reason: Some("deleted".to_owned()),
                }),
                false,
            )],
            "prompt" => {
                let Some(text) = non_empty_str(obj.get("text")).filter(|t| !t.trim().is_empty())
                else {
                    return Vec::new();
                };
                vec![HookMessage::new(
                    AclpEvent::InputSubmitted(InputSubmittedParams {
                        session_id,
                        run_id: None,
                        agent_id: None,
                        content: vec![ContentBlock::Text { text }],
                        structured_content: extract_workspace_structured(payload, env),
                    }),
                    true,
                )]
            }
            "message.updated" | "response" => {
                let role = obj.get("role").and_then(Value::as_str).or_else(|| {
                    obj.get("info")
                        .and_then(Value::as_object)
                        .and_then(|info| info.get("role"))
                        .and_then(Value::as_str)
                });
                if matches!(role, Some(r) if r != "assistant") {
                    return Vec::new();
                }
                match extract_assistant_text(payload) {
                    Some(text) => vec![model_finished_text_with(
                        session_id,
                        None,
                        text,
                        extract_workspace_structured(payload, env),
                    )],
                    None => Vec::new(),
                }
            }
            "session.idle" => {
                let mut out = vec![HookMessage::new(
                    AclpEvent::RunFinished(RunFinishedParams {
                        session_id: session_id.clone(),
                        run_id: None,
                        agent_id: None,
                        outcome: RunCompletion::Succeeded { output: None },
                    }),
                    false,
                )];
                if let Some(text) = extract_assistant_text(payload) {
                    out.push(model_finished_text_with(
                        session_id,
                        None,
                        text,
                        extract_workspace_structured(payload, env),
                    ));
                }
                out
            }
            "tool.before" => {
                let Some(name) = tool else {
                    return Vec::new();
                };
                let arguments = obj
                    .get("input")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                vec![HookMessage::new(
                    AclpEvent::ToolRequested(ToolRequestedParams {
                        session_id,
                        run_id: None,
                        agent_id: None,
                        call: ProposedToolCall {
                            id: call_id,
                            name,
                            arguments,
                        },
                    }),
                    true,
                )]
            }
            "tool.after" => {
                let Some(name) = tool else {
                    return Vec::new();
                };
                let status = obj.get("status").and_then(Value::as_str);
                let structured = extract_workspace_structured(payload, env);
                let outcome = if status.is_none() || status == Some("completed") {
                    ToolCompletion::Succeeded {
                        output: output_payload(obj.get("output"), structured),
                    }
                } else {
                    ToolCompletion::Failed {
                        error: Some(Failure {
                            message: non_empty_str(obj.get("error"))
                                .unwrap_or_else(|| "Tool failed".to_owned()),
                            code: None,
                        }),
                        output: output_payload(None, structured),
                    }
                };
                vec![HookMessage::new(
                    AclpEvent::ToolFinished(ToolFinishedParams {
                        session_id,
                        run_id: None,
                        agent_id: None,
                        call: ObservedToolCall {
                            id: call_id,
                            name,
                            arguments: obj.get("input").filter(|v| !v.is_null()).cloned(),
                        },
                        outcome,
                    }),
                    false,
                )]
            }
            _ => Vec::new(),
        }
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "prompt", "tool.before", outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::HookRuntime;

    #[test]
    fn opencode_honors_opencode_config_dir_for_detect_and_plan() {
        let root = std::env::temp_dir().join(format!("aclp-oc-dir-{}", std::process::id()));
        let custom = root.join("custom-oc");
        let xdg = root.join("xdg");
        std::fs::create_dir_all(&custom).unwrap_or_else(|e| panic!("{e}"));
        let env = HookEnv::with_paths(&root, &root)
            .with_var("XDG_CONFIG_HOME", xdg.to_string_lossy())
            .with_var("OPENCODE_CONFIG_DIR", custom.to_string_lossy());
        assert!(OPENCODE.detect(&env));
        let p = OPENCODE.plan(
            &env,
            &PlanOptions {
                scope: Scope::User,
                runtime: HookRuntime::stable("aclp-hook", "aclp-mcp"),
            },
        );
        assert_eq!(p.edits[0].path(), custom.join("plugins").join("aclp.js"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_outdated_plugin_file_is_replaced_and_any_other_file_is_left_alone() {
        let root = std::env::temp_dir().join(format!("aclp-oc-refresh-{}", std::process::id()));
        let env = HookEnv::with_paths(&root, &root)
            .with_var("OPENCODE_CONFIG_DIR", root.join("oc").to_string_lossy());
        let refresh = || refresh_opencode_plugin(&env).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(refresh(), None);

        let path = root.join("oc").join("plugins").join("aclp.js");
        let write = |text: &str| write_atomic(&path, text, 0o644).unwrap_or_else(|e| panic!("{e}"));
        let read = || std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}"));
        let cur = opencode_plugin_file(&HookRuntime::stable("/opt/own path/aclp-hook", "aclp-mcp"));
        let (head, _) = cur
            .split_once("export default")
            .unwrap_or_else(|| panic!("no export"));

        write(&format!("{head}export default {{}};\n"));
        assert_eq!(refresh(), Some(path.clone()));
        assert_eq!(read(), cur);
        assert_eq!(refresh(), None);

        for other in [
            "export default {};\n",
            "const HOOK_ARGV = [\"/x\"];\nexport default {};\n",
        ] {
            write(other);
            assert_eq!(refresh(), None);
            assert_eq!(read(), other);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
