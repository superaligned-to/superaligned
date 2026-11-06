//! The janitor ledger: one line per maintenance run, meant to be read.
//!
//! Ported from `apps/server/src/janitor-ledger.ts`. Separate from the
//! governance restore manifest on purpose: a manifest is replayed and keyed on
//! one run, the ledger is scanned and answers "what has the janitor been
//! doing". Merging them would make each worse at its job.
//!
//! Reads are newest first: the file is append-ordered, so the newest entries
//! are the last lines. An unparseable line is skipped, never fatal.

use std::path::{Path, PathBuf};

use memory_store::ledger::append_line;
use memory_store::port::StoreError;
use memory_store::registry::read_state;
use serde::{Deserialize, Serialize};

/// What fired the run.
pub const LEDGER_TRIGGERS: [&str; 2] = ["schedule", "manual"];

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerEntry {
    pub at: String,
    pub namespace: String,
    pub run_id: String,
    pub applied: bool,
    pub trigger: String,
    pub duplicates: i64,
    pub contradictions: i64,
    pub entity_merges: i64,
    pub derivations: i64,
    pub governance_actions: i64,
    #[serde(default)]
    pub jobs_done: Option<usize>,
    #[serde(default)]
    pub jobs_failed: Option<usize>,
    #[serde(default)]
    pub jobs_left: Option<usize>,
    #[serde(default)]
    pub llm_calls: Option<u32>,
    #[serde(default)]
    pub embedding_calls: Option<u32>,
    #[serde(default)]
    pub spend_usd: Option<f64>,
    #[serde(default)]
    pub stopped_at_budget: Option<bool>,
    #[serde(default)]
    pub unpriced_calls: Option<bool>,
    /// Set on a per-action apply: the proposal run whose actions this run applied.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    #[serde(default)]
    pub applied_action_ids: Option<Vec<String>>,
    #[serde(default)]
    pub proposal_path: Option<String>,
}

impl Serialize for LedgerEntry {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = ser.serialize_map(None)?;
        map.serialize_entry("at", &self.at)?;
        map.serialize_entry("namespace", &self.namespace)?;
        map.serialize_entry("runId", &self.run_id)?;
        map.serialize_entry("applied", &self.applied)?;
        map.serialize_entry("trigger", &self.trigger)?;
        map.serialize_entry("duplicates", &self.duplicates)?;
        map.serialize_entry("contradictions", &self.contradictions)?;
        map.serialize_entry("entityMerges", &self.entity_merges)?;
        map.serialize_entry("derivations", &self.derivations)?;
        map.serialize_entry("governanceActions", &self.governance_actions)?;
        if self.parent_run_id.is_some() {
            if let Some(v) = &self.parent_run_id {
                map.serialize_entry("parentRunId", v)?;
            }
            if let Some(v) = &self.applied_action_ids {
                map.serialize_entry("appliedActionIds", v)?;
            }
            if let Some(v) = &self.proposal_path {
                map.serialize_entry("proposalPath", v)?;
            }
        } else {
            if let Some(v) = &self.proposal_path {
                map.serialize_entry("proposalPath", v)?;
            }
            if let Some(v) = &self.applied_action_ids {
                map.serialize_entry("appliedActionIds", v)?;
            }
        }
        if let Some(value) = self.jobs_done {
            map.serialize_entry("jobsDone", &value)?;
        }
        if let Some(value) = self.jobs_failed {
            map.serialize_entry("jobsFailed", &value)?;
        }
        if let Some(value) = self.jobs_left {
            map.serialize_entry("jobsLeft", &value)?;
        }
        if let Some(value) = self.llm_calls {
            map.serialize_entry("llmCalls", &value)?;
        }
        if let Some(value) = self.embedding_calls {
            map.serialize_entry("embeddingCalls", &value)?;
        }
        if let Some(value) = self.spend_usd {
            map.serialize_entry("spendUsd", &value)?;
        }
        if let Some(value) = self.unpriced_calls {
            map.serialize_entry("unpricedCalls", &value)?;
        }
        if let Some(value) = self.stopped_at_budget {
            map.serialize_entry("stoppedAtBudget", &value)?;
        }
        map.end()
    }
}

#[must_use]
pub fn ledger_path_for(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("janitor-ledger.jsonl")
}

/// `appendLedgerEntry`: one compact JSON line, nothing else.
pub async fn append_ledger_entry(data_dir: &Path, entry: &LedgerEntry) -> Result<(), StoreError> {
    let line = serde_json::to_string(entry).map_err(|error| {
        StoreError::message(format!("ledger entry does not serialize: {error}"))
    })?;
    append_line(&ledger_path_for(data_dir), &format!("{line}\n")).await
}

