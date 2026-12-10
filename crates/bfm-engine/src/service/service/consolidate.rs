use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::PoisonError;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::core::access::{Lifecycle, Permit, Write};
use crate::core::entity_alias::normalize_entity;
use crate::core::search::bm25::words;
use crate::core::temporal::{is_valid_as_of, parse_instant};
use crate::core::types::{MemoryFile, MemoryOrigin, MemoryStatus, SupersessionCause};
use crate::core::vocab::default_dormancy_days;
use crate::service::fault::Fault;
use crate::store::port::StorageLike;

use super::MemoryService;
use super::batch::{
    ApplyRequest, BatchAddLinksOp, BatchOp, BatchUpdateLifecycleOp, BatchWriteOp, WriteCondition,
};

const DEFAULT_CONSOLIDATE_LIMIT: usize = 100;
const MAX_CONSOLIDATE_LIMIT: usize = 1000;
const CANDIDATE_JACCARD_THRESHOLD: f64 = 0.72;
const DUPLICATE_JACCARD_THRESHOLD: f64 = 0.75;
const CANDIDATE_COSINE_THRESHOLD: f64 = 0.88;
const DUPLICATE_COSINE_THRESHOLD: f64 = 0.90;
const CONTRADICTION_JACCARD_MIN: f64 = 0.35;
const CONTRADICTION_JACCARD_MAX: f64 = 0.75;
const MS_PER_DAY: f64 = 86_400_000.0;

