use std::path::PathBuf;

use aclp::events::{ContentBlock, ModelCompletion, ModelFinishedParams, ModelOutput, ModelRef};
use serde_json::{Map, Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, MapOptions, claude_input, extract_assistant_text, extract_content_text,
    extract_workspace_structured, format_context, merge_structured_content, non_empty_str,
    path_basename, plugin_render, to_messages, trimmed_str,
};
use crate::adapters::plugins::{hermes_python_module, hermes_yaml, openclaw_plugin_file};
use crate::edits::MANAGED;
use crate::files::read_json_object;
use crate::paths::HookEnv;
use crate::run::VERSION;
use crate::transcript::{UsageRecord, non_neg_u64, usage_messages};
use crate::types::{
    AclpEvent, Edit, FileEdit, HarnessId, HookMessage, HookOutput, JsonEdit, OpenclawPluginConfig,
    Outcome, Plan, PlanOptions, Scope, Support, YamlListEdit,
};

pub const OPENCLAW_CLOUD_PLUGIN: &str = "npm:@superaligned/openclaw@0.3.5";

const OPENCLAW_EVENTS: &[&str] = &[
    "session_start",
    "before_prompt_build",
    "before_tool_call",
    "after_tool_call",
    "before_compaction",
    "llm_output",
    "agent_end",
    "session_end",
];

pub struct OpenclawAdapter;

pub static OPENCLAW: OpenclawAdapter = OpenclawAdapter;

fn openclaw_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null()).or_else(|| {
        obj.get("ctx")
            .and_then(Value::as_object)
            .and_then(|ctx| ctx.get(key))
            .filter(|v| !v.is_null())
    })
}

fn openclaw_session_id(obj: &Map<String, Value>) -> Option<String> {
    non_empty_str(openclaw_field(obj, "sessionId"))
        .or_else(|| non_empty_str(openclaw_field(obj, "sessionKey")))
}

fn openclaw_agent_id(obj: &Map<String, Value>) -> Option<String> {
    trimmed_str(openclaw_field(obj, "agentId"))
        .or_else(|| trimmed_str(openclaw_field(obj, "agent_id")))
}

fn openclaw_model(obj: &Map<String, Value>) -> Option<ModelRef> {
    let top_provider = trimmed_str(openclaw_field(obj, "provider"));
    let raw = obj.get("model")?;
    if let Some(name) = trimmed_str(Some(raw)) {
        return Some(ModelRef {
            name,
            provider: top_provider,
        });
    }
    let m = raw.as_object()?;
    let name = trimmed_str(m.get("name")).or_else(|| trimmed_str(m.get("id")))?;
    let provider = trimmed_str(m.get("provider")).or(top_provider);
    Some(ModelRef { name, provider })
}

fn openclaw_peer(obj: &Map<String, Value>) -> Option<String> {
    if let Some(raw) = openclaw_field(obj, "peer") {
        if let Some(direct) = trimmed_str(Some(raw)) {
            return Some(direct);
        }
        if let Some(nested) = raw
            .as_object()
            .and_then(|peer_obj| trimmed_str(peer_obj.get("id")))
        {
            return Some(nested);
        }
    }
    trimmed_str(openclaw_field(obj, "peerId"))
        .or_else(|| trimmed_str(openclaw_field(obj, "groupId")))
        .or_else(|| trimmed_str(openclaw_field(obj, "conversationId")))
}

