use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bfm::aclp::ContextItem;
use bfm::{Client, Recall, RecalledMemory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{CuratorConfig, CuratorMode};

const MAX_SESSIONS: usize = 1024;
const MAX_ITEMS_PER_SESSION: usize = 8;
const MAX_QUERY_CHARS: usize = 600;
const MAX_CANDIDATE_CHARS: usize = 500;

const CURATOR_SYSTEM_PROMPT: &str = "You are a precision memory context curator for an agent session. Given the workspace, recent session context, the trigger event, and candidate memories (each with an explicit id), return strict JSON {\"items\": [{\"text\": \"...\", \"source_ids\": [\"mem-...\"]}]} containing 0 to 3 concise, directly actionable guidance items grounded strictly in the provided candidates, or {\"items\": []} when nothing is clearly relevant right now. Never invent facts, never extrapolate beyond the candidates, and cite only valid candidate ids from the provided list in source_ids. Return JSON only.";

#[must_use]
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4).max(1)
}

#[must_use]
pub fn item_fingerprint(source_ids: &[String], text: &str) -> String {
    let mut ids: Vec<&str> = source_ids.iter().map(String::as_str).collect();
    ids.sort_unstable();
    ids.dedup();
    let norm_text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    format!("{}|{}", ids.join(","), norm_text)
}

#[derive(Clone, Debug)]
pub struct CuratedItem {
    pub text: String,
    pub source_ids: Vec<String>,
    pub created_at: Instant,
    pub fingerprint: String,
}

impl CuratedItem {
    #[must_use]
    pub fn new(text: String, source_ids: Vec<String>, created_at: Instant) -> Self {
        let fingerprint = item_fingerprint(&source_ids, &text);
        Self {
            text,
            source_ids,
            created_at,
            fingerprint,
        }
    }
}

#[derive(Default)]
pub struct SessionOutbox {
    queues: Mutex<HashMap<String, VecDeque<CuratedItem>>>,
}

impl SessionOutbox {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&self, session: &str, items: Vec<CuratedItem>, ttl: Duration) -> (usize, usize) {
        if items.is_empty() {
            return (0, 0);
        }
        let mut map = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        if !map.contains_key(session) && map.len() >= MAX_SESSIONS {
            let stalest = map
                .iter()
                .min_by_key(|(_, q)| q.front().map(|i| i.created_at))
                .map(|(k, _)| k.clone());
            if let Some(key) = stalest {
                map.remove(&key);
            }
        }
        let queue = map.entry(session.to_owned()).or_default();
        queue.retain(|item| item.created_at.elapsed() < ttl);

