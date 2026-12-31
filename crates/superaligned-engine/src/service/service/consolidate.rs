use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::core::access::{Lifecycle, Permit, Write};
use crate::core::code_anchor::code_anchors;
use crate::core::entity_alias::normalize_entity;
use crate::core::entity_type::classify_entity_subtype_in;
use crate::core::ontology::{PropMatch, prop_matches};
use crate::core::search::bm25::words;
use crate::core::search::vector::Vectors;
use crate::core::supersession::{
    SINGLE_VALUE, attribute_identity, changes_value_of, spaces_of, states_replacement_of,
};
use crate::core::temporal::{
    effective_valid_at, is_indexable, is_valid_as_of, iso_instant, parse_instant,
};
use crate::core::types::{MemoryFile, MemoryOrigin, MemoryStatus, SupersessionCause};
use crate::core::vocab::{Vocabulary, default_dormancy_days};
use crate::service::fault::Fault;
use crate::store::port::StorageLike;

use super::MemoryService;
use super::batch::{
    ApplyRequest, BatchAddLinksOp, BatchOp, BatchSetNodeOp, BatchUpdateAttributesOp,
    BatchUpdateLifecycleOp, BatchWriteOp, WriteCondition,
};
use super::playbooks::{
    RECALL_EVENTS_RETENTION_DAYS, playbook_dormancy_ref_ms, prop_i64, same_playbooks,
};
use super::projection::Projection;

const DEFAULT_CONSOLIDATE_LIMIT: usize = 100;
const MAX_CONSOLIDATE_LIMIT: usize = 1000;
const CANDIDATE_JACCARD_THRESHOLD: f64 = 0.72;
const DUPLICATE_JACCARD_THRESHOLD: f64 = 0.75;
const CANDIDATE_COSINE_THRESHOLD: f64 = 0.88;
const DUPLICATE_COSINE_THRESHOLD: f64 = 0.90;
const CONTRADICTION_JACCARD_MIN: f64 = 0.35;
const CONTRADICTION_JACCARD_MAX: f64 = 0.75;
const SMALL_BUCKET_LIMIT: usize = 256;
const MAX_POSTING_DF: usize = 512;
const MAX_VECTOR_BASE_SCANS: usize = 64;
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
    #[serde(default)]
    pub candidates_corroborated: usize,
    pub candidates_merged: usize,
    pub duplicate_clusters_merged: usize,
    pub duplicates_superseded: usize,
    pub contradictions_linked: usize,
    pub dormant_marked: usize,
    #[serde(default)]
    pub playbooks_merged: usize,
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

const LIMITING_WORDS: [&str; 34] = [
    "avoid",
    "cannot",
    "deprecated",
    "don",
    "dont",
    "except",
    "forbid",
    "forbidden",
    "former",
    "formerly",
    "if",
    "instead",
    "isnt",
    "never",
    "no",
    "nor",
    "not",
    "offboarded",
    "old",
    "only",
    "previously",
    "removed",
    "stop",
    "stopped",
    "t",
    "temporarily",
    "unless",
    "until",
    "unlike",
    "unused",
    "used",
    "was",
    "were",
    "without",
];

fn statement_words(text: &str) -> Vec<String> {
    let mut said: Vec<String> = words(text)
        .into_iter()
        .filter(|word| *word != "a")
        .map(str::to_lowercase)
        .filter(|word| word != "the" && word != "an")
        .collect();
    for i in 1..said.len().saturating_sub(1) {
        if matches!(said[i].as_str(), "and" | "or") && said[i - 1] > said[i + 1] {
            said.swap(i - 1, i + 1);
        }
    }
    said
}

fn limits(text: &str) -> BTreeSet<String> {
    statement_words(text)
        .into_iter()
        .filter(|word| {
            word.chars().any(char::is_numeric) || LIMITING_WORDS.contains(&word.as_str())
        })
        .collect()
}

fn numbers(text: &str) -> BTreeSet<String> {
    limits(text)
        .into_iter()
        .filter(|word| word.chars().any(char::is_numeric))
        .collect()
}

fn repeats_or_completes(newer: &str, older: &str) -> bool {
    let newer_words = statement_words(newer);
    let mut rest = newer_words.iter();
    limits(newer) == limits(older)
        && statement_words(older)
            .iter()
            .all(|word| rest.any(|said| said == word))
}

