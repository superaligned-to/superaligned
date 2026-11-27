//! The in-memory turn store and turn index behind memory sources.

use bfm_core::access::{Permit, Write};
use bfm_core::log;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use bfm_core::namespaces::{namespace_set, namespace_set_key};
use bfm_core::search::bm25::Bm25Index;
use bfm_core::source_turn::{SourceTurn, SourceTurns, linked_turn_ids};
use bfm_core::temporal::is_current;
use bfm_store::port::StoreError;

use bfm_store::port::StorageLike;

use super::MemoryService;
use crate::sanitize::NeverStoreRule;
use crate::sources;

/// The source turns of one read set and the lexical index over their text.
pub struct TurnIndex {
    pub turns: SourceTurns,
    pub bm25: Bm25Index,
}

#[derive(Default)]
struct Loaded {
    turns: Vec<SourceTurn>,
    ids: HashSet<String>,
    next: HashMap<String, u32>,
    rev: u64,
}

#[derive(Default)]
struct Inner {
    loaded: HashMap<String, Loaded>,
    sets: HashMap<String, (Vec<u64>, Arc<TurnIndex>)>,
}

#[derive(Default)]
pub(crate) struct SourceStore {
    inner: Mutex<Inner>,
}

impl SourceStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) async fn load(&self, data_dir: &Path, namespace: &str) -> Result<(), StoreError> {
        if self.lock().loaded.contains_key(namespace) {
            return Ok(());
        }
        let turns = sources::read(data_dir, namespace).await?;
        let ids = turns.iter().map(|t| t.id.clone()).collect();
        let mut next: HashMap<String, u32> = HashMap::new();
        for t in &turns {
            let n = next.entry(t.session_key.clone()).or_default();
            *n = (*n).max(t.pos + 1);
        }
        self.lock()
            .loaded
            .entry(namespace.to_owned())
            .or_insert(Loaded {
                turns,
                ids,
                next,
                rev: 0,
            });
        Ok(())
    }

    pub(crate) fn has(&self, namespace: &str, id: &str) -> bool {
        self.lock()
            .loaded
            .get(namespace)
            .is_some_and(|l| l.ids.contains(id))
    }

    pub(crate) fn add(&self, turn: SourceTurn) -> SourceTurn {
        let mut inner = self.lock();
        let l = inner.loaded.entry(turn.namespace.clone()).or_default();
        let n = l.next.entry(turn.session_key.clone()).or_default();
        let turn = SourceTurn { pos: *n, ..turn };
        *n += 1;
        l.ids.insert(turn.id.clone());
        l.turns.push(turn.clone());
        l.rev += 1;
        turn
    }

    pub(crate) fn remove(&self, namespace: &str, ids: &HashSet<String>) {
        let mut inner = self.lock();
        if let Some(l) = inner.loaded.get_mut(namespace) {
            l.turns.retain(|t| !ids.contains(&t.id));
            l.ids.retain(|id| !ids.contains(id));
            l.rev += 1;
        }
    }

    pub(crate) fn index(&self, set: &[String]) -> Option<Arc<TurnIndex>> {
        let set = namespace_set(set);
        let key = namespace_set_key(&set);
        let mut inner = self.lock();
        let gens: Vec<u64> = set
            .iter()
            .map(|ns| inner.loaded.get(ns).map_or(0, |l| l.rev))
            .collect();
        if let Some((held, idx)) = inner.sets.get(&key)
            && *held == gens
        {
            return Some(idx.clone());
        }
        let all: Vec<SourceTurn> = set
            .iter()
            .filter_map(|ns| inner.loaded.get(ns))
            .flat_map(|l| l.turns.iter().cloned())
            .collect();
        if all.is_empty() {
            return None;
        }
        let docs: Vec<(&str, &str)> = all
            .iter()
            .map(|t| (t.id.as_str(), t.text.as_str()))
            .collect();
        let mut bm25 = Bm25Index::new();
        bm25.replace(&docs);
        let idx = Arc::new(TurnIndex {
            turns: SourceTurns::new(all),
            bm25,
        });
        inner.sets.insert(key, (gens, idx.clone()));
        Some(idx)
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Stores `turn` as a source turn of the permit's graph.
    pub async fn record_turn(
        &self,
        p: Permit<'_, Write>,
        turn: SourceTurn,
        never_store: &[NeverStoreRule],
    ) -> Option<SourceTurn> {
        let text = sources::clean(&turn.text, never_store)?;
        let ns = p.graph().as_str().to_owned();
        if let Err(e) = self.sources.load(&self.data_dir, &ns).await {
            log::warn(
                "service",
                "source turns not loaded",
                &[
                    ("namespace", Value::String(ns.to_string())),
                    ("reason", Value::String(e.to_string())),
                ],
            );
            return None;
        }
        let turn = self.sources.add(SourceTurn {
            text,
            namespace: ns.clone(),
            ..turn
        });
        if let Err(e) = sources::append(&self.data_dir, &ns, std::slice::from_ref(&turn)).await {
            log::warn(
                "service",
                "source turn not saved",
                &[
                    ("namespace", Value::String(ns.to_string())),
                    ("reason", Value::String(e.to_string())),
                ],
            );
        }
        if let Some(emb) = self.embeddings.as_deref() {
            let item = [(turn.id.clone(), turn.text.clone())];
            if let Err(e) = sources::embed(&self.data_dir, emb, &item).await {
                log::warn(
                    "service",
                    "source turn not embedded",
                    &[
                        ("namespace", Value::String(ns.to_string())),
                        ("reason", Value::String(e.to_string())),
                    ],
                );
            }
        }
        Some(turn)
    }

    pub async fn has_turn(&self, p: Permit<'_, Write>, observation_id: &str) -> bool {
        let namespace = p.graph().as_str();
        if let Err(e) = self.sources.load(&self.data_dir, namespace).await {
            log::warn(
                "service",
                "source turns not loaded",
                &[
                    ("namespace", Value::String(namespace.to_owned())),
                    ("reason", Value::String(e.to_string())),
                ],
            );
        }
        self.sources
            .has(namespace, &sources::turn_id(observation_id))
    }

    pub fn batch_turns(
        &self,
        namespace: &str,
        observation_ids: &[String],
        turns: &[&str],
        never_store: &[NeverStoreRule],
    ) -> Vec<(String, String)> {
        if observation_ids.len() != turns.len() {
            return Vec::new();
        }
        observation_ids
            .iter()
            .zip(turns)
            .filter_map(|(oid, t)| {
                let id = sources::turn_id(oid);
                let text = sources::clean(t, never_store)?;
                self.sources.has(namespace, &id).then_some((id, text))
            })
            .collect()
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn drop_orphan_turns(
        &self,
        namespace: &str,
        candidates: &HashSet<String>,
    ) -> (HashSet<String>, sources::RemovedTurns) {
        if candidates.is_empty() {
            return (HashSet::new(), sources::RemovedTurns::default());
        }
        let corpus = match self.storage.read_all_memories(Some(namespace)).await {
            Ok(corpus) => corpus,
            Err(e) => {
                log::warn(
                    "service",
                    "source turns not pruned",
                    &[
                        ("namespace", Value::String(namespace.to_string())),
                        ("reason", Value::String(e.to_string())),
                    ],
                );
                return (HashSet::new(), sources::RemovedTurns::default());
            }
        };
        let now_ms = (self.clock.wall_ms)();
        let live: HashSet<String> = corpus
            .iter()
            .filter(|f| is_current(&f.frontmatter, now_ms))
            .flat_map(|f| linked_turn_ids(&f.frontmatter))
            .collect();
        let orphans: HashSet<String> = candidates.difference(&live).cloned().collect();
        if orphans.is_empty() {
            return (HashSet::new(), sources::RemovedTurns::default());
        }
        let removed = sources::remove_collecting_texts(
            &self.data_dir,
            self.embeddings.as_deref(),
            namespace,
            &orphans,
        )
        .await;
        match removed {
            Err(e) => {
                log::warn(
                    "service",
                    "source turns not removed",
                    &[
                        ("namespace", Value::String(namespace.to_string())),
                        ("reason", Value::String(e.to_string())),
                    ],
                );
                (HashSet::new(), sources::RemovedTurns::default())
            }
            Ok((_, details)) => {
                self.sources.remove(namespace, &orphans);
                (orphans, details)
            }
        }
    }

    pub(crate) async fn turn_index(&self, set: &[String]) -> Option<Arc<TurnIndex>> {
        for ns in set {
            if let Err(e) = self.sources.load(&self.data_dir, ns).await {
                log::warn(
                    "service",
                    "source turns not loaded",
                    &[
                        ("namespace", Value::String(ns.to_string())),
                        ("reason", Value::String(e.to_string())),
                    ],
                );
                return None;
            }
        }
        self.sources.index(set)
    }
}
