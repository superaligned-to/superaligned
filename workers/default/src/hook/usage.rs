use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use aclp::events::ModelFinishedParams;
use serde_json::{Map, Value, json};
use superaligned::EmitEvent;

use super::{COMMAND_KEYS, Hooks, arg, is_read_only_shell_command, is_shell_tool};

pub const SESSION_USAGE_KIND: &str = "session.usage";
const MAX_SESSIONS: usize = 512;

const EXPLORE_TOOLS: &[&str] = &[
    "read",
    "grep",
    "glob",
    "ls",
    "list",
    "find",
    "search",
    "view",
    "read_file",
    "read_many_files",
    "read_multiple_files",
    "list_dir",
    "list_directory",
    "list_files",
    "glob_file_search",
    "file_search",
    "find_files",
    "find_by_name",
    "grep_search",
    "codebase_search",
    "search_files",
    "search_file_content",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "open_file",
    "fs_read",
    "notebookread",
    "lsp",
];

const EDIT_TOOLS: &[&str] = &[
    "write",
    "edit",
    "multiedit",
    "multi_edit",
    "apply_patch",
    "applypatch",
    "patch",
    "apply_diff",
    "write_file",
    "write_to_file",
    "write_code",
    "replace",
    "str_replace",
    "strreplace",
    "str_replace_editor",
    "str-replace-editor",
    "str_replace_based_edit_tool",
    "text_editor",
    "file_editor",
    "create",
    "create_file",
    "create_new_file",
    "edit_file",
    "edit_existing_file",
    "replace_in_file",
    "replace_file_content",
    "multi_replace_file_content",
    "replace_string_in_file",
    "insert_edit_into_file",
    "insert_content",
    "search_and_replace",
    "single_find_and_replace",
    "fs_write",
    "save-file",
    "notebookedit",
    "delete_file",
    "remove-files",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolClass {
    Explore,
    Edit,
    Other,
}

fn shell_command(args: Option<&Value>) -> Option<String> {
    let args = args?;
    COMMAND_KEYS.iter().find_map(|k| match args.get(*k)? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let words: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
            match words.as_slice() {
                [_, flag, .., last] if matches!(*flag, "-c" | "-lc") => Some((*last).to_owned()),
                _ => Some(words.join(" ")),
            }
        }
        _ => None,
    })
}

