use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use aclp::events::InputSubmittedParams;
use aclp_hooks::HarnessId;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use superaligned::GraphView;
use superaligned::graphs::{GraphNodeRecord, NodeQuery, QueryOrder};
use tokio::time::{Instant, timeout_at};

use super::{Hooks, USER_LEVEL_CATEGORIES, admits_role_for, is_synthetic_harness_payload, prompt};
use crate::space::admits;

const FILE: &str = "replaced.json";
const TERMINAL_SESSION: &str = "terminal";
const MAX_AGE_DAYS: i64 = 7;
const CLOCK_SLACK_MINUTES: i64 = 10;
const MAX_REMEMBERED: usize = 5_000;
const MAX_WAIT: Duration = Duration::from_millis(400);
const MAX_FAILED: u32 = 3;
const PAUSE: Duration = Duration::from_secs(300);
const MAX_LISTED: u32 = 50;
const MAX_NOTICES: usize = 3;
const MAX_HOPS: usize = 8;
const MAX_TEXT_CHARS: usize = 120;
const LEAD_CHARS: usize = 30;

fn shows_notices(harness: Option<&str>) -> bool {
    matches!(
        harness.and_then(HarnessId::parse),
        Some(HarnessId::ClaudeCode | HarnessId::Codex | HarnessId::QwenCode | HarnessId::Droid)
    )
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Known {
    started: String,
    #[serde(default)]
    checked: BTreeMap<String, String>,
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Default)]
struct Failures {
    in_a_row: u32,
    paused_until: Option<Instant>,
}

pub(super) struct Seen {
    path: PathBuf,
    known: Mutex<Known>,
    failures: Mutex<Failures>,
}

#[derive(Debug, Default)]
pub(super) struct Checked {
    settled: Vec<Settled>,
    checked: Vec<(String, String)>,
}

#[derive(Debug)]
struct Settled {
    ids: Vec<String>,
    notice: Option<String>,
}

impl Seen {
    pub(super) fn open(dir: &Path) -> Self {
        let path = dir.join(FILE);
        let saved = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Known>(&raw).ok());
        let is_new = saved.is_none();
        let known = saved.unwrap_or_else(|| Known {
            started: iso(Utc::now()),
            ..Known::default()
        });
        let seen = Self {
            path,
            known: Mutex::new(known.clone()),
            failures: Mutex::default(),
        };
        if is_new {
            seen.save(&known);
        }
        seen
    }

    fn save(&self, known: &Known) {
        let tmp = self.path.with_extension("json.tmp");
        let saved = serde_json::to_vec(known)
            .map_err(std::io::Error::from)
            .and_then(|body| crate::buffer::create_private(&tmp)?.write_all(&body))
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        if let Err(e) = saved {
            crate::log_line!("superaligned-worker: write {}: {e}", self.path.display());
        }
    }

    fn listed(&self, is_ok: bool) {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.in_a_row = if is_ok { 0 } else { failures.in_a_row + 1 };
        if failures.in_a_row >= MAX_FAILED {
            *failures = Failures {
                in_a_row: 0,
                paused_until: Some(Instant::now() + PAUSE),
            };
        }
    }

    fn is_paused(&self) -> bool {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .paused_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn snapshot(&self) -> Known {
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn claim(&self, found: Checked) -> Vec<String> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        known.checked.extend(found.checked);
        let mut notices = Vec::new();
        let mut changed = false;
        for item in found.settled {
            let Some(id) = item.ids.first() else {
                continue;
            };
            if known.ids.contains(id) {
                continue;
            }
            notices.extend(item.notice);
            known.ids.extend(item.ids);
            changed = true;
        }
        let extra = known.ids.len().saturating_sub(MAX_REMEMBERED);
        known.ids.drain(..extra);
        if changed {
            self.save(&known);
        }
        notices
    }
}

struct Viewer {
    workspace: Option<String>,
    agent_id: Option<String>,
    agent_type: Option<String>,
    space: Option<String>,
}

