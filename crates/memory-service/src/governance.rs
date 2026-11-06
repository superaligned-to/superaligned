//! Demotion and pruning, reversibly (ported from
//! `apps/server/src/governance.ts`).
//!
//! The manifest records the prior state of every memory in the proposal set
//! *before* any mutation, and restore is idempotent — reverting an entry that
//! already matches is a no-op. A manifest written only for completed actions
//! cannot restore a pass that died half way through, which is the failure it
//! exists for.

use std::path::{Path, PathBuf};

use memory_core::js_json::JsonValue;
use memory_core::supersession::supersession_patch;
use memory_core::temporal::is_current;
use memory_core::types::{MemoryFile, SupersessionCause};
use memory_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope,
    sealed_to_memory_write,
};
use memory_store::atomic::atomic_write_file;
use memory_store::port::{MemoryPatch, StorageLike, StoreError};
use memory_store::registry::{list_state_files, read_state, with_state_lock_result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::entity_alias::{alias_file_for, append_alias_entries};
use crate::janitor::proposals::{ActionTarget, ProposedChange, content_hash_of, governance_change};
use crate::random::hex_lower;

/// Every governance action carries one of these, and the code is contract.
pub const REASON_CODES: [&str; 4] = [
    "exact_duplicate",
    "speculative_low_confidence",
    "decayed_unused",
    "superseded_long_ago",
];

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

/// `hashOf`: SHA-256 hex over the exact bytes (the trimmed-content hash lives
/// in `janitor::proposals`).
#[must_use]
pub fn hash_of(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex_lower(&hasher.finalize())
}

/// `runId = gov-<first 16 hex of sha256(namespace + nowIso)>`.
#[must_use]
pub fn governance_run_id(namespace: &str, now_iso: &str) -> String {
    format!("gov-{}", &hash_of(&format!("{namespace}{now_iso}"))[..16])
}

/// One demotion or archival proposal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedAction {
    pub id: String,
    pub locator: String,
    pub suggested_status: String,
    pub reason: String,
    pub detail: String,
}

/// One memory's prior state, captured before anything mutates it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub id: String,
    pub previous_status: String,
    pub previous_content_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_superseded_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_superseded_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_invalid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_archived_at: Option<String>,
}

/// `manifestEntryFor`: every field a run overwrites, not just status.
/// Restoring `status` alone leaves a record active while still pointing at its
/// successor, which reads as current truth and carries a closed interval.
#[must_use]
pub fn manifest_entry_for(file: &MemoryFile) -> ManifestEntry {
    let fm = &file.frontmatter;
    let text = |key: &str| fm.get(key).and_then(JsonValue::as_str).map(str::to_owned);
    ManifestEntry {
        id: fm.id().unwrap_or_default().to_owned(),
        previous_status: fm.status().unwrap_or_default_status(),
        previous_content_hash: hash_of(file.content.trim()),
        previous_superseded_by: text("supersededBy"),
        previous_superseded_at: text("supersededAt"),
        previous_invalid_at: text("invalid_at"),
        previous_archived_at: text("archivedAt"),
    }
}

trait StatusDefault {
    fn unwrap_or_default_status(self) -> String;
}

impl StatusDefault for Option<memory_core::types::MemoryStatus> {
    fn unwrap_or_default_status(self) -> String {
        self.map(|status| status.as_str().to_owned())
            .unwrap_or_else(|| "active".to_owned())
    }
}

/// The retention policy the pass runs under.
#[derive(Clone, Debug, PartialEq)]
pub struct RetentionPolicy {
    pub archive_after_days: f64,
    pub protected_categories: Vec<String>,
}

/// `GovernanceRun`: what one pass proposed and where its manifest is.
#[derive(Clone, Debug, PartialEq)]
pub struct GovernanceRun {
    pub run_id: String,
    pub namespace: String,
    pub applied: bool,
    pub actions: Vec<ProposedAction>,
    pub manifest_path: PathBuf,
}

/// The dependencies `runGovernance` reads.
pub struct GovernanceDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub data_dir: &'a Path,
    pub policy: RetentionPolicy,
    pub now: &'a (dyn Fn() -> String + Sync),
}

