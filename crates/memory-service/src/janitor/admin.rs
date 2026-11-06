//! The operator's side of the janitor: what it proposed, applying part of it,
//! and keeping two runs off one namespace at once (ported from
//! `apps/server/src/janitor-admin.ts`).
//!
//! The service maps these codes onto its own; nothing here knows about
//! principals.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memory_core::js_json::JsonValue;
use memory_store::port::StoreError;
use memory_store::registry::{read_state, remove_state_file, with_state_lock, write_state_file};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::governance::{ApplyDeps, Skip, apply_actions};
use crate::janitor::ledger::{LedgerEntry, append_ledger_entry, find_ledger_entry, read_ledger};
use crate::janitor::proposals::{
    JanitorProposal, ProposedChange, proposal_path_for, read_proposal,
};
use crate::random::hex_lower;
use memory_store::port::StorageLike;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JanitorErrorCode {
    NotFound,
    Conflict,
    BadRequest,
}

impl JanitorErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            JanitorErrorCode::NotFound => "not_found",
            JanitorErrorCode::Conflict => "conflict",
            JanitorErrorCode::BadRequest => "bad_request",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JanitorError {
    pub code: JanitorErrorCode,
    pub message: String,
}

impl JanitorError {
    #[must_use]
    pub fn new(code: JanitorErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for JanitorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

const LEASE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Serialize, Deserialize)]
struct Lease {
    owner: String,
    #[serde(rename = "expiresAt")]
    expires_at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn new_owner() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

async fn read_lease(file: &Path) -> Result<Option<Lease>, StoreError> {
    read_state(file)
        .await?
        .map(|body| serde_json::from_str(&body).map_err(|err| StoreError::message(err.to_string())))
        .transpose()
}

async fn write_lease(file: &Path, owner: &str, ttl: Duration) -> Result<(), StoreError> {
    let lease = Lease {
        owner: owner.to_owned(),
        expires_at: now_ms().saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX)),
    };
    let body = serde_json::to_string(&lease).map_err(|err| StoreError::message(err.to_string()))?;
    write_state_file(file, &body).await
}

async fn acquire_lease(file: &Path, owner: &str, ttl: Duration) -> Result<bool, StoreError> {
    with_state_lock(file, || async {
        if let Some(cur) = read_lease(file).await?
            && cur.owner != owner
            && cur.expires_at > now_ms()
        {
            return Ok(false);
        }
        write_lease(file, owner, ttl).await?;
        Ok(true)
    })
    .await
}

async fn renew_lease(file: &Path, owner: &str, ttl: Duration) -> Result<(), StoreError> {
    with_state_lock(file, || async {
        match read_lease(file).await? {
            Some(lease) if lease.owner == owner && lease.expires_at > now_ms() => {
                write_lease(file, owner, ttl).await
            }
            _ => Err(StoreError::message("janitor run lease was lost")),
        }
    })
    .await
}

async fn release_lease(file: &Path, owner: &str) -> Result<(), StoreError> {
    with_state_lock(file, || async {
        if read_lease(file)
            .await?
            .is_some_and(|lease| lease.owner == owner)
        {
            remove_state_file(file).await
        } else {
            Ok(())
        }
    })
    .await
}

struct HeldRun<'a> {
    held: &'a Mutex<BTreeSet<String>>,
    key: String,
}

impl Drop for HeldRun<'_> {
    fn drop(&mut self) {
        self.held
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.key);
    }
}

/// One in-flight run per namespace; a second caller is refused, never queued.
///
/// The in-process set covers the common single-process case. Across processes
/// a short-lived lease under `state/locks/<sha256(namespace)>` is held for the
/// run and renewed in the background; the state lock is taken only to read or
/// write the lease, never while the work runs.
#[derive(Debug)]
pub struct RunLock {
    held: Mutex<BTreeSet<String>>,
    ttl: Duration,
}

impl Default for RunLock {
    fn default() -> Self {
        Self {
            held: Mutex::default(),
            ttl: LEASE_TTL,
        }
    }
}

impl RunLock {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn busy(&self) -> bool {
        self.held.lock().map_or(true, |held| !held.is_empty())
    }

