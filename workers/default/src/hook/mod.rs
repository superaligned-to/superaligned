use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aclp::events::{
    AgentStartedParams, ContentBlock, ContextCompactionRequestedParams, InputSubmittedParams,
    ModelCompletion, ModelFinishedParams, SessionEndedParams, SessionStartedParams, ToolCompletion,
    ToolFinishedParams, ToolRequestedParams, WorkspaceChange, WorkspaceChangedParams,
};
use aclp::{CallContext, CallbackError, Callbacks, Discovery, ResultSchema, Server, ServerOptions};
use aclp_hooks::cloud::Bearer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superaligned::aclp::{DEFAULT_MAX_BYTES, context_result_schema, prompt_text};
use superaligned::graphs::{ApplyBatch, BatchOp, GraphNodeRecord};
use superaligned::{Client, ErrorKind, Recall};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

use crate::buffer::{Buffer, Turn};
use crate::config::{CuratorConfig, GraphRouter};
use crate::curator::{
    Curator, CuratorScope, CuratorTrigger, CuratorTriggerKind, DrainBudget, estimate_tokens,
};
use crate::injection::{DropReason, Injection, ItemKind, pack_tracked};
use crate::space::admits;

pub(crate) mod http_hooks;
mod replaced;
mod rules;
mod session;
pub mod usage;

pub(crate) use rules::admits_constraint_workspace;
use session::{SessionScope, Sessions, Workspace};
pub(crate) use session::{admits_role_for, admits_task_scope};

pub use http_hooks::MAX_HOOK_BODY_BYTES;
pub use superaligned::aclp::{ContextItem, ContextReply};

pub const MAX_BYTES: usize = DEFAULT_MAX_BYTES;
const PROMPT_RECALL_TIMEOUT: Duration = Duration::from_secs(12);
const TOOL_RECALL_TIMEOUT: Duration = Duration::from_secs(3);
const TOOL_FAILURE_RECALL_TIMEOUT: Duration = Duration::from_secs(2);
const RECALL_FAILURES_KEPT: Duration = Duration::from_secs(24 * 60 * 60);
const EMBEDDINGS_DEGRADED_WARNING: &str = "embeddings backend slow or unreachable; recall is keyword-only (BM25); run `superaligned status`";

const MUTATING: &[&str] = &[
    "write",
    "edit",
    "multiedit",
    "bash",
    "apply_patch",
    "exec_command",
    "patch",
    "shell",
    "exec",
    "process",
    "message",
    "browser",
    "memory_write",
    "memory_set",
    "canvas",
    "cron",
    "nodes",
    "gateway",
    "sessions_send",
    "sessions_spawn",
    "run_shell_command",
    "write_file",
    "replace",
    "run_command",
    "write_code",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
    "send_command_input",
    "execute_command",
    "replace_in_file",
    "run_commands",
    "apply_diff",
    "insert_content",
    "search_and_replace",
    "fs_write",
    "execute_bash",
    "str_replace",
    "str_replace_editor",
    "file_editor",
    "terminal",
    "execute_ipython_cell",
    "execute_code",
    "create_new_file",
    "edit_existing_file",
    "single_find_and_replace",
    "multi_edit",
    "run_terminal_command",
    "run_terminal_cmd",
    "str-replace-editor",
    "save-file",
    "remove-files",
    "launch-process",
    "write-process",
    "notebookedit",
    "strreplace",
    "delete",
    "delete_file",
    "edit_file",
    "create_file",
    "create",
    "execute",
    "applypatch",
    "shell_command",
    "local_shell",
    "write_stdin",
    "replace_string_in_file",
    "insert_edit_into_file",
    "run_in_terminal",
    "powershell",
    "developer__text_editor",
    "developer__shell",
    "text_editor",
];

const SUMMARY_KEYS: &[&str] = &[
    "file_path",
    "filePath",
    "path",
    "command",
    "description",
    "pattern",
    "action",
    "url",
    "channel",
    "cmd",
    "command_line",
    "CommandLine",
    "TargetFile",
    "filepath",
    "file_paths",
];

const SHELL_TOOLS: &[&str] = &[
    "bash",
    "exec_command",
    "shell",
    "exec",
    "run_shell_command",
    "run_command",
    "execute_command",
    "run_commands",
    "execute_bash",
    "terminal",
    "run_terminal_command",
    "run_terminal_cmd",
    "launch-process",
    "execute",
    "shell_command",
    "local_shell",
    "run_in_terminal",
    "powershell",
    "developer__shell",
];

const COMMAND_KEYS: &[&str] = &["command", "cmd", "command_line", "CommandLine"];
const CONSTRAINT_CATEGORIES: &[&str] = &["principle", "preference", "correction", "gotcha"];
const SESSION_INDEX_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);
const USER_LEVEL_CATEGORIES: &[&str] = &["principle", "preference", "correction", "decision"];
const CALL_TERM_KEYS: &[&str] = &[
    "command",
    "cmd",
    "command_line",
    "CommandLine",
    "file_path",
    "filePath",
    "path",
    "TargetFile",
    "filepath",
    "url",
    "channel",
];
fn workspace_admits_name(item_ws: Option<&str>, active_ws: Option<&str>) -> bool {
    let pb_ws = item_ws.map(str::trim).filter(|s| !s.is_empty());
    match (pb_ws, active_ws.map(str::trim).filter(|s| !s.is_empty())) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(item), Some(active)) => item.eq_ignore_ascii_case(active),
    }
}

fn playbook_admits_workspace(pb: &Value, workspace: Option<&str>) -> bool {
    workspace_admits_name(pb.get("workspace").and_then(Value::as_str), workspace)
}

fn rendered_playbook_workspace(context: &str) -> Option<&str> {
    let header = context.lines().next()?.trim();
    let inner = header.strip_prefix('[')?.strip_suffix(']')?;
    inner.split(" | ").find_map(|part| {
        part.trim()
            .strip_prefix("workspace:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}

fn is_superaligned_server(server: &str) -> bool {
    server.contains("superaligned") || server.contains("memory")
}

fn canonical_mcp_tool(tool: &str) -> Option<&'static str> {
    match tool {
        "list" => Some("list"),
        "get" => Some("get"),
        "playbook_report" => Some("playbook_report"),
        _ => None,
    }
}

fn unwrap_superaligned_mcp_call<'a>(
    name: &'a str,
    args: Option<&'a Value>,
) -> Option<(&'static str, &'a Value)> {
    let lower = name.trim().to_ascii_lowercase();
    if let Some(canonical) = canonical_mcp_tool(lower.as_str()) {
        return Some((canonical, args?));
    }
    if lower == "call_mcp_tool" {
        let obj = args?.as_object()?;
        let server = obj
            .get("ServerName")
            .or_else(|| obj.get("server_name"))
            .or_else(|| obj.get("serverName"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        if let Some(s) = server.as_deref()
            && !s.is_empty()
            && !is_superaligned_server(s)
        {
            return None;
        }
        let tool = obj
            .get("ToolName")
            .or_else(|| obj.get("tool_name"))
            .or_else(|| obj.get("toolName"))
            .and_then(Value::as_str)?
            .trim()
            .to_ascii_lowercase();
        let inner = obj.get("Arguments").or_else(|| obj.get("arguments"))?;
        return Some((canonical_mcp_tool(&tool)?, inner));
    }
    if let Some(rest) = lower.strip_prefix("mcp__")
        && let Some((server, tool)) = rest.rsplit_once("__")
        && is_superaligned_server(server)
    {
        return Some((canonical_mcp_tool(tool)?, args?));
    }
    None
}

fn mcp_output_json_values(output: Option<&aclp::events::Payload>) -> Vec<Value> {
    let Some(output) = output else {
        return Vec::new();
    };
    let mut values = Vec::new();
    if let Some(sc) = &output.structured_content {
        values.push(sc.clone());
    }
    for block in &output.content {
        if let ContentBlock::Text { text } = block
            && let Ok(parsed) = serde_json::from_str::<Value>(text)
        {
            values.push(parsed);
        }
    }
    values
}

fn output_is_playbook_node(output: Option<&aclp::events::Payload>) -> bool {
    mcp_output_json_values(output).iter().any(|val| {
        val.get("type")
            .or_else(|| val.get("nodeType"))
            .and_then(Value::as_str)
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("playbook"))
    })
}

fn output_listed_playbook_ids(output: Option<&aclp::events::Payload>) -> Vec<String> {
    let mut ids = Vec::new();
    for val in mcp_output_json_values(output) {
        if let Some(items) = val.get("playbooks").and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ids.push(id.to_owned());
                }
            }
        }
    }
    ids
}

fn format_playbook_nudge(ids: &[String]) -> String {
    if ids.len() == 1 {
        format!(
            "<superaligned-playbook-nudge>Playbook `{}` was delivered/fetched earlier in this session with no `playbook_report` yet. If you finished or hit a snag with it, call `playbook_report` once with its outcome.</superaligned-playbook-nudge>",
            ids[0]
        )
    } else {
        let joined = ids
            .iter()
            .map(|id| format!("`{id}`"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "<superaligned-playbook-nudge>Playbooks {joined} were delivered/fetched earlier in this session with no `playbook_report` yet. If you finished or hit a snag with any of them, call `playbook_report` once with the outcome.</superaligned-playbook-nudge>"
        )
    }
}

const BELOW_RELEVANCE: &str = "below_relevance_threshold";
const MAX_COMMAND_SUMMARY_CHARS: usize = 200;
const MAX_COMMAND_TERM_CHARS: usize = 60;
const MAX_SEGMENT_TERMS: usize = 8;
const MIN_SHARED_TERMS: usize = 2;
const MAX_COMMAND_ITEMS: usize = 2;
const MAX_ARG_SUMMARY_CHARS: usize = 300;
const MAX_ERROR_SUMMARY_CHARS: usize = 300;

const SYNTHETIC_XML_TAGS: &[&str] = &[
    "<task-notification",
    "<cross-session-message",
    "<system-reminder",
    "<command-name",
    "<command-message",
    "<command-args",
];

const SYNTHETIC_XML_PREFIXES: &[&str] = &["<local-command-"];

const ACK_WORDS: &[&str] = &[
    "ack", "ahead", "alright", "awesome", "carry", "continue", "cool", "copy", "ditto", "done",
    "fine", "go", "going", "good", "got", "great", "it", "k", "keep", "kk", "lgtm", "next", "nice",
    "now", "ok", "okay", "on", "perfect", "please", "pls", "proceed", "right", "roger", "same",
    "sounds", "sure", "thank", "thanks", "thx", "ty", "tysm", "ya", "yea", "yeah", "yep", "yes",
    "you", "yup",
];

#[derive(Clone, Debug)]
pub struct ServeMeta {
    pub provider: String,
    pub model: Option<String>,
    pub default_graph: String,
    pub server_url: String,
    pub token: Bearer,
    pub aclp_token: Option<String>,
    pub allow_dm_in_groups: bool,
    pub capture_subagents: bool,
    pub capture_tools: Vec<String>,
    pub inject_max_items: usize,
    pub inject_max_tokens: usize,
    pub inject_min_score: f64,
    pub inject_playbook_max_tokens: usize,
    pub mid_turn_injection: bool,
    pub session_dedup: bool,
    pub session_dedup_turns: u64,
    pub pretool_max_injections: usize,
    pub session_instructions: bool,
    pub session_rules: bool,
    pub strict_workspace: bool,
    pub include_playbooks: bool,
    pub playbook_index: bool,
    pub min_relevance: Option<f64>,
    pub holdout_rate: f64,
    pub usefulness_signal: bool,
    pub curator: CuratorConfig,
    pub learning: crate::config::LearningConfig,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGuardReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<ContextItem>,
}

pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    context_result_schema().map_err(|e| e.to_string())
}

pub fn tool_guard_schema() -> Result<ResultSchema<ToolGuardReply>, String> {
    ResultSchema::new(json!({
        "type": "object",
        "properties": {
            "decision": { "type": "string", "enum": ["allow", "deny"] },
            "reason": { "type": "string" },
            "context": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "content": { "type": "string" }
                    },
                    "required": ["content"],
                    "additionalProperties": false
                }
            }
        },
        "additionalProperties": false
    }))
    .map_err(|e| e.to_string())
}

#[must_use]
pub fn is_mutating(name: &str) -> bool {
    let trimmed = name.trim();
    MUTATING.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
}

fn wants_constraints(name: &str, args: Option<&Value>) -> bool {
    if !is_mutating(name) {
        return false;
    }
    if !is_shell_tool(name) {
        return true;
    }
    COMMAND_KEYS
        .iter()
        .filter_map(|k| arg(args, k))
        .any(|cmd| !is_read_only_shell_command(cmd))
}

fn short_path(word: &str) -> String {
    let bare = word.trim_matches(|c| matches!(c, '"' | '\'' | '`'));
    if !bare.starts_with(['/', '~']) {
        return word.to_owned();
    }
    let parts: Vec<&str> = bare.split('/').filter(|p| !p.is_empty()).collect();
    parts[parts.len().saturating_sub(2)..].join("/")
}

fn call_terms(args: Option<&Value>) -> String {
    let mut vals: Vec<String> = CALL_TERM_KEYS
        .iter()
        .filter_map(|&k| arg(args, k).map(|v| format_summary_value(k, v)))
        .collect();
    vals.extend(
        args.and_then(|a| a.get("file_paths"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(32)
            .filter_map(Value::as_str)
            .map(crate::scrub::scrub_text),
    );
    vals.iter()
        .flat_map(|v| v.split_whitespace())
        .map(short_path)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Prompt,
    Rules,
    Command,
    Failure,
}

const CURL_SENDS: &[&str] = &[
    "-X",
    "-d",
    "-F",
    "-T",
    "--request",
    "--data",
    "--json",
    "--form",
    "--upload-file",
];

const SHELL_LEADS: &[&str] = &[
    "do", "then", "else", "elif", "if", "while", "until", "!", "{", "sudo", "nohup", "env",
];

const SILENT_COMMANDS: &[&str] = &[
    "for", "case", "done", "fi", "esac", "}", "in", "export", "unset", "set", "source", ".",
    "local", "read", "break", "continue", "return", "exit", "wait", "trap", "sleep", "shift",
    "eval", "alias", "ulimit", "umask", "awk", "xargs", "column", "diff", "cmp", "comm", "python",
    "python3", "node", "bash", "sh", "zsh", "free",
];

const ACTION_VALUE_FLAGS: &[&str] = &[
    "-m",
    "--message",
    "--body",
    "-b",
    "--title",
    "-t",
    "-F",
    "--body-file",
    "--notes",
    "--description",
    "-d",
];

fn segment_action(seg: &[ShellWord]) -> Option<&'static str> {
    let (cmd, rest, _) = unwrap_segment_with_rtk(seg)?;
    let (cmd, rest) = match (cmd, rest.first().map(|w| w.text.as_str())) {
        ("npx" | "bunx", Some(c)) => (c, &rest[1..]),
        ("pnpm", Some("exec" | "dlx")) => (rest.get(1)?.text.as_str(), &rest[2..]),
        _ => (cmd, rest),
    };
    let sub = rest.first().map_or("", |w| w.text.as_str());
    let sub2 = rest.get(1).map_or("", |w| w.text.as_str());
    match cmd {
        "git" => {
            let (sub, rest) = git_subcommand(rest)?;
            match sub {
                "commit" | "merge" => Some("commit"),
                "tag"
                    if rest.iter().any(|w| {
                        matches!(
                            w.text.as_str(),
                            "-a" | "--annotate" | "-m" | "-s" | "--sign"
                        )
                    }) =>
                {
                    Some("commit")
                }
                "push" => Some("push"),
                _ => None,
            }
        }
        "gh" | "glab" => match (sub, sub2) {
            ("pr" | "mr", "create" | "edit" | "comment" | "review" | "note")
            | ("issue", "create" | "comment")
            | ("release", "create") => Some("pr"),
            _ => None,
        },
        "vercel" | "fly" | "flyctl" | "wrangler" | "cf" | "netlify" | "railway"
            if matches!(sub, "deploy" | "publish") =>
        {
            Some("deploy")
        }
        "vercel" if rest.iter().any(|w| w.text == "--prod") => Some("deploy"),
        "kubectl" if sub == "apply" => Some("deploy"),
        "helm" if matches!(sub, "install" | "upgrade") => Some("deploy"),
        "terraform" if sub == "apply" => Some("deploy"),
        "docker" if sub == "push" => Some("deploy"),
        "cargo" | "pnpm" if sub == "publish" => Some("deploy"),
        _ => None,
    }
}

fn action_terms(action: &str) -> &'static str {
    match action {
        "commit" => "commit message author trailer attribution",
        "pr" => "pull request PR title body description attribution",
        "deploy" => "deploy release publish production environment",
        _ => "",
    }
}

fn command_segments(cmd: &str) -> Option<Vec<Vec<ShellWord>>> {
    let cleaned = strip_heredoc_bodies(cmd);
    tokenize_shell_segments_with(&cleaned, true).or_else(|| {
        let cut = cleaned
            .find("$(")
            .into_iter()
            .chain(cleaned.find('`'))
            .min()?;
        tokenize_shell_segments_with(cleaned[..cut].trim_end_matches(['"', '\'']), true)
    })
}

fn is_plain_term(word: &str) -> bool {
    word.chars().count() <= MAX_COMMAND_TERM_CHARS
        && !word.contains(['$', '\n', ' '])
        && word.chars().any(char::is_alphabetic)
}

fn bare_segment(seg: &[ShellWord]) -> &[ShellWord] {
    let lead = seg
        .iter()
        .take_while(|w| is_env_assignment(w) || SHELL_LEADS.contains(&w.text.as_str()))
        .count();
    let seg = &seg[lead..];
    if seg.first().is_none_or(|w| w.text != "timeout") {
        return seg;
    }
    let flags = seg[1..]
        .iter()
        .take_while(|w| w.text.starts_with('-'))
        .count();
    seg.get(flags + 2..).unwrap_or_default()
}

fn only_looks(name: &str, args: &[ShellWord]) -> bool {
    let has = |found: fn(&str) -> bool| args.iter().any(|w| found(&w.text));
    if has(|w| matches!(w, "--help" | "--version")) {
        return true;
    }
    let mut subs = args
        .iter()
        .map(|w| w.text.as_str())
        .filter(|w| !w.starts_with('-'));
    let sub = subs.next().unwrap_or_default();
    match name {
        "gh" | "glab" => matches!(
            subs.next(),
            Some("list" | "view" | "diff" | "status" | "checks" | "watch")
        ),
        "docker" | "podman" => matches!(sub, "images" | "ps" | "logs" | "stats" | "inspect"),
        "fly" | "flyctl" => matches!(sub, "logs" | "status"),
        "kubectl" => matches!(sub, "get" | "describe" | "logs"),
        "sed" => !has(|w| w.starts_with("-i") || w.starts_with("--in-place")),
        "curl" => !has(|w| CURL_SENDS.iter().any(|flag| w.starts_with(flag))),
        _ => false,
    }
}

fn meaningful_words(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && w.chars().any(char::is_alphabetic))
        .map(|w| w.to_lowercase().trim_end_matches('s').to_owned())
        .collect()
}

fn is_about_command(content: &str, terms: &HashSet<String>) -> bool {
    let shared = meaningful_words(content).intersection(terms).count();
    shared >= terms.len().clamp(1, MIN_SHARED_TERMS)
}

fn command_terms(cmd: &str) -> String {
    let segs = command_segments(cmd).unwrap_or_default();
    let mut terms: Vec<String> = Vec::new();
    for seg in &segs {
        let seg = bare_segment(seg);
        let Some((name, rest, _)) = unwrap_segment_with_rtk(seg) else {
            continue;
        };
        if SILENT_COMMANDS.contains(&name) || only_looks(name, rest) || is_always_noisy_segment(seg)
        {
            continue;
        }
        let words = std::iter::once(name).chain(rest.iter().map(|w| w.text.as_str()));
        for word in words
            .filter(|w| is_plain_term(w))
            .take(MAX_SEGMENT_TERMS)
            .map(short_path)
        {
            if !terms.contains(&word) {
                terms.push(word);
            }
        }
    }
    truncate_chars(
        &crate::scrub::scrub_text(&terms.join(" ")),
        MAX_COMMAND_SUMMARY_CHARS,
    )
}

fn call_action(args: Option<&Value>) -> Option<(&'static str, String)> {
    let cmd = COMMAND_KEYS.iter().find_map(|k| arg(args, k))?;
    let segs = command_segments(cmd)?;
    let action = segs.iter().find_map(|s| segment_action(s))?;
    let mut words = vec![action_terms(action).to_owned()];
    for seg in &segs {
        let mut skip = false;
        for w in seg {
            let s = w.text.as_str();
            if std::mem::take(&mut skip) {
                continue;
            }
            let short_cluster = s.len() > 2
                && s.starts_with('-')
                && !s.starts_with("--")
                && s.ends_with(['m', 'F']);
            if ACTION_VALUE_FLAGS.contains(&s) || short_cluster {
                skip = true;
                continue;
            }
            if s.starts_with("--")
                && ACTION_VALUE_FLAGS
                    .iter()
                    .any(|f| s.starts_with(&format!("{f}=")))
            {
                continue;
            }
            words.push(short_path(s));
        }
    }
    let query = crate::scrub::scrub_text(&words.join(" "));
    Some((
        action,
        query.split_whitespace().collect::<Vec<_>>().join(" "),
    ))
}

#[must_use]
pub fn is_captured_tool(name: &str, extra: &[String]) -> bool {
    let trimmed = name.trim();
    is_mutating(trimmed) || extra.iter().any(|t| t.eq_ignore_ascii_case(trimmed))
}

