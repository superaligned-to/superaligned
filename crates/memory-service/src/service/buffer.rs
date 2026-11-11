use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use memory_core::js_json::JsonValue;
use memory_store::pending::PendingBuffer;
use serde::{Deserialize, Serialize};

use crate::buffer::{BufferEntry, Role, Turn, TurnBuffer};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingTurn {
    pub role: String,
    pub content: String,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingEntry {
    pub turns: Vec<PendingTurn>,
    pub observation_ids: Vec<String>,
    pub opened_at_ms: JsonValue,
}

impl PendingEntry {
    fn of(entry: &BufferEntry) -> Self {
        Self {
            turns: entry
                .turns
                .iter()
                .map(|t| PendingTurn {
                    role: t.role.as_str().to_owned(),
                    content: t.content.clone(),
                    at: t.at.clone(),
                    token_id: t.token_id.clone(),
                })
                .collect(),
            observation_ids: entry.observation_ids.clone(),
            opened_at_ms: JsonValue::Number(entry.opened_at_ms),
        }
    }

    fn into_entry(self) -> BufferEntry {
        BufferEntry {
            turns: self
                .turns
                .into_iter()
                .filter_map(|t| {
                    Some(Turn {
                        role: Role::parse(&t.role)?,
                        content: t.content,
                        at: t.at,
                        token_id: t.token_id,
                    })
                })
                .collect(),
            observation_ids: self.observation_ids,
            opened_at_ms: self.opened_at_ms.as_f64().unwrap_or(0.0),
        }
    }
}

pub struct SharedBuffer {
    inner: Mutex<TurnBuffer>,
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SharedBuffer {
    pub fn new(now: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        Self {
            inner: Mutex::new(TurnBuffer::new(now)),
            gates: Mutex::new(HashMap::new()),
        }
    }

    pub async fn gate(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
            gates.retain(|_, g| Arc::strong_count(g) > 1);
            Arc::clone(gates.entry(key.to_owned()).or_default())
        };
        gate.lock_owned().await
    }

    pub fn lock(&self) -> MutexGuard<'_, TurnBuffer> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl PendingBuffer for SharedBuffer {
    type Entry = PendingEntry;

    fn restore(&self, key: &str, entry: Option<PendingEntry>) {
        self.lock()
            .restore(key, entry.map(PendingEntry::into_entry));
    }

    fn snapshot(&self, key: &str) -> Option<PendingEntry> {
        self.lock().snapshot(key).as_ref().map(PendingEntry::of)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_entry_serialises_like_the_node_buffer_entry() {
        let entry = BufferEntry {
            turns: vec![Turn {
                role: Role::User,
                content: "hi".to_owned(),
                at: "2026-03-01T00:00:00.000Z".to_owned(),
                token_id: Some("tok-a".to_owned()),
            }],
            observation_ids: vec!["o1".to_owned()],
            opened_at_ms: 1_772_323_200_000.0,
        };
        let text = serde_json::to_string(&PendingEntry::of(&entry)).unwrap_or_default();
        assert_eq!(
            text,
            r#"{"turns":[{"role":"user","content":"hi","at":"2026-03-01T00:00:00.000Z","tokenId":"tok-a"}],"observationIds":["o1"],"openedAtMs":1772323200000}"#
        );
        let back: PendingEntry = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(back.into_entry(), entry);
    }
}
