use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::injection::{InjectedItem, ItemKind, expand_item_ids};
use crate::scrub::scrub_text;

pub const EVENT_KIND: &str = "memory.usefulness";
pub const USEFULNESS_FILE: &str = "usefulness.json";
pub const IGNORED_MIN_INJECTIONS: u64 = 20;
pub const MIN_PENALTY_FACTOR: f64 = 0.25;
pub const COOLDOWN_DECAY_SECS: i64 = 7 * 86_400;

const MAX_SESSIONS: usize = 512;
const MAX_ITEMS_PER_SESSION: usize = 256;
const MAX_ROLLING_ENTRIES: usize = 2000;
const MAX_LABEL_CHARS: usize = 80;
const MAX_EVIDENCE_ITEMS: usize = 4096;
const MAX_ASSISTANT_TEXT_BYTES: usize = 128 * 1024;
const MAX_JSON_DEPTH: usize = 6;
const MAX_JSON_STRING_BYTES: usize = 8192;

const CODE_EXTENSIONS: &[&str] = &[
    "bash",
    "c",
    "cc",
    "cjs",
    "cpp",
    "css",
    "dockerfile",
    "env",
    "ex",
    "exs",
    "go",
    "h",
    "hcl",
    "hpp",
    "html",
    "java",
    "js",
    "json",
    "jsx",
    "kt",
    "lock",
    "md",
    "mjs",
    "mk",
    "nix",
    "php",
    "proto",
    "py",
    "rb",
    "rs",
    "scss",
    "sh",
    "sql",
    "swift",
    "tf",
    "toml",
    "ts",
    "tsx",
    "yaml",
    "yml",
    "zig",
    "zsh",
];

const GENERIC_FILENAMES: &[&str] = &[
    "__init__.py",
    "cargo.toml",
    "config.toml",
    "index.js",
    "index.jsx",
    "index.ts",
    "index.tsx",
    "init.py",
    "lib.rs",
    "main.rs",
    "mod.rs",
    "package.json",
    "readme.md",
    "settings.json",
];

const KNOWN_PATH_PREFIXES: &[&str] = &[
    ".claude/", ".github/", "app/", "bin/", "cmd/", "config/", "crates/", "docs/", "etc/", "home/",
    "lib/", "opt/", "pkg/", "scripts/", "src/", "srv/", "tests/", "tmp/", "users/", "usr/", "var/",
    "workers/",
];

const PATH_ARG_KEYS: &[&str] = &[
    "directory",
    "dir",
    "file",
    "file_path",
    "filepath",
    "files",
    "new_path",
    "old_path",
    "path",
    "paths",
    "target_file",
    "targetfile",
];

const STOPWORDS: &[&str] = &[
    "about",
    "above",
    "active",
    "added",
    "after",
    "again",
    "agent",
    "allow",
    "already",
    "always",
    "another",
    "apply",
    "around",
    "avoid",
    "based",
    "because",
    "before",
    "being",
    "below",
    "between",
    "build",
    "called",
    "cannot",
    "change",
    "changed",
    "changes",
    "check",
    "checks",
    "clean",
    "clear",
    "close",
    "command",
    "commit",
    "config",
    "content",
    "context",
    "could",
    "create",
    "created",
    "current",
    "default",
    "delete",
    "direct",
    "doesnt",
    "doing",
    "during",
    "edits",
    "empty",
    "enable",
    "ensure",
    "entry",
    "error",
    "errors",
    "event",
    "events",
    "every",
    "exact",
    "exist",
    "exists",
    "expect",
    "failed",
    "false",
    "field",
    "fields",
    "files",
    "first",
    "fixed",
    "flags",
    "follow",
    "found",
    "global",
    "graph",
    "graphs",
    "guard",
    "handle",
    "having",
    "hence",
    "hooks",
    "index",
    "input",
    "inside",
    "instead",
    "intent",
    "issue",
    "items",
    "keeps",
    "known",
    "label",
    "large",
    "later",
    "latest",
    "leave",
    "level",
    "limit",
    "lines",
    "lists",
    "local",
    "match",
    "matches",
    "maybe",
    "means",
    "memories",
    "memory",
    "merge",
    "might",
    "missing",
    "model",
    "named",
    "names",
    "needs",
    "never",
    "newly",
    "nodes",
    "notes",
    "nothing",
    "number",
    "object",
    "often",
    "older",
    "option",
    "order",
    "other",
    "others",
    "output",
    "parse",
    "parts",
    "passed",
    "paths",
    "place",
    "plain",
    "playbook",
    "playbooks",
    "please",
    "point",
    "prefer",
    "print",
    "prior",
    "prompt",
    "query",
    "queue",
    "range",
    "reads",
    "ready",
    "really",
    "recall",
    "record",
    "remove",
    "repeat",
    "report",
    "request",
    "require",
    "reset",
    "result",
    "return",
    "returns",
    "right",
    "route",
    "rules",
    "running",
    "scope",
    "score",
    "script",
    "search",
    "second",
    "select",
    "server",
    "session",
    "sessions",
    "shared",
    "short",
    "should",
    "shown",
    "shows",
    "signal",
    "simple",
    "since",
    "single",
    "sizes",
    "small",
    "source",
    "sources",
    "space",
    "split",
    "stale",
    "start",
    "started",
    "state",
    "status",
    "steps",
    "still",
    "store",
    "stored",
    "string",
    "style",
    "superaligned",
    "system",
    "table",
    "target",
    "targets",
    "tests",
    "their",
    "there",
    "these",
    "thing",
    "things",
    "think",
    "those",
    "three",
    "through",
    "times",
    "title",
    "today",
    "token",
    "tokens",
    "tools",
    "total",
    "track",
    "tried",
    "turns",
    "types",
    "under",
    "unless",
    "until",
    "update",
    "updated",
    "usage",
    "using",
    "valid",
    "value",
    "values",
    "verify",
    "version",
    "where",
    "whether",
    "which",
    "while",
    "whole",
    "whose",
    "window",
    "within",
    "without",
    "worker",
    "works",
    "workspace",
    "would",
    "write",
    "writes",
    "written",
    "wrong",
];

