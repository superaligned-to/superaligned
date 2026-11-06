//! The janitor's proposal file: every change a run proposed, one envelope per
//! action, on disk (ported from `apps/server/src/janitor-proposals.ts`).
//!
//! The ledger holds counts and the HTTP response holds the report once; this
//! file is what lets an operator apply or restore one action days later. An
//! action id is a hash of its kind and members, so the same corpus proposes
//! the same ids on every run and a stale UI never applies the wrong thing.
//!
//! The key order the writers emit is the Node insertion order, field for
//! field: the files are read back by both engines, and a byte-diff is how the
//! formats are checked to still agree.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryFile, MemoryStatus};
use memory_store::atomic::atomic_write_file;
use memory_store::port::StoreError;
use memory_store::registry::read_state;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::random::hex_lower;

/// The kinds a janitor run proposes.
pub const ACTION_KINDS: [&str; 5] = [
    "duplicate",
    "contradiction",
    "entity_merge",
    "derivation",
    "governance",
];

/// One memory an action's decision was made about: the pre-mutation snapshot
/// the apply pass re-checks before it mutates anything.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionTarget {
    pub id: String,
    pub status: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_hash: Option<String>,
}

/// One proposed change. A single struct carries every kind's members: the
/// alternative — an enum with per-kind JSON — would re-order the keys, and the
/// file format is the contract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedChange {
    pub id: String,
    pub kind: String,
    pub member_ids: Vec<String>,
    pub reason: String,
    pub detail: String,
    pub targets: Vec<ActionTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_js_number"
    )]
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub derived_from: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_status: Option<String>,
}

impl ProposedChange {
    /// The records a change overwrites; a derivation writes a new one and a
    /// merge touches none.
    #[must_use]
    pub fn mutated_ids(&self) -> Vec<&str> {
        match self.kind.as_str() {
            "duplicate" => self.drop.as_deref().into_iter().collect(),
            "contradiction" | "derivation" => self.older.as_deref().into_iter().collect(),
            "governance" => self.memory_id.as_deref().into_iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Restore replays the manifest, so only a change that overwrote a record
    /// can be undone.
    #[must_use]
    pub fn reversible(&self) -> bool {
        !self.mutated_ids().is_empty()
    }

    /// The JanitorProposal `KIND_COUNTERS` mapping, as an index into the
    /// ledger entry's five counters.
    #[must_use]
    pub fn counter_index(&self) -> Option<usize> {
        match self.kind.as_str() {
            "duplicate" => Some(0),
            "contradiction" => Some(1),
            "entity_merge" => Some(2),
            "derivation" => Some(3),
            "governance" => Some(4),
            _ => None,
        }
    }
}

/// A persisted run: the whole action list, plus which ids were applied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JanitorProposal {
    pub run_id: String,
    pub namespace: String,
    pub at: String,
    /// `propose` or `apply`.
    pub mode: String,
    pub actions: Vec<ProposedChange>,
    pub applied: Vec<String>,
}

/// The lookup builders take: one memory by id from the pre-mutation snapshot.
pub type Lookup<'a> = &'a (dyn Fn(&str) -> Option<MemoryFile> + Sync);

#[must_use]
pub fn proposal_path_for(data_dir: &Path, run_id: &str) -> PathBuf {
    data_dir
        .join("state")
        .join("janitor-proposals")
        .join(format!("{run_id}.json"))
}

/// `contentHashOf`: SHA-256 of the trimmed content, hex.
#[must_use]
pub fn content_hash_of(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.trim().as_bytes());
    hex_lower(&hasher.finalize())
}

/// `actionId`: `act-` plus the first 16 hex of SHA-256 over the kind and
/// members joined with NUL.
#[must_use]
pub fn action_id(kind: &str, member_ids: &[String]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_bytes());
    for id in member_ids {
        hasher.update([0u8]);
        hasher.update(id.as_bytes());
    }
    let digest = hex_lower(&hasher.finalize());
    format!("act-{}", digest.get(..16).unwrap_or(&digest))
}

fn status_of(file: &MemoryFile) -> String {
    file.frontmatter
        .status()
        .unwrap_or(MemoryStatus::Active)
        .as_str()
        .to_owned()
}