#[must_use]
pub(super) fn is_capture_only_value(v: &Value) -> bool {
    v.get("captureOnly")
        .or_else(|| v.get("capture_only"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn text_of(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn prompt(params: &InputSubmittedParams) -> String {
    prompt_text(params)
}

fn starts_with_synthetic_tag(trimmed: &str) -> bool {
    for &tag in SYNTHETIC_XML_TAGS {
        if trimmed.len() >= tag.len()
            && trimmed.is_char_boundary(tag.len())
            && trimmed[..tag.len()].eq_ignore_ascii_case(tag)
        {
            let next = trimmed[tag.len()..].chars().next();
            if next.is_none_or(|c| matches!(c, '>' | '/' | ' ' | '\t' | '\n' | '\r')) {
                return true;
            }
        }
    }
    for &prefix in SYNTHETIC_XML_PREFIXES {
        if trimmed.len() >= prefix.len()
            && trimmed.is_char_boundary(prefix.len())
            && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn is_synthetic_harness_payload(prompt: &str) -> bool {
    let trimmed = prompt.trim_start_matches('\u{feff}').trim();
    !trimmed.is_empty() && starts_with_synthetic_tag(trimmed)
}

fn is_pure_ack(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('?') {
        return false;
    }
    let words: Vec<String> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    if words.is_empty() {
        return true;
    }
    words.len() <= 4 && words.iter().all(|w| ACK_WORDS.contains(&w.as_str()))
}

#[must_use]
pub fn skipped_capture(prompt: &str) -> bool {
    is_synthetic_harness_payload(prompt) || is_pure_ack(prompt)
}

#[must_use]
pub fn skipped_recall(prompt: &str) -> bool {
    skipped_capture(prompt) || session::low_info(prompt.trim())
}

fn arg<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a str> {
    args?
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let end = s.char_indices().nth(keep).map_or(s.len(), |(idx, _)| idx);
    format!("{}...", &s[..end])
}

pub(crate) fn apply_recall_workspace_scope(
    mut req: Recall,
    workspace: Option<&str>,
    isolated_group_ws: Option<&str>,
    allow_group_dm: bool,
    strict_workspace: bool,
) -> Recall {
    if let Some(group_ws) = isolated_group_ws {
        req = req.workspace(group_ws).strict_workspace(true);
    } else if allow_group_dm {
        req = req.strict_workspace(false);
        if let Some(w) = workspace {
            req = req.workspace(w);
        }
    } else {
        req = req.strict_workspace(strict_workspace);
        if let Some(w) = workspace {
            req = req.workspace(w);
        }
    }
    req
}

pub(crate) fn filter_other_group_memories(
    memories: Vec<superaligned::RecalledMemory>,
    current_group_ws: Option<&str>,
) -> Vec<superaligned::RecalledMemory> {
    memories
        .into_iter()
        .filter(|m| {
            !m.workspace
                .as_deref()
                .is_some_and(|w| w.starts_with("openclaw:group:") && Some(w) != current_group_ws)
        })
        .collect()
}

pub(crate) async fn filter_group_memories(
    client: &Client,
    graph: &str,
    group_ws: &str,
    memories: Vec<superaligned::RecalledMemory>,
) -> Vec<superaligned::RecalledMemory> {
    if memories.is_empty() {
        return memories;
    }
    let mut allowed = vec![false; memories.len()];
    let mut set = tokio::task::JoinSet::new();
    for (idx, mem) in memories.iter().enumerate() {
        if let Some(ws) = mem.workspace.as_deref() {
            if let Some(slot) = allowed.get_mut(idx) {
                *slot = ws == group_ws;
            }
            continue;
        }
        let client = client.clone();
        let graph = graph.to_owned();
        let id = mem.id.clone();
        let expected = group_ws.to_owned();
        set.spawn(async move {
            let ok = match client
                .graphs()
                .get_node(&graph, &id, &superaligned::GraphView::new())
                .await
            {
                Ok(node) => node
                    .properties
                    .get("workspace")
                    .and_then(Value::as_str)
                    .is_some_and(|w| w == expected),
                Err(_) => false,
            };
            (idx, ok)
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok((idx, ok)) = res
            && let Some(slot) = allowed.get_mut(idx)
        {
            *slot = ok;
        }
    }
    memories
        .into_iter()
        .enumerate()
        .filter_map(|(idx, mem)| allowed.get(idx).copied().unwrap_or(false).then_some(mem))
        .collect()
}

fn bound_command_summary(raw: &str, max_chars: usize) -> String {
    let mut first_non_empty: Option<&str> = None;
    let mut first_code: Option<&str> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if first_non_empty.is_none() {
            first_non_empty = Some(trimmed);
        }
        if !trimmed.starts_with('#') {
            first_code = Some(trimmed);
            break;
        }
    }
    let chosen = first_code.or(first_non_empty).unwrap_or_default();
    truncate_chars(chosen, max_chars)
}

fn bound_single_line(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn format_tool_error(raw: &str) -> String {
    let scrubbed = crate::scrub::scrub_text(raw);
    bound_single_line(&scrubbed, MAX_ERROR_SUMMARY_CHARS)
}

fn failure_recall_query(tool_name: &str, args: Option<&Value>, error: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let tool = crate::scrub::scrub_text(tool_name.trim());
    if !tool.is_empty() {
        parts.push(tool);
    }
    let terms = if is_shell_tool(tool_name) {
        let cmd = COMMAND_KEYS.iter().find_map(|k| arg(args, k));
        let t = command_terms(cmd.unwrap_or_default());
        if t.is_empty() { call_terms(args) } else { t }
    } else {
        call_terms(args)
    };
    if !terms.is_empty() {
        parts.push(terms);
    }
    let err = format_tool_error(error);
    if !err.is_empty() {
        parts.push(err);
    }
    crate::scrub::scrub_text(&parts.join(" "))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_summary_value(key: &str, raw: &str) -> String {
    let scrubbed = crate::scrub::scrub_text(raw);
    if COMMAND_KEYS.contains(&key) {
        return bound_command_summary(&scrubbed, MAX_COMMAND_SUMMARY_CHARS);
    }
    if matches!(key, "description" | "pattern" | "url") {
        return bound_single_line(&scrubbed, MAX_ARG_SUMMARY_CHARS);
    }
    scrubbed
}

#[must_use]
pub fn summary(name: &str, args: Option<&Value>, status: Option<&str>) -> String {
    let mut lines = vec![format!("tool: {name}")];
    for &k in SUMMARY_KEYS {
        if let Some(v) = arg(args, k) {
            let formatted = format_summary_value(k, v);
            if !formatted.is_empty() {
                lines.push(format!("{k}: {formatted}"));
            }
        } else if matches!(k, "path" | "file_path" | "filePath" | "file_paths")
            && let Some(paths) = args.and_then(|a| a.get(k)).and_then(Value::as_array)
        {
            let named = paths.iter().take(32).filter_map(Value::as_str);
            for path in named.filter(|p| !p.is_empty()) {
                lines.push(format!("{k}: {}", crate::scrub::scrub_text(path)));
            }
        }
    }
    if let Some(s) = status {
        lines.push(format!("status: {s}"));
    }
    lines.join("\n")
}

struct ShellWord {
    text: String,
    quoted_before_eq: bool,
    any_quoted: bool,
}

fn is_shell_tool(name: &str) -> bool {
    let trimmed = name.trim();
    SHELL_TOOLS.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
}

fn skip_hspace(chars: &[char], i: &mut usize) {
    while matches!(chars.get(*i), Some(' ' | '\t' | '\r')) {
        *i += 1;
    }
}

fn read_shell_word(chars: &[char], i: &mut usize) -> Option<ShellWord> {
    let mut text = String::new();
    let mut seen_eq = false;
    let mut quoted_before_eq = false;
    let mut any_quoted = false;
    let mut saw_any = false;

    while let Some(&c) = chars.get(*i) {
        match c {
            ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' => break,
            '`' => return None,
            '$' if chars.get(*i + 1) == Some(&'(') => return None,
            '\\' => {
                *i += 1;
                let next = *chars.get(*i)?;
                *i += 1;
                if next == '\n' {
                    continue;
                }
                if !seen_eq {
                    quoted_before_eq = true;
                }
                any_quoted = true;
                saw_any = true;
                text.push(next);
            }
            '\'' => {
                *i += 1;
                if !seen_eq {
                    quoted_before_eq = true;
                }
                any_quoted = true;
                saw_any = true;
                let mut closed = false;
                while let Some(&sc) = chars.get(*i) {
                    *i += 1;
                    if sc == '\'' {
                        closed = true;
                        break;
                    }
                    text.push(sc);
                }
                if !closed {
                    return None;
                }
            }
            '"' => {
                *i += 1;
                if !seen_eq {
                    quoted_before_eq = true;
                }
                any_quoted = true;
                saw_any = true;
                let mut closed = false;
                while let Some(&dc) = chars.get(*i) {
                    *i += 1;
                    match dc {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '`' => return None,
                        '$' if chars.get(*i) == Some(&'(') => return None,
                        '\\' => {
                            let next = *chars.get(*i)?;
                            *i += 1;
                            match next {
                                '\n' => {}
                                '"' | '\\' | '$' | '`' => text.push(next),
                                other => {
                                    text.push('\\');
                                    text.push(other);
                                }
                            }
                        }
                        other => text.push(other),
                    }
                }
                if !closed {
                    return None;
                }
            }
            other => {
                *i += 1;
                if other == '=' {
                    seen_eq = true;
                }
                saw_any = true;
                text.push(other);
            }
        }
    }

    saw_any.then_some(ShellWord {
        text,
        quoted_before_eq,
        any_quoted,
    })
}

fn is_temp_path(raw: &str) -> bool {
    if raw.is_empty() || raw.split('/').any(|part| part == "..") {
        return false;
    }
    raw == "/tmp"
        || raw.starts_with("/tmp/")
        || raw == "/private/tmp"
        || raw.starts_with("/private/tmp/")
        || raw == "/var/tmp"
        || raw.starts_with("/var/tmp/")
        || raw.starts_with("$TMPDIR/")
        || raw.starts_with("${TMPDIR}/")
}

fn is_allowed_output_target(target: &str, allow_temp_targets: bool) -> bool {
    target == "/dev/null" || (allow_temp_targets && is_temp_path(target))
}

fn consume_output_redirection(
    fd: Option<&str>,
    chars: &[char],
    i: &mut usize,
    allow_temp_targets: bool,
) -> bool {
    if fd.is_none() && chars.get(*i) == Some(&'&') && chars.get(*i + 1) == Some(&'>') {
        *i += 2;
        if chars.get(*i) == Some(&'>') {
            *i += 1;
        }
        skip_hspace(chars, i);
        return read_shell_word(chars, i)
            .is_some_and(|w| is_allowed_output_target(&w.text, allow_temp_targets));
    }
    if chars.get(*i) != Some(&'>') {
        return false;
    }
    *i += 1;
    match chars.get(*i) {
        Some(&'(') => false,
        Some(&'&') => {
            *i += 1;
            skip_hspace(chars, i);
            let Some(target) = read_shell_word(chars, i) else {
                return false;
            };
            (fd == Some("2") && target.text == "1")
                || (fd.is_none() && is_allowed_output_target(&target.text, allow_temp_targets))
        }
        Some(&'>' | &'|') => {
            *i += 1;
            if !matches!(fd, None | Some("1") | Some("2")) {
                return false;
            }
            skip_hspace(chars, i);
            read_shell_word(chars, i)
                .is_some_and(|w| is_allowed_output_target(&w.text, allow_temp_targets))
        }
        _ => {
            if !matches!(fd, None | Some("1") | Some("2")) {
                return false;
            }
            skip_hspace(chars, i);
            read_shell_word(chars, i)
                .is_some_and(|w| is_allowed_output_target(&w.text, allow_temp_targets))
        }
    }
}

fn consume_input_redirection(fd: Option<&str>, chars: &[char], i: &mut usize) -> bool {
    if !matches!(fd, None | Some("0")) || chars.get(*i) != Some(&'<') {
        return false;
    }
    *i += 1;
    if matches!(chars.get(*i), Some('<' | '>' | '(' | '&')) {
        return false;
    }
    skip_hspace(chars, i);
    read_shell_word(chars, i).is_some()
}

fn tokenize_shell_segments_with(
    input: &str,
    allow_temp_targets: bool,
) -> Option<Vec<Vec<ShellWord>>> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut segments: Vec<Vec<ShellWord>> = Vec::new();
    let mut current: Vec<ShellWord> = Vec::new();
    let mut expect_segment = false;

    while let Some(&c) = chars.get(i) {
        match c {
            ' ' | '\t' | '\r' => {
                i += 1;
            }
            '\\' if chars.get(i + 1) == Some(&'\n') => {
                i += 2;
            }
            '#' => {
                while let Some(&ch) = chars.get(i) {
                    if ch == '\n' {
                        break;
                    }
                    i += 1;
                }
            }
            '\n' => {
                i += 1;
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                    expect_segment = false;
                }
            }
            ';' => {
                if current.is_empty() || expect_segment {
                    return None;
                }
                i += 1;
                segments.push(std::mem::take(&mut current));
            }
            '|' => {
                if current.is_empty() {
                    return None;
                }
                segments.push(std::mem::take(&mut current));
                expect_segment = true;
                i += 1;
                if matches!(chars.get(i), Some('|' | '&')) {
                    i += 1;
                }
            }
            '&' => {
                if chars.get(i + 1) == Some(&'&') {
                    if current.is_empty() {
                        return None;
                    }
                    segments.push(std::mem::take(&mut current));
                    expect_segment = true;
                    i += 2;
                } else if chars.get(i + 1) == Some(&'>') {
                    if !consume_output_redirection(None, &chars, &mut i, allow_temp_targets) {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            '>' => {
                if !consume_output_redirection(None, &chars, &mut i, allow_temp_targets) {
                    return None;
                }
            }
            '<' => {
                if !consume_input_redirection(None, &chars, &mut i) {
                    return None;
                }
            }
            '(' | ')' | '`' => return None,
            '$' if chars.get(i + 1) == Some(&'(') => return None,
            _ => {
                let word = read_shell_word(&chars, &mut i)?;
                let is_fd_prefix = !word.any_quoted
                    && !word.text.is_empty()
                    && word.text.bytes().all(|b| b.is_ascii_digit());
                if is_fd_prefix && chars.get(i) == Some(&'>') {
                    if !consume_output_redirection(
                        Some(&word.text),
                        &chars,
                        &mut i,
                        allow_temp_targets,
                    ) {
                        return None;
                    }
                } else if is_fd_prefix && chars.get(i) == Some(&'<') {
                    if !consume_input_redirection(Some(&word.text), &chars, &mut i) {
                        return None;
                    }
                } else {
                    current.push(word);
                    expect_segment = false;
                }
            }
        }
    }

    if expect_segment {
        return None;
    }
    if !current.is_empty() {
        segments.push(current);
    }
    Some(segments)
}

fn tokenize_shell_segments(input: &str) -> Option<Vec<Vec<ShellWord>>> {
    tokenize_shell_segments_with(input, false)
}

fn extract_heredoc_delim(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start;
    while matches!(chars.get(i), Some(' ' | '\t')) {
        i += 1;
    }
    let mut delim = String::new();
    let mut saw = false;
    while let Some(&c) = chars.get(i) {
        match c {
            ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' => break,
            '\'' => {
                i += 1;
                saw = true;
                while let Some(&sc) = chars.get(i) {
                    i += 1;
                    if sc == '\'' {
                        break;
                    }
                    delim.push(sc);
                }
            }
            '"' => {
                i += 1;
                saw = true;
                while let Some(&dc) = chars.get(i) {
                    i += 1;
                    if dc == '"' {
                        break;
                    }
                    delim.push(dc);
                }
            }
            '\\' => {
                i += 1;
                if let Some(&nc) = chars.get(i) {
                    i += 1;
                    saw = true;
                    delim.push(nc);
                }
            }
            other => {
                i += 1;
                saw = true;
                delim.push(other);
            }
        }
    }
    (saw && !delim.is_empty()).then_some((delim, i))
}

fn strip_heredoc_bodies(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut pending: std::collections::VecDeque<(String, bool)> = std::collections::VecDeque::new();

    for raw_line in command.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if let Some((delim, strip_tabs)) = pending.front() {
            let candidate = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if candidate == delim.as_str() {
                pending.pop_front();
            }
            continue;
        }

        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        let mut in_single = false;
        let mut in_double = false;
        let mut cleaned_line = String::with_capacity(line.len());

        while let Some(&c) = chars.get(i) {
            if !in_single && !in_double && c == '#' {
                for &rest_ch in &chars[i..] {
                    cleaned_line.push(rest_ch);
                }
                break;
            }
            if !in_single && c == '\\' {
                cleaned_line.push(c);
                i += 1;
                if let Some(&next) = chars.get(i) {
                    cleaned_line.push(next);
                    i += 1;
                }
                continue;
            }
            if !in_double && c == '\'' {
                in_single = !in_single;
                cleaned_line.push(c);
                i += 1;
                continue;
            }
            if !in_single && c == '"' {
                in_double = !in_double;
                cleaned_line.push(c);
                i += 1;
                continue;
            }
            if !in_single
                && !in_double
                && c == '<'
                && chars.get(i + 1) == Some(&'<')
                && chars.get(i + 2) != Some(&'<')
            {
                let mut pos = i + 2;
                let strip_tabs = if chars.get(pos) == Some(&'-') {
                    pos += 1;
                    true
                } else {
                    false
                };
                if let Some((delim, after)) = extract_heredoc_delim(&chars, pos) {
                    pending.push_back((delim, strip_tabs));
                    cleaned_line.push(' ');
                    i = after;
                    continue;
                }
            }
            cleaned_line.push(c);
            i += 1;
        }
        out.push_str(&cleaned_line);
        out.push('\n');
    }

    out
}

fn is_env_assignment(word: &ShellWord) -> bool {
    if word.quoted_before_eq {
        return false;
    }
    let Some((name, _)) = word.text.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn canonical_command_name(raw: &str) -> Option<&str> {
    if !raw.contains('/') {
        return Some(raw);
    }
    for prefix in [
        "/bin/",
        "/usr/bin/",
        "/usr/local/bin/",
        "/opt/homebrew/bin/",
    ] {
        if let Some(rest) = raw.strip_prefix(prefix)
            && !rest.is_empty()
            && !rest.contains('/')
        {
            return Some(rest);
        }
    }
    None
}

fn unwrap_segment_with_rtk(words: &[ShellWord]) -> Option<(&str, &[ShellWord], bool)> {
    let mut idx = 0;
    let mut via_rtk = false;
    loop {
        while let Some(w) = words.get(idx) {
            if is_env_assignment(w) {
                idx += 1;
            } else {
                break;
            }
        }
        let first = words.get(idx)?;
        let cmd = canonical_command_name(&first.text)?;
        match cmd {
            "command" | "time" => {
                idx += 1;
                while let Some(arg) = words.get(idx) {
                    if arg.text == "--" {
                        idx += 1;
                        break;
                    } else if arg.text == "-p" {
                        idx += 1;
                    } else if arg.text.starts_with('-') {
                        return None;
                    } else {
                        break;
                    }
                }
            }
            "rtk" => {
                idx += 1;
                if words.get(idx).is_some_and(|w| w.text == "bypass") {
                    idx += 1;
                } else {
                    via_rtk = true;
                }
            }
            _ => return Some((cmd, words.get(idx + 1..).unwrap_or_default(), via_rtk)),
        }
    }
}

fn is_read_only_rg(args: &[ShellWord]) -> bool {
    for arg in args {
        if arg.text == "--" {
            break;
        }
        if arg.text == "--pre" || arg.text.starts_with("--pre=") {
            return false;
        }
    }
    true
}

fn is_read_only_sed(args: &[ShellWord]) -> bool {
    let mut has_quiet = false;
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "--" {
            break;
        }
        if let Some(long) = s.strip_prefix("--") {
            if long == "quiet" || long == "silent" {
                has_quiet = true;
            } else if long == "in-place"
                || long.starts_with("in-place=")
                || long == "file"
                || long.starts_with("file=")
            {
                return false;
            } else if long == "expression" {
                idx += 1;
            }
            idx += 1;
            continue;
        }
        if let Some(short) = s.strip_prefix('-')
            && !short.is_empty()
        {
            let mut chars = short.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    'i' | 'f' => return false,
                    'n' => has_quiet = true,
                    'e' | 'l' => {
                        if chars.next().is_none() {
                            idx += 1;
                        }
                        break;
                    }
                    _ => {}
                }
            }
            idx += 1;
            continue;
        }
        idx += 1;
    }
    has_quiet
}

fn is_read_only_find(args: &[ShellWord]) -> bool {
    !args.iter().any(|arg| {
        matches!(
            arg.text.as_str(),
            "-delete"
                | "-exec"
                | "-execdir"
                | "-ok"
                | "-okdir"
                | "-fprint"
                | "-fprint0"
                | "-fprintf"
                | "-fls"
        )
    })
}

fn is_read_only_sort(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "--" {
            break;
        }
        if s == "-o"
            || s == "--output"
            || s.starts_with("--output=")
            || (s.starts_with("-o") && s.len() > 2)
        {
            return false;
        }
        idx += 1;
    }
    true
}

fn is_read_only_ast_grep(args: &[ShellWord]) -> bool {
    !args.iter().any(|arg| {
        matches!(
            arg.text.as_str(),
            "-U" | "--update-all" | "-i" | "--interactive"
        )
    })
}

fn is_read_only_git_branch(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    let mut list_mode = false;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "--" {
            return list_mode;
        }
        if matches!(
            s,
            "-a" | "--all"
                | "-r"
                | "--remotes"
                | "-v"
                | "-vv"
                | "--verbose"
                | "--show-current"
                | "--no-color"
                | "--no-abbrev"
                | "--no-column"
                | "-i"
                | "--ignore-case"
                | "--merged"
                | "--no-merged"
                | "--column"
        ) {
            if matches!(s, "--merged" | "--no-merged")
                && args.get(idx + 1).is_some_and(|n| !n.text.starts_with('-'))
            {
                idx += 2;
                continue;
            }
            idx += 1;
            continue;
        }
        if matches!(s, "-l" | "--list") {
            list_mode = true;
            idx += 1;
            continue;
        }
        if matches!(
            s,
            "--contains"
                | "--no-contains"
                | "--points-at"
                | "--sort"
                | "--format"
                | "--color"
                | "--abbrev"
        ) {
            if idx + 1 >= args.len() {
                return false;
            }
            list_mode = true;
            idx += 2;
            continue;
        }
        if s.starts_with("--contains=")
            || s.starts_with("--no-contains=")
            || s.starts_with("--points-at=")
            || s.starts_with("--sort=")
            || s.starts_with("--format=")
            || s.starts_with("--color=")
            || s.starts_with("--abbrev=")
            || s.starts_with("--column=")
            || s.starts_with("--merged=")
            || s.starts_with("--no-merged=")
        {
            list_mode = true;
            idx += 1;
            continue;
        }
        if s.starts_with('-') {
            return false;
        }
        if !list_mode {
            return false;
        }
        idx += 1;
    }
    true
}

fn is_read_only_git_remote(args: &[ShellWord]) -> bool {
    match args.first().map(|w| w.text.as_str()) {
        None => true,
        Some("-v" | "--verbose") => args.len() == 1,
        Some("show" | "get-url") => true,
        _ => false,
    }
}

fn is_read_only_git_tag(args: &[ShellWord]) -> bool {
    if args.is_empty() {
        return true;
    }
    let mut list_mode = false;
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if matches!(s, "-l" | "--list" | "-n") {
            list_mode = true;
            idx += 1;
            continue;
        }
        if matches!(
            s,
            "--contains"
                | "--no-contains"
                | "--points-at"
                | "--merged"
                | "--no-merged"
                | "--sort"
                | "--format"
        ) {
            list_mode = true;
            if idx + 1 >= args.len() {
                return false;
            }
            idx += 2;
            continue;
        }
        if s.starts_with("--sort=")
            || s.starts_with("--format=")
            || s.starts_with("--contains=")
            || s.starts_with("--no-contains=")
            || s.starts_with("--points-at=")
            || s.starts_with("--merged=")
            || s.starts_with("--no-merged=")
        {
            list_mode = true;
            idx += 1;
            continue;
        }
        if s.starts_with('-') {
            return false;
        }
        if !list_mode {
            return false;
        }
        idx += 1;
    }
    list_mode
}

fn is_read_only_git_config(args: &[ShellWord]) -> bool {
    args.iter().any(|w| {
        matches!(
            w.text.as_str(),
            "-l" | "--list" | "--get" | "--get-all" | "--get-regexp" | "--get-urlmatch"
        )
    })
}

fn git_subcommand(args: &[ShellWord]) -> Option<(&str, &[ShellWord])> {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if matches!(
            s,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            if idx + 1 >= args.len() {
                return None;
            }
            idx += 2;
            continue;
        }
        if s.starts_with("--git-dir=")
            || s.starts_with("--work-tree=")
            || s.starts_with("--namespace=")
            || s.starts_with("--config-env=")
            || (s.starts_with("-C") && s.len() > 2)
            || (s.starts_with("-c") && s.len() > 2)
            || matches!(
                s,
                "--no-pager"
                    | "-P"
                    | "-p"
                    | "--paginate"
                    | "--bare"
                    | "--no-replace-objects"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
                    | "--no-optional-locks"
            )
        {
            idx += 1;
            continue;
        }
        if s.starts_with('-') {
            return None;
        }
        return Some((s, args.get(idx + 1..).unwrap_or_default()));
    }
    None
}

fn is_read_only_git(args: &[ShellWord]) -> bool {
    let Some((sub, rest)) = git_subcommand(args) else {
        return false;
    };
    match sub {
        "status" | "rev-parse" | "ls-files" | "blame" | "shortlog" | "describe" | "merge-base"
        | "rev-list" | "ls-tree" | "ls-remote" | "cat-file" | "name-rev" | "check-ignore"
        | "for-each-ref" | "diff-tree" | "diff-index" | "diff-files" | "grep" => true,
        "diff" | "log" | "show" => {
            for r in rest {
                if r.text == "--" {
                    break;
                }
                if r.text == "--output" || r.text.starts_with("--output=") {
                    return false;
                }
            }
            true
        }
        "branch" => is_read_only_git_branch(rest),
        "remote" => is_read_only_git_remote(rest),
        "tag" => is_read_only_git_tag(rest),
        "stash" => rest
            .first()
            .is_some_and(|w| matches!(w.text.as_str(), "list" | "show")),
        "worktree" => rest.first().is_some_and(|w| w.text == "list"),
        "config" => is_read_only_git_config(rest),
        _ => false,
    }
}

fn is_read_only_fd(args: &[ShellWord]) -> bool {
    for arg in args {
        let s = arg.text.as_str();
        if s == "--" {
            break;
        }
        if matches!(s, "-x" | "--exec" | "-X" | "--exec-batch")
            || s.starts_with("--exec=")
            || s.starts_with("--exec-batch=")
            || (s.starts_with('-')
                && !s.starts_with("--")
                && s[1..].chars().any(|c| matches!(c, 'x' | 'X')))
        {
            return false;
        }
    }
    true
}

fn is_read_only_segment(words: &[ShellWord]) -> bool {
    let Some((cmd, args, via_rtk)) = unwrap_segment_with_rtk(words) else {
        return false;
    };
    if via_rtk
        && matches!(
            cmd,
            "read"
                | "diff"
                | "log"
                | "summary"
                | "gain"
                | "discover"
                | "json"
                | "deps"
                | "env"
                | "find"
                | "grep"
                | "ls"
        )
    {
        return true;
    }
    match cmd {
        "grep" | "egrep" | "fgrep" => true,
        "rg" => is_read_only_rg(args),
        "sed" => is_read_only_sed(args),
        "cat" | "ls" | "ll" | "la" | "head" | "tail" | "pwd" | "wc" | "cd" | "stat" | "file"
        | "which" | "whereis" | "realpath" | "readlink" | "dirname" | "basename" | "du" | "df"
        | "tree" | "bat" | "ag" | "ack" | "uniq" | "cut" | "tr" | "nl" | "tac" | "rev" | "jq"
        | "ps" | "pgrep" | "lsof" | "whoami" | "id" | "hostname" | "date" | "uptime" | "echo"
        | "printf" | "true" | "false" | "test" | "[" | "printenv" => true,
        "fd" => is_read_only_fd(args),
        "sort" => is_read_only_sort(args),
        "find" => is_read_only_find(args),
        "git" => is_read_only_git(args),
        "ast-grep" | "sg" => is_read_only_ast_grep(args),
        _ => false,
    }
}

#[must_use]
pub fn is_read_only_shell_command(command: &str) -> bool {
    let Some(segments) = tokenize_shell_segments(command) else {
        return false;
    };
    !segments.is_empty() && segments.iter().all(|seg| is_read_only_segment(seg))
}

fn is_noisy_cargo(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s.starts_with('+') {
            idx += 1;
            continue;
        }
        if matches!(
            s,
            "--color" | "--manifest-path" | "--target-dir" | "-Z" | "--config" | "-C"
        ) {
            idx += 2;
            continue;
        }
        if s.starts_with('-') {
            idx += 1;
            continue;
        }
        return matches!(
            s,
            "check"
                | "c"
                | "test"
                | "t"
                | "clippy"
                | "fmt"
                | "build"
                | "b"
                | "doc"
                | "bench"
                | "nextest"
                | "metadata"
                | "tree"
                | "verify-project"
                | "audit"
                | "deny"
                | "tarpaulin"
                | "llvm-cov"
                | "udeps"
                | "machete"
        );
    }
    false
}

fn is_noisy_pkg_script(script: &str) -> bool {
    let lower = script.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "test"
            | "tests"
            | "check"
            | "checks"
            | "build"
            | "lint"
            | "fmt"
            | "format"
            | "typecheck"
            | "type-check"
            | "types"
            | "tsc"
            | "vitest"
            | "jest"
            | "eslint"
            | "prettier"
            | "biome"
            | "oxlint"
            | "stylelint"
            | "verify"
            | "ci"
            | "coverage"
            | "bench"
            | "benchmark"
            | "list"
            | "ls"
            | "why"
            | "outdated"
            | "audit"
            | "info"
            | "view"
            | "help"
    ) {
        return true;
    }
    for prefix in [
        "test:",
        "test-",
        "check:",
        "check-",
        "build:",
        "build-",
        "lint:",
        "lint-",
        "fmt:",
        "fmt-",
        "format:",
        "format-",
        "typecheck:",
        "type-check:",
        "ci:",
        "verify:",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

fn is_noisy_pkg_manager(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if matches!(
            s,
            "--filter"
                | "-F"
                | "--dir"
                | "-C"
                | "--prefix"
                | "--workspace"
                | "--reporter"
                | "--loglevel"
                | "--cwd"
        ) {
            idx += 2;
            continue;
        }
        if s.starts_with('-') {
            idx += 1;
            continue;
        }
        if matches!(s, "run" | "run-script") {
            idx += 1;
            while let Some(flag) = args.get(idx) {
                if flag.text.starts_with('-') {
                    idx += 1;
                } else {
                    break;
                }
            }
            return args.get(idx).is_some_and(|w| is_noisy_pkg_script(&w.text));
        }
        if matches!(s, "exec" | "x") {
            let rest = args.get(idx + 1..).unwrap_or_default();
            return !rest.is_empty() && is_noisy_segment(rest);
        }
        return is_noisy_pkg_script(s);
    }
    false
}

fn is_noisy_npx(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if matches!(s, "-p" | "--package") {
            idx += 2;
            continue;
        }
        if s.starts_with('-') {
            idx += 1;
            continue;
        }
        let rest = args.get(idx..).unwrap_or_default();
        return !rest.is_empty() && is_noisy_segment(rest);
    }
    false
}

fn is_noisy_go(args: &[ShellWord]) -> bool {
    args.first().is_some_and(|w| {
        matches!(
            w.text.as_str(),
            "test" | "vet" | "build" | "fmt" | "list" | "doc" | "version" | "env"
        )
    })
}

fn is_always_noisy_python(args: &[ShellWord]) -> bool {
    if args.is_empty() {
        return false;
    }
    if args.len() == 1 && matches!(args[0].text.as_str(), "-V" | "--version") {
        return true;
    }
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "-m" {
            return false;
        }
        if s.starts_with('-') {
            if matches!(s, "-c" | "-W" | "-X") {
                return false;
            }
            idx += 1;
            continue;
        }
        return is_temp_path(s);
    }
    false
}

fn is_build_or_test_python(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "-m" {
            return args.get(idx + 1).is_some_and(|m| {
                matches!(
                    m.text.as_str(),
                    "pytest" | "unittest" | "mypy" | "ruff" | "flake8" | "py_compile" | "json.tool"
                )
            });
        }
        if s.starts_with('-') {
            if matches!(s, "-c" | "-W" | "-X") {
                return false;
            }
            idx += 1;
            continue;
        }
        return false;
    }
    false
}

fn is_always_noisy_script_runner(cmd: &str, args: &[ShellWord]) -> bool {
    if args.len() == 1 {
        let single = args[0].text.as_str();
        if single == "--version"
            || (matches!(cmd, "node" | "perl") && matches!(single, "-v" | "-V"))
        {
            return true;
        }
    }
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if cmd == "node" && s == "--test" {
            return false;
        }
        if s.starts_with('-') {
            if matches!(s, "-c" | "-e" | "--eval" | "-p") {
                return false;
            }
            idx += 1;
            continue;
        }
        return is_temp_path(s);
    }
    false
}

fn is_build_or_test_node(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "--test" {
            return true;
        }
        if s.starts_with('-') {
            if matches!(s, "-c" | "-e" | "--eval" | "-p") {
                return false;
            }
            idx += 1;
            continue;
        }
        return false;
    }
    false
}

fn all_positional_args_are_temp(args: &[ShellWord]) -> bool {
    let mut saw_positional = false;
    let mut after_sep = false;
    for arg in args {
        if !after_sep && arg.text == "--" {
            after_sep = true;
            continue;
        }
        if !after_sep && arg.text.starts_with('-') {
            continue;
        }
        saw_positional = true;
        if !is_temp_path(&arg.text) {
            return false;
        }
    }
    saw_positional
}

fn extract_file_positionals(args: &[ShellWord], reject_target_dir: bool) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut after_sep = false;
    for arg in args {
        let s = arg.text.as_str();
        if !after_sep && s == "--" {
            after_sep = true;
            continue;
        }
        if !after_sep && s.starts_with('-') {
            if reject_target_dir
                && (s == "--target-directory"
                    || s.starts_with("--target-directory=")
                    || (!s.starts_with("--") && s[1..].contains('t')))
            {
                return None;
            }
            continue;
        }
        out.push(s);
    }
    Some(out)
}

fn is_chmod_option(s: &str) -> bool {
    matches!(
        s,
        "-R" | "--recursive"
            | "-v"
            | "--verbose"
            | "-c"
            | "--changes"
            | "-f"
            | "--silent"
            | "--quiet"
            | "-H"
            | "-L"
            | "-P"
            | "-h"
            | "--no-preserve-root"
            | "--preserve-root"
    )
}

fn is_noisy_chmod(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if s == "--" {
            idx += 1;
            break;
        }
        if s == "--reference" || s.starts_with("--reference=") {
            return false;
        }
        if is_chmod_option(s) {
            idx += 1;
            continue;
        }
        break;
    }
    let rest = args.get(idx..).unwrap_or_default();
    rest.len() >= 2 && rest[1..].iter().all(|a| is_temp_path(&a.text))
}

fn is_noisy_temp_file_op(cmd: &str, args: &[ShellWord]) -> bool {
    match cmd {
        "mktemp" => true,
        "tee" | "rm" | "mkdir" | "touch" => all_positional_args_are_temp(args),
        "chmod" => is_noisy_chmod(args),
        "cp" => extract_file_positionals(args, true).is_some_and(|positionals| {
            positionals.len() >= 2 && positionals.last().is_some_and(|p| is_temp_path(p))
        }),
        "mv" => extract_file_positionals(args, true).is_some_and(|positionals| {
            positionals.len() >= 2 && positionals.iter().all(|p| is_temp_path(p))
        }),
        _ => false,
    }
}

fn is_always_noisy_segment(words: &[ShellWord]) -> bool {
    if is_read_only_segment(words) {
        return true;
    }
    let Some((cmd, args, _)) = unwrap_segment_with_rtk(words) else {
        return false;
    };
    match cmd {
        "git" => git_subcommand(args).is_some_and(|(sub, _)| sub == "fetch"),
        "python" | "python3" => is_always_noisy_python(args),
        "bash" | "sh" | "zsh" | "node" | "ruby" | "perl" => {
            is_always_noisy_script_runner(cmd, args)
        }
        "tee" | "rm" | "mkdir" | "touch" | "chmod" | "mktemp" | "cp" | "mv" => {
            is_noisy_temp_file_op(cmd, args)
        }
        _ => false,
    }
}

fn is_build_or_test_segment(words: &[ShellWord]) -> bool {
    let Some((cmd, args, via_rtk)) = unwrap_segment_with_rtk(words) else {
        return false;
    };
    if via_rtk
        && matches!(
            cmd,
            "test" | "err" | "lint" | "vitest" | "tsc" | "next" | "pytest" | "ruff"
        )
    {
        return true;
    }
    match cmd {
        "cargo" => is_noisy_cargo(args),
        "pnpm" | "npm" | "yarn" | "bun" => is_noisy_pkg_manager(args),
        "npx" => is_noisy_npx(args),
        "pytest" | "py.test" | "vitest" | "jest" | "mocha" | "ava" | "tsc" | "eslint"
        | "prettier" | "biome" | "oxlint" | "stylelint" | "ruff" | "mypy" | "pyright"
        | "flake8" | "black" | "isort" | "rustfmt" | "clippy-driver" => true,
        "go" => is_noisy_go(args),
        "deno" => args
            .first()
            .is_some_and(|w| matches!(w.text.as_str(), "test" | "check" | "lint" | "fmt")),
        "uv" => {
            args.first().is_some_and(|w| w.text == "run")
                && args
                    .get(1..)
                    .is_some_and(|rest| !rest.is_empty() && is_noisy_segment(rest))
        }
        "python" | "python3" => is_build_or_test_python(args),
        "node" => is_build_or_test_node(args),
        _ => false,
    }
}

fn is_noisy_segment(words: &[ShellWord]) -> bool {
    is_always_noisy_segment(words) || is_build_or_test_segment(words)
}

fn is_db_url_key(ident: &str) -> bool {
    let k: String = ident
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    k == "databaseurl"
        || k.ends_with("databaseurl")
        || k == "dburl"
        || k.ends_with("dburl")
        || k == "pgurl"
        || k == "postgresurl"
        || k == "redisurl"
        || k == "mongourl"
        || k == "mongodburl"
}

fn is_sensitive_file_token(raw: &str) -> bool {
    let trimmed = raw.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | ':'
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains(".aws/credentials")
        || lower.contains(".docker/config.json")
        || lower.contains(".ssh/id_")
    {
        return true;
    }
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
    if base == ".env" || base.starts_with(".env.") || base.ends_with(".env") {
        return true;
    }
    if base.ends_with(".key")
        || base.ends_with(".pem")
        || base.ends_with(".p12")
        || base.ends_with(".pfx")
        || base.ends_with(".jks")
        || base.ends_with(".keystore")
        || base.ends_with(".kdbx")
    {
        return true;
    }
    matches!(
        base,
        ".1ptoken"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
            | ".pgpass"
            | "credentials.json"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "secrets.toml"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    )
}

fn is_sensitive_env_or_secret_cmd(words: &[&str]) -> bool {
    let mut idx = 0;
    loop {
        while let Some(&w) = words.get(idx) {
            if w.contains('=') && !w.starts_with('-') {
                idx += 1;
            } else {
                break;
            }
        }
        let Some(&raw_cmd) = words.get(idx) else {
            return false;
        };
        let cmd = canonical_command_name(raw_cmd).unwrap_or(raw_cmd);
        match cmd {
            "command" | "time" => {
                idx += 1;
                while let Some(&arg) = words.get(idx) {
                    if arg == "--" {
                        idx += 1;
                        break;
                    }
                    if arg.starts_with('-') {
                        idx += 1;
                    } else {
                        break;
                    }
                }
            }
            "sudo" => {
                idx += 1;
                while let Some(&arg) = words.get(idx) {
                    if arg == "--" {
                        idx += 1;
                        break;
                    }
                    if matches!(
                        arg,
                        "-u" | "-g"
                            | "-C"
                            | "-h"
                            | "-p"
                            | "-r"
                            | "-t"
                            | "-T"
                            | "-U"
                            | "--user"
                            | "--group"
                            | "--close-from"
                            | "--host"
                            | "--prompt"
                            | "--role"
                            | "--type"
                            | "--command-timeout"
                            | "--other-user"
                    ) {
                        idx += 2;
                        continue;
                    }
                    if arg.starts_with('-') {
                        idx += 1;
                        continue;
                    }
                    break;
                }
            }
            "env" => {
                idx += 1;
                let mut saw_wrapped = false;
                while let Some(&arg) = words.get(idx) {
                    if matches!(
                        arg,
                        "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
                    ) {
                        idx += 2;
                        continue;
                    }
                    if arg == "--" {
                        idx += 1;
                        saw_wrapped = words.get(idx).is_some();
                        break;
                    }
                    if arg.starts_with('-') || arg.contains('=') {
                        idx += 1;
                        continue;
                    }
                    saw_wrapped = true;
                    break;
                }
                if !saw_wrapped {
                    return true;
                }
            }
            "rtk" => {
                idx += 1;
                if words.get(idx) == Some(&"bypass") {
                    idx += 1;
                }
            }
            _ => {
                let rest = words.get(idx + 1..).unwrap_or_default();
                return match cmd {
                    "printenv" => true,
                    "export" => rest.is_empty() || rest.iter().all(|a| *a == "-p"),
                    "op" => rest.first().is_some_and(|s| {
                        matches!(
                            *s,
                            "read" | "item" | "signin" | "inject" | "run" | "document"
                        )
                    }),
                    "gh" => rest.first() == Some(&"auth") && rest.get(1) == Some(&"token"),
                    "vault" => rest.first().is_some_and(|s| matches!(*s, "read" | "kv")),
                    "security" => rest.first().is_some_and(|s| {
                        matches!(*s, "find-generic-password" | "find-internet-password")
                    }),
                    "aws" => {
                        rest.first() == Some(&"secretsmanager")
                            || (rest.first() == Some(&"ssm")
                                && rest.get(1).is_some_and(|s| s.starts_with("get-parameter")))
                    }
                    "gcloud" => {
                        rest.first() == Some(&"auth")
                            && rest.get(1).is_some_and(|s| {
                                matches!(*s, "print-access-token" | "print-identity-token")
                            })
                    }
                    _ => false,
                };
            }
        }
    }
}