const METADATA_CATEGORIES: &[&str] = &[
    "commitment",
    "correction",
    "curated",
    "decision",
    "fact",
    "gotcha",
    "moment",
    "preference",
    "principle",
    "procedure",
    "relationship",
    "skill",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Used,
    Unused,
    Misleading,
}

impl Verdict {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Used => "used",
            Self::Unused => "unused",
            Self::Misleading => "misleading",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Correct,
    ToolPath,
    Quote,
}

impl Signal {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Correct => "correct",
            Self::ToolPath => "tool_path",
            Self::Quote => "quote",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemVerdict {
    pub id: String,
    pub kind: ItemKind,
    pub verdict: Verdict,
    pub signal: Option<Signal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionUsefulness {
    pub items: Vec<ItemVerdict>,
    pub used: usize,
    pub unused: usize,
    pub misleading: usize,
}

impl SessionUsefulness {
    #[must_use]
    pub fn targets(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.items.len());
        let mut seen = HashSet::with_capacity(self.items.len());
        for item in &self.items {
            if !item.id.is_empty() && seen.insert(item.id.clone()) {
                out.push(item.id.clone());
            }
        }
        out
    }

    #[must_use]
    pub fn payload(&self) -> BTreeMap<String, Value> {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "kind": item.kind.as_str(),
                    "verdict": item.verdict.as_str(),
                    "signal": item.signal.map(Signal::as_str),
                })
            })
            .collect();
        BTreeMap::from([
            ("items".to_owned(), Value::Array(items)),
            ("used".to_owned(), json!(self.used)),
            ("unused".to_owned(), json!(self.unused)),
            ("misleading".to_owned(), json!(self.misleading)),
        ])
    }
}

#[derive(Debug)]
struct TrackedItem {
    id: String,
    kind: ItemKind,
    paths: HashSet<String>,
    identifiers: HashSet<String>,
    quoted_spans: Vec<String>,
    rare_tokens: HashSet<String>,
}

impl TrackedItem {
    fn from_content(id: String, kind: ItemKind, content: &str) -> Self {
        let cleaned = strip_metadata_prefix(content);
        let mut item = Self {
            id,
            kind,
            paths: HashSet::new(),
            identifiers: HashSet::new(),
            quoted_spans: Vec::new(),
            rare_tokens: HashSet::new(),
        };
        item.merge_content(cleaned);
        item
    }

    fn merge_content(&mut self, text: &str) {
        let cleaned = strip_metadata_prefix(text);
        extract_paths(cleaned, &mut self.paths, 128);
        extract_identifiers(cleaned, &mut self.identifiers, 128);
        for span in extract_quoted_spans(cleaned) {
            if self.quoted_spans.len() < 32 && !self.quoted_spans.contains(&span) {
                self.quoted_spans.push(span);
            }
        }
        extract_rare_tokens(cleaned, &mut self.rare_tokens, 128);
    }
}

#[derive(Default)]
struct SessionLedger {
    seq: u64,
    items: Vec<TrackedItem>,
    item_index: HashMap<String, usize>,
    tool_paths: HashSet<String>,
    tool_identifiers: HashSet<String>,
    assistant_paths: HashSet<String>,
    assistant_identifiers: HashSet<String>,
    assistant_tokens: HashSet<String>,
    assistant_text: String,
    misleading_ids: HashSet<String>,
}

impl SessionLedger {
    fn record_item(&mut self, id: &str, kind: ItemKind, content: &str) {
        if let Some(&idx) = self.item_index.get(id) {
            if let Some(existing) = self.items.get_mut(idx) {
                existing.merge_content(content);
            }
            return;
        }
        if self.items.len() >= MAX_ITEMS_PER_SESSION {
            return;
        }
        let idx = self.items.len();
        self.items
            .push(TrackedItem::from_content(id.to_owned(), kind, content));
        self.item_index.insert(id.to_owned(), idx);
    }

    fn judge(&self) -> Option<SessionUsefulness> {
        if self.items.is_empty() {
            return None;
        }
        let mut verdicts = Vec::with_capacity(self.items.len());
        let mut used = 0usize;
        let mut unused = 0usize;
        let mut misleading = 0usize;
        for item in &self.items {
            let (verdict, signal) = if self.misleading_ids.contains(&item.id) {
                misleading += 1;
                (Verdict::Misleading, Some(Signal::Correct))
            } else if self.matches_tool(item) {
                used += 1;
                (Verdict::Used, Some(Signal::ToolPath))
            } else if self.matches_assistant(item) {
                used += 1;
                (Verdict::Used, Some(Signal::Quote))
            } else {
                unused += 1;
                (Verdict::Unused, None)
            };
            verdicts.push(ItemVerdict {
                id: item.id.clone(),
                kind: item.kind,
                verdict,
                signal,
            });
        }
        Some(SessionUsefulness {
            items: verdicts,
            used,
            unused,
            misleading,
        })
    }

    fn matches_tool(&self, item: &TrackedItem) -> bool {
        if item
            .paths
            .iter()
            .any(|p| self.tool_paths.iter().any(|tp| path_matches(p, tp)))
        {
            return true;
        }
        item.identifiers
            .iter()
            .any(|ident| self.tool_identifiers.contains(ident))
    }

