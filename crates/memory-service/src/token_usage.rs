use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use memory_store::port::StoreError;
use memory_store::registry::{read_state, with_state_lock, write_state_file};
use serde_json::Value;

pub const FLUSH_INTERVAL_MS: u64 = 30_000;
const FILE_VERSION: u64 = 1;

pub type TokenUsageMap = BTreeMap<String, String>;

#[derive(Clone, Debug, Default)]
pub struct TokenUsage {
    map: TokenUsageMap,
    changed: bool,
}

impl TokenUsage {
    pub fn new(seed: TokenUsageMap) -> Self {
        Self {
            map: seed,
            changed: false,
        }
    }

    pub fn record(&mut self, token_id: &str, at: &str) {
        if self
            .map
            .get(token_id)
            .is_some_and(|prev| prev.as_str() >= at)
        {
            return;
        }
        self.map.insert(token_id.to_owned(), at.to_owned());
        self.changed = true;
    }

    pub fn last_used_at(&self, token_id: &str) -> Option<&str> {
        self.map.get(token_id).map(String::as_str)
    }

    pub fn snapshot(&self) -> TokenUsageMap {
        self.map.clone()
    }

    pub fn dirty(&self) -> bool {
        self.changed
    }

    pub fn mark_flushed(&mut self) {
        self.changed = false;
    }
}

pub fn token_usage_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("token-usage.json")
}

pub fn parse_usage(raw: &str) -> TokenUsageMap {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return TokenUsageMap::new();
    };
    if parsed.get("version").and_then(Value::as_u64) != Some(FILE_VERSION) {
        return TokenUsageMap::new();
    }
    let Some(used) = parsed.get("lastUsed").and_then(Value::as_object) else {
        return TokenUsageMap::new();
    };
    used.iter()
        .filter_map(|(id, at)| at.as_str().map(|at| (id.clone(), at.to_owned())))
        .collect()
}

pub async fn read_token_usage(data_dir: &Path) -> Result<TokenUsageMap, StoreError> {
    let raw = read_state(&token_usage_path(data_dir)).await?;
    Ok(raw.as_deref().map(parse_usage).unwrap_or_default())
}

pub async fn open_token_usage(data_dir: &Path) -> Result<TokenUsage, StoreError> {
    Ok(TokenUsage::new(read_token_usage(data_dir).await?))
}

pub async fn flush_token_usage(data_dir: &Path, usage: &mut TokenUsage) -> bool {
    if !usage.dirty() {
        return false;
    }
    let target = token_usage_path(data_dir);
    let snap = usage.snapshot();
    let merge = snap.clone();
    let path = target.clone();
    let wrote = with_state_lock(&target, move || async move {
        let raw = read_state(&path).await.ok().flatten();
        let mut merged = raw.as_deref().map(parse_usage).unwrap_or_default();
        for (id, at) in merge {
            if merged.get(&id).is_none_or(|held| *held < at) {
                merged.insert(id, at);
            }
        }
        let body = serde_json::json!({ "version": FILE_VERSION, "lastUsed": merged });
        let text = serde_json::to_string_pretty(&body).unwrap_or_default();
        write_state_file(&path, &format!("{text}\n")).await.is_ok()
    })
    .await;
    if wrote && usage.snapshot() == snap {
        usage.mark_flushed();
    }
    wrote
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_keeps_the_newest_stamp_and_marks_dirty() {
        let mut usage = TokenUsage::default();
        usage.record("a", "2026-01-02T00:00:00.000Z");
        usage.mark_flushed();
        usage.record("a", "2026-01-01T00:00:00.000Z");
        assert!(!usage.dirty());
        assert_eq!(usage.last_used_at("a"), Some("2026-01-02T00:00:00.000Z"));
        usage.record("a", "2026-01-03T00:00:00.000Z");
        assert!(usage.dirty());
    }

    #[test]
    fn parse_requires_the_version_and_string_stamps() {
        let ok = parse_usage(r#"{"version":1,"lastUsed":{"a":"x","b":2}}"#);
        assert_eq!(ok.len(), 1);
        assert!(parse_usage(r#"{"version":2,"lastUsed":{"a":"x"}}"#).is_empty());
        assert!(parse_usage("nope").is_empty());
    }
}