/// `isProtected`: a protected category or a high/critical importance.
#[must_use]
pub fn is_protected(file: &MemoryFile, policy: &RetentionPolicy) -> bool {
    let fm = &file.frontmatter;
    let category = fm
        .get("category")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if policy
        .protected_categories
        .iter()
        .any(|held| held == category)
    {
        return true;
    }
    matches!(
        fm.get("importance")
            .and_then(|value| value.get("level"))
            .and_then(JsonValue::as_str),
        Some("high" | "critical")
    )
}

/// `propose`: exact duplicates first, protection after, then confidence and
/// decay. Pure, so the gates are testable alone.
#[must_use]
pub fn propose(
    corpus: &[MemoryFile],
    policy: &RetentionPolicy,
    now_ms: f64,
) -> Vec<ProposedAction> {
    let mut actions = Vec::new();
    let mut seen_hashes: Vec<(String, String)> = Vec::new();
    let mut sorted: Vec<&MemoryFile> = corpus.iter().collect();
    sorted.sort_by(|left, right| {
        left.frontmatter
            .id()
            .unwrap_or_default()
            .cmp(right.frontmatter.id().unwrap_or_default())
    });

    for file in sorted {
        let fm = &file.frontmatter;
        let id = fm.id().unwrap_or_default();
        // Only current truth is governed, and a conclusion is not governed.
        if !is_current(fm, now_ms) || memory_core::temporal::is_derived(fm) {
            continue;
        }
        let hash = hash_of(file.content.trim());
        if let Some((_, first)) = seen_hashes.iter().find(|(held, _)| *held == hash) {
            actions.push(ProposedAction {
                id: id.to_owned(),
                locator: file.locator.clone(),
                suggested_status: "archived".to_owned(),
                reason: "exact_duplicate".to_owned(),
                detail: format!("identical to {first}"),
            });
            continue;
        }
        seen_hashes.push((hash, id.to_owned()));

        if is_protected(file, policy) {
            continue;
        }

        let confidence = fm
            .get("confidence")
            .and_then(JsonValue::as_f64)
            .unwrap_or(1.0);
        if confidence < 0.35 {
            actions.push(ProposedAction {
                id: id.to_owned(),
                locator: file.locator.clone(),
                suggested_status: "archived".to_owned(),
                reason: "speculative_low_confidence".to_owned(),
                detail: format!("confidence {confidence}"),
            });
            continue;
        }

        if policy.archive_after_days > 0.0 {
            let last = fm
                .get("lastAccessed")
                .and_then(JsonValue::as_str)
                .and_then(crate::parse_instant)
                .or_else(|| {
                    fm.get("created")
                        .and_then(JsonValue::as_str)
                        .and_then(crate::parse_instant)
                });
            let age_days = match last {
                Some(last) => (now_ms - last) / DAY_MS,
                None => 0.0,
            };
            if age_days > policy.archive_after_days {
                let reads = fm
                    .get("accessCount")
                    .and_then(JsonValue::as_f64)
                    .unwrap_or(0.0);
                actions.push(ProposedAction {
                    id: id.to_owned(),
                    locator: file.locator.clone(),
                    suggested_status: "archived".to_owned(),
                    reason: "decayed_unused".to_owned(),
                    detail: if reads == 0.0 {
                        format!("{} days, never read", age_days.floor())
                    } else {
                        format!("{} days since last of {reads} reads", age_days.floor())
                    },
                });
            }
        }
    }
    actions
}

