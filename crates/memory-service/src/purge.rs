use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use memory_core::supersession::supersession_key;
use memory_core::temporal::{is_administratively_removed, is_current, parse_instant};
use memory_core::types::{MemoryFile, MemoryFrontmatter};
use memory_store::port::{StorageLike, StoreError};
use serde::Serialize;

use crate::correction_ledger::erase_corrections_for;
use crate::embeddings::Embeddings;
use crate::recall_feedback::erase_recall_feedback_for;
use crate::rule_proposals::erase_rule_proposals_for;
use crate::vector_store::vector_store_for;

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
    pub proposals_erased: u64,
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
    let mut proposals_erased = 0;
    if opts.apply {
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
        if let Some(embeddings) = deps.embeddings
            && !removed.is_empty()
        {
            match embeddings.space() {
                Ok(space) => {
                    let vectors = vector_store_for(deps.data_dir, namespace, &space);
                    for cand in &removed {
                        vectors.forget(&cand.id).await;
                    }
                }
                Err(err) => failed.push(PurgeFailure {
                    id: "vector-sidecar".to_owned(),
                    reason: err.to_string(),
                }),
            }
        }
        if !removed.is_empty() {
            let ids: Vec<String> = removed.iter().map(|cand| cand.id.clone()).collect();
            erase_corrections_for(deps.data_dir, &ids).await;
            feedback_erased = erase_recall_feedback_for(deps.data_dir, &ids).await;
            let by_id: BTreeMap<&str, &MemoryFrontmatter> = corpus
                .iter()
                .filter_map(|file| file.frontmatter.id().map(|id| (id, &file.frontmatter)))
                .collect();
            let keys: Vec<String> = removed
                .iter()
                .filter_map(|cand| {
                    by_id
                        .get(cand.id.as_str())
                        .and_then(|fm| supersession_key(fm, None))
                })
                .collect();
            proposals_erased = erase_rule_proposals_for(deps.data_dir, &keys).await;
        }
    }

    Ok(PurgeReport {
        namespace: namespace.to_owned(),
        applied: opts.apply,
        window_days: opts.window_days,
        purged: if opts.apply { removed } else { purged },
        failed,
        feedback_erased,
        proposals_erased,
        examined: corpus.len(),
    })
}
