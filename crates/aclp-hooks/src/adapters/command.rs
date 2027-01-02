use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use aclp::events::{
    AgentFinishedParams, AgentRef, AgentStartedParams, ContentBlock,
    ContextCompactionRequestedParams, Failure, InputSubmittedParams, ModelCompletion,
    ModelFinishedParams, ModelOutput, ObservedToolCall, Payload, ProposedToolCall, RunCompletion,
    RunFinishedParams, SessionEndedParams, SessionStartedParams, ToolCompletion,
    ToolFinishedParams, ToolRequestedParams, WorkspaceChange, WorkspaceChangedParams, WorkspaceRef,
};
use serde_json::{Map, Value, json};

use crate::paths::{HookEnv, Platform};
use crate::transcript::{UsageRecord, transcript_last_assistant_text, usage_messages};
use crate::types::{AclpEvent, HarnessId, HookMessage, HookRuntime};

pub use crate::adapters::render::{
    LIVE_LOOP_GUIDANCE, context_hook, fail_open, format_context, plugin_render,
};

pub const MAX_OUTPUT_BYTES: usize = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Canonical {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    PreCompact,
    SubagentStart,
    SubagentStop,
    Stop,
}

impl Canonical {
    #[must_use]
    pub const fn is_subagent_lifecycle(self) -> bool {
        matches!(self, Self::SubagentStart | Self::SubagentStop)
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "SessionStart" => Some(Self::SessionStart),
            "SessionEnd" => Some(Self::SessionEnd),
            "UserPromptSubmit" => Some(Self::UserPromptSubmit),
            "PreToolUse" => Some(Self::PreToolUse),
            "PostToolUse" => Some(Self::PostToolUse),
            "PostToolUseFailure" => Some(Self::PostToolUseFailure),
            "PreCompact" => Some(Self::PreCompact),
            "SubagentStart" => Some(Self::SubagentStart),
            "SubagentStop" => Some(Self::SubagentStop),
            "Stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookSpec {
    pub event: &'static str,
    pub matcher: Option<&'static str>,
    pub timeout: u64,
}

impl HookSpec {
    #[must_use]
    pub const fn plain(event: &'static str, timeout: u64) -> Self {
        Self {
            event,
            matcher: None,
            timeout,
        }
    }

    #[must_use]
    pub const fn matched(event: &'static str, matcher: &'static str, timeout: u64) -> Self {
        Self {
            event,
            matcher: Some(matcher),
            timeout,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookInput {
    pub session_id: Option<String>,
    pub prompt: Option<String>,
    pub tool: Option<String>,
    pub call_id: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub transcript: Option<String>,
    pub agent_transcript: Option<String>,
    pub assistant_message: Option<String>,
    pub structured_content: Option<Value>,
}

#[derive(Clone, Copy)]
pub struct MapOptions {
    pub guarded: bool,
    pub usage: Option<fn(&Path) -> Vec<UsageRecord>>,
}

#[must_use]
pub fn quote_unix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn is_bare_word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[must_use]
pub fn quote_arg(value: &str, platform: Platform, force_quote: bool) -> String {
    if !force_quote && is_bare_word(value) {
        return value.to_owned();
    }
    if platform == Platform::Windows {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        quote_unix(value)
    }
}

#[must_use]
pub fn hook_line(
    runtime: &HookRuntime,
    harness: HarnessId,
    event: &str,
    platform: Platform,
) -> String {
    let mut parts = Vec::with_capacity(runtime.hook_argv.len() + 2);
    for (idx, arg) in runtime.hook_argv.iter().enumerate() {
        parts.push(quote_arg(arg, platform, idx == 0));
    }
    parts.push(harness.as_str().to_owned());
    parts.push(event.to_owned());
    parts.join(" ")
}

#[must_use]
pub fn spec_timeout_ms(hooks: &[HookSpec], event: &str, unit_ms: u64) -> Option<u64> {
    hooks
        .iter()
        .find(|spec| spec.event == event)
        .filter(|spec| spec.timeout > 0)
        .map(|spec| spec.timeout * unit_ms)
}

#[must_use]
pub fn command_handler(command: &str, timeout: u64) -> Value {
    json!({
        "type": "command",
        "command": command,
        "timeout": timeout,
    })
}

#[must_use]
pub fn grouped(
    runtime: &HookRuntime,
    harness: HarnessId,
    specs: &[HookSpec],
    platform: Platform,
    handler: fn(&str, u64) -> Value,
) -> BTreeMap<String, Vec<Value>> {
    let mut map = BTreeMap::new();
    for spec in specs {
        let cmd = hook_line(runtime, harness, spec.event, platform);
        let mut entry = Map::new();
        if let Some(matcher) = spec.matcher {
            entry.insert("matcher".to_owned(), Value::String(matcher.to_owned()));
        }
        entry.insert(
            "hooks".to_owned(),
            Value::Array(vec![handler(&cmd, spec.timeout)]),
        );
        map.insert(spec.event.to_owned(), vec![Value::Object(entry)]);
    }
    map
}

#[must_use]
pub fn flat(
    runtime: &HookRuntime,
    harness: HarnessId,
    specs: &[HookSpec],
    platform: Platform,
    handler: fn(&str, u64) -> Value,
) -> BTreeMap<String, Vec<Value>> {
    let mut map = BTreeMap::new();
    for spec in specs {
        let cmd = hook_line(runtime, harness, spec.event, platform);
        map.insert(spec.event.to_owned(), vec![handler(&cmd, spec.timeout)]);
    }
    map
}

#[must_use]
pub fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn trimmed_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn extract_content_text(value: Option<&Value>) -> Option<String> {
    if let Some(direct) = trimmed_str(value) {
        return Some(direct);
    }
    let items = value?.as_array()?;
    let parts: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s.as_str()),
            Value::Object(part) => {
                let block_type = part.get("type").and_then(Value::as_str);
                matches!(block_type, None | Some("text" | "output_text"))
                    .then(|| {
                        part.get("text")
                            .or_else(|| part.get("content"))
                            .and_then(Value::as_str)
                    })
                    .flatten()
            }
            _ => None,
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn extract_string_array_text(value: Option<&Value>) -> Option<String> {
    let items = value?.as_array()?;
    let parts: Vec<&str> = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn extract_output_text(value: Option<&Value>) -> Option<String> {
    if let Some(text) = extract_content_text(value) {
        return Some(text);
    }
    let obj = value?.as_object()?;
    trimmed_str(obj.get("text"))
        .or_else(|| extract_content_text(obj.get("content")))
        .or_else(|| extract_content_text(obj.get("parts")))
}

fn extract_message_text(value: Option<&Value>) -> Option<String> {
    if let Some(direct) = trimmed_str(value) {
        return Some(direct);
    }
    let msg = value?.as_object()?;
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    extract_content_text(msg.get("content"))
        .or_else(|| trimmed_str(msg.get("text")))
        .or_else(|| extract_content_text(msg.get("parts")))
}

fn extract_last_assistant_message(messages: Option<&Value>) -> Option<String> {
    let items = messages?.as_array()?;
    for item in items.iter().rev() {
        let Some(msg) = item.as_object() else {
            continue;
        };
        if msg.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(text) = extract_content_text(msg.get("content"))
                .or_else(|| trimmed_str(msg.get("text")))
                .or_else(|| extract_content_text(msg.get("parts")))
        {
            return Some(text);
        }
    }
    None
}

#[must_use]
pub fn extract_assistant_text(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    extract_output_text(obj.get("last_assistant_message"))
        .or_else(|| extract_output_text(obj.get("last-assistant-message")))
        .or_else(|| extract_output_text(obj.get("lastAssistantMessage")))
        .or_else(|| extract_output_text(obj.get("assistant_message")))
        .or_else(|| extract_output_text(obj.get("assistantMessage")))
        .or_else(|| extract_output_text(obj.get("assistant_response")))
        .or_else(|| extract_output_text(obj.get("final_response")))
        .or_else(|| extract_output_text(obj.get("response")))
        .or_else(|| extract_content_text(obj.get("text")))
        .or_else(|| extract_string_array_text(obj.get("assistantTexts")))
        .or_else(|| extract_string_array_text(obj.get("assistant_texts")))
        .or_else(|| {
            obj.get("tool_info")
                .and_then(Value::as_object)
                .and_then(|ti| extract_output_text(ti.get("response")))
        })
        .or_else(|| extract_output_text(obj.get("output")))
        .or_else(|| extract_message_text(obj.get("message")))
        .or_else(|| extract_last_assistant_message(obj.get("messages")))
        .or_else(|| {
            let is_user = obj.get("role").and_then(Value::as_str) == Some("user");
            (!is_user)
                .then(|| extract_content_text(obj.get("parts")))
                .flatten()
        })
}

const GENERIC_DIRS: &[&str] = &["/", "/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"];

#[must_use]
pub fn normalize_fs_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => {
                    out.push(Component::ParentDir);
                }
            },
            other => out.push(other),
        }
    }
    out
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_bytes(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                decode_hex_nibble(bytes[i + 1]),
                decode_hex_nibble(bytes[i + 2]),
            )
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

#[must_use]
pub fn file_uri_to_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if parsed.scheme().eq_ignore_ascii_case("file") {
            if let Ok(path) = parsed.to_file_path() {
                return Some(path.to_string_lossy().into_owned());
            }
            let raw_path = parsed.path();
            if !raw_path.is_empty() {
                return Some(percent_decode_bytes(raw_path));
            }
            return None;
        }
        if parsed.scheme().len() > 1 {
            return None;
        }
    }
    Some(trimmed.to_owned())
}

