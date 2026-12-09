use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

use aclp::events::{
    ContentBlock, ContextCompactionRequestedParams, InputSubmittedParams, ModelCompletion,
    ModelFinishedParams, SessionEndedParams, SessionStartedParams, ToolCompletion,
    ToolFinishedParams, WorkspaceChange, WorkspaceChangedParams,
};
use aclp::{CallContext, CallbackError, Callbacks, Discovery, ResultSchema, Server, ServerOptions};
use bfm::aclp::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_ITEMS, build_context_items, context_result_schema, prompt_text,
};
use bfm::{Client, Recall};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};

use crate::buffer::{Buffer, Turn};
use crate::config::GraphRouter;

mod http_hooks;
mod session;

use session::{SessionScope, Sessions, Workspace};

pub use bfm::aclp::{ContextItem, ContextReply};
pub use http_hooks::MAX_HOOK_BODY_BYTES;
pub use session::SessionScope as HookSessionScope;

pub const MAX_ITEMS: usize = DEFAULT_MAX_ITEMS;
pub const MAX_BYTES: usize = DEFAULT_MAX_BYTES;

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

#[derive(Clone, Debug)]
pub struct ServeMeta {
    pub provider: String,
    pub model: Option<String>,
    pub default_graph: String,
    pub aclp_token: Option<String>,
    pub allow_dm_in_groups: bool,
    pub capture_tools: Vec<String>,
}

pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    context_result_schema().map_err(|e| e.to_string())
}

