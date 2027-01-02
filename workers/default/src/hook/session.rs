use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const SESSIONS: usize = 1024;
const MAX_INJECTED_IDS: usize = 512;
const DEDUP_FILE: &str = "session-dedup.json";
const DEDUP_TTL_SECS: i64 = 48 * 60 * 60;
const MAX_DELIVERED_PLAYBOOKS: usize = 64;
const MAX_DELIVERED_SUMMARY_CHARS: usize = 240;
const MAX_RECENT_CONTEXT: usize = 6;
const MAX_RECENT_CONTEXT_CHARS: usize = 400;
const MAX_ERROR_SIGNATURES: usize = 128;
const MAX_PENDING_FAILURE_RECALLS: usize = 16;
pub(super) const CLEARLY_HIGHER_SCORE_RATIO: f64 = 1.25;

const FILLER: [&str; 36] = [
    "again", "alright", "and", "anything", "carry", "continue", "doing", "done", "else", "going",
    "good", "great", "just", "keep", "next", "now", "okay", "please", "proceed", "right", "same",
    "still", "sure", "thank", "thanks", "that", "the", "then", "this", "what", "whatever", "with",
    "yeah", "yes", "you", "your",
];

fn normalize_role_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .split_once(':')
        .filter(|(k, _)| k.eq_ignore_ascii_case("role"))
        .map_or(trimmed, |(_, v)| v.trim());
    (!stripped.is_empty()).then_some(stripped)
}

#[must_use]
pub(crate) fn admits_role_for(
    tags: &[String],
    agent_id: Option<&str>,
    agent_type: Option<&str>,
) -> bool {
    let agent_id = agent_id.and_then(normalize_role_token);
    let agent_type = agent_type.and_then(normalize_role_token);
    let mut roles = tags
        .iter()
        .filter_map(|t| {
            t.trim()
                .split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("role"))
                .map(|(_, v)| v.trim())
                .filter(|r| !r.is_empty())
        })
        .peekable();
    roles.peek().is_none()
        || roles.any(|r| {
            agent_id.is_some_and(|a| a.eq_ignore_ascii_case(r))
                || agent_type.is_some_and(|t| t.eq_ignore_ascii_case(r))
        })
}

#[cfg(test)]
#[must_use]
pub(crate) fn admits_role(tags: &[String], agent_id: Option<&str>) -> bool {
    admits_role_for(tags, agent_id, None)
}

#[must_use]
pub(crate) fn admits_task_scope(
    scope: Option<&str>,
    thread_id: Option<&str>,
    source_sessions: &[String],
    session_id: &str,
) -> bool {
    let is_task = scope.is_some_and(|s| s.trim().eq_ignore_ascii_case("task"));
    if !is_task {
        return true;
    }
    let session = session_id.trim();
    if session.is_empty() {
        return false;
    }
    thread_id.is_some_and(|t| t.trim() == session)
        || source_sessions.iter().any(|k| k.trim() == session)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Workspace {
    pub name: String,
    pub path: Option<String>,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionScope {
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub is_subagent: bool,
    pub parent_session_id: Option<String>,
    pub channel: Option<String>,
    pub chat_type: Option<String>,
    pub is_group: bool,
    pub peer: Option<String>,
    pub is_openclaw: bool,
}

fn normalize_chat_type(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" => None,
        "direct" | "dm" => Some("dm".to_owned()),
        "group" => Some("group".to_owned()),
        "channel" => Some("channel".to_owned()),
        _ => Some(lower),
    }
}

impl SessionScope {
    #[must_use]
    pub fn is_group_chat(&self) -> bool {
        self.is_group || matches!(self.chat_type.as_deref(), Some("group" | "channel"))
    }

    #[must_use]
    pub fn from_session_key(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let rest = trimmed.strip_prefix("agent:")?;
        let mut parts = rest.splitn(4, ':');
        let agent_id = parts.next().map(str::trim).filter(|s| !s.is_empty())?;
        let second = parts.next().map(str::trim).filter(|s| !s.is_empty())?;
        let Some(third) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            return Some(Self {
                agent_id: Some(agent_id.to_owned()),
                agent_type: None,
                is_subagent: false,
                parent_session_id: None,
                channel: None,
                chat_type: (second.eq_ignore_ascii_case("main")).then(|| "dm".to_owned()),
                is_group: false,
                peer: None,
                is_openclaw: true,
            });
        };
        let chat_type = normalize_chat_type(third)?;
        if !matches!(chat_type.as_str(), "dm" | "group" | "channel") {
            return Some(Self {
                agent_id: Some(agent_id.to_owned()),
                agent_type: None,
                is_subagent: false,
                parent_session_id: None,
                channel: Some(second.to_owned()),
                chat_type: None,
                is_group: false,
                peer: None,
                is_openclaw: true,
            });
        }
        let is_group = matches!(chat_type.as_str(), "group" | "channel");
        let peer = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Self {
            agent_id: Some(agent_id.to_owned()),
            agent_type: None,
            is_subagent: false,
            parent_session_id: None,
            channel: Some(second.to_owned()),
            chat_type: Some(chat_type),
            is_group,
            peer,
            is_openclaw: true,
        })
    }

    #[must_use]
    pub fn from_value(v: &Value, fallback_session_id: Option<&str>) -> Option<Self> {
        let key_source = field_or_ctx(v, "sessionKey")
            .or_else(|| field_or_ctx(v, "session_key"))
            .or_else(|| field_or_ctx(v, "sessionId"))
            .or_else(|| field_or_ctx(v, "session_id"))
            .or(fallback_session_id);
        let parsed = key_source.and_then(Self::from_session_key);

        let sub = aclp_hooks::adapters::command::detect_subagent_info(v, None);
        let explicit_channel = field_or_ctx(v, "channel")
            .or_else(|| field_or_ctx(v, "channelId"))
            .or_else(|| field_or_ctx(v, "channel_id"))
            .or_else(|| field_or_ctx(v, "messageProvider"));
        let explicit_chat_type = field_or_ctx(v, "chatType")
            .or_else(|| field_or_ctx(v, "chat_type"))
            .and_then(normalize_chat_type);
        let explicit_group_id = field_or_ctx(v, "groupId").or_else(|| field_or_ctx(v, "group_id"));
        let explicit_peer = field_or_ctx(v, "peer")
            .or_else(|| field_or_ctx(v, "peerId"))
            .or_else(|| field_or_ctx(v, "peer_id"))
            .or(explicit_group_id);
        let explicit_is_group = bool_or_ctx(v, "isGroup").or_else(|| bool_or_ctx(v, "is_group"));

        let agent_id = sub
            .agent_id
            .or_else(|| parsed.as_ref().and_then(|p| p.agent_id.clone()));
        let agent_type = sub.agent_type;
        let parent_session_id = sub.parent_session_id;
        let is_subagent = sub.is_subagent;
        let channel = explicit_channel
            .map(str::to_owned)
            .or_else(|| parsed.as_ref().and_then(|p| p.channel.clone()));
        let mut chat_type =
            explicit_chat_type.or_else(|| parsed.as_ref().and_then(|p| p.chat_type.clone()));
        let peer = explicit_peer
            .map(str::to_owned)
            .or_else(|| parsed.as_ref().and_then(|p| p.peer.clone()));
        let is_group = explicit_is_group.unwrap_or_else(|| {
            explicit_group_id.is_some()
                || matches!(chat_type.as_deref(), Some("group" | "channel"))
                || parsed.as_ref().is_some_and(Self::is_group_chat)
        });
        if is_group && chat_type.is_none() {
            chat_type = Some("group".to_owned());
        }
        let is_openclaw = parsed.is_some()
            || channel.is_some()
            || chat_type.is_some()
            || peer.is_some()
            || is_group;
        if agent_id.is_none()
            && agent_type.is_none()
            && parent_session_id.is_none()
            && !is_subagent
            && !is_openclaw
        {
            return None;
        }
        Some(Self {
            agent_id,
            agent_type,
            is_subagent,
            parent_session_id,
            channel,
            chat_type,
            is_group,
            peer,
            is_openclaw,
        })
    }

    pub fn merge(&mut self, incoming: Self) {
        if let Some(a) = incoming.agent_id {
            self.agent_id = Some(a);
        }
        if let Some(t) = incoming.agent_type {
            self.agent_type = Some(t);
        }
        if let Some(p) = incoming.parent_session_id {
            self.parent_session_id = Some(p);
        }
        self.is_subagent =
            self.is_subagent || incoming.is_subagent || self.parent_session_id.is_some();
        if let Some(c) = incoming.channel {
            self.channel = Some(c);
        }
        if let Some(ct) = incoming.chat_type {
            self.chat_type = Some(ct);
        }
        if let Some(p) = incoming.peer {
            self.peer = Some(p);
        }
        self.is_openclaw = self.is_openclaw || incoming.is_openclaw;
        self.is_group = self.is_group
            || incoming.is_group
            || matches!(self.chat_type.as_deref(), Some("group" | "channel"));
    }
}

#[must_use]
pub(super) fn effective_workspace(
    workspace: Option<&Workspace>,
    scope: Option<&SessionScope>,
) -> Option<String> {
    if let Some(sc) = scope
        && sc.is_group_chat()
    {
        let channel = sc.channel.as_deref().unwrap_or("default");
        let target = sc.peer.as_deref().unwrap_or("session");
        return Some(format!("openclaw:group:{channel}:{target}"));
    }
    if let Some(ws) = workspace {
        return Some(ws.name.clone());
    }
    if let Some(sc) = scope
        && sc.is_openclaw
        && let Some(agent_id) = sc.agent_id.as_deref()
    {
        return Some(format!("openclaw:dm:{agent_id}"));
    }
    None
}

fn base(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty() && *part != "." && *part != "..")
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn field_or_ctx<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    field(v, key).or_else(|| v.get("ctx").and_then(|ctx| field(ctx, key)))
}

fn bool_or_ctx(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(Value::as_bool).or_else(|| {
        v.get("ctx")
            .and_then(|ctx| ctx.get(key))
            .and_then(Value::as_bool)
    })
}

fn normalized_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    if replaced == "/" {
        return replaced;
    }
    replaced.trim_end_matches('/').to_owned()
}

fn same_path(a: &str, b: &str) -> bool {
    normalized_path(a) == normalized_path(b)
}

fn path_contains_component(path: &str, name: &str) -> bool {
    path.split(['/', '\\'])
        .any(|part| !part.is_empty() && part == name)
}

fn first_non_empty_array_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
    })
}

fn is_strict_subdir(parent: &str, child: &str) -> bool {
    let p_str = normalized_path(parent);
    let c_str = normalized_path(child);
    if p_str.is_empty() || c_str.is_empty() {
        return false;
    }
    let p = aclp_hooks::adapters::command::normalize_fs_path(std::path::Path::new(&p_str));
    let c = aclp_hooks::adapters::command::normalize_fs_path(std::path::Path::new(&c_str));
    if p == c || p.as_os_str().is_empty() || c.as_os_str().is_empty() {
        return false;
    }
    c.starts_with(&p)
}

fn non_generic_git_root(path: &str, home: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    let fs_path = std::path::Path::new(path);
    if aclp_hooks::adapters::command::is_static_generic_dir(fs_path, home) {
        return None;
    }
    let repo = crate::git_repo::resolve(fs_path)?;
    if aclp_hooks::adapters::command::is_static_generic_dir(&repo.root, home) {
        return None;
    }
    Some(repo.root)
}

fn resolve_workspace_name(path: Option<&str>, explicit_name: Option<&str>) -> Option<String> {
    let Some(raw_path) = path.map(str::trim).filter(|s| !s.is_empty()) else {
        return explicit_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    };
    aclp_hooks::adapters::command::resolve_workspace_name_with(raw_path, explicit_name, None, |p| {
        crate::git_repo::resolve(p).map(|r| r.root)
    })
}