        let mut queued = 0usize;
        let mut dropped_dedup = 0usize;
        for item in items {
            if item.created_at.elapsed() >= ttl {
                continue;
            }
            if queue
                .iter()
                .any(|existing| existing.fingerprint == item.fingerprint)
            {
                dropped_dedup += 1;
                continue;
            }
            while queue.len() >= MAX_ITEMS_PER_SESSION {
                queue.pop_front();
            }
            queue.push_back(item);
            queued += 1;
        }
        if queue.is_empty() {
            map.remove(session);
        }
        (queued, dropped_dedup)
    }

    pub fn drain(
        &self,
        session: &str,
        max_items: usize,
        max_tokens: usize,
        max_bytes: usize,
        ttl: Duration,
        already_injected: &HashSet<String>,
    ) -> (Vec<ContextItem>, Vec<String>) {
        if max_items == 0 || max_tokens == 0 || max_bytes == 0 {
            return (Vec::new(), Vec::new());
        }
        let mut map = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(queue) = map.get_mut(session) else {
            return (Vec::new(), Vec::new());
        };
        queue.retain(|item| item.created_at.elapsed() < ttl);

        let mut delivered = Vec::new();
        let mut injected_sources = Vec::new();
        let mut seen_sources = already_injected.clone();
        let mut remaining = VecDeque::new();
        let mut used_tokens = 0usize;
        let mut used_bytes = 2usize;

        while let Some(item) = queue.pop_front() {
            if item.source_ids.is_empty()
                || item.source_ids.iter().all(|id| seen_sources.contains(id))
            {
                continue;
            }
            let joined_ids = item.source_ids.join(",");
            let content = format!("[curated | from:{joined_ids}] {}", item.text);
            let ctx_item = ContextItem::with_id(format!("curated:{joined_ids}"), content);
            let tokens = estimate_tokens(&ctx_item.content);
            let encoded = serde_json::to_vec(&ctx_item).map_or(usize::MAX, |b| b.len());
            let byte_cost = encoded.saturating_add(usize::from(!delivered.is_empty()));

            if delivered.len() < max_items
                && used_tokens.saturating_add(tokens) <= max_tokens
                && used_bytes.saturating_add(byte_cost) <= max_bytes
            {
                used_tokens = used_tokens.saturating_add(tokens);
                used_bytes = used_bytes.saturating_add(byte_cost);
                for id in &item.source_ids {
                    if seen_sources.insert(id.clone()) {
                        injected_sources.push(id.clone());
                    }
                }
                delivered.push(ctx_item);
            } else if tokens > max_tokens || encoded.saturating_add(2) > max_bytes {
                continue;
            } else {
                remaining.push_back(item);
            }
        }

        if remaining.is_empty() {
            map.remove(session);
        } else {
            *queue = remaining;
        }
        (delivered, injected_sources)
    }

    pub fn clear(&self, session: &str) {
        self.queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }

    #[must_use]
    pub fn len_for(&self, session: &str) -> usize {
        self.queues
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .map_or(0, VecDeque::len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CuratorTriggerKind {
    SessionStart,
    Prompt,
    ToolSignal,
}

impl CuratorTriggerKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::Prompt => "prompt",
            Self::ToolSignal => "tool_signal",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CuratorTrigger {
    pub session_id: String,
    pub kind: CuratorTriggerKind,
    pub graph: String,
    pub workspace: Option<String>,
    pub isolated_group_ws: Option<String>,
    pub query: String,
    pub recent_context: Vec<(String, String)>,
    pub already_injected: HashSet<String>,
}

#[derive(Default)]
struct CuratorMetrics {
    runs: AtomicU64,
    queued: AtomicU64,
    delivered: AtomicU64,
    dropped_ungrounded: AtomicU64,
    dropped_dedup: AtomicU64,
    errors: AtomicU64,
    timeouts: AtomicU64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CuratorMetricsSnapshot {
    pub mode: &'static str,
    pub runs: u64,
    pub queued: u64,
    pub delivered: u64,
    pub dropped_ungrounded: u64,
    pub dropped_dedup: u64,
    pub errors: u64,
    pub timeouts: u64,
}

#[derive(Default)]
struct SessionRunnerState {
    in_flight: bool,
    pending: Option<CuratorTrigger>,
    last_run: Option<Instant>,
    generation: u64,
}

struct CuratorInner {
    cfg: CuratorConfig,
    client: Client,
    http: Option<reqwest::Client>,
    outbox: SessionOutbox,
    runners: Mutex<HashMap<String, SessionRunnerState>>,
    metrics: CuratorMetrics,
}

#[derive(Clone)]
pub struct Curator {
    inner: Arc<CuratorInner>,
}

#[derive(Deserialize)]
struct RawCuratorReply {
    items: Vec<RawCuratedItem>,
}

#[derive(Deserialize)]
struct RawCuratedItem {
    #[serde(default)]
    text: String,
    #[serde(default)]
    source_ids: Vec<String>,
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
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

fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.split_once('\n').map_or(rest, |(_, body)| body);
        if let Some(body) = after_lang.strip_suffix("```") {
            return body.trim();
        }
    }
    trimmed
}

fn extract_choice_content(raw: &Value) -> Option<String> {
    let content = raw.pointer("/choices/0/message/content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_owned());
    }
    let arr = content.as_array()?;
    let parts: Vec<&str> = arr
        .iter()
        .filter_map(|part| {
            part.as_str().or_else(|| {
                part.as_object()
                    .and_then(|obj| obj.get("text").and_then(Value::as_str))
            })
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn chat_completions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_owned()
    } else {
        format!("{base}/chat/completions")
    }
}

async fn filter_group_memories(
    client: &Client,
    graph: &str,
    group_ws: &str,
    memories: Vec<RecalledMemory>,
) -> Vec<RecalledMemory> {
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

fn build_user_prompt(
    trigger: &CuratorTrigger,
    candidates: &[RecalledMemory],
    max_items: usize,
) -> String {
    let workspace = trigger
        .workspace
        .as_deref()
        .map(crate::scrub::scrub_text)
        .unwrap_or_else(|| "none".to_owned());
    let query = truncate_chars(&crate::scrub::scrub_text(&trigger.query), MAX_QUERY_CHARS);
    let recent: Vec<Value> = trigger
        .recent_context
        .iter()
        .map(|(kind, text)| {
            json!({
                "role": kind,
                "text": crate::scrub::scrub_text(text),
            })
        })
        .collect();
    let cand_json: Vec<Value> = candidates
        .iter()
        .map(|m| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_owned(), json!(m.id));
            if let Some(cat) = m
                .category
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj.insert("category".to_owned(), json!(cat));
            }
            if let Some(entity) = m
                .entity_ref
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                obj.insert(
                    "entity_ref".to_owned(),
                    json!(crate::scrub::scrub_text(entity)),
                );
            }
            let content =
                truncate_chars(&crate::scrub::scrub_text(&m.content), MAX_CANDIDATE_CHARS);
            obj.insert("content".to_owned(), json!(content));
            Value::Object(obj)
        })
        .collect();

    json!({
        "workspace": workspace,
        "trigger": trigger.kind.as_str(),
        "query": query,
        "max_items": max_items,
        "recent_context": recent,
        "candidates": cand_json,
    })
    .to_string()
}