    fn matches_assistant(&self, item: &TrackedItem) -> bool {
        if !self.assistant_text.is_empty()
            && item
                .quoted_spans
                .iter()
                .any(|span| contains_span(&self.assistant_text, span))
        {
            return true;
        }
        if item
            .paths
            .iter()
            .any(|p| self.assistant_paths.iter().any(|ap| path_matches(p, ap)))
        {
            return true;
        }
        if item
            .identifiers
            .iter()
            .any(|ident| ident.len() >= 6 && self.assistant_identifiers.contains(ident))
        {
            return true;
        }
        let total = item.rare_tokens.len();
        if total < 2 {
            return false;
        }
        let hits = item
            .rare_tokens
            .iter()
            .filter(|tok| self.assistant_tokens.contains(*tok))
            .count();
        if total <= 3 {
            hits >= 2
        } else {
            hits >= 3 && (hits >= 4 || hits.saturating_mul(4) >= total)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IgnoredMemory {
    pub id: String,
    pub label: String,
    pub injected_count: u64,
    pub used_count: u64,
    pub workspace: Option<String>,
    pub cooling_down: bool,
    pub penalty_factor: f64,
    pub pinned: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RollingStat {
    #[serde(default)]
    injected_count: u64,
    #[serde(default)]
    used_count: u64,
    #[serde(default)]
    last_injected_at: Option<i64>,
    #[serde(default)]
    last_used_at: Option<i64>,
    #[serde(default)]
    cooldown_started_at: Option<i64>,
    #[serde(default)]
    label: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    pinned: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct RollingState {
    #[serde(default)]
    items: BTreeMap<String, RollingStat>,
}

#[must_use]
pub fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn sanitize_label(raw: &str) -> String {
    let scrubbed = scrub_text(strip_metadata_prefix(raw));
    let single_line = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let head: String = chars.by_ref().take(MAX_LABEL_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn compute_penalty_factor(stat: &RollingStat, pinned_override: bool, now: i64) -> f64 {
    if pinned_override || stat.pinned {
        return 1.0;
    }
    if stat.used_count > 0 || stat.injected_count < IGNORED_MIN_INJECTIONS {
        return 1.0;
    }
    let Some(started_at) = stat.cooldown_started_at else {
        return 1.0;
    };
    let elapsed = now.saturating_sub(started_at);
    if elapsed >= COOLDOWN_DECAY_SECS {
        return 1.0;
    }
    let ratio = (elapsed.max(0) as f64) / (COOLDOWN_DECAY_SECS as f64);
    (MIN_PENALTY_FACTOR + (1.0 - MIN_PENALTY_FACTOR) * ratio).clamp(MIN_PENALTY_FACTOR, 1.0)
}

fn evict_rolling_if_full(state: &mut RollingState, incoming_id: &str) {
    if state.items.contains_key(incoming_id) || state.items.len() < MAX_ROLLING_ENTRIES {
        return;
    }
    let victim = state
        .items
        .iter()
        .filter(|(_, s)| !s.pinned)
        .min_by_key(|(id, s)| (s.last_injected_at.unwrap_or(0), id.as_str()))
        .or_else(|| {
            state
                .items
                .iter()
                .min_by_key(|(id, s)| (s.last_injected_at.unwrap_or(0), id.as_str()))
        })
        .map(|(id, _)| id.clone());
    if let Some(id) = victim {
        state.items.remove(&id);
    }
}

fn apply_injection_to_stat(
    stat: &mut RollingStat,
    label: &str,
    workspace: Option<&str>,
    pinned: bool,
    now: i64,
) {
    stat.injected_count = stat.injected_count.saturating_add(1);
    stat.last_injected_at = Some(now);
    if !label.is_empty() {
        stat.label = label.to_owned();
    }
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        stat.workspace = Some(ws.to_owned());
    }
    if pinned {
        stat.pinned = true;
        stat.cooldown_started_at = None;
        return;
    }
    if !stat.pinned && stat.used_count == 0 && stat.injected_count >= IGNORED_MIN_INJECTIONS {
        let should_start = stat
            .cooldown_started_at
            .is_none_or(|started| now.saturating_sub(started) >= COOLDOWN_DECAY_SECS);
        if should_start {
            stat.cooldown_started_at = Some(now);
        }
    }
}

fn apply_reuse_to_stat(stat: &mut RollingStat, now: i64) {
    stat.used_count = stat.used_count.saturating_add(1);
    stat.last_used_at = Some(now);
    stat.cooldown_started_at = None;
}

#[derive(Default)]
struct TrackerInner {
    seq: u64,
    sessions: HashMap<String, SessionLedger>,
    rolling: RollingState,
}

impl TrackerInner {
    fn session_mut(&mut self, session: &str) -> &mut SessionLedger {
        Self::session_entry(&mut self.seq, &mut self.sessions, session)
    }

    fn session_entry<'a>(
        seq: &mut u64,
        sessions: &'a mut HashMap<String, SessionLedger>,
        session: &str,
    ) -> &'a mut SessionLedger {
        *seq += 1;
        let current = *seq;
        if !sessions.contains_key(session) && sessions.len() >= MAX_SESSIONS {
            let oldest = sessions
                .iter()
                .min_by_key(|(_, s)| s.seq)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                sessions.remove(&k);
            }
        }
        let entry = sessions.entry(session.to_owned()).or_default();
        entry.seq = current;
        entry
    }
}

#[derive(Default)]
pub struct UsefulnessTracker {
    path: Option<PathBuf>,
    persist_lock: Mutex<()>,
    inner: Mutex<TrackerInner>,
}

impl UsefulnessTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn open(state_dir: &Path) -> Self {
        let path = state_dir.join(USEFULNESS_FILE);
        let rolling = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<RollingState>(&raw).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            persist_lock: Mutex::new(()),
            inner: Mutex::new(TrackerInner {
                seq: 0,
                sessions: HashMap::new(),
                rolling,
            }),
        }
    }

    fn persist_rolling(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        let _guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let body = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            serde_json::to_vec(&inner.rolling)
        };
        if let Err(e) = body.map_err(|e| e.to_string()).and_then(|bytes| {
            aclp_hooks::files::write_atomic_bytes(path, &bytes, 0o600).map_err(|e| e.to_string())
        }) {
            crate::log_line!("superaligned-worker: write {}: {e}", path.display());
        }
    }