impl Workspace {
    pub(super) fn merge(&mut self, incoming: Self) {
        let home = aclp_hooks::paths::current_home_dir();
        self.merge_with_home(incoming, home.as_deref());
    }

    fn merge_with_home(&mut self, incoming: Self, home: Option<&std::path::Path>) {
        let old_root = self
            .path
            .as_deref()
            .and_then(|p| non_generic_git_root(p, home));
        let new_root = incoming
            .path
            .as_deref()
            .and_then(|p| non_generic_git_root(p, home));
        let same_git_root = matches!((&old_root, &new_root), (Some(old), Some(new)) if old == new);
        let canonical = if same_git_root {
            new_root
                .as_ref()
                .and_then(|r| aclp_hooks::adapters::command::path_basename(&r.to_string_lossy()))
        } else {
            None
        };
        let same_or_no_git_root = old_root == new_root;
        let incoming_is_basename = incoming
            .path
            .as_deref()
            .and_then(base)
            .is_some_and(|b| b == incoming.name);
        let subdir_with_basename = match (&self.path, &incoming.path) {
            (Some(old), Some(new)) => {
                same_or_no_git_root && incoming_is_basename && is_strict_subdir(old, new)
            }
            _ => false,
        };
        let switched_path = match (&self.path, &incoming.path) {
            (Some(old), Some(new)) => {
                !same_path(old, new) && !same_git_root && !subdir_with_basename
            }
            (Some(old), None) => {
                !incoming.name.is_empty()
                    && incoming.name != self.name
                    && !path_contains_component(old, &incoming.name)
            }
            _ => false,
        };
        if !incoming.name.is_empty() {
            let existing_is_explicit = self
                .path
                .as_deref()
                .and_then(base)
                .is_some_and(|b| b != self.name);
            let keep_existing = if same_git_root {
                let incoming_is_canonical = canonical.as_deref() == Some(incoming.name.as_str());
                if incoming_is_canonical {
                    existing_is_explicit
                } else {
                    incoming_is_basename
                }
            } else {
                (self.path.is_some() && incoming_is_basename && existing_is_explicit)
                    || subdir_with_basename
            };
            if switched_path || !keep_existing {
                self.name = incoming.name;
            }
        }
        if let Some(path) = incoming.path {
            if !subdir_with_basename {
                self.path = Some(path);
            }
        } else if switched_path {
            self.path = None;
        }
        if switched_path {
            self.branch = incoming.branch;
        } else if let Some(branch) = incoming.branch {
            self.branch = Some(branch);
        }
    }

    #[must_use]
    pub(super) fn from_structured(v: &Value) -> Option<Self> {
        let path = field(v, "cwd")
            .or_else(|| field(v, "root"))
            .and_then(aclp_hooks::adapters::command::file_uri_to_path);
        let name = resolve_workspace_name(path.as_deref(), field(v, "repo"))?;

        Some(Self {
            name,
            path,
            branch: field(v, "branch").map(str::to_owned),
        })
    }

    #[must_use]
    pub(super) fn from_ref(uri: &str, name: Option<&str>) -> Option<Self> {
        let path = aclp_hooks::adapters::command::file_uri_to_path(uri);
        let name = resolve_workspace_name(path.as_deref(), name).or_else(|| {
            if path.is_none() {
                base(uri).map(str::to_owned)
            } else {
                None
            }
        })?;

        Some(Self {
            name,
            path,
            branch: None,
        })
    }

    #[must_use]
    pub(super) fn from_hook_payload(v: &Value) -> Option<Self> {
        let mut path = field(v, "cwd")
            .or_else(|| field(v, "root"))
            .or_else(|| first_non_empty_array_str(v, "workspace_roots"))
            .or_else(|| first_non_empty_array_str(v, "workspacePaths"))
            .or_else(|| {
                [
                    "project_dir",
                    "projectDir",
                    "workspaceDir",
                    "directory",
                    "working_directory",
                    "workingDirectory",
                    "working_dir",
                    "workingDir",
                ]
                .into_iter()
                .find_map(|key| field(v, key))
            })
            .or_else(|| {
                v.get("tool_info")
                    .filter(|ti| ti.is_object())
                    .and_then(|ti| field(ti, "cwd"))
            })
            .and_then(aclp_hooks::adapters::command::file_uri_to_path);
        let mut name = field(v, "repo").map(str::to_owned);
        let mut branch = field(v, "branch").map(str::to_owned);
        let mut raw_uri_fallback: Option<&str> = None;

        if let Some(raw_ws) = v.get("workspace") {
            if let Some(s) = raw_ws.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let is_path = !s.starts_with("openclaw:") && (s.contains('/') || s.contains('\\'));
                if is_path {
                    if path.is_none() {
                        path = aclp_hooks::adapters::command::file_uri_to_path(s);
                    }
                } else if name.is_none() {
                    name = Some(s.to_owned());
                }
            } else if raw_ws.is_object() {
                if branch.is_none() {
                    branch = field(raw_ws, "branch").map(str::to_owned);
                }
                let ws_cwd_or_root = field(raw_ws, "cwd").or_else(|| field(raw_ws, "root"));
                let ws_uri = field(raw_ws, "uri").or_else(|| field(raw_ws, "path"));
                if path.is_none() {
                    if let Some(raw_path) = ws_cwd_or_root {
                        path = aclp_hooks::adapters::command::file_uri_to_path(raw_path);
                    } else if let Some(uri) = ws_uri {
                        raw_uri_fallback = Some(uri);
                        path = aclp_hooks::adapters::command::file_uri_to_path(uri);
                    }
                }
                if name.is_none() {
                    name = field(raw_ws, "repo")
                        .or_else(|| field(raw_ws, "name"))
                        .map(str::to_owned);
                }
            }
        }

        let top_name = resolve_workspace_name(path.as_deref(), name.as_deref()).or_else(|| {
            if path.is_none() {
                raw_uri_fallback.and_then(base).map(str::to_owned)
            } else {
                None
            }
        });
        let top_ws = top_name.map(|resolved_name| Self {
            name: resolved_name,
            path,
            branch: branch.clone(),
        });

        let ctx_ws = v
            .get("ctx")
            .filter(|c| c.is_object())
            .and_then(Self::from_hook_payload);

        match (ctx_ws, top_ws) {
            (Some(mut base_ws), Some(override_ws)) => {
                base_ws.merge(override_ws);
                Some(base_ws)
            }
            (None, Some(ws)) => Some(ws),
            (Some(mut ws), None) => {
                if let Some(top_branch) = branch {
                    ws.branch = Some(top_branch);
                }
                Some(ws)
            }
            (None, None) => None,
        }
    }
}

#[must_use]
pub(super) fn low_info(prompt: &str) -> bool {
    prompt
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() >= 3 && !FILLER.contains(word))
        .take(2)
        .count()
        < 2
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Injected {
    turn: u64,
    fingerprint: u64,
    score: Option<f64>,
}

#[must_use]
pub(super) fn clearly_higher_score(previous: f64, current: f64) -> bool {
    previous.is_finite()
        && current.is_finite()
        && previous > 0.0
        && current >= previous * CLEARLY_HIGHER_SCORE_RATIO
}

#[must_use]
fn stored_score(score: Option<f64>) -> Option<f64> {
    score.filter(|value| value.is_finite() && *value > 0.0)
}

fn truncate_context_chars(raw: &str, max_chars: usize) -> String {
    if raw.chars().count() <= max_chars {
        return raw.to_owned();
    }
    let keep = max_chars.saturating_sub(3);
    let end = raw
        .char_indices()
        .nth(keep)
        .map_or(raw.len(), |(idx, _)| idx);
    format!("{}...", &raw[..end])
}

#[must_use]
pub(super) fn prompt_hash(prompt: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut words = prompt.split_whitespace();
    if let Some(first) = words.next() {
        first.hash(&mut h);
        for word in words {
            ' '.hash(&mut h);
            word.hash(&mut h);
        }
    }
    h.finish()
}

fn is_uuid_token(tok: &str) -> bool {
    let mut parts = tok.split('-');
    let lens = [8usize, 4, 4, 4, 12];
    for len in lens {
        let Some(part) = parts.next() else {
            return false;
        };
        if part.len() != len || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    parts.next().is_none()
}

fn is_hex_hash_token(tok: &str) -> bool {
    if let Some(rest) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_hexdigit());
    }
    tok.len() >= 8
        && tok.bytes().all(|b| b.is_ascii_hexdigit())
        && tok.bytes().any(|b| b.is_ascii_digit())
}

fn is_timestamp_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && matches!(b[10], b'T' | b't' | b' ')
        && b[13] == b':'
        && b[16] == b':'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[14..16].iter().all(u8::is_ascii_digit)
        && b[17..19].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    b.len() >= 8
        && b[2] == b':'
        && b[5] == b':'
        && b[0..2].iter().all(u8::is_ascii_digit)
        && b[3..5].iter().all(u8::is_ascii_digit)
        && b[6..8].iter().all(u8::is_ascii_digit)
}

fn is_date_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_duration_token(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    for suffix in ["ns", "us", "µs", "ms", "s", "m", "h"] {
        if let Some(prefix) = lower.strip_suffix(suffix)
            && !prefix.is_empty()
            && prefix.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && prefix.bytes().any(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

fn strip_line_col(tok: &str) -> &str {
    let mut cur = tok.trim_end_matches(':');
    for _ in 0..2 {
        if let Some((head, tail)) = cur.rsplit_once(':')
            && !head.is_empty()
            && !tail.is_empty()
            && tail.bytes().all(|b| b.is_ascii_digit())
        {
            cur = head;
        } else {
            break;
        }
    }
    cur
}

fn normalize_error_value(trimmed: &str) -> String {
    if is_timestamp_token(trimmed) || is_date_token(trimmed) {
        return "<ts>".to_owned();
    }
    if is_uuid_token(trimmed) {
        return "<uuid>".to_owned();
    }
    if is_hex_hash_token(trimmed) {
        return "<hash>".to_owned();
    }
    if is_duration_token(trimmed) {
        return "<num>".to_owned();
    }
    let no_line = strip_line_col(trimmed);
    let collapsed = if no_line.contains('/') || no_line.contains('\\') {
        base(no_line).unwrap_or(no_line)
    } else {
        no_line
    };
    if collapsed.len() >= 2 && collapsed.bytes().all(|b| b.is_ascii_digit()) {
        return "<num>".to_owned();
    }
    if is_uuid_token(collapsed) {
        return "<uuid>".to_owned();
    }
    if is_hex_hash_token(collapsed) {
        return "<hash>".to_owned();
    }
    collapsed.to_ascii_lowercase()
}

fn normalize_error_token(raw: &str) -> String {
    let trimmed = raw.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\'' | '`'
        )
    });
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((k, v)) = trimmed.split_once('=')
        && !k.is_empty()
        && !v.is_empty()
    {
        return format!("{}={}", k.to_ascii_lowercase(), normalize_error_value(v));
    }
    normalize_error_value(trimmed)
}