const NEGATION_CUES: [&str; 12] = [
    "never",
    "don't",
    "dont",
    "do not",
    "no longer",
    "offboarded",
    "removed",
    "deprecated",
    "stopped",
    "avoid",
    "forbid",
    "must not",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsolidateOptions {
    pub dry_run: bool,
    pub limit: usize,
}

impl Default for ConsolidateOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            limit: DEFAULT_CONSOLIDATE_LIMIT,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolidateReport {
    pub graph: String,
    pub dry_run: bool,
    pub candidates_promoted: usize,
    pub candidates_merged: usize,
    pub duplicate_clusters_merged: usize,
    pub duplicates_superseded: usize,
    pub contradictions_linked: usize,
    pub dormant_marked: usize,
    pub ops_applied: usize,
}

fn token_set(text: &str) -> HashSet<String> {
    words(text)
        .into_iter()
        .filter(|w| w.len() >= 2)
        .map(str::to_owned)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

fn has_negation_cue(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    NEGATION_CUES.iter().any(|cue| lower.contains(cue))
}

fn workspace_key(file: &MemoryFile) -> String {
    file.frontmatter
        .get("workspace")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn entity_key(file: &MemoryFile) -> String {
    file.frontmatter
        .get("entityRef")
        .and_then(Value::as_str)
        .map(normalize_entity)
        .unwrap_or_default()
}

fn already_linked_contradicts(a: &MemoryFile, b_id: &str) -> bool {
    let Some(Value::Array(links)) = a.frontmatter.get("links") else {
        return false;
    };
    links.iter().any(|item| {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or_default();
        let target = item
            .get("targetId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        target == b_id && matches!(kind, "contradicts" | "corrects")
    })
}

fn is_consolidatable_category(cat: &str) -> bool {
    matches!(
        cat,
        "preference" | "principle" | "fact" | "correction" | "decision"
    )
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn consolidate(
        &self,
        write: Permit<'_, Write>,
        lifecycle: Option<Permit<'_, Lifecycle>>,
        opts: ConsolidateOptions,
    ) -> Result<ConsolidateReport, Fault> {
        self.check_graph(write)?;
        let namespace = self.graph().as_str().to_owned();
        let mut report = ConsolidateReport {
            graph: namespace.clone(),
            dry_run: opts.dry_run,
            ..ConsolidateReport::default()
        };
        if !self.learning.enabled {
            return Ok(report);
        }

        let budget = opts.limit.clamp(1, MAX_CONSOLIDATE_LIMIT);
        let now_ms = (self.clock.wall_ms)();
        let all = self.storage.read_all_memories(Some(&namespace)).await?;
        let live: Vec<MemoryFile> = all
            .into_iter()
            .filter(|f| {
                !matches!(
                    f.frontmatter.status(),
                    Some(
                        MemoryStatus::Archived
                            | MemoryStatus::Forgotten
                            | MemoryStatus::Superseded
                            | MemoryStatus::Retired
                    )
                ) && is_valid_as_of(&f.frontmatter, now_ms)
            })
            .collect();

        let tokens: BTreeMap<String, HashSet<String>> = live
            .iter()
            .filter_map(|f| {
                let id = f.frontmatter.id()?.to_owned();
                Some((id, token_set(&f.content)))
            })
            .collect();

        let vec_index = self.embeddings.is_enabled().then(|| {
            let _ = self.embeddings.index_for(&namespace);
            self.embeddings.index_for(&namespace)
        });
        let vector_similar = |id_a: &str, id_b: &str, floor: f64| -> bool {
            let Some(ref idx) = vec_index else {
                return false;
            };
            let guard = idx.read().unwrap_or_else(PoisonError::into_inner);
            if guard.is_empty() {
                return false;
            }
            guard
                .nearest_by_id(id_a, 12, None)
                .iter()
                .any(|h| h.id == id_b && h.cosine >= floor)
        };

        let mut ops: Vec<BatchOp> = Vec::new();
        let threshold = usize::try_from(self.learning.corroboration_threshold).unwrap_or(2);
        let has_lifecycle = lifecycle.is_some();

        let candidates: Vec<&MemoryFile> = live
            .iter()
            .filter(|f| f.frontmatter.status() == Some(MemoryStatus::Candidate))
            .collect();
        let mut visited_cand: HashSet<String> = HashSet::new();
        for (i, base) in candidates.iter().enumerate() {
            if ops.len() >= budget {
                break;
            }
            let Some(base_id) = base.frontmatter.id() else {
                continue;
            };
            if !visited_cand.insert(base_id.to_owned()) {
                continue;
            }
            let base_cat = base.frontmatter.category_name().unwrap_or("fact");
            let base_ws = workspace_key(base);
            let mut cluster: Vec<&MemoryFile> = vec![*base];
            for other in candidates.iter().skip(i + 1) {
                let Some(other_id) = other.frontmatter.id() else {
                    continue;
                };
                if visited_cand.contains(other_id) {
                    continue;
                }
                if other.frontmatter.category_name().unwrap_or("fact") != base_cat
                    || workspace_key(other) != base_ws
                {
                    continue;
                }
                let sim = match (tokens.get(base_id), tokens.get(other_id)) {
                    (Some(ta), Some(tb)) => jaccard(ta, tb),
                    _ => 0.0,
                };
                if sim >= CANDIDATE_JACCARD_THRESHOLD
                    || vector_similar(base_id, other_id, CANDIDATE_COSINE_THRESHOLD)
                {
                    visited_cand.insert(other_id.to_owned());
                    cluster.push(*other);
                }
            }
            let mut sessions: BTreeSet<String> = BTreeSet::new();
            for m in &cluster {
                for s in m.frontmatter.corroborations() {
                    sessions.insert(s);
                }
                if let Some(tid) = m.frontmatter.get("threadId").and_then(Value::as_str)
                    && !tid.trim().is_empty()
                {
                    sessions.insert(tid.trim().to_owned());
                }
            }
            let existing_base_sessions: BTreeSet<String> =
                base.frontmatter.corroborations().into_iter().collect();
            let extra_sessions: Vec<String> = sessions
                .difference(&existing_base_sessions)
                .cloned()
                .collect();
            let should_promote = sessions.len() >= threshold;

            if should_promote || !extra_sessions.is_empty() {
                for sess in &extra_sessions {
                    if ops.len() >= budget {
                        break;
                    }
                    ops.push(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                        target_id: base_id.to_owned(),
                        corroborate_session: Some(sess.clone()),
                        ..BatchUpdateLifecycleOp::default()
                    }));
                }
                if should_promote && ops.len() < budget {
                    ops.push(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                        target_id: base_id.to_owned(),
                        status: Some(MemoryStatus::Active),
                        ..BatchUpdateLifecycleOp::default()
                    }));
                    report.candidates_promoted += 1;
                }
                if has_lifecycle && cluster.len() > 1 {
                    for dup in cluster.iter().skip(1) {
                        if ops.len() >= budget {
                            break;
                        }
                        if let Some(dup_id) = dup.frontmatter.id() {
                            ops.push(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                                target_id: dup_id.to_owned(),
                                status: Some(MemoryStatus::Superseded),
                                superseded_by: Some(base_id.to_owned()),
                                cause: Some(SupersessionCause::Direct),
                                ..BatchUpdateLifecycleOp::default()
                            }));
                            report.candidates_merged += 1;
                        }
                    }
                }
            }
        }

        let active: Vec<&MemoryFile> = live
            .iter()
            .filter(|f| {
                f.frontmatter.status().unwrap_or(MemoryStatus::Active) == MemoryStatus::Active
            })
            .collect();

        let mut superseded_in_run: HashSet<String> = HashSet::new();
        let mut by_bucket: BTreeMap<(String, String, String), Vec<&MemoryFile>> = BTreeMap::new();
        for m in &active {
            let cat = m.frontmatter.category_name().unwrap_or("fact").to_owned();
            if !is_consolidatable_category(&cat) {
                continue;
            }
            let key = (workspace_key(m), cat, entity_key(m));
            by_bucket.entry(key).or_default().push(*m);
        }

        for ((ws, cat, ent), group) in &by_bucket {
            if ops.len() >= budget || group.len() < 2 {
                continue;
            }
            let mut visited: HashSet<String> = HashSet::new();
            for (i, base) in group.iter().enumerate() {
                if ops.len() >= budget {
                    break;
                }
                let Some(base_id) = base.frontmatter.id() else {
                    continue;
                };
                if !visited.insert(base_id.to_owned()) {
                    continue;
                }
                let mut cluster: Vec<&MemoryFile> = vec![*base];
                for other in group.iter().skip(i + 1) {
                    let Some(other_id) = other.frontmatter.id() else {
                        continue;
                    };
                    if visited.contains(other_id) {
                        continue;
                    }
                    let sim = match (tokens.get(base_id), tokens.get(other_id)) {
                        (Some(ta), Some(tb)) => jaccard(ta, tb),
                        _ => 0.0,
                    };
                    if sim >= DUPLICATE_JACCARD_THRESHOLD
                        || vector_similar(base_id, other_id, DUPLICATE_COSINE_THRESHOLD)
                    {
                        visited.insert(other_id.to_owned());
                        cluster.push(*other);
                    }
                }
                if cluster.len() < 2 {
                    continue;
                }
                let canonical = cluster
                    .iter()
                    .max_by_key(|m| (m.content.len(), m.frontmatter.created().unwrap_or_default()))
                    .copied()
                    .unwrap_or(*base);
                let member_ids: Vec<String> = cluster
                    .iter()
                    .filter_map(|m| m.frontmatter.id().map(str::to_owned))
                    .collect();
                let mut write_op = BatchWriteOp::new(canonical.content.trim(), cat);
                write_op.condition = WriteCondition::Always;
                write_op.origin = Some(
                    if cluster
                        .iter()
                        .any(|m| m.frontmatter.origin() != Some(MemoryOrigin::Inferred))
                    {
                        MemoryOrigin::Explicit
                    } else {
                        MemoryOrigin::Inferred
                    },
                );
                write_op.status = Some(MemoryStatus::Active);
                if !ws.is_empty() {
                    write_op.workspace = Some(ws.clone());
                }
                if !ent.is_empty() {
                    write_op.entity_ref = Some(ent.clone());
                }
                if let Some(scope) = canonical.frontmatter.scope() {
                    write_op.scope = Some(scope.to_owned());
                }
                write_op.derived_from = Some(member_ids.clone());
                write_op.consolidated = true;
                write_op.supersedes = member_ids.clone();
                write_op.supersession_cause = Some(SupersessionCause::Direct);

                for mid in &member_ids {
                    superseded_in_run.insert(mid.clone());
                }
                report.duplicate_clusters_merged += 1;
                report.duplicates_superseded += member_ids.len();
                ops.push(BatchOp::Write(write_op));
            }
        }

        let mut contradiction_pairs: HashSet<(String, String)> = HashSet::new();
        for ((_ws, _cat, ent), group) in &by_bucket {
            if ops.len() >= budget || ent.is_empty() || group.len() < 2 {
                continue;
            }
            for (i, a) in group.iter().enumerate() {
                let Some(a_id) = a.frontmatter.id() else {
                    continue;
                };
                if superseded_in_run.contains(a_id) {
                    continue;
                }
                let a_neg = has_negation_cue(&a.content);
                for b in group.iter().skip(i + 1) {
                    if ops.len() >= budget {
                        break;
                    }
                    let Some(b_id) = b.frontmatter.id() else {
                        continue;
                    };
                    if superseded_in_run.contains(b_id) {
                        continue;
                    }
                    let b_neg = has_negation_cue(&b.content);
                    if a_neg == b_neg {
                        continue;
                    }
                    if already_linked_contradicts(a, b_id) || already_linked_contradicts(b, a_id) {
                        continue;
                    }
                    let sim = match (tokens.get(a_id), tokens.get(b_id)) {
                        (Some(ta), Some(tb)) => jaccard(ta, tb),
                        _ => 0.0,
                    };
                    if !(CONTRADICTION_JACCARD_MIN..CONTRADICTION_JACCARD_MAX).contains(&sim) {
                        continue;
                    }
                    let pair = if a_id < b_id {
                        (a_id.to_owned(), b_id.to_owned())
                    } else {
                        (b_id.to_owned(), a_id.to_owned())
                    };
                    if !contradiction_pairs.insert(pair) {
                        continue;
                    }
                    ops.push(BatchOp::AddLinks(BatchAddLinksOp {
                        target_id: a_id.to_owned(),
                        links: json!([{ "kind": "contradicts", "targetId": b_id }]),
                    }));
                    report.contradictions_linked += 1;
                }
            }
        }

        let proj = self.projections.get(&*self.storage, &namespace).await.ok();
        for m in &active {
            if ops.len() >= budget {
                break;
            }
            let Some(id) = m.frontmatter.id() else {
                continue;
            };
            if superseded_in_run.contains(id) {
                continue;
            }
            let cat = m.frontmatter.category_name().unwrap_or("fact");
            let dormancy_limit = if cat == "moment" {
                Some(self.learning.dormancy_days_ephemeral)
            } else {
                default_dormancy_days(cat)
            };
            let expired = if let Some(days) = dormancy_limit {
                let ref_ts = m
                    .frontmatter
                    .get("lastAccessed")
                    .and_then(Value::as_str)
                    .or_else(|| m.frontmatter.created());
                ref_ts
                    .and_then(parse_instant)
                    .is_some_and(|ms| ((now_ms - ms) / MS_PER_DAY) > days)
            } else {
                false
            };
            let retired_entity = proj.as_ref().is_some_and(|p| {
                p.scope_index()
                    .is_memory_entity_archived(m, Some(&p.aliases), now_ms)
            });
            if expired || retired_entity {
                ops.push(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: id.to_owned(),
                    status: Some(MemoryStatus::Dormant),
                    ..BatchUpdateLifecycleOp::default()
                }));
                report.dormant_marked += 1;
            }
        }

        if !opts.dry_run && !ops.is_empty() {
            let applied = ops.len();
            self.apply_batch(
                Some(write),
                lifecycle,
                &ApplyRequest {
                    idempotency_key: None,
                    session_key: Some("consolidate".to_owned()),
                    operations: ops,
                },
            )
            .await?;
            report.ops_applied = applied;
        }

        Ok(report)
    }
}

#[cfg(test)]
#[path = "consolidate_tests.rs"]
mod tests;