    /// `run`: refuses a namespace already running, leasing it across
    /// processes when a data directory is given.
    pub async fn run<T, F, Fut>(
        &self,
        data_dir: Option<&Path>,
        namespace: Option<&str>,
        work: F,
    ) -> Result<T, JanitorError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
        T: Send,
    {
        let Some(namespace) = namespace else {
            return Ok(work().await);
        };
        let key = namespace.to_owned();
        {
            let mut held = self.held.lock().map_err(|_| {
                JanitorError::new(JanitorErrorCode::Conflict, "janitor lock poisoned")
            })?;
            if held.contains(&key) {
                return Err(JanitorError::new(
                    JanitorErrorCode::Conflict,
                    format!("a janitor run is already in progress on {namespace}"),
                ));
            }
            held.insert(key.clone());
        }
        let _held = HeldRun {
            held: &self.held,
            key,
        };
        self.run_leased(data_dir, namespace, work).await
    }

    async fn run_leased<T, F, Fut>(
        &self,
        data_dir: Option<&Path>,
        namespace: &str,
        work: F,
    ) -> Result<T, JanitorError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
        T: Send,
    {
        let Some(data_dir) = data_dir else {
            return Ok(work().await);
        };
        let digest = hash_of_text(namespace);
        let file = data_dir.join("state").join("locks").join(digest);
        let owner = new_owner();
        let ttl = self.ttl;
        let got = acquire_lease(&file, &owner, ttl)
            .await
            .map_err(|e| JanitorError::new(JanitorErrorCode::Conflict, e.to_string()))?;
        if !got {
            return Err(JanitorError::new(
                JanitorErrorCode::Conflict,
                format!("a janitor run is already in progress on {namespace}"),
            ));
        }
        let renew = async {
            loop {
                tokio::time::sleep(ttl / 3).await;
                match tokio::time::timeout(ttl / 3, renew_lease(&file, &owner, ttl)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => return err,
                    Err(_) => return StoreError::message("janitor run lease renewal timed out"),
                }
            }
        };
        let result = tokio::select! {
            out = work() => Ok(out),
            err = renew => Err(JanitorError::new(JanitorErrorCode::Conflict, err.to_string())),
        };
        let released = tokio::time::timeout(ttl / 3, release_lease(&file, &owner))
            .await
            .map_err(|_| {
                JanitorError::new(
                    JanitorErrorCode::Conflict,
                    "janitor run lease release timed out",
                )
            })?
            .map_err(|err| JanitorError::new(JanitorErrorCode::Conflict, err.to_string()));
        released?;
        result
    }
}

/// One action as the run view carries it: the proposal's action plus the two
/// flags a reader needs.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionView {
    pub change: ProposedChange,
    pub applied: bool,
}

/// `RunView`: the ledger entry plus the proposal file, when one exists.
#[derive(Clone, Debug, PartialEq)]
pub struct RunView {
    pub entry: LedgerEntry,
    pub proposal: Option<ProposalView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProposalView {
    pub proposal: JanitorProposal,
    pub actions: Vec<ActionView>,
}

impl ProposalView {
    /// The wire shape Node spreads: every action with `applied` and
    /// `reversible` appended.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut base = match JsonValue::from_json_str(&self.proposal_to_string()) {
            Ok(JsonValue::Object(entries)) => entries,
            _ => Vec::new(),
        };
        let actions: Vec<JsonValue> = self
            .actions
            .iter()
            .map(|action| {
                let mut fields = match change_to_json(&action.change) {
                    JsonValue::Object(entries) => entries,
                    _ => Vec::new(),
                };
                fields.push(("applied".to_owned(), JsonValue::Bool(action.applied)));
                fields.push((
                    "reversible".to_owned(),
                    JsonValue::Bool(action.change.reversible()),
                ));
                JsonValue::Object(fields)
            })
            .collect();
        match base.iter_mut().find(|(key, _)| key == "actions") {
            Some(slot) => slot.1 = JsonValue::Array(actions),
            None => base.push(("actions".to_owned(), JsonValue::Array(actions))),
        }
        JsonValue::Object(base)
    }

    fn proposal_to_string(&self) -> String {
        serde_json::to_string(&self.proposal).unwrap_or_default()
    }
}