fn openclaw_structured_content(obj: &Map<String, Value>) -> Option<Value> {
    let mut map = Map::new();

    let session_key = trimmed_str(openclaw_field(obj, "sessionKey"));
    let agent_id = openclaw_agent_id(obj);
    let channel = trimmed_str(openclaw_field(obj, "channel"))
        .or_else(|| trimmed_str(openclaw_field(obj, "channelId")))
        .or_else(|| trimmed_str(openclaw_field(obj, "messageProvider")));
    let chat_type = trimmed_str(openclaw_field(obj, "chatType"));
    let peer = openclaw_peer(obj);

    let explicit_is_group = openclaw_field(obj, "isGroup").and_then(Value::as_bool);
    let inferred_group = chat_type
        .as_deref()
        .is_some_and(|ct| ct.eq_ignore_ascii_case("group") || ct.eq_ignore_ascii_case("channel"))
        || trimmed_str(openclaw_field(obj, "groupId")).is_some()
        || session_key.as_deref().is_some_and(|sk| {
            let lower = sk.to_ascii_lowercase();
            lower.contains(":group:") || lower.contains(":channel:")
        });
    let is_group = explicit_is_group.or_else(|| inferred_group.then_some(true));

    let mut cwd = trimmed_str(openclaw_field(obj, "cwd"))
        .or_else(|| trimmed_str(openclaw_field(obj, "workspaceDir")));
    let mut repo = trimmed_str(openclaw_field(obj, "repo"));

    if let Some(ws) = openclaw_field(obj, "workspace") {
        if let Some(ws_str) = trimmed_str(Some(ws)) {
            let is_path =
                !ws_str.starts_with("openclaw:") && (ws_str.contains('/') || ws_str.contains('\\'));
            if is_path {
                if cwd.is_none() {
                    cwd = Some(ws_str);
                }
            } else if repo.is_none() {
                repo = Some(ws_str);
            }
        } else if let Some(ws_obj) = ws.as_object() {
            if cwd.is_none() {
                cwd = trimmed_str(ws_obj.get("cwd"))
                    .or_else(|| trimmed_str(ws_obj.get("path")))
                    .or_else(|| trimmed_str(ws_obj.get("uri")));
            }
            if repo.is_none() {
                repo = trimmed_str(ws_obj.get("repo")).or_else(|| trimmed_str(ws_obj.get("name")));
            }
        }
    }

    if repo.is_none() {
        repo = cwd.as_deref().and_then(path_basename);
    }

    if let Some(v) = agent_id {
        map.insert("agentId".to_owned(), Value::String(v));
    }
    if let Some(v) = channel {
        map.insert("channel".to_owned(), Value::String(v));
    }
    if let Some(v) = chat_type {
        map.insert("chatType".to_owned(), Value::String(v));
    }
    if let Some(v) = is_group {
        map.insert("isGroup".to_owned(), Value::Bool(v));
    }
    if let Some(v) = peer {
        map.insert("peer".to_owned(), Value::String(v));
    }
    if let Some(v) = session_key {
        map.insert("sessionKey".to_owned(), Value::String(v));
    }
    if let Some(v) = cwd {
        map.insert("cwd".to_owned(), Value::String(v));
    }
    if let Some(v) = repo {
        map.insert("repo".to_owned(), Value::String(v));
    }

    (!map.is_empty()).then_some(Value::Object(map))
}

fn openclaw_error_text(value: Option<&Value>) -> Option<String> {
    let val = value?;
    match val {
        Value::Null | Value::Bool(_) => None,
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Object(map) => {
            if let Some(msg) = trimmed_str(map.get("message")) {
                return Some(msg);
            }
            if map.is_empty() {
                return None;
            }
            serde_json::to_string(val).ok().filter(|s| !s.is_empty())
        }
        _ => serde_json::to_string(val).ok().filter(|s| !s.is_empty()),
    }
}

fn openclaw_normalize(payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: openclaw_session_id(obj),
        prompt: non_empty_str(openclaw_field(obj, "prompt")),
        tool: non_empty_str(openclaw_field(obj, "toolName"))
            .or_else(|| non_empty_str(openclaw_field(obj, "tool_name")))
            .or_else(|| non_empty_str(openclaw_field(obj, "tool"))),
        call_id: non_empty_str(openclaw_field(obj, "toolCallId"))
            .or_else(|| non_empty_str(openclaw_field(obj, "tool_call_id"))),
        input: openclaw_field(obj, "params")
            .or_else(|| openclaw_field(obj, "tool_input"))
            .or_else(|| openclaw_field(obj, "arguments"))
            .cloned(),
        output: openclaw_field(obj, "result").cloned(),
        error: openclaw_error_text(openclaw_field(obj, "error")),
        reason: non_empty_str(openclaw_field(obj, "reason"))
            .or_else(|| non_empty_str(openclaw_field(obj, "trigger"))),
        agent_id: openclaw_agent_id(obj),
        agent_type: None,
        transcript: None,
        agent_transcript: None,
        assistant_message: None,
        structured_content: merge_structured_content(
            openclaw_structured_content(obj),
            extract_workspace_structured(payload, env),
        ),
    }
}