fn extract_command_substitutions_depth(command: &str, depth: usize, out: &mut Vec<String>) {
    if depth >= 4 {
        return;
    }
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut in_single = false;

    while let Some(&c) = chars.get(i) {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if c == '\\' {
            i += 2;
            continue;
        }
        if c == '\'' {
            in_single = true;
            i += 1;
            continue;
        }
        if c == '$' && chars.get(i + 1) == Some(&'(') {
            i += 2;
            let mut paren_depth = 1usize;
            let mut sub_single = false;
            let mut sub_double = false;
            let mut sub = String::new();
            while let Some(&sc) = chars.get(i) {
                if !sub_single && sc == '\\' {
                    sub.push(sc);
                    i += 1;
                    if let Some(&nc) = chars.get(i) {
                        sub.push(nc);
                        i += 1;
                    }
                    continue;
                }
                if !sub_double && sc == '\'' {
                    sub_single = !sub_single;
                    sub.push(sc);
                    i += 1;
                    continue;
                }
                if !sub_single && sc == '"' {
                    sub_double = !sub_double;
                    sub.push(sc);
                    i += 1;
                    continue;
                }
                if !sub_single && !sub_double {
                    if sc == '(' {
                        paren_depth += 1;
                    } else if sc == ')' {
                        paren_depth -= 1;
                        if paren_depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                }
                sub.push(sc);
                i += 1;
            }
            if !sub.trim().is_empty() {
                extract_command_substitutions_depth(&sub, depth + 1, out);
                out.push(sub);
            }
            continue;
        }
        if c == '`' {
            i += 1;
            let mut sub = String::new();
            while let Some(&sc) = chars.get(i) {
                if sc == '\\' {
                    i += 1;
                    if let Some(&nc) = chars.get(i) {
                        sub.push(nc);
                        i += 1;
                    }
                    continue;
                }
                if sc == '`' {
                    i += 1;
                    break;
                }
                sub.push(sc);
                i += 1;
            }
            if !sub.trim().is_empty() {
                extract_command_substitutions_depth(&sub, depth + 1, out);
                out.push(sub);
            }
            continue;
        }
        i += 1;
    }
}

fn has_sensitive_env_or_secret_cmd(text: &str) -> bool {
    for raw_seg in text.split(['\n', ';', '|']) {
        for sub_seg in raw_seg.split("&&") {
            let words: Vec<&str> = sub_seg.split_whitespace().collect();
            if !words.is_empty() && is_sensitive_env_or_secret_cmd(&words) {
                return true;
            }
        }
    }
    false
}

fn split_top_level_segments(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth = 0usize;
    let mut cur = String::new();
    let mut segments = Vec::new();

    while let Some(&c) = chars.get(i) {
        if !in_single && c == '\\' {
            cur.push(c);
            i += 1;
            if let Some(&nc) = chars.get(i) {
                cur.push(nc);
                i += 1;
            }
            continue;
        }
        if !in_double && c == '\'' {
            in_single = !in_single;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_single && c == '"' {
            in_double = !in_double;
            cur.push(c);
            i += 1;
            continue;
        }
        if !in_single {
            if c == '$' && chars.get(i + 1) == Some(&'(') {
                paren_depth += 1;
                cur.push(c);
                cur.push('(');
                i += 2;
                continue;
            }
            if paren_depth > 0 {
                if c == '(' {
                    paren_depth += 1;
                } else if c == ')' {
                    paren_depth -= 1;
                }
                cur.push(c);
                i += 1;
                continue;
            }
        }
        if !in_single && !in_double && paren_depth == 0 {
            if matches!(c, '\n' | ';') {
                if !cur.trim().is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                i += 1;
                continue;
            }
            if (c == '&' && chars.get(i + 1) == Some(&'&'))
                || (c == '|' && chars.get(i + 1) == Some(&'|'))
            {
                if !cur.trim().is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                i += 2;
                continue;
            }
            if c == '|' {
                if !cur.trim().is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                i += 1;
                continue;
            }
        }
        cur.push(c);
        i += 1;
    }
    if !cur.trim().is_empty() {
        segments.push(cur);
    }
    segments
}

fn is_vcs_workflow_segment(segment: &str) -> bool {
    let words: Vec<&str> = segment.split_whitespace().collect();
    let mut idx = 0;
    loop {
        while let Some(&w) = words.get(idx) {
            if w.contains('=') && !w.starts_with('-') {
                idx += 1;
            } else {
                break;
            }
        }
        let Some(&raw_cmd) = words.get(idx) else {
            return false;
        };
        let cmd = canonical_command_name(raw_cmd).unwrap_or(raw_cmd);
        match cmd {
            "command" | "time" => {
                idx += 1;
                while words.get(idx).is_some_and(|w| w.starts_with('-')) {
                    idx += 1;
                }
            }
            "rtk" => {
                idx += 1;
                if words.get(idx) == Some(&"bypass") {
                    idx += 1;
                }
            }
            "cd" => return true,
            "git" => {
                let mut g = idx + 1;
                while let Some(&arg) = words.get(g) {
                    if matches!(
                        arg,
                        "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
                    ) {
                        g += 2;
                        continue;
                    }
                    if arg.starts_with('-') {
                        g += 1;
                        continue;
                    }
                    return matches!(
                        arg,
                        "add"
                            | "commit"
                            | "tag"
                            | "push"
                            | "pull"
                            | "checkout"
                            | "switch"
                            | "merge"
                            | "rebase"
                            | "branch"
                            | "cherry-pick"
                            | "revert"
                            | "reset"
                            | "rm"
                            | "mv"
                            | "stash"
                            | "status"
                            | "diff"
                            | "log"
                            | "show"
                            | "fetch"
                    );
                }
                return false;
            }
            "gh" => {
                return words.get(idx + 1).is_some_and(|sub| {
                    matches!(*sub, "pr" | "issue" | "release" | "run" | "workflow")
                });
            }
            _ => return false,
        }
    }
}

fn is_vcs_workflow_command(command: &str) -> bool {
    let cleaned = strip_heredoc_bodies(command);
    let segments = split_top_level_segments(&cleaned);
    !segments.is_empty() && segments.iter().all(|seg| is_vcs_workflow_segment(seg))
}

fn has_sensitive_file_tokens(text: &str) -> bool {
    text.split(|c: char| {
        c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')' | ',')
    })
    .any(is_sensitive_file_token)
}

fn has_sensitive_var_or_assignment(command: &str) -> bool {
    let bytes = command.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let mut j = i + 1;
            let braced = bytes.get(j) == Some(&b'{');
            if braced {
                j += 1;
            }
            let start = j;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j > start {
                let ident = &command[start..j];
                if crate::scrub::is_secret_key(ident) || is_db_url_key(ident) {
                    return true;
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }

    for token in command.split(|c: char| {
        c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '"' | '\'' | '`')
    }) {
        if let Some((lhs, _)) = token.split_once('=')
            && !lhs.is_empty()
            && !lhs.starts_with('-')
            && (crate::scrub::is_secret_key(lhs) || is_db_url_key(lhs))
        {
            return true;
        }
    }
    false
}

#[must_use]
pub fn is_sensitive_shell_command(command: &str) -> bool {
    if has_sensitive_env_or_secret_cmd(command)
        || has_sensitive_file_tokens(command)
        || has_sensitive_var_or_assignment(command)
    {
        return true;
    }

    let mut subs = Vec::new();
    extract_command_substitutions_depth(command, 0, &mut subs);
    for sub in &subs {
        if has_sensitive_env_or_secret_cmd(sub)
            || has_sensitive_file_tokens(sub)
            || has_sensitive_var_or_assignment(sub)
        {
            return true;
        }
    }

    if is_vcs_workflow_command(command) {
        return false;
    }

    let lower_cmd = command.to_ascii_lowercase();
    if lower_cmd.contains("password") || lower_cmd.contains("passwd") {
        return true;
    }

    for ident in command.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        let trimmed = ident.trim_matches('-');
        if trimmed.is_empty() {
            continue;
        }
        if is_db_url_key(trimmed) || crate::scrub::is_secret_key(trimmed) {
            return true;
        }
    }

    false
}

#[must_use]
pub fn is_noisy_shell_command_with_context(command: &str, preserve_build_test: bool) -> bool {
    if is_sensitive_shell_command(command) || is_read_only_shell_command(command) {
        return true;
    }
    let cleaned = strip_heredoc_bodies(command);
    let Some(segments) = tokenize_shell_segments_with(&cleaned, true) else {
        return false;
    };
    if segments.is_empty() {
        return false;
    }
    if preserve_build_test {
        segments.iter().all(|seg| is_always_noisy_segment(seg))
    } else {
        segments.iter().all(|seg| is_noisy_segment(seg))
    }
}

#[cfg(test)]
#[must_use]
fn is_noisy_shell_command(command: &str) -> bool {
    is_noisy_shell_command_with_context(command, false)
}

fn is_skipped_shell_call_in_context(
    name: &str,
    args: Option<&Value>,
    preserve_build_test: bool,
) -> bool {
    if !is_shell_tool(name) {
        return false;
    }
    let mut found = false;
    let mut all_noisy = true;
    for &key in COMMAND_KEYS {
        if let Some(cmd) = arg(args, key) {
            found = true;
            if is_sensitive_shell_command(cmd) {
                return true;
            }
            if !is_noisy_shell_command_with_context(cmd, preserve_build_test) {
                all_noisy = false;
            }
        }
    }
    found && all_noisy
}

#[cfg(test)]
#[must_use]
fn tool_text(params: &ToolFinishedParams) -> Option<String> {
    tool_text_with(params, &[])
}

#[cfg(test)]
#[must_use]
fn tool_text_with(params: &ToolFinishedParams, extra_tools: &[String]) -> Option<String> {
    tool_text_in_context(params, extra_tools, false)
}

#[must_use]
pub(crate) fn tool_text_in_context(
    params: &ToolFinishedParams,
    extra_tools: &[String],
    preserve_build_test: bool,
) -> Option<String> {
    let name = params.call.name.as_str();
    if !is_captured_tool(name, extra_tools) {
        return None;
    }
    let (status, error_msg) = match &params.outcome {
        ToolCompletion::Succeeded { .. } => (Some("success"), None),
        ToolCompletion::Failed { error, .. } => (
            Some("failure"),
            error
                .as_ref()
                .map(|e| format_tool_error(&e.message))
                .filter(|s| !s.is_empty()),
        ),
        ToolCompletion::Cancelled { .. } => (Some("cancelled"), None),
        ToolCompletion::Unknown { .. } => (None, None),
        ToolCompletion::Denied { .. } => return None,
    };
    let preserve = preserve_build_test || matches!(params.outcome, ToolCompletion::Failed { .. });
    if is_skipped_shell_call_in_context(name, params.call.arguments.as_ref(), preserve) {
        return None;
    }
    let mut out = summary(name, params.call.arguments.as_ref(), status);
    if let Some(err) = error_msg {
        out.push_str("\nerror: ");
        out.push_str(&err);
    }
    Some(out)
}

#[must_use]
pub fn reply_text(params: &ModelFinishedParams) -> Option<String> {
    let ModelCompletion::Succeeded { output: Some(out) } = &params.outcome else {
        return None;
    };
    if out.calls.as_ref().is_some_and(|c| !c.is_empty()) {
        return None;
    }
    let text = text_of(&out.content);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn content_fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish().max(1)
}

fn merge_selected_scores(into: &mut HashMap<String, f64>, selected: &[superaligned::ScoredId]) {
    for scored in selected {
        into.entry(scored.id.clone())
            .and_modify(|prev| *prev = prev.max(scored.score))
            .or_insert(scored.score);
    }
}

fn delivered_marks(
    items: &[ContextItem],
    fp: fn(&str) -> u64,
    scores: &HashMap<String, f64>,
) -> Vec<(String, u64, Option<f64>)> {
    items
        .iter()
        .filter_map(|item| {
            item.id.clone().map(|id| {
                let score = scores.get(id.trim()).copied();
                (id, fp(&item.content), score)
            })
        })
        .collect()
}

#[cfg(test)]
#[must_use]
fn pack_context_items(
    memories: Vec<ContextItem>,
    max_items: usize,
    max_tokens: usize,
    max_bytes: usize,
) -> Vec<ContextItem> {
    pack_tracked(memories, max_items, max_tokens, max_bytes).0
}

fn user_level_memories(
    res: superaligned::RecallResult,
    min_score: Option<f64>,
    apply_selected_filter: bool,
) -> (Vec<superaligned::RecalledMemory>, Vec<String>) {
    let scores: Option<HashMap<String, f64>> = res.trace.map(|t| {
        let mut map = HashMap::with_capacity(t.selected.len());
        merge_selected_scores(&mut map, &t.selected);
        map
    });
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for m in res.memories.unwrap_or_default() {
        if !m
            .category
            .as_deref()
            .is_some_and(|c| USER_LEVEL_CATEGORIES.contains(&c))
        {
            continue;
        }
        let ok = !apply_selected_filter
            || scores.as_ref().is_none_or(|map| {
                map.get(&m.id)
                    .is_some_and(|&score| min_score.is_none_or(|bar| score >= bar))
            });
        if ok {
            kept.push(m);
        } else {
            dropped.push(m.id);
        }
    }
    (kept, dropped)
}

fn sort_candidates_by_score_and_penalty(
    memories: Vec<superaligned::RecalledMemory>,
    scores: &HashMap<String, f64>,
    penalties: &HashMap<String, f64>,
) -> Vec<superaligned::RecalledMemory> {
    let mut indexed: Vec<(usize, superaligned::RecalledMemory)> =
        memories.into_iter().enumerate().collect();
    indexed.sort_by(|(ia, a), (ib, b)| {
        let key = |idx: usize, id: &str| {
            let factor = penalties.get(id).copied().unwrap_or(1.0);
            match scores.get(id).copied() {
                Some(score) => (0u8, -score, idx),
                None if factor >= 1.0 => (1u8, 0.0, idx),
                None => (2u8, -factor, idx),
            }
        };
        let (ta, va, ia2) = key(*ia, &a.id);
        let (tb, vb, ib2) = key(*ib, &b.id);
        ta.cmp(&tb)
            .then_with(|| va.total_cmp(&vb))
            .then_with(|| ia2.cmp(&ib2))
    });
    indexed.into_iter().map(|(_, m)| m).collect()
}

#[must_use]
pub fn format_recalled_memory(mem: &superaligned::RecalledMemory) -> String {
    let category = mem
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let entity_ref = mem
        .entity_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rel_lines: Vec<String> = mem
        .relations
        .iter()
        .filter_map(|rel| {
            let edge = rel.edge.trim();
            let target = rel
                .target_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| rel.target.trim());
            (!edge.is_empty() && !target.is_empty()).then(|| format!("  -> {edge} {target}"))
        })
        .take(2)
        .collect();

    if category.is_none() && entity_ref.is_none() && rel_lines.is_empty() {
        return mem.content.clone();
    }

    let mut out = if category.is_some() || entity_ref.is_some() {
        let mut meta = Vec::new();
        if let Some(cat) = category {
            meta.push(cat.to_owned());
        }
        let id = mem.id.trim();
        if !id.is_empty() {
            meta.push(format!("id:{id}"));
        }
        if let Some(entity) = entity_ref {
            meta.push(format!("about {entity}"));
        }
        format!("[{}] {}", meta.join(" | "), mem.content)
    } else {
        mem.content.clone()
    };

    for line in rel_lines {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

struct Hooks {
    client: Client,
    playbook_http: Option<reqwest::Client>,
    routes: GraphRouter,
    buf: Arc<Buffer>,
    sessions: Sessions,
    usage: usage::UsageTracker,
    usefulness: crate::usefulness::UsefulnessTracker,
    curator: Curator,
    wake: Arc<Notify>,
    meta: ServeMeta,
    anchors: Arc<crate::anchors::Cache>,
    replaced: replaced::Seen,
    recall_failures: Mutex<VecDeque<Instant>>,
}

pub(super) fn harness_supports_session_context(harness: aclp_hooks::HarnessId) -> bool {
    matches!(
        harness,
        aclp_hooks::HarnessId::ClaudeCode
            | aclp_hooks::HarnessId::Codex
            | aclp_hooks::HarnessId::DevinCli
            | aclp_hooks::HarnessId::QwenCode
            | aclp_hooks::HarnessId::Droid
            | aclp_hooks::HarnessId::Openhands
            | aclp_hooks::HarnessId::Continue
            | aclp_hooks::HarnessId::Antigravity
            | aclp_hooks::HarnessId::Opencode
    )
}

pub(super) fn harness_supports_tool_context(harness: aclp_hooks::HarnessId) -> bool {
    matches!(
        harness,
        aclp_hooks::HarnessId::ClaudeCode
            | aclp_hooks::HarnessId::Codex
            | aclp_hooks::HarnessId::DevinCli
            | aclp_hooks::HarnessId::QwenCode
            | aclp_hooks::HarnessId::Droid
            | aclp_hooks::HarnessId::Openhands
            | aclp_hooks::HarnessId::Continue
    )
}

fn aclp_client_harness(ctx: &CallContext) -> Option<aclp_hooks::HarnessId> {
    let raw = ctx.client.as_deref()?;
    for tok in raw.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        let base = lower.split_once('/').map_or(lower.as_str(), |(n, _)| n);
        if base == "copilot" {
            return Some(aclp_hooks::HarnessId::CopilotCli);
        }
        if let Some(id) = aclp_hooks::HarnessId::parse(base) {
            return Some(id);
        }
    }
    None
}

fn aclp_client_harness_str(ctx: &CallContext) -> Option<&'static str> {
    aclp_client_harness(ctx).map(aclp_hooks::HarnessId::as_str)
}

fn is_openclaw_client(ctx: &CallContext) -> bool {
    aclp_client_harness(ctx) == Some(aclp_hooks::HarnessId::Openclaw)
}

fn aclp_client_supports_session_context(ctx: &CallContext) -> bool {
    aclp_client_harness(ctx).is_none_or(harness_supports_session_context)
}

fn aclp_client_supports_tool_context(ctx: &CallContext) -> bool {
    aclp_client_harness(ctx).is_none_or(harness_supports_tool_context)
}

fn aclp_client_supports_prompt_context(ctx: &CallContext) -> bool {
    aclp_client_harness(ctx)
        .is_none_or(|id| aclp_hooks::adapter_for(id).support() == aclp_hooks::Support::Lifecycle)
}

fn client_scope(ctx: &CallContext) -> Option<SessionScope> {
    is_openclaw_client(ctx).then(|| SessionScope {
        is_openclaw: true,
        ..SessionScope::default()
    })
}