fn change_to_json(change: &ProposedChange) -> JsonValue {
    let Ok(json) = serde_json::to_string(change) else {
        return JsonValue::Null;
    };
    JsonValue::from_json_str(&json).unwrap_or(JsonValue::Null)
}

/// `listRuns`: newest first, the caller's readable namespaces only.
pub async fn list_runs(
    data_dir: &Path,
    namespace: Option<&str>,
    limit: usize,
    can_read: impl Fn(&str) -> bool,
) -> Result<Vec<LedgerEntry>, StoreError> {
    let entries = read_ledger(data_dir, limit, namespace).await?;
    Ok(entries
        .into_iter()
        .filter(|entry| can_read(&entry.namespace))
        .collect())
}

/// `viewRun`: the ledger entry, with the proposal file read from the parent
/// run when the entry is a per-action apply.
pub async fn view_run(data_dir: &Path, run_id: &str) -> Result<RunView, JanitorError> {
    let Some(entry) = find_ledger_entry(data_dir, run_id)
        .await
        .map_err(|error| JanitorError::new(JanitorErrorCode::NotFound, error.to_string()))?
    else {
        return Err(JanitorError::new(
            JanitorErrorCode::NotFound,
            format!("no such janitor run: {run_id}"),
        ));
    };
    let target = entry.parent_run_id.as_deref().unwrap_or(run_id);
    let proposal = read_proposal(data_dir, target)
        .await
        .map_err(|error| JanitorError::new(JanitorErrorCode::NotFound, error.to_string()))?;
    Ok(match proposal {
        None => RunView {
            entry,
            proposal: None,
        },
        Some(proposal) => {
            let applied: BTreeSet<String> = proposal.applied.iter().cloned().collect();
            let actions = proposal
                .actions
                .iter()
                .map(|change| ActionView {
                    applied: applied.contains(&change.id),
                    change: change.clone(),
                })
                .collect();
            RunView {
                entry,
                proposal: Some(ProposalView { proposal, actions }),
            }
        }
    })
}

/// `loadProposal`: the raw submitted id, validated before anything reads it.
pub async fn load_proposal(
    data_dir: &Path,
    run_id: &JsonValue,
) -> Result<JanitorProposal, JanitorError> {
    let Some(run_id) = run_id.as_str().map(str::trim).filter(|id| !id.is_empty()) else {
        return Err(JanitorError::new(
            JanitorErrorCode::BadRequest,
            "runId must be a non-empty string",
        ));
    };
    match read_proposal(data_dir, run_id)
        .await
        .map_err(|error| JanitorError::new(JanitorErrorCode::NotFound, error.to_string()))?
    {
        Some(proposal) => Ok(proposal),
        None => Err(JanitorError::new(
            JanitorErrorCode::NotFound,
            format!("no such janitor proposal: {run_id}"),
        )),
    }
}

/// `selectActions`: every id is validated before anything is applied, so a bad
/// one at the end costs nothing.
pub fn select_actions(
    proposal: &JanitorProposal,
    action_ids: &JsonValue,
) -> Result<Vec<ProposedChange>, JanitorError> {
    let applied: BTreeSet<&str> = proposal.applied.iter().map(String::as_str).collect();
    if action_ids.as_str() == Some("all") {
        let remaining: Vec<ProposedChange> = proposal
            .actions
            .iter()
            .filter(|action| !applied.contains(action.id.as_str()))
            .cloned()
            .collect();
        if remaining.is_empty() {
            return Err(JanitorError::new(
                JanitorErrorCode::Conflict,
                format!("every action of {} is already applied", proposal.run_id),
            ));
        }
        return Ok(remaining);
    }
    let JsonValue::Array(items) = action_ids else {
        return Err(JanitorError::new(
            JanitorErrorCode::BadRequest,
            "actionIds must be \"all\" or a non-empty array of ids",
        ));
    };
    if items.is_empty() {
        return Err(JanitorError::new(
            JanitorErrorCode::BadRequest,
            "actionIds must be \"all\" or a non-empty array of ids",
        ));
    }
    let mut chosen = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw in items {
        let Some(id) = raw.as_str() else {
            return Err(JanitorError::new(
                JanitorErrorCode::BadRequest,
                "actionIds must be strings",
            ));
        };
        let Some(action) = proposal.actions.iter().find(|action| action.id == id) else {
            return Err(JanitorError::new(
                JanitorErrorCode::NotFound,
                format!("no such action in {}: {id}", proposal.run_id),
            ));
        };
        if applied.contains(id) {
            return Err(JanitorError::new(
                JanitorErrorCode::Conflict,
                format!("action already applied: {id}"),
            ));
        }
        if !seen.insert(id.to_owned()) {
            continue;
        }
        chosen.push(action.clone());
    }
    Ok(chosen)
}