/// `targetsFor`: the members that resolve, in input order, with the
/// pre-mutation status and content hash.
#[must_use]
pub fn targets_for(ids: &[String], at: Lookup<'_>) -> Vec<ActionTarget> {
    let mut out = Vec::new();
    for id in ids {
        let Some(file) = at(id) else {
            continue;
        };
        out.push(ActionTarget {
            id: id.clone(),
            status: status_of(&file),
            content_hash: content_hash_of(&file.content),
            metadata_hash: None,
            access_hash: None,
        });
    }
    out
}

fn base(
    kind: &str,
    member_ids: Vec<String>,
    reason: &str,
    detail: &str,
    at: Lookup<'_>,
) -> ProposedChange {
    ProposedChange {
        id: action_id(kind, &member_ids),
        kind: kind.to_owned(),
        targets: targets_for(&member_ids, at),
        member_ids,
        reason: reason.to_owned(),
        detail: detail.to_owned(),
        keep: None,
        drop: None,
        older: None,
        newer: None,
        from: None,
        to: None,
        score: None,
        key: None,
        content: None,
        derived_from: None,
        entity_ref: None,
        memory_id: None,
        suggested_status: None,
    }
}

#[must_use]
pub fn duplicate_change(keep: &str, drop: &str, score: f64, at: Lookup<'_>) -> ProposedChange {
    let member_ids = vec![keep.to_owned(), drop.to_owned()];
    let mut change = base(
        "duplicate",
        member_ids,
        "semantic_duplicate",
        &format!("{drop} duplicates {keep} ({})", fixed_two(score)),
        at,
    );
    change.keep = Some(keep.to_owned());
    change.drop = Some(drop.to_owned());
    change.score = Some(score);
    change
}

#[must_use]
pub fn contradiction_change(older: &str, newer: &str, at: Lookup<'_>) -> ProposedChange {
    let member_ids = vec![older.to_owned(), newer.to_owned()];
    let mut change = base(
        "contradiction",
        member_ids,
        "contradiction",
        &format!("{older} is superseded by {newer}"),
        at,
    );
    change.older = Some(older.to_owned());
    change.newer = Some(newer.to_owned());
    change
}

/// `mergeChange`: entity merges name no memory, so the target list is empty.
#[must_use]
pub fn merge_change(from: &str, to: &str, score: f64) -> ProposedChange {
    let member_ids = vec![from.to_owned(), to.to_owned()];
    let mut change = base(
        "entity_merge",
        member_ids,
        "entity_alias",
        &format!("{from} is an alias of {to} ({})", fixed_two(score)),
        &|_| None,
    );
    change.from = Some(from.to_owned());
    change.to = Some(to.to_owned());
    change.score = Some(score);
    change
}

/// `derivationChange`: the action id hashes the derived-from list, not the
/// key, so the same cluster proposes one id.
#[must_use]
pub fn derivation_change(
    key: &str,
    content: &str,
    derived_from: &[String],
    entity_ref: Option<&str>,
    at: Lookup<'_>,
) -> ProposedChange {
    let mut change = base(
        "derivation",
        derived_from.to_vec(),
        "consolidation",
        content,
        at,
    );
    change.key = Some(key.to_owned());
    change.content = Some(content.to_owned());
    change.derived_from = Some(derived_from.to_vec());
    change.entity_ref = entity_ref.map(str::to_owned);
    change
}

#[must_use]
pub fn governance_change(
    id: &str,
    suggested_status: &str,
    reason: &str,
    detail: &str,
    at: Lookup<'_>,
) -> ProposedChange {
    let member_ids = vec![id.to_owned()];
    let mut change = base("governance", member_ids, reason, detail, at);
    change.memory_id = Some(id.to_owned());
    change.suggested_status = Some(suggested_status.to_owned());
    change
}

/// `Number.prototype.toFixed(2)`: round half away from zero at two decimals.
#[must_use]
pub fn fixed_two(value: f64) -> String {
    format!("{value:.2}")
}