fn merge_workspaces(base: Option<Workspace>, incoming: Option<Workspace>) -> Option<Workspace> {
    match (base, incoming) {
        (Some(mut a), Some(b)) => {
            a.merge(b);
            Some(a)
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn merge_scopes(
    base: Option<SessionScope>,
    incoming: Option<SessionScope>,
) -> Option<SessionScope> {
    match (base, incoming) {
        (Some(mut a), Some(b)) => {
            a.merge(b);
            Some(a)
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn tool_outcome_structured(outcome: &ToolCompletion) -> Option<&Value> {
    match outcome {
        ToolCompletion::Succeeded { output }
        | ToolCompletion::Failed { output, .. }
        | ToolCompletion::Cancelled { output, .. }
        | ToolCompletion::Unknown { output, .. } => {
            output.as_ref().and_then(|p| p.structured_content.as_ref())
        }
        ToolCompletion::Denied { .. } => None,
    }
}

fn model_outcome_structured(outcome: &ModelCompletion) -> Option<&Value> {
    match outcome {
        ModelCompletion::Succeeded { output }
        | ModelCompletion::Failed { output, .. }
        | ModelCompletion::Cancelled { output, .. } => {
            output.as_ref().and_then(|o| o.structured_content.as_ref())
        }
    }
}

fn scope_with_agent(scope: Option<SessionScope>, agent_id: Option<&str>) -> Option<SessionScope> {
    scope_with_agent_and_parent(scope, agent_id, None)
}

fn scope_with_agent_and_parent(
    scope: Option<SessionScope>,
    agent_id: Option<&str>,
    parent_session_id: Option<&str>,
) -> Option<SessionScope> {
    let trimmed = agent_id.map(str::trim).filter(|s| !s.is_empty());
    let parent = parent_session_id.map(str::trim).filter(|s| !s.is_empty());
    if scope.is_none() && trimmed.is_none() && parent.is_none() {
        return None;
    }
    let mut sc = scope.unwrap_or_default();
    if sc.agent_id.is_none()
        && let Some(id) = trimmed
    {
        sc.agent_id = Some(id.to_owned());
    }
    if let Some(p) = parent {
        sc.parent_session_id = Some(p.to_owned());
        sc.is_subagent = true;
    }
    Some(sc)
}

fn render_session_orientation(workspace: Option<&str>) -> String {
    let scope = match workspace.map(str::trim).filter(|w| !w.is_empty()) {
        Some(ws) => format!("Superaligned persistent memory is active for workspace `{ws}`."),
        None => "Superaligned persistent memory is active for this session.".to_owned(),
    };
    format!(
        "<superaligned-memory>\n{scope}\n- Follow injected `<superaligned-memory>` context silently; hooks add it on prompts.\n- Call `recall` (with the repository name as `project`) in an unfamiliar area, before working out a fact that may be saved, and after a tool failure; use `search` for file names, ticket numbers and error texts.\n- Call `remember` only for lasting decisions, preferences and rules; call `correct` when the user corrects you.\n- Follow injected playbook steps, then call `playbook_report` with the outcome.\n</superaligned-memory>"
    )
}

fn memory_anchor(m: &superaligned::RecalledMemory) -> crate::anchors::Anchor {
    let symbols = if m
        .category
        .as_deref()
        .is_some_and(|c| CONSTRAINT_CATEGORIES.contains(&c))
    {
        Vec::new()
    } else {
        m.code_symbols.clone()
    };
    crate::anchors::Anchor {
        id: m.id.clone(),
        paths: m.code_paths.clone(),
        symbols,
    }
}

async fn mark_stale(client: &Client, graph: &str, stale: Vec<(String, String)>) {
    let ops = stale.into_iter().flat_map(|(id, reason)| {
        [
            BatchOp::raw(json!({"op": "update_lifecycle", "target_id": id, "status": "dormant"})),
            BatchOp::update_attributes(id, json!({ "dormantReason": reason })),
        ]
    });
    if let Err(e) = client.graphs().apply(graph, &ApplyBatch::new(ops)).await {
        crate::log_line!("superaligned-worker: mark stale memories: {e}");
    }
}

fn record_drops(inj: &mut Injection, kind: ItemKind, drops: Vec<(String, DropReason)>) {
    for (id, reason) in drops {
        inj.drop_ids(kind, reason, [id]);
    }
}

fn remaining_bytes_after(existing: &[ContextItem], max_bytes: usize) -> usize {
    if existing.is_empty() {
        return max_bytes;
    }
    let used = serde_json::to_vec(existing).map_or(max_bytes, |b| b.len());
    (max_bytes + 1).saturating_sub(used)
}

fn remaining_budget(
    context: &[ContextItem],
    max_items: usize,
    max_tokens: usize,
    max_bytes: usize,
) -> (usize, usize, usize) {
    let used_tokens: usize = context.iter().map(|c| estimate_tokens(&c.content)).sum();
    let used_bytes: usize = serde_json::to_vec(context).map_or(2, |b| b.len());
    let rem_items = max_items.saturating_sub(context.len());
    let rem_tokens = max_tokens.saturating_sub(used_tokens);
    let rem_bytes = max_bytes
        .saturating_sub(used_bytes.saturating_sub(2))
        .saturating_sub(usize::from(!context.is_empty()));
    (rem_items, rem_tokens, rem_bytes)
}

struct RecallScope {
    graph: String,
    workspace: Option<String>,
    isolated_group_ws: Option<String>,
    is_group: bool,
}

impl Hooks {
    fn recent_recall_failures(&self, new: Option<Instant>) -> usize {
        let mut at = self
            .recall_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        at.extend(new);
        at.retain(|t| t.elapsed() < RECALL_FAILURES_KEPT);
        at.len()
    }

    pub(super) fn set_session_harness(&self, session: &str, harness: Option<&str>) {
        self.sessions.set_harness(session, harness);
    }

    fn note_space(&self, session: &str, structured: Option<&Value>) {
        let space = structured
            .and_then(|v| v.get("space"))
            .and_then(Value::as_str)
            .and_then(crate::space::valid);
        if space.is_some_and(|id| self.sessions.set_space(session, id)) {
            self.curator.clear_session(session);
        }
    }

    fn capture(&self, session: &str, role: &str, content: String) {
        if !self.meta.capture_subagents && self.sessions.is_subagent(session) {
            return;
        }
        if role == "user" && is_synthetic_harness_payload(&content) {
            return;
        }
        let scrubbed = crate::scrub::scrub_text(&content);
        if scrubbed.trim().is_empty() {
            return;
        }
        if !self.sessions.record_turn(session, role, &scrubbed) {
            return;
        }
        let turn = Turn {
            id: format!("turn-{}", uuid::Uuid::new_v4().simple()),
            role: role.to_owned(),
            content: scrubbed,
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            workspace: self.sessions.effective_workspace(session),
            workspace_path: self.sessions.workspace_path(session),
            agent_id: self.sessions.agent_id(session),
            harness: self.sessions.harness(session),
            is_group: self.sessions.is_group(session),
            delivered_playbook_ids: self.sessions.delivered_playbook_ids(session),
            delivered_playbook_summaries: self.sessions.delivered_playbook_summaries(session),
            cloud: false,
            batch: None,
            space: self.sessions.space(session),
            retries: 0,
        };
        if let Err(e) = self.buf.push(session, turn) {
            crate::log_line!("superaligned-worker: aclp: {e}");
        }
    }

    fn effective_injected_ids(&self, session: &str) -> HashSet<String> {
        if self.meta.session_dedup {
            self.sessions
                .injected_ids(session, self.meta.session_dedup_turns)
        } else {
            HashSet::new()
        }
    }

    fn mark_delivered_ids(&self, session: &str, ids: impl IntoIterator<Item = String>) {
        self.mark_delivered(session, ids.into_iter().map(|id| (id, 0, None)));
    }

    fn mark_delivered(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = (String, u64, Option<f64>)>,
    ) {
        if self.meta.session_dedup {
            self.sessions.mark_injected(session, ids);
        }
    }

    fn is_fresh(
        &self,
        session: &str,
        already: &HashSet<String>,
        id: &str,
        fp: u64,
        score: Option<f64>,
    ) -> bool {
        !id.is_empty()
            && (!already.contains(id)
                || self.sessions.injected_changed(session, id, fp)
                || self
                    .sessions
                    .injected_score_allows_reshow(session, id, score))
    }

    pub(super) fn holdout(&self, session: &str) -> Option<bool> {
        (self.meta.holdout_rate > 0.0)
            .then(|| crate::injection::in_holdout(session, self.meta.holdout_rate))
    }

    fn withhold(&self, session: &str, context: Vec<ContextItem>) -> Vec<ContextItem> {
        if self.holdout(session) == Some(true) {
            return Vec::new();
        }
        context
    }

    fn report_injection(&self, session: &str, hook: &str, inj: &Injection) {
        if inj.is_empty() {
            return;
        }
        let is_holdout = self.holdout(session) == Some(true);
        if self.meta.usefulness_signal && !is_holdout {
            let workspace = self.sessions.effective_workspace(session);
            self.usefulness.record_injected_with_meta(
                session,
                inj.delivered(),
                workspace.as_deref(),
                inj.pinned_ids(),
                crate::usefulness::now_secs(),
            );
        }
        self.emit_injection(session, hook, inj);
    }

    fn emit_injection(&self, session: &str, hook: &str, inj: &Injection) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let scope = self.resolve_recall_scope(session);
        let mut payload = inj.payload(hook);
        if self.holdout(session) == Some(true) {
            payload.insert("holdout".to_owned(), Value::Bool(true));
        }
        let mut ev = superaligned::EmitEvent::new(crate::injection::EVENT_KIND)
            .targets(inj.targets())
            .session_key(session)
            .payload(payload);
        if let Some(agent) = self.sessions.harness(session) {
            ev = ev.agent(agent);
        }
        if let Some(ws) = scope.workspace {
            ev = ev.workspace(ws);
        }
        let client = self.client.clone();
        handle.spawn(async move {
            if let Err(e) = client.graphs().emit_event(&scope.graph, &ev).await {
                crate::log_line!("superaligned-worker: injection event: {e}");
            }
        });
    }

    fn emit_usefulness(&self, session: &str) {
        if !self.meta.usefulness_signal || self.holdout(session) == Some(true) {
            self.usefulness.clear(session);
            return;
        }
        let Some(report) = self.usefulness.finish(session) else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let scope = self.resolve_recall_scope(session);
        let mut ev = superaligned::EmitEvent::new(crate::usefulness::EVENT_KIND)
            .targets(report.targets())
            .session_key(session)
            .payload(report.payload());
        if let Some(agent) = self.sessions.harness(session) {
            ev = ev.agent(agent);
        }
        if let Some(ws) = scope.workspace {
            ev = ev.workspace(ws);
        }
        let client = self.client.clone();
        handle.spawn(async move {
            if let Err(e) = client.graphs().emit_event(&scope.graph, &ev).await {
                crate::log_line!("superaligned-worker: usefulness event: {e}");
            }
        });
    }

    fn report_drained(&self, session: &str, hook: &str, items: &[ContextItem]) {
        let mut inj = Injection::default();
        inj.add(ItemKind::Curator, items);
        self.report_injection(session, hook, &inj);
    }

    fn current_curator_scope(&self, session: &str) -> CuratorScope {
        let scope = self.resolve_recall_scope(session);
        CuratorScope {
            graph: scope.graph,
            workspace: scope.workspace,
            isolated_group_ws: scope.isolated_group_ws,
        }
    }

    fn drain_outbox_for(
        &self,
        session: &str,
        max_items: usize,
        max_tokens: usize,
        max_bytes: usize,
    ) -> (Vec<ContextItem>, Vec<String>) {
        let already = self.effective_injected_ids(session);
        let scope = self.current_curator_scope(session);
        let (items, sources) = self.curator.drain(
            session,
            DrainBudget {
                max_items,
                max_tokens,
                max_bytes,
            },
            &already,
            &scope,
        );
        self.mark_delivered_ids(session, sources.iter().cloned());
        (items, sources)
    }

    fn pending_failure_context(&self, session: &str) -> session::PendingFailureContext {
        session::PendingFailureContext {
            scope: self.current_curator_scope(session),
            space: self.sessions.space(session),
            agent_id: self.sessions.agent_id(session),
            agent_type: self.sessions.agent_type(session),
        }
    }

    fn pack_and_record_playbooks(
        &self,
        session: &str,
        child_event: bool,
        playbook_entries: Vec<(ContextItem, String)>,
        max_tokens: usize,
        max_bytes: usize,
        inj: &mut Injection,
    ) -> Vec<ContextItem> {
        if playbook_entries.is_empty() {
            return Vec::new();
        }
        if max_tokens == 0 || max_bytes < 2 {
            inj.drop_ids(
                ItemKind::Playbook,
                DropReason::Budget,
                playbook_entries.into_iter().filter_map(|(item, _)| item.id),
            );
            return Vec::new();
        }
        let mut summary_by_id: HashMap<String, String> = HashMap::new();
        let mut playbook_items = Vec::with_capacity(playbook_entries.len());
        for (item, summary) in playbook_entries {
            if let Some(pid) = &item.id {
                summary_by_id.insert(pid.clone(), summary);
            }
            playbook_items.push(item);
        }
        let candidate_pb_ids: Vec<String> =
            playbook_items.iter().filter_map(|c| c.id.clone()).collect();
        let packed_pbs =
            crate::playbooks::pack_playbook_items(playbook_items, max_tokens, max_bytes);
        inj.drop_ids(
            ItemKind::Playbook,
            DropReason::Budget,
            candidate_pb_ids
                .into_iter()
                .filter(|pid| !packed_pbs.iter().any(|c| c.id.as_ref() == Some(pid))),
        );
        inj.add(ItemKind::Playbook, &packed_pbs);
        let pb_ids: Vec<String> = packed_pbs.iter().filter_map(|c| c.id.clone()).collect();
        let pb_summaries: Vec<String> = pb_ids
            .iter()
            .filter_map(|pid| summary_by_id.get(pid).cloned())
            .collect();
        if !pb_ids.is_empty() && self.holdout(session) != Some(true) {
            self.sessions
                .record_delivered_playbooks(session, pb_ids.iter().cloned(), !child_event);
            self.sessions
                .mark_delivered_playbook_summaries(session, pb_summaries.iter().cloned());
            if (!child_event || self.meta.capture_subagents)
                && (self.meta.capture_subagents || !self.sessions.is_subagent(session))
                && let Err(e) =
                    self.buf
                        .record_playbooks_with_summaries(session, &pb_ids, &pb_summaries)
            {
                crate::log_line!("superaligned-worker: aclp: {e}");
            }
        }
        self.mark_delivered(
            session,
            delivered_marks(
                &packed_pbs,
                crate::playbooks::playbook_fingerprint,
                &HashMap::new(),
            ),
        );
        packed_pbs
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "packs playbooks and memories into an existing context buffer with separate budgets"
    )]
    fn pack_recalled_into(
        &self,
        session: &str,
        child_event: bool,
        playbook_entries: Vec<(ContextItem, String)>,
        memory_items: Vec<ContextItem>,
        scores: &HashMap<String, f64>,
        already_before: &HashSet<String>,
        budget: DrainBudget,
        max_playbook_tokens: usize,
        curated: &mut Vec<ContextItem>,
        inj: &mut Injection,
    ) -> Vec<ContextItem> {
        let pb_max_bytes = remaining_bytes_after(curated, budget.max_bytes);
        let packed_pbs = self.pack_and_record_playbooks(
            session,
            child_event,
            playbook_entries,
            max_playbook_tokens,
            pb_max_bytes,
            inj,
        );
        let mem_max_bytes = remaining_bytes_after(&packed_pbs, budget.max_bytes);
        let (rem_items, rem_tokens, rem_bytes) =
            remaining_budget(curated, budget.max_items, budget.max_tokens, mem_max_bytes);
        if rem_items > 0 && rem_tokens > 0 && rem_bytes >= 2 {
            let already_after = self.effective_injected_ids(session);
            let existing_ids: HashSet<&str> = curated
                .iter()
                .filter_map(|c| c.id.as_deref().map(str::trim))
                .collect();
            let (filtered_mems, deduped): (Vec<ContextItem>, Vec<ContextItem>) =
                memory_items.into_iter().partition(|item| {
                    item.id.as_deref().is_some_and(|mid| {
                        let trimmed = mid.trim();
                        !existing_ids.contains(trimmed)
                            && (already_before.contains(trimmed)
                                || !already_after.contains(trimmed))
                    })
                });
            inj.drop_ids(
                ItemKind::Memory,
                DropReason::Dedup,
                deduped.into_iter().filter_map(|c| c.id),
            );
            let (packed_mems, mem_drops) =
                pack_tracked(filtered_mems, rem_items, rem_tokens, rem_bytes);
            record_drops(inj, ItemKind::Memory, mem_drops);
            inj.add(ItemKind::Memory, &packed_mems);
            self.mark_delivered(
                session,
                delivered_marks(&packed_mems, content_fingerprint, scores),
            );
            curated.extend(packed_mems);
        } else {
            inj.drop_ids(
                ItemKind::Memory,
                DropReason::Budget,
                memory_items.into_iter().filter_map(|c| c.id),
            );
        }
        packed_pbs
    }

    fn drain_pending_context(
        &self,
        session: &str,
        child_event: bool,
        budget: DrainBudget,
        max_playbook_tokens: usize,
        excluded_ids: &HashSet<String>,
        inj: &mut Injection,
    ) -> (Vec<ContextItem>, Vec<ContextItem>) {
        let (mut curated, _) = self.drain_outbox_for(
            session,
            budget.max_items,
            budget.max_tokens,
            budget.max_bytes,
        );
        inj.add(ItemKind::Curator, &curated);
        if child_event {
            return (Vec::new(), curated);
        }
        let ctx = self.pending_failure_context(session);
        let pending = self.sessions.drain_pending_failure_recalls(session, &ctx);
        if pending.is_empty() {
            return (Vec::new(), curated);
        }
        let already = self.effective_injected_ids(session);
        let mut pb_entries: Vec<(ContextItem, String)> = Vec::new();
        let mut mem_entries: Vec<ContextItem> = Vec::new();
        let mut scores: HashMap<String, f64> = HashMap::new();
        for entry in pending {
            let Some(item_id) = entry.item.id.as_deref().map(str::trim) else {
                continue;
            };
            let (kind, score, pb_summary) = match entry.kind {
                session::PendingFailureKind::Playbook { summary } => {
                    (ItemKind::Playbook, None, Some(summary))
                }
                session::PendingFailureKind::Memory { score } => (ItemKind::Memory, score, None),
            };
            if excluded_ids.contains(item_id)
                || !self.is_fresh(session, &already, item_id, entry.fingerprint, score)
            {
                inj.drop_ids(kind, DropReason::Dedup, [item_id.to_owned()]);
                continue;
            }
            if let Some(summary) = pb_summary {
                pb_entries.push((entry.item, summary));
            } else {
                if let Some(score) = score {
                    scores.insert(item_id.to_owned(), score);
                }
                mem_entries.push(entry.item);
            }
        }
        let packed_pbs = self.pack_recalled_into(
            session,
            child_event,
            pb_entries,
            mem_entries,
            &scores,
            &already,
            budget,
            max_playbook_tokens,
            &mut curated,
            inj,
        );
        (packed_pbs, curated)
    }

    fn drain_pending_reply(
        &self,
        session: &str,
        child_event: bool,
        inj: &mut Injection,
    ) -> ContextReply {
        let budget = DrainBudget {
            max_items: self.meta.inject_max_items,
            max_tokens: self.meta.inject_max_tokens,
            max_bytes: MAX_BYTES,
        };
        let (mut context, items) = self.drain_pending_context(
            session,
            child_event,
            budget,
            self.meta.inject_playbook_max_tokens,
            &HashSet::new(),
            inj,
        );
        context.extend(items);
        ContextReply {
            context,
            ..ContextReply::default()
        }
    }

    fn resolve_recall_scope(&self, session: &str) -> RecallScope {
        let agent_id = self.sessions.agent_id(session);
        let workspace_name = self.sessions.effective_workspace(session);
        let workspace_path = self.sessions.workspace_path(session);
        let is_group = self.sessions.is_group(session);
        let route_ws_path = (!is_group).then_some(workspace_path.as_deref()).flatten();
        let graph = self
            .routes
            .graph_for_scoped(
                agent_id.as_deref(),
                route_ws_path,
                workspace_name.as_deref(),
            )
            .to_owned();
        let isolated_group_ws = if is_group && !self.meta.allow_dm_in_groups {
            Some(
                workspace_name
                    .clone()
                    .unwrap_or_else(|| format!("openclaw:group:default:{session}")),
            )
        } else {
            None
        };
        RecallScope {
            graph,
            workspace: workspace_name,
            isolated_group_ws,
            is_group,
        }
    }

    fn build_curator_trigger(
        &self,
        session: &str,
        kind: CuratorTriggerKind,
        query: String,
    ) -> CuratorTrigger {
        let scope = self.resolve_recall_scope(session);
        CuratorTrigger {
            session_id: session.to_owned(),
            kind,
            graph: scope.graph,
            workspace: scope.workspace,
            workspace_path: self
                .sessions
                .workspace_path(session)
                .map(std::path::PathBuf::from),
            isolated_group_ws: scope.isolated_group_ws,
            agent: self.sessions.harness(session),
            agent_id: self.sessions.agent_id(session),
            agent_type: self.sessions.agent_type(session),
            query,
            recent_context: self.sessions.recent_context_snapshot(session),
            already_injected: self.effective_injected_ids(session),
        }
    }

    fn curate(&self, session: &str, kind: CuratorTriggerKind, query: String) {
        if self.sessions.space(session).is_none() {
            self.curator
                .trigger(self.build_curator_trigger(session, kind, query));
        }
    }

    async fn fetch_rendered_playbooks(
        &self,
        graph: &str,
        workspace: Option<&str>,
        playbook_ids: &[String],
        already_injected: &HashSet<String>,
    ) -> Vec<(ContextItem, String)> {
        let wanted: Vec<&str> = playbook_ids
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty() && !already_injected.contains(*id))
            .collect();
        if wanted.is_empty() {
            return Vec::new();
        }
        let Some(http) = self.playbook_http.as_ref() else {
            return Vec::new();
        };
        let base = self.meta.server_url.trim_end_matches('/');
        if base.is_empty() {
            return Vec::new();
        }
        let mut url = match url::Url::parse(&format!("{base}/v1/internal/graphs/{graph}/playbooks"))
        {
            Ok(u) => u,
            Err(_) => return Vec::new(),
        };
        url.query_pairs_mut().append_pair("limit", "200");
        let limit = std::time::Duration::from_secs(2);
        let req = http.get(url).timeout(limit);
        let sent = tokio::time::timeout(limit, self.meta.token.send(req)).await;
        let Ok(Ok(resp)) = sent else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(doc) = resp.json::<Value>().await else {
            return Vec::new();
        };
        let Some(playbooks) = doc.get("playbooks").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for pb_id in wanted {
            let Some(pb) = playbooks
                .iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(pb_id))
                .filter(|entry| {
                    !self.meta.strict_workspace || playbook_admits_workspace(entry, workspace)
                })
            else {
                continue;
            };
            if let Some(block) = crate::playbooks::render_playbook_block_from_view(pb) {
                let summary = crate::playbooks::summarize_playbook_view(pb)
                    .unwrap_or_else(|| pb_id.to_owned());
                items.push((ContextItem::with_id(pb_id.to_owned(), block), summary));
            }
        }
        items
    }

    async fn recall_candidates(
        &self,
        session: &str,
        query: &str,
        max_tokens: usize,
        already_injected: &HashSet<String>,
        inj: &mut Injection,
        lookup: Lookup,
    ) -> Result<
        (
            Vec<(ContextItem, String)>,
            Vec<ContextItem>,
            HashMap<String, f64>,
        ),
        superaligned::Error,
    > {
        let constraints_only = matches!(lookup, Lookup::Rules | Lookup::Command);
        if max_tokens == 0 || query.trim().is_empty() {
            return Ok((Vec::new(), Vec::new(), HashMap::new()));
        }
        let scope = self.resolve_recall_scope(session);
        let allow_group_dm = scope.is_group && self.meta.allow_dm_in_groups;
        let fetch_limit =
            u32::try_from(self.meta.inject_max_items.saturating_mul(2).max(8)).unwrap_or(u32::MAX);
        let budget_tokens = u32::try_from(max_tokens).unwrap_or(u32::MAX);
        let mut req = Recall::new(query)
            .limit(fetch_limit)
            .budget_tokens(budget_tokens)
            .session_key(session)
            .exclude_same_session(true)
            .include_source(false)
            .include_context(false)
            .with_memories(true)
            .trace(true);
        if lookup == Lookup::Failure {
            req = req.include_playbooks(true);
        } else if constraints_only || !self.meta.include_playbooks {
            req = req.include_playbooks(false);
        }
        if let Some(harness) = self.sessions.harness(session) {
            req = req.agent(harness);
        }
        if let Some(role) = self.sessions.agent_role(session) {
            req = req.agent_id(role);
        }
        let space = self.sessions.space(session);
        if constraints_only || lookup == Lookup::Failure {
            req = req.max_hops(0);
        } else if space.is_none() {
            req = req.task_context("record");
        }
        if let Some(mr) = self.meta.min_relevance {
            req = req.min_relevance(mr);
        }
        req = apply_recall_workspace_scope(
            req,
            scope.workspace.as_deref(),
            scope.isolated_group_ws.as_deref(),
            allow_group_dm,
            self.meta.strict_workspace,
        );
        let default_graph = self.routes.default_graph.as_str();
        let user_req = (!scope.is_group && scope.graph != default_graph)
            .then(|| req.clone().include_playbooks(false));
        let timeout = match lookup {
            Lookup::Prompt => PROMPT_RECALL_TIMEOUT,
            Lookup::Rules | Lookup::Command => TOOL_RECALL_TIMEOUT,
            Lookup::Failure => TOOL_FAILURE_RECALL_TIMEOUT,
        };
        let client = self.client.with_timeout(timeout);
        let graphs = client.graphs();
        let recall_started = std::time::Instant::now();
        let (res, user_res) = tokio::join!(graphs.recall(&scope.graph, &req), async {
            match &user_req {
                Some(r) => graphs.recall(default_graph, r).await.ok(),
                None => None,
            }
        });
        let res = res.inspect_err(|_| {
            self.recent_recall_failures(Some(Instant::now()));
        })?;
        inj.set_recall_ms(u64::try_from(recall_started.elapsed().as_millis()).unwrap_or(u64::MAX));
        let vector_degraded = res.telemetry.is_some_and(|t| t.vector_degraded)
            || user_res
                .as_ref()
                .and_then(|r| r.telemetry)
                .is_some_and(|t| t.vector_degraded);
        if vector_degraded {
            inj.mark_degraded();
            crate::log_line!("superaligned-worker: warn: {EMBEDDINGS_DEGRADED_WARNING}");
        }
        let enforce_pb_ws =
            self.meta.strict_workspace && !allow_group_dm && scope.isolated_group_ws.is_none();
        let playbook_items: Vec<(ContextItem, String)> = if !res.playbook_ids.is_empty() {
            if !res.playbooks.is_empty() {
                let mut rejected_ws = Vec::new();
                let items = res
                    .playbooks
                    .iter()
                    .filter(|pb| {
                        if pb.context.trim().is_empty() {
                            return false;
                        }
                        if enforce_pb_ws
                            && !workspace_admits_name(
                                rendered_playbook_workspace(&pb.context),
                                scope.workspace.as_deref(),
                            )
                        {
                            rejected_ws.push(pb.id.clone());
                            return false;
                        }
                        self.is_fresh(
                            session,
                            already_injected,
                            pb.id.trim(),
                            crate::playbooks::playbook_fingerprint(&pb.context),
                            None,
                        )
                    })
                    .map(|pb| {
                        let summary = crate::playbooks::summarize_recalled_playbook(
                            &pb.id,
                            &pb.name,
                            &pb.context,
                        );
                        (
                            ContextItem::with_id(pb.id.clone(), pb.context.clone()),
                            summary,
                        )
                    })
                    .collect();
                if !rejected_ws.is_empty() {
                    inj.drop_ids(ItemKind::Playbook, DropReason::Workspace, rejected_ws);
                }
                items
            } else {
                self.fetch_rendered_playbooks(
                    &scope.graph,
                    scope.workspace.as_deref(),
                    &res.playbook_ids,
                    already_injected,
                )
                .await
            }
        } else {
            Vec::new()
        };
        inj.drop_ids(
            ItemKind::Playbook,
            DropReason::Dedup,
            res.playbook_ids
                .iter()
                .filter(|pid| {
                    already_injected.contains(pid.trim())
                        && !playbook_items
                            .iter()
                            .any(|(c, _)| c.id.as_deref() == Some(pid.trim()))
                })
                .cloned(),
        );
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::SameSession,
            res.same_session_ids,
        );
        let mut memories = res.memories.unwrap_or_default();
        let min_score = (lookup != Lookup::Rules && self.meta.inject_min_score > 0.0)
            .then_some(self.meta.inject_min_score);
        let apply_selected_filter = constraints_only || min_score.is_some();
        let one_word: HashSet<String> = [
            res.trace.as_ref(),
            user_res.as_ref().and_then(|r| r.trace.as_ref()),
        ]
        .into_iter()
        .flatten()
        .filter(|trace| {
            let one_word_question = trace.query_words == Some(1) && query.trim_end().ends_with('?');
            !constraints_only && !one_word_question
        })
        .flat_map(|trace| &trace.selected)
        .filter(|scored| scored.matched_words == Some(1))
        .map(|scored| scored.id.clone())
        .collect();
        let mut scores: HashMap<String, f64> = HashMap::new();
        if let Some(trace) = &res.trace {
            merge_selected_scores(&mut scores, &trace.selected);
            if apply_selected_filter {
                let (kept, dropped_rel): (Vec<_>, Vec<_>) = memories.into_iter().partition(|m| {
                    scores
                        .get(m.id.as_str())
                        .is_some_and(|&score| min_score.is_none_or(|bar| score >= bar))
                });
                memories = kept;
                inj.drop_ids(
                    ItemKind::Memory,
                    DropReason::Relevance,
                    trace
                        .dropped
                        .iter()
                        .filter(|d| d["reason"] == BELOW_RELEVANCE)
                        .filter_map(|d| d["id"].as_str().map(str::to_owned))
                        .chain(dropped_rel.into_iter().map(|m| m.id)),
                );
            }
        }
        if let Some(user_res) = user_res {
            if let Some(trace) = &user_res.trace {
                merge_selected_scores(&mut scores, &trace.selected);
            }
            let seen: HashSet<String> = memories.iter().map(|m| m.id.clone()).collect();
            let (extra, dropped_rel) =
                user_level_memories(user_res, min_score, apply_selected_filter);
            inj.drop_ids(
                ItemKind::Memory,
                DropReason::Relevance,
                dropped_rel.into_iter().filter(|id| !seen.contains(id)),
            );
            memories.extend(extra.into_iter().filter(|m| !seen.contains(&m.id)));
        }
        let terms = meaningful_words(query);
        let (weak, enough): (Vec<_>, Vec<_>) = memories.into_iter().partition(|m| {
            one_word.contains(&m.id)
                || (lookup == Lookup::Command && !is_about_command(&m.content, &terms))
        });
        memories = enough;
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Relevance,
            weak.into_iter().map(|m| m.id),
        );
        let agent_id = self.sessions.agent_id(session);
        let agent_type = self.sessions.agent_type(session);
        let (in_task, off_task): (Vec<_>, Vec<_>) = memories.into_iter().partition(|m| {
            admits_task_scope(
                m.scope.as_deref(),
                m.thread_id.as_deref(),
                &m.source_sessions,
                session,
            )
        });
        memories = in_task;
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Workspace,
            off_task.into_iter().map(|m| m.id),
        );
        let (admitted, off_role): (Vec<_>, Vec<_>) = memories
            .into_iter()
            .partition(|m| admits_role_for(&m.tags, agent_id.as_deref(), agent_type.as_deref()));
        memories = admitted;
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Role,
            off_role.into_iter().map(|m| m.id),
        );
        let (in_reach, elsewhere): (Vec<_>, Vec<_>) = memories
            .into_iter()
            .partition(|m| admits(m.tags.iter().map(String::as_str), space.as_deref()));
        memories = in_reach;
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Workspace,
            elsewhere.into_iter().map(|m| m.id),
        );
        let recalled_ids: Vec<String> = memories.iter().map(|m| m.id.clone()).collect();
        if let Some(group_ws) = scope.isolated_group_ws.as_deref() {
            memories = filter_group_memories(&self.client, &scope.graph, group_ws, memories).await;
        } else if allow_group_dm {
            memories = filter_other_group_memories(memories, scope.workspace.as_deref());
        }
        let kept_ids: HashSet<&str> = memories.iter().map(|m| m.id.as_str()).collect();
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Workspace,
            recalled_ids
                .iter()
                .filter(|mid| !kept_ids.contains(mid.as_str()))
                .cloned(),
        );
        if self.meta.strict_workspace && !allow_group_dm && scope.isolated_group_ws.is_none() {
            let (ws_ok, ws_off): (Vec<_>, Vec<_>) = memories
                .into_iter()
                .partition(|m| rules::admits_constraint_workspace(m, scope.workspace.as_deref()));
            memories = ws_ok;
            inj.drop_ids(
                ItemKind::Memory,
                DropReason::Workspace,
                ws_off.into_iter().map(|m| m.id),
            );
        }
        let cwd = self
            .sessions
            .workspace_path(session)
            .map(std::path::PathBuf::from);
        let anchors: Vec<crate::anchors::Anchor> = memories
            .iter()
            .filter(|m| {
                !m.code_paths.is_empty()
                    && crate::anchors::repo_anchor_applies(
                        m.workspace.as_deref(),
                        &m.content,
                        scope.workspace.as_deref(),
                        cwd.as_deref(),
                    )
            })
            .map(memory_anchor)
            .collect();
        let repo_items: Vec<(String, String)> = memories
            .iter()
            .filter(|m| {
                crate::anchors::repo_anchor_applies(
                    m.workspace.as_deref(),
                    &m.content,
                    scope.workspace.as_deref(),
                    cwd.as_deref(),
                )
            })
            .map(|m| (m.id.clone(), m.content.clone()))
            .collect();
        let (code_stale, repo_stale) = match cwd {
            Some(cwd) if !anchors.is_empty() || !repo_items.is_empty() => {
                let cache = Arc::clone(&self.anchors);
                tokio::task::spawn_blocking(move || {
                    let code_stale = if anchors.is_empty() {
                        Vec::new()
                    } else {
                        crate::anchors::check(&cache, &cwd, &anchors)
                    };
                    let code_ids: HashSet<&str> =
                        code_stale.iter().map(|(id, _)| id.as_str()).collect();
                    let repo_items: Vec<(String, String)> = repo_items
                        .into_iter()
                        .filter(|(id, _)| !code_ids.contains(id.as_str()))
                        .collect();
                    let repo_stale = if repo_items.is_empty() {
                        Vec::new()
                    } else {
                        crate::anchors::check_repo_refs(&cache, &cwd, &repo_items)
                    };
                    (code_stale, repo_stale)
                })
                .await
                .unwrap_or_default()
            }
            _ => (Vec::new(), Vec::new()),
        };
        let stale_ids: HashSet<&str> = code_stale
            .iter()
            .chain(repo_stale.iter())
            .map(|(id, _)| id.as_str())
            .collect();
        let dropped_ids: Vec<String> = memories
            .iter()
            .filter(|m| stale_ids.contains(m.id.as_str()))
            .map(|m| m.id.clone())
            .collect();
        memories.retain(|m| !stale_ids.contains(m.id.as_str()));
        inj.drop_ids(ItemKind::Memory, DropReason::Stale, dropped_ids);
        if !code_stale.is_empty() {
            let client = self.client.clone();
            let graph = scope.graph.clone();
            tokio::spawn(async move { mark_stale(&client, &graph, code_stale).await });
        }
        let now_secs = crate::usefulness::now_secs();
        self.usefulness
            .sync_pinned_batch(memories.iter().map(|m| (m.id.as_str(), m.pinned)));
        inj.mark_pinned(memories.iter().filter(|m| m.pinned).map(|m| m.id.clone()));
        let mut penalties: HashMap<String, f64> = HashMap::new();
        let mut penalized_dropped: Vec<String> = Vec::new();
        memories.retain(|m| {
            let factor = self.usefulness.penalty_factor(&m.id, m.pinned, now_secs);
            if factor < 1.0 {
                penalties.insert(m.id.clone(), factor);
                if let Some(score) = scores.get_mut(&m.id) {
                    *score *= factor;
                    if let Some(bar) = min_score
                        && *score < bar
                    {
                        penalized_dropped.push(m.id.clone());
                        return false;
                    }
                }
            }
            true
        });
        inj.drop_ids(ItemKind::Memory, DropReason::Relevance, penalized_dropped);
        if !penalties.is_empty() {
            memories = sort_candidates_by_score_and_penalty(memories, &scores, &penalties);
        }
        let mut playbook_items = playbook_items;
        if playbook_items.len() > 1 {
            let mut indexed: Vec<(usize, f64, (ContextItem, String))> = playbook_items
                .into_iter()
                .enumerate()
                .map(|(idx, pair)| {
                    let factor = pair.0.id.as_deref().map_or(1.0, |id| {
                        self.usefulness.penalty_factor(id, false, now_secs)
                    });
                    (idx, factor, pair)
                })
                .collect();
            indexed.sort_by(|(ia, fa, _), (ib, fb, _)| fb.total_cmp(fa).then_with(|| ia.cmp(ib)));
            playbook_items = indexed.into_iter().map(|(_, _, pair)| pair).collect();
        }
        let recalled_mem_ids: Vec<String> = memories.iter().map(|m| m.id.clone()).collect();
        let memory_items: Vec<ContextItem> = memories
            .into_iter()
            .filter(|m| {
                !constraints_only
                    || m.category
                        .as_deref()
                        .is_some_and(|c| CONSTRAINT_CATEGORIES.contains(&c))
            })
            .map(|m| {
                let content = format_recalled_memory(&m);
                ContextItem::with_id(m.id, content)
            })
            .filter(|item| {
                item.id.as_deref().is_some_and(|id| {
                    self.is_fresh(
                        session,
                        already_injected,
                        id.trim(),
                        content_fingerprint(&item.content),
                        scores.get(id.trim()).copied(),
                    )
                })
            })
            .collect();
        inj.drop_ids(
            ItemKind::Memory,
            DropReason::Dedup,
            recalled_mem_ids.into_iter().filter(|mid| {
                already_injected.contains(mid.trim())
                    && !memory_items.iter().any(|c| c.id.as_deref() == Some(mid))
            }),
        );
        Ok((playbook_items, memory_items, scores))
    }

    pub(super) fn on_agent_started(
        &self,
        params: &AgentStartedParams,
        workspace: Option<Workspace>,
    ) {
        self.record_session_metadata(&params.session_id, workspace, None);
        self.record_child_agent(
            &params.session_id,
            params.agent.id.as_deref(),
            params.agent.name.as_deref(),
        );
    }

    fn is_child_event(
        &self,
        session: &str,
        agent_id: Option<&str>,
        scope: Option<&SessionScope>,
        structured: Option<&Value>,
    ) -> bool {
        if structured
            .and_then(|v| v.get("subagentEvent"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return true;
        }
        let is_separate_subagent = scope
            .is_some_and(|sc| sc.is_subagent || sc.parent_session_id.is_some())
            || structured.is_some_and(|v| {
                v.get("isSubagent").and_then(Value::as_bool) == Some(true)
                    || v.get("parentSessionId")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
            });
        if is_separate_subagent {
            return false;
        }
        if self.sessions.is_child_agent(session, agent_id) {
            return true;
        }
        let scope_child = scope.is_some_and(|sc| {
            !sc.is_subagent
                && sc.parent_session_id.is_none()
                && sc.agent_type.is_some()
                && sc
                    .agent_id
                    .as_deref()
                    .is_some_and(|a| !a.trim().is_empty() && a.trim() != session.trim())
        });
        let has_agent_type = structured
            .and_then(|v| v.get("agentType"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let typed_agent_id = has_agent_type
            && agent_id.is_some_and(|a| !a.trim().is_empty() && a.trim() != session.trim());
        (scope_child || typed_agent_id) && !self.sessions.is_subagent(session)
    }

    pub(super) fn record_event_metadata_checking_child(
        &self,
        session: &str,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        agent_id: Option<&str>,
        structured: Option<&Value>,
    ) -> bool {
        let resolved_ws =
            merge_workspaces(workspace, structured.and_then(Workspace::from_structured));
        let child_event = self.is_child_event(session, agent_id, scope.as_ref(), structured);
        if child_event {
            self.record_session_metadata(session, resolved_ws, None);
        } else {
            let structured_scope =
                structured.and_then(|v| SessionScope::from_value(v, Some(session)));
            let merged_scope = merge_scopes(scope, structured_scope);
            self.record_session_metadata(
                session,
                resolved_ws,
                scope_with_agent(merged_scope, agent_id),
            );
        }
        child_event
    }

    fn record_child_agent(
        &self,
        parent_session_id: &str,
        child_agent_id: Option<&str>,
        child_agent_type: Option<&str>,
    ) {
        self.sessions
            .record_child_agent(parent_session_id, child_agent_id, child_agent_type);
    }

    fn record_session_metadata(
        &self,
        session: &str,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        let existed = self.sessions.contains(session);
        let prev_scope = existed.then(|| self.current_curator_scope(session));
        let prev_group = existed && self.sessions.is_group(session);
        let prev_agent = existed.then(|| {
            (
                self.sessions.agent_id(session),
                self.sessions.agent_type(session),
            )
        });
        self.sessions.merge_scope(session, scope);
        if let Some(w) = workspace {
            self.sessions.set_workspace(session, Some(w));
        }
        if let Some(old_scope) = prev_scope {
            let next_scope = self.current_curator_scope(session);
            let next_group = self.sessions.is_group(session);
            let next_agent = (
                self.sessions.agent_id(session),
                self.sessions.agent_type(session),
            );
            if old_scope != next_scope
                || prev_group != next_group
                || prev_agent.as_ref() != Some(&next_agent)
            {
                self.curator.clear_session(session);
                self.sessions.clear_failure_state(session);
                self.sessions.clear_playbook_tracking(session);
            }
        }
    }

    async fn fetch_active_playbooks(
        &self,
        http: &reqwest::Client,
        graph: &str,
        workspace: Option<&str>,
    ) -> Vec<Value> {
        let base = self.meta.server_url.trim_end_matches('/');
        let Ok(mut url) = url::Url::parse(&format!("{base}/v1/internal/graphs/{graph}/playbooks"))
        else {
            return Vec::new();
        };
        url.query_pairs_mut()
            .append_pair("lifecycle", "active")
            .append_pair("limit", "200");
        if let Some(ws) = workspace {
            url.query_pairs_mut().append_pair("workspace", ws);
        }
        let limit = std::time::Duration::from_secs(1);
        let req = self.meta.token.send(http.get(url).timeout(limit));
        let Ok(Ok(resp)) = tokio::time::timeout(limit, req).await else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(mut doc) = resp.json::<Value>().await else {
            return Vec::new();
        };
        match doc.get_mut("playbooks").map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        }
    }

    async fn graph_playbooks(
        &self,
        http: &reqwest::Client,
        graph: &str,
        workspace: Option<&str>,
    ) -> (Vec<Value>, Vec<Value>) {
        let (scoped, all) = match workspace {
            Some(w) => {
                tokio::join!(
                    self.fetch_active_playbooks(http, graph, Some(w)),
                    self.fetch_active_playbooks(http, graph, None)
                )
            }
            None => (
                Vec::new(),
                self.fetch_active_playbooks(http, graph, None).await,
            ),
        };
        let global = all
            .into_iter()
            .filter(|pb| {
                pb.get("workspace")
                    .and_then(Value::as_str)
                    .is_none_or(|w| w.trim().is_empty())
            })
            .collect();
        (scoped, global)
    }

    async fn recall_decisions(
        &self,
        graph: &str,
        req: &Recall,
        session: &str,
        agent_id: Option<&str>,
        agent_type: Option<&str>,
    ) -> (Vec<superaligned::RecalledMemory>, bool) {
        let graphs = self.client.graphs();
        match tokio::time::timeout(SESSION_INDEX_TIMEOUT, graphs.recall(graph, req)).await {
            Ok(Ok(res)) => {
                let degraded = res.telemetry.is_some_and(|t| t.vector_degraded);
                let decisions = res
                    .memories
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|m| {
                        m.category.as_deref() == Some("decision")
                            && admits_task_scope(
                                m.scope.as_deref(),
                                m.thread_id.as_deref(),
                                &m.source_sessions,
                                session,
                            )
                            && admits_role_for(&m.tags, agent_id, agent_type)
                    })
                    .collect();
                (decisions, degraded)
            }
            _ => (Vec::new(), false),
        }
    }

    async fn playbook_index(&self, session: &str) -> (Option<ContextItem>, bool) {
        let Some(http) = self.playbook_http.as_ref() else {
            return (None, false);
        };
        let scope = self.resolve_recall_scope(session);
        let ws = scope
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty());
        let default_graph = self.routes.default_graph.as_str();
        let extra = (!scope.is_group && scope.graph != default_graph).then_some(default_graph);
        let agent_id = self.sessions.agent_id(session);
        let agent_type = self.sessions.agent_type(session);
        let agent_role = self.sessions.agent_role(session);
        let dec_req = ws.filter(|_| !scope.is_group).map(|w| {
            let mut req = apply_recall_workspace_scope(
                Recall::new(format!("workspace {w} decisions"))
                    .limit(8)
                    .budget_tokens(400)
                    .session_key(session)
                    .include_source(false)
                    .include_context(false)
                    .include_playbooks(false)
                    .with_memories(true),
                Some(w),
                None,
                false,
                self.meta.strict_workspace,
            );
            if let Some(harness) = self.sessions.harness(session) {
                req = req.agent(harness);
            }
            if let Some(role) = agent_role.as_deref() {
                req = req.agent_id(role);
            }
            req
        });
        let (
            (scoped, global),
            (extra_scoped, extra_global),
            (routed_dec, routed_degraded),
            (extra_dec, extra_degraded),
        ) = tokio::join!(
            self.graph_playbooks(http, &scope.graph, ws),
            async {
                match extra {
                    Some(g) => self.graph_playbooks(http, g, ws).await,
                    None => (Vec::new(), Vec::new()),
                }
            },
            async {
                match &dec_req {
                    Some(r) => {
                        self.recall_decisions(
                            &scope.graph,
                            r,
                            session,
                            agent_id.as_deref(),
                            agent_type.as_deref(),
                        )
                        .await
                    }
                    None => (Vec::new(), false),
                }
            },
            async {
                match (&dec_req, extra) {
                    (Some(r), Some(g)) => {
                        self.recall_decisions(
                            g,
                            r,
                            session,
                            agent_id.as_deref(),
                            agent_type.as_deref(),
                        )
                        .await
                    }
                    _ => (Vec::new(), false),
                }
            }
        );
        let degraded = routed_degraded || extra_degraded;
        if degraded {
            crate::log_line!("superaligned-worker: warn: {EMBEDDINGS_DEGRADED_WARNING}");
        }
        let scoped = [scoped, extra_scoped].concat();
        let global = [global, extra_global].concat();
        if self.holdout(session) != Some(true) {
            let all_pb_ids: Vec<String> = scoped
                .iter()
                .chain(&global)
                .filter_map(|pb| pb.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect();
            if !all_pb_ids.is_empty() {
                self.sessions.record_indexed_playbooks(session, all_pb_ids);
            }
        }
        let space = self.sessions.space(session);
        let decisions: Vec<(&str, &str)> = routed_dec
            .iter()
            .chain(&extra_dec)
            .filter(|m| admits(m.tags.iter().map(String::as_str), space.as_deref()))
            .map(|m| (m.id.as_str(), m.content.as_str()))
            .collect();
        let item = crate::playbooks::render_playbook_index(ws, &scoped, &global, &decisions).map(
            |(content, _)| ContextItem {
                id: Some("superaligned-playbook-index".to_owned()),
                content,
            },
        );
        (item, degraded)
    }

    async fn list_rules(&self, graphs: &[&str], workspace: Option<&str>) -> Vec<GraphNodeRecord> {
        let mut pages = tokio::task::JoinSet::new();
        for graph in graphs {
            for query in rules::queries(workspace) {
                let client = self.client.clone();
                let graph = (*graph).to_owned();
                pages.spawn(async move {
                    let graphs = client.graphs();
                    tokio::time::timeout(SESSION_INDEX_TIMEOUT, graphs.query(&graph, &query)).await
                });
            }
        }
        let mut nodes = Vec::new();
        while let Some(page) = pages.join_next().await {
            if let Ok(Ok(Ok(list))) = page {
                nodes.extend(list.nodes);
            }
        }
        nodes
    }

    async fn stale_rules(
        &self,
        session: &str,
        workspace: Option<&str>,
        rules: &[rules::Rule],
    ) -> HashSet<String> {
        let Some(cwd) = self
            .sessions
            .workspace_path(session)
            .map(std::path::PathBuf::from)
        else {
            return HashSet::new();
        };
        let items: Vec<(String, String)> = rules
            .iter()
            .map(|rule| &rule.memory)
            .filter(|m| {
                crate::anchors::repo_anchor_applies(
                    m.workspace.as_deref(),
                    &m.content,
                    workspace,
                    Some(&cwd),
                )
            })
            .map(|m| (m.id.clone(), m.content.clone()))
            .collect();
        if items.is_empty() {
            return HashSet::new();
        }
        let cache = Arc::clone(&self.anchors);
        tokio::task::spawn_blocking(move || crate::anchors::check_repo_refs(&cache, &cwd, &items))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    }

    async fn session_rules(&self, session: &str) -> Option<ContextItem> {
        let scope = self.resolve_recall_scope(session);
        if scope.is_group || self.meta.inject_max_items == 0 || self.meta.inject_max_tokens == 0 {
            return None;
        }
        let workspace = scope
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|w| !w.is_empty());
        let default_graph = self.routes.default_graph.as_str();
        let mut graphs = vec![scope.graph.as_str(), default_graph];
        graphs.dedup();
        let started = std::time::Instant::now();
        let nodes = self.list_rules(&graphs, workspace).await;
        let mut inj = Injection::default();
        inj.set_recall_ms(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        let agent_id = self.sessions.agent_id(session);
        let agent_type = self.sessions.agent_type(session);
        let space = self.sessions.space(session);
        let reader = rules::Reader {
            workspace,
            agent_id: agent_id.as_deref(),
            agent_type: agent_type.as_deref(),
            space: space.as_deref(),
        };
        let already = self.effective_injected_ids(session);
        let mut chosen = rules::choose(nodes, reader);
        let stale = self.stale_rules(session, workspace, &chosen).await;
        chosen
            .retain(|rule| !stale.contains(&rule.memory.id) && !already.contains(&rule.memory.id));
        let now_secs = crate::usefulness::now_secs();
        self.usefulness.sync_pinned_batch(
            chosen
                .iter()
                .map(|rule| (rule.memory.id.as_str(), rule.memory.pinned)),
        );
        let (chosen, suppressed) = rules::suppress_cooling_down(chosen, &self.usefulness, now_secs);
        inj.drop_ids(ItemKind::Memory, DropReason::Relevance, suppressed);
        inj.mark_pinned(
            chosen
                .iter()
                .filter(|rule| rule.memory.pinned)
                .map(|rule| rule.memory.id.clone()),
        );
        let Some((content, shown)) = rules::render(workspace, &chosen) else {
            self.report_injection(session, "SessionStart", &inj);
            return None;
        };
        let items: Vec<ContextItem> = shown
            .into_iter()
            .map(|(id, entry)| ContextItem::with_id(id, entry))
            .collect();
        inj.add(ItemKind::Memory, &items);
        self.mark_delivered_ids(session, items.into_iter().filter_map(|item| item.id));
        self.report_injection(session, "SessionStart", &inj);
        Some(ContextItem::with_id(
            "superaligned-rules".to_owned(),
            content,
        ))
    }

    async fn on_session_started(
        &self,
        params: &SessionStartedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        allow_drain: bool,
        allow_curate: bool,
    ) -> ContextReply {
        let id = params.session_id.as_str();
        self.record_session_metadata(
            id,
            workspace,
            scope_with_agent_and_parent(
                scope,
                params.agent_id.as_deref(),
                params.parent_session_id.as_deref(),
            ),
        );
        let mut context = Vec::new();
        let mut warnings = Vec::new();
        if allow_drain
            && (self.meta.session_instructions
                || self.meta.session_rules
                || self.meta.playbook_index)
            && self.sessions.claim_orientation(id)
        {
            if self.meta.session_instructions {
                let ws = self.sessions.effective_workspace(id);
                context.push(ContextItem {
                    id: Some("superaligned-orientation".to_owned()),
                    content: render_session_orientation(ws.as_deref()),
                });
            }
            let (rules, (index, degraded)) = tokio::join!(
                async {
                    if self.meta.session_rules {
                        self.session_rules(id).await
                    } else {
                        None
                    }
                },
                async {
                    if self.meta.playbook_index {
                        self.playbook_index(id).await
                    } else {
                        (None, false)
                    }
                }
            );
            context.extend(rules);
            context.extend(index);
            if degraded {
                warnings.push(EMBEDDINGS_DEGRADED_WARNING.to_owned());
            }
        }
        if allow_drain {
            let (curated, _) = self.drain_outbox_for(
                id,
                self.meta.inject_max_items,
                self.meta.inject_max_tokens,
                MAX_BYTES,
            );
            self.report_drained(id, "SessionStart", &curated);
            context.extend(curated);
        }
        if allow_curate {
            let query = if let Some(ws) = self.sessions.effective_workspace(id) {
                format!("workspace {ws} conventions architecture decisions preferences")
            } else if let Some(agent) = self.sessions.agent_id(id) {
                format!("agent {agent} conventions decisions preferences")
            } else {
                "session start conventions decisions preferences".to_owned()
            };
            self.curate(id, CuratorTriggerKind::SessionStart, query);
        }
        ContextReply {
            context: self.withhold(id, context),
            warnings,
            notices: Vec::new(),
        }
    }

    async fn on_input_submitted(
        &self,
        params: &InputSubmittedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        capture_only: bool,
        allow_curate: bool,
    ) -> ContextReply {
        let mut inj = Injection::default();
        let (mut reply, checked) = tokio::join!(
            biased;
            self.input_submitted_context(
                params,
                workspace,
                scope,
                capture_only,
                allow_curate,
                &mut inj,
            ),
            self.check_replaced(params, capture_only),
        );
        let id = params.session_id.as_str();
        self.report_injection(id, "UserPromptSubmit", &inj);
        if inj.is_degraded() {
            reply.warnings.push(EMBEDDINGS_DEGRADED_WARNING.to_owned());
        }
        ContextReply {
            context: self.withhold(id, reply.context),
            warnings: reply.warnings,
            notices: self.replaced.claim(checked),
        }
    }

    fn claim_playbook_nudge_item(&self, session: &str, child_event: bool) -> Option<ContextItem> {
        if child_event
            || self.sessions.space(session).is_some()
            || self.holdout(session) == Some(true)
        {
            return None;
        }
        let ids = self.sessions.claim_playbook_nudge(session);
        (!ids.is_empty()).then(|| {
            ContextItem::with_id(
                "superaligned-playbook-nudge".to_owned(),
                format_playbook_nudge(&ids),
            )
        })
    }

    fn recall_failure_reply(err: &superaligned::Error) -> ContextReply {
        crate::log_line!("superaligned-worker: recall: {err}");
        let how = if err.kind() == ErrorKind::Timeout {
            "timed out"
        } else {
            "failed"
        };
        ContextReply {
            warnings: vec![format!("recall {how}, no memory for this prompt")],
            ..ContextReply::default()
        }
    }

    async fn input_submitted_context(
        &self,
        params: &InputSubmittedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        capture_only: bool,
        allow_curate: bool,
        inj: &mut Injection,
    ) -> ContextReply {
        let id = params.session_id.as_str();
        self.note_space(id, params.structured_content.as_ref());
        let child_event = self.record_event_metadata_checking_child(
            id,
            workspace,
            scope,
            params.agent_id.as_deref(),
            params.structured_content.as_ref(),
        );
        let skip_recall = capture_only
            || params
                .structured_content
                .as_ref()
                .is_some_and(is_capture_only_value);
        let invocation_num = params
            .structured_content
            .as_ref()
            .and_then(|v| v.get("invocationNum"))
            .and_then(Value::as_u64);
        if invocation_num.is_some_and(|n| n > 0) {
            if skip_recall || !self.meta.mid_turn_injection {
                return ContextReply::default();
            }
            return self.drain_pending_reply(id, child_event, inj);
        }

        let prompt = prompt(params);
        let is_antigravity_continuation = invocation_num.is_some()
            || self
                .sessions
                .harness(id)
                .is_some_and(|h| h.eq_ignore_ascii_case("antigravity"));
        if is_antigravity_continuation
            && !child_event
            && !prompt.trim().is_empty()
            && !is_synthetic_harness_payload(&prompt)
            && !self
                .sessions
                .record_prompt_hash(id, session::prompt_hash(&prompt))
        {
            if skip_recall || !self.meta.mid_turn_injection {
                return ContextReply::default();
            }
            return self.drain_pending_reply(id, child_event, inj);
        }
        if !is_synthetic_harness_payload(&prompt) {
            self.usage.prompt(id);
        }
        if skipped_capture(&prompt) {
            if skip_recall || is_synthetic_harness_payload(&prompt) {
                return ContextReply::default();
            }
            return self.drain_pending_reply(id, child_event, inj);
        }
        let scrubbed_prompt = crate::scrub::scrub_text(&prompt);
        if !child_event || self.meta.capture_subagents {
            self.capture(id, "user", scrubbed_prompt.clone());
        }
        self.sessions.push_context(id, "user", &scrubbed_prompt);
        self.sessions.next_turn(id);
        if skip_recall {
            return ContextReply::default();
        }
        let mut reply = if skipped_recall(&prompt) {
            self.drain_pending_reply(id, child_event, inj)
        } else {
            let mut context = Vec::new();
            let mut warnings = Vec::new();
            if self.meta.include_playbooks {
                if self.meta.inject_max_items > 0
                    && self.meta.inject_max_tokens > 0
                    && MAX_BYTES >= 2
                {
                    let already = self.effective_injected_ids(id);
                    match self
                        .recall_candidates(
                            id,
                            &scrubbed_prompt,
                            self.meta
                                .inject_max_tokens
                                .saturating_add(self.meta.inject_playbook_max_tokens),
                            &already,
                            inj,
                            Lookup::Prompt,
                        )
                        .await
                    {
                        Ok((playbook_entries, memory_items, scores)) => {
                            let mut packed_pbs = self.pack_and_record_playbooks(
                                id,
                                child_event,
                                playbook_entries,
                                self.meta.inject_playbook_max_tokens,
                                MAX_BYTES,
                                inj,
                            );
                            let selected_pb_ids: HashSet<String> = packed_pbs
                                .iter()
                                .filter_map(|c| c.id.as_deref().map(|s| s.trim().to_owned()))
                                .collect();
                            let used_pb_tokens: usize =
                                packed_pbs.iter().map(|c| estimate_tokens(&c.content)).sum();
                            let rem_pb_tokens = self
                                .meta
                                .inject_playbook_max_tokens
                                .saturating_sub(used_pb_tokens);
                            let mut mem_max_bytes = remaining_bytes_after(&packed_pbs, MAX_BYTES);
                            let mut mem_context = Vec::new();

                            let (rem_items, rem_tokens, rem_bytes) = remaining_budget(
                                &mem_context,
                                self.meta.inject_max_items,
                                self.meta.inject_max_tokens,
                                mem_max_bytes,
                            );
                            if rem_items > 0 && rem_tokens > 0 && rem_bytes >= 2 {
                                let (failure_pbs, drained) = self.drain_pending_context(
                                    id,
                                    child_event,
                                    DrainBudget {
                                        max_items: rem_items,
                                        max_tokens: rem_tokens,
                                        max_bytes: mem_max_bytes,
                                    },
                                    rem_pb_tokens,
                                    &selected_pb_ids,
                                    inj,
                                );
                                if !failure_pbs.is_empty() {
                                    packed_pbs.extend(failure_pbs);
                                    mem_max_bytes = remaining_bytes_after(&packed_pbs, MAX_BYTES);
                                }
                                mem_context.extend(drained);
                            }

                            let (rem_items, rem_tokens, rem_bytes) = remaining_budget(
                                &mem_context,
                                self.meta.inject_max_items,
                                self.meta.inject_max_tokens,
                                mem_max_bytes,
                            );
                            if rem_items > 0 && rem_tokens > 0 && rem_bytes >= 2 {
                                let already_after = self.effective_injected_ids(id);
                                let reply_ids: HashSet<&str> = mem_context
                                    .iter()
                                    .chain(packed_pbs.iter())
                                    .filter_map(|c| c.id.as_deref().map(str::trim))
                                    .collect();
                                let (filtered_mems, deduped): (Vec<ContextItem>, Vec<ContextItem>) =
                                    memory_items.into_iter().partition(|item| {
                                        item.id.as_deref().is_some_and(|mid| {
                                            let trimmed = mid.trim();
                                            !reply_ids.contains(trimmed)
                                                && (already.contains(trimmed)
                                                    || !already_after.contains(trimmed))
                                        })
                                    });
                                inj.drop_ids(
                                    ItemKind::Memory,
                                    DropReason::Dedup,
                                    deduped.into_iter().filter_map(|c| c.id),
                                );
                                let (packed_mems, mem_drops) =
                                    pack_tracked(filtered_mems, rem_items, rem_tokens, rem_bytes);
                                record_drops(inj, ItemKind::Memory, mem_drops);
                                inj.add(ItemKind::Memory, &packed_mems);
                                self.mark_delivered(
                                    id,
                                    delivered_marks(&packed_mems, content_fingerprint, &scores),
                                );
                                mem_context.extend(packed_mems);
                            } else {
                                inj.drop_ids(
                                    ItemKind::Memory,
                                    DropReason::Budget,
                                    memory_items.into_iter().filter_map(|c| c.id),
                                );
                            }
                            context.extend(packed_pbs);
                            context.extend(mem_context);
                        }
                        Err(e) => warnings = Self::recall_failure_reply(&e).warnings,
                    }
                }
            } else {
                let (failure_pbs, drained) = self.drain_pending_context(
                    id,
                    child_event,
                    DrainBudget {
                        max_items: self.meta.inject_max_items,
                        max_tokens: self.meta.inject_max_tokens,
                        max_bytes: MAX_BYTES,
                    },
                    self.meta.inject_playbook_max_tokens,
                    &HashSet::new(),
                    inj,
                );
                let mem_max_bytes = remaining_bytes_after(&failure_pbs, MAX_BYTES);
                context.extend(drained);
                let (rem_items, rem_tokens, rem_bytes) = remaining_budget(
                    &context,
                    self.meta.inject_max_items,
                    self.meta.inject_max_tokens,
                    mem_max_bytes,
                );
                if rem_items > 0 && rem_tokens > 0 && rem_bytes >= 2 {
                    let already = self.effective_injected_ids(id);
                    match self
                        .recall_candidates(
                            id,
                            &scrubbed_prompt,
                            rem_tokens,
                            &already,
                            inj,
                            Lookup::Prompt,
                        )
                        .await
                    {
                        Ok((_, memory_items, scores)) => {
                            let reply_ids: HashSet<&str> = context
                                .iter()
                                .chain(failure_pbs.iter())
                                .filter_map(|c| c.id.as_deref().map(str::trim))
                                .collect();
                            let (filtered_mems, deduped): (Vec<ContextItem>, Vec<ContextItem>) =
                                memory_items.into_iter().partition(|item| {
                                    item.id
                                        .as_deref()
                                        .is_some_and(|mid| !reply_ids.contains(mid.trim()))
                                });
                            inj.drop_ids(
                                ItemKind::Memory,
                                DropReason::Dedup,
                                deduped.into_iter().filter_map(|c| c.id),
                            );
                            let (packed_mems, mem_drops) =
                                pack_tracked(filtered_mems, rem_items, rem_tokens, rem_bytes);
                            record_drops(inj, ItemKind::Memory, mem_drops);
                            inj.add(ItemKind::Memory, &packed_mems);
                            self.mark_delivered(
                                id,
                                delivered_marks(&packed_mems, content_fingerprint, &scores),
                            );
                            context.extend(packed_mems);
                        }
                        Err(e) => warnings = Self::recall_failure_reply(&e).warnings,
                    }
                }
                if !failure_pbs.is_empty() {
                    let mut combined = failure_pbs;
                    combined.extend(context);
                    context = combined;
                }
            }
            if allow_curate && warnings.is_empty() {
                let query = self.sessions.query(id, &scrubbed_prompt);
                self.curate(id, CuratorTriggerKind::Prompt, query);
            }
            ContextReply {
                context,
                warnings,
                ..ContextReply::default()
            }
        };
        if let Some(nudge) = self.claim_playbook_nudge_item(id, child_event) {
            reply.context.push(nudge);
        }
        reply
    }

    async fn on_tool_requested(
        &self,
        params: &ToolRequestedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        allow_drain: bool,
    ) -> ToolGuardReply {
        let id = params.session_id.as_str();
        let child_event = self.record_event_metadata_checking_child(
            id,
            workspace,
            scope,
            params.agent_id.as_deref(),
            None,
        );
        if self.meta.usefulness_signal && self.holdout(id) != Some(true) {
            self.usefulness
                .record_tool(id, &params.call.name, Some(&params.call.arguments));
        }
        if child_event || !allow_drain || !self.meta.mid_turn_injection {
            return ToolGuardReply::default();
        }
        let pretool_cap = self.meta.pretool_max_injections;
        if pretool_cap > 0 && self.sessions.pretool_injections(id) >= pretool_cap {
            return ToolGuardReply::default();
        }
        let (mut context, _) = self.drain_outbox_for(
            id,
            self.meta.inject_max_items,
            self.meta.inject_max_tokens,
            MAX_BYTES,
        );
        let mut inj = Injection::default();
        inj.add(ItemKind::Curator, &context);
        let args = Some(&params.call.arguments);
        let (rem_items, rem_tokens, rem_bytes) = remaining_budget(
            &context,
            self.meta.inject_max_items,
            self.meta.inject_max_tokens,
            MAX_BYTES,
        );
        if rem_items > 0
            && rem_tokens > 0
            && rem_bytes >= 2
            && wants_constraints(&params.call.name, args)
        {
            let is_shell = is_shell_tool(&params.call.name);
            let action = is_shell.then(|| call_action(args)).flatten();
            let seen = self.effective_injected_ids(id);
            let cmd = COMMAND_KEYS.iter().find_map(|k| arg(args, k));
            let (lookup, max_items) = if is_shell && action.is_none() {
                (Lookup::Command, rem_items.min(MAX_COMMAND_ITEMS))
            } else {
                (Lookup::Rules, rem_items)
            };
            let query = match &action {
                Some((_, q)) => q.clone(),
                None if is_shell => command_terms(cmd.unwrap_or_default()),
                None => call_terms(args),
            };
            match self
                .recall_candidates(id, &query, rem_tokens, &seen, &mut inj, lookup)
                .await
            {
                Ok((_, mems, scores)) => {
                    let (packed, drops) = pack_tracked(mems, max_items, rem_tokens, rem_bytes);
                    record_drops(&mut inj, ItemKind::Memory, drops);
                    inj.add(ItemKind::Memory, &packed);
                    let marks = delivered_marks(&packed, content_fingerprint, &scores);
                    self.mark_delivered(id, marks);
                    context.extend(packed);
                }
                Err(e) => crate::log_line!("superaligned-worker: aclp: recall: {e}"),
            }
        }
        if !context.is_empty() {
            self.sessions.record_pretool_injection(id);
        }
        self.report_injection(id, "PreToolUse", &inj);
        ToolGuardReply {
            decision: None,
            reason: None,
            context: self.withhold(id, context),
        }
    }

    async fn on_tool_finished(
        &self,
        params: &ToolFinishedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        allow_drain: bool,
        allow_curate: bool,
    ) -> ContextReply {
        let id = params.session_id.as_str();
        let structured = tool_outcome_structured(&params.outcome);
        self.note_space(id, structured);
        let child_event = self.record_event_metadata_checking_child(
            id,
            workspace,
            scope,
            params.agent_id.as_deref(),
            structured,
        );
        if let ToolCompletion::Succeeded { output } = &params.outcome
            && !child_event
            && self.holdout(id) != Some(true)
            && let Some((canonical, inner)) =
                unwrap_superaligned_mcp_call(&params.call.name, params.call.arguments.as_ref())
        {
            match canonical {
                "list"
                    if arg(Some(inner), "type")
                        .is_some_and(|t| t.trim().eq_ignore_ascii_case("playbook")) =>
                {
                    let listed_ids = output_listed_playbook_ids(output.as_ref());
                    if !listed_ids.is_empty() {
                        self.sessions.record_indexed_playbooks(id, listed_ids);
                    }
                }
                "get" => {
                    if let Some(target_id) = arg(Some(inner), "id")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && (target_id.starts_with("pb-")
                            || self.sessions.is_indexed_playbook(id, target_id)
                            || output_is_playbook_node(output.as_ref()))
                    {
                        self.sessions
                            .record_delivered_playbooks(id, [target_id.to_owned()], true);
                    }
                }
                "playbook_report" => {
                    if let Some(target_id) = arg(Some(inner), "id")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        self.sessions.mark_playbook_reported(id, target_id);
                        if self.meta.usefulness_signal
                            && self.holdout(id) != Some(true)
                            && !arg(Some(inner), "outcome")
                                .is_some_and(|o| o.trim().eq_ignore_ascii_case("failed"))
                        {
                            self.usefulness
                                .record_used(target_id, crate::usefulness::now_secs());
                        }
                    }
                }
                _ => {}
            }
        }
        let is_failure = matches!(params.outcome, ToolCompletion::Failed { .. });
        let preserve_build_test = is_failure
            || self.sessions.has_delivered_playbooks(id)
            || self.sessions.has_recent_tool_failure(id);
        if is_failure {
            self.sessions.record_tool_failure(id);
        }
        self.usage.tool(
            id,
            &params.call.name,
            params.call.arguments.as_ref(),
            is_failure,
        );
        if self.meta.usefulness_signal && self.holdout(id) != Some(true) {
            self.usefulness
                .record_tool(id, &params.call.name, params.call.arguments.as_ref());
        }
        let captured_text =
            tool_text_in_context(params, &self.meta.capture_tools, preserve_build_test);
        if let Some(t) = &captured_text
            && (!child_event || self.meta.capture_subagents)
        {
            self.capture(id, "assistant", t.clone());
        }
        let failed_error = match &params.outcome {
            ToolCompletion::Failed { error, .. } => Some(
                error
                    .as_ref()
                    .map(|e| e.message.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("tool failed"),
            ),
            _ => None,
        };
        let signal_text = match (&captured_text, failed_error) {
            (Some(t), Some(err)) => {
                if t.contains("\nerror: ") {
                    Some(t.clone())
                } else {
                    Some(format!("{t}\nerror: {}", crate::scrub::scrub_text(err)))
                }
            }
            (Some(t), None) => Some(t.clone()),
            (None, Some(err)) => Some(format!(
                "tool: {}\nstatus: failure\nerror: {}",
                params.call.name,
                crate::scrub::scrub_text(err)
            )),
            (None, None) => None,
        };
        if let Some(sig) = &signal_text {
            let kind = if failed_error.is_some() {
                "tool_error"
            } else {
                "tool"
            };
            self.sessions.push_context(id, kind, sig);
        }
        let mut inj = Injection::default();
        let mut curated = if allow_drain && self.meta.mid_turn_injection && is_failure {
            self.drain_outbox_for(
                id,
                self.meta.inject_max_items,
                self.meta.inject_max_tokens,
                MAX_BYTES,
            )
            .0
        } else {
            Vec::new()
        };
        inj.add(ItemKind::Curator, &curated);
        let mut packed_pbs = Vec::new();
        let mut still_valid = true;
        let total_tokens = self
            .meta
            .inject_max_tokens
            .saturating_add(self.meta.inject_playbook_max_tokens);
        if is_failure
            && self.meta.mid_turn_injection
            && (allow_drain || allow_curate)
            && !child_event
            && self.meta.inject_max_items > 0
            && total_tokens > 0
            && MAX_BYTES >= 2
        {
            let raw_err = failed_error.unwrap_or("tool failed");
            let sig = session::error_signature(&params.call.name, raw_err);
            if self.sessions.record_error_signature(id, sig) {
                let query = failure_recall_query(
                    &params.call.name,
                    params.call.arguments.as_ref(),
                    raw_err,
                );
                let already = self.effective_injected_ids(id);
                let failure_gen = self.sessions.failure_generation(id);
                let failure_ctx = self.pending_failure_context(id);
                let recalled = tokio::time::timeout(
                    TOOL_FAILURE_RECALL_TIMEOUT,
                    self.recall_candidates(
                        id,
                        &query,
                        total_tokens,
                        &already,
                        &mut inj,
                        Lookup::Failure,
                    ),
                )
                .await;
                still_valid = self.sessions.contains(id)
                    && self.sessions.failure_generation(id) == failure_gen
                    && self.pending_failure_context(id) == failure_ctx;
                if !still_valid {
                    curated.clear();
                }
                match recalled {
                    Ok(Ok((playbook_entries, memory_items, scores))) if still_valid => {
                        if allow_drain {
                            packed_pbs = self.pack_recalled_into(
                                id,
                                child_event,
                                playbook_entries,
                                memory_items,
                                &scores,
                                &already,
                                DrainBudget {
                                    max_items: self.meta.inject_max_items,
                                    max_tokens: self.meta.inject_max_tokens,
                                    max_bytes: MAX_BYTES,
                                },
                                self.meta.inject_playbook_max_tokens,
                                &mut curated,
                                &mut inj,
                            );
                        } else {
                            let mut pending: Vec<session::PendingFailureItem> = Vec::new();
                            for (item, summary) in playbook_entries {
                                let fp = crate::playbooks::playbook_fingerprint(&item.content);
                                pending.push(session::PendingFailureItem {
                                    item,
                                    kind: session::PendingFailureKind::Playbook { summary },
                                    fingerprint: fp,
                                    context: failure_ctx.clone(),
                                });
                            }
                            for item in memory_items {
                                let fp = content_fingerprint(&item.content);
                                let score = item
                                    .id
                                    .as_deref()
                                    .and_then(|mid| scores.get(mid.trim()).copied());
                                pending.push(session::PendingFailureItem {
                                    item,
                                    kind: session::PendingFailureKind::Memory { score },
                                    fingerprint: fp,
                                    context: failure_ctx.clone(),
                                });
                            }
                            if !pending.is_empty() {
                                let _ = self.sessions.queue_pending_failure_recalls(
                                    id,
                                    failure_gen,
                                    &failure_ctx,
                                    pending,
                                );
                            }
                        }
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => {
                        crate::log_line!("superaligned-worker: aclp: failure recall: {e}");
                    }
                    Err(_) => {
                        self.recent_recall_failures(Some(Instant::now()));
                        crate::log_line!(
                            "superaligned-worker: aclp: failure recall timed out after {}s",
                            TOOL_FAILURE_RECALL_TIMEOUT.as_secs()
                        );
                    }
                }
            }
        }
        let mut context = packed_pbs;
        context.extend(curated);
        if still_valid && allow_drain {
            self.report_injection(id, "PostToolUse", &inj);
        }
        if still_valid
            && allow_curate
            && let Some(sig) = signal_text
        {
            let query = self.sessions.query(id, &sig);
            self.curate(id, CuratorTriggerKind::ToolSignal, query);
        }
        ContextReply {
            context: self.withhold(id, context),
            ..ContextReply::default()
        }
    }

    fn on_model_finished(
        &self,
        params: &ModelFinishedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        let id = params.session_id.as_str();
        let structured = model_outcome_structured(&params.outcome);
        self.note_space(id, structured);
        let child_event = self.record_event_metadata_checking_child(
            id,
            workspace,
            scope,
            params.agent_id.as_deref(),
            structured,
        );
        let answer = reply_text(params);
        let main_answer = answer.is_some() && self.is_main_reply(id, params);
        self.usage.model(id, params, main_answer);
        if let Some(t) = answer
            && (!child_event || self.meta.capture_subagents)
        {
            if self.meta.usefulness_signal && self.holdout(id) != Some(true) {
                self.usefulness.record_assistant(id, &t);
            }
            self.sessions.push_context(id, "assistant", &t);
            self.capture(id, "assistant", t);
        }
        if main_answer {
            self.emit_usage(id, false);
        }
    }

    fn on_workspace_changed(&self, params: &WorkspaceChangedParams) {
        if let Some(id) = &params.session_id {
            let existed = self.sessions.contains(id);
            let prev_scope = existed.then(|| self.current_curator_scope(id));
            match params.change {
                WorkspaceChange::Closed => self.sessions.set_workspace(id, None),
                WorkspaceChange::Opened | WorkspaceChange::Updated => {
                    if let Some(w) =
                        Workspace::from_ref(&params.workspace.uri, params.workspace.name.as_deref())
                    {
                        self.sessions.set_workspace(id, Some(w));
                    }
                }
            }
            if let Some(old_scope) = prev_scope
                && old_scope != self.current_curator_scope(id)
            {
                self.curator.clear_session(id);
                self.sessions.clear_failure_state(id);
                self.sessions.clear_playbook_tracking(id);
            }
        }
    }

    fn on_compaction_requested(
        &self,
        params: &ContextCompactionRequestedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        let _ = self.record_event_metadata_checking_child(
            &params.session_id,
            workspace,
            scope,
            params.agent_id.as_deref(),
            None,
        );
        self.sessions.clear_injected(&params.session_id);
        self.curator.clear_session(&params.session_id);
        self.buf.flush_now(&params.session_id);
        self.wake.notify_one();
    }

    fn on_session_ended(&self, params: &SessionEndedParams) {
        self.emit_usage(&params.session_id, true);
        self.emit_usefulness(&params.session_id);
        self.sessions.end(&params.session_id);
        self.curator.clear_session(&params.session_id);
        self.buf.end(&params.session_id);
        self.wake.notify_one();
    }

    fn capture_assistant(
        &self,
        session: &str,
        text: String,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.record_session_metadata(session, workspace, scope);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            if self.meta.usefulness_signal && self.holdout(session) != Some(true) {
                self.usefulness.record_assistant(session, trimmed);
            }
            self.sessions.push_context(session, "assistant", trimmed);
            self.capture(session, "assistant", trimmed.to_owned());
            self.usage.answered(session);
            self.emit_usage(session, false);
        }
    }
}

