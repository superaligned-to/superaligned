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
        {
            let name = field(v, "repo").or_else(|| base(root))?;
            return Some(Self {
                name: name.to_owned(),
                path: Some(root.to_owned()),
                branch,
            });
        }
        if let Some(dir) = field(v, "project_dir").or_else(|| field(v, "projectDir")) {
            let name = field(v, "repo").or_else(|| base(dir))?;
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
}

#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<String, Session>>);

impl Sessions {
    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        if map.len() >= SESSIONS && !map.contains_key(id) {
            map.clear();
        }

        f(map.entry(id.to_owned()).or_default())
    }

    pub(super) fn set_workspace(&self, id: &str, workspace: Option<Workspace>) {
        self.with(id, |s| s.workspace = workspace);
    }

    pub(super) fn workspace(&self, id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)?
            .workspace
            .as_ref()
            .map(|w| w.name.clone())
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

            if let Some(w) = &s.workspace {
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
}