#[must_use]
pub fn classify_tool(name: &str, args: Option<&Value>) -> ToolClass {
    let lower = name.trim().to_ascii_lowercase();
    let base = lower.rsplit("__").next().unwrap_or(&lower);
    if is_shell_tool(&lower) || is_shell_tool(base) {
        let Some(cmd) = shell_command(args) else {
            return ToolClass::Other;
        };
        if cmd.trim_start().starts_with("apply_patch") {
            return ToolClass::Edit;
        }
        if is_read_only_shell_command(&cmd) {
            return ToolClass::Explore;
        }
        return ToolClass::Other;
    }
    if EDIT_TOOLS.contains(&base) {
        if matches!(arg(args, "command"), Some("view")) {
            return ToolClass::Explore;
        }
        return ToolClass::Edit;
    }
    if EXPLORE_TOOLS.contains(&base) {
        return ToolClass::Explore;
    }
    ToolClass::Other
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Tokens {
    fn add(&mut self, o: Self) {
        self.input += o.input;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.output += o.output;
    }
}

fn tokens_of(params: &ModelFinishedParams) -> Option<Tokens> {
    let u = params.usage.as_ref()?;
    let n = |v: &Option<serde_json::Number>| v.as_ref().and_then(|x| x.as_u64()).unwrap_or(0);
    let total = n(&u.input_tokens);
    let cache_read = n(&u.cached_input_tokens);
    let cache_write = super::model_outcome_structured(&params.outcome)
        .and_then(|v| v.get("cacheWriteInputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(Tokens {
        input: total.saturating_sub(cache_read).saturating_sub(cache_write),
        cache_read,
        cache_write,
        output: n(&u.output_tokens),
    })
}

#[derive(Default)]
struct SessionUsage {
    seq: u64,
    started: Option<Instant>,
    started_at: Option<String>,
    turns: u64,
    tool_calls: u64,
    exploration: u64,
    edits: u64,
    failed: u64,
    acted: bool,
    first_action_ms: Option<u64>,
    model: Option<String>,
    tokens: Option<Tokens>,
    turn_calls: HashMap<String, Tokens>,
    dirty: bool,
}

impl SessionUsage {
    fn act(&mut self) {
        if self.acted {
            return;
        }
        self.acted = true;
        self.first_action_ms = self
            .started
            .map(|s| u64::try_from(s.elapsed().as_millis()).unwrap_or(u64::MAX));
    }

    fn fold_turn(&mut self) {
        for (_, t) in self.turn_calls.drain() {
            self.tokens.get_or_insert_default().add(t);
        }
    }

    fn total_tokens(&self) -> Option<Tokens> {
        if self.tokens.is_none() && self.turn_calls.is_empty() {
            return None;
        }
        let mut total = self.tokens.unwrap_or_default();
        for t in self.turn_calls.values() {
            total.add(*t);
        }
        Some(total)
    }

    fn payload(&self, harness: Option<String>) -> Map<String, Value> {
        let tokens = self.total_tokens().map_or(Value::Null, |t| {
            json!({
                "input": t.input,
                "cacheRead": t.cache_read,
                "cacheWrite": t.cache_write,
                "output": t.output,
            })
        });
        let Value::Object(map) = json!({
            "harness": harness,
            "model": self.model,
            "startedAt": self.started_at,
            "turns": self.turns,
            "toolCalls": self.tool_calls,
            "explorationCalls": self.exploration,
            "edits": self.edits,
            "failedToolCalls": self.failed,
            "timeToFirstActionMs": self.first_action_ms,
            "tokens": tokens,
        }) else {
            return Map::new();
        };
        map
    }
}

#[derive(Default)]
pub struct UsageTracker {
    inner: Mutex<(u64, HashMap<String, SessionUsage>)>,
}

impl UsageTracker {
    fn with<R>(&self, session: &str, f: impl FnOnce(&mut SessionUsage) -> R) -> R {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let (seq, map) = &mut *guard;
        *seq += 1;
        if !map.contains_key(session) && map.len() >= MAX_SESSIONS {
            let oldest = map
                .iter()
                .min_by_key(|(_, s)| s.seq)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                map.remove(&k);
            }
        }
        let entry = map.entry(session.to_owned()).or_default();
        entry.seq = *seq;
        entry.dirty = true;
        f(entry)
    }

    pub fn prompt(&self, session: &str) {
        self.with(session, |s| {
            s.fold_turn();
            s.turns += 1;
            if s.started.is_none() {
                s.started = Some(Instant::now());
                s.started_at = Some(chrono::Utc::now().to_rfc3339());
            }
        });
    }

    pub fn tool(&self, session: &str, name: &str, args: Option<&Value>, failed: bool) {
        let class = classify_tool(name, args);
        self.with(session, |s| {
            s.tool_calls += 1;
            if failed {
                s.failed += 1;
            }
            match class {
                ToolClass::Explore if !s.acted => s.exploration += 1,
                ToolClass::Edit => {
                    s.edits += 1;
                    s.act();
                }
                _ => {}
            }
        });
    }

    pub fn model(&self, session: &str, params: &ModelFinishedParams, answered: bool) {
        let tokens = tokens_of(params);
        if tokens.is_none() && !answered {
            return;
        }
        self.with(session, |s| {
            if let Some(m) = params
                .model
                .as_ref()
                .map(|m| m.name.trim())
                .filter(|m| !m.is_empty())
            {
                s.model = Some(m.to_owned());
            }
            if let Some(t) = tokens {
                match params.model_call_id.as_deref() {
                    Some(id) => {
                        s.turn_calls.insert(id.to_owned(), t);
                    }
                    None => s.tokens.get_or_insert_default().add(t),
                }
            }
            if answered {
                s.act();
            }
        });
    }

    pub fn answered(&self, session: &str) {
        self.with(session, SessionUsage::act);
    }

    pub fn snapshot(
        &self,
        session: &str,
        harness: Option<String>,
        end: bool,
    ) -> Option<Map<String, Value>> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let map = &mut guard.1;
        let s = map.get_mut(session)?;
        let out = s.dirty.then(|| s.payload(harness));
        s.dirty = false;
        if end {
            map.remove(session);
        }
        out
    }
}