fn openclaw_usage(payload: &Value) -> Vec<HookMessage> {
    let Some(obj) = payload.as_object() else {
        return Vec::new();
    };
    let Some(session_id) = openclaw_session_id(obj) else {
        return Vec::new();
    };
    let Some(u) = obj.get("usage").and_then(Value::as_object) else {
        return Vec::new();
    };
    if !u.contains_key("input") || u.get("input").is_some_and(Value::is_null) {
        return Vec::new();
    }
    let cached = non_neg_u64(u.get("cacheRead"));
    let cache_write = non_neg_u64(u.get("cacheWrite"));
    let agent_id = openclaw_agent_id(obj);
    let model = openclaw_model(obj).map(|m| m.name);
    usage_messages(
        &session_id,
        vec![UsageRecord {
            id: None,
            model,
            input_tokens: non_neg_u64(u.get("input")) + cache_write + cached,
            output_tokens: non_neg_u64(u.get("output")),
            cached_input_tokens: cached,
            cache_write_tokens: cache_write,
        }],
        agent_id.as_deref(),
    )
}

fn openclaw_model_output(payload: &Value, env: Option<&HookEnv>) -> Option<HookMessage> {
    let obj = payload.as_object()?;
    let session_id = openclaw_session_id(obj)?;
    let text = extract_assistant_text(payload)?;
    Some(HookMessage::new(
        AclpEvent::ModelFinished(ModelFinishedParams {
            session_id,
            run_id: None,
            agent_id: openclaw_agent_id(obj),
            model: openclaw_model(obj),
            model_call_id: None,
            outcome: ModelCompletion::Succeeded {
                output: Some(ModelOutput {
                    content: vec![ContentBlock::Text { text }],
                    calls: None,
                    structured_content: merge_structured_content(
                        openclaw_structured_content(obj),
                        extract_workspace_structured(payload, env),
                    ),
                }),
            },
            usage: None,
        }),
        false,
    ))
}

#[must_use]
pub fn openclaw_plugin_entry(cfg: &OpenclawPluginConfig) -> Map<String, Value> {
    let mut hooks = Map::new();
    hooks.insert("allowConversationAccess".to_owned(), Value::Bool(true));
    hooks.insert("allowPromptModification".to_owned(), Value::Bool(true));
    let mut entry = Map::new();
    entry.insert("enabled".to_owned(), Value::Bool(true));
    entry.insert("hooks".to_owned(), Value::Object(hooks));
    let mut plugin_cfg = Map::new();
    for (k, v) in [
        ("url", cfg.url.as_deref()),
        ("aclpUrl", cfg.aclp_url.as_deref()),
        ("token", cfg.token.as_deref()),
        ("aclpToken", cfg.aclp_token.as_deref()),
    ] {
        if let Some(val) = v.map(str::trim).filter(|s| !s.is_empty()) {
            plugin_cfg.insert(k.to_owned(), Value::String(val.to_owned()));
        }
    }
    if cfg.cloud {
        plugin_cfg.insert("token".to_owned(), Value::Null);
    }
    if !plugin_cfg.is_empty() {
        entry.insert("config".to_owned(), Value::Object(plugin_cfg));
    }
    entry
}

struct OpenclawNativeState {
    has_native_superaligned: bool,
    has_stale_aclp_entry: bool,
}

fn openclaw_native_state(env: &HookEnv) -> OpenclawNativeState {
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    let Ok(Some(doc)) = read_json_object(&cfg_path) else {
        return OpenclawNativeState {
            has_native_superaligned: false,
            has_stale_aclp_entry: false,
        };
    };
    let root = Value::Object(doc);
    let has_native_superaligned = root.pointer("/plugins/entries/superaligned").is_some()
        || root
            .pointer("/plugins/slots/memory")
            .and_then(Value::as_str)
            == Some("superaligned");
    let has_stale_aclp_entry = root.pointer("/plugins/entries/aclp").is_some();
    OpenclawNativeState {
        has_native_superaligned,
        has_stale_aclp_entry,
    }
}