/// `runGovernance`.
pub async fn run_governance<S: StorageLike>(
    deps: &GovernanceDeps<'_, S>,
    namespace: &str,
    options: GovernanceOptions<'_>,
) -> Result<GovernanceRun, String> {
    let now_iso = (deps.now)();
    let run_id = governance_run_id(namespace, &now_iso);
    let now_ms = crate::parse_instant(&now_iso).unwrap_or(f64::NAN);
    let corpus: Vec<MemoryFile> = deps
        .storage
        .read_all_memories(Some(namespace))
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|memory| is_current(&memory.frontmatter, now_ms))
        .collect();
    let mut actions = if options.archive == Some(false) {
        Vec::new()
    } else {
        propose(&corpus, &deps.policy, now_ms)
    };
    if let Some(max_actions) = options.max_actions {
        actions.truncate(max_actions);
    }

    let manifest_path = manifest_path_for(deps.data_dir, &run_id);
    // Mutations the maintenance pass already applied come first: they happened
    // before this run and their pre-state is the one a restore has to reach.
    let mut seen: Vec<String> = Vec::new();
    let mut entries: Vec<ManifestEntry> = Vec::new();
    for entry in options.prior_entries.unwrap_or_default() {
        if seen.contains(&entry.id) {
            continue;
        }
        seen.push(entry.id.clone());
        entries.push(entry.clone());
    }
    for action in &actions {
        if seen.contains(&action.id) {
            continue;
        }
        seen.push(action.id.clone());
        if let Some(file) = corpus
            .iter()
            .find(|memory| memory.frontmatter.id() == Some(action.id.as_str()))
        {
            entries.push(manifest_entry_for(file));
        }
    }

    if !options.apply {
        return Ok(GovernanceRun {
            run_id,
            namespace: namespace.to_owned(),
            applied: false,
            actions,
            manifest_path,
        });
    }

    // Written before any mutation this function makes, covering the whole
    // proposal set plus whatever the caller already applied.
    write_manifest(
        deps.data_dir,
        &Manifest {
            run_id: run_id.clone(),
            namespace: namespace.to_owned(),
            at: now_iso.clone(),
            entries,
            created_summaries: Vec::new(),
        },
    )
    .await?;

    for action in &actions {
        let lookup = |id: &str| -> Option<MemoryFile> {
            corpus
                .iter()
                .find(|memory| memory.frontmatter.id() == Some(id))
                .cloned()
        };
        apply_change(
            &ApplyDeps {
                storage: deps.storage,
                data_dir: deps.data_dir,
                now: deps.now,
            },
            namespace,
            &governance_change(
                &action.id,
                &action.suggested_status,
                &action.reason,
                &action.detail,
                &lookup,
            ),
            &now_iso,
        )
        .await?;
    }
    Ok(GovernanceRun {
        run_id,
        namespace: namespace.to_owned(),
        applied: true,
        actions,
        manifest_path,
    })
}

/// The options one governance call carries.
#[derive(Clone, Debug, Default)]
pub struct GovernanceOptions<'a> {
    pub apply: bool,
    pub prior_entries: Option<&'a [ManifestEntry]>,
    /// `None` keeps the default (archive), `Some(false)` proposes nothing.
    pub archive: Option<bool>,
    pub max_actions: Option<usize>,
}

/// The manifest on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub run_id: String,
    pub namespace: String,
    pub at: String,
    pub entries: Vec<ManifestEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_summaries: Vec<String>,
}

#[must_use]
pub fn manifest_path_for(data_dir: &Path, run_id: &str) -> PathBuf {
    data_dir
        .join("state")
        .join("governance")
        .join(format!("{run_id}.json"))
}

/// `writeManifest`: two-space JSON with a trailing newline, mode 0600.
pub async fn write_manifest(data_dir: &Path, manifest: &Manifest) -> Result<PathBuf, String> {
    let target = manifest_path_for(data_dir, &manifest.run_id);
    let body = serde_json::to_string_pretty(manifest).map_err(|error| error.to_string())?;
    atomic_write_file(&target, &format!("{body}\n"))
        .await
        .map_err(|error| error.to_string())?;
    Ok(target)
}

/// `ApplyDeps`: the storage handle, the data directory and the clock.
pub struct ApplyDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub data_dir: &'a Path,
    pub now: &'a (dyn Fn() -> String + Sync),
}

