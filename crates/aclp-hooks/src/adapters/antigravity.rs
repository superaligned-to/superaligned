use std::collections::BTreeMap;

use aclp::events::{Failure, InputSubmittedParams, RunCompletion, RunFinishedParams};
use serde_json::{Map, Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, HookSpec, MapOptions, command_handler, extract_assistant_text,
    extract_parent_session_id, extract_subagent_structured, extract_workspace_structured,
    format_context, hook_line, merge_structured_content, non_empty_str, spec_timeout_ms,
    to_messages,
};
use crate::paths::HookEnv;
use crate::types::{
    AclpEvent, Edit, HarnessId, HookMessage, HookOutput, HooksEdit, Outcome, Plan, PlanOptions,
    Scope, Support,
};

const ANTIGRAVITY_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("PreInvocation", 15),
    HookSpec::matched("PreToolUse", "*", 5),
    HookSpec::matched("PostToolUse", "*", 5),
    HookSpec::plain("Stop", 5),
];

const ANTIGRAVITY_EVENTS: &[&str] = &[
    "SessionStart",
    "PreInvocation",
    "PreToolUse",
    "PostToolUse",
    "Stop",
];

pub struct AntigravityAdapter;

pub static ANTIGRAVITY: AntigravityAdapter = AntigravityAdapter;

fn normalize(payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    let tc = obj.get("toolCall").and_then(Value::as_object);
    let mut structured_content = merge_structured_content(
        extract_workspace_structured(payload, env),
        extract_subagent_structured(payload, env),
    );
    if let Some(invocation_num) = obj.get("invocationNum").and_then(Value::as_u64) {
        match structured_content.as_mut().and_then(Value::as_object_mut) {
            Some(map) => {
                map.insert("invocationNum".to_owned(), json!(invocation_num));
            }
            None => {
                let mut map = Map::new();
                map.insert("invocationNum".to_owned(), json!(invocation_num));
                structured_content = Some(Value::Object(map));
            }
        }
    }
    HookInput {
        session_id: non_empty_str(obj.get("conversationId")),
        prompt: non_empty_str(obj.get("lastUserInput")),
        tool: tc
            .and_then(|t| non_empty_str(t.get("name")))
            .or_else(|| non_empty_str(obj.get("toolName"))),
        call_id: tc
            .and_then(|t| non_empty_str(t.get("id")))
            .or_else(|| non_empty_str(obj.get("toolCallId"))),
        input: tc
            .and_then(|t| t.get("args"))
            .or_else(|| obj.get("toolArgs"))
            .filter(|v| !v.is_null())
            .cloned(),
        output: obj
            .get("toolOutput")
            .or_else(|| obj.get("tool_output"))
            .or_else(|| obj.get("output"))
            .or_else(|| obj.get("result"))
            .or_else(|| tc.and_then(|t| t.get("output").or_else(|| t.get("result"))))
            .filter(|v| !v.is_null())
            .cloned(),
        error: non_empty_str(obj.get("error")),
        reason: non_empty_str(obj.get("terminationReason")),
        agent_id: None,
        agent_type: None,
        parent_session_id: extract_parent_session_id(payload),
        transcript: non_empty_str(obj.get("transcriptPath"))
            .or_else(|| non_empty_str(obj.get("transcript_path"))),
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content,
    }
}

