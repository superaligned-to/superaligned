//! What a harness session last asked and where it runs, so a follow-up such as
//! "keep going" recalls from the work instead of from its own few words.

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

/// The repository or directory a session works in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Workspace {
    pub name: String,
    pub branch: Option<String>,
}

fn base(path: &str) -> Option<&str> {
    path.rsplit('/').find(|part| !part.is_empty())
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl Workspace {
    /// From an `input.submitted` `structuredContent` of `{cwd, root, repo, branch, date}`.
    #[must_use]
    pub(super) fn from_structured(v: &Value) -> Option<Self> {
        let name = field(v, "repo").or_else(|| field(v, "cwd").and_then(base))?;

        Some(Self {
            name: name.to_owned(),
            branch: field(v, "branch").map(str::to_owned),
        })
    }

    /// From a `workspace.changed` reference: its name, else the last segment of its URI.
    #[must_use]
    pub(super) fn from_ref(uri: &str, name: Option<&str>) -> Option<Self> {
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .or_else(|| base(uri))?;

        Some(Self {
            name: name.to_owned(),
            branch: None,
        })
    }
}

/// A prompt with fewer than two words that carry meaning: "keep going", "ok, continue".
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
    last: Option<String>,
}

#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<String, Session>>);

impl Sessions {
    fn with<T>(&self, id: &str, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        // shortcut: a full table starts over, harnesses end sessions long before 1024 run at once.
        if map.len() >= SESSIONS && !map.contains_key(id) {
            map.clear();
        }

        f(map.entry(id.to_owned()).or_default())
    }

    /// Sets where `id` runs; `None` forgets it.
    pub(super) fn set_workspace(&self, id: &str, workspace: Option<Workspace>) {
        self.with(id, |s| s.workspace = workspace);
    }

    /// The name of the repository or directory `id` works in, if known.
    pub(super) fn workspace(&self, id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)?
            .workspace
            .as_ref()
            .map(|w| w.name.clone())
    }

    pub(super) fn end(&self, id: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    /// The recall query for `prompt`: the session's last meaningful prompt goes first when
    /// this one says little, and the workspace name and branch close it.
    pub(super) fn query(&self, id: &str, prompt: &str, workspace: Option<Workspace>) -> String {
        self.with(id, |s| {
            if workspace.is_some() {
                s.workspace = workspace;
            }

            let mut query = match (&s.last, low_info(prompt)) {
                (Some(prev), true) => format!("{prev}\n{prompt}"),
                (_, true) => prompt.to_owned(),
                (_, false) => {
                    s.last = Some(prompt.to_owned());
                    prompt.to_owned()
                }
            };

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
                branch: Some("main".to_owned())
            })
        );

        let bare = json!({"cwd": "/tmp/scratch/", "date": "2026-11-10"});

        assert_eq!(
            Workspace::from_structured(&bare).map(|w| w.name),
            Some("scratch".to_owned())
        );
        assert_eq!(Workspace::from_structured(&json!({})), None);
        assert_eq!(
            Workspace::from_ref("file:///w/atlas", None).map(|w| w.name),
            Some("atlas".to_owned())
        );
    }

    #[test]
    fn a_follow_up_recalls_with_the_last_meaningful_prompt_and_the_workspace() {
        let sessions = Sessions::default();

        assert_eq!(sessions.query("s", "keep going", None), "keep going");

        sessions.set_workspace("s", Workspace::from_ref("file:///w/atlas", None));

        assert_eq!(
            sessions.query("s", "fix the flaky stem test", None),
            "fix the flaky stem test\natlas"
        );
        assert_eq!(
            sessions.query("s", "keep going", None),
            "fix the flaky stem test\nkeep going\natlas"
        );

        sessions.end("s");

        assert_eq!(sessions.query("s", "continue", None), "continue");
    }
}
