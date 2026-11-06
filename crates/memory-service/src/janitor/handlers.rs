use super::admin::apply_proposal;
use super::proposals::{JanitorProposal, ProposedChange, proposal_path_for, write_proposal};
use super::sweeper::{JobOutcome, SweepBudget};
use crate::governance::ApplyDeps;
use crate::maintain::MaintainDeps;
use memory_store::jobs::Job;
use memory_store::port::{StorageLike, StoreError};
use memory_store::registry::{read_state, with_state_lock_result};

#[derive(Clone, Default)]
struct Actions {
    changes: Vec<(ProposedChange, bool)>,
    manifest: Vec<crate::governance::ManifestEntry>,
}

tokio::task_local! {
    static RUN_ACTIONS: std::sync::Arc<std::sync::Mutex<Actions>>;
}

pub async fn capture_actions<T>(work: impl std::future::Future<Output = T>) -> T {
    RUN_ACTIONS
        .scope(
            std::sync::Arc::new(std::sync::Mutex::new(Actions::default())),
            work,
        )
        .await
}

pub fn current_actions() -> Vec<(ProposedChange, bool)> {
    RUN_ACTIONS
        .try_with(|a| a.lock().unwrap_or_else(|e| e.into_inner()).changes.clone())
        .unwrap_or_default()
}

pub fn current_manifest() -> Vec<crate::governance::ManifestEntry> {
    RUN_ACTIONS
        .try_with(|a| a.lock().unwrap_or_else(|e| e.into_inner()).manifest.clone())
        .unwrap_or_default()
}

pub async fn run_job<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    job: &Job,
    budget: &mut SweepBudget,
    apply: bool,
) -> Result<JobOutcome, String> {
    if job.namespace != ns {
        return Err("job namespace does not match run".to_owned());
    }
    match job.kind.as_str() {
        "memory" => super::memory_jobs::run_memory(deps, ns, job, budget, apply).await,
        "entity" => super::entity_jobs::run_entity(deps, ns, job, budget, apply).await,
        other => Err(format!("unknown janitor job kind: {other}")),
    }
}

pub async fn record_change<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    job: &Job,
    change: ProposedChange,
    apply: bool,
) -> Result<Option<String>, String> {
    let run_id = format!("job-{}-{}-{}", job.id, job.revision, change.id);
    let file = proposal_path_for(deps.data_dir, &run_id);
    let (id,before,capture)=with_state_lock_result(&file, || Box::pin(async {
        let result:Result<_,String>=async {
        let prior = read_state(&file).await.map_err(|e| e.to_string())?;
        let is_new = prior.is_none();
        let proposal = match prior {
            Some(raw) => {
                serde_json::from_str::<JanitorProposal>(&raw).map_err(|e| e.to_string())?
            }
            None => {
                let p = JanitorProposal {
                    run_id,
                    namespace: ns.to_owned(),
                    at: (deps.now)(),
                    mode: if apply { "apply" } else { "propose" }.to_owned(),
                    actions: vec![change.clone()],
                    applied: Vec::new(),
                };
                write_proposal(deps.data_dir, &p)
                    .await
                    .map_err(|e| e.to_string())?;
                p
            }
        };
        if apply && proposal.applied.contains(&change.id) {
            return Ok((change.memory_id.clone(),Vec::new(),false));
        }
        if !apply && is_new {
            let mut counts = [0; 5];
            if let Some(i) = change.counter_index() { counts[i] = 1; }
            let entry = serde_json::json!({
                "at":proposal.at,"namespace":ns,"runId":proposal.run_id,"applied":false,"trigger":"manual",
                "duplicates":counts[0],"contradictions":counts[1],"entityMerges":counts[2],"derivations":counts[3],"governanceActions":counts[4],
                "proposalPath":file.to_string_lossy(),
            });
            memory_store::ledger::append_line(&super::ledger::ledger_path_for(deps.data_dir), &format!("{entry}\n")).await.map_err(|e|e.to_string())?;
        }
        let mut before = Vec::new();
        if apply {
            for id in change.mutated_ids() {
                if let Some(file) = deps.storage.get_memory_by_id(id, Some(ns)).await.map_err(|e|e.to_string())? {
                    before.push(crate::governance::manifest_entry_for(&file));
                }
            }
        }
        if apply && !proposal.applied.contains(&change.id) {
            let result = apply_proposal(
                &ApplyDeps {
                    storage: deps.storage,
                    data_dir: deps.data_dir,
                    now: deps.now,
                },
                &proposal,
                std::slice::from_ref(&change),
            )
            .await?;
            if !result.applied.contains(&change.id) {
                return Err("janitor proposal became stale before applying".to_owned());
            }
        }
        Ok((change.memory_id.clone(),before,true))
        }.await;
        result.map_err(StoreError::message)
    })).await.map_err(|e|e.to_string())?;
    if capture {
        let _ = RUN_ACTIONS.try_with(|actions| {
            let mut actions = actions.lock().unwrap_or_else(|e| e.into_inner());
            if !actions.changes.iter().any(|(a, _)| a.id == change.id) {
                actions.changes.push((change.clone(), apply));
            }
            for entry in before {
                if !actions.manifest.iter().any(|e| e.id == entry.id) {
                    actions.manifest.push(entry);
                }
            }
        });
    }
    Ok(id)
}

pub fn metadata_hash(file: &memory_core::types::MemoryFile) -> String {
    let entries = [
        "namespace",
        "entityRef",
        "structuredAttributes",
        "valid_at",
        "invalid_at",
        "updated",
        "derivedFrom",
    ]
    .into_iter()
    .filter_map(|key| {
        file.frontmatter
            .get(key)
            .map(|v| (key.to_owned(), v.clone()))
    })
    .collect();
    crate::governance::hash_of(&memory_core::js_json::JsonValue::Object(entries).to_json_string())
}

pub fn access_hash(file: &memory_core::types::MemoryFile) -> String {
    crate::governance::hash_of(
        &file
            .frontmatter
            .get("lastAccessed")
            .unwrap_or(&memory_core::js_json::JsonValue::Null)
            .to_json_string(),
    )
}

pub fn version_targets(
    mut change: ProposedChange,
    files: &[memory_core::types::MemoryFile],
) -> ProposedChange {
    for target in &mut change.targets {
        if let Some(file) = files
            .iter()
            .find(|f| f.frontmatter.id() == Some(target.id.as_str()))
        {
            target.metadata_hash = Some(metadata_hash(file));
            if change.kind == "governance" {
                target.access_hash = Some(access_hash(file));
            }
        }
    }
    change
}