impl Curator {
    pub fn new(cfg: CuratorConfig, client: Client) -> Result<Self, String> {
        let enabled = cfg.mode == CuratorMode::Async
            && cfg
                .base_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && cfg.model.as_deref().is_some_and(|s| !s.trim().is_empty());
        let http = if enabled {
            let c = reqwest::Client::builder()
                .tls_backend_preconfigured(crate::tls_config())
                .timeout(Duration::from_millis(cfg.timeout_ms.max(1)))
                .build()
                .map_err(|e| format!("build curator http client: {e}"))?;
            Some(c)
        } else {
            None
        };
        Ok(Self {
            inner: Arc::new(CuratorInner {
                cfg,
                client,
                http,
                outbox: SessionOutbox::new(),
                runners: Mutex::new(HashMap::new()),
                metrics: CuratorMetrics::default(),
            }),
        })
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.http.is_some()
    }

    #[must_use]
    pub fn mode(&self) -> CuratorMode {
        self.inner.cfg.mode
    }

    #[must_use]
    pub fn outbox(&self) -> &SessionOutbox {
        &self.inner.outbox
    }

    #[must_use]
    pub fn metrics_snapshot(&self) -> CuratorMetricsSnapshot {
        CuratorMetricsSnapshot {
            mode: self.inner.cfg.mode.as_str(),
            runs: self.inner.metrics.runs.load(Ordering::Relaxed),
            queued: self.inner.metrics.queued.load(Ordering::Relaxed),
            delivered: self.inner.metrics.delivered.load(Ordering::Relaxed),
            dropped_ungrounded: self
                .inner
                .metrics
                .dropped_ungrounded
                .load(Ordering::Relaxed),
            dropped_dedup: self.inner.metrics.dropped_dedup.load(Ordering::Relaxed),
            errors: self.inner.metrics.errors.load(Ordering::Relaxed),
            timeouts: self.inner.metrics.timeouts.load(Ordering::Relaxed),
        }
    }

