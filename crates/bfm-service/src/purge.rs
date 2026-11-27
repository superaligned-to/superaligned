//! Purging memories by age and filter.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use bfm_core::temporal::{is_administratively_removed, is_current, parse_instant};
use bfm_core::types::{MemoryFile, MemoryFrontmatter};
use bfm_store::port::{StorageLike, StoreError};
use bfm_store::registry::vector_store_at;
use bfm_store::vectors::Owner;
use serde::Serialize;

use crate::correction::ledger::erase_corrections;
use crate::embeddings::Embeddings;
use crate::embeddings::vector_store::vector_store_for;
use crate::ingest_log::scrub_ingest_log;
use crate::recall::feedback::erase_recall_feedback_for;
use crate::recall::log::scrub_recall_log;

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

pub struct PurgeDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub data_dir: &'a Path,
    pub now: &'a (dyn Fn() -> String + Sync),
    pub embeddings: Option<&'a dyn Embeddings>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeCandidate {
    pub id: String,
    pub locator: String,
    pub status: String,
    pub age_days: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PurgeFailure {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurgeReport {
    pub namespace: String,
    pub applied: bool,
    pub window_days: f64,
    pub purged: Vec<PurgeCandidate>,
    pub failed: Vec<PurgeFailure>,
    pub feedback_erased: u64,
    pub examined: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PurgeOptions {
    pub window_days: f64,
    pub apply: bool,
}

fn text_of<'a>(fm: &'a MemoryFrontmatter, key: &str) -> Option<&'a str> {
    fm.get(key).and_then(|val| val.as_str())
}