fn states_the_same(a: &MemoryFile, b: &MemoryFile) -> bool {
    let (at_a, at_b) = (stated_at(a), stated_at(b));
    (at_a >= at_b && repeats_or_completes(&a.content, &b.content))
        || (at_b >= at_a && repeats_or_completes(&b.content, &a.content))
}

fn may_corroborate(a: &MemoryFile, b: &MemoryFile) -> bool {
    let (entity_a, entity_b) = (entity_key(a), entity_key(b));
    limits(&a.content) == limits(&b.content)
        && (entity_a.is_empty() || entity_b.is_empty() || entity_a == entity_b)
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

fn stated_at(file: &MemoryFile) -> f64 {
    effective_valid_at(&file.frontmatter)
        .and_then(parse_instant)
        .unwrap_or(f64::NEG_INFINITY)
}

fn attribute_pairs(file: &MemoryFile) -> Vec<(String, String)> {
    let attributes = file.frontmatter.get("structuredAttributes");
    attributes
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| {
            let text = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            (key.clone(), text)
        })
        .collect()
}

fn states_another_value(a: &MemoryFile, b: &MemoryFile) -> bool {
    let attributes = |file: &MemoryFile| {
        file.frontmatter
            .get("structuredAttributes")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let (a, b) = (attributes(a), attributes(b));
    a.iter()
        .any(|(key, value)| b.get(key).is_some_and(|other| other != value))
}

fn is_consolidatable_category(cat: &str) -> bool {
    matches!(
        cat,
        "preference" | "principle" | "fact" | "correction" | "decision"
    )
}

fn build_postings<'a>(
    group: &[&MemoryFile],
    tokens: &'a BTreeMap<String, HashSet<String>>,
) -> HashMap<&'a str, Vec<usize>> {
    let mut postings: HashMap<&'a str, Vec<usize>> = HashMap::new();
    for (idx, m) in group.iter().enumerate() {
        let Some(id) = m.frontmatter.id() else {
            continue;
        };
        if let Some(set) = tokens.get(id) {
            for tok in set {
                postings.entry(tok.as_str()).or_default().push(idx);
            }
        }
    }
    postings
}