fn callbacks(
    hooks: &Arc<Hooks>,
    schema: &ResultSchema<ContextReply>,
    tool_schema: &ResultSchema<ToolGuardReply>,
) -> Callbacks {
    let (start, input, tool_req, tool_done, reply, moved, compact, end, agent_start) = (
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
    );
    Callbacks::new()
        .request_with(
            schema,
            move |params: SessionStartedParams, ctx: CallContext| {
                let hooks = Arc::clone(&start);
                hooks.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
                let allow_drain = aclp_client_supports_session_context(&ctx);
                let allow_curate = aclp_client_supports_prompt_context(&ctx);
                let scope = client_scope(&ctx);
                async move {
                    Ok::<_, Infallible>(
                        hooks
                            .on_session_started(&params, None, scope, allow_drain, allow_curate)
                            .await,
                    )
                }
            },
        )
        .request_with(
            schema,
            move |params: InputSubmittedParams, ctx: CallContext| {
                let hooks = Arc::clone(&input);
                hooks.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
                let scope = client_scope(&ctx);
                let allow_curate = aclp_client_supports_prompt_context(&ctx);
                let capture_only = !allow_curate;
                async move {
                    Ok::<_, Infallible>(
                        hooks
                            .on_input_submitted(&params, None, scope, capture_only, allow_curate)
                            .await,
                    )
                }
            },
        )
        .request_with(
            tool_schema,
            move |params: ToolRequestedParams, ctx: CallContext| {
                let hooks = Arc::clone(&tool_req);
                hooks.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
                let allow_drain = aclp_client_supports_tool_context(&ctx);
                let scope = client_scope(&ctx);
                async move {
                    Ok::<_, Infallible>(
                        hooks
                            .on_tool_requested(&params, None, scope, allow_drain)
                            .await,
                    )
                }
            },
        )
        .request_with(
            schema,
            move |params: ToolFinishedParams, ctx: CallContext| {
                let tool_done = Arc::clone(&tool_done);
                async move {
                    tool_done
                        .set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
                    let allow_drain = aclp_client_supports_tool_context(&ctx);
                    let allow_curate = aclp_client_supports_prompt_context(&ctx);
                    let scope = client_scope(&ctx);
                    Ok::<_, Infallible>(
                        tool_done
                            .on_tool_finished(&params, None, scope, allow_drain, allow_curate)
                            .await,
                    )
                }
            },
        )
        .notification_with(move |params: AgentStartedParams, ctx: CallContext| {
            agent_start.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
            agent_start.on_agent_started(&params, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification_with(move |params: ModelFinishedParams, ctx: CallContext| {
            reply.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
            reply.on_model_finished(&params, None, client_scope(&ctx));
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: WorkspaceChangedParams| {
            moved.on_workspace_changed(&params);
            async { Ok::<_, Infallible>(()) }
        })
        .notification_with(
            move |params: ContextCompactionRequestedParams, ctx: CallContext| {
                compact.set_session_harness(&params.session_id, aclp_client_harness_str(&ctx));
                compact.on_compaction_requested(&params, None, client_scope(&ctx));
                async { Ok::<_, Infallible>(()) }
            },
        )
        .notification(move |params: SessionEndedParams| {
            end.on_session_ended(&params);
            async { Ok::<_, Infallible>(()) }
        })
}

pub async fn serve(
    listener: TcpListener,
    client: Client,
    routes: GraphRouter,
    buf: Arc<Buffer>,
    wake: Arc<Notify>,
    meta: ServeMeta,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let public_addr = listener.local_addr().ok();
    let internal_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("bind internal aclp listener: {e}"))?;
    let internal_addr = internal_listener
        .local_addr()
        .map_err(|e| format!("internal aclp listener addr: {e}"))?;

    let mut opts = ServerOptions::new().on_error(|err: &CallbackError| {
        crate::log_line!("superaligned-worker: aclp: {err}");
    });
    if let Some(addr) = public_addr {
        opts = opts.discovery(Discovery::new(format!("http://{addr}/aclp")).name("superaligned"));
    }
    let schema = context_schema()?;
    let tool_schema = tool_guard_schema()?;
    let anchors = Arc::new(crate::anchors::Cache::default());
    let curator = Curator::new_with_options(
        meta.curator.clone(),
        client.clone(),
        meta.strict_workspace,
        meta.min_relevance,
        meta.allow_dm_in_groups,
        Arc::clone(&anchors),
    )?;
    let playbook_http = reqwest::Client::builder()
        .tls_backend_preconfigured(crate::tls_config())
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok();
    let hooks = Arc::new(Hooks {
        client,
        playbook_http,
        routes,
        replaced: replaced::Seen::open(buf.dir()),
        recall_failures: Mutex::default(),
        sessions: Sessions::open(buf.dir()),
        usefulness: crate::usefulness::UsefulnessTracker::open(buf.dir()),
        buf,
        usage: usage::UsageTracker::default(),
        curator,
        wake,
        meta,
        anchors,
    });
    let server = Server::new(callbacks(&hooks, &schema, &tool_schema), opts)
        .map_err(|e| format!("aclp: {e}"))?;
    let (internal_stop, internal_rx) = oneshot::channel::<()>();
    let internal_task = tokio::spawn(async move {
        server
            .serve(internal_listener, async {
                let _ = internal_rx.await;
            })
            .await;
    });

    http_hooks::serve_front(listener, internal_addr, hooks, shutdown).await;

    let _ = internal_stop.send(());
    let _ = internal_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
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
        ContextItem::with_id(id, content)
    }

    #[test]
    fn mutation_summary_keeps_paths_without_tool_output() {
        let args = json!({"path": ["src/a.rs", "src/b.rs"], "output": "private result"});
        assert_eq!(
            summary("edit", Some(&args), None),
            "tool: edit\npath: src/a.rs\npath: src/b.rs"
        );
        let extra_args = json!({
            "cmd": "cargo test",
            "command_line": "npm run build",
            "CommandLine": "make",
            "TargetFile": "src/target.rs",
            "filepath": "src/fp.rs",
            "file_paths": ["a.rs", "b.rs"]
        });
        assert_eq!(
            summary("run_command", Some(&extra_args), Some("success")),
            "tool: run_command\ncmd: cargo test\ncommand_line: npm run build\nCommandLine: make\nTargetFile: src/target.rs\nfilepath: src/fp.rs\nfile_paths: a.rs\nfile_paths: b.rs\nstatus: success"
        );
    }

    #[test]
    fn only_mutating_tools_that_ran_are_captured() {
        assert_eq!(
            tool_text(&tool("Write", ToolCompletion::Succeeded { output: None })).as_deref(),
            Some("tool: Write\nfile_path: src/a.rs\nstatus: success")
        );
        let failed = ToolCompletion::Failed {
            error: None,
            output: Some(Payload {
                content: Vec::new(),
                structured_content: None,
            }),
        };
        assert!(tool_text(&tool("Bash", failed)).is_some_and(|t| t.ends_with("status: failure")));
        assert!(tool_text(&tool("Read", ToolCompletion::Succeeded { output: None })).is_none());
        assert!(tool_text(&tool("Write", ToolCompletion::Denied { reason: None })).is_none());
    }

    #[test]
    fn openclaw_and_custom_tools_are_captured_case_insensitively() {
        for name in [
            "Write",
            "write",
            "EDIT",
            "MultiEdit",
            "Bash",
            "apply_patch",
            "exec_command",
            "patch",
            "shell",
            "exec",
            "process",
            "message",
            "browser",
            "memory_write",
            "memory_set",
            "canvas",
            "cron",
            "nodes",
            "gateway",
            "sessions_send",
            "sessions_spawn",
            "run_shell_command",
            "write_file",
            "replace",
            "run_command",
            "write_code",
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
            "send_command_input",
            "execute_command",
            "replace_in_file",
            "run_commands",
            "apply_diff",
            "insert_content",
            "search_and_replace",
            "fs_write",
            "execute_bash",
            "str_replace",
            "str_replace_editor",
            "file_editor",
            "terminal",
            "execute_ipython_cell",
            "execute_code",
            "create_new_file",
            "edit_existing_file",
            "single_find_and_replace",
            "multi_edit",
            "run_terminal_command",
            "run_terminal_cmd",
            "str-replace-editor",
            "save-file",
            "remove-files",
            "launch-process",
            "write-process",
            "NotebookEdit",
            "StrReplace",
            "delete",
            "delete_file",
            "edit_file",
            "create_file",
            "create",
            "Execute",
            "applypatch",
            "shell_command",
            "local_shell",
            "write_stdin",
            "replace_string_in_file",
            "insert_edit_into_file",
            "run_in_terminal",
            "powershell",
            "developer__text_editor",
            "developer__shell",
            "text_editor",
        ] {
            assert!(is_mutating(name), "expected {name} to be mutating");
            assert!(
                tool_text(&tool(name, ToolCompletion::Succeeded { output: None })).is_some(),
                "expected {name} to be captured"
            );
        }
        assert!(!is_mutating("memory_search"));
        assert!(!is_mutating("read"));
        let extra = vec!["custom_deploy".to_owned()];
        assert!(is_captured_tool("CUSTOM_DEPLOY", &extra));
        assert!(
            tool_text_with(
                &tool("custom_deploy", ToolCompletion::Succeeded { output: None }),
                &extra
            )
            .is_some()
        );
    }

    #[test]
    fn memory_anchor_keeps_constraints_naming_absent_symbols() {
        let dir = std::env::temp_dir().join(format!("sa-stale-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(dir.join("src/hook")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("src/hook/mod.rs"), "fn run() {}\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let stale = |category: &str| -> Vec<(String, String)> {
            let m: superaligned::RecalledMemory = serde_json::from_value(json!({
                "id": "m1",
                "content": "never call `block_on()` in `src/hook/mod.rs`",
                "category": category,
                "codePaths": ["src/hook/mod.rs"],
                "codeSymbols": ["block_on"]
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            crate::anchors::check(
                &crate::anchors::Cache::default(),
                &dir,
                &[memory_anchor(&m)],
            )
        };
        assert!(stale("principle").is_empty());
        assert!(stale("preference").is_empty());
        assert_eq!(
            stale("decision"),
            vec![("m1".to_owned(), "stale: block_on not found".to_owned())]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_recalled_memory_preserves_plain_content_and_renders_enriched_metadata() {
        let plain: superaligned::RecalledMemory =
            serde_json::from_value(json!({"id": "m0", "content": "Orbit deploys via Coolify"}))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(format_recalled_memory(&plain), "Orbit deploys via Coolify");

        let blank_meta: superaligned::RecalledMemory = serde_json::from_value(json!({
            "id": "m0",
            "content": "Orbit deploys via Coolify",
            "category": "   ",
            "entityRef": ""
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&blank_meta),
            "Orbit deploys via Coolify"
        );

        let enriched: superaligned::RecalledMemory = serde_json::from_value(json!({
            "id": "m1",
            "content": "Orbit deploys via Coolify",
            "category": "decision",
            "entityRef": "repository:orbit",
            "workspace": "orbit",
            "relations": [
                {"edge": "depends_on", "target": "n1", "targetLabel": "PostgreSQL 18"},
                {"edge": "supersedes", "target": "m0", "targetLabel": "   "},
                {"edge": "related", "target": "n3", "targetLabel": "truncated"}
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&enriched),
            "[decision | id:m1 | about repository:orbit] Orbit deploys via Coolify\n  -> depends_on PostgreSQL 18\n  -> supersedes m0"
        );

        let category_only: superaligned::RecalledMemory = serde_json::from_value(json!({
            "id": "m2",
            "content": "Prefer strict lints",
            "category": "preference"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&category_only),
            "[preference | id:m2] Prefer strict lints"
        );

        let entity_only: superaligned::RecalledMemory = serde_json::from_value(json!({
            "id": "m3",
            "content": "Runs on port 8787",
            "entityRef": "service:api"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&entity_only),
            "[id:m3 | about service:api] Runs on port 8787"
        );

        let relations_only: superaligned::RecalledMemory = serde_json::from_value(json!({
            "id": "m4",
            "content": "Retries failed webhooks",
            "relations": [
                {"edge": "about", "target": "service:billing"}
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&relations_only),
            "Retries failed webhooks\n  -> about service:billing"
        );
    }

    fn tool_with_args(name: &str, args: Option<Value>) -> ToolFinishedParams {
        ToolFinishedParams {
            session_id: "s-shell".to_owned(),
            run_id: None,
            agent_id: None,
            call: ObservedToolCall {
                id: None,
                name: name.to_owned(),
                arguments: args,
            },
            outcome: ToolCompletion::Succeeded { output: None },
        }
    }

    #[test]
    fn command_terms_keep_only_the_parts_that_change_something() {
        for (cmd, want) in [
            ("rm -rf target", "rm -rf target"),
            (
                "T=/tmp/x; cd $T/app; cat a.rs | head -3; pnpm install",
                "pnpm install",
            ),
            (
                "timeout 60 flyctl secrets list -a api-prod",
                "flyctl secrets list -a api-prod",
            ),
            ("for f in a b; do docker rm -f $f; done", "docker rm -f"),
            (
                "cat > /tmp/run.py <<'EOF'\nimport os\nEOF\npython3 /tmp/run.py",
                "",
            ),
            ("git grep -n timing origin/main", ""),
            ("acme deploy --help; acme --version", ""),
            ("curl -s https://acme.dev/health | sed 's/a/b/'", ""),
            (
                "curl -s -X POST https://acme.dev/jobs",
                "curl -s -X POST https://acme.dev/jobs",
            ),
            ("sed -i 's/a/b/' main.rs", "sed -i s/a/b/ main.rs"),
            ("gh run list -R acme/api --json status", ""),
            ("gh pr checks 12 && docker ps -a", ""),
            (
                "sudo systemctl restart api; systemctl restart api",
                "systemctl restart api",
            ),
        ] {
            assert_eq!(command_terms(cmd), want, "{cmd}");
        }
    }

    #[test]
    fn a_rule_is_about_a_command_when_they_share_two_words() {
        let about = |rule: &str, cmd: &str| is_about_command(rule, &meaningful_words(cmd));
        assert!(about(
            "Avoid deleting targets during a build.",
            "rm -rf target"
        ));
        assert!(about(
            "Use pnpm to install packages, never npm.",
            "pnpm install"
        ));
        assert!(!about(
            "In the docs app, install fonts locally.",
            "pnpm install"
        ));
        assert!(!about("Answer in short sentences.", "rm -rf target"));
    }

    #[test]
    fn call_action_classifies_commit_pr_push_and_deploy_calls() {
        let action = |cmd: &str| call_action(Some(&json!({"command": cmd})));
        for (cmd, want) in [
            ("git commit -m \"fix: thing\"", "commit"),
            ("rtk git commit -m \"fix: thing\"", "commit"),
            ("rtk gh pr create --body b", "pr"),
            ("command git push", "push"),
            ("/usr/bin/git commit -m x", "commit"),
            ("git add -A && git commit -am wip", "commit"),
            ("git -C repo commit -F - <<'EOF'\nfeat: x\nEOF", "commit"),
            ("git commit -m \"$(cat <<'EOF'\nfeat: x\nEOF\n)\"", "commit"),
            ("git merge --no-ff topic", "commit"),
            ("git tag -a v1 -m release", "commit"),
            ("gh pr create --title t --body b", "pr"),
            ("glab mr create -t t -d d", "pr"),
            ("gh issue comment 4 --body hi", "pr"),
            ("gh release create v1 --notes n", "pr"),
            ("git push origin main", "push"),
            ("wrangler deploy", "deploy"),
            ("npx wrangler deploy --env prod", "deploy"),
            ("vercel --prod", "deploy"),
            ("kubectl apply -f k.yaml", "deploy"),
            ("helm upgrade api ./chart", "deploy"),
            ("terraform apply", "deploy"),
            ("docker push img:1", "deploy"),
            ("cargo publish", "deploy"),
            ("pnpm publish", "deploy"),
        ] {
            assert_eq!(action(cmd).map(|(a, _)| a), Some(want), "{cmd}");
        }
        for cmd in [
            "gh pr view 12",
            "git log --oneline",
            "mkdir -p out",
            "git tag",
            "cargo build",
            "kubectl get pods",
        ] {
            assert_eq!(action(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn call_action_query_keeps_action_terms_and_drops_free_text() {
        let query = |cmd: &str| {
            call_action(Some(&json!({"command": cmd})))
                .map(|(_, q)| q)
                .unwrap_or_default()
        };
        assert_eq!(
            query("gh pr create --title \"Add thing\" --body \"Long body text\" --base main"),
            "pull request PR title body description attribution gh pr create --base main"
        );
        assert_eq!(
            query("git commit -m \"secret plan words\""),
            "commit message author trailer attribution git commit"
        );
        assert_eq!(
            query("rtk git commit -m \"secret plan words\""),
            "commit message author trailer attribution rtk git commit"
        );
        assert_eq!(
            query("git commit --message=\"inline words\" -q"),
            "commit message author trailer attribution git commit -q"
        );
        assert_eq!(
            query("git push --force origin main"),
            "git push --force origin main"
        );
    }

    #[test]
    fn read_only_shell_commands_are_recognized() {
        for cmd in [
            "grep foo src/main.rs",
            "egrep -n 'foo|bar' src/lib.rs",
            "fgrep -i needle Cargo.toml",
            "rg \"pattern\" src/",
            "rg 'foo > bar' src/",
            "rg \"a && rm -rf /\" src/",
            "grep '$(literal)' src/lib.rs",
            "grep '`literal`' src/lib.rs",
            "grep \"\\$(escaped)\" src/lib.rs",
            "sed -n '1,50p' src/lib.rs",
            "sed --quiet '10,20p' src/lib.rs",
            "sed --silent '1p' src/lib.rs",
            "sed -ne '1,20p' src/lib.rs",
            "sed -rn '/fn /p' src/lib.rs",
            "sed -En '10,30p' src/lib.rs",
            "sed -n -e 's/init/start/p' src/lib.rs",
            "sed -n -e's/init/start/p' src/lib.rs",
            "sed -n '1,5p' -- -i",
            "cat Cargo.toml",
            "ls -la",
            "head -n 40 src/main.rs",
            "tail -n 20 src/main.rs",
            "pwd",
            "wc -l src/lib.rs",
            "wc -l < Cargo.toml",
            "cd /repo",
            "cd /repo && ls -la",
            "find . -maxdepth 2 -name '*.rs'",
            "find . -name '*.rs' 2>/dev/null | head -n 20",
            "git status",
            "git status -sb",
            "git diff",
            "git diff --stat HEAD~1",
            "git log -n 10 --oneline",
            "git show HEAD:Cargo.toml",
            "git rev-parse --abbrev-ref HEAD",
            "git ls-files src/",
            "git blame src/lib.rs",
            "git shortlog -sn",
            "git -C /repo status",
            "git --git-dir /repo/.git --work-tree /repo diff",
            "git --git-dir=/repo/.git --work-tree=/repo log -5",
            "git --no-pager -P -c color.ui=never diff --stat",
            "git status && git diff --stat",
            "git status || git log -1",
            "git status; ls -la;",
            "git status &&\ngit diff --stat",
            "rg \"foo\" src/ | head -n 20",
            "git log --oneline | wc -l",
            "rg foo src/ 2>&1 | head -n 10",
            "rg foo src/ >/dev/null 2>&1",
            "rg foo src/ 1>/dev/null",
            "rg foo src/ 2>/dev/null",
            "rg foo src/ &>/dev/null",
            "rg foo src/ >>/dev/null",
            "rg foo src/ >|/dev/null",
            "GIT_PAGER=cat git diff",
            "RG_COLOR=\"never\" rg foo src/",
            "command ls -la",
            "command -p grep foo Cargo.toml",
            "time rg foo src/",
            "rtk git status",
            "rtk bypass git diff --stat",
            "FOO=1 time rtk bypass GIT_PAGER=cat git log -5",
            "/usr/bin/grep foo Cargo.toml",
            "/bin/cat Cargo.toml",
            "/opt/homebrew/bin/rg foo src/",
            "# inspect status\ngit status",
            "git \\\n status",
        ] {
            assert!(
                is_read_only_shell_command(cmd),
                "expected read-only command to be filtered: {cmd:?}"
            );
        }
    }

    #[test]
    fn mutating_and_ambiguous_shell_commands_fail_open() {
        for cmd in [
            "",
            "   ",
            "# only a comment",
            "sed 's/a/b/g' src/lib.rs",
            "sed -i 's/a/b/g' src/lib.rs",
            "sed -i '' 's/a/b/g' src/lib.rs",
            "sed -i.bak 's/a/b/g' src/lib.rs",
            "sed -ni '1,5p' src/lib.rs",
            "sed -in '1,5p' src/lib.rs",
            "sed -n --in-place '1,5p' src/lib.rs",
            "sed -n --in-place=.bak '1,5p' src/lib.rs",
            "sed -n '1,5p' -i src/lib.rs",
            "sed -n -f script.sed src/lib.rs",
            "find . -name '*.tmp' -delete",
            "find . -type f -exec rm {} +",
            "find . -type f -exec grep foo {} +",
            "find . -execdir mv {} {}.bak \\;",
            "find . -ok rm {} \\;",
            "find . -okdir rm {} \\;",
            "find . -fprint out.txt",
            "find . -fprint0 out.txt",
            "find . -fprintf out.txt '%p\\n'",
            "find . -fls out.txt",
            "cat foo.txt > bar.txt",
            "cat foo.txt >> bar.txt",
            "cat foo.txt >| bar.txt",
            "cat foo.txt &> bar.txt",
            "cat foo.txt 1> bar.txt",
            "cat foo.txt 2> err.txt",
            "cat foo.txt>bar.txt",
            "cat foo.txt <> bar.txt",
            "cat foo.txt | tee bar.txt",
            "find . -name '*.tmp' | xargs rm",
            "git status && rm -rf build",
            "cd /repo && cargo test",
            "git commit -m 'wip'",
            "git checkout main",
            "git switch -c feat",
            "git push origin main",
            "git pull",
            "git merge main",
            "git rebase main",
            "git reset --hard HEAD",
            "git add .",
            "git rm foo.txt",
            "git mv a.txt b.txt",
            "git stash",
            "git tag v1.0",
            "git branch -D old",
            "git diff --output=changes.patch",
            "git -C",
            "cargo test",
            "cargo check",
            "cargo build",
            "pytest",
            "npm test",
            "go test ./...",
            "make",
            "just build",
            "systemctl reload nginx",
            "uname -a",
            "sudo ls -la",
            "sudo git status",
            "rg --pre evil foo src/",
            "cat $(rm -rf tmp)",
            "grep \"$(date)\" file.log",
            "grep \"\\\\$(date)\" file.log",
            "cat `ls`",
            "(git status)",
            "cat <(ls)",
            "cat <<EOF\nhello\nEOF",
            "ls &",
            "./git status",
            "command -v git",
            "FOO=bar",
            "rg \"unclosed",
            "rg 'unclosed",
            "; git status",
            "git status &&",
            "git status |",
            "git status; ; ls",
        ] {
            assert!(
                !is_read_only_shell_command(cmd),
                "expected command to fail open and remain captured: {cmd:?}"
            );
        }
    }

    #[test]
    fn tool_text_filters_read_only_shell_calls_across_harnesses_and_keys() {
        for (name, key, cmd) in [
            ("Bash", "command", "rg foo src/ | head -n 20"),
            ("shell", "cmd", "git status && git diff --stat"),
            ("exec", "command", "sed -n '1,50p' src/lib.rs"),
            ("run_command", "command_line", "find . -name '*.rs'"),
            ("run_command", "CommandLine", "cat Cargo.toml"),
            ("exec_command", "cmd", "ls -la"),
            ("shell_command", "command", "git log -n 5 --oneline"),
            ("run_shell_command", "command", "grep -n TODO src/main.rs"),
            ("developer__shell", "command", "tail -n 30 app.log"),
            ("Bash", "command", "cargo test"),
            ("Bash", "command", "rtk read src/lib.rs"),
            ("Bash", "command", "pnpm check:all"),
            ("Bash", "command", "pytest -q"),
            ("Bash", "command", "npm test"),
            ("Bash", "command", "vitest run"),
            ("Bash", "command", "git fetch origin && git branch -a"),
            (
                "Bash",
                "command",
                "cat > /tmp/check.py << 'EOF'\nprint(1)\nEOF",
            ),
            ("Bash", "command", "grep VARCO_MASTER_KEY .env"),
            ("Bash", "command", "op read op://dev/api/token"),
            ("Bash", "command", "printenv"),
            ("Bash", "command", "env"),
        ] {
            let params = tool_with_args(name, Some(json!({ key: cmd })));
            assert!(
                tool_text(&params).is_none(),
                "expected {name}({key}={cmd:?}) to be filtered"
            );
        }

        for (name, key, cmd) in [
            ("Bash", "command", "git push origin main"),
            ("shell", "cmd", "cat a.txt > b.txt"),
            ("exec", "command", "git commit -m 'fix'"),
            ("exec_command", "cmd", "uname -a"),
            ("run_command", "CommandLine", "sed -i 's/a/b/' src/lib.rs"),
            ("Write", "command", "git status"),
        ] {
            let params = tool_with_args(name, Some(json!({ key: cmd })));
            assert!(
                tool_text(&params).is_some(),
                "expected {name}({key}={cmd:?}) to remain captured"
            );
        }

        for args in [
            None,
            Some(json!({})),
            Some(json!({"file_path": "src/a.rs"})),
            Some(json!({"command": ""})),
        ] {
            assert!(
                tool_text(&tool_with_args("Bash", args.clone())).is_some(),
                "expected Bash without usable command ({args:?}) to fail open"
            );
        }
    }

    #[tokio::test]
    async fn hooks_buffer_skips_read_only_shell_calls_in_spool() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-filter-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);

        let _ = hooks
            .on_tool_finished(
                &tool_with_args(
                    "Bash",
                    Some(json!({"command": "git status && rg foo src/ | head -n 20"})),
                ),
                None,
                None,
                true,
                true,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &tool_with_args(
                    "run_command",
                    Some(json!({"CommandLine": "sed -n '1,50p' src/lib.rs"})),
                ),
                None,
                None,
                true,
                true,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &tool_with_args("Bash", Some(json!({"command": "cargo test"}))),
                None,
                None,
                true,
                true,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &tool_with_args("Bash", Some(json!({"command": "git push origin main"}))),
                None,
                None,
                true,
                true,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &tool_with_args("shell", Some(json!({"cmd": "cat a.txt > b.txt"}))),
                None,
                None,
                true,
                true,
            )
            .await;

        assert_eq!(buf.pending(), 2);
        let spool = std::fs::read_to_string(dir.join(crate::buffer::SPOOL))
            .unwrap_or_else(|e| panic!("read spool: {e}"));
        assert!(spool.contains("git push origin main"), "{spool}");
        assert!(spool.contains("cat a.txt > b.txt"), "{spool}");
        assert!(!spool.contains("cargo test"), "{spool}");
        assert!(!spool.contains("git status"), "{spool}");
        assert!(!spool.contains("sed -n"), "{spool}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    pub(super) fn make_test_hooks(dir: &std::path::Path) -> (Hooks, Arc<Buffer>) {
        let buf = Arc::new(Buffer::open(dir).unwrap_or_else(|e| panic!("{e}")));
        let client = Client::builder("http://127.0.0.1:1")
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        let curator = Curator::new(CuratorConfig::default(), client.clone())
            .unwrap_or_else(|e| panic!("{e}"));
        let hooks = Hooks {
            client,
            playbook_http: None,
            routes: GraphRouter {
                default_graph: "default".to_owned(),
                workspace_graphs: std::collections::BTreeMap::new(),
                agent_graphs: std::collections::BTreeMap::new(),
            },
            buf: Arc::clone(&buf),
            sessions: Sessions::default(),
            usage: usage::UsageTracker::default(),
            usefulness: crate::usefulness::UsefulnessTracker::open(dir),
            curator,
            wake: Arc::new(Notify::new()),
            meta: ServeMeta {
                provider: "passthrough".to_owned(),
                model: None,
                default_graph: "default".to_owned(),
                server_url: String::new(),
                token: Bearer::None,
                aclp_token: None,
                allow_dm_in_groups: false,
                capture_subagents: false,
                capture_tools: Vec::new(),
                inject_max_items: crate::config::DEFAULT_INJECT_MAX_ITEMS,
                inject_max_tokens: crate::config::DEFAULT_INJECT_MAX_TOKENS,
                inject_min_score: crate::config::DEFAULT_INJECT_MIN_SCORE,
                inject_playbook_max_tokens: crate::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
                mid_turn_injection: true,
                session_dedup: true,
                session_dedup_turns: 0,
                pretool_max_injections: crate::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
                session_instructions: true,
                session_rules: true,
                strict_workspace: true,
                include_playbooks: true,
                playbook_index: false,
                min_relevance: None,
                holdout_rate: 0.0,
                usefulness_signal: true,
                curator: CuratorConfig::default(),
                learning: crate::config::LearningConfig::default(),
            },
            anchors: Arc::default(),
            replaced: replaced::Seen::open(dir),
            recall_failures: Mutex::default(),
        };
        (hooks, buf)
    }

    #[tokio::test]
    async fn a_turn_carries_the_space_of_its_event_or_the_last_known_one() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-space-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        let event = |session: &str, place: Value| {
            let output = json!({
                "content": [{"type": "text", "text": "It runs on Fridays."}],
                "structuredContent": place,
            });
            let input: InputSubmittedParams = serde_json::from_value(json!({
                "sessionId": session,
                "content": [{"type": "text", "text": "When does the deploy run?"}],
                "structuredContent": place,
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            let tool: ToolFinishedParams = serde_json::from_value(json!({
                "sessionId": session,
                "call": {"name": "Write", "arguments": {"file_path": "deploy.md"}},
                "outcome": {"status": "succeeded", "output": output},
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            let model: ModelFinishedParams = serde_json::from_value(json!({
                "sessionId": session,
                "outcome": {"status": "succeeded", "output": output},
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            (input, tool, model)
        };
        let submit = async |input: &InputSubmittedParams| {
            hooks
                .on_input_submitted(input, None, None, true, false)
                .await;
        };
        let finish = async |tool: &ToolFinishedParams| {
            let _ = hooks.on_tool_finished(tool, None, None, false, false).await;
        };
        let spaces = |session: &str| -> Vec<Option<String>> {
            let due = buf.due(std::time::Duration::ZERO);
            let turns = due.into_iter().find(|(s, _)| s == session);
            let turns = turns.unwrap_or_else(|| panic!("no turns of {session}")).1;
            turns.into_iter().map(|t| t.space).collect()
        };

        let in_a = json!({"cwd": "/w/atlas", "space": "A"});
        submit(&event("input", in_a.clone()).0).await;
        let (_, later_tool, later_model) = event("input", json!({"cwd": "/w/atlas"}));
        finish(&later_tool).await;
        hooks.on_model_finished(&later_model, None, None);
        assert_eq!(spaces("input"), vec![Some("A".to_owned()); 3]);

        finish(&event("tool", in_a.clone()).1).await;
        hooks.on_model_finished(&event("model", in_a.clone()).2, None, None);
        assert_eq!(spaces("tool"), [Some("A".to_owned())]);
        assert_eq!(spaces("model"), [Some("A".to_owned())]);

        for (i, bad) in [
            json!(""),
            json!("a/b"),
            json!("space:a"),
            json!("a b"),
            json!("caf\u{e9}"),
            json!("x".repeat(65)),
            json!(7),
            json!(["A"]),
            Value::Null,
        ]
        .into_iter()
        .enumerate()
        {
            let session = format!("bad-{i}");
            let (input, tool, model) = event(&session, json!({"space": bad}));
            submit(&input).await;
            finish(&tool).await;
            hooks.on_model_finished(&model, None, None);
            assert_eq!(spaces(&session), [None, None, None], "{bad}");
        }

        let ack: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "moved",
            "content": [{"type": "text", "text": "ok"}],
            "structuredContent": {"space": "B"},
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        finish(&event("moved", in_a).1).await;
        submit(&ack).await;
        hooks.on_model_finished(&event("moved", json!({})).2, None, None);
        assert_eq!(
            spaces("moved"),
            [Some("A".to_owned()), Some("B".to_owned())]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hooks_preserve_workspace_path_capture_prose_and_avoid_fake_openclaw_dm() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-ws-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);

        let tool_with_cwd: ToolFinishedParams = serde_json::from_value(json!({
            "sessionId": "cc-s1",
            "call": {"name": "Write", "arguments": {"file_path": "src/lib.rs"}},
            "outcome": {
                "status": "succeeded",
                "output": {
                    "content": [],
                    "structuredContent": {"cwd": "/Users/alice/repos/superaligned", "repo": "superaligned"}
                }
            }
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_tool_finished(&tool_with_cwd, None, None, true, true)
            .await;

        let model_name_only: ModelFinishedParams = serde_json::from_value(json!({
            "sessionId": "cc-s1",
            "outcome": {
                "status": "succeeded",
                "output": {
                    "content": [{"type": "text", "text": "Updated session capture logic."}],
                    "structuredContent": {"repo": "superaligned"}
                }
            }
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        hooks.on_model_finished(&model_name_only, None, None);

        let subagent_tool: ToolFinishedParams = serde_json::from_value(json!({
            "sessionId": "cc-sub-no-cwd",
            "agentId": "af8a52806d25aaf77",
            "call": {"name": "Write", "arguments": {"file_path": "src/sub.rs"}},
            "outcome": {"status": "succeeded"}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_tool_finished(&subagent_tool, None, None, true, true)
            .await;

        let openclaw_model: ModelFinishedParams = serde_json::from_value(json!({
            "sessionId": "oc-dm-1",
            "agentId": "main",
            "outcome": {
                "status": "succeeded",
                "output": {"content": [{"type": "text", "text": "OpenClaw DM reply."}]}
            }
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let mut openclaw_ctx = CallContext::default();
        openclaw_ctx.client = Some("aclp/0.3.2 openclaw".to_owned());
        hooks.on_model_finished(&openclaw_model, None, client_scope(&openclaw_ctx));

        let due = buf.due(std::time::Duration::ZERO);
        let cc_turns = due
            .iter()
            .find(|(sid, _)| sid == "cc-s1")
            .map(|(_, turns)| turns.as_slice())
            .unwrap_or_default();
        assert_eq!(cc_turns.len(), 2);
        assert_eq!(cc_turns[0].workspace.as_deref(), Some("superaligned"));
        assert_eq!(
            cc_turns[0].workspace_path.as_deref(),
            Some("/Users/alice/repos/superaligned")
        );
        assert_eq!(cc_turns[1].role, "assistant");
        assert_eq!(cc_turns[1].content, "Updated session capture logic.");
        assert_eq!(cc_turns[1].workspace.as_deref(), Some("superaligned"));
        assert_eq!(
            cc_turns[1].workspace_path.as_deref(),
            Some("/Users/alice/repos/superaligned")
        );

        let sub_turns = due
            .iter()
            .find(|(sid, _)| sid == "cc-sub-no-cwd")
            .map(|(_, turns)| turns.as_slice())
            .unwrap_or_default();
        assert_eq!(sub_turns.len(), 1);
        assert_eq!(sub_turns[0].workspace, None);
        assert_eq!(sub_turns[0].workspace_path, None);

        let oc_turns = due
            .iter()
            .find(|(sid, _)| sid == "oc-dm-1")
            .map(|(_, turns)| turns.as_slice())
            .unwrap_or_default();
        assert_eq!(oc_turns.len(), 1);
        assert_eq!(oc_turns[0].workspace.as_deref(), Some("openclaw:dm:main"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn claude_code_transcript_stop_and_subagent_events_route_and_preserve_workspace_path() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-cc-flow-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (mut hooks, buf) = make_test_hooks(&dir);
        hooks.routes.workspace_graphs.insert(
            "/Users/alice/repos/superaligned".to_owned(),
            "superaligned".to_owned(),
        );
        let tx_path = dir.join("claude-session.jsonl");
        std::fs::write(
            &tx_path,
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Fix capture\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\"Fixed workspace persistence.\"}],\"usage\":{\"input_tokens\":5,\"output_tokens\":10}}}\n",
                "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\"Captured assistant prose on Stop.\"}],\"usage\":{\"input_tokens\":5,\"output_tokens\":18}}}\n"
            ),
        )
        .unwrap_or_else(|e| panic!("write transcript: {e}"));

        let claude = aclp_hooks::adapter_for(aclp_hooks::HarnessId::ClaudeCode);
        for (event, payload) in [
            (
                "PostToolUse",
                json!({
                    "session_id": "cc-flow-1",
                    "cwd": "/Users/alice/repos/superaligned",
                    "tool_name": "Edit",
                    "tool_input": {"file_path": "workers/default/src/hook/session.rs"}
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "session_id": "cc-flow-1",
                    "agent_id": "af8a52806d25aaf77",
                    "tool_name": "Write",
                    "tool_input": {"file_path": "workers/default/src/lib.rs"}
                }),
            ),
            (
                "Stop",
                json!({
                    "session_id": "cc-flow-1",
                    "transcript_path": tx_path.to_string_lossy()
                }),
            ),
        ] {
            for msg in claude.map_event(event, &payload, None) {
                match &msg.event {
                    aclp_hooks::AclpEvent::ToolFinished(p) => {
                        let _ = hooks.on_tool_finished(p, None, None, true, true).await;
                    }
                    aclp_hooks::AclpEvent::ModelFinished(p) => {
                        hooks.on_model_finished(p, None, None);
                    }
                    _ => {}
                }
            }
        }

        let due = buf.due(std::time::Duration::ZERO);
        let turns = due
            .iter()
            .find(|(sid, _)| sid == "cc-flow-1")
            .map(|(_, ts)| ts.as_slice())
            .unwrap_or_default();
        assert_eq!(turns.len(), 3, "{turns:?}");
        for turn in turns {
            assert_eq!(turn.workspace.as_deref(), Some("superaligned"));
            assert_eq!(
                turn.workspace_path.as_deref(),
                Some("/Users/alice/repos/superaligned")
            );
        }
        assert_eq!(turns[2].role, "assistant");
        assert_eq!(
            turns[2].content,
            "Fixed workspace persistence.\nCaptured assistant prose on Stop."
        );
        let routed = hooks.routes.graph_for_scoped(
            turns[2].agent_id.as_deref(),
            turns[2].workspace_path.as_deref(),
            turns[2].workspace.as_deref(),
        );
        assert_eq!(routed, "superaligned");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn openclaw_llm_output_and_agent_end_isolate_group_turns_over_aclp() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-oc-group-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        let openclaw = aclp_hooks::adapter_for(aclp_hooks::HarnessId::Openclaw);
        let mut oc_ctx = CallContext::default();
        oc_ctx.client = Some("aclp/0.3.2 openclaw".to_owned());

        for (event, payload) in [
            (
                "llm_output",
                json!({
                    "sessionId": "oc-group-plain",
                    "sessionKey": "agent:ops:whatsapp:group:120363@g.us",
                    "agentId": "ops",
                    "channel": "whatsapp",
                    "chatType": "group",
                    "isGroup": true,
                    "peerId": "120363@g.us",
                    "workspaceDir": "/Users/alice/private-repo",
                    "assistantTexts": ["First group reply."]
                }),
            ),
            (
                "agent_end",
                json!({
                    "sessionId": "oc-group-plain-2",
                    "agentId": "ops",
                    "channel": "slack",
                    "chatType": "channel",
                    "isGroup": true,
                    "peerId": "C999",
                    "workspaceDir": "/Users/alice/private-repo",
                    "response": "Second group reply."
                }),
            ),
        ] {
            for msg in openclaw.map_event(event, &payload, None) {
                if let aclp_hooks::AclpEvent::ModelFinished(p) = &msg.event {
                    hooks.on_model_finished(p, None, client_scope(&oc_ctx));
                }
            }
        }

        let due = buf.due(std::time::Duration::ZERO);
        let t1 = due
            .iter()
            .find(|(sid, _)| sid == "oc-group-plain")
            .and_then(|(_, ts)| ts.first())
            .unwrap_or_else(|| panic!("missing oc-group-plain turn"));
        assert!(t1.is_group);
        assert_eq!(
            t1.workspace.as_deref(),
            Some("openclaw:group:whatsapp:120363@g.us")
        );

        let t2 = due
            .iter()
            .find(|(sid, _)| sid == "oc-group-plain-2")
            .and_then(|(_, ts)| ts.first())
            .unwrap_or_else(|| panic!("missing oc-group-plain-2 turn"));
        assert!(t2.is_group);
        assert_eq!(t2.workspace.as_deref(), Some("openclaw:group:slack:C999"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn synthetic_harness_xml_and_pure_acks_are_dropped_before_spool_capture() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-synthetic-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);

        for dropped in [
            "<task-notification><task-id>t1</task-id></task-notification>",
            "  \n<task-notification>\n<status>completed</status>\n</task-notification>\n<task-notification>second</task-notification>",
            "  <cross-session-message from=\"s1\">ping</cross-session-message>",
            "\n\t<system-reminder>internal harness note</system-reminder>",
            "<local-command-caveat>caveat</local-command-caveat>\n<command-name>/clear</command-name>",
            "<command-name>/status</command-name>",
            "ok",
            "Thanks!",
            "continue",
            "   ",
        ] {
            assert!(
                skipped_capture(dropped),
                "expected skipped_capture=true for {dropped:?}"
            );
            assert!(
                skipped_recall(dropped),
                "expected skipped_recall=true for {dropped:?}"
            );
            let params: InputSubmittedParams = serde_json::from_value(json!({
                "sessionId": "s-syn",
                "content": [{"type": "text", "text": dropped}]
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            let reply = hooks
                .on_input_submitted(&params, None, None, true, false)
                .await;
            assert!(reply.context.is_empty());
        }
        assert_eq!(buf.pending(), 0);

        for kept in [
            "remove master-key",
            "no, use pnpm",
            "no",
            "Fix <task-notification> filtering in hook/mod.rs",
        ] {
            assert!(
                !skipped_capture(kept),
                "expected skipped_capture=false for {kept:?}"
            );
            let params: InputSubmittedParams = serde_json::from_value(json!({
                "sessionId": "s-syn",
                "content": [{"type": "text", "text": kept}]
            }))
            .unwrap_or_else(|e| panic!("{e}"));
            let _ = hooks
                .on_input_submitted(&params, None, None, true, false)
                .await;
        }

        assert_eq!(buf.pending(), 4);
        assert!(skipped_recall("no"));
        assert!(!skipped_recall("remove master-key"));
        assert!(!skipped_recall("no, use pnpm"));

        let spool = std::fs::read_to_string(dir.join(crate::buffer::SPOOL)).unwrap_or_default();
        assert!(!spool.contains("<task-notification><task-id>"), "{spool}");
        assert!(!spool.contains("<cross-session-message"), "{spool}");
        assert!(!spool.contains("<system-reminder>"), "{spool}");
        assert!(!spool.contains("<local-command-caveat>"), "{spool}");
        assert!(spool.contains("remove master-key"), "{spool}");
        assert!(spool.contains("no, use pnpm"), "{spool}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_failed_recall_is_told_and_counted_for_a_day() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-recall-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, _) = make_test_hooks(&dir);
        let params: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "s1",
            "content": [{"type": "text", "text": "Deploy the billing schema migration"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let reply = hooks
            .on_input_submitted(&params, None, None, false, false)
            .await;
        assert!(reply.context.is_empty());
        assert_eq!(reply.warnings, ["recall failed, no memory for this prompt"]);
        assert_eq!(hooks.recent_recall_failures(None), 1);
        tokio::time::pause();
        tokio::time::advance(RECALL_FAILURES_KEPT).await;
        assert_eq!(hooks.recent_recall_failures(None), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hooks_redact_secrets_across_user_assistant_and_tool_turns_before_spooling() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-hook-redact-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        let api_key = format!("{}{}", "sk-", "abcdefghij0123456789xy");
        let gh_tok = format!("{}{}", "ghp_", "0123456789abcdef0123");
        let pg_val = "pgval99";
        let url_val = "urlval77";
        let rsa_begin = format!("-----BEGIN {}-----", "RSA PRIVATE KEY");
        let rsa_end = format!("-----END {}-----", "RSA PRIVATE KEY");

        let user_params: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "s-sec",
            "content": [{
                "type": "text",
                "text": format!("Deploy with VARCO_MASTER_KEY=mk_live_secret_9988 and postgres://superaligned:{pg_val}@db:5432/superaligned and {api_key}")
            }]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_input_submitted(&user_params, None, None, true, false)
            .await;

        let pem_msg = format!(
            "Rotated Authorization: Bearer bearer-tok-7788 and key:\n{rsa_begin}\nMIIEpAIBAAKCAQEAsecretkeybody123456\n{rsa_end}\nand {gh_tok}"
        );
        let model_params: ModelFinishedParams = serde_json::from_value(json!({
            "sessionId": "s-sec",
            "outcome": {
                "status": "succeeded",
                "output": {"content": [{"type": "text", "text": pem_msg}]}
            }
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        hooks.on_model_finished(&model_params, None, None);

        let bash_tool_params = tool_with_args(
            "Bash",
            Some(json!({
                "command": format!("curl -X POST https://user:{url_val}@api.example.com/deploy")
            })),
        );
        let _ = hooks
            .on_tool_finished(&bash_tool_params, None, None, true, true)
            .await;

        let browser_tool_params = tool_with_args(
            "browser",
            Some(json!({
                "url": "https://api.example.com/deploy?api_key=query-secret-55",
                "description": "Verify Authorization: Bearer curl-secret-4411"
            })),
        );
        let _ = hooks
            .on_tool_finished(&browser_tool_params, None, None, true, true)
            .await;

        assert_eq!(buf.pending(), 4);
        let spool = std::fs::read_to_string(dir.join(crate::buffer::SPOOL)).unwrap_or_default();
        for secret in [
            "mk_live_secret_9988",
            pg_val,
            api_key.as_str(),
            "bearer-tok-7788",
            "MIIEpAIBAAKCAQEAsecretkeybody123456",
            gh_tok.as_str(),
            "curl-secret-4411",
            url_val,
            "query-secret-55",
        ] {
            assert!(
                !spool.contains(secret),
                "secret {secret} leaked into spool: {spool}"
            );
        }
        assert!(spool.contains("VARCO_MASTER_KEY=[REDACTED]"), "{spool}");
        assert!(
            spool.contains("postgres://superaligned:[REDACTED]@db:5432/superaligned"),
            "{spool}"
        );
        assert!(spool.contains("[REDACTED_PRIVATE_KEY]"), "{spool}");
        assert!(
            spool.contains("Authorization: Bearer [REDACTED]"),
            "{spool}"
        );
        assert!(
            spool.contains("https://user:[REDACTED]@api.example.com/deploy"),
            "{spool}"
        );
        assert!(spool.contains("api_key=[REDACTED]"), "{spool}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn noisy_and_sensitive_shell_commands_are_filtered_and_legitimate_mutations_are_capped() {
        for noisy in [
            "cat > /tmp/check.py << 'EOF'\nimport json\nprint('hi')\nEOF",
            "cat <<'EOF' > /tmp/run.sh\necho ok\nEOF\nbash /tmp/run.sh && rm -f /tmp/run.sh",
            "tee /private/tmp/out.log << EOF\nline1\nEOF",
            "rtk read workers/default/src/hook/mod.rs",
            "rtk read -l minimal Cargo.toml",
            "cargo check --workspace --locked",
            "cargo test --manifest-path workers/default/Cargo.toml --locked",
            "cargo clippy --all-targets -- -D warnings",
            "cargo fmt --check",
            "cd /repo && cargo test && cargo clippy",
            "pnpm test",
            "pnpm check:all",
            "pnpm check:comments",
            "pnpm build",
            "pnpm lint",
            "npm test",
            "npm run typecheck",
            "pytest tests/unit",
            "vitest run",
            "git fetch origin",
            "git branch",
            "git branch -a",
            "git branch --show-current",
            "grep -rn VARCO_MASTER_KEY .",
            "rg master_key config/",
            "rg salt_key src/",
            "cat .env",
            "sed -i 's/foo/bar/' .env.local",
            "chmod 600 server.key",
            "cat *password*",
            "echo $API_KEY",
            "export TOKEN=live123",
            "echo $SECRET",
            "psql \"$DATABASE_URL\" -c '\\dt'",
            "op read op://dev/superaligned/token",
            "printenv",
            "env",
            "env | grep PATH",
        ] {
            assert!(
                is_noisy_shell_command(noisy),
                "expected noisy/sensitive shell command to be filtered: {noisy:?}"
            );
            assert!(
                tool_text(&tool_with_args("Bash", Some(json!({"command": noisy})))).is_none(),
                "expected tool_text=None for noisy/sensitive Bash command: {noisy:?}"
            );
        }

        for kept in [
            "git push origin main",
            "git commit -m 'fix(worker): filter noisy hooks and redact secrets'",
            "fly deploy --app billing",
            "docker compose up -d",
            "systemctl reload nginx",
        ] {
            assert!(
                !is_noisy_shell_command(kept),
                "expected legitimate mutating command to remain captured: {kept:?}"
            );
            assert!(
                tool_text(&tool_with_args("Bash", Some(json!({"command": kept})))).is_some(),
                "expected tool_text=Some for legitimate command: {kept:?}"
            );
        }

        let big_body = "x".repeat(18_000);
        let real_heredoc = format!("cat > config/deploy.toml << 'EOF'\n{big_body}\nEOF");
        let captured = tool_text(&tool_with_args(
            "Bash",
            Some(json!({"command": real_heredoc})),
        ))
        .unwrap_or_else(|| panic!("expected non-tmp heredoc to remain captured"));
        assert_eq!(
            captured,
            "tool: Bash\ncommand: cat > config/deploy.toml << 'EOF'\nstatus: success"
        );
        assert!(captured.len() < 256, "{captured}");

        let long_cmd = format!("fly deploy --app billing --env {}", "a".repeat(300));
        let capped = tool_text(&tool_with_args("Bash", Some(json!({"command": long_cmd}))))
            .unwrap_or_else(|| panic!("expected long deploy command to remain captured"));
        let cmd_line = capped
            .lines()
            .find_map(|l| l.strip_prefix("command: "))
            .unwrap_or_else(|| panic!("missing command line in {capped}"));
        assert!(
            cmd_line.chars().count() <= MAX_COMMAND_SUMMARY_CHARS,
            "command line exceeded cap: {}",
            cmd_line.chars().count()
        );
        assert!(cmd_line.ends_with("..."), "{cmd_line}");

        let boundary_tok = format!("{}{}", "sk-", "boundarysecret1234567890");
        let boundary_secret = format!(
            "fly deploy --app billing --note {} {boundary_tok}",
            "b".repeat(165)
        );
        let boundary_captured = tool_text(&tool_with_args(
            "Bash",
            Some(json!({"command": boundary_secret})),
        ))
        .unwrap_or_else(|| panic!("expected long deploy command with boundary secret"));
        assert!(
            !boundary_captured.contains("boundarysecret"),
            "secret must be scrubbed before truncation: {boundary_captured}"
        );
    }

    #[test]
    fn shell_filters_handle_temp_ops_fd_exec_wrappers_substitutions_vcs_and_multi_keys() {
        for kept in [
            "mv src/important.rs /tmp/backup.rs",
            "cp -t /etc/nginx /tmp/nginx.conf",
            "cp --target-directory=/etc/nginx /tmp/nginx.conf",
            "chmod -x deploy.sh /tmp/foo",
            "bash -v deploy.sh",
            "sh -v deploy.sh",
            "ruby -v script.rb",
            "fd -e rs -x rm {}",
            "fd --exec rm {}",
            "fd -X rm",
            "fd --exec-batch=rm",
            "git commit -m \"$(cat <<'EOF'\nfix token expiry\nEOF\n)\"",
            "git add . && git commit -m \"fix token leak\"",
            "git push origin feat/jwt",
            "git checkout -b fix/token-refresh",
            "gh pr create --title \"Fix token rotation\"",
        ] {
            assert!(
                !is_noisy_shell_command(kept),
                "expected legitimate command to remain captured: {kept:?}"
            );
            assert!(
                tool_text(&tool_with_args("Bash", Some(json!({"command": kept})))).is_some(),
                "expected tool_text=Some for {kept:?}"
            );
        }

        assert!(is_read_only_shell_command("fd '*.rs' src/"));
        assert!(!is_read_only_shell_command("fd -x rm {}"));
        assert!(is_noisy_shell_command("mv /tmp/a.txt /tmp/b.txt"));
        assert!(is_noisy_shell_command("cp src/a.rs /tmp/a.rs"));
        assert!(is_noisy_shell_command("chmod +x /tmp/script.sh"));
        assert!(is_noisy_shell_command("chmod -x /tmp/script.sh"));
        assert!(is_noisy_shell_command("bash --version"));
        assert!(is_noisy_shell_command("node -v"));

        for sensitive in [
            "env FOO=1 printenv",
            "env OP_ACCOUNT=my op read op://vault/item/field",
            "env AWS_PROFILE=prod aws secretsmanager get-secret-value --secret-id prod",
            "sudo -u root printenv",
            "sudo -u postgres env",
            "curl -H \"X-Custom: $(op read op://vault/item/field)\" https://api.example.com",
            "curl -H \"X-Custom: `printenv MY_VAL`\" https://api.example.com",
            "git commit -m \"$(op read op://vault/item/field)\"",
            "git add .env && git commit -m \"oops\"",
        ] {
            assert!(
                is_sensitive_shell_command(sensitive),
                "expected sensitive shell command to be dropped: {sensitive:?}"
            );
            assert!(
                tool_text(&tool_with_args("Bash", Some(json!({"command": sensitive})))).is_none(),
                "expected tool_text=None for sensitive command: {sensitive:?}"
            );
        }

        let multi_key_sensitive = tool_with_args(
            "Bash",
            Some(json!({
                "command": "git push origin main",
                "cmd": "cat .env"
            })),
        );
        assert!(
            tool_text(&multi_key_sensitive).is_none(),
            "sensitive second command key must drop the shell call"
        );
    }

    #[test]
    fn pack_context_items_enforces_token_and_item_caps_atomically_and_tool_schema_validates() {
        let items = vec![
            item("m1", &"a".repeat(80)),
            item("m2", &"b".repeat(800)),
            item("m3", &"c".repeat(80)),
            item("m4", &"d".repeat(80)),
        ];
        let packed = pack_context_items(items, 2, 50, MAX_BYTES);
        assert_eq!(packed.len(), 2);
        assert_eq!(packed[0].id.as_deref(), Some("m1"));
        assert_eq!(packed[0].content.len(), 80);
        assert_eq!(packed[1].id.as_deref(), Some("m3"));
        assert_eq!(packed[1].content.len(), 80);

        let schema = tool_guard_schema().unwrap_or_else(|e| panic!("{e}"));
        let empty_val = serde_json::to_value(ToolGuardReply::default()).unwrap_or(Value::Null);
        assert!(schema.is_valid(&empty_val));
        let with_ctx = serde_json::to_value(ToolGuardReply {
            decision: None,
            reason: None,
            context: vec![item("curated:m1", "[curated | from:m1] Use Postgres 18.")],
        })
        .unwrap_or(Value::Null);
        assert!(schema.is_valid(&with_ctx));
    }

    #[test]
    fn harness_drain_allowlist_matches_all_27_adapter_render_implementations() {
        let marker = "CURATED_PARITY_MARKER_991";
        let outcome = aclp_hooks::Outcome {
            context: vec![marker.to_owned()],
            blocked: None,
            ..aclp_hooks::Outcome::default()
        };
        let session_events = [
            "SessionStart",
            "sessionStart",
            "session.start",
            "session.started",
            "session_start",
            "initialize",
        ];
        let tool_events = [
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "BeforeToolCall",
            "AfterToolCall",
            "preToolUse",
            "postToolUse",
            "postToolUseFailure",
            "tool.call",
            "tool.result",
            "tool.before",
            "tool.after",
            "before_tool_call",
            "after_tool_call",
            "pre_tool_call",
            "post_tool_call",
            "tool.execute.before",
            "tool.execute.after",
            "pre_run_command",
            "post_run_command",
        ];

        for harness in aclp_hooks::ALL_HARNESSES {
            let adapter = aclp_hooks::adapter_for(harness);
            let renders_session = adapter
                .events()
                .iter()
                .filter(|ev| session_events.contains(ev))
                .any(|ev| {
                    adapter
                        .render(ev, &outcome, None)
                        .stdout
                        .as_deref()
                        .is_some_and(|s| s.contains(marker))
                });
            assert_eq!(
                harness_supports_session_context(harness),
                renders_session,
                "{harness} session-context allowlist mismatch"
            );

            let renders_tool = adapter
                .events()
                .iter()
                .filter(|ev| tool_events.contains(ev))
                .any(|ev| {
                    adapter
                        .render(ev, &outcome, None)
                        .stdout
                        .as_deref()
                        .is_some_and(|s| s.contains(marker))
                });
            assert_eq!(
                harness_supports_tool_context(harness),
                renders_tool,
                "{harness} tool-context allowlist mismatch"
            );

            let mut ctx = CallContext::default();
            ctx.client = Some(format!("aclp/0.4.1 {}", harness.as_str()));
            assert_eq!(
                aclp_client_supports_session_context(&ctx),
                renders_session,
                "{harness} ACLP client session allowlist mismatch"
            );
            assert_eq!(
                aclp_client_supports_tool_context(&ctx),
                renders_tool,
                "{harness} ACLP client tool allowlist mismatch"
            );
            assert_eq!(
                aclp_client_supports_prompt_context(&ctx),
                adapter.support() == aclp_hooks::Support::Lifecycle,
                "{harness} ACLP client prompt/curate allowlist mismatch"
            );
        }

        let default_ctx = CallContext::default();
        assert!(aclp_client_supports_session_context(&default_ctx));
        assert!(aclp_client_supports_tool_context(&default_ctx));
        assert!(aclp_client_supports_prompt_context(&default_ctx));

        for non_tool in ["cline-cli", "omp", "antigravity", "cursor"] {
            let mut ctx = CallContext::default();
            ctx.client = Some(format!("aclp/0.4.1 {non_tool}"));
            assert!(
                !aclp_client_supports_tool_context(&ctx),
                "{non_tool} must not drain on tool events"
            );
        }
    }

    fn user_level_recall() -> superaligned::RecallResult {
        serde_json::from_value(json!({
            "context": "",
            "truncated": false,
            "includedMemories": [],
            "omitted": [],
            "settings": {},
            "memories": [
                {"id": "mem-selected", "content": "Selected principle.", "category": "principle"},
                {"id": "mem-unselected", "content": "Unselected principle.", "category": "principle"},
                {"id": "mem-weak", "content": "Weak selected preference.", "category": "preference"},
                {"id": "mem-fact", "content": "Default fact.", "category": "fact"}
            ],
            "trace": {
                "selected": [
                    {"id": "mem-selected", "score": 1.20},
                    {"id": "mem-weak", "score": 0.40}
                ]
            }
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn user_level_memories_require_trace_selected_when_the_selected_filter_applies() {
        let (kept, dropped) = user_level_memories(user_level_recall(), None, true);
        let kept_ids: Vec<&str> = kept.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["mem-selected", "mem-weak"]);
        assert_eq!(dropped, vec!["mem-unselected".to_owned()]);

        let (kept, dropped) = user_level_memories(user_level_recall(), Some(0.85), true);
        let kept_ids: Vec<&str> = kept.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["mem-selected"]);
        assert_eq!(
            dropped,
            vec!["mem-unselected".to_owned(), "mem-weak".to_owned()]
        );

        let (kept, dropped) = user_level_memories(user_level_recall(), None, false);
        let kept_ids: Vec<&str> = kept.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["mem-selected", "mem-unselected", "mem-weak"]);
        assert!(dropped.is_empty());
    }

    #[test]
    fn subagent_turns_skip_spool_by_default_and_capture_when_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-subagent-spool-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        hooks.record_child_agent("parent-s", Some("child-s"), Some("reviewer"));
        hooks.capture(
            "parent-s",
            "user",
            "Parent prompt stays captured".to_owned(),
        );
        hooks.capture(
            "child-s",
            "user",
            "Subagent prompt skipped by default".to_owned(),
        );
        hooks.capture(
            "child-s",
            "assistant",
            "Subagent reply skipped by default".to_owned(),
        );

        let due = buf.due(std::time::Duration::ZERO);
        assert_eq!(due.len(), 1, "{due:?}");
        assert_eq!(due[0].0, "parent-s");
        assert_eq!(due[0].1.len(), 1);
        assert_eq!(due[0].1[0].content, "Parent prompt stays captured");

        let dir_opt = std::env::temp_dir().join(format!(
            "superaligned-worker-subagent-spool-on-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (mut hooks_on, buf_on) = make_test_hooks(&dir_opt);
        hooks_on.meta.capture_subagents = true;
        hooks_on.record_child_agent("parent-s", Some("child-s"), Some("reviewer"));
        hooks_on.capture(
            "child-s",
            "user",
            "Subagent prompt captured on opt-in".to_owned(),
        );
        let due_on = buf_on.due(std::time::Duration::ZERO);
        assert_eq!(due_on.len(), 1, "{due_on:?}");
        assert_eq!(due_on[0].0, "child-s");
        assert_eq!(due_on[0].1[0].content, "Subagent prompt captured on opt-in");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir_opt);
    }

    #[tokio::test]
    async fn subagent_stop_and_in_process_child_tools_do_not_capture_or_poison_parent() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-child-events-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        let claude = aclp_hooks::adapter_for(aclp_hooks::HarnessId::ClaudeCode);

        for (event, payload) in [
            (
                "SubagentStart",
                json!({
                    "session_id": "cc-p",
                    "agent_id": "child-1",
                    "agent_type": "reviewer"
                }),
            ),
            (
                "PreToolUse",
                json!({
                    "session_id": "cc-p",
                    "agent_id": "child-1",
                    "agent_type": "reviewer",
                    "tool_name": "Write",
                    "tool_input": {"file_path": "subagent.rs"}
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "session_id": "cc-p",
                    "agent_id": "child-1",
                    "agent_type": "reviewer",
                    "tool_name": "Write",
                    "tool_input": {"file_path": "subagent.rs"}
                }),
            ),
            (
                "SubagentStop",
                json!({
                    "session_id": "cc-p",
                    "agent_id": "child-1",
                    "agent_type": "reviewer",
                    "last_assistant_message": "Child subagent reply should not spool."
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "session_id": "cc-p",
                    "tool_name": "Edit",
                    "tool_input": {"file_path": "parent.rs"}
                }),
            ),
        ] {
            let scope = if matches!(event, "SubagentStart" | "SubagentStop") {
                None
            } else {
                SessionScope::from_value(&payload, Some("cc-p"))
            };
            for msg in claude.map_event(event, &payload, None) {
                match &msg.event {
                    aclp_hooks::AclpEvent::AgentStarted(p) => hooks.on_agent_started(p, None),
                    aclp_hooks::AclpEvent::ToolRequested(p) => {
                        let _ = hooks.on_tool_requested(p, None, scope.clone(), false).await;
                    }
                    aclp_hooks::AclpEvent::ToolFinished(p) => {
                        let _ = hooks
                            .on_tool_finished(p, None, scope.clone(), true, true)
                            .await;
                    }
                    aclp_hooks::AclpEvent::ModelFinished(p) => {
                        hooks.on_model_finished(p, None, scope.clone());
                    }
                    _ => {}
                }
            }
        }

        assert!(!hooks.sessions.is_subagent("cc-p"));
        assert_eq!(hooks.sessions.agent_id("cc-p"), None);
        assert_eq!(hooks.sessions.agent_type("cc-p"), None);
        assert!(hooks.sessions.is_subagent("child-1"));

        let due = buf.due(std::time::Duration::ZERO);
        assert_eq!(due.len(), 1, "{due:?}");
        assert_eq!(due[0].0, "cc-p");
        assert_eq!(due[0].1.len(), 1, "{due:?}");
        assert!(due[0].1[0].content.contains("parent.rs"), "{due:?}");
        assert!(!due[0].1[0].content.contains("subagent.rs"), "{due:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn antigravity_pre_invocation_deduplicates_repeated_last_user_input() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-ag-dedup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, buf) = make_test_hooks(&dir);
        hooks.set_session_harness("ag-1", Some("antigravity"));

        let first: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-1",
            "content": [{"type": "text", "text": "Fix the flaky hook test"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let repeat_ws: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-1",
            "content": [{"type": "text", "text": "  Fix\tthe\nflaky  hook test  "}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let repeat_zero: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-1",
            "content": [{"type": "text", "text": "Fix the flaky hook test"}],
            "structuredContent": {"invocationNum": 0}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let child_repeat: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-1",
            "agentId": "child-ag",
            "content": [{"type": "text", "text": "Child inline prompt should not replace parent hash"}],
            "structuredContent": {"agentType": "reviewer"}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let next_prompt: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-1",
            "content": [{"type": "text", "text": "Now verify clippy and tests"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));

        let r1 = hooks
            .on_input_submitted(&first, None, None, false, false)
            .await;
        assert_eq!(hooks.recent_recall_failures(None), 1);
        assert_eq!(r1.warnings.len(), 1);

        let r2 = hooks
            .on_input_submitted(&repeat_ws, None, None, false, false)
            .await;
        let r3 = hooks
            .on_input_submitted(&repeat_zero, None, None, false, false)
            .await;
        assert!(r2.context.is_empty());
        assert!(r2.warnings.is_empty());
        assert!(r3.context.is_empty());
        assert!(r3.warnings.is_empty());
        assert_eq!(hooks.recent_recall_failures(None), 1);

        let _ = hooks
            .on_input_submitted(&child_repeat, None, None, false, false)
            .await;
        let r4 = hooks
            .on_input_submitted(&first, None, None, false, false)
            .await;
        assert!(r4.warnings.is_empty());

        let r5 = hooks
            .on_input_submitted(&next_prompt, None, None, false, false)
            .await;
        assert_eq!(r5.warnings.len(), 1);
        assert_eq!(
            hooks
                .usage
                .snapshot("ag-1", None, true)
                .and_then(|m| m.get("turns").and_then(Value::as_u64)),
            Some(3)
        );

        let due = buf.due(std::time::Duration::ZERO);
        let ag_turns: Vec<&str> = due
            .iter()
            .filter(|(s, _)| s == "ag-1")
            .flat_map(|(_, turns)| turns.iter().map(|t| t.content.as_str()))
            .collect();
        assert_eq!(
            ag_turns,
            vec!["Fix the flaky hook test", "Now verify clippy and tests"]
        );

        hooks.set_session_harness("cc-1", Some("claude-code"));
        let cc_prompt: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "cc-1",
            "content": [{"type": "text", "text": "Run the same prompt twice"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_input_submitted(&cc_prompt, None, None, true, false)
            .await;
        let _ = hooks
            .on_input_submitted(&cc_prompt, None, None, true, false)
            .await;
        assert_eq!(
            hooks
                .usage
                .snapshot("cc-1", None, true)
                .and_then(|m| m.get("turns").and_then(Value::as_u64)),
            Some(2)
        );

        let cc_inv: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "cc-2",
            "content": [{"type": "text", "text": "Explicit invocationNum triggers dedup"}],
            "structuredContent": {"invocationNum": 0}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_input_submitted(&cc_inv, None, None, true, false)
            .await;
        let _ = hooks
            .on_input_submitted(&cc_inv, None, None, true, false)
            .await;
        assert_eq!(
            hooks
                .usage
                .snapshot("cc-2", None, true)
                .and_then(|m| m.get("turns").and_then(Value::as_u64)),
            Some(1)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn spawn_failure_recall_mock(
        delay: Duration,
        response: Value,
    ) -> (String, Arc<Mutex<Vec<Value>>>) {
        use axum::{Json, Router, extract::State, routing::post};

        let log: Arc<Mutex<Vec<Value>>> = Arc::default();
        let router = Router::new()
            .route(
                "/v1/graphs/{graph}/recalls",
                post(
                    move |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| {
                        let response = response.clone();
                        async move {
                            if let Ok(mut g) = log.lock() {
                                g.push(body);
                            }
                            if !delay.is_zero() {
                                tokio::time::sleep(delay).await;
                            }
                            Json(response)
                        }
                    },
                ),
            )
            .with_state(Arc::clone(&log));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind mock: {e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), log)
    }

    fn make_mock_hooks(dir: &std::path::Path, base_url: String) -> Hooks {
        let (mut hooks, _) = make_test_hooks(dir);
        let client = Client::builder(&base_url)
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        hooks.curator = Curator::new(CuratorConfig::default(), client.clone())
            .unwrap_or_else(|e| panic!("{e}"));
        hooks.client = client;
        hooks.meta.server_url = base_url;
        hooks
    }

    fn failed_tool(
        session: &str,
        tool: &str,
        args: Value,
        message: &str,
        structured: Option<Value>,
    ) -> ToolFinishedParams {
        let mut outcome = json!({
            "status": "failed",
            "error": {"code": "tool_error", "message": message}
        });
        if let Some(sc) = structured {
            outcome["output"] = json!({"content": [], "structuredContent": sc});
        }
        serde_json::from_value(json!({
            "sessionId": session,
            "call": {"name": tool, "arguments": args},
            "outcome": outcome
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[tokio::test]
    async fn failure_recall_returns_fix_and_playbook_with_curator_off_and_enforces_isolation() {
        let secret = format!("{}{}", "sk-proj-", "0123456789abcdef0123456789");
        let response = json!({
            "context": "",
            "truncated": false,
            "includedMemories": [{"id": "mem-fix", "locator": "default/mem-fix.md"}],
            "omitted": [],
            "playbookIds": ["pb-recover-1"],
            "playbooks": [{
                "id": "pb-recover-1",
                "nodeType": "playbook",
                "name": "Recover Migration Failure",
                "lifecycle": "active",
                "context": "Intent: Recover from locked migration\n1. Release lock: SELECT pg_advisory_unlock(42);"
            }],
            "settings": {},
            "memories": [
                {
                    "id": "mem-fix",
                    "content": "Run cargo test with --locked after syncing Cargo.lock.",
                    "category": "gotcha",
                    "workspace": "atlas",
                    "tags": ["space:team", "role:builder"]
                },
                {
                    "id": "mem-other-space",
                    "content": "Secret note from another space.",
                    "category": "gotcha",
                    "workspace": "atlas",
                    "tags": ["space:other"]
                },
                {
                    "id": "mem-other-role",
                    "content": "Reviewer-only note.",
                    "category": "gotcha",
                    "workspace": "atlas",
                    "tags": ["role:reviewer"]
                }
            ],
            "trace": {
                "selected": [
                    {"id": "mem-fix", "score": 1.1},
                    {"id": "mem-other-space", "score": 1.2},
                    {"id": "mem-other-role", "score": 1.2}
                ]
            }
        });
        let (base_url, recalls) = spawn_failure_recall_mock(Duration::ZERO, response).await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-fail-recall-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut hooks = make_mock_hooks(&dir, base_url);
        hooks.meta.include_playbooks = false;
        hooks.meta.strict_workspace = true;
        hooks.meta.curator.mode = crate::config::CuratorMode::Off;
        hooks.set_session_harness("cc-fail", Some("claude-code"));

        let scope = SessionScope {
            agent_type: Some("builder".to_owned()),
            ..SessionScope::default()
        };
        let params = failed_tool(
            "cc-fail",
            "Bash",
            json!({"command": format!("OPENAI_API_KEY={secret} cargo test --workspace")}),
            &format!("error: migration lock timeout OPENAI_API_KEY={secret}"),
            Some(json!({"cwd": "/w/atlas", "repo": "atlas", "space": "team"})),
        );
        let reply = hooks
            .on_tool_finished(&params, None, Some(scope), true, true)
            .await;

        assert!(
            reply
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("pb-recover-1")),
            "{:?}",
            reply.context
        );
        assert!(
            reply
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("mem-fix")),
            "{:?}",
            reply.context
        );
        assert!(
            !reply
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("mem-other-space")),
            "{:?}",
            reply.context
        );
        assert!(
            !reply
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("mem-other-role")),
            "{:?}",
            reply.context
        );
        assert_eq!(
            hooks.sessions.delivered_playbook_ids("cc-fail"),
            vec!["pb-recover-1".to_owned()]
        );

        let recorded = recalls.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(recorded.len(), 1);
        let req = &recorded[0];
        assert_eq!(req["includePlaybooks"], true, "{req}");
        assert_eq!(req["maxHops"], 0, "{req}");
        assert_eq!(req["strictWorkspace"], true, "{req}");
        assert_eq!(req["workspace"], "atlas", "{req}");
        let query = req["prompt"].as_str().unwrap_or_default();
        assert!(query.contains("Bash"), "{query}");
        assert!(query.contains("cargo"), "{query}");
        assert!(query.contains("migration lock timeout"), "{query}");
        assert!(!query.contains(&secret), "secret leaked in query: {query}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failure_recall_times_out_within_two_seconds_and_fails_open() {
        let (base_url, recalls) = spawn_failure_recall_mock(
            Duration::from_secs(5),
            json!({
                "context": "",
                "truncated": false,
                "includedMemories": [],
                "omitted": [],
                "settings": {},
                "memories": []
            }),
        )
        .await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-fail-timeout-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let hooks = make_mock_hooks(&dir, base_url);
        let params = failed_tool(
            "cc-slow",
            "Bash",
            json!({"command": "cargo test"}),
            "connection refused",
            None,
        );
        let started = std::time::Instant::now();
        let reply = hooks
            .on_tool_finished(&params, None, None, true, true)
            .await;
        let elapsed = started.elapsed();

        assert!(reply.context.is_empty());
        assert!(elapsed < Duration::from_millis(2500), "took {elapsed:?}");
        assert_eq!(
            recalls.lock().unwrap_or_else(PoisonError::into_inner).len(),
            1
        );
        assert_eq!(hooks.recent_recall_failures(None), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failure_recall_deduplicates_error_signatures_and_ignores_child_events() {
        let response = json!({
            "context": "",
            "truncated": false,
            "includedMemories": [{"id": "mem-fix", "locator": "default/mem-fix.md"}],
            "omitted": [],
            "settings": {},
            "memories": [{
                "id": "mem-fix",
                "content": "Retry with --no-fail-fast to inspect all errors.",
                "category": "gotcha"
            }]
        });
        let (base_url, recalls) = spawn_failure_recall_mock(Duration::ZERO, response).await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-fail-dedup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut hooks = make_mock_hooks(&dir, base_url);
        hooks.meta.session_dedup = false;

        let f1 = failed_tool(
            "cc-dedup",
            "Bash",
            json!({"command": "cargo test"}),
            "2026-11-22T10:00:00Z /tmp/run-1/lib.rs:12:3 test timed out after 500ms",
            None,
        );
        let f2 = failed_tool(
            "cc-dedup",
            "bash",
            json!({"command": "cargo test"}),
            "2026-11-23T11:30:00Z /tmp/run-2/lib.rs:88:9 test timed out after 900ms",
            None,
        );
        let mut child = failed_tool(
            "cc-dedup",
            "Bash",
            json!({"command": "cargo check"}),
            "error[E0425]: cannot find value in child",
            Some(json!({"agentType": "reviewer"})),
        );
        child.agent_id = Some("child-1".to_owned());
        let distinct = failed_tool(
            "cc-dedup",
            "Bash",
            json!({"command": "cargo build"}),
            "error[E0308]: mismatched types",
            None,
        );

        let r1 = hooks.on_tool_finished(&f1, None, None, true, true).await;
        assert_eq!(r1.context.len(), 1);
        assert_eq!(
            recalls.lock().unwrap_or_else(PoisonError::into_inner).len(),
            1
        );

        let r2 = hooks.on_tool_finished(&f2, None, None, true, true).await;
        assert!(r2.context.is_empty());
        assert_eq!(
            recalls.lock().unwrap_or_else(PoisonError::into_inner).len(),
            1
        );

        let r_child = hooks.on_tool_finished(&child, None, None, true, true).await;
        assert!(r_child.context.is_empty());
        assert_eq!(
            recalls.lock().unwrap_or_else(PoisonError::into_inner).len(),
            1
        );

        let r3 = hooks
            .on_tool_finished(&distinct, None, None, true, true)
            .await;
        assert_eq!(r3.context.len(), 1);
        assert_eq!(
            recalls.lock().unwrap_or_else(PoisonError::into_inner).len(),
            2
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn non_tool_context_harness_queues_failure_recall_and_drains_on_next_pre_invocation() {
        let response = json!({
            "context": "",
            "truncated": false,
            "includedMemories": [{"id": "mem-ag-fix", "locator": "default/mem-ag-fix.md"}],
            "omitted": [],
            "playbookIds": ["pb-ag-recover"],
            "playbooks": [{
                "id": "pb-ag-recover",
                "nodeType": "playbook",
                "name": "Recover Build",
                "lifecycle": "active",
                "context": "Intent: Recover broken build\n1. Clean target cache"
            }],
            "settings": {},
            "memories": [{
                "id": "mem-ag-fix",
                "content": "Unset RUSTUP_TOOLCHAIN before running cargo.",
                "category": "gotcha",
                "workspace": "atlas"
            }]
        });
        let (base_url, _) = spawn_failure_recall_mock(Duration::ZERO, response).await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-ag-fail-queue-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let hooks = make_mock_hooks(&dir, base_url);
        hooks.set_session_harness("ag-q", Some("antigravity"));
        let atlas = Some(Workspace {
            name: "atlas".to_owned(),
            path: Some("/w/atlas".to_owned()),
            branch: None,
        });

        let initial_prompt: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-q",
            "content": [{"type": "text", "text": "Fix the build failure in atlas"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let _ = hooks
            .on_input_submitted(&initial_prompt, atlas.clone(), None, true, true)
            .await;

        let fail1 = failed_tool(
            "ag-q",
            "run_command",
            json!({"CommandLine": "cargo test"}),
            "toolchain not installed",
            None,
        );
        let fail_reply = hooks
            .on_tool_finished(&fail1, atlas.clone(), None, false, true)
            .await;
        assert!(fail_reply.context.is_empty());
        assert!(!hooks.sessions.was_injected("ag-q", "mem-ag-fix"));
        assert!(hooks.sessions.delivered_playbook_ids("ag-q").is_empty());

        let inv1: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-q",
            "content": [{"type": "text", "text": "Fix the build failure in atlas"}],
            "structuredContent": {"invocationNum": 1}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let drain1 = hooks
            .on_input_submitted(&inv1, atlas.clone(), None, false, true)
            .await;
        assert!(
            drain1
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("pb-ag-recover")),
            "{:?}",
            drain1.context
        );
        assert!(
            drain1
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("mem-ag-fix")),
            "{:?}",
            drain1.context
        );
        assert!(hooks.sessions.was_injected("ag-q", "mem-ag-fix"));
        assert_eq!(
            hooks.sessions.delivered_playbook_ids("ag-q"),
            vec!["pb-ag-recover".to_owned()]
        );

        let drain_again = hooks
            .on_input_submitted(&inv1, atlas.clone(), None, false, true)
            .await;
        assert!(drain_again.context.is_empty());

        hooks.sessions.clear_injected("ag-q");
        let fail2 = failed_tool(
            "ag-q",
            "run_command",
            json!({"CommandLine": "cargo build"}),
            "linker error undefined reference",
            None,
        );
        assert!(
            hooks
                .on_tool_finished(&fail2, atlas.clone(), None, false, true)
                .await
                .context
                .is_empty()
        );
        let repeated = hooks
            .on_input_submitted(&initial_prompt, atlas.clone(), None, false, true)
            .await;
        assert!(
            repeated
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("mem-ag-fix")),
            "{:?}",
            repeated.context
        );

        hooks.sessions.clear_injected("ag-q");
        let fail3 = failed_tool(
            "ag-q",
            "run_command",
            json!({"CommandLine": "cargo clippy"}),
            "clippy lint failed on atlas",
            None,
        );
        let _ = hooks
            .on_tool_finished(&fail3, atlas, None, false, true)
            .await;
        let moved: WorkspaceChangedParams = serde_json::from_value(json!({
            "sessionId": "ag-q",
            "change": "updated",
            "workspace": {"uri": "file:///w/other", "name": "other"}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        hooks.on_workspace_changed(&moved);
        let after_move = hooks
            .on_input_submitted(&inv1, None, None, false, true)
            .await;
        assert!(after_move.context.is_empty(), "{:?}", after_move.context);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn input_submitted_never_double_delivers_overlapping_failure_and_prompt_items() {
        let response = json!({
            "context": "",
            "truncated": false,
            "includedMemories": [{"id": "mem-shared", "locator": "default/mem-shared.md"}],
            "omitted": [],
            "playbookIds": ["pb-shared"],
            "playbooks": [{
                "id": "pb-shared",
                "nodeType": "playbook",
                "name": "Shared Recovery Playbook",
                "lifecycle": "active",
                "context": "Intent: Recover shared failure\n1. Inspect logs"
            }],
            "settings": {},
            "memories": [{
                "id": "mem-shared",
                "content": "Shared recovery fix.",
                "category": "gotcha",
                "workspace": "atlas"
            }],
            "trace": {
                "selected": [{"id": "mem-shared", "score": 1.5}]
            }
        });
        let (base_url, _) = spawn_failure_recall_mock(Duration::ZERO, response).await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-overlap-dedup-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let atlas = Workspace {
            name: "atlas".to_owned(),
            path: Some("/w/atlas".to_owned()),
            branch: None,
        };
        let prompt: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": "ag-overlap",
            "content": [{"type": "text", "text": "Fix the shared recovery failure"}]
        }))
        .unwrap_or_else(|e| panic!("{e}"));

        for (dedup, include_pb, prev_score) in [
            (false, true, None),
            (false, false, None),
            (true, true, Some(1.0)),
        ] {
            let mut hooks = make_mock_hooks(&dir, base_url.clone());
            hooks.meta.session_dedup = dedup;
            hooks.meta.include_playbooks = include_pb;
            hooks.set_session_harness("ag-overlap", Some("antigravity"));
            hooks
                .sessions
                .set_workspace("ag-overlap", Some(atlas.clone()));
            if let Some(score) = prev_score {
                hooks.sessions.mark_injected(
                    "ag-overlap",
                    [(
                        "mem-shared".to_owned(),
                        content_fingerprint("Shared recovery fix."),
                        Some(score),
                    )],
                );
            }
            let ctx = hooks.pending_failure_context("ag-overlap");
            let failure_gen = hooks.sessions.failure_generation("ag-overlap");
            assert!(hooks.sessions.queue_pending_failure_recalls(
                "ag-overlap",
                failure_gen,
                &ctx,
                [
                    session::PendingFailureItem {
                        item: ContextItem::with_id(
                            "pb-shared".to_owned(),
                            "Intent: Recover shared failure\n1. Inspect logs".to_owned(),
                        ),
                        kind: session::PendingFailureKind::Playbook {
                            summary: "Shared Recovery Playbook".to_owned(),
                        },
                        fingerprint: crate::playbooks::playbook_fingerprint(
                            "Intent: Recover shared failure\n1. Inspect logs",
                        ),
                        context: ctx.clone(),
                    },
                    session::PendingFailureItem {
                        item: ContextItem::with_id(
                            "mem-shared".to_owned(),
                            "Shared recovery fix.".to_owned(),
                        ),
                        kind: session::PendingFailureKind::Memory {
                            score: prev_score.or(Some(1.5))
                        },
                        fingerprint: content_fingerprint("Shared recovery fix."),
                        context: ctx.clone(),
                    },
                ],
            ));
            let reply = hooks
                .on_input_submitted(&prompt, Some(atlas.clone()), None, false, true)
                .await;
            let ids: Vec<&str> = reply
                .context
                .iter()
                .filter_map(|c| c.id.as_deref())
                .collect();
            let unique: HashSet<&str> = ids.iter().copied().collect();
            assert_eq!(
                ids.len(),
                unique.len(),
                "dedup={dedup} include_pb={include_pb} ids={ids:?}"
            );
            assert!(unique.contains("mem-shared"), "{ids:?}");
            assert!(unique.contains("pb-shared"), "{ids:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn in_flight_failure_recall_does_not_resurrect_or_enqueue_after_end_or_scope_change() {
        let response = json!({
            "context": "",
            "truncated": false,
            "includedMemories": [{"id": "mem-late", "locator": "default/mem-late.md"}],
            "omitted": [],
            "settings": {},
            "memories": [{
                "id": "mem-late",
                "content": "Late failure recall result.",
                "category": "gotcha",
                "workspace": "atlas"
            }]
        });
        let (base_url, _) = spawn_failure_recall_mock(Duration::from_millis(200), response).await;
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-inflight-gen-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let hooks = Arc::new(make_mock_hooks(&dir, base_url));
        let atlas = Some(Workspace {
            name: "atlas".to_owned(),
            path: Some("/w/atlas".to_owned()),
            branch: None,
        });

        let sid_end = "ag-end-mid";
        hooks.set_session_harness(sid_end, Some("antigravity"));
        hooks.sessions.set_workspace(sid_end, atlas.clone());
        let h1 = Arc::clone(&hooks);
        let a1 = atlas.clone();
        let task_end = tokio::spawn(async move {
            let fail = failed_tool(
                sid_end,
                "Bash",
                json!({"command": "cargo test"}),
                "boom 1",
                None,
            );
            h1.on_tool_finished(&fail, a1, None, false, true).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let end_params: SessionEndedParams =
            serde_json::from_value(json!({"sessionId": sid_end})).unwrap_or_else(|e| panic!("{e}"));
        hooks.on_session_ended(&end_params);
        let r_end = task_end.await.unwrap_or_else(|e| panic!("{e}"));
        assert!(r_end.context.is_empty());
        assert!(!hooks.sessions.contains(sid_end));

        let sid_cmp = "ag-compact-mid";
        hooks.set_session_harness(sid_cmp, Some("antigravity"));
        hooks.sessions.set_workspace(sid_cmp, atlas.clone());
        let h2 = Arc::clone(&hooks);
        let a2 = atlas.clone();
        let task_cmp = tokio::spawn(async move {
            let fail = failed_tool(
                sid_cmp,
                "Bash",
                json!({"command": "cargo test"}),
                "boom 2",
                None,
            );
            h2.on_tool_finished(&fail, a2, None, false, true).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let cmp_params: ContextCompactionRequestedParams =
            serde_json::from_value(json!({"sessionId": sid_cmp})).unwrap_or_else(|e| panic!("{e}"));
        hooks.on_compaction_requested(&cmp_params, None, None);
        let _ = task_cmp.await.unwrap_or_else(|e| panic!("{e}"));
        let inv1: InputSubmittedParams = serde_json::from_value(json!({
            "sessionId": sid_cmp,
            "content": [{"type": "text", "text": "continue"}],
            "structuredContent": {"invocationNum": 1}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            hooks
                .on_input_submitted(&inv1, atlas.clone(), None, false, true)
                .await
                .context
                .is_empty()
        );

        let sid_ws = "cc-ws-mid";
        hooks.set_session_harness(sid_ws, Some("claude-code"));
        hooks.sessions.set_workspace(sid_ws, atlas.clone());
        let h3 = Arc::clone(&hooks);
        let a3 = atlas.clone();
        let task_ws = tokio::spawn(async move {
            let fail = failed_tool(
                sid_ws,
                "Bash",
                json!({"command": "cargo test"}),
                "boom 3",
                None,
            );
            h3.on_tool_finished(&fail, a3, None, true, true).await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let moved: WorkspaceChangedParams = serde_json::from_value(json!({
            "sessionId": sid_ws,
            "change": "updated",
            "workspace": {"uri": "file:///w/other", "name": "other"}
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        hooks.on_workspace_changed(&moved);
        let r_ws = task_ws.await.unwrap_or_else(|e| panic!("{e}"));
        assert!(r_ws.context.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fetch_rendered_playbooks_and_inline_recall_enforce_strict_workspace() {
        let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let q_state = Arc::clone(&seen_queries);
        let router = axum::Router::new()
            .route(
                "/v1/graphs/{graph}/recalls",
                axum::routing::post(|| async move {
                    axum::Json(json!({
                        "context": "",
                        "truncated": false,
                        "memories": [],
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "playbookIds": ["pb-billing", "pb-global", "pb-other"],
                        "playbooks": [
                            {
                                "id": "pb-billing",
                                "nodeType": "playbook",
                                "name": "Deploy Billing",
                                "lifecycle": "active",
                                "context": "[PLAYBOOK: Deploy Billing | ACTIVE | workspace: billing]\nIntent: Ship billing safely\n1. Build: cargo build --release --locked"
                            },
                            {
                                "id": "pb-global",
                                "nodeType": "playbook",
                                "name": "Global Tag",
                                "lifecycle": "active",
                                "context": "[PLAYBOOK: Global Tag | ACTIVE]\nIntent: Cut release tag\n1. Tag: git tag v1.0.0"
                            },
                            {
                                "id": "pb-other",
                                "nodeType": "playbook",
                                "name": "Other Repo",
                                "lifecycle": "active",
                                "context": "[PLAYBOOK: Other Repo | ACTIVE | workspace: orbit]\nIntent: Ship orbit\n1. Ship: deploy orbit"
                            }
                        ]
                    }))
                }),
            )
            .route(
                "/v1/internal/graphs/{graph}/playbooks",
                axum::routing::get(
                    move |axum::extract::RawQuery(q): axum::extract::RawQuery| {
                        let q_state = Arc::clone(&q_state);
                        async move {
                            q_state
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(q.unwrap_or_default());
                            axum::Json(json!({
                                "playbooks": [
                                    {
                                        "id": "pb-billing",
                                        "name": "Deploy Billing",
                                        "workspace": "billing",
                                        "intent": "Ship billing safely",
                                        "lifecycle": "active",
                                        "steps": [{
                                            "title": "Build",
                                            "action": "cargo build --release --locked",
                                            "verify": "cargo test --locked"
                                        }]
                                    },
                                    {
                                        "id": "pb-global",
                                        "name": "Global Tag",
                                        "intent": "Cut release tag",
                                        "lifecycle": "active",
                                        "steps": [{
                                            "title": "Tag",
                                            "action": "git tag v1.0.0"
                                        }]
                                    },
                                    {
                                        "id": "pb-other",
                                        "name": "Other Repo",
                                        "workspace": "orbit",
                                        "intent": "Ship orbit",
                                        "lifecycle": "active",
                                        "steps": [{
                                            "title": "Ship",
                                            "action": "deploy orbit"
                                        }]
                                    }
                                ]
                            }))
                        }
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-pb-ws-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut hooks = make_mock_hooks(&dir, format!("http://{addr}"));
        hooks.playbook_http = Some(reqwest::Client::new());
        hooks.meta.strict_workspace = true;

        let billing = Workspace::from_ref("file:///w/billing", None);
        hooks.sessions.set_workspace("s-scoped", billing);
        let mut inj = Injection::default();
        let (pbs, _, _) = hooks
            .recall_candidates(
                "s-scoped",
                "deploy billing service",
                600,
                &HashSet::new(),
                &mut inj,
                Lookup::Prompt,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let scoped_inline_ids: Vec<&str> = pbs
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(scoped_inline_ids, vec!["pb-billing", "pb-global"]);

        let mut inj_none = Injection::default();
        let (pbs_none, _, _) = hooks
            .recall_candidates(
                "s-no-ws",
                "deploy billing service",
                600,
                &HashSet::new(),
                &mut inj_none,
                Lookup::Prompt,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let none_inline_ids: Vec<&str> = pbs_none
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(none_inline_ids, vec!["pb-global"]);

        let wanted = vec![
            "pb-billing".to_owned(),
            "pb-global".to_owned(),
            "pb-other".to_owned(),
        ];
        let scoped = hooks
            .fetch_rendered_playbooks("default", Some("billing"), &wanted, &HashSet::new())
            .await;
        let scoped_ids: Vec<&str> = scoped
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(scoped_ids, vec!["pb-billing", "pb-global"]);

        let global_only = hooks
            .fetch_rendered_playbooks("default", None, &wanted, &HashSet::new())
            .await;
        let global_ids: Vec<&str> = global_only
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(global_ids, vec!["pb-global"]);

        hooks.meta.strict_workspace = false;
        let mut inj_relaxed = Injection::default();
        let (pbs_relaxed, _, _) = hooks
            .recall_candidates(
                "s-no-ws",
                "deploy billing service",
                600,
                &HashSet::new(),
                &mut inj_relaxed,
                Lookup::Prompt,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let relaxed_inline_ids: Vec<&str> = pbs_relaxed
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(
            relaxed_inline_ids,
            vec!["pb-billing", "pb-global", "pb-other"]
        );

        let relaxed = hooks
            .fetch_rendered_playbooks("default", None, &wanted, &HashSet::new())
            .await;
        let relaxed_ids: Vec<&str> = relaxed
            .iter()
            .filter_map(|(item, _)| item.id.as_deref())
            .collect();
        assert_eq!(relaxed_ids, vec!["pb-billing", "pb-global", "pb-other"]);

        let queries = seen_queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(!queries.is_empty());
        assert!(
            queries.iter().all(|q| !q.contains("workspace=")),
            "{queries:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn playbook_report_nudge_tracks_delivered_fetched_reported_and_fires_once() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-pb-nudge-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let hooks = make_mock_hooks(&dir, "http://127.0.0.1:1".to_owned());
        let submit = |sid: &str, text: &str, extra: Value| {
            let mut val = json!({
                "sessionId": sid,
                "content": [{ "type": "text", "text": text }]
            });
            if let Some(obj) = extra.as_object() {
                val["structuredContent"] = Value::Object(obj.clone());
            }
            serde_json::from_value::<InputSubmittedParams>(val).unwrap_or_else(|e| panic!("{e}"))
        };
        let ok_tool = |sid: &str, name: &str, args: Value| {
            serde_json::from_value::<ToolFinishedParams>(json!({
                "sessionId": sid,
                "call": { "name": name, "arguments": args },
                "outcome": { "status": "succeeded" }
            }))
            .unwrap_or_else(|e| panic!("{e}"))
        };
        let ok_tool_with_text = |sid: &str, name: &str, args: Value, text: Value| {
            serde_json::from_value::<ToolFinishedParams>(json!({
                "sessionId": sid,
                "call": { "name": name, "arguments": args },
                "outcome": {
                    "status": "succeeded",
                    "output": {
                        "content": [{ "type": "text", "text": text.to_string() }]
                    }
                }
            }))
            .unwrap_or_else(|e| panic!("{e}"))
        };
        let fail_tool =
            |sid: &str, name: &str, args: Value| failed_tool(sid, name, args, "boom", None);

        let s1 = "s-nudge-basic";
        let uuid_listed = "11111111-2222-3333-4444-555555555555";
        let uuid_typed = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        hooks.sessions.next_turn(s1);
        let _ = hooks
            .on_tool_finished(
                &ok_tool_with_text(
                    s1,
                    "mcp__superaligned__list",
                    json!({"type": "playbook"}),
                    json!({"playbooks": [{"id": uuid_listed, "name": "Deploy"}]}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(s1, "get", json!({"id": uuid_listed})),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool_with_text(
                    s1,
                    "mcp__superaligned__get",
                    json!({"id": uuid_typed}),
                    json!({"id": uuid_typed, "type": "playbook"}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(s1, "mcp__superaligned__get", json!({"id": "pb-direct"})),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(s1, "mcp__github__get", json!({"id": "pb-foreign"})),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &fail_tool(s1, "mcp__superaligned__get", json!({"id": "pb-failed-get"})),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(
                    s1,
                    "call_mcp_tool",
                    json!({
                        "ServerName": "superaligned",
                        "ToolName": "get",
                        "Arguments": { "id": "pb-wrapped" }
                    }),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(s1, "get", json!({"id": "mem-not-pb"})),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &fail_tool(
                    s1,
                    "mcp__superaligned__playbook_report",
                    json!({"id": "pb-direct", "outcome": "succeeded"}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(
                    s1,
                    "call_mcp_tool",
                    json!({
                        "ServerName": "superaligned",
                        "ToolName": "playbook_report",
                        "Arguments": { "id": "pb-wrapped", "outcome": "succeeded" }
                    }),
                ),
                None,
                None,
                false,
                false,
            )
            .await;

        let delivered = hooks.sessions.delivered_playbook_ids(s1);
        assert!(delivered.contains(&uuid_listed.to_owned()), "{delivered:?}");
        assert!(delivered.contains(&uuid_typed.to_owned()), "{delivered:?}");
        assert!(delivered.contains(&"pb-direct".to_owned()), "{delivered:?}");
        assert!(
            !delivered.contains(&"pb-foreign".to_owned()),
            "{delivered:?}"
        );
        assert!(
            !delivered.contains(&"pb-failed-get".to_owned()),
            "{delivered:?}"
        );

        let cont = hooks
            .on_input_submitted(
                &submit(
                    s1,
                    "next step please check tests",
                    json!({"invocationNum": 1}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(cont.context.is_empty(), "{cont:?}");

        let p2 = hooks
            .on_input_submitted(
                &submit(s1, "continue checking the billing deployment", json!({})),
                None,
                None,
                false,
                false,
            )
            .await;
        let nudge = p2
            .context
            .iter()
            .find(|c| c.id.as_deref() == Some("superaligned-playbook-nudge"))
            .unwrap_or_else(|| panic!("expected nudge: {p2:?}"));
        assert!(nudge.content.contains(uuid_listed), "{}", nudge.content);
        assert!(nudge.content.contains(uuid_typed), "{}", nudge.content);
        assert!(nudge.content.contains("pb-direct"), "{}", nudge.content);
        assert!(!nudge.content.contains("pb-foreign"), "{}", nudge.content);
        assert!(
            !nudge.content.contains("pb-failed-get"),
            "{}",
            nudge.content
        );
        assert!(!nudge.content.contains("pb-wrapped"), "{}", nudge.content);
        assert!(!nudge.content.contains("mem-not-pb"), "{}", nudge.content);

        let p3 = hooks
            .on_input_submitted(
                &submit(s1, "follow up on the staging verification", json!({})),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            p3.context
                .iter()
                .all(|c| c.id.as_deref() != Some("superaligned-playbook-nudge")),
            "{p3:?}"
        );

        let s_rep = "s-nudge-reported";
        hooks.sessions.next_turn(s_rep);
        hooks.sessions.record_delivered_playbooks(
            s_rep,
            ["pb-rep".to_owned(), "pb-rep2".to_owned()],
            true,
        );
        let _ = hooks
            .on_tool_finished(
                &ok_tool(
                    s_rep,
                    "mcp__superaligned__playbook_report",
                    json!({"id": "pb-rep", "outcome": "succeeded"}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let _ = hooks
            .on_tool_finished(
                &ok_tool(
                    s_rep,
                    "playbook_report",
                    json!({"id": "pb-rep2", "outcome": "recovered"}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        let r_rep = hooks
            .on_input_submitted(
                &submit(s_rep, "check deployment status now", json!({})),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            r_rep
                .context
                .iter()
                .all(|c| c.id.as_deref() != Some("superaligned-playbook-nudge")),
            "{r_rep:?}"
        );

        let s_space = "s-nudge-space";
        hooks.sessions.set_space(s_space, "personal");
        hooks.sessions.next_turn(s_space);
        hooks
            .sessions
            .record_delivered_playbooks(s_space, ["pb-space".to_owned()], true);
        let r_space = hooks
            .on_input_submitted(
                &submit(s_space, "plan next weekend trip details", json!({})),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            r_space
                .context
                .iter()
                .all(|c| c.id.as_deref() != Some("superaligned-playbook-nudge")),
            "{r_space:?}"
        );

        let s_child = "s-nudge-child";
        hooks.sessions.next_turn(s_child);
        let child_get: ToolFinishedParams = serde_json::from_value(json!({
            "sessionId": s_child,
            "agentId": "worker-1",
            "call": { "name": "get", "arguments": { "id": "pb-child" } },
            "outcome": { "status": "succeeded" }
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        let child_scope = Some(SessionScope {
            agent_id: Some("worker-1".to_owned()),
            agent_type: Some("research".to_owned()),
            ..SessionScope::default()
        });
        let _ = hooks
            .on_tool_finished(&child_get, None, child_scope, false, false)
            .await;
        let r_child = hooks
            .on_input_submitted(
                &submit(s_child, "check next task after subagent", json!({})),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            r_child
                .context
                .iter()
                .all(|c| c.id.as_deref() != Some("superaligned-playbook-nudge")),
            "{r_child:?}"
        );

        let s_ag = "s-nudge-ag";
        hooks.set_session_harness(s_ag, Some("antigravity"));
        let _ = hooks
            .on_input_submitted(
                &submit(
                    s_ag,
                    "deploy the billing service",
                    json!({"invocationNum": 0}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        hooks
            .sessions
            .record_delivered_playbooks(s_ag, ["pb-ag".to_owned()], true);
        let ag_repeat = hooks
            .on_input_submitted(
                &submit(
                    s_ag,
                    "deploy the billing service",
                    json!({"invocationNum": 0}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            ag_repeat
                .context
                .iter()
                .all(|c| c.id.as_deref() != Some("superaligned-playbook-nudge")),
            "{ag_repeat:?}"
        );
        let ag_next = hooks
            .on_input_submitted(
                &submit(
                    s_ag,
                    "verify health checks after deploy",
                    json!({"invocationNum": 0}),
                ),
                None,
                None,
                false,
                false,
            )
            .await;
        assert!(
            ag_next
                .context
                .iter()
                .any(|c| c.id.as_deref() == Some("superaligned-playbook-nudge")
                    && c.content.contains("pb-ag")),
            "{ag_next:?}"
        );

        let mut holdout_hooks = make_mock_hooks(&dir, "http://127.0.0.1:1".to_owned());
        holdout_hooks.meta.holdout_rate = 1.0;
        let s_hold = "s-nudge-holdout";
        holdout_hooks.sessions.next_turn(s_hold);
        holdout_hooks
            .sessions
            .record_delivered_playbooks(s_hold, ["pb-hold".to_owned()], true);
        assert!(
            holdout_hooks
                .claim_playbook_nudge_item(s_hold, false)
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn recall_candidates_demotes_cooling_down_and_preserves_pinned() {
        let app = axum::Router::new().route(
            "/v1/graphs/{graph}/recalls",
            axum::routing::post(|| async {
                axum::Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": [
                        { "id": "m-noisy", "content": "noisy rule text", "category": "fact" },
                        { "id": "m-fresh", "content": "fresh rule text", "category": "fact" },
                        { "id": "m-pinned", "content": "pinned rule text", "category": "fact", "pinned": true }
                    ],
                    "trace": {
                        "selected": [
                            { "id": "m-noisy", "score": 0.9 },
                            { "id": "m-fresh", "score": 0.5 },
                            { "id": "m-pinned", "score": 0.45 }
                        ],
                        "dropped": []
                    }
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!(
            "sa-worker-demote-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let (hooks, _) = make_test_hooks(&dir);
        let mut hooks = hooks;
        hooks.client = Client::builder(format!("http://{addr}"))
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        hooks.meta.inject_min_score = 0.0;
        let now = crate::usefulness::now_secs();
        let seed_items = vec![
            crate::injection::InjectedItem {
                id: "m-noisy".to_owned(),
                kind: ItemKind::Memory,
                tokens: 5,
                content: "noisy rule text".to_owned(),
            },
            crate::injection::InjectedItem {
                id: "m-pinned".to_owned(),
                kind: ItemKind::Memory,
                tokens: 5,
                content: "pinned rule text".to_owned(),
            },
        ];
        for i in 0..crate::usefulness::IGNORED_MIN_INJECTIONS {
            hooks.usefulness.record_injected_with_meta(
                &format!("seed-{i}"),
                &seed_items,
                None,
                &HashSet::new(),
                now,
            );
        }

        let mut inj = Injection::default();
        let (_, mems, scores) = hooks
            .recall_candidates(
                "s-demote",
                "rule text",
                500,
                &HashSet::new(),
                &mut inj,
                Lookup::Prompt,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let ids: Vec<&str> = mems.iter().filter_map(|c| c.id.as_deref()).collect();
        assert_eq!(ids, vec!["m-fresh", "m-pinned", "m-noisy"]);
        assert!(scores["m-noisy"] < 0.3);
        assert!((scores["m-pinned"] - 0.45).abs() < 1e-12);
        assert!(inj.pinned_ids().contains("m-pinned"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sort_candidates_is_total_order_for_mixed_scores_and_penalties() {
        let make_mem = |id: &str| -> superaligned::RecalledMemory {
            serde_json::from_value(json!({ "id": id, "content": id }))
                .unwrap_or_else(|e| panic!("{e}"))
        };
        let memories = vec![
            make_mem("m-low"),
            make_mem("m-unscored-ok"),
            make_mem("m-high"),
            make_mem("m-unscored-pen-hard"),
            make_mem("m-unscored-pen-mild"),
        ];
        let scores = HashMap::from([("m-low".to_owned(), 0.2), ("m-high".to_owned(), 0.9)]);
        let penalties = HashMap::from([
            ("m-unscored-pen-hard".to_owned(), 0.25),
            ("m-unscored-pen-mild".to_owned(), 0.6),
        ]);
        let sorted = sort_candidates_by_score_and_penalty(memories, &scores, &penalties);
        let ids: Vec<&str> = sorted.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "m-high",
                "m-low",
                "m-unscored-ok",
                "m-unscored-pen-mild",
                "m-unscored-pen-hard",
            ]
        );
    }

    #[tokio::test]
    async fn playbook_report_skips_record_used_for_holdout_and_disabled_usefulness() {
        let dir = std::env::temp_dir().join(format!(
            "sa-pb-report-guard-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let now = crate::usefulness::now_secs();
        let seed_pb = |hooks: &Hooks, id: &str| {
            let item = crate::injection::InjectedItem {
                id: id.to_owned(),
                kind: ItemKind::Playbook,
                tokens: 5,
                content: "deploy steps".to_owned(),
            };
            for i in 0..crate::usefulness::IGNORED_MIN_INJECTIONS {
                hooks.usefulness.record_injected_with_meta(
                    &format!("seed-{id}-{i}"),
                    std::slice::from_ref(&item),
                    None,
                    &HashSet::new(),
                    now,
                );
            }
        };
        let report_call = |session: &str, pb_id: &str| ToolFinishedParams {
            session_id: session.to_owned(),
            run_id: None,
            agent_id: None,
            call: ObservedToolCall {
                id: None,
                name: "mcp__superaligned__playbook_report".to_owned(),
                arguments: Some(json!({ "id": pb_id, "outcome": "succeeded" })),
            },
            outcome: ToolCompletion::Succeeded { output: None },
        };

        let (mut holdout_hooks, _) = make_test_hooks(&dir.join("holdout"));
        holdout_hooks.meta.holdout_rate = 1.0;
        seed_pb(&holdout_hooks, "pb-hold");
        let _ = holdout_hooks
            .on_tool_finished(&report_call("s-hold", "pb-hold"), None, None, false, false)
            .await;
        assert!(
            holdout_hooks
                .usefulness
                .penalty_factor("pb-hold", false, now)
                < 1.0
        );

        let (mut off_hooks, _) = make_test_hooks(&dir.join("off"));
        off_hooks.meta.usefulness_signal = false;
        seed_pb(&off_hooks, "pb-off");
        let _ = off_hooks
            .on_tool_finished(&report_call("s-off", "pb-off"), None, None, false, false)
            .await;
        assert!(off_hooks.usefulness.penalty_factor("pb-off", false, now) < 1.0);

        let (normal_hooks, _) = make_test_hooks(&dir.join("on"));
        seed_pb(&normal_hooks, "pb-on");
        let _ = normal_hooks
            .on_tool_finished(&report_call("s-on", "pb-on"), None, None, false, false)
            .await;
        assert!((normal_hooks.usefulness.penalty_factor("pb-on", false, now) - 1.0).abs() < 1e-12);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