async fn read_all(data_dir: &Path) -> Result<Vec<LedgerEntry>, StoreError> {
    let raw = read_state(&ledger_path_for(data_dir)).await?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    Ok(parse_ledger_body(&raw))
}

/// Blank lines are skipped and an unparseable line is dropped: the reader must
/// never fail the page over one torn append.
#[must_use]
pub fn parse_ledger_body(raw: &str) -> Vec<LedgerEntry> {
    raw.split('\n')
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<LedgerEntry>(trimmed).ok()
            }
        })
        .collect()
}

/// `readLedger`: newest first, at most `limit` entries, optionally one
/// namespace's.
pub async fn read_ledger(
    data_dir: &Path,
    limit: usize,
    namespace: Option<&str>,
) -> Result<Vec<LedgerEntry>, StoreError> {
    let entries = read_all(data_dir).await?;
    let mut kept: Vec<LedgerEntry> = match namespace {
        None => entries,
        Some(namespace) => entries
            .into_iter()
            .filter(|entry| entry.namespace == namespace)
            .collect(),
    };
    let mut tail: Vec<LedgerEntry> = if kept.len() > limit {
        kept.split_off(kept.len() - limit)
    } else {
        kept
    };
    tail.reverse();
    Ok(tail)
}

/// `findLedgerEntry`: first (oldest-to-newest scan) entry with this run id.
pub async fn find_ledger_entry(
    data_dir: &Path,
    run_id: &str,
) -> Result<Option<LedgerEntry>, StoreError> {
    Ok(read_all(data_dir)
        .await?
        .into_iter()
        .find(|entry| entry.run_id == run_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(run_id: &str, namespace: &str) -> LedgerEntry {
        LedgerEntry {
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            namespace: namespace.to_owned(),
            run_id: run_id.to_owned(),
            applied: true,
            trigger: "schedule".to_owned(),
            duplicates: 1,
            contradictions: 0,
            entity_merges: 0,
            derivations: 0,
            governance_actions: 0,
            parent_run_id: None,
            applied_action_ids: None,
            proposal_path: None,
            ..LedgerEntry::default()
        }
    }

    #[test]
    fn sweep_metrics_survive_the_ledger_read_model() {
        let mut row = entry("sweep", "team");
        row.jobs_done = Some(8);
        row.jobs_left = Some(2);
        row.llm_calls = Some(3);
        row.embedding_calls = Some(1);
        row.spend_usd = Some(0.025);
        row.stopped_at_budget = Some(true);
        let raw = serde_json::to_string(&row).unwrap_or_else(|err| panic!("{err}"));
        let parsed: LedgerEntry = serde_json::from_str(&raw).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(row, parsed);
        let value: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or_else(|err| panic!("{err}"));
        assert_eq!(value["jobsDone"], 8);
        assert_eq!(value["stoppedAtBudget"], true);
    }

    #[test]
    fn the_line_carries_the_recorded_key_order_and_optional_fields() {
        let mut with_extras = entry("gov-1", "main");
        with_extras.parent_run_id = Some("gov-0".to_owned());
        with_extras.applied_action_ids = Some(vec!["act-a".to_owned()]);
        with_extras.proposal_path = Some("/data/state/janitor-proposals/gov-0.json".to_owned());
        let line = serde_json::to_string(&with_extras).unwrap_or_else(|error| panic!("{error}"));
        assert!(line.starts_with(
            "{\"at\":\"2026-06-15T03:00:00.000Z\",\"namespace\":\"main\",\"runId\":\"gov-1\",\"applied\":true,\"trigger\":\"schedule\","
        ));
        assert!(line.ends_with(
            "\"parentRunId\":\"gov-0\",\"appliedActionIds\":[\"act-a\"],\"proposalPath\":\"/data/state/janitor-proposals/gov-0.json\"}"
        ));
    }

    #[test]
    fn the_slice_keeps_the_newest_and_reverses() {
        let raw = [
            serde_json::to_string(&entry("gov-1", "main")).unwrap_or_default(),
            "not json".to_owned(),
            serde_json::to_string(&entry("gov-2", "main")).unwrap_or_default(),
            serde_json::to_string(&entry("gov-3", "team")).unwrap_or_default(),
        ]
        .join("\n");
        let parsed = parse_ledger_body(&raw);
        assert_eq!(parsed.len(), 3, "the bad line is skipped");
        let mut kept: Vec<LedgerEntry> = parsed
            .into_iter()
            .filter(|entry| entry.namespace == "main")
            .collect();
        let tail = kept.split_off(kept.len() - 1);
        assert_eq!(tail[0].run_id, "gov-2");
    }
}