fn candidate_indices(
    i: usize,
    base_id: &str,
    group_len: usize,
    tokens: &BTreeMap<String, HashSet<String>>,
    postings: &HashMap<&str, Vec<usize>>,
    extra: Option<&[usize]>,
) -> Vec<usize> {
    if group_len <= SMALL_BUCKET_LIMIT {
        return ((i + 1)..group_len).collect();
    }
    let mut out: Vec<usize> = Vec::new();
    if let Some(base_tokens) = tokens.get(base_id) {
        let mut added_selective = false;
        let mut smallest: Option<&Vec<usize>> = None;
        for tok in base_tokens {
            let Some(list) = postings.get(tok.as_str()) else {
                continue;
            };
            if smallest.is_none_or(|best| list.len() < best.len()) {
                smallest = Some(list);
            }
            if list.len() <= MAX_POSTING_DF {
                added_selective = true;
                for &j in list {
                    if j > i {
                        out.push(j);
                    }
                }
            }
        }
        if !added_selective && let Some(list) = smallest {
            for &j in list.iter().filter(|&&j| j > i).take(MAX_POSTING_DF) {
                out.push(j);
            }
        }
    }
    if let Some(vec_neighbors) = extra {
        for &j in vec_neighbors {
            if j > i {
                out.push(j);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn large_bucket_vector_neighbors(
    group: &[&MemoryFile],
    vectors: &Vectors,
    floor: f64,
) -> HashMap<usize, Vec<usize>> {
    let mut neighbors: HashMap<usize, Vec<usize>> = HashMap::new();
    if group.len() <= SMALL_BUCKET_LIMIT || vectors.is_empty() {
        return neighbors;
    }
    let mut id_to_pos: HashMap<&str, usize> = HashMap::with_capacity(group.len());
    let mut bucket_ids: Vec<&str> = Vec::with_capacity(group.len());
    for (pos, m) in group.iter().enumerate() {
        if let Some(id) = m.frontmatter.id() {
            id_to_pos.insert(id, pos);
            bucket_ids.push(id);
        }
    }
    let mut order: Vec<usize> = (0..group.len()).collect();
    order.sort_by(|&a, &b| {
        let ta = group[a].frontmatter.created().unwrap_or_default();
        let tb = group[b].frontmatter.created().unwrap_or_default();
        tb.cmp(ta).then_with(|| a.cmp(&b))
    });
    for pos in order.into_iter().take(MAX_VECTOR_BASE_SCANS) {
        let Some(base_id) = group[pos].frontmatter.id() else {
            continue;
        };
        let hits = vectors.nearest_among(base_id, &bucket_ids, 12, floor);
        for hit in hits {
            if let Some(&other_pos) = id_to_pos.get(hit.id.as_str())
                && other_pos != pos
            {
                let (lo, hi) = if pos < other_pos {
                    (pos, other_pos)
                } else {
                    (other_pos, pos)
                };
                neighbors.entry(lo).or_default().push(hi);
            }
        }
    }
    neighbors
}

struct PlanInput {
    live: Vec<MemoryFile>,
    single_valued: HashSet<String>,
    vectors: Vectors,
    proj: Option<Arc<Projection>>,
    vocab: Arc<Vocabulary>,
    budget: usize,
    threshold: usize,
    has_lifecycle: bool,
    now_ms: f64,
    dormancy_days_ephemeral: f64,
    dormancy_days_code: f64,
    graph: String,
    dry_run: bool,
}

fn is_pinned(file: &MemoryFile) -> bool {
    file.frontmatter.get("pinned") == Some(&Value::Bool(true))
}

fn plan_consolidation(input: PlanInput) -> (ConsolidateReport, Vec<BatchOp>) {
    let PlanInput {
        live,
        single_valued,
        vectors,
        proj,
        vocab,
        budget,
        threshold,
        has_lifecycle,
        now_ms,
        dormancy_days_ephemeral,
        dormancy_days_code,
        graph,
        dry_run,
    } = input;

    let mut report = ConsolidateReport {
        graph,
        dry_run,
        ..ConsolidateReport::default()
    };

    let tokens: BTreeMap<String, HashSet<String>> = live
        .iter()
        .filter_map(|f| {
            let id = f.frontmatter.id()?.to_owned();
            Some((id, token_set(&f.content)))
        })
        .collect();

    let vector_similar = |id_a: &str, id_b: &str, floor: f64| -> bool {
        vectors.cosine(id_a, id_b).is_some_and(|c| c >= floor)
    };

    let mut ops: Vec<BatchOp> = Vec::new();

    let candidates: Vec<&MemoryFile> = live
        .iter()
        .filter(|f| f.frontmatter.status() == Some(MemoryStatus::Candidate))
        .collect();
    let cand_postings = if candidates.len() > SMALL_BUCKET_LIMIT {
        build_postings(&candidates, &tokens)
    } else {
        HashMap::new()
    };
    let cand_vec_neighbors =
        large_bucket_vector_neighbors(&candidates, &vectors, CANDIDATE_COSINE_THRESHOLD);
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
        let base_spaces = spaces_of(&base.frontmatter);
        let mut cluster: Vec<&MemoryFile> = vec![*base];
        let indices = candidate_indices(
            i,
            base_id,
            candidates.len(),
            &tokens,
            &cand_postings,
            cand_vec_neighbors.get(&i).map(Vec::as_slice),
        );
        for j in indices {
            let other = candidates[j];
            let Some(other_id) = other.frontmatter.id() else {
                continue;
            };
            if visited_cand.contains(other_id) {
                continue;
            }
            if other.frontmatter.category_name().unwrap_or("fact") != base_cat
                || workspace_key(other) != base_ws
                || spaces_of(&other.frontmatter) != base_spaces
                || cluster.iter().any(|m| states_another_value(m, other))
            {
                continue;
            }
            let sim = match (tokens.get(base_id), tokens.get(other_id)) {
                (Some(ta), Some(tb)) => jaccard(ta, tb),
                _ => 0.0,
            };
            if (sim >= CANDIDATE_JACCARD_THRESHOLD
                || vector_similar(base_id, other_id, CANDIDATE_COSINE_THRESHOLD))
                && cluster.iter().all(|m| may_corroborate(m, other))
            {
                visited_cand.insert(other_id.to_owned());
                cluster.push(other);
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
            if !extra_sessions.is_empty() {
                report.candidates_corroborated += 1;
            }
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
                let mut pinned = is_pinned(base);
                for dup in cluster.iter().skip(1) {
                    let pins = is_pinned(dup) && !pinned;
                    if ops.len() + usize::from(pins) >= budget {
                        break;
                    }
                    if let Some(dup_id) = dup.frontmatter.id() {
                        if pins {
                            ops.push(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                                target_id: base_id.to_owned(),
                                pinned: Some(true),
                                ..BatchUpdateLifecycleOp::default()
                            }));
                            pinned = true;
                        }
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
        .filter(|f| f.frontmatter.status().unwrap_or(MemoryStatus::Active) == MemoryStatus::Active)
        .collect();

    let mut superseded_in_run: HashSet<String> = HashSet::new();
    let mut by_bucket: BTreeMap<(String, String, String, BTreeSet<&str>), Vec<&MemoryFile>> =
        BTreeMap::new();
    for m in &active {
        let cat = m.frontmatter.category_name().unwrap_or("fact").to_owned();
        if !is_consolidatable_category(&cat) {
            continue;
        }
        let spaces = spaces_of(&m.frontmatter);
        let key = (workspace_key(m), cat, entity_key(m), spaces);
        by_bucket.entry(key).or_default().push(*m);
    }

    for ((ws, cat, ent, spaces), group) in &by_bucket {
        if ops.len() >= budget || group.len() < 2 {
            continue;
        }
        let postings = if group.len() > SMALL_BUCKET_LIMIT {
            build_postings(group, &tokens)
        } else {
            HashMap::new()
        };
        let vec_neighbors =
            large_bucket_vector_neighbors(group, &vectors, DUPLICATE_COSINE_THRESHOLD);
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
            let indices = candidate_indices(
                i,
                base_id,
                group.len(),
                &tokens,
                &postings,
                vec_neighbors.get(&i).map(Vec::as_slice),
            );
            for j in indices {
                let other = group[j];
                let Some(other_id) = other.frontmatter.id() else {
                    continue;
                };
                if visited.contains(other_id)
                    || cluster.iter().any(|m| states_another_value(m, other))
                {
                    continue;
                }
                let sim = match (tokens.get(base_id), tokens.get(other_id)) {
                    (Some(ta), Some(tb)) => jaccard(ta, tb),
                    _ => 0.0,
                };
                if (sim >= DUPLICATE_JACCARD_THRESHOLD
                    || vector_similar(base_id, other_id, DUPLICATE_COSINE_THRESHOLD))
                    && cluster.iter().all(|m| states_the_same(m, other))
                {
                    visited.insert(other_id.to_owned());
                    cluster.push(other);
                }
            }
            if cluster.len() < 2 {
                continue;
            }
            let canonical = cluster
                .iter()
                .copied()
                .max_by(|a, b| {
                    let said = |m: &MemoryFile| statement_words(&m.content).len();
                    said(a)
                        .cmp(&said(b))
                        .then_with(|| stated_at(a).total_cmp(&stated_at(b)))
                })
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
            write_op.pinned = cluster.iter().any(|m| is_pinned(m)).then_some(true);
            if !ws.is_empty() {
                write_op.workspace = Some(ws.clone());
            }
            if !ent.is_empty() {
                let candidate = proj
                    .as_ref()
                    .map(|p| p.aliases.resolve(ent))
                    .unwrap_or_else(|| ent.clone());
                if classify_entity_subtype_in(&vocab, &candidate).is_some()
                    || vocab.fallback_entity().is_some()
                {
                    write_op.entity_ref = Some(candidate);
                }
            }
            if let Some(scope) = canonical.frontmatter.scope() {
                write_op.scope = Some(scope.to_owned());
            }
            write_op.tags = Some(spaces.iter().map(|tag| (*tag).to_owned()).collect());
            let latest_first = {
                let mut members = cluster.clone();
                members.sort_by(|a, b| stated_at(b).total_cmp(&stated_at(a)));
                members
            };
            write_op.valid_at = latest_first
                .first()
                .and_then(|m| effective_valid_at(&m.frontmatter))
                .map(str::to_owned);
            write_op.structured_attributes = latest_first
                .iter()
                .map(|m| attribute_pairs(m))
                .find(|pairs| !pairs.is_empty());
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
    for ((_ws, _cat, ent, _), group) in &by_bucket {
        if ops.len() >= budget || ent.is_empty() || group.len() < 2 {
            continue;
        }
        let postings = if group.len() > SMALL_BUCKET_LIMIT {
            build_postings(group, &tokens)
        } else {
            HashMap::new()
        };
        for (i, a) in group.iter().enumerate() {
            if ops.len() >= budget {
                break;
            }
            let Some(a_id) = a.frontmatter.id() else {
                continue;
            };
            if superseded_in_run.contains(a_id) {
                continue;
            }
            let a_neg = has_negation_cue(&a.content);
            let indices = candidate_indices(i, a_id, group.len(), &tokens, &postings, None);
            for j in indices {
                if ops.len() >= budget {
                    break;
                }
                let b = group[j];
                let Some(b_id) = b.frontmatter.id() else {
                    continue;
                };
                if superseded_in_run.contains(b_id) {
                    continue;
                }
                let b_neg = has_negation_cue(&b.content);
                let replaced = [(*a, b), (b, *a)].into_iter().any(|(newer, older)| {
                    states_replacement_of(newer, older)
                        || (changes_value_of(newer, older)
                            && attribute_identity(&newer.frontmatter)
                                .is_some_and(|identity| single_valued.contains(&identity)))
                });
                if a_neg == b_neg && !replaced {
                    continue;
                }
                if already_linked_contradicts(a, b_id) || already_linked_contradicts(b, a_id) {
                    continue;
                }
                let sim = match (tokens.get(a_id), tokens.get(b_id)) {
                    (Some(ta), Some(tb)) => jaccard(ta, tb),
                    _ => 0.0,
                };
                let comparable = sim >= CONTRADICTION_JACCARD_MIN
                    && (sim < CONTRADICTION_JACCARD_MAX
                        || numbers(&a.content) == numbers(&b.content));
                if !replaced && !comparable {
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
        let category_limit = if cat == "moment" {
            Some(dormancy_days_ephemeral)
        } else {
            default_dormancy_days(cat)
        };
        let code_limit = (category_limit.is_none()
            && dormancy_days_code > 0.0
            && !code_anchors(&m.content).is_empty())
        .then_some(dormancy_days_code);
        let expired = category_limit.or(code_limit).is_some_and(|days| {
            ["lastAccessed", "confirmedAt", "created"]
                .iter()
                .filter_map(|k| m.frontmatter.get(k).and_then(Value::as_str))
                .filter_map(parse_instant)
                .reduce(f64::max)
                .is_some_and(|ms| ((now_ms - ms) / MS_PER_DAY) > days)
        });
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
            if expired && let Some(days) = code_limit {
                ops.push(BatchOp::UpdateAttributes(BatchUpdateAttributesOp {
                    target_id: id.to_owned(),
                    patch: json!({ "dormantReason": format!("unused for {days} days") }),
                }));
            }
            report.dormant_marked += 1;
        }
    }

    (report, ops)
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
        if !self.learning.enabled {
            return Ok(ConsolidateReport {
                graph: namespace,
                dry_run: opts.dry_run,
                ..ConsolidateReport::default()
            });
        }

        let budget = opts.limit.clamp(1, MAX_CONSOLIDATE_LIMIT);
        let now_ms = (self.clock.wall_ms)();
        let all = self.storage.read_all_memories(Some(&namespace)).await?;
        let single_valued: HashSet<String> = all
            .iter()
            .filter(|f| {
                is_indexable(&f.frontmatter)
                    && f.frontmatter.get(SINGLE_VALUE) == Some(&Value::Bool(true))
            })
            .filter_map(|f| attribute_identity(&f.frontmatter))
            .collect();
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

        let vectors = if self.embeddings.is_enabled() {
            let ids: Vec<String> = live
                .iter()
                .filter_map(|f| f.frontmatter.id().map(str::to_owned))
                .collect();
            Vectors::new(
                self.storage
                    .load_embeddings(&self.embeddings.model_identity(), &ids)
                    .await?,
            )
        } else {
            Vectors::default()
        };
        let proj = self.projections.get(&*self.storage, &namespace).await.ok();
        let threshold = usize::try_from(self.learning.corroboration_threshold).unwrap_or(2);
        let plan_input = PlanInput {
            live,
            single_valued,
            vectors,
            proj,
            vocab: Arc::clone(&self.vocab),
            budget,
            threshold,
            has_lifecycle: lifecycle.is_some(),
            now_ms,
            dormancy_days_ephemeral: self.learning.dormancy_days_ephemeral,
            dormancy_days_code: self.learning.dormancy_days_code,
            graph: namespace,
            dry_run: opts.dry_run,
        };
        let (mut report, mut ops) =
            tokio::task::spawn_blocking(move || plan_consolidation(plan_input))
                .await
                .map_err(|e| Fault::internal(format!("consolidation task failed: {e}")))?;

        let lifecycle_rules = self.ontology.schema.lifecycle_rules();
        if !lifecycle_rules.is_empty() && ops.len() < budget {
            let target_types: Vec<String> = lifecycle_rules
                .iter()
                .flat_map(|r| r.target_types.iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let candidates = self.storage.nodes_by_types(&target_types).await?;
            let now_iso = self.now();
            let mut touched_ids: HashSet<String> = HashSet::new();
            for node in candidates {
                if ops.len() >= budget {
                    break;
                }
                if touched_ids.contains(&node.id) {
                    continue;
                }
                let mut matched_set: Option<&BTreeMap<String, Value>> = None;
                for rule in lifecycle_rules {
                    if !rule.target_types.iter().any(|t| t == &node.kind) {
                        continue;
                    }
                    if let Some(cond) = &rule.when_prop_equals
                        && !lifecycle_prop_matches(&node.properties, cond)
                    {
                        continue;
                    }
                    if let Some((counter_prop, max_val)) = &rule.max_counter_prop
                        && prop_i64(&node.properties, counter_prop) > *max_val
                    {
                        continue;
                    }
                    let expired = playbook_dormancy_ref_ms(&node).is_some_and(|ms| {
                        ((now_ms - ms) / MS_PER_DAY) > f64::from(rule.idle_days_gt)
                    });
                    if !expired {
                        continue;
                    }
                    matched_set = Some(&rule.set);
                    break;
                }
                let Some(to_set) = matched_set else {
                    continue;
                };
                let mut properties = node.properties.clone();
                for (k, v) in to_set {
                    properties.insert(k.clone(), v.clone());
                }
                let mut provenance = node.provenance.clone();
                provenance.insert("updated_at".to_owned(), Value::String(now_iso.clone()));
                touched_ids.insert(node.id.clone());
                ops.push(BatchOp::SetNode(BatchSetNodeOp {
                    id: node.id,
                    kind: node.kind,
                    properties,
                    valid_at: node.valid_at,
                    invalid_at: node.invalid_at,
                    provenance,
                }));
                report.dormant_marked += 1;
            }
        }

        let planned = ops.len();
        if !opts.dry_run && !ops.is_empty() {
            self.apply_batch(
                Some(write),
                lifecycle,
                &ApplyRequest {
                    idempotency_key: None,
                    session_key: Some("consolidate".to_owned()),
                    agent: None,
                    operations: ops,
                },
            )
            .await?;
        }

        if let Some(index) = self.composite_index().await? {
            let left = budget.saturating_sub(planned);
            let found = same_playbooks(&index.playbooks).len().min(left);
            report.playbooks_merged = if opts.dry_run || found == 0 {
                found
            } else {
                self.join_same_playbooks(&index.spec, left).await?
            };
        }

        if !opts.dry_run {
            report.ops_applied = planned + report.playbooks_merged;
            let cutoff_ms = now_ms - RECALL_EVENTS_RETENTION_DAYS * MS_PER_DAY;
            if let Some(cutoff_iso) = iso_instant(cutoff_ms) {
                let _ = self.storage.prune_recall_events(&cutoff_iso).await?;
                let _ = self.storage.prune_graph_events(&cutoff_iso).await?;
            }
        }

        Ok(report)
    }
}

fn lifecycle_prop_matches(props: &Map<String, Value>, cond: &PropMatch) -> bool {
    if prop_matches(props, cond) {
        return true;
    }
    cond.prop == "lifecycle"
        && cond.equals.as_str() == Some("active")
        && !props.contains_key("lifecycle")
}

#[cfg(test)]
#[path = "consolidate_tests.rs"]
mod tests;