#[must_use]
pub(super) fn error_signature(tool: &str, error: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let scrubbed = crate::scrub::scrub_text(error);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tool.trim().to_ascii_lowercase().hash(&mut h);
    '\n'.hash(&mut h);
    let mut first = true;
    for tok in scrubbed.split_whitespace().take(64) {
        let norm = normalize_error_token(tok);
        if norm.is_empty() {
            continue;
        }
        if !first {
            ' '.hash(&mut h);
        }
        norm.hash(&mut h);
        first = false;
    }
    h.finish()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingFailureContext {
    pub scope: crate::curator::CuratorScope,
    pub space: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) enum PendingFailureKind {
    Playbook { summary: String },
    Memory { score: Option<f64> },
}

impl PendingFailureKind {
    fn is_playbook(&self) -> bool {
        matches!(self, Self::Playbook { .. })
    }
}

#[derive(Clone, Debug)]
pub(super) struct PendingFailureItem {
    pub item: superaligned::aclp::ContextItem,
    pub kind: PendingFailureKind,
    pub fingerprint: u64,
    pub context: PendingFailureContext,
}

#[derive(Default)]
struct Session {
    workspace: Option<Workspace>,
    scope: Option<SessionScope>,
    harness: Option<String>,
    space: Option<String>,
    last_turn: Option<(String, String)>,
    last_prompt_hash: Option<u64>,
    turn: u64,
    pretool_injections: usize,
    updated_at: i64,
    last_touch_seq: u64,
    injected: HashMap<String, Injected>,
    injected_order: VecDeque<String>,
    error_signatures: HashSet<u64>,
    error_signature_order: VecDeque<u64>,
    pending_failure_recalls: VecDeque<PendingFailureItem>,
    failure_generation: u64,
    delivered_playbook_ids: Vec<String>,
    delivered_playbook_summaries: Vec<String>,
    indexed_playbook_ids: HashSet<String>,
    delivered_playbook_turns: HashMap<String, u64>,
    reported_playbook_ids: HashSet<String>,
    nudged_playbook_ids: HashSet<String>,
    has_tool_failure: bool,
    recent_context: VecDeque<(String, String)>,
    oriented: bool,
}

impl Session {
    fn clear_failure_state(&mut self) {
        self.error_signatures.clear();
        self.error_signature_order.clear();
        self.pending_failure_recalls.clear();
        self.failure_generation = self.failure_generation.wrapping_add(1);
    }

    fn clear_playbook_tracking(&mut self) {
        self.indexed_playbook_ids.clear();
        self.delivered_playbook_turns.clear();
        self.reported_playbook_ids.clear();
        self.nudged_playbook_ids.clear();
    }

    fn has_persisted_state(&self) -> bool {
        !self.injected.is_empty() || self.pretool_injections > 0
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    sessions: HashMap<String, PersistedSession>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedSession {
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    pretool_injections: usize,
    #[serde(default)]
    injected: Vec<PersistedInjected>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedInjected {
    id: String,
    #[serde(default)]
    turn: u64,
    #[serde(default)]
    fingerprint: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
}

#[derive(Default)]
struct Inner {
    map: HashMap<String, Session>,
    next_seq: u64,
}

fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

fn is_expired(updated_at: i64, now: i64) -> bool {
    updated_at <= 0 || now.saturating_sub(updated_at) >= DEDUP_TTL_SECS
}

fn prune_expired(map: &mut HashMap<String, Session>, now: i64) {
    map.retain(|_, s| !(s.has_persisted_state() && is_expired(s.updated_at, now)));
}

fn evict_oldest(map: &mut HashMap<String, Session>) {
    if let Some(oldest_key) = map
        .iter()
        .min_by_key(|(k, s)| (s.last_touch_seq, k.as_str()))
        .map(|(k, _)| k.clone())
    {
        map.remove(&oldest_key);
    }
}

fn snapshot_state(map: &HashMap<String, Session>) -> PersistedState {
    let mut sessions = HashMap::new();
    for (id, s) in map {
        if !s.has_persisted_state() {
            continue;
        }
        let mut injected = Vec::with_capacity(s.injected_order.len());
        for mid in &s.injected_order {
            if let Some(mark) = s.injected.get(mid) {
                injected.push(PersistedInjected {
                    id: mid.clone(),
                    turn: mark.turn,
                    fingerprint: mark.fingerprint,
                    score: stored_score(mark.score),
                });
            }
        }
        sessions.insert(
            id.clone(),
            PersistedSession {
                updated_at: s.updated_at,
                turn: s.turn,
                pretool_injections: s.pretool_injections,
                injected,
            },
        );
    }
    PersistedState { sessions }
}

fn write_persisted(path: &Path, state: &PersistedState) {
    let tmp = path.with_extension("json.tmp");
    let saved = serde_json::to_vec(state)
        .map_err(std::io::Error::from)
        .and_then(|body| crate::buffer::create_private(&tmp)?.write_all(&body))
        .and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = saved {
        crate::log_line!("superaligned-worker: write {}: {e}", path.display());
    }
}

fn load_persisted(path: &Path, now: i64) -> (Inner, bool) {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                crate::log_line!("superaligned-worker: read {}: {e}", path.display());
            }
            return (Inner::default(), false);
        }
    };
    let parsed: PersistedState = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => {
            crate::log_line!("superaligned-worker: parse {}: {e}", path.display());
            return (Inner::default(), false);
        }
    };
    let mut loaded: Vec<(String, PersistedSession)> = parsed
        .sessions
        .into_iter()
        .filter(|(id, _)| !id.trim().is_empty())
        .collect();
    let total = loaded.len();
    loaded.retain(|(_, s)| !is_expired(s.updated_at, now));
    let mut pruned = loaded.len() < total;
    loaded.sort_by(|a, b| {
        a.1.updated_at
            .cmp(&b.1.updated_at)
            .then_with(|| a.0.cmp(&b.0))
    });
    if loaded.len() > SESSIONS {
        let extra = loaded.len() - SESSIONS;
        loaded.drain(..extra);
        pruned = true;
    }
    let mut inner = Inner::default();
    for (id, saved) in loaded {
        let mut s = Session {
            turn: saved.turn,
            pretool_injections: saved.pretool_injections,
            updated_at: saved.updated_at,
            ..Session::default()
        };
        for item in saved.injected {
            let mid = item.id.trim();
            if mid.is_empty() || s.injected.contains_key(mid) {
                continue;
            }
            while s.injected_order.len() >= MAX_INJECTED_IDS {
                if let Some(evicted) = s.injected_order.pop_front() {
                    s.injected.remove(&evicted);
                }
            }
            let owned = mid.to_owned();
            s.injected.insert(
                owned.clone(),
                Injected {
                    turn: item.turn,
                    fingerprint: item.fingerprint,
                    score: stored_score(item.score),
                },
            );
            s.injected_order.push_back(owned);
        }
        if !s.has_persisted_state() {
            pruned = true;
            continue;
        }
        inner.next_seq = inner.next_seq.wrapping_add(1);
        s.last_touch_seq = inner.next_seq;
        inner.map.insert(id, s);
    }
    (inner, pruned)
}

pub(super) struct Sessions {
    state: Mutex<Inner>,
    persist_lock: Mutex<()>,
    dedup_path: Option<PathBuf>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self::new()
    }
}