    pub fn drain(
        &self,
        session: &str,
        max_items: usize,
        max_tokens: usize,
        max_bytes: usize,
        already_injected: &HashSet<String>,
    ) -> (Vec<ContextItem>, Vec<String>) {
        let cap_items = max_items.min(self.inner.cfg.max_items);
        let cap_tokens = max_tokens.min(self.inner.cfg.max_tokens);
        let ttl = Duration::from_secs(self.inner.cfg.ttl_secs);
        let (items, sources) = self.inner.outbox.drain(
            session,
            cap_items,
            cap_tokens,
            max_bytes,
            ttl,
            already_injected,
        );
        if !items.is_empty() {
            self.inner
                .metrics
                .delivered
                .fetch_add(items.len() as u64, Ordering::Relaxed);
        }
        (items, sources)
    }

    pub fn clear_session(&self, session: &str) {
        self.inner.outbox.clear(session);
        let mut map = self
            .inner
            .runners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(state) = map.get_mut(session) {
            state.pending = None;
            state.generation = state.generation.wrapping_add(1);
            if !state.in_flight {
                map.remove(session);
            }
        }
    }

    pub fn trigger(&self, trigger: CuratorTrigger) {
        if !self.is_enabled() || trigger.query.trim().is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let (initial_wait, generation) = {
            let mut map = self
                .inner
                .runners
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !map.contains_key(&trigger.session_id) && map.len() >= MAX_SESSIONS {
                map.retain(|_, s| s.in_flight || s.pending.is_some());
                if map.len() >= MAX_SESSIONS {
                    return;
                }
            }
            let state = map.entry(trigger.session_id.clone()).or_default();
            if state.in_flight {
                state.pending = Some(trigger);
                return;
            }
            state.in_flight = true;
            let min_interval = Duration::from_millis(self.inner.cfg.min_interval_ms);
            let wait = state
                .last_run
                .and_then(|last| min_interval.checked_sub(last.elapsed()))
                .unwrap_or(Duration::ZERO);
            (wait, state.generation)
        };

        let inner = Arc::clone(&self.inner);
        let session_id = trigger.session_id.clone();
        handle.spawn(async move {
            let mut current = trigger;
            let mut wait = initial_wait;
            let mut run_gen = generation;
            loop {
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }

                let should_run = {
                    let mut map = inner.runners.lock().unwrap_or_else(PoisonError::into_inner);
                    match map.get_mut(&session_id) {
                        Some(state) if state.generation == run_gen => {
                            if let Some(newer) = state.pending.take() {
                                current = newer;
                            }
                            state.last_run = Some(Instant::now());
                            true
                        }
                        Some(state) => {
                            state.in_flight = false;
                            false
                        }
                        None => false,
                    }
                };
                if !should_run {
                    break;
                }

                inner.run_once(current, run_gen).await;

                let next = {
                    let mut map = inner.runners.lock().unwrap_or_else(PoisonError::into_inner);
                    match map.get_mut(&session_id) {
                        Some(state) => {
                            if let Some(pending) = state.pending.take() {
                                let min_interval = Duration::from_millis(inner.cfg.min_interval_ms);
                                let next_wait = state
                                    .last_run
                                    .and_then(|last| min_interval.checked_sub(last.elapsed()))
                                    .unwrap_or(Duration::ZERO);
                                Some((pending, next_wait, state.generation))
                            } else {
                                state.in_flight = false;
                                None
                            }
                        }
                        None => None,
                    }
                };
                match next {
                    Some((pending, next_wait, next_gen)) => {
                        current = pending;
                        wait = next_wait;
                        run_gen = next_gen;
                    }
                    None => break,
                }
            }
        });
    }
}

impl CuratorInner {
    fn generation_matches(&self, session: &str, generation: u64) -> bool {
        self.runners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .is_some_and(|s| s.generation == generation)
    }