#[must_use]
pub fn is_mutating(name: &str) -> bool {
    let trimmed = name.trim();
    MUTATING.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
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

#[must_use]
pub fn skipped(prompt: &str) -> bool {
    let p = prompt.trim();
    p.starts_with("<task-notification") || session::low_info(p)
}

fn arg<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a str> {
    args?
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

#[must_use]
pub fn summary(name: &str, args: Option<&Value>, status: Option<&str>) -> String {
    let mut lines = vec![format!("tool: {name}")];
    for &k in SUMMARY_KEYS {
        if let Some(v) = arg(args, k) {
            lines.push(format!("{k}: {v}"));
        } else if matches!(k, "path" | "file_path" | "filePath" | "file_paths")
            && let Some(paths) = args.and_then(|a| a.get(k)).and_then(Value::as_array)
        {
            let named = paths.iter().take(32).filter_map(Value::as_str);
            for path in named.filter(|p| !p.is_empty()) {
                lines.push(format!("{k}: {path}"));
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

fn consume_output_redirection(fd: Option<&str>, chars: &[char], i: &mut usize) -> bool {
    if fd.is_none() && chars.get(*i) == Some(&'&') && chars.get(*i + 1) == Some(&'>') {
        *i += 2;
        if chars.get(*i) == Some(&'>') {
            *i += 1;
        }
        skip_hspace(chars, i);
        return read_shell_word(chars, i).is_some_and(|w| w.text == "/dev/null");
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
            (fd == Some("2") && target.text == "1") || (fd.is_none() && target.text == "/dev/null")
        }
        Some(&'>' | &'|') => {
            *i += 1;
            if !matches!(fd, None | Some("1") | Some("2")) {
                return false;
            }
            skip_hspace(chars, i);
            read_shell_word(chars, i).is_some_and(|w| w.text == "/dev/null")
        }
        _ => {
            if !matches!(fd, None | Some("1") | Some("2")) {
                return false;
            }
            skip_hspace(chars, i);
            read_shell_word(chars, i).is_some_and(|w| w.text == "/dev/null")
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

fn tokenize_shell_segments(input: &str) -> Option<Vec<Vec<ShellWord>>> {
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
                    if !consume_output_redirection(None, &chars, &mut i) {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            '>' => {
                if !consume_output_redirection(None, &chars, &mut i) {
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
                    if !consume_output_redirection(Some(&word.text), &chars, &mut i) {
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

fn unwrap_segment(words: &[ShellWord]) -> Option<(&str, &[ShellWord])> {
    let mut idx = 0;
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
                }
            }
            _ => return Some((cmd, words.get(idx + 1..).unwrap_or_default())),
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

fn is_read_only_git(args: &[ShellWord]) -> bool {
    let mut idx = 0;
    while let Some(arg) = args.get(idx) {
        let s = arg.text.as_str();
        if matches!(
            s,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            if idx + 1 >= args.len() {
                return false;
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
            return false;
        }
        let rest = args.get(idx + 1..).unwrap_or_default();
        return match s {
            "status" | "rev-parse" | "ls-files" | "blame" | "shortlog" => true,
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
            _ => false,
        };
    }
    false
}

fn is_read_only_segment(words: &[ShellWord]) -> bool {
    let Some((cmd, args)) = unwrap_segment(words) else {
        return false;
    };
    match cmd {
        "grep" | "egrep" | "fgrep" => true,
        "rg" => is_read_only_rg(args),
        "sed" => is_read_only_sed(args),
        "cat" | "ls" | "head" | "tail" | "pwd" | "wc" | "cd" => true,
        "find" => is_read_only_find(args),
        "git" => is_read_only_git(args),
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

fn is_read_only_shell_call(name: &str, args: Option<&Value>) -> bool {
    if !is_shell_tool(name) {
        return false;
    }
    let mut found = false;
    for &key in COMMAND_KEYS {
        if let Some(cmd) = arg(args, key) {
            found = true;
            if !is_read_only_shell_command(cmd) {
                return false;
            }
        }
    }
    found
}

#[must_use]
pub fn tool_text(params: &ToolFinishedParams) -> Option<String> {
    tool_text_with(params, &[])
}

#[must_use]
pub fn tool_text_with(params: &ToolFinishedParams, extra_tools: &[String]) -> Option<String> {
    let name = params.call.name.as_str();
    if !is_captured_tool(name, extra_tools) {
        return None;
    }
    let status = match &params.outcome {
        ToolCompletion::Succeeded { .. } => Some("success"),
        ToolCompletion::Failed { .. } => Some("failure"),
        ToolCompletion::Cancelled { .. } => Some("cancelled"),
        ToolCompletion::Unknown { .. } => None,
        ToolCompletion::Denied { .. } => return None,
    };
    if is_read_only_shell_call(name, params.call.arguments.as_ref()) {
        return None;
    }
    Some(summary(name, params.call.arguments.as_ref(), status))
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

#[must_use]
pub fn build_items(
    memories: Vec<ContextItem>,
    max_items: usize,
    max_bytes: usize,
) -> Vec<ContextItem> {
    let filtered = memories
        .into_iter()
        .filter(|m| m.id.as_deref().is_some_and(|id| !id.is_empty()))
        .collect();
    build_context_items(filtered, max_items, max_bytes)
}

#[must_use]
pub fn format_recalled_memory(mem: &bfm::RecalledMemory) -> String {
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
    routes: GraphRouter,
    buf: Arc<Buffer>,
    sessions: Sessions,
    wake: Arc<Notify>,
    meta: ServeMeta,
}

fn is_openclaw_client(ctx: &CallContext) -> bool {
    ctx.client.as_deref().is_some_and(|raw| {
        raw.split_whitespace().any(|tok| {
            let lower = tok.to_ascii_lowercase();
            lower == "openclaw" || lower.starts_with("openclaw/")
        })
    })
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
    let trimmed = agent_id.map(str::trim).filter(|s| !s.is_empty());
    match (scope, trimmed) {
        (Some(mut sc), Some(id)) => {
            if sc.agent_id.is_none() {
                sc.agent_id = Some(id.to_owned());
            }
            Some(sc)
        }
        (Some(sc), None) => Some(sc),
        (None, Some(id)) => Some(SessionScope {
            agent_id: Some(id.to_owned()),
            ..SessionScope::default()
        }),
        (None, None) => None,
    }
}

impl Hooks {
    fn capture(&self, session: &str, role: &str, content: String) {
        if !self.sessions.record_turn(session, role, &content) {
            return;
        }
        let turn = Turn {
            id: format!("turn-{}", uuid::Uuid::new_v4().simple()),
            role: role.to_owned(),
            content,
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            workspace: self.sessions.effective_workspace(session),
            workspace_path: self.sessions.workspace_path(session),
            agent_id: self.sessions.agent_id(session),
            is_group: self.sessions.is_group(session),
        };
        if let Err(e) = self.buf.push(session, turn) {
            eprintln!("bfm-worker: aclp: {e}");
        }
    }

    async fn filter_group_memories(
        &self,
        graph: &str,
        group_ws: &str,
        memories: Vec<bfm::RecalledMemory>,
    ) -> Vec<bfm::RecalledMemory> {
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
            let client = self.client.clone();
            let graph = graph.to_owned();
            let id = mem.id.clone();
            let expected = group_ws.to_owned();
            set.spawn(async move {
                let ok = match client
                    .graphs()
                    .get_node(&graph, &id, &bfm::GraphView::new())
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

    async fn recall(&self, session: &str, query: &str) -> Result<Vec<ContextItem>, String> {
        let agent_id = self.sessions.agent_id(session);
        let workspace_name = self.sessions.effective_workspace(session);
        let workspace_path = self.sessions.workspace_path(session);
        let is_group = self.sessions.is_group(session);
        let graph = self.routes.graph_for_scoped(
            agent_id.as_deref(),
            workspace_path.as_deref(),
            workspace_name.as_deref(),
        );
        let mut req = Recall::new(query)
            .limit(MAX_ITEMS as u32)
            .session_key(session)
            .include_source(false)
            .with_memories(true);
        let isolated_group_ws = if is_group && !self.meta.allow_dm_in_groups {
            let group_ws =
                workspace_name.unwrap_or_else(|| format!("openclaw:group:default:{session}"));
            req = req.workspace(group_ws.clone());
            Some(group_ws)
        } else {
            if let Some(w) = workspace_name {
                req = req.workspace(w);
            }
            None
        };
        let res = self
            .client
            .graphs()
            .recall(graph, &req)
            .await
            .map_err(|e| format!("recall: {e}"))?;
        let mut memories = res.memories.unwrap_or_default();
        if let Some(group_ws) = isolated_group_ws.as_deref() {
            memories = self.filter_group_memories(graph, group_ws, memories).await;
        }
        let items = memories
            .into_iter()
            .map(|m| {
                let content = format_recalled_memory(&m);
                ContextItem::with_id(m.id, content)
            })
            .collect();
        Ok(build_items(items, MAX_ITEMS, MAX_BYTES))
    }

    fn record_session_metadata(
        &self,
        session: &str,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(session, scope);
        if let Some(w) = workspace {
            self.sessions.set_workspace(session, Some(w));
        }
    }

    fn on_session_started(
        &self,
        params: &SessionStartedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.record_session_metadata(
            &params.session_id,
            workspace,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
    }

    async fn on_input_submitted(
        &self,
        params: &InputSubmittedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        capture_only: bool,
    ) -> Result<ContextReply, String> {
        let prompt = prompt(params);
        let id = params.session_id.as_str();
        let resolved_ws = merge_workspaces(
            workspace,
            params
                .structured_content
                .as_ref()
                .and_then(Workspace::from_structured),
        );
        let structured_scope = params
            .structured_content
            .as_ref()
            .and_then(|v| SessionScope::from_value(v, Some(id)));
        let merged_scope = merge_scopes(scope, structured_scope);
        self.record_session_metadata(
            id,
            resolved_ws,
            scope_with_agent(merged_scope, params.agent_id.as_deref()),
        );
        if !prompt.is_empty() {
            self.capture(id, "user", prompt.clone());
        }
        let skip_recall = capture_only
            || params
                .structured_content
                .as_ref()
                .is_some_and(is_capture_only_value);
        if skip_recall || skipped(&prompt) {
            return Ok(ContextReply::default());
        }
        let query = self.sessions.query(id, &prompt, None);
        let context = self.recall(id, &query).await?;
        Ok(ContextReply { context })
    }

    fn on_tool_finished(
        &self,
        params: &ToolFinishedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        let id = params.session_id.as_str();
        let structured = tool_outcome_structured(&params.outcome);
        let resolved_ws =
            merge_workspaces(workspace, structured.and_then(Workspace::from_structured));
        let structured_scope = structured.and_then(|v| SessionScope::from_value(v, Some(id)));
        let merged_scope = merge_scopes(scope, structured_scope);
        self.record_session_metadata(
            id,
            resolved_ws,
            scope_with_agent(merged_scope, params.agent_id.as_deref()),
        );
        if let Some(t) = tool_text_with(params, &self.meta.capture_tools) {
            self.capture(id, "assistant", t);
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
        let resolved_ws =
            merge_workspaces(workspace, structured.and_then(Workspace::from_structured));
        let structured_scope = structured.and_then(|v| SessionScope::from_value(v, Some(id)));
        let merged_scope = merge_scopes(scope, structured_scope);
        self.record_session_metadata(
            id,
            resolved_ws,
            scope_with_agent(merged_scope, params.agent_id.as_deref()),
        );
        if let Some(t) = reply_text(params) {
            self.capture(id, "assistant", t);
        }
    }

    fn on_workspace_changed(&self, params: &WorkspaceChangedParams) {
        if let Some(id) = &params.session_id {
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
        }
    }

    fn on_compaction_requested(
        &self,
        params: &ContextCompactionRequestedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.record_session_metadata(
            &params.session_id,
            workspace,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
        self.buf.flush_now(&params.session_id);
        self.wake.notify_one();
    }

    fn on_session_ended(&self, params: &SessionEndedParams) {
        self.sessions.end(&params.session_id);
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
            self.capture(session, "assistant", trimmed.to_owned());
        }
    }
}

fn callbacks(hooks: &Arc<Hooks>, schema: &ResultSchema<ContextReply>) -> Callbacks {
    let (start, input, tool, reply, moved, compact, end) = (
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
            move |params: InputSubmittedParams, ctx: CallContext| {
                let hooks = Arc::clone(&input);
                let scope = client_scope(&ctx);
                async move { hooks.on_input_submitted(&params, None, scope, false).await }
            },
        )
        .notification_with(move |params: ToolFinishedParams, ctx: CallContext| {
            tool.on_tool_finished(&params, None, client_scope(&ctx));
            async { Ok::<_, Infallible>(()) }
        })
        .notification_with(move |params: ModelFinishedParams, ctx: CallContext| {
            reply.on_model_finished(&params, None, client_scope(&ctx));
            async { Ok::<_, Infallible>(()) }
        })
        .notification_with(move |params: SessionStartedParams, ctx: CallContext| {
            start.on_session_started(&params, None, client_scope(&ctx));
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: WorkspaceChangedParams| {
            moved.on_workspace_changed(&params);
            async { Ok::<_, Infallible>(()) }
        })
        .notification_with(
            move |params: ContextCompactionRequestedParams, ctx: CallContext| {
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
        eprintln!("bfm-worker: aclp: {err}");
    });
    if let Some(addr) = public_addr {
        opts = opts.discovery(Discovery::new(format!("http://{addr}/aclp")).name("bfm"));
    }
    let schema = context_schema()?;
    let hooks = Arc::new(Hooks {
        client,
        routes,
        buf,
        sessions: Sessions::default(),
        wake,
        meta,
    });
    let server = Server::new(callbacks(&hooks, &schema), opts).map_err(|e| format!("aclp: {e}"))?;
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
    fn items_respect_the_count_and_byte_budgets() {
        let many: Vec<_> = (0..20).map(|i| item(&format!("m{i}"), "x")).collect();
        assert_eq!(build_items(many, MAX_ITEMS, MAX_BYTES).len(), MAX_ITEMS);
        let big = vec![item("a", &"x".repeat(5000)), item("b", &"y".repeat(5000))];
        assert_eq!(build_items(big, MAX_ITEMS, MAX_BYTES).len(), 1);
        assert!(build_items(vec![item("", "x")], MAX_ITEMS, MAX_BYTES).is_empty());
    }

    #[test]
    fn the_context_schema_compiles_and_skipped_prompts_are_recognised() {
        assert!(context_schema().is_ok());
        assert!(skipped("  "));
        assert!(skipped("<task-notification>done</task-notification>"));
        assert!(skipped("Yeah okay, amazing thanks..."));
        assert!(!skipped("where does it deploy?"));
    }

    #[test]
    fn format_recalled_memory_preserves_plain_content_and_renders_enriched_metadata() {
        let plain: bfm::RecalledMemory =
            serde_json::from_value(json!({"id": "m0", "content": "Orbit deploys via Coolify"}))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(format_recalled_memory(&plain), "Orbit deploys via Coolify");

        let blank_meta: bfm::RecalledMemory = serde_json::from_value(json!({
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

        let enriched: bfm::RecalledMemory = serde_json::from_value(json!({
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

        let category_only: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m2",
            "content": "Prefer strict lints",
            "category": "preference"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&category_only),
            "[preference | id:m2] Prefer strict lints"
        );

        let entity_only: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m3",
            "content": "Runs on port 8787",
            "entityRef": "service:api"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&entity_only),
            "[id:m3 | about service:api] Runs on port 8787"
        );

        let relations_only: bfm::RecalledMemory = serde_json::from_value(json!({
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
        ] {
            let params = tool_with_args(name, Some(json!({ key: cmd })));
            assert!(
                tool_text(&params).is_none(),
                "expected {name}({key}={cmd:?}) to be filtered"
            );
        }

        for (name, key, cmd) in [
            ("Bash", "command", "cargo test"),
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

    #[test]
    fn hooks_buffer_skips_read_only_shell_calls_in_spool() {
        let dir = std::env::temp_dir().join(format!(
            "bfm-worker-hook-filter-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let buf = Arc::new(Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}")));
        let client = Client::builder("http://127.0.0.1:1")
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        let hooks = Hooks {
            client,
            routes: GraphRouter {
                default_graph: "default".to_owned(),
                workspace_graphs: std::collections::BTreeMap::new(),
                agent_graphs: std::collections::BTreeMap::new(),
            },
            buf: Arc::clone(&buf),
            sessions: Sessions::default(),
            wake: Arc::new(Notify::new()),
            meta: ServeMeta {
                provider: "passthrough".to_owned(),
                model: None,
                default_graph: "default".to_owned(),
                aclp_token: None,
                allow_dm_in_groups: false,
                capture_tools: Vec::new(),
            },
        };

        hooks.on_tool_finished(
            &tool_with_args(
                "Bash",
                Some(json!({"command": "git status && rg foo src/ | head -n 20"})),
            ),
            None,
            None,
        );
        hooks.on_tool_finished(
            &tool_with_args(
                "run_command",
                Some(json!({"CommandLine": "sed -n '1,50p' src/lib.rs"})),
            ),
            None,
            None,
        );
        hooks.on_tool_finished(
            &tool_with_args("Bash", Some(json!({"command": "cargo test"}))),
            None,
            None,
        );
        hooks.on_tool_finished(
            &tool_with_args("shell", Some(json!({"cmd": "cat a.txt > b.txt"}))),
            None,
            None,
        );

        assert_eq!(buf.pending(), 2);
        let spool = std::fs::read_to_string(dir.join(crate::buffer::SPOOL))
            .unwrap_or_else(|e| panic!("read spool: {e}"));
        assert!(spool.contains("cargo test"), "{spool}");
        assert!(spool.contains("cat a.txt > b.txt"), "{spool}");
        assert!(!spool.contains("git status"), "{spool}");
        assert!(!spool.contains("sed -n"), "{spool}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_test_hooks(dir: &std::path::Path) -> (Hooks, Arc<Buffer>) {
        let buf = Arc::new(Buffer::open(dir).unwrap_or_else(|e| panic!("{e}")));
        let client = Client::builder("http://127.0.0.1:1")
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        let hooks = Hooks {
            client,
            routes: GraphRouter {
                default_graph: "default".to_owned(),
                workspace_graphs: std::collections::BTreeMap::new(),
                agent_graphs: std::collections::BTreeMap::new(),
            },
            buf: Arc::clone(&buf),
            sessions: Sessions::default(),
            wake: Arc::new(Notify::new()),
            meta: ServeMeta {
                provider: "passthrough".to_owned(),
                model: None,
                default_graph: "default".to_owned(),
                aclp_token: None,
                allow_dm_in_groups: false,
                capture_tools: Vec::new(),
            },
        };
        (hooks, buf)
    }

    #[test]
    fn hooks_preserve_workspace_path_capture_prose_and_avoid_fake_openclaw_dm() {
        let dir = std::env::temp_dir().join(format!(
            "bfm-worker-hook-ws-{}",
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
        hooks.on_tool_finished(&tool_with_cwd, None, None);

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
        hooks.on_tool_finished(&subagent_tool, None, None);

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

    #[test]
    fn claude_code_transcript_stop_and_subagent_events_route_and_preserve_workspace_path() {
        let dir = std::env::temp_dir().join(format!(
            "bfm-worker-hook-cc-flow-{}",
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
                    "tool_input": {"file_path": "workers/bfm-worker/src/hook/session.rs"}
                }),
            ),
            (
                "PostToolUse",
                json!({
                    "session_id": "cc-flow-1",
                    "agent_id": "af8a52806d25aaf77",
                    "tool_name": "Write",
                    "tool_input": {"file_path": "workers/bfm-worker/src/lib.rs"}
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
                        hooks.on_tool_finished(p, None, None);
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
            "bfm-worker-hook-oc-group-{}",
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
}