    fn with_session<R>(&self, session: &str, f: impl FnOnce(&mut SessionLedger) -> R) -> R {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        f(guard.session_mut(session))
    }

    pub fn record_injected(&self, session: &str, items: &[InjectedItem]) {
        self.record_injected_with_meta(session, items, None, &HashSet::new(), now_secs());
    }

    pub fn record_injected_with_meta(
        &self,
        session: &str,
        items: &[InjectedItem],
        workspace: Option<&str>,
        pinned_ids: &HashSet<String>,
        now: i64,
    ) {
        if items.is_empty() {
            return;
        }
        let mut changed = false;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let inner = &mut *guard;
            let entry = TrackerInner::session_entry(&mut inner.seq, &mut inner.sessions, session);
            for item in items {
                let label = sanitize_label(&item.content);
                for expanded in expand_item_ids(&item.id) {
                    entry.record_item(expanded, item.kind, &item.content);
                    evict_rolling_if_full(&mut inner.rolling, expanded);
                    let stat = inner.rolling.items.entry(expanded.to_owned()).or_default();
                    apply_injection_to_stat(
                        stat,
                        &label,
                        workspace,
                        pinned_ids.contains(expanded),
                        now,
                    );
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_rolling();
        }
    }

    pub fn record_used(&self, id: &str, now: i64) {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            evict_rolling_if_full(&mut guard.rolling, trimmed);
            let stat = guard.rolling.items.entry(trimmed.to_owned()).or_default();
            apply_reuse_to_stat(stat, now);
        }
        self.persist_rolling();
    }

    pub fn sync_pinned(&self, id: &str, pinned: bool) {
        self.sync_pinned_batch([(id, pinned)]);
    }

    pub fn sync_pinned_batch<'a>(&self, items: impl IntoIterator<Item = (&'a str, bool)>) {
        let mut changed = false;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            for (id, pinned) in items {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Some(stat) = guard.rolling.items.get_mut(trimmed) else {
                    continue;
                };
                if stat.pinned == pinned && (!pinned || stat.cooldown_started_at.is_none()) {
                    continue;
                }
                stat.pinned = pinned;
                if pinned {
                    stat.cooldown_started_at = None;
                }
                changed = true;
            }
        }
        if changed {
            self.persist_rolling();
        }
    }

    #[must_use]
    pub fn penalty_factor(&self, id: &str, pinned: bool, now: i64) -> f64 {
        if pinned {
            return 1.0;
        }
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard
            .rolling
            .items
            .get(id.trim())
            .map_or(1.0, |stat| compute_penalty_factor(stat, pinned, now))
    }

    #[must_use]
    pub fn top_ignored(&self, limit: usize, now: i64) -> Vec<IgnoredMemory> {
        if limit == 0 {
            return Vec::new();
        }
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<IgnoredMemory> = guard
            .rolling
            .items
            .iter()
            .filter_map(|(id, stat)| {
                if stat.pinned
                    || stat.used_count > 0
                    || stat.injected_count < IGNORED_MIN_INJECTIONS
                {
                    return None;
                }
                let penalty_factor = compute_penalty_factor(stat, stat.pinned, now);
                Some(IgnoredMemory {
                    id: id.clone(),
                    label: stat.label.clone(),
                    injected_count: stat.injected_count,
                    used_count: stat.used_count,
                    workspace: stat.workspace.clone(),
                    cooling_down: penalty_factor < 1.0,
                    penalty_factor,
                    pinned: stat.pinned,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b.cooling_down
                .cmp(&a.cooling_down)
                .then_with(|| b.injected_count.cmp(&a.injected_count))
                .then_with(|| a.id.cmp(&b.id))
        });
        out.truncate(limit);
        out
    }

    pub fn record_tool(&self, session: &str, tool_name: &str, args: Option<&Value>) {
        let Some(args) = args else {
            return;
        };
        if is_misleading_tool(tool_name) {
            let ids = extract_misleading_ids(args);
            if ids.is_empty() {
                return;
            }
            self.with_session(session, |s| {
                for id in ids {
                    if s.misleading_ids.len() < MAX_ITEMS_PER_SESSION {
                        s.misleading_ids.insert(id);
                    }
                }
            });
            return;
        }
        let mut paths = HashSet::new();
        let mut idents = HashSet::new();
        collect_tool_value(args, None, 0, &mut paths, &mut idents);
        if paths.is_empty() && idents.is_empty() {
            return;
        }
        self.with_session(session, |s| {
            for p in paths {
                if s.tool_paths.len() >= MAX_EVIDENCE_ITEMS {
                    break;
                }
                s.tool_paths.insert(p);
            }
            for ident in idents {
                if s.tool_identifiers.len() >= MAX_EVIDENCE_ITEMS {
                    break;
                }
                s.tool_identifiers.insert(ident);
            }
        });
    }

    pub fn record_assistant(&self, session: &str, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut paths = HashSet::new();
        let mut idents = HashSet::new();
        let mut tokens = HashSet::new();
        extract_paths(trimmed, &mut paths, 256);
        extract_identifiers(trimmed, &mut idents, 256);
        extract_rare_tokens(trimmed, &mut tokens, 512);
        let normalized = normalize_whitespace(trimmed);
        self.with_session(session, |s| {
            for p in paths {
                if s.assistant_paths.len() >= MAX_EVIDENCE_ITEMS {
                    break;
                }
                s.assistant_paths.insert(p);
            }
            for ident in idents {
                if s.assistant_identifiers.len() >= MAX_EVIDENCE_ITEMS {
                    break;
                }
                s.assistant_identifiers.insert(ident);
            }
            for tok in tokens {
                if s.assistant_tokens.len() >= MAX_EVIDENCE_ITEMS {
                    break;
                }
                s.assistant_tokens.insert(tok);
            }
            if !normalized.is_empty() && s.assistant_text.len() < MAX_ASSISTANT_TEXT_BYTES {
                if !s.assistant_text.is_empty() {
                    s.assistant_text.push(' ');
                }
                let remaining = MAX_ASSISTANT_TEXT_BYTES.saturating_sub(s.assistant_text.len());
                if normalized.len() <= remaining {
                    s.assistant_text.push_str(&normalized);
                } else {
                    let mut end = remaining;
                    while end > 0 && !normalized.is_char_boundary(end) {
                        end -= 1;
                    }
                    s.assistant_text.push_str(&normalized[..end]);
                }
            }
        });
    }

    pub fn finish(&self, session: &str) -> Option<SessionUsefulness> {
        self.finish_at(session, now_secs())
    }

    pub fn finish_at(&self, session: &str, now: i64) -> Option<SessionUsefulness> {
        let (report, changed) = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let ledger = guard.sessions.remove(session)?;
            let report = ledger.judge()?;
            let mut changed = false;
            for item in &report.items {
                if item.verdict == Verdict::Used {
                    evict_rolling_if_full(&mut guard.rolling, &item.id);
                    let stat = guard.rolling.items.entry(item.id.clone()).or_default();
                    apply_reuse_to_stat(stat, now);
                    changed = true;
                }
            }
            (report, changed)
        };
        if changed {
            self.persist_rolling();
        }
        Some(report)
    }

    pub fn clear(&self, session: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.sessions.remove(session);
    }
}