/// The one place a proposed change becomes a storage write. A whole run and a
/// per-action apply both come through here, so applying an action on its own
/// days later does exactly what the run would have done with it.
pub async fn apply_change<S: StorageLike>(
    deps: &ApplyDeps<'_, S>,
    namespace: &str,
    change: &ProposedChange,
    now_iso: &str,
) -> Result<Option<String>, String> {
    match change.kind.as_str() {
        "duplicate" => {
            let Some(drop) = change.drop.as_deref() else {
                return Ok(None);
            };
            let mut patch = MemoryPatch::new();
            patch.set("status", JsonValue::String("archived".to_owned()));
            patch.set("archivedAt", JsonValue::String(now_iso.to_owned()));
            deps.storage
                .update_memory(drop, &patch, &[])
                .await
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
        "contradiction" => {
            let (Some(newer), Some(older)) = (change.newer.as_deref(), change.older.as_deref())
            else {
                return Ok(None);
            };
            let Some(newer_file) = deps
                .storage
                .get_memory_by_id(newer, Some(namespace))
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            let created = memory_core::temporal::effective_valid_at(&newer_file.frontmatter)
                .filter(|at| crate::parse_instant(at).is_some())
                .unwrap_or(now_iso);
            let plan = supersession_patch(newer, created, SupersessionCause::Dependency);
            let mut patch = MemoryPatch::new();
            for (key, value) in plan.fields() {
                patch.set(key, value);
            }
            deps.storage
                .update_memory(older, &patch, &[])
                .await
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
        "entity_merge" => {
            let (Some(from), Some(to)) = (change.from.as_deref(), change.to.as_deref()) else {
                return Ok(None);
            };
            let reason = change
                .score
                .map(|score| format!("name similarity {score:.2}"));
            append_alias_entries(
                deps.data_dir,
                namespace,
                &[memory_core::entity_alias::AliasEntry {
                    from: from.to_owned(),
                    to: to.to_owned(),
                    verdict: memory_core::entity_alias::Verdict::Same,
                    at: now_iso.to_owned(),
                    reason,
                }],
            )
            .await
            .map_err(|error: StoreError| error.to_string())?;
            Ok(None)
        }
        "derivation" => {
            let (Some(content), Some(key)) = (change.content.as_deref(), change.key.as_deref())
            else {
                return Ok(None);
            };
            let input = MemoryWriteInput {
                content: content.to_owned(),
                category: "fact".to_owned(),
                source: "janitor".to_owned(),
                namespace: namespace.to_owned(),
                id: change.memory_id.clone(),
                subject: None,
                confidence: None,
                tags: None,
                valid_at: None,
                invalid_at: None,
                observed_at: None,
                entity_ref: change.entity_ref.clone(),
                document_ref: None,
                chunk_hash: None,
                thread_id: None,
                agent: None,
                structured_attributes: None,
                importance: None,
                sources: None,
                links: None,
                supersedes: change.older.clone(),
                derived_from: change.derived_from.clone(),
            };
            let envelope = compose_memory_envelope(
                &input,
                &EnvelopeContext {
                    now: now_iso.to_owned(),
                    session_key: format!("janitor:{key}"),
                },
                ComposeOptions { salvage: true },
            )
            .map_err(|error| error.message)?;
            let write = sealed_to_memory_write(&envelope);
            let id = write.frontmatter.id().map(str::to_owned);
            deps.storage
                .write_memory(write)
                .await
                .map_err(|error| error.to_string())?;
            if let (Some(older), Some(new_id)) = (&change.older, &id) {
                let plan = supersession_patch(new_id, now_iso, SupersessionCause::Dependency);
                let mut patch = MemoryPatch::new();
                for (key, value) in plan.fields() {
                    patch.set(key, value);
                }
                deps.storage
                    .update_memory(older, &patch, &[])
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok(id)
        }
        "governance" => {
            let Some(memory_id) = change.memory_id.as_deref() else {
                return Ok(None);
            };
            let suggested = change
                .suggested_status
                .clone()
                .unwrap_or_else(|| "archived".to_owned());
            let mut patch = MemoryPatch::new();
            match suggested.as_str() {
                "superseded" => patch.set("invalid_at", JsonValue::String(now_iso.to_owned())),
                _ => patch.set("archivedAt", JsonValue::String(now_iso.to_owned())),
            }
            patch.set("status", JsonValue::String(suggested));
            deps.storage
                .update_memory(memory_id, &patch, &[])
                .await
                .map_err(|error| error.to_string())?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Why an action was skipped at apply time.
#[derive(Clone, Debug, PartialEq)]
pub struct Skip {
    pub id: String,
    pub reason: &'static str,
}

/// The outcome of one per-action apply.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyOutcome {
    pub run_id: String,
    pub manifest_path: PathBuf,
    pub applied: Vec<String>,
    pub skipped: Vec<Skip>,
}

/// `applyActions`: each action is checked against what the proposal saw before
/// it mutates anything; a target archived or rewritten since is skipped with
/// the reason.
pub async fn apply_actions<S: StorageLike>(
    deps: &ApplyDeps<'_, S>,
    namespace: &str,
    actions: &[ProposedChange],
    child_run_id: &str,
) -> Result<ApplyOutcome, String> {
    let ids = actions
        .iter()
        .flat_map(|action| action.targets.iter().map(|target| target.id.clone()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let path = manifest_path_for(deps.data_dir, child_run_id);
    with_state_lock_result(&path, || async {
        deps.storage
            .with_memory_locks(&ids, || {
                Box::pin(apply_actions_locked(
                    deps,
                    namespace,
                    actions,
                    child_run_id,
                    &ids,
                ))
            })
            .await
            .map_err(StoreError::message)
    })
    .await
    .map_err(|e| e.to_string())
}

async fn apply_actions_locked<S: StorageLike>(
    deps: &ApplyDeps<'_, S>,
    namespace: &str,
    actions: &[ProposedChange],
    child_run_id: &str,
    ids: &[String],
) -> Result<ApplyOutcome, String> {
    let mut locked = std::collections::BTreeMap::new();
    for id in ids {
        let file = deps
            .storage
            .get_memory_for_update(id, Some(namespace))
            .await
            .map_err(|e| e.to_string())?;
        locked.insert(id.clone(), file);
    }
    let now_iso = (deps.now)();
    let mut live: Vec<&ProposedChange> = Vec::new();
    let mut skipped: Vec<Skip> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut entries: Vec<ManifestEntry> = Vec::new();
    for action in actions {
        let mut reason: Option<&'static str> = None;
        let mut files: Vec<MemoryFile> = Vec::new();
        for target in &action.targets {
            let file = locked.get(&target.id).cloned().flatten();
            let Some(file) = file else {
                reason = Some("archived_since");
                break;
            };
            if !is_current(
                &file.frontmatter,
                crate::parse_instant(&now_iso).unwrap_or(f64::NAN),
            ) || target_status(&file) != target.status
            {
                reason = Some("archived_since");
                break;
            }
            if content_hash_of(&file.content) != target.content_hash {
                reason = Some("content_changed");
                break;
            }
            if target
                .metadata_hash
                .as_ref()
                .is_some_and(|hash| *hash != crate::janitor::handlers::metadata_hash(&file))
            {
                reason = Some("content_changed");
                break;
            }
            if target
                .access_hash
                .as_ref()
                .is_some_and(|hash| *hash != crate::janitor::handlers::access_hash(&file))
            {
                reason = Some("content_changed");
                break;
            }
            files.push(file);
        }
        if let Some(reason) = reason {
            skipped.push(Skip {
                id: action.id.clone(),
                reason,
            });
            continue;
        }
        live.push(action);
        let mutated = action.mutated_ids();
        for file in &files {
            let id = file.frontmatter.id().unwrap_or_default();
            if !mutated.contains(&id) || seen.iter().any(|held| held == id) {
                continue;
            }
            seen.push(id.to_owned());
            entries.push(manifest_entry_for(file));
        }
    }

    let created_summaries = live
        .iter()
        .filter(|action| action.kind == "derivation" && action.older.is_some())
        .filter_map(|action| action.memory_id.clone())
        .filter(|id| id.starts_with("summary-"))
        .collect();
    let manifest_path = write_manifest(
        deps.data_dir,
        &Manifest {
            run_id: child_run_id.to_owned(),
            namespace: namespace.to_owned(),
            at: now_iso.clone(),
            entries,
            created_summaries,
        },
    )
    .await?;
    let mut applied: Vec<String> = Vec::new();
    for action in live {
        apply_change(deps, namespace, action, &now_iso).await?;
        applied.push(action.id.clone());
    }
    Ok(ApplyOutcome {
        run_id: child_run_id.to_owned(),
        manifest_path,
        applied,
        skipped,
    })
}

fn target_status(file: &MemoryFile) -> String {
    file.frontmatter
        .status()
        .map(|status| status.as_str().to_owned())
        .unwrap_or_else(|| "active".to_owned())
}

/// The ids a change overwrites, for the caller checking reversibility.
#[must_use]
pub fn mutated_ids(change: &ProposedChange) -> Vec<String> {
    change
        .mutated_ids()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// `reversible`: only a change that overwrote a record can be undone.
#[must_use]
pub fn reversible(change: &ProposedChange) -> bool {
    change.reversible()
}

/// The restore outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct RestoreOutcome {
    pub run_id: String,
    /// The namespace the run covered; absent only for a manifest written
    /// before the field was read back.
    pub namespace: Option<String>,
    pub restored: u32,
    pub already_current: u32,
}

/// `restoreRun`: replay the manifest idempotently.
pub async fn restore_run<S: StorageLike>(
    deps: &GovernanceDeps<'_, S>,
    run_id: &str,
) -> Result<RestoreOutcome, String> {
    let manifest_path = manifest_path_for(deps.data_dir, run_id);
    let Some(raw) = read_state(&manifest_path).await.ok().flatten() else {
        return Err(format!("no such governance run: {run_id}"));
    };
    let manifest: Manifest = serde_json::from_str(&raw).map_err(|error| error.to_string())?;

    let mut restored = 0u32;
    let mut already_current = 0u32;
    for entry in &manifest.entries {
        let Some(file) = deps
            .storage
            .get_memory_by_id(&entry.id, Some(&manifest.namespace))
            .await
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        let fm = &file.frontmatter;
        let text = |key: &str| fm.get(key).and_then(JsonValue::as_str).map(str::to_owned);
        let matches = fm
            .status()
            .map(|status| status.as_str().to_owned())
            .unwrap_or_else(|| "active".to_owned())
            == entry.previous_status
            && text("supersededBy") == entry.previous_superseded_by
            && text("invalid_at") == entry.previous_invalid_at;
        if matches {
            already_current += 1;
            continue;
        }
        if entry.id.starts_with("summary-") && !manifest.created_summaries.is_empty() {
            let Some(successor) = file
                .frontmatter
                .get("supersededBy")
                .and_then(JsonValue::as_str)
                .filter(|id| {
                    manifest
                        .created_summaries
                        .iter()
                        .any(|created| created == id)
                })
            else {
                continue;
            };
            let Some(successor) = deps
                .storage
                .get_memory_by_id(successor, Some(&manifest.namespace))
                .await
                .map_err(|err| err.to_string())?
            else {
                continue;
            };
            if !is_current(
                &successor.frontmatter,
                crate::parse_instant(&(deps.now)()).unwrap_or(f64::NAN),
            ) {
                continue;
            }
        }
        let mut patch = MemoryPatch::new();
        patch.set("status", JsonValue::String(entry.previous_status.clone()));
        patch.set("updated", JsonValue::String((deps.now)()));
        if let Some(value) = &entry.previous_superseded_by {
            patch.set("supersededBy", JsonValue::String(value.clone()));
        }
        if let Some(value) = &entry.previous_superseded_at {
            patch.set("supersededAt", JsonValue::String(value.clone()));
        }
        if let Some(value) = &entry.previous_invalid_at {
            patch.set("invalid_at", JsonValue::String(value.clone()));
        }
        if let Some(value) = &entry.previous_archived_at {
            patch.set("archivedAt", JsonValue::String(value.clone()));
        }
        // Confirmation is agreement with a specific disposition, not a
        // property of the record. Restoring undoes that disposition, so the
        // agreement has to go with it.
        let mut clear: Vec<&str> = vec!["confirmedAt"];
        if entry.previous_superseded_by.is_none() {
            clear.extend(["supersededBy", "supersessionCause"]);
        }
        if entry.previous_superseded_at.is_none() {
            clear.push("supersededAt");
        }
        if entry.previous_invalid_at.is_none() {
            clear.push("invalid_at");
        }
        if entry.previous_archived_at.is_none() {
            clear.push("archivedAt");
        }
        deps.storage
            .update_memory(&entry.id, &patch, &clear)
            .await
            .map_err(|error| error.to_string())?;
        restored += 1;
    }
    for id in &manifest.created_summaries {
        let Some(summary) = deps
            .storage
            .get_memory_by_id(id, Some(&manifest.namespace))
            .await
            .map_err(|err| err.to_string())?
        else {
            continue;
        };
        let now = (deps.now)();
        if !is_current(
            &summary.frontmatter,
            crate::parse_instant(&now).unwrap_or(f64::NAN),
        ) {
            continue;
        }
        let mut patch = MemoryPatch::new();
        patch.set("status", "superseded");
        patch.set("invalid_at", now.clone());
        patch.set("updated", now);
        deps.storage
            .update_memory(id, &patch, &[])
            .await
            .map_err(|err| err.to_string())?;
        restored += 1;
    }
    if !manifest.created_summaries.is_empty() {
        reconcile_summary_restore(deps, &manifest).await?;
    }
    Ok(RestoreOutcome {
        run_id: run_id.to_owned(),
        namespace: Some(manifest.namespace).filter(|name| !name.is_empty()),
        restored,
        already_current,
    })
}

async fn reconcile_summary_restore<S: StorageLike>(
    deps: &GovernanceDeps<'_, S>,
    manifest: &Manifest,
) -> Result<(), String> {
    let aliases = crate::entity_alias::read_alias_table(deps.data_dir, &manifest.namespace)
        .await
        .map_err(|err| err.to_string())?;
    let mut affected = std::collections::BTreeSet::new();
    for id in manifest
        .entries
        .iter()
        .filter(|entry| entry.id.starts_with("summary-"))
        .map(|entry| &entry.id)
        .chain(manifest.created_summaries.iter())
    {
        if let Some(file) = deps
            .storage
            .get_memory_by_id(id, Some(&manifest.namespace))
            .await
            .map_err(|err| err.to_string())?
            && let Some(name) = file
                .frontmatter
                .get("entityRef")
                .and_then(JsonValue::as_str)
        {
            affected.insert(aliases.resolve(name));
        }
    }
    let now = (deps.now)();
    let now_ms = crate::parse_instant(&now).unwrap_or(f64::NAN);
    for entity in affected {
        let mut names = vec![entity.clone()];
        for entry in aliases.entries() {
            for name in [&entry.from, &entry.to] {
                if aliases.resolve(name) == entity {
                    names.push(name.clone());
                }
            }
        }
        names.sort();
        names.dedup();
        let mut summaries = deps
            .storage
            .memories_for_entity(&manifest.namespace, &names)
            .await
            .map_err(|err| err.to_string())?
            .into_iter()
            .filter(|file| {
                file.frontmatter
                    .id()
                    .is_some_and(|id| id.starts_with("summary-"))
                    && is_current(&file.frontmatter, now_ms)
            })
            .collect::<Vec<_>>();
        summaries.sort_by(|a, b| {
            let created = |file: &MemoryFile| {
                file.frontmatter
                    .created()
                    .and_then(crate::parse_instant)
                    .unwrap_or(f64::NEG_INFINITY)
            };
            created(b)
                .total_cmp(&created(a))
                .then_with(|| a.frontmatter.id().cmp(&b.frontmatter.id()))
        });
        let Some(keep) = summaries
            .first()
            .and_then(|file| file.frontmatter.id())
            .map(str::to_owned)
        else {
            continue;
        };
        for summary in summaries.iter().skip(1) {
            let Some(id) = summary.frontmatter.id() else {
                continue;
            };
            let plan = supersession_patch(&keep, &now, SupersessionCause::Dependency);
            let mut patch = MemoryPatch::new();
            for (key, value) in plan.fields() {
                patch.set(key, value);
            }
            deps.storage
                .update_memory(id, &patch, &[])
                .await
                .map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

/// `listRuns`: the manifest ids, sorted.
pub async fn list_runs(data_dir: &Path) -> Result<Vec<String>, StoreError> {
    let files = list_state_files(&data_dir.join("state").join("governance")).await?;
    let mut runs: Vec<String> = files
        .into_iter()
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .collect();
    runs.sort();
    Ok(runs)
}

/// The alias file beside a namespace, re-exported for callers that need the
/// path the merge wrote to.
#[must_use]
pub fn alias_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    alias_file_for(data_dir, namespace)
}

/// A target's pre-state, for the lane building proposals directly.
#[must_use]
pub fn target_of(file: &MemoryFile) -> ActionTarget {
    ActionTarget {
        id: file.frontmatter.id().unwrap_or_default().to_owned(),
        status: target_status(file),
        content_hash: content_hash_of(&file.content),
        metadata_hash: None,
        access_hash: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::types::{MemoryCategory, MemoryFrontmatter};

    fn memory(id: &str, content: &str, over: &[(&str, JsonValue)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z",
            "test",
            "main",
        );
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("/data/main/{id}.md"),
            frontmatter,
            content: content.to_owned(),
        }
    }

    fn policy() -> RetentionPolicy {
        RetentionPolicy {
            archive_after_days: 90.0,
            protected_categories: vec!["decision".to_owned()],
        }
    }

    #[test]
    fn duplicate_detection_runs_before_protection() {
        let files = vec![
            memory("a", "same text", &[]),
            memory("b", "same text", &[("category", "decision".into())]),
        ];
        let actions = propose(&files, &policy(), 1_784_000_000_000.0);
        // Id order puts `a` first: it takes the first hash slot and is then
        // proposed for decay; `b` is a duplicate — flagged even though its
        // category is protected, because protection is checked after
        // duplicate detection.
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[1].id, "b");
        assert_eq!(actions[1].reason, "exact_duplicate");
    }

    #[test]
    fn a_low_confidence_or_decayed_record_is_proposed_with_its_reason() {
        let now = crate::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let files = vec![
            memory(
                "spec",
                "speculative",
                &[("confidence", JsonValue::Number(0.2))],
            ),
            memory(
                "old",
                "decayed",
                &[
                    ("lastAccessed", "2026-01-01T00:00:00.000Z".into()),
                    ("accessCount", JsonValue::Number(3.0)),
                ],
            ),
            memory(
                "fresh",
                "fresh",
                &[("lastAccessed", "2026-06-14T00:00:00.000Z".into())],
            ),
        ];
        let actions = propose(&files, &policy(), now);
        // Id order: `old` before `spec`.
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].id, "old");
        assert_eq!(actions[0].reason, "decayed_unused");
        assert!(actions[0].detail.contains("days since last of 3 reads"));
        assert_eq!(actions[1].id, "spec");
        assert_eq!(actions[1].reason, "speculative_low_confidence");
        assert_eq!(actions[1].detail, "confidence 0.2");
    }

    #[test]
    fn a_protected_or_derived_or_superseded_record_is_never_governed() {
        let now = crate::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
        let files = vec![
            memory("protected", "x", &[("category", "decision".into())]),
            memory(
                "derived",
                "y",
                &[("derivedFrom", JsonValue::Array(vec!["a".into()]))],
            ),
            memory(
                "superseded",
                "z",
                &[
                    ("status", "superseded".into()),
                    ("invalid_at", "2026-01-02T00:00:00.000Z".into()),
                ],
            ),
        ];
        assert!(propose(&files, &policy(), now).is_empty());
    }

    #[test]
    fn the_run_id_is_the_namespace_and_instant_hash() {
        let run_id = governance_run_id("main", "2026-06-15T03:00:00.000Z");
        assert!(run_id.starts_with("gov-"));
        assert_eq!(run_id.len(), 20);
        // Stable for the same inputs, different for a different instant.
        assert_eq!(
            run_id,
            governance_run_id("main", "2026-06-15T03:00:00.000Z")
        );
        assert_ne!(
            run_id,
            governance_run_id("team", "2026-06-15T03:00:00.000Z")
        );
    }
}