    async fn run_once(&self, trigger: CuratorTrigger, generation: u64) {
        let (Some(http), Some(base_url), Some(model)) = (
            self.http.as_ref(),
            self.cfg.base_url.as_deref(),
            self.cfg.model.as_deref(),
        ) else {
            return;
        };

        self.metrics.runs.fetch_add(1, Ordering::Relaxed);

        let mut req = Recall::new(&trigger.query)
            .limit(self.cfg.candidate_limit)
            .session_key(&trigger.session_id)
            .include_source(false)
            .include_context(false)
            .with_memories(true);
        if let Some(group_ws) = &trigger.isolated_group_ws {
            req = req.workspace(group_ws.clone());
        } else if let Some(ws) = &trigger.workspace {
            req = req.workspace(ws.clone());
        }

        let recalled = match self.client.graphs().recall(&trigger.graph, &req).await {
            Ok(res) => res,
            Err(_) => {
                self.metrics.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };

        let mut memories = recalled.memories.unwrap_or_default();
        if let Some(group_ws) = trigger.isolated_group_ws.as_deref() {
            memories =
                filter_group_memories(&self.client, &trigger.graph, group_ws, memories).await;
        }

        let candidates: Vec<RecalledMemory> = memories
            .into_iter()
            .filter(|m| {
                let id = m.id.trim();
                !id.is_empty()
                    && !m.content.trim().is_empty()
                    && !trigger.already_injected.contains(id)
            })
            .collect();
        if candidates.is_empty() {
            return;
        }

        let candidate_ids: HashSet<String> =
            candidates.iter().map(|m| m.id.trim().to_owned()).collect();
        let user_prompt = build_user_prompt(&trigger, &candidates, self.cfg.max_items);
        let url = chat_completions_url(base_url);
        let payload = json!({
            "model": model,
            "temperature": 0.0,
            "max_tokens": 512,
            "messages": [
                {"role": "system", "content": CURATOR_SYSTEM_PROMPT},
                {"role": "user", "content": user_prompt}
            ]
        });

        let mut http_req = http.post(&url).json(&payload);
        if let Some(key) = self.cfg.api_key.as_deref() {
            http_req = http_req.bearer_auth(key);
        }

        let timeout_dur = Duration::from_millis(self.cfg.timeout_ms.max(1));
        let raw_body = match tokio::time::timeout(timeout_dur, async {
            let resp = http_req.send().await?;
            let status = resp.status();
            let text = resp.text().await?;
            Ok::<(reqwest::StatusCode, String), reqwest::Error>((status, text))
        })
        .await
        {
            Ok(Ok((status, text))) if status.is_success() => text,
            Ok(Ok(_)) => {
                self.metrics.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Ok(Err(err)) => {
                if err.is_timeout() {
                    self.metrics.timeouts.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.metrics.errors.fetch_add(1, Ordering::Relaxed);
                }
                return;
            }
            Err(_) => {
                self.metrics.timeouts.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };

        let parsed_envelope: Value = match serde_json::from_str(&raw_body) {
            Ok(v) => v,
            Err(_) => {
                self.metrics.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        let Some(content) = extract_choice_content(&parsed_envelope) else {
            self.metrics.errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let reply: RawCuratorReply = match serde_json::from_str(strip_json_fences(&content)) {
            Ok(r) => r,
            Err(_) => {
                self.metrics.errors.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };

        let now = Instant::now();
        let mut grounded = Vec::new();
        for item in reply.items {
            let trimmed = item.text.trim();
            if trimmed.is_empty() {
                self.metrics
                    .dropped_ungrounded
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut source_ids = Vec::new();
            for raw_id in item.source_ids {
                let id = raw_id.trim();
                if !id.is_empty() && !source_ids.iter().any(|existing| existing == id) {
                    source_ids.push(id.to_owned());
                }
            }
            let all_valid = !source_ids.is_empty()
                && source_ids.iter().all(|id| candidate_ids.contains(id))
                && source_ids
                    .iter()
                    .any(|id| !trigger.already_injected.contains(id));
            if !all_valid {
                self.metrics
                    .dropped_ungrounded
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let scrubbed = crate::scrub::scrub_text(trimmed);
            let final_text = scrubbed.trim();
            if final_text.is_empty() {
                self.metrics
                    .dropped_ungrounded
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            grounded.push(CuratedItem::new(final_text.to_owned(), source_ids, now));
            if grounded.len() >= self.cfg.max_items {
                break;
            }
        }

        if grounded.is_empty() || !self.generation_matches(&trigger.session_id, generation) {
            return;
        }

        let ttl = Duration::from_secs(self.cfg.ttl_secs);
        let (queued, dropped_dedup) = self.outbox.enqueue(&trigger.session_id, grounded, ttl);
        if queued > 0 {
            self.metrics
                .queued
                .fetch_add(queued as u64, Ordering::Relaxed);
        }
        if dropped_dedup > 0 {
            self.metrics
                .dropped_dedup
                .fetch_add(dropped_dedup as u64, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbox_deduplicates_enforces_ttl_caps_queue_and_respects_budget() {
        let outbox = SessionOutbox::new();
        let now = Instant::now();
        let ttl = Duration::from_secs(60);

        let item_a = CuratedItem::new(
            "Use Postgres 18 on port 54329.".to_owned(),
            vec!["m2".to_owned(), "m1".to_owned()],
            now,
        );
        let item_a_dup = CuratedItem::new(
            "  use   postgres 18 on port 54329. ".to_owned(),
            vec!["m1".to_owned(), "m2".to_owned()],
            now,
        );
        let (queued, dedup) = outbox.enqueue("s1", vec![item_a, item_a_dup], ttl);
        assert_eq!(queued, 1);
        assert_eq!(dedup, 1);
        assert_eq!(outbox.len_for("s1"), 1);

        let expired = CuratedItem::new(
            "Old note".to_owned(),
            vec!["m-old".to_owned()],
            now.checked_sub(Duration::from_secs(120)).unwrap_or(now),
        );
        let (q_exp, _) = outbox.enqueue("s1", vec![expired], ttl);
        assert_eq!(q_exp, 0);

        let many: Vec<CuratedItem> = (0..10)
            .map(|i| CuratedItem::new(format!("Hint {i}"), vec![format!("id-{i}")], now))
            .collect();
        let _ = outbox.enqueue("s-cap", many, ttl);
        assert_eq!(outbox.len_for("s-cap"), MAX_ITEMS_PER_SESSION);

        let injected = HashSet::from(["m1".to_owned(), "m2".to_owned()]);
        let (items_skip, srcs_skip) = outbox.drain("s1", 3, 450, 8192, ttl, &injected);
        assert!(items_skip.is_empty());
        assert!(srcs_skip.is_empty());

        let (items, srcs) = outbox.drain("s-cap", 2, 450, 8192, ttl, &HashSet::new());
        assert_eq!(items.len(), 2);
        assert_eq!(srcs.len(), 2);
        assert!(items[0].content.starts_with("[curated | from:id-2] Hint 2"));
        assert_eq!(outbox.len_for("s-cap"), MAX_ITEMS_PER_SESSION - 2);

        outbox.clear("s-cap");
        assert_eq!(outbox.len_for("s-cap"), 0);
    }

    #[test]
    fn strip_json_fences_handles_plain_and_fenced_json() {
        assert_eq!(strip_json_fences("  {\"items\": []}  "), "{\"items\": []}");
        assert_eq!(
            strip_json_fences("```json\n{\"items\": []}\n```"),
            "{\"items\": []}"
        );
        assert_eq!(
            strip_json_fences("```\n{\"items\": []}\n```"),
            "{\"items\": []}"
        );
    }
}