fn text<'a>(node: &'a GraphNodeRecord, key: &str) -> Option<&'a str> {
    node.properties
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn in_workspace(candidate: &str, workspace: &str) -> bool {
    let plain = |raw: &str| {
        let lower = raw.trim().to_lowercase();
        lower
            .strip_prefix("project:")
            .map_or(lower.clone(), str::to_owned)
    };
    let (candidate, workspace) = (plain(candidate), plain(workspace));
    candidate == workspace
        || (!candidate.starts_with("openclaw:")
            && !workspace.starts_with("openclaw:")
            && candidate
                .strip_prefix(&workspace)
                .is_some_and(|rest| rest.starts_with(['-', '_'])))
}

impl Viewer {
    fn may_see(&self, node: &GraphNodeRecord) -> bool {
        let tags: Vec<String> = node
            .properties
            .get("tags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let of_workspace = text(node, "workspace");
        if of_workspace.is_some_and(|w| w.starts_with("openclaw:group:"))
            || text(node, "scope").is_some_and(|s| s.eq_ignore_ascii_case("task"))
            || !admits_role_for(&tags, self.agent_id.as_deref(), self.agent_type.as_deref())
            || !admits(tags.iter().map(String::as_str), self.space.as_deref())
        {
            return false;
        }
        let Some(here) = self.workspace.as_deref() else {
            return true;
        };
        let of_project = text(node, "entityRef")
            .filter(|e| !e.contains(':') || e.to_lowercase().starts_with("project:"))
            .filter(|e| !e.eq_ignore_ascii_case("user"));
        [of_workspace, of_project]
            .into_iter()
            .flatten()
            .all(|name| in_workspace(name, here))
    }
}

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

fn one_line(raw: &str) -> Vec<char> {
    raw.replace(is_hidden, " ")
        .replace('"', "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect()
}

fn excerpt(line: &[char], from: usize) -> String {
    let rest = &line[from.min(line.len())..];
    let shown: String = rest.iter().take(MAX_TEXT_CHARS).collect();
    let lead = if from > 0 { "..." } else { "" };
    let tail = if rest.len() > MAX_TEXT_CHARS {
        "..."
    } else {
        ""
    };
    format!("{lead}{}{tail}", shown.trim())
}

fn same_text(a: &str, b: &str) -> bool {
    let plain = |raw: &str| {
        raw.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_end_matches(['.', '!'])
            .to_lowercase()
    };
    plain(a) == plain(b)
}

fn notice(graph: &str, old: &GraphNodeRecord, new: &GraphNodeRecord) -> Option<String> {
    let (before, after) = (old.content.as_deref()?, new.content.as_deref()?);
    if before.trim().is_empty() || after.trim().is_empty() || same_text(before, after) {
        return None;
    }
    let is_plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    if !is_plain(&old.id) || old.id.starts_with('-') || !is_plain(graph) {
        return None;
    }
    let (before, after) = (one_line(before), one_line(after));
    let same = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let is_long = before.len().max(after.len()) > MAX_TEXT_CHARS;
    let from = if is_long && same + LEAD_CHARS > MAX_TEXT_CHARS {
        same - LEAD_CHARS
    } else {
        0
    };
    let flag = if graph == crate::config::DEFAULT_GRAPH {
        String::new()
    } else {
        format!(" --graph {graph}")
    };
    Some(format!(
        "Memory changed: \"{}\" is now \"{}\". Undo: superaligned memory restore {}{flag}",
        excerpt(&before, from),
        excerpt(&after, from),
        old.id
    ))
}

fn was_restored(old: &GraphNodeRecord) -> bool {
    text(old, "retractionReason")
        .and_then(|reason| reason.strip_prefix("restored "))
        .is_some_and(|id| !id.contains(char::is_whitespace))
}

fn by_user(old: &GraphNodeRecord, new: &GraphNodeRecord) -> bool {
    was_restored(old) || text(new, "threadId") == Some(TERMINAL_SESSION)
}

impl Hooks {
    pub(super) async fn check_replaced(
        &self,
        params: &InputSubmittedParams,
        capture_only: bool,
    ) -> Checked {
        let session = params.session_id.as_str();
        if capture_only
            || self.replaced.is_paused()
            || !shows_notices(self.sessions.harness(session).as_deref())
            || is_synthetic_harness_payload(&prompt(params))
        {
            return Checked::default();
        }
        let scope = self.resolve_recall_scope(session);
        if scope.is_group {
            return Checked::default();
        }
        let viewer = Viewer {
            workspace: scope.workspace.filter(|_| self.meta.strict_workspace),
            agent_id: self.sessions.agent_id(session),
            agent_type: self.sessions.agent_type(session),
            space: self.sessions.space(session),
        };
        let known = self.replaced.snapshot();
        let until = Instant::now() + MAX_WAIT;
        let shared = self.routes.default_graph.as_str();
        let (mut found, other) = tokio::join!(
            self.check_graph(&scope.graph, &viewer, &known, false, until),
            async {
                if scope.graph == shared {
                    return Checked::default();
                }
                self.check_graph(shared, &viewer, &known, true, until).await
            }
        );
        found.settled.extend(other.settled);
        found.checked.extend(other.checked);
        found
    }

    async fn check_graph(
        &self,
        graph: &str,
        viewer: &Viewer,
        known: &Known,
        user_level_only: bool,
        until: Instant,
    ) -> Checked {
        let mut found = Checked::default();
        let now = Utc::now();
        let oldest = iso(now - chrono::Duration::days(MAX_AGE_DAYS));
        let since = known.checked.get(graph).unwrap_or(&known.started);
        let query = NodeQuery::new()
            .replaced(true)
            .filter("origin", json!({ "$ne": "inferred" }))
            .filter("supersededBy", json!({ "$gt": "" }))
            .filter("updated", json!({ "$gte": since.max(&oldest) }))
            .order_by("updated")
            .order(QueryOrder::Desc)
            .limit(MAX_LISTED);
        let graphs = self.client.graphs();
        let Ok(Ok(listed)) = timeout_at(until, graphs.query(graph, &query)).await else {
            self.replaced.listed(false);
            return found;
        };
        self.replaced.listed(true);
        let mut passed: HashSet<String> = known.ids.iter().cloned().collect();
        let mut waiting = None;
        let mut shown = 0;
        for old in listed.nodes.iter().rev() {
            if passed.contains(&old.id) || text(old, "supersededBy").is_none() {
                continue;
            }
            let settled = if shown < MAX_NOTICES
                && viewer.may_see(old)
                && (!user_level_only || USER_LEVEL_CATEGORIES.contains(&old.kind.as_str()))
            {
                timeout_at(until, self.settle(graph, viewer, old))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };
            match settled {
                Some(settled) => {
                    shown += usize::from(settled.notice.is_some());
                    passed.extend(settled.ids.iter().cloned());
                    found.settled.push(settled);
                }
                None => waiting = waiting.or(text(old, "updated")),
            }
        }
        if listed.has_more != Some(true) {
            let next = waiting.map_or_else(
                || iso(now - chrono::Duration::minutes(CLOCK_SLACK_MINUTES)),
                str::to_owned,
            );
            found
                .checked
                .push((graph.to_owned(), next.max(since.clone())));
        }
        found
    }

    async fn settle(&self, graph: &str, viewer: &Viewer, old: &GraphNodeRecord) -> Option<Settled> {
        let silent = |ids| Some(Settled { ids, notice: None });
        let mut ids = vec![old.id.clone()];
        let mut last = old.clone();
        let mut quiet = false;
        while let Some(next) = text(&last, "supersededBy").map(str::to_owned) {
            if ids.len() > MAX_HOPS || ids.contains(&next) {
                return silent(vec![old.id.clone()]);
            }
            let new = self
                .client
                .graphs()
                .get_node(graph, &next, &GraphView::new())
                .await
                .ok()?;
            quiet |= by_user(&last, &new);
            if ids.len() == 1 && new.properties.get("consolidated") == Some(&Value::Bool(true)) {
                return silent(ids);
            }
            ids.push(next);
            last = new;
        }
        ids.pop();
        if quiet
            || last
                .invalid_at
                .as_ref()
                .is_some_and(|at| *at <= iso(Utc::now()))
        {
            return silent(vec![old.id.clone()]);
        }
        if !viewer.may_see(&last) {
            return None;
        }
        match notice(graph, old, &last) {
            Some(notice) => Some(Settled {
                ids,
                notice: Some(notice),
            }),
            None => silent(vec![old.id.clone()]),
        }
    }
}