#[must_use]
pub fn purge_candidates(
    corpus: &[MemoryFile],
    window_days: f64,
    now_ms: f64,
) -> Vec<PurgeCandidate> {
    let mut cited: BTreeSet<&str> = BTreeSet::new();
    for file in corpus {
        if !is_current(&file.frontmatter, now_ms) {
            continue;
        }
        let Some(ids) = file
            .frontmatter
            .get("derivedFrom")
            .and_then(|val| val.as_array())
        else {
            continue;
        };
        cited.extend(ids.iter().filter_map(|id| id.as_str()));
    }

    let mut out: Vec<PurgeCandidate> = Vec::new();
    for file in corpus {
        let fm = &file.frontmatter;
        if is_current(fm, now_ms) {
            continue;
        }
        if !is_administratively_removed(fm) {
            continue;
        }
        if fm.get("supersededBy").is_some() || fm.get("supersededAt").is_some() {
            continue;
        }
        if fm.get("invalid_at").is_some() {
            continue;
        }
        if fm.get("confirmedAt").is_none() {
            continue;
        }
        let id = fm.id().unwrap_or_default();
        if cited.contains(id) {
            continue;
        }
        let left = text_of(fm, "forgottenAt")
            .or_else(|| text_of(fm, "archivedAt"))
            .or_else(|| text_of(fm, "updated"))
            .and_then(parse_instant);
        let Some(left) = left else {
            continue;
        };
        let age_days = (now_ms - left) / DAY_MS;
        if age_days <= window_days {
            continue;
        }
        out.push(PurgeCandidate {
            id: id.to_owned(),
            locator: file.locator.clone(),
            status: text_of(fm, "status").unwrap_or("active").to_owned(),
            age_days: age_days.floor() as i64,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn push_unique(dest: &mut Vec<String>, val: &str) {
    let trimmed = val.trim();
    if !trimmed.is_empty() && !dest.iter().any(|existing| existing == trimmed) {
        dest.push(trimmed.to_owned());
    }
}

pub(crate) fn collect_erase_metadata(
    versions: &[MemoryFile],
    needles: &mut Vec<String>,
    sessions: &mut Vec<String>,
) {
    for file in versions {
        push_unique(needles, &file.content);
        for key in ["title", "summary", "slug"] {
            if let Some(val) = file
                .frontmatter
                .get(key)
                .and_then(serde_json::Value::as_str)
            {
                push_unique(needles, val);
            }
        }
        for key in ["sessionKey", "session_key"] {
            if let Some(val) = file
                .frontmatter
                .get(key)
                .and_then(serde_json::Value::as_str)
                && val.trim() != "direct"
            {
                push_unique(sessions, val);
            }
        }
        if let Some(sources) = file
            .frontmatter
            .get("sources")
            .and_then(serde_json::Value::as_array)
        {
            for src in sources {
                if let Some(obj) = src.as_object() {
                    if let Some(quote) = obj.get("quote").and_then(serde_json::Value::as_str) {
                        push_unique(needles, quote);
                    }
                    for key in ["sessionKey", "session_key"] {
                        if let Some(s) = obj.get(key).and_then(serde_json::Value::as_str)
                            && s.trim() != "direct"
                        {
                            push_unique(sessions, s);
                        }
                    }
                }
            }
        }
    }
}

pub(crate) async fn forget_node_vectors(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    ids: &[String],
) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    if let Some(db) = vector_store_at(data_dir) {
        for id in ids {
            db.forget(Owner::Node, id)
                .await
                .map_err(|err| err.to_string())?;
        }
        return Ok(());
    }
    if let Some(embeddings) = embeddings {
        let space = embeddings.space().map_err(|err| err.to_string())?;
        let vectors = vector_store_for(data_dir, Owner::Node, &space);
        for id in ids {
            vectors.forget(id).await;
        }
    }
    Ok(())
}

/// Applies or previews an age-based purge over `namespace`, removing eligible
/// records, deleting their node vectors across all spaces, and scrubbing
/// derived ledgers and logs.
///
/// Backups and snapshots taken before a purge runs are immutable point-in-time
/// copies and still retain the purged content until they expire or are deleted.
pub async fn run_purge<S: StorageLike>(
    deps: &PurgeDeps<'_, S>,
    namespace: &str,
    opts: &PurgeOptions,
) -> Result<PurgeReport, StoreError> {
    let corpus = deps.storage.read_all_memories(Some(namespace)).await?;
    let now_ms = parse_instant(&(deps.now)()).unwrap_or(f64::NAN);
    let purged = purge_candidates(&corpus, opts.window_days, now_ms);

    let mut removed: Vec<PurgeCandidate> = Vec::new();
    let mut failed: Vec<PurgeFailure> = Vec::new();
    let mut feedback_erased = 0;
    if opts.apply {
        let mut versions_by_id: HashMap<String, Vec<MemoryFile>> = HashMap::new();
        for cand in &purged {
            let versions = deps.storage.node_versions(&cand.id).await?;
            versions_by_id.insert(cand.id.clone(), versions);
        }
        for cand in &purged {
            match deps
                .storage
                .remove_memory_file(Path::new(&cand.locator))
                .await
            {
                Ok(()) => removed.push(cand.clone()),
                Err(err) => failed.push(PurgeFailure {
                    id: cand.id.clone(),
                    reason: err.to_string(),
                }),
            }
        }
        if !removed.is_empty() {
            let ids: Vec<String> = removed.iter().map(|cand| cand.id.clone()).collect();
            if let Err(reason) = forget_node_vectors(deps.data_dir, deps.embeddings, &ids).await {
                failed.push(PurgeFailure {
                    id: "vector-sidecar".to_owned(),
                    reason,
                });
            }
            let mut needles: Vec<String> = Vec::new();
            let mut sessions: Vec<String> = Vec::new();
            for id in &ids {
                if let Some(versions) = versions_by_id.get(id) {
                    collect_erase_metadata(versions, &mut needles, &mut sessions);
                }
            }
            erase_corrections(deps.data_dir, &ids, &needles, &sessions).await;
            feedback_erased = erase_recall_feedback_for(deps.data_dir, &ids).await;
            scrub_recall_log(deps.data_dir, namespace, &ids, &needles).await;
            scrub_ingest_log(deps.data_dir, namespace, &ids, &HashSet::new(), &needles).await;
        }
    }

    Ok(PurgeReport {
        namespace: namespace.to_owned(),
        applied: opts.apply,
        window_days: opts.window_days,
        purged: if opts.apply { removed } else { purged },
        failed,
        feedback_erased,
        examined: corpus.len(),
    })
}
