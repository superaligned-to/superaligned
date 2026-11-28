//! The in-memory turn store and turn index behind memory sources.

use crate::core::access::{Permit, Read, Write};
use crate::core::log;
use crate::core::temporal::parse_instant;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::core::namespaces::{namespace_set, namespace_set_key};
use crate::core::search::bm25::Bm25Index;
use crate::core::source_turn::{SourceTurn, SourceTurns, linked_turn_ids};
use crate::core::temporal::is_current;
use crate::store::port::StoreError;

use crate::store::port::StorageLike;

use super::MemoryService;
use super::write::ensure_screened;
use crate::service::fault::Fault;
use crate::service::sanitize::{NeverStoreRule, screen_content};
use crate::service::sources;

/// Request payload for storing a single source turn in a graph.
#[derive(Clone, Debug)]
pub struct RecordTurnInput {
    pub id: String,
    pub session_key: String,
    pub role: String,
    pub text: String,
    pub at: Option<String>,
}

/// Outcome of recording a source turn.
#[derive(Clone, Debug)]
pub struct RecordTurnOutcome {
    pub stored: bool,
    pub duplicate: bool,
    pub filtered: bool,
    pub turn: Option<SourceTurn>,
}

/// Response payload for querying source turns in a graph.
#[derive(Clone, Debug)]
pub struct SourceTurnLookup {
    pub turns: Vec<SourceTurn>,
    pub missing: Vec<String>,
}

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

    pub(crate) fn get(&self, namespace: &str, id: &str) -> Option<SourceTurn> {
        self.lock()
            .loaded
            .get(namespace)
            .and_then(|l| l.turns.iter().find(|t| t.id == id).cloned())
    }

    pub(crate) fn list(
        &self,
        namespace: &str,
        ids: Option<&[String]>,
        session_key: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<SourceTurn> {
        let inner = self.lock();
        let Some(loaded) = inner.loaded.get(namespace) else {
            return Vec::new();
        };
        let mut out: Vec<SourceTurn> = loaded
            .turns
            .iter()
            .filter(|t| session_key.is_none_or(|sk| t.session_key == sk))
            .filter(|t| ids.is_none_or(|wanted| wanted.iter().any(|id| id == &t.id)))
            .cloned()
            .collect();
        if let Some(cap) = limit {
            out.truncate(cap);
        }
        out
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

    /// Validates, screens, and durably appends a source turn to the permitted graph.
    pub async fn record_source_turn(
        &self,
        p: Permit<'_, Write>,
        input: RecordTurnInput,
    ) -> Result<RecordTurnOutcome, Fault> {
        self.check_graph(p)?;
        let id = check_turn_id(&input.id)?;
        let session_key = check_non_empty("session_key", &input.session_key)?;
        let role = check_non_empty("role", &input.role)?;
        let raw_text = check_non_empty("text", &input.text)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(id, &policy.never_store))?;
        ensure_screened(screen_content(session_key, &policy.never_store))?;
        ensure_screened(screen_content(role, &policy.never_store))?;
        let at = match input.at.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                ensure_screened(screen_content(raw, &policy.never_store))?;
                if parse_instant(raw).is_none() {
                    return Err(Fault::bad_request(format!(
                        "invalid ISO-8601 timestamp: {raw}"
                    )));
                }
                raw.to_owned()
            }
            None => self.now(),
        };
        let Some(clean_text) = sources::clean(raw_text, &policy.never_store) else {
            return Ok(RecordTurnOutcome {
                stored: false,
                duplicate: false,
                filtered: true,
                turn: None,
            });
        };
        let ns = p.graph().as_str();
        self.sources.load(&self.data_dir, ns).await?;
        if let Some(existing) = self.sources.get(ns, id) {
            return Ok(RecordTurnOutcome {
                stored: false,
                duplicate: true,
                filtered: false,
                turn: Some(existing),
            });
        }
        let stored = self.sources.add(SourceTurn {
            id: id.to_owned(),
            namespace: ns.to_owned(),
            session_key: session_key.to_owned(),
            pos: 0,
            role: role.to_owned(),
            at,
            text: clean_text,
        });
        if let Err(err) = sources::append(&self.data_dir, ns, std::slice::from_ref(&stored)).await {
            self.sources.remove(ns, &HashSet::from([stored.id.clone()]));
            return Err(Fault::from(err));
        }
        if let Some(emb) = self.embeddings.as_deref() {
            let item = [(stored.id.clone(), stored.text.clone())];
            if let Err(err) = sources::embed(&self.data_dir, emb, &item).await {
                log::warn(
                    "service",
                    "source turn not embedded",
                    &[
                        ("namespace", Value::String(ns.to_owned())),
                        ("reason", Value::String(err)),
                    ],
                );
            }
        }
        Ok(RecordTurnOutcome {
            stored: true,
            duplicate: false,
            filtered: false,
            turn: Some(stored),
        })
    }

    /// Reads one source turn from the permitted graph by id.
    pub async fn get_source_turn(
        &self,
        p: Permit<'_, Read>,
        id: &str,
    ) -> Result<Option<SourceTurn>, Fault> {
        self.check_graph(p)?;
        let id = check_turn_id(id)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(id, &policy.never_store))?;
        let ns = p.graph().as_str();
        self.sources.load(&self.data_dir, ns).await?;
        Ok(self.sources.get(ns, id))
    }

    /// Lists source turns in the permitted graph filtered by ids and/or session key.
    pub async fn list_source_turns(
        &self,
        p: Permit<'_, Read>,
        ids: Option<&[String]>,
        session_key: Option<&str>,
        limit: Option<usize>,
    ) -> Result<SourceTurnLookup, Fault> {
        self.check_graph(p)?;
        if limit == Some(0) {
            return Err(Fault::bad_request("limit must be greater than 0"));
        }
        let policy = self.ingest_policy()?;
        if let Some(requested) = ids {
            for id in requested {
                let checked = check_turn_id(id)?;
                ensure_screened(screen_content(checked, &policy.never_store))?;
            }
        }
        let session_filter = session_key.map(str::trim).filter(|s| !s.is_empty());
        if let Some(session) = session_filter {
            ensure_screened(screen_content(session, &policy.never_store))?;
        }
        let ns = p.graph().as_str();
        self.sources.load(&self.data_dir, ns).await?;
        let turns = self.sources.list(ns, ids, session_filter, limit);
        let mut missing = Vec::new();
        if let Some(requested) = ids {
            let present: HashSet<&str> = turns.iter().map(|t| t.id.as_str()).collect();
            for id in requested {
                if !present.contains(id.as_str()) && !missing.iter().any(|m| m == id) {
                    missing.push(id.clone());
                }
            }
        }
        Ok(SourceTurnLookup { turns, missing })
    }
}

fn check_turn_id(raw: &str) -> Result<&str, Fault> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed
            .bytes()
            .any(|b| b == 0 || b == b'/' || b == b'\n' || b == b'\r')
    {
        return Err(Fault::bad_request(
            "turn id must be a safe non-empty string",
        ));
    }
    Ok(trimmed)
}

fn check_non_empty<'a>(field: &str, raw: &'a str) -> Result<&'a str, Fault> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Fault::bad_request(format!(
            "{field} must be a non-empty string"
        )));
    }
    Ok(trimmed)
}
