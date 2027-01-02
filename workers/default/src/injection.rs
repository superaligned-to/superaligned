use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};
use superaligned::aclp::ContextItem;

use crate::curator::estimate_tokens;

pub const EVENT_KIND: &str = "memory.injected";

pub const CURATED_PREFIX: &str = "curated:";

#[must_use]
pub fn expand_item_ids(id: &str) -> Vec<&str> {
    match id.strip_prefix(CURATED_PREFIX) {
        Some(srcs) => srcs
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect(),
        None => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed]
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectedItem {
    pub id: String,
    pub kind: ItemKind,
    pub tokens: usize,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    Memory,
    Playbook,
    Curator,
}

impl ItemKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Playbook => "playbook",
            Self::Curator => "curator",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DropReason {
    Budget,
    Size,
    Dedup,
    Workspace,
    SameSession,
    Role,
    Relevance,
    Stale,
}

impl DropReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Budget => "budget",
            Self::Size => "size",
            Self::Dedup => "dedup",
            Self::Workspace => "workspace",
            Self::SameSession => "same_session",
            Self::Role => "role",
            Self::Relevance => "relevance",
            Self::Stale => "stale",
        }
    }
}

#[derive(Debug, Default)]
pub struct Injection {
    items: Vec<InjectedItem>,
    dropped: BTreeMap<(ItemKind, DropReason), Vec<String>>,
    pinned_ids: HashSet<String>,
    degraded: bool,
    recall_ms: Option<u64>,
}

impl Injection {
    pub fn mark_degraded(&mut self) {
        self.degraded = true;
    }

    #[must_use]
    pub fn is_degraded(&self) -> bool {
        self.degraded
    }

    pub fn set_recall_ms(&mut self, ms: u64) {
        self.recall_ms = Some(self.recall_ms.map_or(ms, |prev| prev.saturating_add(ms)));
    }

    #[must_use]
    pub fn recall_ms(&self) -> Option<u64> {
        self.recall_ms
    }

    pub fn add(&mut self, kind: ItemKind, items: &[ContextItem]) {
        for item in items {
            if let Some(id) = item.id.as_deref() {
                self.items.push(InjectedItem {
                    id: id.to_owned(),
                    kind,
                    tokens: estimate_tokens(&item.content),
                    content: item.content.clone(),
                });
            }
        }
    }

    #[must_use]
    pub fn delivered(&self) -> &[InjectedItem] {
        &self.items
    }

    pub fn mark_pinned(&mut self, ids: impl IntoIterator<Item = String>) {
        self.pinned_ids
            .extend(ids.into_iter().filter(|id| !id.trim().is_empty()));
    }

    #[must_use]
    pub fn pinned_ids(&self) -> &HashSet<String> {
        &self.pinned_ids
    }

    pub fn drop_ids(
        &mut self,
        kind: ItemKind,
        reason: DropReason,
        ids: impl IntoIterator<Item = String>,
    ) {
        let mut ids = ids.into_iter().peekable();
        if ids.peek().is_some() {
            self.dropped.entry((kind, reason)).or_default().extend(ids);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.dropped.is_empty()
    }

    #[must_use]
    pub fn tokens(&self) -> usize {
        self.items.iter().map(|i| i.tokens).sum()
    }

    #[must_use]
    pub fn targets(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for item in &self.items {
            out.extend(expand_item_ids(&item.id).into_iter().map(str::to_owned));
        }
        let mut seen = HashSet::new();
        out.retain(|id| !id.is_empty() && seen.insert(id.clone()));
        out
    }

    #[must_use]
    pub fn payload(&self, hook: &str) -> BTreeMap<String, Value> {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "kind": item.kind.as_str(),
                    "tokens": item.tokens,
                })
            })
            .collect();
        let dropped: Vec<Value> = self
            .dropped
            .iter()
            .map(|((kind, reason), ids)| {
                json!({
                    "kind": kind.as_str(),
                    "reason": reason.as_str(),
                    "count": ids.len(),
                    "ids": ids,
                })
            })
            .collect();
        let mut map = BTreeMap::from([
            ("hookEvent".to_owned(), Value::String(hook.to_owned())),
            ("tokensInjected".to_owned(), json!(self.tokens())),
            ("items".to_owned(), Value::Array(items)),
            ("dropped".to_owned(), Value::Array(dropped)),
        ]);
        if let Some(ms) = self.recall_ms {
            map.insert("recallMs".to_owned(), json!(ms));
        }
        map
    }
}

#[must_use]
pub fn pack_tracked(
    items: Vec<ContextItem>,
    max_items: usize,
    max_tokens: usize,
    max_bytes: usize,
) -> (Vec<ContextItem>, Vec<(String, DropReason)>) {
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    let mut used_tokens = 0usize;
    let mut used_bytes = 2usize;
    for item in items {
        let Some(id) = item.id.clone().filter(|id| !id.is_empty()) else {
            continue;
        };
        if item.content.trim().is_empty() {
            continue;
        }
        if max_items == 0 || max_tokens == 0 || max_bytes < 2 || kept.len() >= max_items {
            dropped.push((id, DropReason::Budget));
            continue;
        }
        let tokens = estimate_tokens(&item.content);
        let encoded = serde_json::to_vec(&item).map_or(usize::MAX, |b| b.len());
        let byte_cost = encoded.saturating_add(usize::from(!kept.is_empty()));
        if used_tokens.saturating_add(tokens) > max_tokens {
            dropped.push((id, DropReason::Budget));
            continue;
        }
        if used_bytes.saturating_add(byte_cost) > max_bytes {
            dropped.push((id, DropReason::Size));
            continue;
        }
        used_tokens = used_tokens.saturating_add(tokens);
        used_bytes = used_bytes.saturating_add(byte_cost);
        kept.push(item);
    }
    (kept, dropped)
}

#[must_use]
pub fn in_holdout(session: &str, rate: f64) -> bool {
    if rate <= 0.0 {
        return false;
    }
    let h = session.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    (h % 10_000) as f64 / 10_000.0 < rate
}