fn common_dir_of(dir: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(dot_git_file).ok()?;
    let gitdir = raw
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))?
        .trim();
    if gitdir.is_empty() {
        return None;
    }
    let gitdir = normalize_fs_path(&dir.join(gitdir));
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) if !c.trim().is_empty() => Some(normalize_fs_path(&gitdir.join(c.trim()))),
        _ => Some(gitdir),
    }
}

#[must_use]
pub fn git_common_dir(path: &Path) -> Option<(PathBuf, PathBuf)> {
    if !path.is_absolute() {
        return None;
    }
    let normalized = normalize_fs_path(path);
    normalized.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        let common = if dot_git.is_dir() {
            dot_git
        } else if dot_git.is_file() {
            common_dir_of(dir, &dot_git)?
        } else {
            return None;
        };
        let root = if common.file_name().is_some_and(|n| n == ".git") {
            common
                .parent()
                .map_or_else(|| dir.to_path_buf(), Path::to_path_buf)
        } else {
            dir.to_path_buf()
        };
        Some((root, common))
    })
}

fn is_windows_drive_root(target: &Path) -> bool {
    let raw = target.to_string_lossy();
    let bytes = raw.as_bytes();
    matches!(bytes.len(), 2 | 3)
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/')
}

fn has_multiple_git_children(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join(".git").exists() {
            count += 1;
            if count >= 2 {
                return true;
            }
        }
    }
    false
}

fn is_static_generic_normalized(target: &Path, home: Option<&Path>) -> bool {
    if target.as_os_str().is_empty() {
        return false;
    }
    if is_windows_drive_root(target) || GENERIC_DIRS.iter().any(|g| target == Path::new(g)) {
        return true;
    }
    if !target.is_absolute() {
        return false;
    }
    let tmp = normalize_fs_path(&std::env::temp_dir());
    if !tmp.as_os_str().is_empty() && tmp.is_absolute() && target == tmp {
        return true;
    }
    if let Some(h) = home {
        let norm_home = normalize_fs_path(h);
        if !norm_home.as_os_str().is_empty() && norm_home != Path::new(".") && target == norm_home {
            return true;
        }
    }
    false
}

#[must_use]
pub fn is_static_generic_dir(path: &Path, home: Option<&Path>) -> bool {
    let target = normalize_fs_path(path);
    is_static_generic_normalized(&target, home)
}

fn resolve_home(env: Option<&HookEnv>) -> Option<PathBuf> {
    env.map(|e| e.home.clone())
        .filter(|h| !h.as_os_str().is_empty() && h.as_path() != Path::new("."))
        .or_else(crate::paths::current_home_dir)
}

#[must_use]
pub fn resolve_workspace_name_with(
    cwd: &str,
    explicit: Option<&str>,
    env: Option<&HookEnv>,
    git_root: impl FnOnce(&Path) -> Option<PathBuf>,
) -> Option<String> {
    let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
    let raw_cwd = cwd.trim();
    if raw_cwd.is_empty() {
        return explicit.map(str::to_owned);
    }
    let base_name = path_basename(raw_cwd);
    if let Some(name) = explicit
        && base_name.as_deref() != Some(name)
    {
        return Some(name.to_owned());
    }
    let normalized = normalize_fs_path(Path::new(raw_cwd));
    let home = resolve_home(env);
    let home_norm = home
        .as_deref()
        .map(normalize_fs_path)
        .filter(|h| !h.as_os_str().is_empty() && h.as_path() != Path::new("."));
    if is_static_generic_normalized(&normalized, home_norm.as_deref()) {
        return None;
    }
    if let Some(root) = git_root(&normalized) {
        let root_norm = normalize_fs_path(&root);
        if !is_static_generic_normalized(&root_norm, home_norm.as_deref()) {
            return path_basename(&root_norm.to_string_lossy());
        }
    }
    if normalized.is_absolute() && has_multiple_git_children(&normalized) {
        return None;
    }
    explicit.map(str::to_owned).or(base_name)
}

pub(crate) fn resolve_repo_override(
    cwd: Option<&str>,
    repo: Option<String>,
    env: Option<&HookEnv>,
) -> Option<String> {
    let Some(cwd_str) = cwd else {
        return repo;
    };
    resolve_workspace_name_with(cwd_str, repo.as_deref(), env, |p| {
        git_common_dir(p).map(|(r, _)| r)
    })
}