/// The outcome of one per-action apply.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyResult {
    pub child_run_id: String,
    pub applied: Vec<String>,
    pub skipped: Vec<Skip>,
    pub remaining: usize,
}

/// The ledger counter each action kind increments, by position: duplicates,
/// contradictions, entityMerges, derivations, governanceActions.
fn counter_of(kind: &str) -> Option<usize> {
    match kind {
        "duplicate" => Some(0),
        "contradiction" => Some(1),
        "entity_merge" => Some(2),
        "derivation" => Some(3),
        "governance" => Some(4),
        _ => None,
    }
}

/// `applyProposal`: apply a chosen subset under its own restore manifest and a
/// child run id, then record the child in the ledger.
pub async fn apply_proposal<S: StorageLike>(
    deps: &ApplyDeps<'_, S>,
    proposal: &JanitorProposal,
    selected: &[ProposedChange],
) -> Result<ApplyResult, String> {
    let path = proposal_path_for(deps.data_dir, &proposal.run_id);
    memory_store::registry::with_state_lock_result(&path, || async {
        Box::pin(apply_proposal_inner(deps, proposal, selected))
            .await
            .map_err(StoreError::message)
    })
    .await
    .map_err(|e| e.to_string())
}

async fn apply_proposal_inner<S: StorageLike>(
    deps: &ApplyDeps<'_, S>,
    proposal: &JanitorProposal,
    selected: &[ProposedChange],
) -> Result<ApplyResult, String> {
    let at = (deps.now)();
    let child_run_id = format!(
        "gov-{}",
        &hash_of_text(&format!("{}{at}", proposal.run_id))[..16]
    );
    let outcome = apply_actions(deps, &proposal.namespace, selected, &child_run_id).await?;
    let next = crate::janitor::proposals::mark_applied(
        deps.data_dir,
        &proposal.run_id,
        &outcome.applied,
        true,
    )
    .await?;

    let mut counts = [0i64; 5];
    for action in selected {
        if outcome.applied.contains(&action.id)
            && let Some(index) = counter_of(&action.kind)
        {
            counts[index] += 1;
        }
    }
    let entry = LedgerEntry {
        at,
        namespace: proposal.namespace.clone(),
        run_id: child_run_id.clone(),
        applied: true,
        trigger: "manual".to_owned(),
        duplicates: counts[0],
        contradictions: counts[1],
        entity_merges: counts[2],
        derivations: counts[3],
        governance_actions: counts[4],
        parent_run_id: Some(proposal.run_id.clone()),
        applied_action_ids: Some(outcome.applied.clone()),
        proposal_path: Some(
            proposal_path_for(deps.data_dir, &proposal.run_id)
                .to_string_lossy()
                .into_owned(),
        ),
        ..LedgerEntry::default()
    };
    append_ledger_entry(deps.data_dir, &entry)
        .await
        .map_err(|e| e.to_string())?;
    Ok(ApplyResult {
        child_run_id,
        applied: outcome.applied,
        skipped: outcome.skipped,
        remaining: next.actions.len() - next.applied.len(),
    })
}

fn hash_of_text(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex_lower(&hasher.finalize())
}

