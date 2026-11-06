use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_context_lifecycle_protocol::protocol::Id;
use agent_context_lifecycle_protocol::server::{ChangeResult, ServerHandle, SessionChange};
use memory_core::js_json::JsonValue;

use super::upstream::{Upstream, object, text};

pub const MAX_SESSIONS: usize = 64;
pub const MAX_IDS: usize = 200;
pub const POLL_BATCH: usize = 50;
pub const POLL_EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Served {
    sessions: VecDeque<(String, Vec<String>)>,
}

impl Served {
    pub fn record(&mut self, session: &str, ids: impl IntoIterator<Item = String>) {
        let idx = match self.sessions.iter().position(|(s, _)| s == session) {
            Some(i) => i,
            None => {
                if self.sessions.len() >= MAX_SESSIONS {
                    self.sessions.pop_front();
                }
                self.sessions.push_back((session.to_owned(), Vec::new()));
                self.sessions.len() - 1
            }
        };
        let Some((_, held)) = self.sessions.get_mut(idx) else {
            return;
        };
        for id in ids {
            if held.contains(&id) {
                continue;
            }
            if held.len() >= MAX_IDS {
                held.remove(0);
            }
            held.push(id);
        }
    }

    pub fn forget(&mut self, session: &str) {
        self.sessions.retain(|(s, _)| s != session);
    }

    pub fn ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.sessions
            .iter()
            .flat_map(|(_, ids)| ids.iter())
            .filter(|id| seen.insert(id.as_str()))
            .cloned()
            .collect()
    }

    pub fn stale(&self, gone: &HashSet<String>) -> Vec<(String, Vec<String>)> {
        self.sessions
            .iter()
            .map(|(s, ids)| {
                let hit: Vec<String> = ids.iter().filter(|i| gone.contains(*i)).cloned().collect();
                (s.clone(), hit)
            })
            .filter(|(_, hit)| !hit.is_empty())
            .collect()
    }

    pub fn retire(&mut self, session: &str, ids: &[String]) {
        if let Some((_, held)) = self.sessions.iter_mut().find(|(s, _)| s == session) {
            held.retain(|i| !ids.contains(i));
        }
    }
}

pub fn missing(result_text: &str) -> Vec<String> {
    JsonValue::from_json_str(result_text)
        .ok()
        .and_then(|v| {
            v.get("missing").and_then(JsonValue::as_array).map(|a| {
                a.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_owned)
                    .collect()
            })
        })
        .unwrap_or_default()
}

fn jitter(every: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    every / 6 * (nanos % 1000) / 1000
}

async fn gone(up: &Upstream, ids: &[String]) -> Option<HashSet<String>> {
    let mut out = HashSet::new();
    for chunk in ids.chunks(POLL_BATCH) {
        let args = object(vec![(
            "ids",
            JsonValue::Array(chunk.iter().map(|i| text(i)).collect()),
        )]);
        match up
            .call_tool("memory_get_many", args, None, up.timeout())
            .await
        {
            Ok(t) => out.extend(missing(&t)),
            Err(f) => {
                up.log(format!("aclp: changes: {}", f.message));
                return None;
            }
        }
    }
    Some(out)
}

pub async fn poll(
    up: Arc<Upstream>,
    served: Arc<Mutex<Served>>,
    handle: ServerHandle,
    every: Duration,
) {
    let mut n = 0u64;
    loop {
        tokio::time::sleep(every + jitter(every)).await;
        let ids = served.lock().map(|s| s.ids()).unwrap_or_default();
        if ids.is_empty() {
            continue;
        }
        let Some(gone) = gone(&up, &ids).await else {
            continue;
        };
        let stale = served.lock().map(|s| s.stale(&gone)).unwrap_or_default();
        for (session, hit) in stale {
            n += 1;
            let (Ok(change_id), Ok(session_id)) =
                (Id::new(format!("memory-{n}")), Id::new(session.clone()))
            else {
                continue;
            };
            let invalidated: Vec<Id> = hit.iter().filter_map(|i| Id::new(i.clone()).ok()).collect();
            let res = handle
                .changed(SessionChange {
                    change_id,
                    session_id,
                    invalidated,
                })
                .await;
            let Ok(mut s) = served.lock() else {
                return;
            };
            match res {
                Ok(ChangeResult::Queued | ChangeResult::Coalesced) => s.retire(&session, &hit),
                _ => s.forget(&session),
            }
        }
    }
}