fn strip_metadata_prefix(text: &str) -> &str {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return trimmed;
    };
    let Some(close) = rest.find(']') else {
        return trimmed;
    };
    let header = &rest[..close];
    if header.contains('\n') {
        return trimmed;
    }
    let first = header
        .split('|')
        .next()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if METADATA_CATEGORIES.contains(&first.as_str()) {
        rest[close + 1..].trim_start()
    } else {
        trimmed
    }
}

fn is_misleading_tool(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "correct" | "retract" | "forget") {
        return true;
    }
    let sep_base = lower
        .rsplit("__")
        .next()
        .and_then(|s| s.rsplit('/').next())
        .and_then(|s| s.rsplit(':').next())
        .unwrap_or(lower.as_str());
    let base = sep_base
        .strip_prefix("superaligned_")
        .or_else(|| sep_base.strip_prefix("superaligned-"))
        .unwrap_or(sep_base);
    if !matches!(base, "correct" | "retract" | "forget") {
        return false;
    }
    lower.contains("__") || lower.contains("superaligned") || lower.contains("memory")
}

fn extract_misleading_ids(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(obj) = args.as_object() else {
        return out;
    };
    for key in ["replaces", "id", "ids", "target_id", "targetId"] {
        let Some(val) = obj.get(key) else {
            continue;
        };
        match val {
            Value::String(s) => {
                let t = s.trim();
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        out.push(s.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn collect_tool_value(
    val: &Value,
    key: Option<&str>,
    depth: usize,
    paths: &mut HashSet<String>,
    idents: &mut HashSet<String>,
) {
    if depth > MAX_JSON_DEPTH
        || (paths.len() >= MAX_EVIDENCE_ITEMS && idents.len() >= MAX_EVIDENCE_ITEMS)
    {
        return;
    }
    match val {
        Value::String(s) => {
            let slice = if s.len() > MAX_JSON_STRING_BYTES {
                let mut end = MAX_JSON_STRING_BYTES;
                while end > 0 && !s.is_char_boundary(end) {
                    end -= 1;
                }
                &s[..end]
            } else {
                s.as_str()
            };
            if key.is_some_and(is_path_arg_key)
                && let Some(p) = normalize_direct_path(slice)
                && paths.len() < MAX_EVIDENCE_ITEMS
            {
                paths.insert(p);
            }
            extract_paths(slice, paths, MAX_EVIDENCE_ITEMS);
            extract_identifiers(slice, idents, MAX_EVIDENCE_ITEMS);
        }
        Value::Array(arr) => {
            for item in arr {
                collect_tool_value(item, key, depth + 1, paths, idents);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                collect_tool_value(v, Some(k.as_str()), depth + 1, paths, idents);
            }
        }
        _ => {}
    }
}

fn is_path_arg_key(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase();
    PATH_ARG_KEYS.contains(&lower.as_str())
}

fn normalize_direct_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.len() > 512 {
        return None;
    }
    let lowered = trimmed
        .strip_prefix("file://")
        .unwrap_or(trimmed)
        .replace('\\', "/")
        .to_ascii_lowercase();
    let stripped = strip_line_col(&lowered);
    let norm = stripped
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/');
    if norm.is_empty() || norm == "." || norm == ".." {
        return None;
    }
    if !norm.bytes().any(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some(norm.to_owned())
}

fn trim_token_edges(tok: &str) -> &str {
    tok.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"'
                | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '!'
                | '?'
        )
    })
    .trim_end_matches(['.', ':'])
}

fn strip_line_col(s: &str) -> &str {
    let mut cur = s;
    for _ in 0..2 {
        let Some((head, tail)) = cur.rsplit_once(':') else {
            break;
        };
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) && !head.is_empty() {
            cur = head;
        } else {
            break;
        }
    }
    cur
}

fn is_code_extension(ext: &str) -> bool {
    CODE_EXTENSIONS.binary_search(&ext).is_ok()
}

fn extract_paths(text: &str, out: &mut HashSet<String>, cap: usize) {
    for raw in text.split_whitespace() {
        if out.len() >= cap {
            return;
        }
        let tok = trim_token_edges(raw);
        if tok.is_empty() || tok.len() > 260 {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("mailto:")
        {
            continue;
        }
        let cleaned = lower
            .strip_prefix("file://")
            .unwrap_or(&lower)
            .replace('\\', "/");
        let no_line = strip_line_col(&cleaned);
        let norm = no_line
            .trim_start_matches("./")
            .trim_start_matches('/')
            .trim_end_matches('/');
        if norm.is_empty() || !norm.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if !norm
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'@'))
        {
            continue;
        }
        if norm.contains('/') {
            let segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            if segments.len() < 2 {
                continue;
            }
            let last = segments[segments.len() - 1];
            let has_ext = last.rsplit_once('.').is_some_and(|(stem, ext)| {
                !stem.is_empty()
                    && (1..=10).contains(&ext.len())
                    && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            });
            let has_known_prefix = KNOWN_PATH_PREFIXES.iter().any(|p| norm.starts_with(p));
            let has_dot_dir = segments
                .iter()
                .take(segments.len() - 1)
                .any(|seg| seg.starts_with('.') && seg.len() > 1);
            if has_ext || segments.len() >= 3 || has_known_prefix || has_dot_dir {
                out.insert(norm.to_owned());
            }
        } else if let Some((stem, ext)) = norm.rsplit_once('.')
            && stem.len() >= 2
            && is_code_extension(ext)
            && !GENERIC_FILENAMES.contains(&norm)
        {
            out.insert(norm.to_owned());
        }
    }
}