#[must_use]
pub fn path_basename(raw: &str) -> Option<String> {
    raw.split(['/', '\\'])
        .rfind(|seg| !seg.is_empty())
        .filter(|seg| *seg != "." && *seg != "..")
        .map(str::to_owned)
}

#[must_use]
pub fn extract_workspace_structured(payload: &Value, env: Option<&HookEnv>) -> Option<Value> {
    let obj = payload.as_object();
    let mut cwd: Option<String> = None;
    let mut repo: Option<String> = None;

    if let Some(o) = obj {
        cwd = trimmed_str(o.get("cwd"))
            .or_else(|| trimmed_str(o.get("root")))
            .or_else(|| trimmed_str(o.get("workspaceDir")))
            .or_else(|| {
                o.get("workspace_roots")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find_map(|v| trimmed_str(Some(v))))
            })
            .or_else(|| {
                o.get("workspacePaths")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.iter().find_map(|v| trimmed_str(Some(v))))
            })
            .or_else(|| trimmed_str(o.get("project_dir")))
            .or_else(|| trimmed_str(o.get("projectDir")))
            .or_else(|| trimmed_str(o.get("directory")))
            .or_else(|| trimmed_str(o.get("working_directory")))
            .or_else(|| trimmed_str(o.get("workingDirectory")))
            .or_else(|| trimmed_str(o.get("working_dir")))
            .or_else(|| trimmed_str(o.get("workingDir")))
            .or_else(|| {
                o.get("tool_info")
                    .and_then(Value::as_object)
                    .and_then(|ti| trimmed_str(ti.get("cwd")))
            });

        repo = trimmed_str(o.get("repo"));

        if let Some(ws) = o.get("workspace") {
            if let Some(ws_str) = trimmed_str(Some(ws)) {
                let is_path = !ws_str.starts_with("openclaw:")
                    && (ws_str.contains('/') || ws_str.contains('\\'));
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
                    repo =
                        trimmed_str(ws_obj.get("repo")).or_else(|| trimmed_str(ws_obj.get("name")));
                }
            }
        }
    }

    if cwd.is_none() {
        cwd = env
            .map(|e| e.cwd.to_string_lossy().into_owned())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
    }

    cwd = cwd.and_then(|raw| file_uri_to_path(&raw));

    repo = resolve_repo_override(cwd.as_deref(), repo, env);

    let mut map = Map::new();
    if let Some(c) = cwd {
        map.insert("cwd".to_owned(), Value::String(c));
    }
    if let Some(r) = repo {
        map.insert("repo".to_owned(), Value::String(r));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubagentInfo {
    pub is_subagent: bool,
    pub parent_session_id: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub is_child_event: bool,
}

#[must_use]
pub fn extract_parent_session_id(payload: &Value) -> Option<String> {
    payload_str(
        payload.as_object()?,
        &[
            "parent_session_id",
            "parentSessionId",
            "parentConversationId",
            "parent_conversation_id",
        ],
    )
}

fn truthy_env_flag(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn payload_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        trimmed_str(obj.get(*k)).or_else(|| obj.get("ctx").and_then(|c| trimmed_str(c.get(*k))))
    })
}

fn payload_bool(obj: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| {
        obj.get(*k).and_then(Value::as_bool).or_else(|| {
            obj.get("ctx")
                .and_then(|c| c.get(*k))
                .and_then(Value::as_bool)
        })
    })
}