impl Sessions {
    #[must_use]
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(Inner::default()),
            persist_lock: Mutex::new(()),
            dedup_path: None,
        }
    }

    pub(super) fn open(state_dir: &Path) -> Self {
        Self::open_at(state_dir, now_unix())
    }

    fn open_at(state_dir: &Path, now: i64) -> Self {
        let path = state_dir.join(DEDUP_FILE);
        let (inner, pruned) = load_persisted(&path, now);
        let sessions = Self {
            state: Mutex::new(inner),
            persist_lock: Mutex::new(()),
            dedup_path: Some(path),
        };
        if pruned {
            sessions.persist(now);
        }
        sessions
    }

    fn persist(&self, now: i64) {
        let Some(path) = self.dedup_path.as_ref() else {
            return;
        };
        let _guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let snapshot = {
            let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            prune_expired(&mut inner.map, now);
            snapshot_state(&inner.map)
        };
        write_persisted(path, &snapshot);
    }

    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut inner = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.map.len() >= SESSIONS && !inner.map.contains_key(id) {
            prune_expired(&mut inner.map, now_unix());
            while inner.map.len() >= SESSIONS {
                evict_oldest(&mut inner.map);
            }
        }
        inner.next_seq = inner.next_seq.wrapping_add(1);
        let seq = inner.next_seq;
        let entry = inner.map.entry(id.to_owned()).or_default();
        entry.last_touch_seq = seq;
        if entry.scope.is_none()
            && let Some(parsed) = SessionScope::from_session_key(id)
        {
            entry.scope = Some(parsed);
        }
        f(entry)
    }

    fn lock_map(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn set_workspace(&self, id: &str, workspace: Option<Workspace>) {
        self.with(id, |s| match workspace {
            Some(incoming) => match &mut s.workspace {
                Some(existing) => existing.merge(incoming),
                None => s.workspace = Some(incoming),
            },
            None => s.workspace = None,
        });
    }

    pub(super) fn merge_scope(&self, id: &str, scope: Option<SessionScope>) {
        self.with(id, |s| {
            if let Some(incoming) = scope {
                match &mut s.scope {
                    Some(existing) => existing.merge(incoming),
                    None => s.scope = Some(incoming),
                }
            }
        });
    }

    pub(super) fn set_harness(&self, id: &str, harness: Option<&str>) {
        let Some(trimmed) = harness.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        self.with(id, |s| {
            s.harness = Some(trimmed.to_owned());
        });
    }

    pub(super) fn harness(&self, id: &str) -> Option<String> {
        self.lock_map().map.get(id)?.harness.clone()
    }

    pub(super) fn set_space(&self, id: &str, space: &str) -> bool {
        self.with(id, |s| {
            let is_new = s.space.as_deref() != Some(space);
            s.space = Some(space.to_owned());
            if is_new {
                s.clear_failure_state();
                s.clear_playbook_tracking();
            }
            is_new
        })
    }

    pub(super) fn space(&self, id: &str) -> Option<String> {
        self.lock_map().map.get(id)?.space.clone()
    }

    pub(super) fn effective_workspace(&self, id: &str) -> Option<String> {
        let inner = self.lock_map();
        let (ws, mut scope) = match inner.map.get(id) {
            Some(s) => (s.workspace.as_ref(), s.scope.clone()),
            None => (None, SessionScope::from_session_key(id)),
        };
        if let Some(sc) = scope.as_mut()
            && sc.is_group_chat()
            && sc.peer.is_none()
        {
            let trimmed = id.trim();
            if !trimmed.is_empty() {
                sc.peer = Some(trimmed.to_owned());
            }
        }
        effective_workspace(ws, scope.as_ref())
    }

    pub(super) fn workspace_path(&self, id: &str) -> Option<String> {
        self.lock_map()
            .map
            .get(id)?
            .workspace
            .as_ref()?
            .path
            .clone()
    }

    pub(super) fn agent_id(&self, id: &str) -> Option<String> {
        let inner = self.lock_map();
        match inner.map.get(id) {
            Some(s) => s.scope.as_ref().and_then(|sc| sc.agent_id.clone()),
            None => SessionScope::from_session_key(id).and_then(|sc| sc.agent_id),
        }
    }

    pub(super) fn agent_type(&self, id: &str) -> Option<String> {
        self.lock_map()
            .map
            .get(id)?
            .scope
            .as_ref()?
            .agent_type
            .clone()
    }

    pub(super) fn agent_role(&self, id: &str) -> Option<String> {
        self.agent_type(id).or_else(|| self.agent_id(id))
    }

    pub(super) fn is_subagent(&self, id: &str) -> bool {
        self.lock_map()
            .map
            .get(id)
            .and_then(|s| s.scope.as_ref())
            .is_some_and(|sc| sc.is_subagent || sc.parent_session_id.is_some())
    }

    pub(super) fn is_child_agent(&self, session_id: &str, agent_id: Option<&str>) -> bool {
        let Some(child) = agent_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        child != session_id.trim() && self.is_subagent(child)
    }

    pub(super) fn record_child_agent(
        &self,
        parent_session_id: &str,
        child_agent_id: Option<&str>,
        child_agent_type: Option<&str>,
    ) {
        let Some(child_id) = child_agent_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        if child_id == parent_session_id.trim() {
            return;
        }
        self.merge_scope(
            child_id,
            Some(SessionScope {
                agent_id: Some(child_id.to_owned()),
                agent_type: child_agent_type
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                is_subagent: true,
                parent_session_id: Some(parent_session_id.to_owned()),
                ..SessionScope::default()
            }),
        );
    }

    pub(super) fn is_group(&self, id: &str) -> bool {
        let inner = self.lock_map();
        match inner.map.get(id) {
            Some(s) => s.scope.as_ref().is_some_and(SessionScope::is_group_chat),
            None => SessionScope::from_session_key(id)
                .as_ref()
                .is_some_and(SessionScope::is_group_chat),
        }
    }

    pub(super) fn record_turn(&self, id: &str, role: &str, content: &str) -> bool {
        self.with(id, |s| {
            if let Some((last_role, last_content)) = &s.last_turn
                && last_role == role
                && last_content == content
            {
                return false;
            }
            s.last_turn = Some((role.to_owned(), content.to_owned()));
            true
        })
    }

    pub(super) fn record_prompt_hash(&self, id: &str, hash: u64) -> bool {
        self.with(id, |s| {
            if s.last_prompt_hash == Some(hash) {
                return false;
            }
            s.last_prompt_hash = Some(hash);
            true
        })
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.lock_map().map.contains_key(id)
    }

    pub(super) fn end(&self, id: &str) {
        let removed = self.lock_map().map.remove(id);
        if removed.is_some_and(|s| s.has_persisted_state()) {
            self.persist(now_unix());
        }
    }

    #[cfg(test)]
    pub(super) fn was_injected(&self, session: &str, id: &str) -> bool {
        self.lock_map()
            .map
            .get(session)
            .is_some_and(|s| s.injected.contains_key(id))
    }

    pub(super) fn next_turn(&self, session: &str) {
        let should_persist = self.with(session, |s| {
            s.turn = s.turn.saturating_add(1);
            if s.has_persisted_state() {
                s.updated_at = now_unix();
                true
            } else {
                false
            }
        });
        if should_persist {
            self.persist(now_unix());
        }
    }

    pub(super) fn pretool_injections(&self, session: &str) -> usize {
        self.lock_map()
            .map
            .get(session)
            .map_or(0, |s| s.pretool_injections)
    }

    pub(super) fn record_pretool_injection(&self, session: &str) -> usize {
        let now = now_unix();
        let count = self.with(session, |s| {
            s.pretool_injections = s.pretool_injections.saturating_add(1);
            s.updated_at = now;
            s.pretool_injections
        });
        self.persist(now);
        count
    }

    pub(super) fn injected_ids(&self, session: &str, window: u64) -> HashSet<String> {
        self.lock_map()
            .map
            .get(session)
            .map_or_else(HashSet::new, |s| {
                s.injected
                    .iter()
                    .filter(|(_, mark)| window == 0 || s.turn.saturating_sub(mark.turn) < window)
                    .map(|(id, _)| id.clone())
                    .collect()
            })
    }

    pub(super) fn injected_changed(&self, session: &str, id: &str, fp: u64) -> bool {
        self.lock_map()
            .map
            .get(session)
            .and_then(|s| s.injected.get(id))
            .is_some_and(|mark| mark.fingerprint != 0 && mark.fingerprint != fp)
    }

    pub(super) fn injected_score_allows_reshow(
        &self,
        session: &str,
        id: &str,
        score: Option<f64>,
    ) -> bool {
        let Some(current) = stored_score(score) else {
            return false;
        };
        self.lock_map()
            .map
            .get(session)
            .and_then(|s| s.injected.get(id))
            .and_then(|mark| mark.score)
            .is_some_and(|previous| clearly_higher_score(previous, current))
    }

    pub(super) fn mark_injected(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = (String, u64, Option<f64>)>,
    ) {
        self.mark_injected_at(session, ids, now_unix());
    }

    fn mark_injected_at(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = (String, u64, Option<f64>)>,
        now: i64,
    ) {
        let changed = self.with(session, |s| {
            let mut changed = false;
            for (raw, fp, score) in ids {
                let id = raw.trim();
                if id.is_empty() {
                    continue;
                }
                let mark = Injected {
                    turn: s.turn,
                    fingerprint: fp,
                    score: stored_score(score),
                };
                if let Some(entry) = s.injected.get_mut(id) {
                    let shown = entry.score.filter(|_| entry.fingerprint == fp);
                    *entry = Injected {
                        score: shown.into_iter().chain(mark.score).reduce(f64::max),
                        ..mark
                    };
                    changed = true;
                    continue;
                }
                while s.injected_order.len() >= MAX_INJECTED_IDS {
                    if let Some(evicted) = s.injected_order.pop_front() {
                        s.injected.remove(&evicted);
                    }
                }
                let owned = id.to_owned();
                s.injected.insert(owned.clone(), mark);
                s.injected_order.push_back(owned);
                changed = true;
            }
            if changed {
                s.updated_at = now;
            }
            changed
        });
        if changed {
            self.persist(now);
        }
    }

    pub(super) fn mark_delivered_playbooks(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = String>,
    ) {
        self.with(session, |s| {
            for raw in ids {
                let id = raw.trim();
                if id.is_empty()
                    || s.delivered_playbook_ids
                        .iter()
                        .any(|existing| existing == id)
                {
                    continue;
                }
                if s.delivered_playbook_ids.len() >= MAX_DELIVERED_PLAYBOOKS {
                    s.delivered_playbook_ids.remove(0);
                }
                s.delivered_playbook_ids.push(id.to_owned());
            }
        });
    }

    pub(super) fn delivered_playbook_ids(&self, session: &str) -> Vec<String> {
        self.lock_map()
            .map
            .get(session)
            .map_or_else(Vec::new, |s| s.delivered_playbook_ids.clone())
    }

    pub(super) fn has_delivered_playbooks(&self, session: &str) -> bool {
        self.lock_map()
            .map
            .get(session)
            .is_some_and(|s| !s.delivered_playbook_ids.is_empty())
    }

    pub(super) fn mark_delivered_playbook_summaries(
        &self,
        session: &str,
        summaries: impl IntoIterator<Item = String>,
    ) {
        self.with(session, |s| {
            for raw in summaries {
                let scrubbed = crate::scrub::scrub_text(&raw);
                let trimmed = scrubbed.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let bounded = truncate_context_chars(trimmed, MAX_DELIVERED_SUMMARY_CHARS);
                if s.delivered_playbook_summaries
                    .iter()
                    .any(|existing| existing == &bounded)
                {
                    continue;
                }
                if s.delivered_playbook_summaries.len() >= MAX_DELIVERED_PLAYBOOKS {
                    s.delivered_playbook_summaries.remove(0);
                }
                s.delivered_playbook_summaries.push(bounded);
            }
        });
    }

    pub(super) fn delivered_playbook_summaries(&self, session: &str) -> Vec<String> {
        self.lock_map()
            .map
            .get(session)
            .map_or_else(Vec::new, |s| s.delivered_playbook_summaries.clone())
    }

    pub(super) fn record_indexed_playbooks(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = String>,
    ) {
        self.with(session, |s| {
            for raw in ids {
                let id = raw.trim();
                if !id.is_empty() && s.indexed_playbook_ids.len() < MAX_DELIVERED_PLAYBOOKS {
                    s.indexed_playbook_ids.insert(id.to_owned());
                }
            }
        });
    }

    pub(super) fn is_indexed_playbook(&self, session: &str, id: &str) -> bool {
        let trimmed = id.trim();
        !trimmed.is_empty()
            && self
                .lock_map()
                .map
                .get(session)
                .is_some_and(|s| s.indexed_playbook_ids.contains(trimmed))
    }

    pub(super) fn mark_playbook_delivered_turn(
        &self,
        session: &str,
        ids: impl IntoIterator<Item = String>,
    ) {
        self.with(session, |s| {
            let turn = s.turn;
            for raw in ids {
                let id = raw.trim();
                if id.is_empty() || s.delivered_playbook_turns.contains_key(id) {
                    continue;
                }
                if s.delivered_playbook_turns.len() < MAX_DELIVERED_PLAYBOOKS {
                    s.delivered_playbook_turns.insert(id.to_owned(), turn);
                }
            }
        });
    }

    pub(super) fn mark_playbook_reported(&self, session: &str, raw_id: &str) {
        let id = raw_id.trim();
        if id.is_empty() {
            return;
        }
        self.with(session, |s| {
            if s.reported_playbook_ids.len() < MAX_DELIVERED_PLAYBOOKS {
                s.reported_playbook_ids.insert(id.to_owned());
            }
        });
    }

    pub(super) fn claim_playbook_nudge(&self, session: &str) -> Vec<String> {
        self.with(session, |s| {
            let mut due: Vec<String> = s
                .delivered_playbook_turns
                .iter()
                .filter(|(id, turn)| {
                    s.turn > **turn
                        && !s.reported_playbook_ids.contains(*id)
                        && !s.nudged_playbook_ids.contains(*id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            if due.is_empty() {
                return Vec::new();
            }
            due.sort();
            for id in &due {
                s.nudged_playbook_ids.insert(id.clone());
            }
            due
        })
    }

    pub(super) fn clear_playbook_tracking(&self, session: &str) {
        let mut inner = self.lock_map();
        if let Some(s) = inner.map.get_mut(session) {
            s.clear_playbook_tracking();
        }
    }

    pub(super) fn record_tool_failure(&self, session: &str) {
        self.with(session, |s| {
            s.has_tool_failure = true;
        });
    }

    pub(super) fn has_recent_tool_failure(&self, session: &str) -> bool {
        self.lock_map()
            .map
            .get(session)
            .is_some_and(|s| s.has_tool_failure)
    }

    pub(super) fn record_error_signature(&self, session: &str, sig: u64) -> bool {
        self.with(session, |s| {
            if s.error_signatures.contains(&sig) {
                return false;
            }
            while s.error_signature_order.len() >= MAX_ERROR_SIGNATURES {
                if let Some(evicted) = s.error_signature_order.pop_front() {
                    s.error_signatures.remove(&evicted);
                }
            }
            s.error_signatures.insert(sig);
            s.error_signature_order.push_back(sig);
            true
        })
    }

    pub(super) fn failure_generation(&self, session: &str) -> u64 {
        self.lock_map()
            .map
            .get(session)
            .map_or(0, |s| s.failure_generation)
    }

    pub(super) fn queue_pending_failure_recalls(
        &self,
        session: &str,
        expected_generation: u64,
        expected_context: &PendingFailureContext,
        items: impl IntoIterator<Item = PendingFailureItem>,
    ) -> bool {
        let mut inner = self.lock_map();
        let Some(s) = inner.map.get_mut(session) else {
            return false;
        };
        if s.failure_generation != expected_generation
            || s.space.as_deref() != expected_context.space.as_deref()
            || s.scope.as_ref().and_then(|sc| sc.agent_id.as_deref())
                != expected_context.agent_id.as_deref()
            || s.scope.as_ref().and_then(|sc| sc.agent_type.as_deref())
                != expected_context.agent_type.as_deref()
        {
            return false;
        }
        let mut batch: Vec<PendingFailureItem> = Vec::new();
        for entry in items {
            if entry.context != *expected_context {
                continue;
            }
            if let Some(id) = entry.item.id.as_deref() {
                batch.retain(|existing| {
                    !(existing.kind.is_playbook() == entry.kind.is_playbook()
                        && existing.item.id.as_deref() == Some(id))
                });
            }
            batch.push(entry);
        }
        batch.truncate(MAX_PENDING_FAILURE_RECALLS);
        for entry in batch {
            if let Some(id) = entry.item.id.as_deref() {
                s.pending_failure_recalls.retain(|existing| {
                    !(existing.kind.is_playbook() == entry.kind.is_playbook()
                        && existing.item.id.as_deref() == Some(id))
                });
            }
            while s.pending_failure_recalls.len() >= MAX_PENDING_FAILURE_RECALLS {
                s.pending_failure_recalls.pop_front();
            }
            s.pending_failure_recalls.push_back(entry);
        }
        true
    }

    pub(super) fn drain_pending_failure_recalls(
        &self,
        session: &str,
        current_context: &PendingFailureContext,
    ) -> Vec<PendingFailureItem> {
        let mut inner = self.lock_map();
        let Some(s) = inner.map.get_mut(session) else {
            return Vec::new();
        };
        std::mem::take(&mut s.pending_failure_recalls)
            .into_iter()
            .filter(|entry| entry.context == *current_context)
            .collect()
    }

    pub(super) fn clear_failure_state(&self, session: &str) {
        let mut inner = self.lock_map();
        if let Some(s) = inner.map.get_mut(session) {
            s.clear_failure_state();
        }
    }

    pub(super) fn clear_injected(&self, session: &str) {
        let changed = {
            let mut inner = self.lock_map();
            if let Some(s) = inner.map.get_mut(session) {
                let had_injected = !s.injected.is_empty();
                s.injected.clear();
                s.injected_order.clear();
                s.clear_failure_state();
                s.clear_playbook_tracking();
                s.oriented = false;
                if had_injected && s.has_persisted_state() {
                    s.updated_at = now_unix();
                }
                had_injected
            } else {
                false
            }
        };
        if changed {
            self.persist(now_unix());
        }
    }

    pub(super) fn claim_orientation(&self, session: &str) -> bool {
        self.with(session, |s| {
            if s.oriented {
                false
            } else {
                s.oriented = true;
                true
            }
        })
    }

    pub(super) fn push_context(&self, session: &str, kind: &str, text: &str) {
        let scrubbed = crate::scrub::scrub_text(text);
        let trimmed = scrubbed.trim();
        if trimmed.is_empty() {
            return;
        }
        let bounded = truncate_context_chars(trimmed, MAX_RECENT_CONTEXT_CHARS);
        self.with(session, |s| {
            while s.recent_context.len() >= MAX_RECENT_CONTEXT {
                s.recent_context.pop_front();
            }
            s.recent_context.push_back((kind.to_owned(), bounded));
        });
    }

    pub(super) fn recent_context_snapshot(&self, session: &str) -> Vec<(String, String)> {
        self.lock_map()
            .map
            .get(session)
            .map_or_else(Vec::new, |s| s.recent_context.iter().cloned().collect())
    }

    pub(super) fn query(&self, id: &str, prompt: &str) -> String {
        self.with(id, |s| {
            let mut query = prompt.to_owned();
            let is_group = s.scope.as_ref().is_some_and(SessionScope::is_group_chat);

            if !is_group && let Some(w) = &s.workspace {
                query.push('\n');
                query.push_str(&w.name);

                if let Some(b) = &w.branch {
                    query.push(' ');
                    query.push_str(b);
                }
            }

            query
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn role_tagged_memories_reach_only_the_same_role() {
        let tags = vec!["principle".to_owned(), "role:reviewer".to_owned()];
        assert!(!admits_role(&tags, None));
        assert!(!admits_role(&tags, Some("af8a52806d25aaf77")));
        assert!(admits_role(&tags, Some("Reviewer")));
        assert!(admits_role(&["principle".to_owned()], None));
        assert!(admits_role(&[], Some("reviewer")));
    }

    #[test]
    fn short_follow_ups_say_little_and_questions_do_not() {
        for p in [
            "keep going",
            "Okay go",
            "Keep on going with whatever",
            "continue",
            "yes please",
        ] {
            assert!(low_info(p), "{p}");
        }

        for p in [
            "Where does the amber renderer deploy?",
            "fix the flaky stem test",
        ] {
            assert!(!low_info(p), "{p}");
        }
    }

    #[test]
    fn structured_content_names_the_repo_else_the_directory() {
        let full = json!({"cwd": "/w/atlas/crates", "root": "/w/atlas", "repo": "atlas", "branch": "main", "date": "2026-11-10"});

        assert_eq!(
            Workspace::from_structured(&full),
            Some(Workspace {
                name: "atlas".to_owned(),
                path: Some("/w/atlas/crates".to_owned()),
                branch: Some("main".to_owned())
            })
        );

        let bare = json!({"cwd": "/tmp/scratch/", "date": "2026-11-10"});

        assert_eq!(
            Workspace::from_structured(&bare),
            Some(Workspace {
                name: "scratch".to_owned(),
                path: Some("/tmp/scratch/".to_owned()),
                branch: None,
            })
        );
        assert_eq!(Workspace::from_structured(&json!({})), None);
        assert_eq!(
            Workspace::from_ref("file:///w/atlas", None),
            Some(Workspace {
                name: "atlas".to_owned(),
                path: Some("/w/atlas".to_owned()),
                branch: None,
            })
        );
    }

    #[test]
    fn hook_payload_extracts_cwd_roots_and_workspace_objects() {
        let cursor = json!({"workspace_roots": ["/Users/alice/work/atlas"]});
        assert_eq!(
            Workspace::from_hook_payload(&cursor),
            Some(Workspace {
                name: "atlas".to_owned(),
                path: Some("/Users/alice/work/atlas".to_owned()),
                branch: None,
            })
        );
        let named = json!({"workspace": "acme"});
        assert_eq!(
            Workspace::from_hook_payload(&named),
            Some(Workspace {
                name: "acme".to_owned(),
                path: None,
                branch: None,
            })
        );
        for (payload, expected_name, expected_path) in [
            (
                json!({"workspaceDir": "/Users/alice/work/openclaw"}),
                "openclaw",
                "/Users/alice/work/openclaw",
            ),
            (
                json!({"directory": "/Users/alice/work/opencode"}),
                "opencode",
                "/Users/alice/work/opencode",
            ),
            (
                json!({"working_directory": "/Users/alice/work/hermes"}),
                "hermes",
                "/Users/alice/work/hermes",
            ),
            (
                json!({"workingDirectory": "/Users/alice/work/omp"}),
                "omp",
                "/Users/alice/work/omp",
            ),
            (
                json!({"tool_info": {"cwd": "/Users/alice/work/windsurf"}}),
                "windsurf",
                "/Users/alice/work/windsurf",
            ),
        ] {
            assert_eq!(
                Workspace::from_hook_payload(&payload),
                Some(Workspace {
                    name: expected_name.to_owned(),
                    path: Some(expected_path.to_owned()),
                    branch: None,
                }),
                "{payload}"
            );
        }
    }

    #[test]
    fn record_turn_deduplicates_consecutive_identical_turns_per_session() {
        let sessions = Sessions::default();
        assert!(sessions.record_turn("s1", "assistant", "Done."));
        assert!(!sessions.record_turn("s1", "assistant", "Done."));
        assert!(sessions.record_turn("s2", "assistant", "Done."));
        assert!(sessions.record_turn("s1", "user", "Next?"));
        assert!(sessions.record_turn("s1", "assistant", "Done."));
        sessions.end("s1");
        assert!(sessions.record_turn("s1", "assistant", "Done."));
    }

    #[test]
    fn prompt_hash_normalizes_whitespace_and_record_prompt_hash_deduplicates_per_session() {
        let h1 = prompt_hash("Fix the flaky test");
        let h2 = prompt_hash("  Fix\t the\n\nflaky   test  ");
        let h3 = prompt_hash("Run the build");
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);

        let sessions = Sessions::default();
        assert!(sessions.record_prompt_hash("ag-1", h1));
        assert!(!sessions.record_prompt_hash("ag-1", h2));
        assert!(sessions.record_prompt_hash("ag-2", h1));
        assert!(sessions.record_prompt_hash("ag-1", h3));
        assert!(sessions.record_prompt_hash("ag-1", h1));
        sessions.end("ag-1");
        assert!(sessions.record_prompt_hash("ag-1", h1));
    }

    #[test]
    fn a_recall_query_is_the_prompt_and_the_workspace() {
        let sessions = Sessions::default();
        sessions.set_workspace("s", Workspace::from_ref("file:///w/atlas", None));
        assert_eq!(
            sessions.query("s", "fix the flaky stem test"),
            "fix the flaky stem test\natlas"
        );
        assert_eq!(sessions.workspace_path("s").as_deref(), Some("/w/atlas"));
        sessions.end("s");
        assert_eq!(
            sessions.query("s", "fix the flaky stem test"),
            "fix the flaky stem test"
        );
    }

    #[test]
    fn parses_openclaw_session_keys_and_explicit_scope_fields() {
        let group = SessionScope::from_session_key("agent:main:whatsapp:group:120363@g.us")
            .unwrap_or_else(|| panic!("expected group scope"));
        assert_eq!(group.agent_id.as_deref(), Some("main"));
        assert_eq!(group.channel.as_deref(), Some("whatsapp"));
        assert_eq!(group.chat_type.as_deref(), Some("group"));
        assert!(group.is_group);
        assert_eq!(group.peer.as_deref(), Some("120363@g.us"));

        let dm = SessionScope::from_session_key("agent:work:telegram:dm:12345")
            .unwrap_or_else(|| panic!("expected dm scope"));
        assert_eq!(dm.agent_id.as_deref(), Some("work"));
        assert_eq!(dm.channel.as_deref(), Some("telegram"));
        assert_eq!(dm.chat_type.as_deref(), Some("dm"));
        assert!(!dm.is_group);
        assert_eq!(dm.peer.as_deref(), Some("12345"));

        let slack = SessionScope::from_session_key("agent:ops:slack:channel:C123:thread:99")
            .unwrap_or_else(|| panic!("expected channel scope"));
        assert!(slack.is_group_chat());
        assert_eq!(slack.peer.as_deref(), Some("C123:thread:99"));

        let explicit = SessionScope::from_value(
            &json!({
                "agentId": "sales",
                "channel": "discord",
                "chatType": "group",
                "groupId": "guild-42"
            }),
            None,
        )
        .unwrap_or_else(|| panic!("expected explicit scope"));
        assert_eq!(explicit.agent_id.as_deref(), Some("sales"));
        assert_eq!(explicit.channel.as_deref(), Some("discord"));
        assert!(explicit.is_group);
        assert_eq!(explicit.peer.as_deref(), Some("guild-42"));

        assert_eq!(SessionScope::from_value(&json!({}), Some("plain-s1")), None);
    }

    #[test]
    fn effective_workspace_isolates_groups_from_dm_and_coding_workspaces() {
        let repo = Workspace {
            name: "atlas".to_owned(),
            path: Some("/w/atlas".to_owned()),
            branch: Some("main".to_owned()),
        };
        let group = SessionScope::from_session_key("agent:main:whatsapp:group:120363@g.us")
            .unwrap_or_else(|| panic!("expected group"));
        assert_eq!(
            effective_workspace(Some(&repo), Some(&group)).as_deref(),
            Some("openclaw:group:whatsapp:120363@g.us")
        );

        let dm = SessionScope::from_session_key("agent:work:telegram:dm:12345")
            .unwrap_or_else(|| panic!("expected dm"));
        assert_eq!(
            effective_workspace(None, Some(&dm)).as_deref(),
            Some("openclaw:dm:work")
        );
        assert_eq!(
            effective_workspace(Some(&repo), Some(&dm)).as_deref(),
            Some("atlas")
        );
        assert_eq!(effective_workspace(None, None), None);

        let sessions = Sessions::default();
        sessions.set_workspace("agent:main:whatsapp:group:99@g.us", Some(repo));
        assert_eq!(
            sessions
                .effective_workspace("agent:main:whatsapp:group:99@g.us")
                .as_deref(),
            Some("openclaw:group:whatsapp:99@g.us")
        );
        assert_eq!(
            sessions.query("agent:main:whatsapp:group:99@g.us", "dinner plans?"),
            "dinner plans?"
        );
    }

    #[test]
    fn non_openclaw_subagent_id_never_synthesizes_openclaw_dm_workspace() {
        let subagent = SessionScope::from_value(
            &json!({"session_id": "cc-main", "agent_id": "af8a52806d25aaf77"}),
            Some("cc-main"),
        )
        .unwrap_or_else(|| panic!("expected scope with agent_id"));
        assert_eq!(subagent.agent_id.as_deref(), Some("af8a52806d25aaf77"));
        assert!(!subagent.is_openclaw);
        assert_eq!(effective_workspace(None, Some(&subagent)), None);

        let sessions = Sessions::default();
        sessions.merge_scope("cc-main", Some(subagent));
        assert_eq!(sessions.effective_workspace("cc-main"), None);

        let explicit_openclaw_dm =
            SessionScope::from_value(&json!({"agentId": "work", "chatType": "dm"}), Some("oc-1"))
                .unwrap_or_else(|| panic!("expected explicit dm scope"));
        assert!(explicit_openclaw_dm.is_openclaw);
        assert_eq!(
            effective_workspace(None, Some(&explicit_openclaw_dm)).as_deref(),
            Some("openclaw:dm:work")
        );

        let main_key = SessionScope::from_session_key("agent:main:main")
            .unwrap_or_else(|| panic!("expected main scope"));
        assert!(main_key.is_openclaw);
        assert_eq!(
            effective_workspace(None, Some(&main_key)).as_deref(),
            Some("openclaw:dm:main")
        );
    }

    #[test]
    fn workspace_updates_preserve_path_branch_and_explicit_repo_across_events() {
        let sessions = Sessions::default();
        sessions.set_workspace(
            "s1",
            Some(Workspace {
                name: "atlas".to_owned(),
                path: Some("/Users/alice/work/atlas/crates".to_owned()),
                branch: Some("main".to_owned()),
            }),
        );
        sessions.set_workspace(
            "s1",
            Some(Workspace {
                name: "atlas".to_owned(),
                path: None,
                branch: None,
            }),
        );
        assert_eq!(
            sessions.workspace_path("s1").as_deref(),
            Some("/Users/alice/work/atlas/crates")
        );
        assert_eq!(sessions.effective_workspace("s1").as_deref(), Some("atlas"));
        assert_eq!(
            sessions.query("s1", "check deploy"),
            "check deploy\natlas main"
        );

        sessions.set_workspace(
            "s1",
            Some(Workspace {
                name: "crates".to_owned(),
                path: Some("/Users/alice/work/atlas/crates/".to_owned()),
                branch: None,
            }),
        );
        assert_eq!(sessions.effective_workspace("s1").as_deref(), Some("atlas"));
        assert_eq!(
            sessions.query("s1", "check deploy"),
            "check deploy\natlas main"
        );

        sessions.set_workspace(
            "s1",
            Some(Workspace {
                name: "orbit".to_owned(),
                path: Some("/Users/alice/work/orbit".to_owned()),
                branch: None,
            }),
        );
        assert_eq!(sessions.effective_workspace("s1").as_deref(), Some("orbit"));
        assert_eq!(
            sessions.workspace_path("s1").as_deref(),
            Some("/Users/alice/work/orbit")
        );
        assert_eq!(sessions.query("s1", "check deploy"), "check deploy\norbit");

        let with_repo_and_dir = json!({
            "repo": "orbit",
            "workspaceDir": "/Users/alice/work/orbit",
            "branch": "release"
        });
        assert_eq!(
            Workspace::from_hook_payload(&with_repo_and_dir),
            Some(Workspace {
                name: "orbit".to_owned(),
                path: Some("/Users/alice/work/orbit".to_owned()),
                branch: Some("release".to_owned()),
            })
        );
        let antigravity = json!({
            "workspacePaths": ["", "  ", "/Users/alice/repos/superaligned"]
        });
        assert_eq!(
            Workspace::from_hook_payload(&antigravity),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some("/Users/alice/repos/superaligned".to_owned()),
                branch: None,
            })
        );

        let top_overrides_ctx = json!({
            "cwd": "/Users/alice/work/top-repo",
            "ctx": {
                "workspaceDir": "/Users/alice/work/ctx-repo",
                "repo": "ctx-repo",
                "branch": "stale"
            }
        });
        assert_eq!(
            Workspace::from_hook_payload(&top_overrides_ctx),
            Some(Workspace {
                name: "top-repo".to_owned(),
                path: Some("/Users/alice/work/top-repo".to_owned()),
                branch: None,
            })
        );

        let top_branch_over_ctx = json!({
            "branch": "feat-x",
            "ctx": {
                "workspaceDir": "/Users/alice/work/ctx-repo"
            }
        });
        assert_eq!(
            Workspace::from_hook_payload(&top_branch_over_ctx),
            Some(Workspace {
                name: "ctx-repo".to_owned(),
                path: Some("/Users/alice/work/ctx-repo".to_owned()),
                branch: Some("feat-x".to_owned()),
            })
        );

        assert_eq!(
            aclp_hooks::adapters::command::file_uri_to_path("file:///Users/alice/my%20repo")
                .as_deref(),
            Some("/Users/alice/my repo")
        );
        let percent_uri = json!({
            "workspace": {"uri": "file:///Users/alice/my%20repo"}
        });
        assert_eq!(
            Workspace::from_hook_payload(&percent_uri),
            Some(Workspace {
                name: "my repo".to_owned(),
                path: Some("/Users/alice/my repo".to_owned()),
                branch: None,
            })
        );
    }

    #[test]
    fn workspace_merge_clears_stale_path_on_pathless_switch_and_normalizes_slashes() {
        let mut ws = Workspace {
            name: "crates".to_owned(),
            path: Some("C:\\work\\atlas\\crates".to_owned()),
            branch: Some("main".to_owned()),
        };
        ws.merge(Workspace {
            name: "crates".to_owned(),
            path: Some("C:/work/atlas/crates/".to_owned()),
            branch: None,
        });
        assert_eq!(ws.branch.as_deref(), Some("main"));

        ws.merge(Workspace {
            name: "atlas".to_owned(),
            path: None,
            branch: None,
        });
        assert_eq!(ws.name, "atlas");
        assert_eq!(ws.path.as_deref(), Some("C:/work/atlas/crates/"));
        assert_eq!(ws.branch.as_deref(), Some("main"));

        ws.merge(Workspace {
            name: "unrelated".to_owned(),
            path: None,
            branch: None,
        });
        assert_eq!(ws.name, "unrelated");
        assert_eq!(ws.path, None);
        assert_eq!(ws.branch, None);
    }

    #[test]
    fn injected_ids_are_bounded_per_session_and_clear_preserves_workspace() {
        let sessions = Sessions::default();
        sessions.set_workspace("s1", Workspace::from_ref("file:///w/atlas", None));
        assert!(!sessions.was_injected("s1", "m0"));
        assert!(sessions.injected_ids("s1", 0).is_empty());

        let batch: Vec<(String, u64, Option<f64>)> = (0..(MAX_INJECTED_IDS + 20))
            .map(|i| (format!("m{i}"), 0, None))
            .collect();
        sessions.mark_injected("s1", batch);
        let ids = sessions.injected_ids("s1", 0);
        assert_eq!(ids.len(), MAX_INJECTED_IDS);
        assert!(!sessions.was_injected("s1", "m0"));
        assert!(!sessions.was_injected("s1", "m19"));
        assert!(sessions.was_injected("s1", "m20"));
        assert!(sessions.was_injected("s1", &format!("m{}", MAX_INJECTED_IDS + 19)));

        sessions.clear_injected("s1");
        assert!(sessions.injected_ids("s1", 0).is_empty());
        assert_eq!(sessions.effective_workspace("s1").as_deref(), Some("atlas"));
    }

    #[test]
    fn injected_ids_expire_after_turn_window_and_track_content_changes() {
        let sessions = Sessions::default();
        sessions.next_turn("s1");
        sessions.mark_injected(
            "s1",
            [("m1".to_owned(), 7, Some(1.0)), ("cur".to_owned(), 0, None)],
        );
        assert!(sessions.injected_changed("s1", "m1", 8));
        assert!(!sessions.injected_changed("s1", "m1", 7));
        assert!(!sessions.injected_changed("s1", "cur", 9));
        for _ in 0..3 {
            sessions.next_turn("s1");
        }
        assert!(sessions.injected_ids("s1", 0).contains("m1"));
        assert!(sessions.injected_ids("s1", 4).contains("m1"));
        assert!(!sessions.injected_ids("s1", 3).contains("m1"));
        sessions.mark_injected("s1", [("m1".to_owned(), 8, Some(1.0))]);
        assert!(sessions.injected_ids("s1", 1).contains("m1"));
        assert!(!sessions.injected_changed("s1", "m1", 8));
    }

    #[test]
    fn a_clearly_higher_recall_score_can_reshow_within_the_dedup_window() {
        let sessions = Sessions::default();
        sessions.next_turn("s1");
        sessions.mark_injected("s1", [("m1".to_owned(), 7, Some(0.92))]);
        assert!(!sessions.injected_score_allows_reshow("s1", "m1", Some(0.92)));
        assert!(!sessions.injected_score_allows_reshow("s1", "m1", Some(0.80)));
        assert!(!sessions.injected_score_allows_reshow("s1", "m1", Some(1.10)));
        assert!(sessions.injected_score_allows_reshow(
            "s1",
            "m1",
            Some(0.92 * CLEARLY_HIGHER_SCORE_RATIO)
        ));
        assert!(sessions.injected_score_allows_reshow("s1", "m1", Some(1.60)));
        sessions.mark_injected("s1", [("m1".to_owned(), 7, Some(1.60))]);
        assert!(!sessions.injected_score_allows_reshow("s1", "m1", Some(1.60)));
        assert!(!sessions.injected_score_allows_reshow("s1", "m1", Some(1.70)));
        assert!(sessions.injected_ids("s1", 0).contains("m1"));
    }

    #[test]
    fn a_mark_without_a_stored_score_keeps_the_previous_session_dedup() {
        let sessions = Sessions::default();
        sessions.next_turn("s1");
        sessions.mark_injected("s1", [("legacy".to_owned(), 7, None)]);
        assert!(!sessions.injected_score_allows_reshow("s1", "legacy", Some(2.0)));
        assert!(!sessions.injected_score_allows_reshow("s1", "legacy", None));
        sessions.mark_injected("s1", [("legacy".to_owned(), 7, Some(f64::NAN))]);
        assert!(!sessions.injected_score_allows_reshow("s1", "legacy", Some(2.0)));
        assert!(!clearly_higher_score(0.0, 2.0));
        assert!(!clearly_higher_score(f64::NAN, 2.0));
        assert!(clearly_higher_score(1.0, 1.25));
        assert!(!clearly_higher_score(1.0, 1.24));
    }

    #[test]
    fn recent_context_scrubs_truncates_and_keeps_last_six_entries() {
        let sessions = Sessions::default();
        for i in 0..8 {
            sessions.push_context("s-ctx", "user", &format!("entry-{i} {}", "x".repeat(450)));
        }
        let snap = sessions.recent_context_snapshot("s-ctx");
        assert_eq!(snap.len(), MAX_RECENT_CONTEXT);
        assert!(snap[0].1.starts_with("entry-2 "));
        assert!(snap[5].1.starts_with("entry-7 "));
        assert!(
            snap.iter()
                .all(|(_, text)| text.chars().count() <= MAX_RECENT_CONTEXT_CHARS)
        );
        assert!(snap[0].1.ends_with("..."));

        sessions.push_context(
            "s-sec",
            "tool_error",
            "OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnopqrstuvwxyz failed",
        );
        let sec = sessions.recent_context_snapshot("s-sec");
        assert_eq!(sec.len(), 1);
        assert!(!sec[0].1.contains("sk-proj-1234567890"), "{sec:?}");
    }

    #[test]
    fn workspace_resolves_git_roots_worktrees_generic_dirs_and_overrides() {
        let base = std::env::temp_dir().join(format!("sa-session-ws-{}", uuid::Uuid::new_v4()));
        let repos = base.join("repos");
        let repo = repos.join("superaligned");
        let second = repos.join("other");
        let nested = repo.join("apps").join("web");
        let wt = repos.join(".dk-squads-wt").join("END-5988");
        let wt_git = repo.join(".git").join("worktrees").join("END-5988");
        std::fs::create_dir_all(&wt_git).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&nested).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(second.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&wt).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display()))
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            Workspace::from_structured(&json!({ "cwd": nested.to_string_lossy() })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_structured(&json!({ "cwd": wt.to_string_lossy(), "repo": "END-5988" })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(wt.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_structured(
                &json!({ "cwd": nested.to_string_lossy(), "repo": "custom-alias" })
            ),
            Some(Workspace {
                name: "custom-alias".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_structured(&json!({ "cwd": repos.to_string_lossy() })),
            None
        );
        assert_eq!(Workspace::from_structured(&json!({ "cwd": "/tmp" })), None);
        assert_eq!(
            Workspace::from_structured(&json!({ "cwd": "/var/tmp" })),
            None
        );

        assert_eq!(
            Workspace::from_hook_payload(&json!({ "cwd": nested.to_string_lossy() })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_hook_payload(&json!({ "cwd": wt.to_string_lossy() })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(wt.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_hook_payload(
                &json!({ "cwd": nested.to_string_lossy(), "repo": "custom-alias" })
            ),
            Some(Workspace {
                name: "custom-alias".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(
            Workspace::from_hook_payload(&json!({ "workspace": { "path": "/tmp" } })),
            None
        );
        assert_eq!(
            Workspace::from_hook_payload(&json!({ "cwd": repos.to_string_lossy() })),
            None
        );
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let home_str = home.to_string_lossy().into_owned();
            assert_eq!(
                Workspace::from_structured(&json!({ "cwd": home_str })),
                None
            );
            assert_eq!(
                Workspace::from_hook_payload(&json!({ "cwd": home_str })),
                None
            );
        }

        let mut ws = Workspace {
            name: "superaligned".to_owned(),
            path: Some(repo.to_string_lossy().into_owned()),
            branch: Some("main".to_owned()),
        };
        ws.merge(Workspace {
            name: "web".to_owned(),
            path: Some(nested.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(ws.name, "superaligned");
        assert_eq!(ws.branch.as_deref(), Some("main"));

        ws.merge(Workspace {
            name: "END-5988".to_owned(),
            path: Some(wt.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(ws.name, "superaligned");
        assert_eq!(ws.branch.as_deref(), Some("main"));

        ws.merge(Workspace {
            name: "other".to_owned(),
            path: Some(second.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(ws.name, "other");
        assert_eq!(ws.branch, None);

        let mut non_git = Workspace {
            name: "atlas".to_owned(),
            path: Some("/nonexistent/atlas".to_owned()),
            branch: Some("feat".to_owned()),
        };
        non_git.merge(Workspace {
            name: "web".to_owned(),
            path: Some("/nonexistent/atlas/apps/web".to_owned()),
            branch: None,
        });
        assert_eq!(non_git.name, "atlas");
        assert_eq!(non_git.path.as_deref(), Some("/nonexistent/atlas"));
        assert_eq!(non_git.branch.as_deref(), Some("feat"));
        non_git.merge(Workspace {
            name: "api".to_owned(),
            path: Some("/nonexistent/atlas/apps/api".to_owned()),
            branch: None,
        });
        assert_eq!(non_git.name, "atlas");
        assert_eq!(non_git.path.as_deref(), Some("/nonexistent/atlas"));
        assert_eq!(non_git.branch.as_deref(), Some("feat"));

        let mut upgradable = Workspace {
            name: "web".to_owned(),
            path: Some(nested.to_string_lossy().into_owned()),
            branch: Some("main".to_owned()),
        };
        upgradable.merge(Workspace {
            name: "superaligned".to_owned(),
            path: Some(repo.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(upgradable.name, "superaligned");
        assert_eq!(upgradable.branch.as_deref(), Some("main"));

        let mut custom = Workspace {
            name: "custom-alias".to_owned(),
            path: Some(nested.to_string_lossy().into_owned()),
            branch: Some("main".to_owned()),
        };
        custom.merge(Workspace {
            name: "superaligned".to_owned(),
            path: Some(repo.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(custom.name, "custom-alias");
        custom.merge(Workspace {
            name: "END-5988".to_owned(),
            path: Some(wt.to_string_lossy().into_owned()),
            branch: None,
        });
        assert_eq!(custom.name, "custom-alias");
        assert_eq!(custom.branch.as_deref(), Some("main"));

        let fake_home = base.join("dotfiles-home");
        let fake_a = fake_home.join("scratch-a");
        let fake_b = fake_home.join("scratch-b");
        std::fs::create_dir_all(fake_home.join(".git")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&fake_a).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&fake_b).unwrap_or_else(|e| panic!("{e}"));
        let mut scratch_ws = Workspace {
            name: "scratch-a".to_owned(),
            path: Some(fake_a.to_string_lossy().into_owned()),
            branch: Some("dotfiles-main".to_owned()),
        };
        scratch_ws.merge_with_home(
            Workspace {
                name: "scratch-b".to_owned(),
                path: Some(fake_b.to_string_lossy().into_owned()),
                branch: None,
            },
            Some(&fake_home),
        );
        assert_eq!(scratch_ws.name, "scratch-b");
        assert_eq!(
            scratch_ws.path.as_deref(),
            Some(fake_b.to_string_lossy().as_ref())
        );
        assert_eq!(scratch_ws.branch, None);

        assert_eq!(
            Workspace::from_hook_payload(&json!({ "cwd": "file:///tmp" })),
            None
        );
        assert_eq!(
            Workspace::from_hook_payload(&json!({
                "workspacePaths": [format!("file://{}", nested.to_string_lossy())]
            })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );

        assert_eq!(
            Workspace::from_ref(&format!("file://{}", nested.to_string_lossy()), None),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );
        assert_eq!(Workspace::from_ref("file:///tmp", None), None);

        assert_eq!(
            Workspace::from_hook_payload(&json!({
                "cwd": nested.to_string_lossy(),
                "workspace": "/other/dir"
            })),
            Some(Workspace {
                name: "superaligned".to_owned(),
                path: Some(nested.to_string_lossy().into_owned()),
                branch: None,
            })
        );

        assert!(!is_strict_subdir(
            "/nonexistent/atlas",
            "/nonexistent/atlas/apps/.."
        ));
        assert!(!is_strict_subdir(
            "/nonexistent/atlas",
            "/nonexistent/atlas/apps/../../other"
        ));
        assert!(is_strict_subdir(
            "/nonexistent/atlas",
            "/nonexistent/atlas/./apps/web"
        ));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn subagent_scope_task_isolation_and_role_matching() {
        let bare = SessionScope::from_value(
            &json!({"session_id": "oc-dm", "agent_id": "main"}),
            Some("oc-dm"),
        )
        .unwrap_or_else(|| panic!("expected scope"));
        assert!(!bare.is_subagent);

        let parented = SessionScope::from_value(
            &json!({"conversationId": "c1", "parentConversationId": "p1", "agent_type": "Reviewer"}),
            Some("c1"),
        )
        .unwrap_or_else(|| panic!("expected parented scope"));
        assert!(parented.is_subagent);
        assert_eq!(parented.parent_session_id.as_deref(), Some("p1"));
        assert_eq!(parented.agent_type.as_deref(), Some("Reviewer"));

        let sessions = Sessions::default();
        sessions.record_child_agent("parent-1", Some("child-1"), Some("reviewer"));
        assert!(!sessions.is_subagent("parent-1"));
        assert!(sessions.is_subagent("child-1"));
        assert_eq!(sessions.agent_role("child-1").as_deref(), Some("reviewer"));

        let src = vec!["sess-src".to_owned()];
        assert!(admits_task_scope(None, Some("other"), &src, "sess-a"));
        assert!(admits_task_scope(
            Some("task"),
            Some("sess-a"),
            &[],
            "sess-a"
        ));
        assert!(admits_task_scope(Some("task"), None, &src, "sess-src"));
        assert!(!admits_task_scope(
            Some("task"),
            Some("sess-a"),
            &src,
            "sess-b"
        ));
        assert!(!admits_task_scope(Some("task"), None, &[], "sess-b"));
        assert!(!admits_task_scope(Some("task"), Some("sess-a"), &[], ""));

        let tags = vec!["ROLE:reviewer".to_owned()];
        assert!(admits_role_for(&tags, Some("af8a"), Some("Reviewer")));
        assert!(admits_role_for(&tags, Some("role:reviewer"), None));
        assert!(admits_role_for(&tags, None, Some("ROLE:Reviewer")));
        assert!(!admits_role_for(&tags, Some("af8a"), Some("builder")));
        assert!(!admits_role_for(&tags, None, None));

        let utf8_tags = vec!["日本語".to_owned(), "ab🚀c".to_owned()];
        assert!(admits_role_for(&utf8_tags, None, None));
        assert!(admits_role_for(&["role:".to_owned()], None, None));
        assert!(!admits_role_for(&tags, Some("role:"), None));

        assert_eq!(
            SessionScope::from_value(&json!({"role": "user"}), Some("plain-1")),
            None
        );
        let child_evt = SessionScope::from_value(
            &json!({"session_id": "parent", "agent_id": "a1", "agent_type": "reviewer"}),
            Some("parent"),
        )
        .unwrap_or_else(|| panic!("expected scope"));
        assert!(!child_evt.is_subagent);
        assert_eq!(child_evt.agent_type.as_deref(), Some("reviewer"));
    }

    #[test]
    fn error_signature_normalizes_volatiles_and_is_bounded_per_session() {
        let s1 = error_signature(
            "Bash",
            "2026-11-22T19:44:22Z failed at /tmp/run-1111/build.rs:12:4 after 120ms id=a1b2c3d4-e5f6-7890-abcd-ef1234567890 sha=deadbeef0123",
        );
        let s2 = error_signature(
            "bash",
            "2026-11-23T08:01:02Z failed at /tmp/run-2222/build.rs:99:18 after 45ms id=11111111-2222-3333-4444-555555555555 sha=0x99887766",
        );
        let s3 = error_signature("bash", "error[E0308]: mismatched types in src/lib.rs:12:4:");
        let s4 = error_signature(
            "bash",
            "error[E0308]: mismatched types in src/lib.rs:99:18:",
        );
        let s5 = error_signature("bash", "error[E0425]: cannot find value in src/lib.rs");
        assert_eq!(s1, s2);
        assert_eq!(s3, s4);
        assert_ne!(s1, s3);
        assert_ne!(s3, s5);

        let sessions = Sessions::default();
        assert!(sessions.record_error_signature("s1", s1));
        assert!(!sessions.record_error_signature("s1", s2));
        assert!(sessions.record_error_signature("s2", s1));
        for i in 0..MAX_ERROR_SIGNATURES {
            let _ = sessions.record_error_signature("s1", i as u64 + 1);
        }
        assert!(sessions.record_error_signature("s1", s1));
        sessions.clear_injected("s1");
        assert!(sessions.record_error_signature("s1", 1));
    }

    #[test]
    fn pending_failure_queue_checks_context_generation_caps_single_batch_and_clears() {
        let sessions = Sessions::default();
        let scope_a = crate::curator::CuratorScope {
            graph: "g1".to_owned(),
            workspace: Some("alpha".to_owned()),
            isolated_group_ws: None,
        };
        let scope_b = crate::curator::CuratorScope {
            graph: "g1".to_owned(),
            workspace: Some("beta".to_owned()),
            isolated_group_ws: None,
        };
        let ctx = |scope: &crate::curator::CuratorScope,
                   space: Option<&str>,
                   agent_id: Option<&str>,
                   agent_type: Option<&str>| PendingFailureContext {
            scope: scope.clone(),
            space: space.map(str::to_owned),
            agent_id: agent_id.map(str::to_owned),
            agent_type: agent_type.map(str::to_owned),
        };
        let make_mem = |id: &str, c: &PendingFailureContext| PendingFailureItem {
            item: superaligned::aclp::ContextItem::with_id(id.to_owned(), format!("hint {id}")),
            kind: PendingFailureKind::Memory { score: Some(1.0) },
            fingerprint: 1,
            context: c.clone(),
        };
        let make_pb = |id: &str, c: &PendingFailureContext| PendingFailureItem {
            item: superaligned::aclp::ContextItem::with_id(id.to_owned(), format!("pb {id}")),
            kind: PendingFailureKind::Playbook {
                summary: format!("summary {id}"),
            },
            fingerprint: 1,
            context: c.clone(),
        };

        let ctx_a = ctx(&scope_a, None, None, None);
        let ctx_b = ctx(&scope_b, None, None, None);
        let ctx_team = ctx(&scope_a, Some("team"), None, None);
        let ctx_other_space = ctx(&scope_a, Some("other"), None, None);
        let ctx_reviewer = ctx(&scope_a, Some("team"), Some("a1"), Some("reviewer"));
        let ctx_builder = ctx(&scope_a, Some("team"), Some("a1"), Some("builder"));

        sessions.set_workspace("s1", Workspace::from_ref("file:///w/alpha", Some("alpha")));
        let gen0 = sessions.failure_generation("s1");
        let mut oversized = vec![make_pb("pb-0", &ctx_a), make_pb("pb-1", &ctx_a)];
        oversized.extend((0..20).map(|i| make_mem(&format!("m{i}"), &ctx_a)));
        assert!(sessions.queue_pending_failure_recalls("s1", gen0, &ctx_a, oversized));
        let drained = sessions.drain_pending_failure_recalls("s1", &ctx_a);
        assert_eq!(drained.len(), MAX_PENDING_FAILURE_RECALLS);
        assert_eq!(drained[0].item.id.as_deref(), Some("pb-0"));
        assert_eq!(drained[1].item.id.as_deref(), Some("pb-1"));
        assert_eq!(drained[2].item.id.as_deref(), Some("m0"));
        assert_eq!(drained[15].item.id.as_deref(), Some("m13"));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_a)
                .is_empty()
        );

        sessions.set_space("s1", "team");
        assert!(!sessions.queue_pending_failure_recalls(
            "s1",
            gen0,
            &ctx_team,
            [make_mem("stale", &ctx_team)]
        ));
        let gen_team = sessions.failure_generation("s1");
        assert!(sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_team,
            [make_mem("m-a", &ctx_team)]
        ));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_b)
                .is_empty()
        );

        assert!(sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_team,
            [make_mem("m-sp", &ctx_team)]
        ));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_other_space)
                .is_empty()
        );

        sessions.merge_scope(
            "s1",
            Some(SessionScope {
                agent_id: Some("a1".to_owned()),
                agent_type: Some("reviewer".to_owned()),
                ..SessionScope::default()
            }),
        );
        assert!(sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_reviewer,
            [make_mem("m-role", &ctx_reviewer)]
        ));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_builder)
                .is_empty()
        );
        assert!(!sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_builder,
            [make_mem("m-wrong", &ctx_builder)]
        ));

        assert!(sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_reviewer,
            [make_mem("m-clr", &ctx_reviewer)]
        ));
        sessions.clear_injected("s1");
        assert_ne!(sessions.failure_generation("s1"), gen_team);
        assert!(!sessions.queue_pending_failure_recalls(
            "s1",
            gen_team,
            &ctx_reviewer,
            [make_mem("m-after-clr", &ctx_reviewer)]
        ));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_reviewer)
                .is_empty()
        );

        let gen_after_clr = sessions.failure_generation("s1");
        assert!(sessions.queue_pending_failure_recalls(
            "s1",
            gen_after_clr,
            &ctx_reviewer,
            [make_mem("m-end", &ctx_reviewer)]
        ));
        sessions.end("s1");
        assert!(!sessions.queue_pending_failure_recalls(
            "s1",
            gen_after_clr,
            &ctx_reviewer,
            [make_mem("m-resurrect", &ctx_reviewer)]
        ));
        assert!(!sessions.contains("s1"));
        assert!(
            sessions
                .drain_pending_failure_recalls("s1", &ctx_reviewer)
                .is_empty()
        );

        sessions.set_workspace("s2", Workspace::from_ref("file:///w/alpha", Some("alpha")));
        let gen2 = sessions.failure_generation("s2");
        assert!(sessions.queue_pending_failure_recalls(
            "s2",
            gen2,
            &ctx_a,
            [make_mem("m-dup", &ctx_a)]
        ));
        assert!(sessions.queue_pending_failure_recalls(
            "s2",
            gen2,
            &ctx_a,
            [make_mem("m-dup", &ctx_a)]
        ));
        let deduped = sessions.drain_pending_failure_recalls("s2", &ctx_a);
        assert_eq!(deduped.len(), 1);
    }

    #[test]
    fn persisted_dedup_survives_reopen_prunes_48h_and_recovers_from_corrupt_file() {
        let dir = std::env::temp_dir().join(format!("sa-session-dedup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let t0 = 1_700_000_000_i64;
        let path = dir.join(DEDUP_FILE);

        {
            let sessions = Sessions::open_at(&dir, t0);
            sessions.next_turn("s-live");
            sessions.mark_injected_at("s-live", [("mem-1".to_owned(), 42, Some(0.9))], t0);
            sessions.next_turn("s-live");
            assert_eq!(sessions.record_pretool_injection("s-live"), 1);
            assert_eq!(sessions.record_pretool_injection("s-live"), 2);
            sessions.mark_injected_at(
                "s-old",
                [("mem-old".to_owned(), 7, Some(1.0))],
                t0 - DEDUP_TTL_SECS,
            );
        }

        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        {
            let reopened = Sessions::open_at(&dir, t0 + 3600);
            assert!(reopened.was_injected("s-live", "mem-1"));
            assert!(!reopened.was_injected("s-old", "mem-old"));
            assert!(reopened.injected_changed("s-live", "mem-1", 99));
            assert!(!reopened.injected_changed("s-live", "mem-1", 42));
            assert!(reopened.injected_score_allows_reshow("s-live", "mem-1", Some(1.2)));
            assert!(!reopened.injected_score_allows_reshow("s-live", "mem-1", Some(1.0)));
            assert_eq!(reopened.pretool_injections("s-live"), 2);
            assert!(reopened.injected_ids("s-live", 2).contains("mem-1"));
            assert!(!reopened.injected_ids("s-live", 1).contains("mem-1"));
            reopened.clear_injected("s-live");
        }

        {
            let after_clear = Sessions::open_at(&dir, t0 + 7200);
            assert!(!after_clear.was_injected("s-live", "mem-1"));
            assert_eq!(after_clear.pretool_injections("s-live"), 2);
            after_clear.end("s-live");
        }

        {
            let after_end = Sessions::open_at(&dir, t0 + 7200);
            assert_eq!(after_end.pretool_injections("s-live"), 0);
            assert!(!after_end.was_injected("s-live", "mem-1"));
        }

        let boundary = Sessions::open_at(&dir, t0);
        boundary.mark_injected_at("s-ttl", [("m-ttl".to_owned(), 1, None)], t0);
        drop(boundary);
        let still_alive = Sessions::open_at(&dir, t0 + DEDUP_TTL_SECS - 1);
        assert!(still_alive.was_injected("s-ttl", "m-ttl"));
        drop(still_alive);
        let expired = Sessions::open_at(&dir, t0 + DEDUP_TTL_SECS);
        assert!(!expired.was_injected("s-ttl", "m-ttl"));

        std::fs::write(&path, "{not valid json").unwrap_or_else(|e| panic!("{e}"));
        let recovered = Sessions::open_at(&dir, t0);
        assert!(!recovered.was_injected("s-ttl", "m-ttl"));
        recovered.mark_injected_at("s-ok", [("m-ok".to_owned(), 3, None)], t0);
        drop(recovered);
        let reloaded = Sessions::open_at(&dir, t0);
        assert!(reloaded.was_injected("s-ok", "m-ok"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sessions_cap_evicts_oldest_without_clearing_active_entries() {
        let dir = std::env::temp_dir().join(format!("sa-session-cap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let now = now_unix();
        let base = now - (SESSIONS as i64 + 60);
        let mut persisted = HashMap::new();
        for i in 0..SESSIONS {
            persisted.insert(
                format!("s-{i}"),
                PersistedSession {
                    updated_at: base + i as i64,
                    turn: 1,
                    pretool_injections: 0,
                    injected: vec![PersistedInjected {
                        id: format!("m-{i}"),
                        turn: 0,
                        fingerprint: 1,
                        score: None,
                    }],
                },
            );
        }
        persisted.insert(
            "s-zero".to_owned(),
            PersistedSession {
                updated_at: 0,
                turn: 1,
                pretool_injections: 0,
                injected: vec![PersistedInjected {
                    id: "m-zero".to_owned(),
                    turn: 0,
                    fingerprint: 1,
                    score: None,
                }],
            },
        );
        persisted.insert(
            "s-overflow".to_owned(),
            PersistedSession {
                updated_at: base - 10,
                turn: 1,
                pretool_injections: 0,
                injected: vec![PersistedInjected {
                    id: "m-overflow".to_owned(),
                    turn: 0,
                    fingerprint: 1,
                    score: None,
                }],
            },
        );
        write_persisted(
            &dir.join(DEDUP_FILE),
            &PersistedState {
                sessions: persisted,
            },
        );

        let sessions = Sessions::open_at(&dir, now);
        assert!(!sessions.contains("s-zero"));
        assert!(!sessions.contains("s-overflow"));
        assert!(sessions.contains("s-0"));
        assert!(sessions.contains(&format!("s-{}", SESSIONS - 1)));

        sessions.set_harness("s-active", Some("claude-code"));
        assert!(!sessions.contains("s-0"));
        assert!(sessions.contains("s-1"));
        assert!(sessions.contains("s-active"));

        sessions.mark_injected_at("s-new", [("m-new".to_owned(), 1, None)], now);
        assert!(!sessions.contains("s-1"));
        assert!(sessions.contains("s-active"));
        assert!(sessions.contains("s-new"));
        assert!(sessions.was_injected("s-new", "m-new"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