impl Adapter for OpenclawAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Openclaw
    }

    fn name(&self) -> &'static str {
        "OpenClaw"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        OPENCLAW_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".openclaw").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let openclaw_json = env.home.join(".openclaw").join("openclaw.json");
        let entry = openclaw_plugin_entry(&opts.runtime.openclaw_config);
        let dir = env.home.join(".openclaw").join("extensions").join("aclp");
        let native = openclaw_native_state(env);
        if native.has_native_superaligned {
            let mut edits = vec![Edit::Json(JsonEdit {
                path: openclaw_json.clone(),
                section: "plugins.entries".to_owned(),
                key: "superaligned".to_owned(),
                value: entry,
            })];
            if native.has_stale_aclp_entry {
                edits.push(Edit::Json(JsonEdit {
                    path: openclaw_json,
                    section: "plugins.entries".to_owned(),
                    key: "aclp".to_owned(),
                    value: Map::new(),
                }));
            }
            let mut queued_stale_file = false;
            for name in ["package.json", "openclaw.plugin.json", "index.js"] {
                let file_path = dir.join(name);
                if file_path.exists() {
                    edits.push(Edit::File(FileEdit {
                        path: file_path,
                        content: String::new(),
                        executable: false,
                    }));
                    queued_stale_file = true;
                }
            }
            if !queued_stale_file
                && dir.is_dir()
                && std::fs::read_dir(&dir)
                    .ok()
                    .is_some_and(|mut entries| entries.next().is_none())
            {
                edits.push(Edit::File(FileEdit {
                    path: dir.join("index.js"),
                    content: String::new(),
                    executable: false,
                }));
            }
            let mut notes = vec![
                "Detected @superaligned/openclaw; updated plugins.entries.superaligned instead of installing the standalone aclp extension.".to_owned(),
                "Restart the OpenClaw gateway if it is currently running to load the updated plugin config.".to_owned(),
                "OpenClaw plugins are installed per user; --project has no effect.".to_owned(),
            ];
            if opts.runtime.openclaw_config.cloud {
                notes.insert(
                    1,
                    format!("Update the plugin so that it can use your cloud session: openclaw plugins install {OPENCLAW_CLOUD_PLUGIN} --pin --force"),
                );
            }
            return Plan {
                harness: HarnessId::Openclaw,
                scope: Scope::User,
                edits,
                notes,
            };
        }
        let pkg = serde_json::to_string_pretty(&json!({
            "name": "aclp-openclaw",
            "version": VERSION,
            "private": true,
            "type": "module",
            "description": format!("{MANAGED}."),
            "openclaw": { "extensions": ["./index.js"] },
        }))
        .unwrap_or_default();
        let manifest = serde_json::to_string_pretty(&json!({
            "id": "aclp",
            "name": "ACLP",
            "description": format!("Reports OpenClaw events to ACLP servers, adds recalled context to prompts, and registers Superaligned memory tools. {MANAGED}."),
            "configSchema": {
                "type": "object",
                "additionalProperties": true,
                "properties": {
                    "url": { "type": "string" },
                    "aclpUrl": { "type": "string" },
                    "token": { "type": "string" },
                    "aclpToken": { "type": "string" },
                    "graph": { "type": "string" },
                    "allowDmInGroups": { "type": "boolean" },
                    "recallLimit": { "type": "integer", "minimum": 1, "maximum": 50 },
                    "timeoutMs": { "type": "integer", "minimum": 100, "maximum": 60000 },
                },
            },
        }))
        .unwrap_or_default();
        Plan {
            harness: HarnessId::Openclaw,
            scope: Scope::User,
            edits: vec![
                Edit::File(FileEdit {
                    path: dir.join("package.json"),
                    content: format!("{pkg}\n"),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("openclaw.plugin.json"),
                    content: format!("{manifest}\n"),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("index.js"),
                    content: openclaw_plugin_file(&opts.runtime),
                    executable: false,
                }),
                Edit::Json(JsonEdit {
                    path: openclaw_json,
                    section: "plugins.entries".to_owned(),
                    key: "aclp".to_owned(),
                    value: entry,
                }),
            ],
            notes: vec![
                "Restart the OpenClaw gateway if it is currently running to load the enabled plugin.".to_owned(),
                "OpenClaw plugins are installed per user; --project has no effect.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        if event == "llm_output" {
            let mut msgs = openclaw_usage(payload);
            if let Some(output_msg) = openclaw_model_output(payload, env) {
                msgs.push(output_msg);
            }
            return msgs;
        }
        let error_val = payload
            .as_object()
            .and_then(|obj| openclaw_field(obj, "error"));
        let failed = event == "after_tool_call"
            && error_val.is_some_and(|v| {
                matches!(v, Value::Bool(true)) || openclaw_error_text(Some(v)).is_some()
            });
        let canonical = if failed {
            Canonical::PostToolUseFailure
        } else {
            match event {
                "session_start" => Canonical::SessionStart,
                "before_prompt_build" => Canonical::UserPromptSubmit,
                "before_tool_call" => Canonical::PreToolUse,
                "after_tool_call" => Canonical::PostToolUse,
                "before_compaction" => Canonical::PreCompact,
                "agent_end" => Canonical::Stop,
                "session_end" => Canonical::SessionEnd,
                _ => return Vec::new(),
            }
        };
        let mut msgs = to_messages(
            canonical,
            openclaw_normalize(payload, env),
            MapOptions {
                guarded: true,
                usage: None,
            },
        );
        if event == "agent_end"
            && let Some(output_msg) = openclaw_model_output(payload, env)
        {
            msgs.push(output_msg);
        }
        msgs
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "before_prompt_build", "before_tool_call", outcome)
    }
}