/// After a restore, the reversible actions that run applied are proposed
/// again. A derivation or merge survives the restore untouched; re-proposing
/// it would write the same record or alias a second time.
pub async fn unmark_restored(data_dir: &Path, entry: &LedgerEntry) -> Result<(), JanitorError> {
    let target = entry.parent_run_id.as_deref().unwrap_or(&entry.run_id);
    let Some(proposal) = read_proposal(data_dir, target)
        .await
        .map_err(|error| JanitorError::new(JanitorErrorCode::NotFound, error.to_string()))?
    else {
        return Ok(());
    };
    let restorable: BTreeSet<String> = proposal
        .actions
        .iter()
        .filter(|action| action.reversible())
        .map(|action| action.id.clone())
        .collect();
    let ids: Vec<String> = entry
        .applied_action_ids
        .clone()
        .unwrap_or_else(|| proposal.applied.clone())
        .into_iter()
        .filter(|id| restorable.contains(id))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    if let Err(error) = crate::janitor::proposals::mark_applied(data_dir, target, &ids, false).await
    {
        eprintln!(
            "memory: could not unmark restored janitor actions runId={} error={error}",
            entry.run_id
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal() -> JanitorProposal {
        JanitorProposal {
            run_id: "gov-1".to_owned(),
            namespace: "main".to_owned(),
            at: "2026-06-15T03:00:00.000Z".to_owned(),
            mode: "apply".to_owned(),
            actions: vec![
                ProposedChange {
                    id: "act-a".to_owned(),
                    kind: "duplicate".to_owned(),
                    member_ids: vec!["m1".to_owned(), "m2".to_owned()],
                    reason: "semantic_duplicate".to_owned(),
                    detail: "m2 duplicates m1 (1.00)".to_owned(),
                    targets: Vec::new(),
                    keep: Some("m1".to_owned()),
                    drop: Some("m2".to_owned()),
                    older: None,
                    newer: None,
                    from: None,
                    to: None,
                    score: Some(1.0),
                    key: None,
                    content: None,
                    derived_from: None,
                    entity_ref: None,
                    memory_id: None,
                    suggested_status: None,
                },
                ProposedChange {
                    id: "act-b".to_owned(),
                    kind: "entity_merge".to_owned(),
                    member_ids: vec!["x".to_owned(), "y".to_owned()],
                    reason: "entity_alias".to_owned(),
                    detail: "x is an alias of y (0.80)".to_owned(),
                    targets: Vec::new(),
                    keep: None,
                    drop: None,
                    older: None,
                    newer: None,
                    from: Some("x".to_owned()),
                    to: Some("y".to_owned()),
                    score: Some(0.8),
                    key: None,
                    content: None,
                    derived_from: None,
                    entity_ref: None,
                    memory_id: None,
                    suggested_status: None,
                },
            ],
            applied: vec!["act-a".to_owned()],
        }
    }

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nm-lease-{tag}-{}", new_owner()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        dir
    }

    fn lease_file(dir: &Path, ns: &str) -> std::path::PathBuf {
        dir.join("state").join("locks").join(hash_of_text(ns))
    }

    #[tokio::test]
    async fn lease_refuses_a_second_runlock_and_releases_after_the_run() {
        let dir = tmp_dir("conflict");
        let a = RunLock::new();
        let b = RunLock::new();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let first = a.run(Some(&dir), Some("main"), || async {
            let _ = started_tx.send(());
            let _ = rx.await;
            1
        });
        let second = async {
            let _ = started_rx.await;
            let res = b.run(Some(&dir), Some("main"), || async { 2 }).await;
            let _ = tx.send(());
            res
        };
        let (r1, r2) = tokio::join!(first, second);
        assert_eq!(r1.ok(), Some(1));
        assert_eq!(r2.err().map(|e| e.code), Some(JanitorErrorCode::Conflict));
        assert!(
            read_lease(&lease_file(&dir, "main"))
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .is_none()
        );
        let again = b.run(Some(&dir), Some("main"), || async { 3 }).await;
        assert_eq!(again.ok(), Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lease_takes_over_an_expired_owner() {
        let dir = tmp_dir("expired");
        let file = lease_file(&dir, "main");
        let stale = Lease {
            owner: "gone".to_owned(),
            expires_at: now_ms().saturating_sub(1000),
        };
        let body = serde_json::to_string(&stale).unwrap_or_default();
        write_state_file(&file, &body)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let res = RunLock::new()
            .run(Some(&dir), Some("main"), || async { 7 })
            .await;
        assert_eq!(res.ok(), Some(7));
        let live = Lease {
            owner: "other".to_owned(),
            expires_at: now_ms() + 60_000,
        };
        let body = serde_json::to_string(&live).unwrap_or_default();
        write_state_file(&file, &body)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let res = RunLock::new()
            .run(Some(&dir), Some("main"), || async { 8 })
            .await;
        assert_eq!(res.err().map(|e| e.code), Some(JanitorErrorCode::Conflict));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_a_run_releases_the_local_guard_and_stops_renewing() {
        let dir = tmp_dir("cancel");
        let lock = std::sync::Arc::new(RunLock {
            held: Mutex::default(),
            ttl: Duration::from_millis(60),
        });
        let task_lock = std::sync::Arc::clone(&lock);
        let task_dir = dir.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            task_lock
                .run(Some(&task_dir), Some("main"), || async {
                    let _ = tx.send(());
                    std::future::pending::<()>().await;
                })
                .await
        });
        rx.await.unwrap_or_else(|err| panic!("{err}"));
        assert!(lock.busy());
        task.abort();
        let _ = task.await;
        assert!(!lock.busy());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let next = RunLock::new()
            .run(Some(&dir), Some("main"), || async { 9 })
            .await;
        assert_eq!(next.ok(), Some(9));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_lost_lease_cancels_the_work_without_deleting_its_new_owner() {
        let dir = tmp_dir("lost");
        let file = lease_file(&dir, "main");
        let lock = RunLock {
            held: Mutex::default(),
            ttl: Duration::from_millis(60),
        };
        let res = lock
            .run(Some(&dir), Some("main"), || async {
                write_lease(&file, "replacement", Duration::from_secs(60))
                    .await
                    .unwrap_or_else(|err| panic!("{err}"));
                std::future::pending::<()>().await;
            })
            .await;
        assert_eq!(
            res.err().map(|err| err.code),
            Some(JanitorErrorCode::Conflict)
        );
        assert!(!lock.busy());
        assert_eq!(
            read_lease(&file)
                .await
                .unwrap_or_else(|err| panic!("{err}"))
                .map(|lease| lease.owner),
            Some("replacement".to_owned())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unreadable_lease_refuses_work() {
        let dir = tmp_dir("corrupt");
        let file = lease_file(&dir, "main");
        write_state_file(&file, "corrupt")
            .await
            .unwrap_or_else(|err| panic!("{err}"));
        let lock = RunLock::new();
        let res: Result<(), JanitorError> = lock
            .run(Some(&dir), Some("main"), || async {
                panic!("work must not start")
            })
            .await;
        assert!(res.is_err());
        assert!(!lock.busy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn select_all_returns_only_the_remaining_actions() {
        let proposal = proposal();
        let all = JsonValue::String("all".to_owned());
        let selected = select_actions(&proposal, &all);
        match selected {
            Ok(actions) => {
                assert_eq!(actions.len(), 1);
                assert_eq!(actions[0].id, "act-b");
            }
            Err(error) => panic!("{error}"),
        }
        let applied_only = JsonValue::Array(vec![JsonValue::String("act-a".to_owned())]);
        assert!(select_actions(&proposal, &applied_only).is_err());
        let empty = JsonValue::Array(Vec::new());
        assert!(select_actions(&proposal, &empty).is_err());
        let unknown = JsonValue::Array(vec![JsonValue::String("act-z".to_owned())]);
        assert!(select_actions(&proposal, &unknown).is_err());
        let duplicated = JsonValue::Array(vec![
            JsonValue::String("act-b".to_owned()),
            JsonValue::String("act-b".to_owned()),
        ]);
        match select_actions(&proposal, &duplicated) {
            Ok(actions) => assert_eq!(actions.len(), 1),
            Err(error) => panic!("{error}"),
        }
    }
}
