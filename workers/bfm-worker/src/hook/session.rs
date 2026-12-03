use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

const SESSIONS: usize = 1024;

const FILLER: [&str; 36] = [
    "again", "alright", "and", "anything", "carry", "continue", "doing", "done", "else", "going",
    "good", "great", "just", "keep", "next", "now", "okay", "please", "proceed", "right", "same",
    "still", "sure", "thank", "thanks", "that", "the", "then", "this", "what", "whatever", "with",
    "yeah", "yes", "you", "your",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Workspace {
    pub name: String,
    pub path: Option<String>,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionScope {
    pub agent_id: Option<String>,
    pub channel: Option<String>,
    pub chat_type: Option<String>,
    pub is_group: bool,
    pub peer: Option<String>,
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
                channel: None,
                chat_type: (second.eq_ignore_ascii_case("main")).then(|| "dm".to_owned()),
                is_group: false,
                peer: None,
            });
        };
        let chat_type = normalize_chat_type(third)?;
        if !matches!(chat_type.as_str(), "dm" | "group" | "channel") {
            return Some(Self {
                agent_id: Some(agent_id.to_owned()),
                channel: Some(second.to_owned()),
                chat_type: None,
                is_group: false,
                peer: None,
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
            channel: Some(second.to_owned()),
            chat_type: Some(chat_type),
            is_group,
            peer,
        })
    }

    #[must_use]
    pub fn from_value(v: &Value, fallback_session_id: Option<&str>) -> Option<Self> {
        let key_source = field(v, "sessionKey")
            .or_else(|| field(v, "session_key"))
            .or_else(|| field(v, "sessionId"))
            .or_else(|| field(v, "session_id"))
            .or(fallback_session_id);
        let parsed = key_source.and_then(Self::from_session_key);

        let explicit_agent = field(v, "agentId").or_else(|| field(v, "agent_id"));
        let explicit_channel = field(v, "channel")
            .or_else(|| field(v, "channelId"))
            .or_else(|| field(v, "channel_id"));
        let explicit_chat_type = field(v, "chatType")
            .or_else(|| field(v, "chat_type"))
            .and_then(normalize_chat_type);
        let explicit_group_id = field(v, "groupId").or_else(|| field(v, "group_id"));
        let explicit_peer = field(v, "peer")
            .or_else(|| field(v, "peerId"))
            .or_else(|| field(v, "peer_id"))
            .or(explicit_group_id);
        let explicit_is_group = v
            .get("isGroup")
            .or_else(|| v.get("is_group"))
            .and_then(Value::as_bool);

        let agent_id = explicit_agent
            .map(str::to_owned)
            .or_else(|| parsed.as_ref().and_then(|p| p.agent_id.clone()));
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
        if agent_id.is_none()
            && channel.is_none()
            && chat_type.is_none()
            && peer.is_none()
            && !is_group
        {
            return None;
        }
        Some(Self {
            agent_id,
            channel,
            chat_type,
            is_group,
            peer,
        })
    }

    pub fn merge(&mut self, incoming: Self) {
        if let Some(a) = incoming.agent_id {
            self.agent_id = Some(a);
        }
        if let Some(c) = incoming.channel {
            self.channel = Some(c);
        }
        if let Some(ct) = incoming.chat_type {
            self.chat_type = Some(ct);
        }
        if let Some(p) = incoming.peer {
            self.peer = Some(p);
        }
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
    if let Some(agent_id) = scope.and_then(|sc| sc.agent_id.as_deref()) {
        return Some(format!("openclaw:dm:{agent_id}"));
    }
    None
}

fn base(path: &str) -> Option<&str> {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty())
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn uri_to_path(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if parsed.scheme() == "file" {
            if let Ok(path) = parsed.to_file_path() {
                return Some(path.to_string_lossy().into_owned());
            }
            let raw_path = parsed.path();
            if !raw_path.is_empty() {
                return Some(raw_path.to_owned());
            }
        }
        return None;
    }
    Some(trimmed.to_owned())
}

impl Workspace {
    #[must_use]
    pub(super) fn from_structured(v: &Value) -> Option<Self> {
        let path = field(v, "cwd")
            .or_else(|| field(v, "root"))
            .map(str::to_owned);
        let name = field(v, "repo").or_else(|| path.as_deref().and_then(base))?;

        Some(Self {
            name: name.to_owned(),
            path,
            branch: field(v, "branch").map(str::to_owned),
        })
    }

