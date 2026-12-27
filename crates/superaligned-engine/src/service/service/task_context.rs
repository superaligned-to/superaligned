use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

pub const TASK_CONTEXT_TTL_MS: f64 = 30.0 * 60.0 * 1000.0;
pub const MAX_ENTRIES_PER_ACTOR: usize = 32;
pub const MAX_TASK_PROMPT_CHARS: usize = 1000;
pub const TASK_SLOT_EVERY: usize = 5;

#[derive(Clone, Debug)]
struct TaskEntry {
    session: String,
    workspace: Option<String>,
    prompt: String,
    at_ms: f64,
    seq: u64,
}

#[derive(Debug, Default)]
struct RegistryState {
    actors: HashMap<String, Vec<TaskEntry>>,
    next_seq: u64,
}

#[derive(Debug, Default)]
pub struct TaskContextRegistry {
    state: Mutex<RegistryState>,
}

fn clean_opt(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn is_fresh(at_ms: f64, now_ms: f64) -> bool {
    if !at_ms.is_finite() || !now_ms.is_finite() {
        return false;
    }
    now_ms - at_ms <= TASK_CONTEXT_TTL_MS
}

fn entry_order(a: &TaskEntry, b: &TaskEntry) -> Ordering {
    a.at_ms.total_cmp(&b.at_ms).then_with(|| a.seq.cmp(&b.seq))
}

fn truncate_prompt(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.char_indices().nth(MAX_TASK_PROMPT_CHARS) {
        Some((idx, _)) => trimmed[..idx].to_owned(),
        None => trimmed.to_owned(),
    }
}

#[must_use]
pub fn combine_query_with_task(query: &str, task: &str) -> String {
    let q = query.trim();
    let t = task.trim();
    if t.is_empty() {
        return query.to_owned();
    }
    if q.is_empty() {
        return t.to_owned();
    }
    if q.eq_ignore_ascii_case(t) || q.contains(t) {
        return query.to_owned();
    }
    format!("{q}\n\n{t}")
}

impl TaskContextRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn note(
        &self,
        actor: &str,
        session: &str,
        workspace: Option<&str>,
        prompt: &str,
        now_ms: f64,
    ) {
        let actor = actor.trim();
        let session = session.trim();
        let capped = truncate_prompt(prompt);
        if actor.is_empty() || session.is_empty() || capped.is_empty() || !now_ms.is_finite() {
            return;
        }
        let ws = clean_opt(workspace).map(str::to_owned);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.next_seq = state.next_seq.saturating_add(1);
        let seq = state.next_seq;
        let entries = state.actors.entry(actor.to_owned()).or_default();
        entries.retain(|e| is_fresh(e.at_ms, now_ms) && e.session != session);
        entries.push(TaskEntry {
            session: session.to_owned(),
            workspace: ws,
            prompt: capped,
            at_ms: now_ms,
            seq,
        });
        if entries.len() > MAX_ENTRIES_PER_ACTOR {
            entries.sort_by(entry_order);
            let drop_count = entries.len() - MAX_ENTRIES_PER_ACTOR;
            entries.drain(..drop_count);
        }
    }

    #[must_use]
    pub fn prompt_for(
        &self,
        actor: &str,
        session: Option<&str>,
        workspace: Option<&str>,
        now_ms: f64,
    ) -> Option<String> {
        let actor = actor.trim();
        if actor.is_empty() || !now_ms.is_finite() {
            return None;
        }
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut fresh = state
            .actors
            .get(actor)?
            .iter()
            .filter(|e| is_fresh(e.at_ms, now_ms));
        if let Some(session) = clean_opt(session) {
            return fresh
                .find(|e| e.session == session)
                .map(|e| e.prompt.clone());
        }
        let workspace = clean_opt(workspace)?;
        let mut here = fresh.filter(|e| e.workspace.as_deref() == Some(workspace));
        let only = here.next()?;
        here.next().is_none().then(|| only.prompt.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_is_used_only_for_its_own_session_or_the_only_session_of_its_workspace() {
        let reg = TaskContextRegistry::new();
        reg.note("alice", "s1", Some("repo-a"), "task in repo a", 1_000.0);
        reg.note("alice", "s2", Some("repo-b"), "task in repo b", 2_000.0);
        reg.note("alice", "s3", None, "newest task", 3_000.0);
        reg.note("bob", "s4", Some("repo-c"), "bob task", 4_000.0);
        let ask = |actor: &str, session: Option<&str>, workspace: Option<&str>| {
            reg.prompt_for(actor, session, workspace, 4_500.0)
        };

        assert_eq!(
            ask("alice", Some("s1"), Some("repo-b")).as_deref(),
            Some("task in repo a")
        );
        assert_eq!(
            ask("alice", None, Some("repo-a")).as_deref(),
            Some("task in repo a")
        );
        assert_eq!(ask("alice", Some("missing"), Some("repo-b")), None);
        assert_eq!(ask("alice", None, Some("repo-missing")), None);
        assert_eq!(ask("alice", None, Some("repo-c")), None);
        assert_eq!(ask("alice", None, None), None);
        assert_eq!(ask("charlie", None, Some("repo-a")), None);

        reg.note("alice", "s5", Some("repo-a"), "second session", 4_000.0);
        assert_eq!(ask("alice", None, Some("repo-a")), None);
        assert_eq!(
            ask("alice", Some("s1"), None).as_deref(),
            Some("task in repo a")
        );
    }

    #[test]
    fn ttl_ignores_entries_older_than_thirty_minutes() {
        let reg = TaskContextRegistry::new();
        let t0 = 100_000.0;
        reg.note("alice", "s1", Some("repo-a"), "stale task", t0);

        assert_eq!(
            reg.prompt_for(
                "alice",
                Some("s1"),
                Some("repo-a"),
                t0 + TASK_CONTEXT_TTL_MS
            )
            .as_deref(),
            Some("stale task")
        );
        assert_eq!(
            reg.prompt_for(
                "alice",
                Some("s1"),
                Some("repo-a"),
                t0 + TASK_CONTEXT_TTL_MS + 1.0
            ),
            None
        );

        reg.note(
            "alice",
            "s2",
            Some("repo-a"),
            "fresh task",
            t0 + TASK_CONTEXT_TTL_MS - 1_000.0,
        );
        assert_eq!(
            reg.prompt_for(
                "alice",
                None,
                Some("repo-a"),
                t0 + TASK_CONTEXT_TTL_MS + 1.0
            )
            .as_deref(),
            Some("fresh task")
        );
    }

    #[test]
    fn enforces_per_actor_entry_cap_and_prompt_char_cap() {
        let reg = TaskContextRegistry::new();
        for idx in 0..(MAX_ENTRIES_PER_ACTOR + 10) {
            reg.note(
                "alice",
                &format!("s-{idx}"),
                None,
                &format!("prompt-{idx}"),
                idx as f64 * 10.0,
            );
        }
        assert_eq!(reg.prompt_for("alice", Some("s-0"), None, 1_000.0), None);
        assert_eq!(
            reg.prompt_for("alice", Some("s-10"), None, 1_000.0)
                .as_deref(),
            Some("prompt-10")
        );

        let long_utf8 = "é".repeat(MAX_TASK_PROMPT_CHARS + 250);
        reg.note("alice", "s-utf8", None, &long_utf8, 2_000.0);
        let stored = reg
            .prompt_for("alice", Some("s-utf8"), None, 2_000.0)
            .unwrap_or_default();
        assert_eq!(stored.chars().count(), MAX_TASK_PROMPT_CHARS);
    }

    #[test]
    fn combine_avoids_duplicating_task_when_already_present() {
        assert_eq!(
            combine_query_with_task("db config", "fix billing postgres port"),
            "db config\n\nfix billing postgres port"
        );
        assert_eq!(
            combine_query_with_task("fix billing postgres port", "fix billing postgres port"),
            "fix billing postgres port"
        );
        assert_eq!(
            combine_query_with_task(
                "check db\n\nfix billing postgres port",
                "fix billing postgres port"
            ),
            "check db\n\nfix billing postgres port"
        );
    }
}
