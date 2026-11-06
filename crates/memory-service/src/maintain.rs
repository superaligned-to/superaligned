use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_store::port::StorageLike;

use crate::correction_ledger::{CorrectionRetention, sweep_corrections};
use crate::embeddings::Embeddings;
use crate::llm::LlmClient;
use crate::recall_feedback::{RecallFeedbackRetention, sweep_recall_feedback};
use crate::recall_journal::{RecallSweepPolicy, sweep_recall_journals};
use crate::rule_proposals::{RuleProposalRetention, sweep_rule_proposals};
use crate::sanitize::NeverStoreRule;

pub const DEFAULT_MAX_DERIVATIONS: usize = 25;

/// The janitor posture from the settings store.
#[derive(Clone, Debug, PartialEq)]
pub struct JanitorPolicy {
    pub deduplicate: bool,
    pub resolve_contradictions: bool,
    pub merge_entities: bool,
    pub derive_conclusions: bool,
    pub archive_memories: Option<bool>,
    pub max_archives: Option<usize>,
    pub max_derivations: Option<usize>,
}

impl Default for JanitorPolicy {
    fn default() -> Self {
        Self {
            deduplicate: true,
            resolve_contradictions: true,
            merge_entities: true,
            derive_conclusions: true,
            archive_memories: None,
            max_archives: None,
            max_derivations: Some(DEFAULT_MAX_DERIVATIONS),
        }
    }
}

impl JanitorPolicy {
    /// The `janitorPolicy` member of an effective settings object; absent
    /// flags default on, the way the settings schema's defaults do.
    #[must_use]
    pub fn from_json(value: &JsonValue) -> Self {
        let flag = |key: &str| -> bool {
            match value.get(key) {
                Some(JsonValue::Bool(flag)) => *flag,
                _ => true,
            }
        };
        Self {
            deduplicate: flag("deduplicate"),
            resolve_contradictions: flag("resolveContradictions"),
            merge_entities: flag("mergeEntities"),
            derive_conclusions: flag("deriveConclusions"),
            archive_memories: match value.get("archiveMemories") {
                Some(JsonValue::Bool(flag)) => Some(*flag),
                _ => None,
            },
            max_archives: value
                .get("maxArchives")
                .and_then(JsonValue::as_f64)
                .map(|n| n as usize),
            max_derivations: value
                .get("maxDerivations")
                .and_then(JsonValue::as_f64)
                .map_or(Some(DEFAULT_MAX_DERIVATIONS), |n| Some(n as usize)),
        }
    }
}

/// The retention the pass ends with, resolved once per run.
#[derive(Clone, Debug, PartialEq)]
pub struct MaintenanceSweep {
    pub journal_retention_days: f64,
    pub journal_max_age_days: f64,
    pub recall_journal_retention_days: Option<f64>,
    /// Every namespace the journal sweeps visit.
    pub namespaces: Vec<String>,
}

/// The pass's dependencies.
pub struct MaintainDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub data_dir: &'a Path,
    pub policy: crate::governance::RetentionPolicy,
    pub now: &'a (dyn Fn() -> String + Sync),
    /// Operator patterns a derived memory must clear, same as any other write.
    pub never_store: Vec<NeverStoreRule>,
    /// Absent skips the retention sweeps rather than failing the run.
    pub sweep: Option<MaintenanceSweep>,
    pub client: &'a LlmClient,
    pub embeddings: Option<&'a dyn Embeddings>,
    pub semantic_dedup_threshold: f64,
    pub janitor_policy: JanitorPolicy,
}

/// The options one pass carries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaintainOptions {
    pub apply: bool,
    /// `schedule` or `manual` (the ledger trigger).
    pub trigger: Option<String>,
}

pub(crate) async fn run_sweeps<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    policy: &MaintenanceSweep,
    now_ms: f64,
) {
    let namespaces = policy.namespaces.clone();
    let _ = crate::ingest_journal::sweep_journals(
        deps.data_dir,
        &namespaces,
        policy.journal_retention_days.max(0.0) as u32,
        policy.journal_max_age_days.max(0.0) as u32,
        now_ms,
        None,
    )
    .await;
    let _ = sweep_recall_journals(
        deps.data_dir,
        &RecallSweepPolicy {
            journal_retention_days: policy.journal_retention_days,
            recall_journal_retention_days: policy.recall_journal_retention_days,
            namespaces: namespaces.clone(),
        },
        now_ms,
    )
    .await;
    let _ = sweep_recall_feedback(
        deps.data_dir,
        RecallFeedbackRetention {
            recall_journal_retention_days: policy.recall_journal_retention_days,
        },
        now_ms,
    )
    .await;
    let _ = sweep_corrections(
        deps.data_dir,
        CorrectionRetention {
            journal_retention_days: policy.journal_retention_days,
            journal_max_age_days: policy.journal_max_age_days,
        },
        now_ms,
    )
    .await;
    let _ = sweep_rule_proposals(
        deps.data_dir,
        RuleProposalRetention {
            journal_retention_days: policy.journal_retention_days,
            journal_max_age_days: policy.journal_max_age_days,
        },
        now_ms,
    )
    .await;
}

fn unqualified(name: &str) -> String {
    if let Some((_, rest)) = name.split_once(':') {
        return rest.trim().to_owned();
    }
    if let Some(rest) = name.strip_prefix("project-") {
        return rest.trim().to_owned();
    }
    name.strip_suffix("-project")
        .map(|rest| rest.trim().to_owned())
        .unwrap_or_else(|| name.to_owned())
}

/// `nameSimilarity`: qualifier-stripped exact match, then token overlap.
#[must_use]
pub fn name_similarity(a: &str, b: &str) -> f64 {
    if a == b || unqualified(a) == unqualified(b) {
        return 1.0;
    }
    let tokens = |text: &str| -> Vec<String> {
        text.split(|character: char| !character.is_alphanumeric())
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let ta = tokens(a);
    let tb = tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let overlap = ta.iter().filter(|token| tb.contains(token)).count();
    overlap as f64 / (ta.len() + tb.len() - overlap) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_similarity_keeps_short_project_identifiers_distinct() {
        assert_eq!(name_similarity("project:memory", "memory"), 1.0);
        assert_eq!(name_similarity("project-endurance", "endurance"), 1.0);
        assert!(name_similarity("team alpha", "alpha team") > 0.5);
        assert_eq!(name_similarity("alpha", "beta"), 0.0);
        assert!(name_similarity("project:track-a", "project:track-e") < 0.8);
    }
}
