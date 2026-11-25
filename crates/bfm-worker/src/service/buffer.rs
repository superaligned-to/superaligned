use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::buffer::TurnBuffer;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingTurn {
    pub role: String,
    pub content: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PendingEntry {
    pub turns: Vec<PendingTurn>,
    pub observation_ids: Vec<String>,
    pub opened_at_ms: Value,
}

pub struct SharedBuffer {
    inner: Mutex<TurnBuffer>,
    key_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SharedBuffer {
    pub fn new(now: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            inner: Mutex::new(TurnBuffer::new(now)),
            key_locks: Mutex::new(HashMap::new()),
        }
    }

    pub async fn key_lock(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut key_locks = self.key_locks.lock().unwrap_or_else(|e| e.into_inner());
            key_locks.retain(|_, g| Arc::strong_count(g) > 1);
            Arc::clone(key_locks.entry(key.to_owned()).or_default())
        };
        lock.lock_owned().await
    }

    pub fn lock(&self) -> MutexGuard<'_, TurnBuffer> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_pending_file_still_parses() {
        let text = r#"{"turns":[{"role":"user","content":"hi","at":"2026-03-01T00:00:00.000Z","tokenId":"tok-a"}],"observationIds":["o1"],"openedAtMs":1772323200000}"#;
        let entry: PendingEntry = serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(entry.turns[0].token_id.as_deref(), Some("tok-a"));
        assert_eq!(entry.observation_ids, ["o1"]);
        assert_eq!(entry.opened_at_ms.as_f64(), Some(1_772_323_200_000.0));
    }
}