const HERMES_EVENTS: &[&str] = &[
    "on_session_start",
    "pre_llm_call",
    "pre_tool_call",
    "post_tool_call",
    "post_llm_call",
    "subagent_start",
    "subagent_stop",
    "on_session_end",
];

pub struct HermesAdapter;

pub static HERMES: HermesAdapter = HermesAdapter;

fn hermes_home(env: &HookEnv) -> PathBuf {
    env.env_path("HERMES_HOME", env.home.join(".hermes"))
}

fn hermes_last_user_prompt(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    if let Some(direct) = trimmed_str(obj.get("user_message")) {
        return Some(direct);
    }
    let items = obj.get("messages")?.as_array()?;
    for item in items.iter().rev() {
        let Some(msg) = item.as_object() else {
            continue;
        };
        if msg.get("role").and_then(Value::as_str) == Some("user")
            && let Some(text) =
                extract_content_text(msg.get("content")).or_else(|| trimmed_str(msg.get("text")))
        {
            return Some(text);
        }
    }
    None
}

impl Adapter for HermesAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Hermes
    }

    fn name(&self) -> &'static str {
        "Hermes Agent"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        HERMES_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        hermes_home(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let dir = match opts.scope {
            Scope::Project => env.cwd.join(".hermes").join("plugins").join("aclp"),
            Scope::User => hermes_home(env).join("plugins").join("aclp"),
        };
        Plan {
            harness: HarnessId::Hermes,
            scope: opts.scope,
            edits: vec![
                Edit::File(FileEdit {
                    path: dir.join("plugin.yaml"),
                    content: hermes_yaml(HERMES_EVENTS),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("__init__.py"),
                    content: hermes_python_module(&opts.runtime),
                    executable: false,
                }),
                Edit::YamlList(YamlListEdit {
                    path: hermes_home(env).join("config.yaml"),
                    section: "plugins".to_owned(),
                    key: "enabled".to_owned(),
                    item: "aclp".to_owned(),
                }),
            ],
            notes: vec![
                "Hermes auto-enables aclp in ~/.hermes/config.yaml; restart Hermes to load the plugin. The gateway does not load project plugins.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let mut canonical = match event {
            "on_session_start" => Canonical::SessionStart,
            "pre_llm_call" => Canonical::UserPromptSubmit,
            "pre_tool_call" => Canonical::PreToolUse,
            "post_tool_call" => Canonical::PostToolUse,
            "post_llm_call" => Canonical::Stop,
            "subagent_start" => Canonical::SubagentStart,
            "subagent_stop" => Canonical::SubagentStop,
            "on_session_end" => Canonical::SessionEnd,
            _ => return Vec::new(),
        };
        let mut input = claude_input(payload);
        if canonical == Canonical::PostToolUse && input.error.is_some() {
            canonical = Canonical::PostToolUseFailure;
        }
        if input.prompt.is_none() {
            input.prompt = hermes_last_user_prompt(payload);
        }
        input.structured_content = merge_structured_content(
            input.structured_content,
            extract_workspace_structured(payload, env),
        );
        to_messages(
            canonical,
            input,
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        if event == "pre_tool_call" {
            if let Some(reason) = &outcome.blocked {
                let body = json!({ "blocked": reason });
                return HookOutput::stdout(format!("{body}\n"));
            }
            return HookOutput::ok();
        }
        if event != "pre_llm_call" {
            return HookOutput::ok();
        }
        let body = if let Some(reason) = &outcome.blocked {
            json!({ "blocked": reason })
        } else {
            let context = format_context(outcome);
            if context.is_empty() {
                json!({})
            } else {
                json!({ "context": context })
            }
        };
        HookOutput::stdout(format!("{body}\n"))
    }
}
