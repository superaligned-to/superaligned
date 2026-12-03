use std::path::PathBuf;

use aclp::events::{
    ContentBlock, ContextCompactionRequestedParams, Failure, InputSubmittedParams,
    ObservedToolCall, ProposedToolCall, RunCompletion, RunFinishedParams, SessionEndedParams,
    SessionStartedParams, ToolCompletion, ToolFinishedParams, ToolRequestedParams,
};
use serde_json::{Map, Value};

use crate::adapters::Adapter;
use crate::adapters::command::{non_empty_str, output_text, plugin_render};
use crate::adapters::plugins::pi_extension_file;
use crate::paths::HookEnv;
use crate::transcript::{UsageRecord, non_neg_u64, usage_messages};
use crate::types::{
    AclpEvent, Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions,
    Scope, Support,
};

const PI_EVENTS: &[&str] = &[
    "session_start",
    "input",
    "tool_call",
    "tool_result",
    "session_before_compact",
    "message_end",
    "agent_end",
    "session_shutdown",
];

fn pi_usage(session_id: &str, message: Option<&Value>) -> Vec<HookMessage> {
    let Some(msg) = message.and_then(Value::as_object) else {
        return Vec::new();
    };
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(u) = msg.get("usage").and_then(Value::as_object) else {
        return Vec::new();
    };
    let cached = non_neg_u64(u.get("cacheRead"));
    usage_messages(
        session_id,
        vec![UsageRecord {
            id: non_empty_str(msg.get("responseId")),
            model: non_empty_str(msg.get("model")),
            input_tokens: non_neg_u64(u.get("input")) + non_neg_u64(u.get("cacheWrite")) + cached,
            output_tokens: non_neg_u64(u.get("output")),
            cached_input_tokens: cached,
        }],
        None,
    )
}

fn map_pi(event: &str, payload: &Value) -> Vec<HookMessage> {
    let Some(obj) = payload.as_object() else {
        return Vec::new();
    };
    let Some(session_id) = non_empty_str(obj.get("sessionId")) else {
        return Vec::new();
    };
    let tool = non_empty_str(obj.get("toolName"));
    let call_id = non_empty_str(obj.get("toolCallId"));
    match event {
        "session_start" => vec![HookMessage::new(
            AclpEvent::SessionStarted(SessionStartedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: None,
                parent_session_id: None,
            }),
            false,
        )],
        "session_shutdown" => vec![HookMessage::new(
            AclpEvent::SessionEnded(SessionEndedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: Some("shutdown".to_owned()),
            }),
            false,
        )],
        "input" => {
            if obj.get("source").and_then(Value::as_str) == Some("extension") {
                return Vec::new();
            }
            let Some(text) = non_empty_str(obj.get("text")).filter(|t| !t.trim().is_empty()) else {
                return Vec::new();
            };
            vec![HookMessage::new(
                AclpEvent::InputSubmitted(InputSubmittedParams {
                    session_id,
                    run_id: None,
                    agent_id: None,
                    content: vec![ContentBlock::Text { text }],
                    structured_content: None,
                }),
                true,
            )]
        }
        "tool_call" => {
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
        "tool_result" => {
            let Some(name) = tool else {
                return Vec::new();
            };
            let output_val = obj.get("content").and_then(Value::as_array).map(|items| {
                let joined_text = items
                    .iter()
                    .filter_map(Value::as_object)
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                    .map(|c| c.get("text").and_then(Value::as_str).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n");
                Value::String(joined_text)
            });
            let output = output_text(output_val.as_ref());
            let outcome = if obj.get("isError").and_then(Value::as_bool) == Some(true) {
                ToolCompletion::Failed {
                    error: Some(Failure {
                        message: "Tool failed".to_owned(),
                        code: None,
                    }),
                    output,
                }
            } else {
                ToolCompletion::Succeeded { output }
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
        "session_before_compact" => vec![HookMessage::new(
            AclpEvent::ContextCompactionRequested(ContextCompactionRequestedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: non_empty_str(obj.get("reason")),
            }),
            false,
        )],
        "message_end" => pi_usage(&session_id, obj.get("message")),
        "agent_end" => vec![HookMessage::new(
            AclpEvent::RunFinished(RunFinishedParams {
                session_id,
                run_id: None,
                agent_id: None,
                outcome: RunCompletion::Succeeded { output: None },
            }),
            false,
        )],
        _ => Vec::new(),
    }
}

pub struct PiAdapter;

pub static PI: PiAdapter = PiAdapter;

fn pi_agent_dir(env: &HookEnv) -> PathBuf {
    env.env_path("PI_CODING_AGENT_DIR", env.home.join(".pi").join("agent"))
}

impl Adapter for PiAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn name(&self) -> &'static str {
        "Pi"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        PI_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        pi_agent_dir(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".pi").join("extensions").join("aclp.ts"),
            Scope::User => pi_agent_dir(env).join("extensions").join("aclp.ts"),
        };
        Plan {
            harness: HarnessId::Pi,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: pi_extension_file(&opts.runtime, HarnessId::Pi),
                executable: false,
            })],
            notes: vec![
                "Pi discovers extensions at startup; run /reload or restart it after installing."
                    .to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        map_pi(event, payload)
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "input", "tool_call", outcome)
    }
}

pub struct OmpAdapter;

pub static OMP: OmpAdapter = OmpAdapter;

fn omp_root(env: &HookEnv) -> PathBuf {
    let dir = env.var("PI_CONFIG_DIR").unwrap_or(".omp");
    env.resolve_from_home(dir)
}

impl Adapter for OmpAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Omp
    }

    fn name(&self) -> &'static str {
        "OMP (oh-my-pi)"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        PI_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        omp_root(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".omp").join("extensions").join("aclp.ts"),
            Scope::User => omp_root(env)
                .join("agent")
                .join("extensions")
                .join("aclp.ts"),
        };
        Plan {
            harness: HarnessId::Omp,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: pi_extension_file(&opts.runtime, HarnessId::Omp),
                executable: false,
            })],
            notes: vec![
                "OMP scans extensions at startup; restart it after installing. Named profiles (OMP_PROFILE) have their own extensions directory and are not covered.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        map_pi(event, payload)
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "input", "tool_call", outcome)
    }
}