impl Adapter for AntigravityAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Antigravity
    }

    fn name(&self) -> &'static str {
        "Antigravity"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        ANTIGRAVITY_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        let gemini = env.home.join(".gemini");
        gemini.join("config").exists()
            || gemini.join("antigravity-cli").exists()
            || gemini.join("antigravity").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".agents").join("hooks.json"),
            Scope::User => env.home.join(".gemini").join("config").join("hooks.json"),
        };
        let mut entries = BTreeMap::new();
        for spec in ANTIGRAVITY_HOOKS {
            let cmd = hook_line(
                &opts.runtime,
                HarnessId::Antigravity,
                spec.event,
                env.platform,
            );
            let handler = command_handler(&cmd, spec.timeout);
            let value = match spec.matcher {
                None => vec![handler],
                Some(matcher) => vec![json!({ "matcher": matcher, "hooks": [handler] })],
            };
            entries.insert(spec.event.to_owned(), value);
        }
        Plan {
            harness: HarnessId::Antigravity,
            scope: opts.scope,
            edits: vec![Edit::Hooks(HooksEdit {
                path,
                root: Some("aclp".to_owned()),
                entries,
                extra: Map::new(),
            })],
            notes: vec![
                "Antigravity reads hooks from ~/.gemini/config/hooks.json (user) or .agents/hooks.json (project); restart active sessions after installing.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let input = normalize(payload, env);
        let Some(session_id) = input.session_id.clone() else {
            return Vec::new();
        };
        let opts = MapOptions {
            guarded: true,
            usage: None,
        };
        match event {
            "SessionStart" => {
                let mut msgs = to_messages(Canonical::SessionStart, input, opts);
                for msg in &mut msgs {
                    if matches!(msg.event, AclpEvent::SessionStarted(_)) {
                        msg.guarded = true;
                    }
                }
                msgs
            }
            "PreInvocation" => {
                let invocation_num = payload
                    .as_object()
                    .and_then(|o| o.get("invocationNum"))
                    .and_then(Value::as_u64);
                let has_prompt = input
                    .prompt
                    .as_deref()
                    .is_some_and(|p| !p.trim().is_empty());
                if has_prompt {
                    to_messages(Canonical::UserPromptSubmit, input, opts)
                } else if invocation_num.is_some_and(|n| n > 0) {
                    vec![HookMessage::new(
                        AclpEvent::InputSubmitted(InputSubmittedParams {
                            session_id,
                            run_id: None,
                            agent_id: input.agent_id,
                            content: Vec::new(),
                            structured_content: input.structured_content,
                        }),
                        true,
                    )]
                } else {
                    Vec::new()
                }
            }
            "PreToolUse" => to_messages(Canonical::PreToolUse, input, opts),
            "PostToolUse" => {
                let kind = if input.error.is_some() {
                    Canonical::PostToolUseFailure
                } else {
                    Canonical::PostToolUse
                };
                to_messages(
                    kind,
                    input,
                    MapOptions {
                        guarded: false,
                        usage: None,
                    },
                )
            }
            "Stop" => {
                if input.reason.as_deref() == Some("USER_CANCELED") {
                    return vec![HookMessage::new(
                        AclpEvent::RunFinished(RunFinishedParams {
                            session_id,
                            run_id: None,
                            agent_id: None,
                            outcome: RunCompletion::Cancelled {
                                reason: input.reason,
                                output: None,
                            },
                        }),
                        false,
                    )];
                }
                if input.reason.as_deref() == Some("ERROR") || input.error.is_some() {
                    let message = input
                        .error
                        .or(input.reason)
                        .unwrap_or_else(|| "Run failed".to_owned());
                    return vec![HookMessage::new(
                        AclpEvent::RunFinished(RunFinishedParams {
                            session_id,
                            run_id: None,
                            agent_id: None,
                            outcome: RunCompletion::Failed {
                                error: Some(Failure {
                                    message,
                                    code: None,
                                }),
                                output: None,
                            },
                        }),
                        false,
                    )];
                }
                to_messages(Canonical::Stop, input, opts)
            }
            _ => Vec::new(),
        }
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        if event == "PreInvocation" {
            if let Some(reason) = &outcome.blocked {
                let body = json!({
                    "injectSteps": [{ "errorMessage": { "userMessage": format!("ACLP blocked this prompt: {reason}") } }],
                    "terminationBehavior": "terminate",
                });
                return HookOutput::stdout(format!("{body}\n"));
            }
            let context = format_context(outcome);
            if !context.is_empty() {
                let body = json!({
                    "injectSteps": [{ "systemMessage": { "systemMessage": context } }]
                });
                return HookOutput::stdout(format!("{body}\n"));
            }
            return HookOutput::stdout("{}\n");
        }
        if event == "SessionStart" {
            let context = format_context(outcome);
            if !context.is_empty() {
                let body = json!({
                    "injectSteps": [{ "systemMessage": { "systemMessage": context } }]
                });
                return HookOutput::stdout(format!("{body}\n"));
            }
            return HookOutput::stdout("{}\n");
        }
        if event == "PreToolUse" {
            let body = match &outcome.blocked {
                Some(reason) => json!({
                    "decision": "deny",
                    "reason": format!("ACLP blocked this tool: {reason}"),
                }),
                None => json!({ "decision": "allow" }),
            };
            return HookOutput::stdout(format!("{body}\n"));
        }
        if ANTIGRAVITY_EVENTS.contains(&event) {
            HookOutput::stdout("{}\n")
        } else {
            HookOutput::ok()
        }
    }

    fn timeout_ms(&self, event: &str) -> Option<u64> {
        spec_timeout_ms(ANTIGRAVITY_HOOKS, event, 1_000)
    }
}