fn path_matches(item_path: &str, observed_path: &str) -> bool {
    if item_path == observed_path {
        return true;
    }
    if suffix_on_slash(observed_path, item_path) {
        return true;
    }
    item_path.contains('/') && suffix_on_slash(item_path, observed_path)
}

fn suffix_on_slash(haystack: &str, needle: &str) -> bool {
    if haystack.len() <= needle.len() || !haystack.ends_with(needle) {
        return false;
    }
    haystack.as_bytes()[haystack.len() - needle.len() - 1] == b'/'
}

fn extract_identifiers(text: &str, out: &mut HashSet<String>, cap: usize) {
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '"' | '\'' | '`'
            )
    }) {
        if out.len() >= cap {
            return;
        }
        let tok = raw.trim_end_matches(['.', ':', '!', '?']);
        if tok.len() < 4 || tok.len() > 128 {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            continue;
        }
        if let Some(flag_rest) = tok.strip_prefix("--")
            && flag_rest.len() >= 2
            && flag_rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        {
            out.insert(lower);
            continue;
        }
        if tok.contains("::")
            && tok.len() >= 5
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':'))
            && tok.bytes().any(|b| b.is_ascii_alphabetic())
        {
            out.insert(lower.clone());
            if let Some(tail) = tok.rsplit("::").next()
                && is_identifier_word(tail)
                && out.len() < cap
            {
                out.insert(tail.to_ascii_lowercase());
            }
            continue;
        }
        if tok.contains('/') {
            continue;
        }
        if let Some((head, tail)) = tok.split_once('.')
            && !tail.contains('.')
            && head.len() >= 3
            && tail.len() >= 3
            && head.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && head.bytes().any(|b| b.is_ascii_alphabetic())
            && tail.bytes().any(|b| b.is_ascii_alphabetic())
            && !is_code_extension(&tail.to_ascii_lowercase())
        {
            out.insert(lower);
            continue;
        }
        if is_identifier_word(tok) {
            out.insert(lower);
        }
    }
}

fn is_identifier_word(tok: &str) -> bool {
    if tok.len() < 4 || !tok.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return false;
    }
    let alpha_count = tok.bytes().filter(u8::is_ascii_alphabetic).count();
    if alpha_count < 2 {
        return false;
    }
    if tok.contains('_') {
        return !tok.bytes().all(|b| b == b'_');
    }
    if tok.len() >= 5 {
        let bytes = tok.as_bytes();
        for w in bytes.windows(2) {
            if w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase() {
                return true;
            }
        }
    }
    false
}

fn extract_quoted_spans(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for delim in ['`', '"'] {
        let mut rest = text;
        while let Some(start) = rest.find(delim) {
            let after = &rest[start + 1..];
            if delim == '`' && after.starts_with("``") {
                rest = &after[2..];
                continue;
            }
            let Some(end) = after.find(delim) else {
                break;
            };
            let inner = &after[..end];
            rest = &after[end + 1..];
            if inner.contains('\n') {
                continue;
            }
            let norm = normalize_whitespace(inner);
            let min_len = if delim == '`'
                && (norm.contains('/') || norm.contains('_') || norm.starts_with("--"))
            {
                4
            } else {
                6
            };
            if (min_len..=120).contains(&norm.len())
                && norm.bytes().any(|b| b.is_ascii_alphabetic())
                && !is_stopword(&norm)
                && !out.contains(&norm)
            {
                out.push(norm);
            }
        }
    }
    out
}

fn extract_rare_tokens(text: &str, out: &mut HashSet<String>, cap: usize) {
    for raw in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if out.len() >= cap {
            return;
        }
        if raw.len() < 5 || raw.len() > 64 {
            continue;
        }
        if !raw.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if !is_stopword(&lower) {
            out.insert(lower);
        }
    }
}

fn is_stopword(word: &str) -> bool {
    STOPWORDS.binary_search(&word).is_ok()
}