#[must_use]
pub fn detect_subagent_info(payload: &Value, env: Option<&HookEnv>) -> SubagentInfo {
    let parent_session_id = extract_parent_session_id(payload);
    let obj = payload.as_object();
    let agent_id =
        obj.and_then(|o| payload_str(o, &["agent_id", "agentId", "subagent_id", "subagentId"]));
    let agent_type = obj.and_then(|o| {
        payload_str(
            o,
            &["agent_type", "agentType", "subagent_type", "subagentType"],
        )
    });
    let is_child_event = parent_session_id.is_none() && agent_id.is_some() && agent_type.is_some();

    if parent_session_id.is_some() {
        return SubagentInfo {
            is_subagent: true,
            parent_session_id,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    if env
        .and_then(|e| e.var("SUPERALIGNED_SUBAGENT"))
        .is_some_and(truthy_env_flag)
    {
        return SubagentInfo {
            is_subagent: true,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    let Some(obj) = obj else {
        return SubagentInfo::default();
    };
    let explicit_subagent = payload_bool(obj, &["is_subagent", "isSubagent", "subagent"]);
    if explicit_subagent == Some(false) {
        return SubagentInfo {
            is_subagent: false,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    if explicit_subagent == Some(true) {
        return SubagentInfo {
            is_subagent: true,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    let explicit_top_level = payload_bool(
        obj,
        &["is_top_level", "isTopLevel", "top_level", "topLevel"],
    );
    if explicit_top_level == Some(true) {
        return SubagentInfo {
            is_subagent: false,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    if explicit_top_level == Some(false) {
        return SubagentInfo {
            is_subagent: true,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    let named_subagent = payload_str(obj, &["subagent"]).is_some();
    if named_subagent {
        return SubagentInfo {
            is_subagent: true,
            parent_session_id: None,
            agent_id,
            agent_type,
            is_child_event: false,
        };
    }
    SubagentInfo {
        is_subagent: false,
        parent_session_id: None,
        agent_id,
        agent_type,
        is_child_event,
    }
}

#[must_use]
pub fn detect_subagent(payload: &Value, env: Option<&HookEnv>) -> (bool, Option<String>) {
    let info = detect_subagent_info(payload, env);
    (info.is_subagent, info.parent_session_id)
}

#[must_use]
pub fn extract_subagent_structured(payload: &Value, env: Option<&HookEnv>) -> Option<Value> {
    let info = detect_subagent_info(payload, env);
    let mut map = Map::new();
    if info.is_subagent {
        map.insert("isSubagent".to_owned(), Value::Bool(true));
        if let Some(parent) = info.parent_session_id {
            map.insert("parentSessionId".to_owned(), Value::String(parent));
        }
        if let Some(agent_type) = info.agent_type {
            map.insert("agentType".to_owned(), Value::String(agent_type));
        }
    } else if info.is_child_event {
        map.insert("subagentEvent".to_owned(), Value::Bool(true));
        if let Some(agent_type) = info.agent_type {
            map.insert("agentType".to_owned(), Value::String(agent_type));
        }
    } else {
        return None;
    }
    Some(Value::Object(map))
}

#[must_use]
pub fn extract_hook_structured(payload: &Value, env: Option<&HookEnv>) -> Option<Value> {
    merge_structured_content(
        extract_workspace_structured(payload, env),
        extract_subagent_structured(payload, env),
    )
}

#[must_use]
pub fn extract_hook_structured_for(
    canonical: Canonical,
    payload: &Value,
    env: Option<&HookEnv>,
) -> Option<Value> {
    if canonical.is_subagent_lifecycle() {
        extract_workspace_structured(payload, env)
    } else {
        extract_hook_structured(payload, env)
    }
}

#[must_use]
pub fn merge_structured_content(base: Option<Value>, fallback: Option<Value>) -> Option<Value> {
    match (base, fallback) {
        (Some(Value::Object(mut b)), Some(Value::Object(f))) => {
            for (k, v) in f {
                b.entry(k).or_insert(v);
            }
            (!b.is_empty()).then_some(Value::Object(b))
        }
        (Some(b), _) => Some(b),
        (None, f) => f,
    }
}

#[must_use]
pub fn model_finished_text_with(
    session_id: String,
    agent_id: Option<String>,
    text: String,
    structured_content: Option<Value>,
) -> HookMessage {
    HookMessage::new(
        AclpEvent::ModelFinished(ModelFinishedParams {
            session_id,
            run_id: None,
            agent_id,
            model: None,
            model_call_id: None,
            outcome: ModelCompletion::Succeeded {
                output: Some(ModelOutput {
                    content: vec![ContentBlock::Text { text }],
                    calls: None,
                    structured_content,
                }),
            },
            usage: None,
        }),
        false,
    )
}

#[must_use]
pub fn claude_input(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("session_id")),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("tool_name")),
        call_id: non_empty_str(obj.get("tool_use_id")),
        input: obj.get("tool_input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("tool_response").filter(|v| !v.is_null()).cloned(),
        error: non_empty_str(obj.get("error")),
        reason: non_empty_str(obj.get("trigger"))
            .or_else(|| non_empty_str(obj.get("source")))
            .or_else(|| non_empty_str(obj.get("reason"))),
        agent_id: non_empty_str(obj.get("agent_id")),
        agent_type: non_empty_str(obj.get("agent_type")),
        transcript: non_empty_str(obj.get("transcript_path"))
            .or_else(|| non_empty_str(obj.get("transcriptPath"))),
        agent_transcript: non_empty_str(obj.get("agent_transcript_path"))
            .or_else(|| non_empty_str(obj.get("agentTranscriptPath"))),
        assistant_message: extract_assistant_text(payload),
        structured_content: None,
    }
}

fn clip_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[must_use]
pub fn output_text(value: Option<&Value>) -> Option<Payload> {
    let val = value.filter(|v| !v.is_null())?;
    let owned;
    let text = match val.as_str() {
        Some(s) => s,
        None => {
            owned = serde_json::to_string(val).unwrap_or_default();
            owned.as_str()
        }
    };
    let clipped = clip_utf8(text, MAX_OUTPUT_BYTES);
    Some(Payload {
        content: vec![ContentBlock::Text {
            text: clipped.to_owned(),
        }],
        structured_content: None,
    })
}

#[must_use]
pub fn output_payload(value: Option<&Value>, structured_content: Option<Value>) -> Option<Payload> {
    match (output_text(value), structured_content) {
        (Some(mut payload), sc) => {
            payload.structured_content = sc;
            Some(payload)
        }
        (None, Some(sc)) => Some(Payload {
            content: Vec::new(),
            structured_content: Some(sc),
        }),
        (None, None) => None,
    }
}

fn path_to_file_uri(path: &str) -> Option<String> {
    if let Ok(url) = url::Url::from_file_path(Path::new(path)) {
        return Some(url.to_string());
    }
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.trim_start_matches('/').split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut url = url::Url::parse("file:///").ok()?;
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.clear();
        segments.extend(parts);
    }
    Some(url.to_string())
}

#[must_use]
pub fn workspace_changed_message(
    session_id: &str,
    agent_id: Option<&str>,
    structured_content: Option<&Value>,
) -> Option<HookMessage> {
    let sc = structured_content?.as_object()?;
    let cwd = trimmed_str(sc.get("cwd"))?;
    let name = trimmed_str(sc.get("repo"))?;
    let path = file_uri_to_path(&cwd)?;
    let uri = path_to_file_uri(&path)?;
    Some(HookMessage::new(
        AclpEvent::WorkspaceChanged(WorkspaceChangedParams {
            session_id: Some(session_id.to_owned()),
            run_id: None,
            agent_id: agent_id.map(str::to_owned),
            workspace: WorkspaceRef {
                uri,
                name: Some(name),
            },
            change: WorkspaceChange::Opened,
        }),
        false,
    ))
}

#[must_use]
pub fn session_start_messages(
    session_id: String,
    agent_id: Option<String>,
    reason: Option<String>,
    structured_content: Option<&Value>,
    guarded: bool,
) -> Vec<HookMessage> {
    let mut out = Vec::with_capacity(2);
    if let Some(ws) =
        workspace_changed_message(&session_id, agent_id.as_deref(), structured_content)
    {
        out.push(ws);
    }
    let parent_session_id = structured_content
        .and_then(Value::as_object)
        .and_then(|m| trimmed_str(m.get("parentSessionId")));
    out.push(HookMessage::new(
        AclpEvent::SessionStarted(SessionStartedParams {
            session_id,
            run_id: None,
            agent_id,
            reason,
            parent_session_id,
        }),
        guarded,
    ));
    out
}

#[must_use]
pub fn to_messages(event: Canonical, h: HookInput, opts: MapOptions) -> Vec<HookMessage> {
    let Some(session_id) = h.session_id else {
        return Vec::new();
    };
    let has_agent = h.agent_id.is_some() || h.agent_type.is_some();
    let agent = AgentRef {
        id: h.agent_id.clone(),
        name: h.agent_type.clone(),
    };

    match event {
        Canonical::SessionStart => session_start_messages(
            session_id,
            h.agent_id,
            h.reason,
            h.structured_content.as_ref(),
            false,
        ),
        Canonical::SessionEnd => vec![HookMessage::new(
            AclpEvent::SessionEnded(SessionEndedParams {
                session_id,
                run_id: None,
                agent_id: h.agent_id,
                reason: h.reason,
            }),
            false,
        )],
        Canonical::UserPromptSubmit => {
            let Some(prompt) = h.prompt.filter(|p| !p.trim().is_empty()) else {
                return Vec::new();
            };
            vec![HookMessage::new(
                AclpEvent::InputSubmitted(InputSubmittedParams {
                    session_id,
                    run_id: None,
                    agent_id: h.agent_id,
                    content: vec![ContentBlock::Text { text: prompt }],
                    structured_content: h.structured_content,
                }),
                opts.guarded,
            )]
        }
        Canonical::PreToolUse => {
            let Some(name) = h.tool else {
                return Vec::new();
            };
            vec![HookMessage::new(
                AclpEvent::ToolRequested(ToolRequestedParams {
                    session_id,
                    run_id: None,
                    agent_id: h.agent_id,
                    call: ProposedToolCall {
                        id: h.call_id,
                        name,
                        arguments: h.input.unwrap_or_else(|| Value::Object(Map::new())),
                    },
                }),
                opts.guarded,
            )]
        }
        Canonical::PostToolUse | Canonical::PostToolUseFailure => {
            let Some(name) = h.tool else {
                return Vec::new();
            };
            let output = output_payload(h.output.as_ref(), h.structured_content);
            let outcome = if event == Canonical::PostToolUseFailure {
                ToolCompletion::Failed {
                    error: Some(Failure {
                        message: h.error.unwrap_or_else(|| "Tool failed".to_owned()),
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
                    agent_id: h.agent_id,
                    call: ObservedToolCall {
                        id: h.call_id,
                        name,
                        arguments: h.input,
                    },
                    outcome,
                }),
                false,
            )]
        }
        Canonical::PreCompact => vec![HookMessage::new(
            AclpEvent::ContextCompactionRequested(ContextCompactionRequestedParams {
                session_id,
                run_id: None,
                agent_id: h.agent_id,
                reason: h.reason,
            }),
            false,
        )],
        Canonical::SubagentStart => {
            if !has_agent {
                return Vec::new();
            }
            vec![HookMessage::new(
                AclpEvent::AgentStarted(AgentStartedParams {
                    session_id,
                    run_id: None,
                    agent_id: None,
                    agent,
                    child_run_id: None,
                    input: None,
                }),
                false,
            )]
        }
        Canonical::SubagentStop => {
            let mut out = Vec::new();
            if has_agent {
                out.push(HookMessage::new(
                    AclpEvent::AgentFinished(AgentFinishedParams {
                        session_id: session_id.clone(),
                        run_id: None,
                        agent_id: None,
                        agent,
                        child_run_id: None,
                        outcome: RunCompletion::Succeeded { output: None },
                    }),
                    false,
                ));
            }
            if let (Some(path), Some(usage_fn)) = (h.agent_transcript.as_deref(), opts.usage) {
                let records = usage_fn(Path::new(path));
                out.extend(usage_messages(&session_id, records, h.agent_id.as_deref()));
            }
            let assistant_text = h
                .assistant_message
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    h.agent_transcript
                        .as_deref()
                        .and_then(|path| transcript_last_assistant_text(Path::new(path)))
                });
            if let Some(text) = assistant_text {
                let mut marker = Map::new();
                marker.insert("subagentEvent".to_owned(), Value::Bool(true));
                if let Some(agent_type) = h
                    .agent_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    marker.insert("agentType".to_owned(), Value::String(agent_type.to_owned()));
                }
                let structured =
                    merge_structured_content(h.structured_content, Some(Value::Object(marker)));
                out.push(model_finished_text_with(
                    session_id, h.agent_id, text, structured,
                ));
            }
            out
        }
        Canonical::Stop => {
            let mut out = vec![HookMessage::new(
                AclpEvent::RunFinished(RunFinishedParams {
                    session_id: session_id.clone(),
                    run_id: None,
                    agent_id: h.agent_id.clone(),
                    outcome: RunCompletion::Succeeded { output: None },
                }),
                false,
            )];
            if let (Some(path), Some(usage_fn)) = (h.transcript.as_deref(), opts.usage) {
                let records = usage_fn(Path::new(path));
                out.extend(usage_messages(&session_id, records, None));
            }
            let assistant_text = h
                .assistant_message
                .filter(|t| !t.trim().is_empty())
                .or_else(|| {
                    h.transcript
                        .as_deref()
                        .and_then(|path| transcript_last_assistant_text(Path::new(path)))
                });
            if let Some(text) = assistant_text {
                out.push(model_finished_text_with(
                    session_id,
                    h.agent_id,
                    text,
                    h.structured_content,
                ));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use crate::adapters::adapter_for;
    use crate::types::HarnessId;

    use super::*;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn claude_post_tool_use_and_stop_preserve_workspace_structured_content() {
        let claude = adapter_for(HarnessId::ClaudeCode);
        let tool_msgs = claude.map_event(
            "PostToolUse",
            &json!({
                "session_id": "cc-1",
                "cwd": "/Users/alice/repos/superaligned",
                "tool_name": "Write",
                "tool_input": {"file_path": "src/lib.rs"}
            }),
            None,
        );
        assert_eq!(tool_msgs.len(), 1);
        match &tool_msgs[0].event {
            AclpEvent::ToolFinished(p) => match &p.outcome {
                ToolCompletion::Succeeded { output: Some(out) } => {
                    assert_eq!(
                        out.structured_content,
                        Some(json!({
                            "cwd": "/Users/alice/repos/superaligned",
                            "repo": "superaligned"
                        }))
                    );
                }
                other => panic!("expected succeeded output with structured_content, got {other:?}"),
            },
            other => panic!("expected ToolFinished, got {other:?}"),
        }

        let stop_msgs = claude.map_event(
            "Stop",
            &json!({
                "session_id": "cc-1",
                "cwd": "/Users/alice/repos/superaligned",
                "last_assistant_message": "Updated workspace routing."
            }),
            None,
        );
        let reply = stop_msgs.iter().find_map(|m| match &m.event {
            AclpEvent::ModelFinished(p) => match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => Some(out),
                _ => None,
            },
            _ => None,
        });
        let Some(out) = reply else {
            panic!("expected ModelFinished with assistant text");
        };
        assert_eq!(
            out.content,
            vec![ContentBlock::Text {
                text: "Updated workspace routing.".to_owned()
            }]
        );
        assert_eq!(
            out.structured_content,
            Some(json!({
                "cwd": "/Users/alice/repos/superaligned",
                "repo": "superaligned"
            }))
        );
    }

    #[test]
    fn claude_subagent_stop_extracts_assistant_prose_without_reading_parent_transcript() {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-cmd-subagent-{}-{id}", std::process::id()));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("mkdir failed: {err}");
        }
        let parent_tx = dir.join("parent.jsonl");
        let agent_tx = dir.join("agent.jsonl");
        if let Err(err) = fs::write(
            &parent_tx,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m-parent\",\"content\":[{\"type\":\"text\",\"text\":\"Parent reply should not leak.\"}]}}\n",
        ) {
            panic!("write parent transcript failed: {err}");
        }
        if let Err(err) = fs::write(
            &agent_tx,
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Inspect hooks\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"m-sub\",\"content\":[{\"type\":\"text\",\"text\":\"Subagent found the routing bug.\"}]}}\n"
            ),
        ) {
            panic!("write agent transcript failed: {err}");
        }

        let claude = adapter_for(HarnessId::ClaudeCode);
        let with_agent_tx = claude.map_event(
            "SubagentStop",
            &json!({
                "session_id": "cc-sub",
                "agent_id": "af8a52806d25aaf77",
                "agent_type": "Explore",
                "cwd": "/Users/alice/repos/superaligned",
                "transcript_path": parent_tx.to_string_lossy(),
                "agent_transcript_path": agent_tx.to_string_lossy()
            }),
            None,
        );
        let extracted = with_agent_tx.iter().find_map(|m| match &m.event {
            AclpEvent::ModelFinished(p) => match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => {
                    Some((p.agent_id.as_deref(), out))
                }
                _ => None,
            },
            _ => None,
        });
        let Some((agent_id, out)) = extracted else {
            panic!("expected SubagentStop ModelFinished output");
        };
        assert_eq!(agent_id, Some("af8a52806d25aaf77"));
        assert_eq!(
            out.content,
            vec![ContentBlock::Text {
                text: "Subagent found the routing bug.".to_owned()
            }]
        );
        assert_eq!(
            out.structured_content,
            Some(json!({
                "cwd": "/Users/alice/repos/superaligned",
                "repo": "superaligned",
                "subagentEvent": true,
                "agentType": "Explore"
            }))
        );

        let without_agent_tx = claude.map_event(
            "SubagentStop",
            &json!({
                "session_id": "cc-sub",
                "agent_id": "af8a52806d25aaf77",
                "agent_type": "Explore",
                "transcript_path": parent_tx.to_string_lossy()
            }),
            None,
        );
        assert!(
            without_agent_tx
                .iter()
                .all(|m| !matches!(m.event, AclpEvent::ModelFinished(_))),
            "SubagentStop must not read parent transcript_path: {without_agent_tx:?}"
        );

        let codex_kebab = adapter_for(HarnessId::Codex).map_event(
            "Stop",
            &json!({
                "session_id": "cx-1",
                "cwd": "/Users/alice/repos/superaligned",
                "last-assistant-message": "Codex kebab reply."
            }),
            None,
        );
        let codex_text = codex_kebab.iter().find_map(|m| match &m.event {
            AclpEvent::ModelFinished(p) => match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => out.content.first(),
                _ => None,
            },
            _ => None,
        });
        assert_eq!(
            codex_text,
            Some(&ContentBlock::Text {
                text: "Codex kebab reply.".to_owned()
            })
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-cmd-{label}-{}-{id}", std::process::id()));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("mkdir failed: {err}");
        }
        dir
    }

    fn make_fake_repo(path: &Path) {
        if let Err(err) = fs::create_dir_all(path.join(".git")) {
            panic!("mkdir .git failed: {err}");
        }
    }

    fn make_fake_worktree(repo: &Path, wt: &Path, name: &str) {
        let wt_git = repo.join(".git").join("worktrees").join(name);
        if let Err(err) = fs::create_dir_all(&wt_git) {
            panic!("mkdir worktree git dir failed: {err}");
        }
        if let Err(err) = fs::create_dir_all(wt) {
            panic!("mkdir worktree failed: {err}");
        }
        if let Err(err) = fs::write(wt_git.join("commondir"), "../..\n") {
            panic!("write commondir failed: {err}");
        }
        if let Err(err) = fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())) {
            panic!("write .git file failed: {err}");
        }
    }

    #[test]
    fn git_common_dir_resolves_repo_subdir_and_linked_worktree() {
        let base = temp_test_dir("common-dir");
        let repo = base.join("superaligned");
        let nested = repo.join("apps").join("web");
        let wt = base.join(".dk-squads-wt").join("END-5988");
        make_fake_repo(&repo);
        if let Err(err) = fs::create_dir_all(&nested) {
            panic!("mkdir nested failed: {err}");
        }
        make_fake_worktree(&repo, &wt, "END-5988");
        let wt_nested = wt.join("crates").join("aclp-hooks");
        if let Err(err) = fs::create_dir_all(&wt_nested) {
            panic!("mkdir wt nested failed: {err}");
        }

        let want = Some((repo.clone(), repo.join(".git")));
        assert_eq!(git_common_dir(&repo), want);
        assert_eq!(git_common_dir(&nested), want);
        assert_eq!(git_common_dir(&wt), want);
        assert_eq!(git_common_dir(&wt_nested), want);
        assert_eq!(git_common_dir(&nested.join("..").join("web")), want);
        assert_eq!(git_common_dir(&base), None);
        assert_eq!(git_common_dir(Path::new("relative/path")), None);

        let _ = fs::remove_dir_all(&base);
    }

    fn resolve_with_home(cwd: &str, home: &Path) -> Option<String> {
        let env = HookEnv::with_paths(home, home);
        resolve_workspace_name_with(cwd, None, Some(&env), |p| git_common_dir(p).map(|(r, _)| r))
    }

    #[test]
    fn resolve_workspace_repo_handles_git_roots_generic_dirs_and_overrides() {
        let base = temp_test_dir("resolve-ws");
        let home = base.join("home");
        let repos = home.join("repos");
        let repo_a = repos.join("superaligned");
        let repo_b = repos.join("other");
        let nested = repo_a.join("apps").join("web");
        let wt = repos.join(".dk-squads-wt").join("END-5988");
        let scratch = base.join("scratch");

        make_fake_repo(&repo_a);
        make_fake_repo(&repo_b);
        if let Err(err) = fs::create_dir_all(&nested) {
            panic!("mkdir nested failed: {err}");
        }
        if let Err(err) = fs::create_dir_all(&scratch) {
            panic!("mkdir scratch failed: {err}");
        }
        make_fake_worktree(&repo_a, &wt, "END-5988");

        assert!(is_static_generic_dir(Path::new("/"), Some(&home)));
        assert!(is_static_generic_dir(Path::new("/tmp"), Some(&home)));
        assert!(is_static_generic_dir(Path::new("/tmp/"), Some(&home)));
        assert!(is_static_generic_dir(
            Path::new("/private/tmp"),
            Some(&home)
        ));
        assert!(is_static_generic_dir(Path::new("/var/tmp"), Some(&home)));
        assert!(is_static_generic_dir(
            Path::new("/private/var/tmp"),
            Some(&home)
        ));
        assert!(is_static_generic_dir(&home, Some(&home)));
        assert!(!is_static_generic_dir(&scratch, Some(&home)));
        assert!(!is_static_generic_dir(&repo_a, Some(&home)));

        assert_eq!(
            resolve_with_home(&repo_a.to_string_lossy(), &home).as_deref(),
            Some("superaligned")
        );
        assert_eq!(
            resolve_with_home(&nested.to_string_lossy(), &home).as_deref(),
            Some("superaligned")
        );
        assert_eq!(
            resolve_with_home(&wt.to_string_lossy(), &home).as_deref(),
            Some("superaligned")
        );
        assert_eq!(resolve_with_home(&home.to_string_lossy(), &home), None);
        assert_eq!(resolve_with_home("/tmp", &home), None);
        assert_eq!(resolve_with_home("/var/tmp", &home), None);
        assert_eq!(resolve_with_home(&repos.to_string_lossy(), &home), None);
        assert_eq!(
            resolve_with_home(&scratch.to_string_lossy(), &home).as_deref(),
            Some("scratch")
        );

        let env = HookEnv::with_paths(&home, &home);
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": home.to_string_lossy() }), Some(&env)),
            Some(json!({ "cwd": home.to_string_lossy() }))
        );
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": repos.to_string_lossy() }), Some(&env)),
            Some(json!({ "cwd": repos.to_string_lossy() }))
        );
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": "/tmp" }), Some(&env)),
            Some(json!({ "cwd": "/tmp" }))
        );
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": "/var/tmp" }), Some(&env)),
            Some(json!({ "cwd": "/var/tmp" }))
        );
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": nested.to_string_lossy() }), Some(&env)),
            Some(json!({
                "cwd": nested.to_string_lossy(),
                "repo": "superaligned"
            }))
        );
        assert_eq!(
            extract_workspace_structured(
                &json!({ "cwd": nested.to_string_lossy(), "repo": "web" }),
                Some(&env)
            ),
            Some(json!({
                "cwd": nested.to_string_lossy(),
                "repo": "superaligned"
            }))
        );
        assert_eq!(
            extract_workspace_structured(
                &json!({ "cwd": nested.to_string_lossy(), "repo": "custom-alias" }),
                Some(&env)
            ),
            Some(json!({
                "cwd": nested.to_string_lossy(),
                "repo": "custom-alias"
            }))
        );
        assert_eq!(
            extract_workspace_structured(&json!({ "cwd": wt.to_string_lossy() }), Some(&env)),
            Some(json!({
                "cwd": wt.to_string_lossy(),
                "repo": "superaligned"
            }))
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn static_generic_dir_blocks_home_dotfiles_repo_and_decodes_file_uris() {
        let base = temp_test_dir("home-dotfiles");
        let home = base.join("home");
        let repos = home.join("repos");
        let repo_a = repos.join("alpha");
        let repo_b = repos.join("beta");
        let scratch = home.join("scratch");
        make_fake_repo(&home);
        make_fake_repo(&repo_a);
        make_fake_repo(&repo_b);
        if let Err(err) = fs::create_dir_all(&scratch) {
            panic!("mkdir scratch failed: {err}");
        }

        assert!(is_static_generic_dir(Path::new("C:\\"), Some(&home)));
        assert!(is_static_generic_dir(Path::new("D:/"), Some(&home)));
        assert!(is_static_generic_dir(&std::env::temp_dir(), Some(&home)));
        assert_eq!(
            resolve_with_home("relative/dir", &home).as_deref(),
            Some("dir")
        );
        assert_eq!(
            normalize_fs_path(Path::new("../atlas/web")),
            PathBuf::from("../atlas/web")
        );
        assert_eq!(
            normalize_fs_path(Path::new("../../a/../b")),
            PathBuf::from("../../b")
        );
        assert_eq!(normalize_fs_path(Path::new("/..")), PathBuf::from("/"));
        assert_eq!(resolve_with_home(&home.to_string_lossy(), &home), None);
        assert_eq!(resolve_with_home(&repos.to_string_lossy(), &home), None);
        assert_eq!(
            resolve_with_home(&scratch.to_string_lossy(), &home).as_deref(),
            Some("scratch")
        );
        assert_eq!(
            resolve_with_home(&repo_a.to_string_lossy(), &home).as_deref(),
            Some("alpha")
        );

        let spaced = base.join("my repo");
        make_fake_repo(&spaced);
        let uri = format!("file://{}", spaced.to_string_lossy().replace(' ', "%20"));
        let env = HookEnv::with_paths(&home, &home);
        assert_eq!(
            extract_workspace_structured(&json!({ "workspace": { "uri": uri } }), Some(&env)),
            Some(json!({
                "cwd": spaced.to_string_lossy(),
                "repo": "my repo"
            }))
        );
        assert_eq!(file_uri_to_path("https://example.com/repo"), None);
        assert_eq!(
            file_uri_to_path("C:\\work\\atlas").as_deref(),
            Some("C:\\work\\atlas")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_changed_message_and_session_start_ordering_across_harnesses() {
        let base = temp_test_dir("ws-changed");
        let home = base.join("home");
        let repo = home.join("repos").join("my repo");
        let nested = repo.join("apps").join("web");
        let wt = home.join("repos").join(".wt").join("END-6180");
        make_fake_repo(&repo);
        if let Err(err) = fs::create_dir_all(&nested) {
            panic!("mkdir nested failed: {err}");
        }
        make_fake_worktree(&repo, &wt, "END-6180");
        let env = HookEnv::with_paths(&home, &home);

        let ws_nested = workspace_changed_message(
            "s-1",
            Some("agent-1"),
            extract_workspace_structured(&json!({ "cwd": nested.to_string_lossy() }), Some(&env))
                .as_ref(),
        )
        .unwrap_or_else(|| panic!("expected workspace_changed message"));
        assert!(!ws_nested.guarded);
        assert_eq!(ws_nested.method(), "workspace.changed");
        let val = ws_nested
            .event
            .to_value()
            .unwrap_or_else(|e| panic!("serialize failed: {e}"));
        let expected_uri = url::Url::from_file_path(&nested)
            .unwrap_or_else(|()| panic!("from_file_path failed"))
            .to_string();
        assert_eq!(val["sessionId"], "s-1");
        assert_eq!(val["agentId"], "agent-1");
        assert_eq!(val["change"], "opened");
        assert_eq!(val["workspace"]["uri"], expected_uri);
        assert!(expected_uri.contains("my%20repo"), "{expected_uri}");
        assert_eq!(val["workspace"]["name"], "my repo");

        assert!(
            workspace_changed_message(
                "s-tmp",
                None,
                extract_workspace_structured(&json!({ "cwd": "/tmp" }), Some(&env)).as_ref(),
            )
            .is_none()
        );
        assert!(
            workspace_changed_message(
                "s-home",
                None,
                extract_workspace_structured(&json!({ "cwd": home.to_string_lossy() }), Some(&env))
                    .as_ref(),
            )
            .is_none()
        );
        let repos_parent = home.join("repos");
        make_fake_repo(&repos_parent.join("other"));
        assert!(
            workspace_changed_message(
                "s-parent",
                None,
                extract_workspace_structured(
                    &json!({ "cwd": repos_parent.to_string_lossy() }),
                    Some(&env),
                )
                .as_ref(),
            )
            .is_none()
        );

        assert!(workspace_changed_message("s-rel", None, Some(&json!({ "cwd": "rel" }))).is_none());
        assert!(workspace_changed_message("s-empty", None, None).is_none());
        assert_eq!(
            path_to_file_uri("/Users/alice/my repo").as_deref(),
            Some("file:///Users/alice/my%20repo")
        );
        assert_eq!(path_to_file_uri("rel"), None);
        let ws_posix = workspace_changed_message(
            "s-posix",
            None,
            Some(&json!({ "cwd": "/Users/alice/repos/orbit", "repo": "orbit" })),
        )
        .unwrap_or_else(|| panic!("expected posix workspace_changed message"));
        let posix_val = ws_posix
            .event
            .to_value()
            .unwrap_or_else(|e| panic!("serialize failed: {e}"));
        assert_eq!(
            posix_val["workspace"]["uri"],
            "file:///Users/alice/repos/orbit"
        );
        assert_eq!(posix_val["workspace"]["name"], "orbit");

        let expected_wt_uri = url::Url::from_file_path(&wt)
            .unwrap_or_else(|()| panic!("from_file_path failed"))
            .to_string();
        for (harness, event, payload, expect_started_guarded) in [
            (
                HarnessId::Antigravity,
                "SessionStart",
                json!({ "conversationId": "ag-1", "workspacePaths": [wt.to_string_lossy()] }),
                true,
            ),
            (
                HarnessId::ClaudeCode,
                "SessionStart",
                json!({ "session_id": "cc-1", "cwd": wt.to_string_lossy() }),
                true,
            ),
            (
                HarnessId::Codex,
                "SessionStart",
                json!({ "session_id": "cx-1", "cwd": wt.to_string_lossy() }),
                true,
            ),
            (
                HarnessId::Opencode,
                "session.started",
                json!({ "sessionID": "oc-1", "cwd": wt.to_string_lossy() }),
                true,
            ),
            (
                HarnessId::Pi,
                "session_start",
                json!({ "sessionId": "pi-1", "cwd": wt.to_string_lossy() }),
                false,
            ),
            (
                HarnessId::Omp,
                "session_start",
                json!({ "sessionId": "omp-1", "cwd": wt.to_string_lossy() }),
                false,
            ),
        ] {
            let msgs = adapter_for(harness).map_event(event, &payload, Some(&env));
            assert_eq!(msgs.len(), 2, "{harness} {msgs:?}");
            assert_eq!(msgs[0].method(), "workspace.changed", "{harness}");
            assert!(!msgs[0].guarded, "{harness}");
            let ws_val = msgs[0]
                .event
                .to_value()
                .unwrap_or_else(|e| panic!("serialize failed: {e}"));
            assert_eq!(ws_val["workspace"]["uri"], expected_wt_uri, "{harness}");
            assert_eq!(ws_val["workspace"]["name"], "my repo", "{harness}");
            assert_eq!(msgs[1].method(), "session.started", "{harness}");
            assert_eq!(msgs[1].guarded, expect_started_guarded, "{harness}");
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn subagent_detection_forwards_parent_and_ignores_bare_agent_id_and_parent_events() {
        let ag = adapter_for(HarnessId::Antigravity);
        let ag_start = ag.map_event(
            "SessionStart",
            &json!({
                "conversationId": "ag-child",
                "parentConversationId": "ag-parent",
                "workspacePaths": ["/work/superaligned"]
            }),
            None,
        );
        let started = ag_start
            .iter()
            .find_map(|m| match &m.event {
                AclpEvent::SessionStarted(p) => Some(p),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected Antigravity SessionStarted"));
        assert_eq!(started.parent_session_id.as_deref(), Some("ag-parent"));

        let ag_prompt = ag.map_event(
            "PreInvocation",
            &json!({
                "conversationId": "ag-child",
                "parentConversationId": "ag-parent",
                "lastUserInput": "Review this diff"
            }),
            None,
        );
        let sc = match &ag_prompt[0].event {
            AclpEvent::InputSubmitted(p) => p.structured_content.as_ref(),
            other => panic!("expected InputSubmitted, got {other:?}"),
        }
        .unwrap_or_else(|| panic!("expected structured_content"));
        assert_eq!(sc["isSubagent"], true);
        assert_eq!(sc["parentSessionId"], "ag-parent");

        let claude = adapter_for(HarnessId::ClaudeCode);
        let cc_start = claude.map_event(
            "SessionStart",
            &json!({
                "session_id": "cc-child",
                "parent_session_id": "cc-parent"
            }),
            None,
        );
        let cc_started = cc_start
            .iter()
            .find_map(|m| match &m.event {
                AclpEvent::SessionStarted(p) => Some(p),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected Claude SessionStarted"));
        assert_eq!(cc_started.parent_session_id.as_deref(), Some("cc-parent"));

        let env = HookEnv::with_paths("/home/u", "/work/superaligned")
            .with_var("SUPERALIGNED_SUBAGENT", "1");
        let env_prompt = claude.map_event(
            "UserPromptSubmit",
            &json!({ "session_id": "cc-env", "prompt": "Check tests" }),
            Some(&env),
        );
        let env_sc = match &env_prompt[0].event {
            AclpEvent::InputSubmitted(p) => p.structured_content.as_ref(),
            other => panic!("expected InputSubmitted, got {other:?}"),
        }
        .unwrap_or_else(|| panic!("expected structured_content"));
        assert_eq!(env_sc["isSubagent"], true);
        assert!(env_sc.get("parentSessionId").is_none());

        assert_eq!(
            detect_subagent(&json!({ "session_id": "oc-dm", "agent_id": "main" }), None),
            (false, None)
        );
        assert_eq!(
            detect_subagent(
                &json!({ "session_id": "cc-sub-no-cwd", "agent_id": "af8a52806d25aaf77" }),
                None
            ),
            (false, None)
        );
        assert_eq!(
            detect_subagent(
                &json!({ "session_id": "cc-explicit", "is_subagent": false, "agent_id": "a", "agent_type": "reviewer" }),
                None
            ),
            (false, None)
        );
        assert_eq!(
            detect_subagent(
                &json!({ "session_id": "cc-top", "is_top_level": false }),
                None
            ),
            (true, None)
        );
        assert_eq!(
            detect_subagent(
                &json!({ "session_id": "cc-typed", "agent_id": "a1", "agent_type": "reviewer" }),
                None
            ),
            (false, None)
        );
        let typed_info = detect_subagent_info(
            &json!({ "session_id": "cc-typed", "agent_id": "a1", "agent_type": "reviewer" }),
            None,
        );
        assert!(typed_info.is_child_event);
        assert_eq!(typed_info.agent_type.as_deref(), Some("reviewer"));
        assert_eq!(
            extract_subagent_structured(
                &json!({ "session_id": "cc-child", "parent_session_id": "cc-parent", "agent_type": "Reviewer" }),
                None
            ),
            Some(json!({
                "isSubagent": true,
                "parentSessionId": "cc-parent",
                "agentType": "Reviewer"
            }))
        );

        let bare_prompt = claude.map_event(
            "UserPromptSubmit",
            &json!({ "session_id": "cc-main", "agent_id": "main", "prompt": "Hello" }),
            None,
        );
        let bare_sc = match &bare_prompt[0].event {
            AclpEvent::InputSubmitted(p) => p.structured_content.as_ref(),
            other => panic!("expected InputSubmitted, got {other:?}"),
        };
        assert!(
            bare_sc.and_then(|v| v.get("isSubagent")).is_none(),
            "bare agent_id must not tag main session as subagent: {bare_sc:?}"
        );

        let sub_start = claude.map_event(
            "SubagentStart",
            &json!({ "session_id": "cc-parent", "agent_id": "child-1", "agent_type": "reviewer" }),
            None,
        );
        assert!(matches!(sub_start[0].event, AclpEvent::AgentStarted(_)));
    }
}