#[must_use]
pub fn is_main_reply(harness: Option<&str>, agent_id: Option<&str>) -> bool {
    agent_id.is_none() || harness != Some("claude-code")
}

impl Hooks {
    pub(super) fn is_main_reply(&self, session: &str, params: &ModelFinishedParams) -> bool {
        is_main_reply(
            self.sessions.harness(session).as_deref(),
            params.agent_id.as_deref(),
        )
    }

    pub(super) fn emit_usage(&self, session: &str, end: bool) {
        let Some(mut payload) = self
            .usage
            .snapshot(session, self.sessions.harness(session), end)
        else {
            return;
        };
        if let Some(holdout) = self.holdout(session) {
            payload.insert("holdout".to_owned(), Value::Bool(holdout));
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let scope = self.resolve_recall_scope(session);
        let mut ev = EmitEvent::new(SESSION_USAGE_KIND)
            .session_key(session)
            .payload(payload.into_iter().collect());
        if let Some(ws) = scope.workspace {
            ev = ev.workspace(ws);
        }
        if let Some(agent) = self.sessions.agent_id(session) {
            ev = ev.agent(agent);
        }
        let client = crate::telemetry::attach_traceparent(&self.client);
        handle.spawn(async move {
            if let Err(e) = client.graphs().emit_event(&scope.graph, &ev).await {
                eprintln!("superaligned-worker: session usage: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use aclp::events::{ModelCompletion, ModelOutput, ModelRef, Usage};
    use serde_json::Number;

    use super::*;

    fn usage(
        id: Option<&str>,
        input: u64,
        cached: u64,
        write: u64,
        output: u64,
    ) -> ModelFinishedParams {
        ModelFinishedParams {
            session_id: "s".to_owned(),
            run_id: None,
            agent_id: None,
            model: Some(ModelRef {
                name: "claude-opus-4-5".to_owned(),
                provider: None,
            }),
            model_call_id: id.map(str::to_owned),
            outcome: ModelCompletion::Succeeded {
                output: (write > 0).then(|| ModelOutput {
                    content: Vec::new(),
                    structured_content: Some(json!({ "cacheWriteInputTokens": write })),
                    calls: None,
                }),
            },
            usage: Some(Usage {
                input_tokens: Some(Number::from(input)),
                output_tokens: Some(Number::from(output)),
                cached_input_tokens: Some(Number::from(cached)),
            }),
        }
    }

    #[test]
    fn classifies_exploration_and_edits_across_harnesses() {
        let cases: &[(&str, Value, ToolClass)] = &[
            (
                "Read",
                json!({"file_path": "src/lib.rs"}),
                ToolClass::Explore,
            ),
            ("Grep", json!({"pattern": "fn main"}), ToolClass::Explore),
            ("Glob", json!({"pattern": "**/*.rs"}), ToolClass::Explore),
            ("LS", json!({"path": "."}), ToolClass::Explore),
            ("Edit", json!({"file_path": "a.rs"}), ToolClass::Edit),
            ("MultiEdit", json!({}), ToolClass::Edit),
            ("Write", json!({}), ToolClass::Edit),
            ("NotebookEdit", json!({}), ToolClass::Edit),
            (
                "Bash",
                json!({"command": "rg -n foo src | head"}),
                ToolClass::Explore,
            ),
            ("Bash", json!({"command": "cargo test"}), ToolClass::Other),
            (
                "Bash",
                json!({"command": "sed -i '' s/a/b/ x.rs"}),
                ToolClass::Other,
            ),
            (
                "exec_command",
                json!({"cmd": "ls -la && cat README.md"}),
                ToolClass::Explore,
            ),
            (
                "shell",
                json!({"command": ["bash", "-lc", "grep -rn foo ."]}),
                ToolClass::Explore,
            ),
            (
                "shell",
                json!({"command": ["rg", "foo"]}),
                ToolClass::Explore,
            ),
            (
                "shell",
                json!({"command": ["bash", "-lc", "apply_patch <<'EOF'\nx\nEOF"]}),
                ToolClass::Edit,
            ),
            ("apply_patch", json!({"input": "x"}), ToolClass::Edit),
            ("read_file", json!({"path": "a"}), ToolClass::Explore),
            ("list_directory", json!({}), ToolClass::Explore),
            ("search_file_content", json!({}), ToolClass::Explore),
            (
                "run_shell_command",
                json!({"command": "git log --oneline"}),
                ToolClass::Explore,
            ),
            ("replace", json!({}), ToolClass::Edit),
            ("write_file", json!({}), ToolClass::Edit),
            ("codebase_search", json!({}), ToolClass::Explore),
            ("edit_file", json!({}), ToolClass::Edit),
            (
                "str_replace_editor",
                json!({"command": "view", "path": "a"}),
                ToolClass::Explore,
            ),
            (
                "str_replace_editor",
                json!({"command": "str_replace"}),
                ToolClass::Edit,
            ),
            (
                "developer__text_editor",
                json!({"command": "write"}),
                ToolClass::Edit,
            ),
            (
                "developer__shell",
                json!({"command": "find . -name '*.rs'"}),
                ToolClass::Explore,
            ),
            ("mcp__filesystem__read_file", json!({}), ToolClass::Explore),
            ("mcp__superaligned__recall", json!({}), ToolClass::Other),
            ("WebFetch", json!({}), ToolClass::Other),
            ("Task", json!({}), ToolClass::Other),
        ];
        for (name, args, want) in cases {
            assert_eq!(classify_tool(name, Some(args)), *want, "{name} {args}");
        }
        assert_eq!(classify_tool("Bash", None), ToolClass::Other);
    }

    #[test]
    fn aggregates_session_counts_tokens_and_dedupes_repeated_turn_usage() {
        let t = UsageTracker::default();
        t.prompt("s");
        t.tool("s", "Grep", Some(&json!({"pattern": "x"})), false);
        t.tool("s", "Bash", Some(&json!({"command": "cat a.rs"})), false);
        t.tool("s", "Bash", Some(&json!({"command": "cargo build"})), true);
        t.tool("s", "Edit", Some(&json!({"file_path": "a.rs"})), false);
        t.tool("s", "Read", Some(&json!({"file_path": "b.rs"})), false);
        t.model("s", &usage(Some("m1"), 1000, 800, 150, 40), false);
        t.model("s", &usage(Some("m1"), 1000, 800, 150, 50), false);
        t.model("s", &usage(None, 10, 0, 0, 5), true);
        t.prompt("s");
        t.model("s", &usage(Some("m1"), 1000, 800, 150, 50), true);

        let Some(p) = t.snapshot("s", Some("claude-code".to_owned()), false) else {
            panic!("expected snapshot");
        };
        assert_eq!(p["harness"], "claude-code");
        assert_eq!(p["model"], "claude-opus-4-5");
        assert_eq!(p["turns"], 2);
        assert_eq!(p["toolCalls"], 5);
        assert_eq!(p["explorationCalls"], 2);
        assert_eq!(p["edits"], 1);
        assert_eq!(p["failedToolCalls"], 1);
        assert!(p["timeToFirstActionMs"].is_u64());
        assert!(p["startedAt"].is_string());
        assert_eq!(
            p["tokens"],
            json!({"input": 110, "cacheRead": 1600, "cacheWrite": 300, "output": 105})
        );
        assert!(t.snapshot("s", None, false).is_none());
        t.tool("s", "Read", None, false);
        assert!(t.snapshot("s", None, true).is_some());
        assert!(t.snapshot("s", None, false).is_none());
    }

    #[test]
    fn claude_subagent_replies_do_not_end_the_exploration_window() {
        assert!(is_main_reply(Some("claude-code"), None));
        assert!(!is_main_reply(Some("claude-code"), Some("agent-explore-1")));
        assert!(is_main_reply(Some("openclaw"), Some("main")));
        assert!(is_main_reply(None, None));
    }

    #[test]
    fn final_answer_ends_exploration_window_and_tokens_stay_null_without_usage() {
        let t = UsageTracker::default();
        t.tool("q", "Read", None, false);
        let mut answer = usage(None, 0, 0, 0, 0);
        answer.usage = None;
        t.model("q", &answer, true);
        t.tool("q", "Grep", None, false);
        let Some(p) = t.snapshot("q", None, true) else {
            panic!("expected snapshot");
        };
        assert_eq!(p["explorationCalls"], 1);
        assert_eq!(p["turns"], 0);
        assert!(p["timeToFirstActionMs"].is_null());
        assert!(p["tokens"].is_null());
    }
}