fn normalize_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(4096));
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn contains_span(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    let first_alnum = needle_bytes[0].is_ascii_alphanumeric();
    let last_alnum = needle_bytes[needle_bytes.len() - 1].is_ascii_alphanumeric();
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = !first_alnum || start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = !last_alnum || end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
        while offset < haystack.len() && !haystack.is_char_boundary(offset) {
            offset += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn injected(id: &str, kind: ItemKind, content: &str) -> InjectedItem {
        InjectedItem {
            id: id.to_owned(),
            kind,
            tokens: 20,
            content: content.to_owned(),
        }
    }

    #[test]
    fn stopwords_and_extensions_are_sorted() {
        assert!(STOPWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(CODE_EXTENSIONS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn marks_used_on_tool_path_and_identifier_hits() {
        let tracker = UsefulnessTracker::default();
        tracker.record_injected(
            "s1",
            &[
                injected(
                    "m-path",
                    ItemKind::Memory,
                    "[fact] Always validate inputs in src/foo.rs before writing.",
                ),
                injected(
                    "m-ident",
                    ItemKind::Memory,
                    "Call pack_tracked when enforcing injection budgets.",
                ),
                injected(
                    "m-unused",
                    ItemKind::Memory,
                    "Redis sentinel failover runs on port 26379 in staging.",
                ),
            ],
        );
        tracker.record_tool(
            "s1",
            "Read",
            Some(&json!({"file_path": "/repo/workspace/src/foo.rs"})),
        );
        tracker.record_tool("s1", "Grep", Some(&json!({"pattern": "pack_tracked"})));

        let Some(report) = tracker.finish("s1") else {
            panic!("expected session usefulness report");
        };
        assert_eq!(report.used, 2);
        assert_eq!(report.unused, 1);
        assert_eq!(report.misleading, 0);
        assert_eq!(
            report.items,
            vec![
                ItemVerdict {
                    id: "m-path".to_owned(),
                    kind: ItemKind::Memory,
                    verdict: Verdict::Used,
                    signal: Some(Signal::ToolPath),
                },
                ItemVerdict {
                    id: "m-ident".to_owned(),
                    kind: ItemKind::Memory,
                    verdict: Verdict::Used,
                    signal: Some(Signal::ToolPath),
                },
                ItemVerdict {
                    id: "m-unused".to_owned(),
                    kind: ItemKind::Memory,
                    verdict: Verdict::Unused,
                    signal: None,
                },
            ]
        );
    }

    #[test]
    fn marks_used_on_assistant_quote_or_rare_token_overlap() {
        let tracker = UsefulnessTracker::default();
        tracker.record_injected(
            "s2",
            &[
                injected(
                    "m-span",
                    ItemKind::Playbook,
                    "Use `pg_dump --format=custom` to capture a billing snapshot.",
                ),
                injected(
                    "m-tokens",
                    ItemKind::Memory,
                    "Ad-hoc codesign macOS binaries after installation with hardened runtime.",
                ),
                injected(
                    "m-unrelated",
                    ItemKind::Memory,
                    "Kubernetes ingress annotations require cert-manager issuer annotations.",
                ),
            ],
        );
        tracker.record_assistant(
            "s2",
            "I ran `pg_dump --format=custom` and will codesign the macOS binaries with hardened runtime after installation.",
        );

        let Some(report) = tracker.finish("s2") else {
            panic!("expected report");
        };
        assert_eq!(report.used, 2);
        assert_eq!(report.unused, 1);
        assert_eq!(report.misleading, 0);
        assert_eq!(report.items[0].verdict, Verdict::Used);
        assert_eq!(report.items[0].signal, Some(Signal::Quote));
        assert_eq!(report.items[1].verdict, Verdict::Used);
        assert_eq!(report.items[1].signal, Some(Signal::Quote));
        assert_eq!(report.items[2].verdict, Verdict::Unused);
        assert_eq!(report.items[2].signal, None);
    }

    #[test]
    fn correct_retract_and_forget_mark_injected_items_misleading() {
        let tracker = UsefulnessTracker::default();
        tracker.record_injected(
            "s3",
            &[
                injected(
                    "m-bad-1",
                    ItemKind::Memory,
                    "Deploy src/foo.rs via legacy heroku pipeline.",
                ),
                injected(
                    "curated:m-bad-2,m-good",
                    ItemKind::Curator,
                    "[curated | from:m-bad-2,m-good] Restart worker via systemctl reload.",
                ),
            ],
        );
        tracker.record_tool("s3", "Edit", Some(&json!({"file_path": "src/foo.rs"})));
        tracker.record_tool(
            "s3",
            "mcp__superaligned__correct",
            Some(&json!({"replaces": "m-bad-1", "content": "Deploy via flyctl."})),
        );
        tracker.record_tool("s3", "forget", Some(&json!({"ids": ["m-bad-2"]})));

        let Some(report) = tracker.finish("s3") else {
            panic!("expected report");
        };
        assert_eq!(report.used, 0);
        assert_eq!(report.unused, 1);
        assert_eq!(report.misleading, 2);
        assert_eq!(report.items[0].id, "m-bad-1");
        assert_eq!(report.items[0].verdict, Verdict::Misleading);
        assert_eq!(report.items[0].signal, Some(Signal::Correct));
        assert_eq!(report.items[1].id, "m-bad-2");
        assert_eq!(report.items[1].kind, ItemKind::Curator);
        assert_eq!(report.items[1].verdict, Verdict::Misleading);
        assert_eq!(report.items[1].signal, Some(Signal::Correct));
        assert_eq!(report.items[2].id, "m-good");
        assert_eq!(report.items[2].verdict, Verdict::Unused);
        assert_eq!(report.targets(), vec!["m-bad-1", "m-bad-2", "m-good"]);
        let payload = report.payload();
        assert_eq!(payload["used"], json!(0));
        assert_eq!(payload["unused"], json!(1));
        assert_eq!(payload["misleading"], json!(2));
    }

    #[test]
    fn empty_session_produces_no_report() {
        let tracker = UsefulnessTracker::default();
        tracker.record_tool("empty", "Read", Some(&json!({"file_path": "src/foo.rs"})));
        tracker.record_assistant("empty", "All done.");
        assert!(tracker.finish("empty").is_none());
    }

    #[test]
    fn rolling_penalty_threshold_decay_reuse_and_pinned_exemption() {
        let tracker = UsefulnessTracker::new();
        let base = 1_700_000_000_i64;
        let item = injected(
            "m-noisy",
            ItemKind::Memory,
            "[principle] Bearer sk-ant-secretvalue123456789012345678901234567890",
        );
        for i in 0..(IGNORED_MIN_INJECTIONS - 1) {
            tracker.record_injected_with_meta(
                &format!("s-{i}"),
                std::slice::from_ref(&item),
                Some("billing"),
                &HashSet::new(),
                base,
            );
        }
        assert!((tracker.penalty_factor("m-noisy", false, base) - 1.0).abs() < 1e-12);
        assert!(tracker.top_ignored(10, base).is_empty());

        tracker.record_injected_with_meta(
            "s-last",
            std::slice::from_ref(&item),
            Some("billing"),
            &HashSet::new(),
            base,
        );
        assert!(
            (tracker.penalty_factor("m-noisy", false, base) - MIN_PENALTY_FACTOR).abs() < 1e-12
        );
        assert!((tracker.penalty_factor("m-noisy", true, base) - 1.0).abs() < 1e-12);

        let mid = base + COOLDOWN_DECAY_SECS / 2;
        assert!((tracker.penalty_factor("m-noisy", false, mid) - 0.625).abs() < 1e-6);

        let expired = base + COOLDOWN_DECAY_SECS;
        assert!((tracker.penalty_factor("m-noisy", false, expired) - 1.0).abs() < 1e-12);

        let top = tracker.top_ignored(10, base);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].id, "m-noisy");
        assert_eq!(top[0].injected_count, IGNORED_MIN_INJECTIONS);
        assert_eq!(top[0].used_count, 0);
        assert_eq!(top[0].workspace.as_deref(), Some("billing"));
        assert!(top[0].cooling_down);
        assert!((top[0].penalty_factor - MIN_PENALTY_FACTOR).abs() < 1e-12);
        assert!(!top[0].pinned);
        assert!(!top[0].label.contains("sk-ant-secretvalue"));

        let top_expired = tracker.top_ignored(10, expired);
        assert_eq!(top_expired.len(), 1);
        assert!(!top_expired[0].cooling_down);
        assert!((top_expired[0].penalty_factor - 1.0).abs() < 1e-12);

        tracker.record_used("m-noisy", mid);
        assert!((tracker.penalty_factor("m-noisy", false, mid) - 1.0).abs() < 1e-12);
        assert!(tracker.top_ignored(10, mid).is_empty());

        let pinned_item = injected("m-pin", ItemKind::Memory, "Pinned global rule");
        let pinned_set = HashSet::from(["m-pin".to_owned()]);
        for i in 0..(IGNORED_MIN_INJECTIONS + 5) {
            tracker.record_injected_with_meta(
                &format!("sp-{i}"),
                std::slice::from_ref(&pinned_item),
                None,
                &pinned_set,
                base,
            );
        }
        assert!((tracker.penalty_factor("m-pin", false, base) - 1.0).abs() < 1e-12);
        assert!(tracker.top_ignored(10, base).is_empty());
    }

    #[test]
    fn finish_at_marks_used_and_clears_cooldown_and_sync_pinned_exempts() {
        let tracker = UsefulnessTracker::new();
        let base = 1_700_000_000_i64;
        let item = injected(
            "m-recover",
            ItemKind::Memory,
            "Always run cargo_clippy_check in workers/default/src/usefulness.rs",
        );
        for i in 0..IGNORED_MIN_INJECTIONS {
            tracker.record_injected_with_meta(
                &format!("sr-{i}"),
                std::slice::from_ref(&item),
                Some("superaligned"),
                &HashSet::new(),
                base,
            );
        }
        assert!(tracker.penalty_factor("m-recover", false, base) < 1.0);
        tracker.record_tool(
            "sr-19",
            "Grep",
            Some(&json!({"pattern": "cargo_clippy_check"})),
        );
        let report = tracker
            .finish_at("sr-19", base + 60)
            .unwrap_or_else(|| panic!("expected report"));
        assert_eq!(report.used, 1);
        assert!((tracker.penalty_factor("m-recover", false, base + 60) - 1.0).abs() < 1e-12);

        let pin_later = injected("m-pin-later", ItemKind::Memory, "Eventually pinned rule");
        for i in 0..IGNORED_MIN_INJECTIONS {
            tracker.record_injected_with_meta(
                &format!("spl-{i}"),
                std::slice::from_ref(&pin_later),
                None,
                &HashSet::new(),
                base,
            );
        }
        assert!(tracker.penalty_factor("m-pin-later", false, base) < 1.0);
        tracker.sync_pinned("m-pin-later", true);
        assert!((tracker.penalty_factor("m-pin-later", false, base) - 1.0).abs() < 1e-12);
        assert!(tracker.top_ignored(10, base).is_empty());
    }

    #[test]
    fn rolling_stats_persist_atomically_and_recover_from_corrupt_file() {
        let dir = std::env::temp_dir().join(format!(
            "sa-usefulness-persist-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let base = 1_700_000_000_i64;
        {
            let tracker = UsefulnessTracker::open(&dir);
            let item = injected("m-persist", ItemKind::Memory, "Persistent noisy note");
            for i in 0..(IGNORED_MIN_INJECTIONS + 2) {
                tracker.record_injected_with_meta(
                    &format!("p-{i}"),
                    std::slice::from_ref(&item),
                    Some("alpha"),
                    &HashSet::new(),
                    base,
                );
            }
        }
        let path = dir.join(USEFULNESS_FILE);
        assert!(path.exists());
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
        let reopened = UsefulnessTracker::open(&dir);
        let top = reopened.top_ignored(5, base);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].id, "m-persist");
        assert_eq!(top[0].injected_count, IGNORED_MIN_INJECTIONS + 2);
        assert!(top[0].cooling_down);

        std::fs::write(&path, "{not valid json").unwrap_or_else(|e| panic!("{e}"));
        let recovered = UsefulnessTracker::open(&dir);
        assert!(recovered.top_ignored(5, base).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