/// `writeProposal`: atomic, mode 0600, pretty JSON with a trailing newline.
pub async fn write_proposal(
    data_dir: &Path,
    proposal: &JanitorProposal,
) -> Result<PathBuf, StoreError> {
    let target = proposal_path_for(data_dir, &proposal.run_id);
    let body = serde_json::to_string_pretty(proposal)
        .map_err(|error| StoreError::message(format!("proposal does not serialize: {error}")))?;
    atomic_write_file(&target, &format!("{body}\n")).await?;
    Ok(target)
}

/// `readProposal`: absent on any read failure, like the Node reader.
pub async fn read_proposal(
    data_dir: &Path,
    run_id: &str,
) -> Result<Option<JanitorProposal>, StoreError> {
    let Ok(Some(raw)) = read_state(&proposal_path_for(data_dir, run_id)).await else {
        return Ok(None);
    };
    Ok(serde_json::from_str(&raw).ok())
}

/// `markApplied`: add or remove ids, then rebuild `applied` in action order.
pub async fn mark_applied(
    data_dir: &Path,
    run_id: &str,
    ids: &[String],
    applied: bool,
) -> Result<JanitorProposal, String> {
    let Some(proposal) = read_proposal(data_dir, run_id)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Err(format!("no such janitor proposal: {run_id}"));
    };
    let mut set: Vec<String> = proposal.applied.clone();
    for id in ids {
        if applied {
            if !set.contains(id) {
                set.push(id.clone());
            }
        } else {
            set.retain(|held| held != id);
        }
    }
    let next = JanitorProposal {
        applied: proposal
            .actions
            .iter()
            .map(|action| action.id.clone())
            .filter(|id| set.contains(id))
            .collect(),
        ..proposal
    };
    write_proposal(data_dir, &next)
        .await
        .map_err(|error| error.to_string())?;
    Ok(next)
}

/// A score in JavaScript's `JSON.stringify` shape: an integer-valued double
/// prints without a trailing `.0` (`1`, not `1.0`), which is what makes the
/// proposal file byte-identical to the Node writer's.
fn serialize_js_number<S: serde::Serializer>(
    value: &Option<f64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 => {
            serializer.serialize_i64(*value as i64)
        }
        Some(value) => serializer.serialize_f64(*value),
        None => serializer.serialize_none(),
    }
}

/// The tolerant read of a change written by either engine: unknown kinds and
/// missing optionals parse, and the enum-ish `kind` stays a string.
#[must_use]
pub fn change_from_json(value: &JsonValue) -> Option<ProposedChange> {
    let json = value.to_json_string();
    serde_json::from_str(&json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::MemoryCategory;

    fn file(id: &str, status: Option<&str>, content: &str) -> MemoryFile {
        let mut frontmatter = memory_core::types::MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z",
            "test",
            "main",
        );
        if let Some(status) = status {
            frontmatter.set("status", JsonValue::String(status.to_owned()));
        }
        MemoryFile {
            locator: format!("/data/{id}.md"),
            frontmatter,
            content: content.to_owned(),
        }
    }

    #[test]
    fn ids_and_hashes_match_the_recorded_vectors() {
        // Recorded by the fixture generator; a change here is a format change
        // (the Node reader resolves the same ids).
        assert_eq!(
            action_id("duplicate", &["mem-1".to_owned(), "mem-2".to_owned()]),
            "act-9d7355dcf159914b"
        );
        assert_eq!(fixed_two(0.9384), "0.94");
        assert_eq!(fixed_two(0.8), "0.80");
        assert_eq!(
            content_hash_of("the port is 4000\n"),
            "892b2cda94a352508c41ee95c5c1b2f2600b18dd71d8d79667b93e7bb5ee4643"
        );
    }

    #[test]
    fn targets_skip_missing_members_and_carry_the_pre_state() {
        let named = file("mem-1", None, "the port is 4000\n");
        let archived = file("mem-3", Some("archived"), "we use redis\n");
        let lookup = |id: &str| -> Option<MemoryFile> {
            match id {
                "mem-1" => Some(named.clone()),
                "mem-3" => Some(archived.clone()),
                _ => None,
            }
        };
        let change = duplicate_change("mem-1", "missing", 1.0, &lookup);
        assert_eq!(change.targets.len(), 1);
        assert_eq!(change.targets[0].status, "active");
        let change = contradiction_change("mem-3", "mem-1", &lookup);
        assert_eq!(change.targets[0].status, "archived");
    }
}