    #[must_use]
    pub(super) fn from_ref(uri: &str, name: Option<&str>) -> Option<Self> {
        let path = uri_to_path(uri);
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .or_else(|| path.as_deref().and_then(base))
            .or_else(|| base(uri))?;

        Some(Self {
            name: name.to_owned(),
            path,
            branch: None,
        })
    }

    #[must_use]
    pub(super) fn from_hook_payload(v: &Value) -> Option<Self> {
        if let Some(ws) = Self::from_structured(v) {
            return Some(ws);
        }
        let branch = field(v, "branch").map(str::to_owned);
        if let Some(root) = v
            .get("workspace_roots")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find_map(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(name) = field(v, "repo").or_else(|| base(root))
        {
            return Some(Self {
                name: name.to_owned(),
                path: Some(root.to_owned()),
                branch,
            });
        }
        for key in [
            "project_dir",
            "projectDir",
            "workspaceDir",
            "directory",
            "working_directory",
            "workingDirectory",
        ] {
            if let Some(dir) = field(v, key)
                && let Some(name) = field(v, "repo").or_else(|| base(dir))
            {
                return Some(Self {
                    name: name.to_owned(),
                    path: Some(dir.to_owned()),
                    branch,
                });
            }
        }
        if let Some(tool_info) = v.get("tool_info").filter(|ti| ti.is_object())
            && let Some(dir) = field(tool_info, "cwd")
            && let Some(name) = field(v, "repo").or_else(|| base(dir))
        {
            return Some(Self {
                name: name.to_owned(),
                path: Some(dir.to_owned()),
                branch,
            });
        }
        if let Some(raw_ws) = v.get("workspace") {
            if let Some(s) = raw_ws.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let is_path = s.contains('/') || s.contains('\\');
                let name = if is_path { base(s)? } else { s };
                return Some(Self {
                    name: name.to_owned(),
                    path: is_path.then(|| s.to_owned()),
                    branch,
                });
            }
            if raw_ws.is_object() {
                if let Some(ws) = Self::from_structured(raw_ws) {
                    return Some(ws);
                }
                if let Some(uri) = field(raw_ws, "uri").or_else(|| field(raw_ws, "path")) {
                    return Self::from_ref(uri, field(raw_ws, "name"));
                }
                if let Some(name) = field(raw_ws, "name") {
                    return Some(Self {
                        name: name.to_owned(),
                        path: None,
                        branch,
                    });
                }
            }
        }
        None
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

#[derive(Default)]
struct Session {
    workspace: Option<Workspace>,
    scope: Option<SessionScope>,
    last_turn: Option<(String, String)>,
}

#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<String, Session>>);

impl Sessions {
    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        if map.len() >= SESSIONS && !map.contains_key(id) {
            map.clear();
        }

        let entry = map.entry(id.to_owned()).or_default();
        if entry.scope.is_none()
            && let Some(parsed) = SessionScope::from_session_key(id)
        {
            entry.scope = Some(parsed);
        }
        f(entry)
    }

    pub(super) fn set_workspace(&self, id: &str, workspace: Option<Workspace>) {
        self.with(id, |s| s.workspace = workspace);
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

    pub(super) fn effective_workspace(&self, id: &str) -> Option<String> {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (ws, mut scope) = match map.get(id) {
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
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)?
            .workspace
            .as_ref()?
            .path
            .clone()
    }

    pub(super) fn agent_id(&self, id: &str) -> Option<String> {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get(id) {
            Some(s) => s.scope.as_ref().and_then(|sc| sc.agent_id.clone()),
            None => SessionScope::from_session_key(id).and_then(|sc| sc.agent_id),
        }
    }

    pub(super) fn is_group(&self, id: &str) -> bool {
        let map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match map.get(id) {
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

    pub(super) fn end(&self, id: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    pub(super) fn query(&self, id: &str, prompt: &str, workspace: Option<Workspace>) -> String {
        self.with(id, |s| {
            if workspace.is_some() {
                s.workspace = workspace;
            }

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
    fn a_recall_query_is_the_prompt_and_the_workspace() {
        let sessions = Sessions::default();
        sessions.set_workspace("s", Workspace::from_ref("file:///w/atlas", None));
        assert_eq!(
            sessions.query("s", "fix the flaky stem test", None),
            "fix the flaky stem test\natlas"
        );
        assert_eq!(sessions.workspace_path("s").as_deref(), Some("/w/atlas"));
        sessions.end("s");
        assert_eq!(
            sessions.query("s", "fix the flaky stem test", None),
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
            sessions.query("agent:main:whatsapp:group:99@g.us", "dinner plans?", None),
            "dinner plans?"
        );
    }
}
