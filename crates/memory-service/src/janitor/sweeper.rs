use memory_core::js_json::JsonValue;
use memory_store::port::StorageLike;
use memory_store::registry::job_queue_at;
use serde::{Deserialize, Serialize};

use crate::maintain::{MaintainDeps, MaintainOptions};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Done,
    Deferred,
}

#[derive(Clone, Debug)]
pub struct SweepBudget {
    pub max_llm_calls: u32,
    pub max_usd: f64,
    pub llm_calls: u32,
    pub embedding_calls: u32,
    pub spend_usd: f64,
    pub unpriced_calls: bool,
}

impl SweepBudget {
    pub fn new(max_llm_calls: u32, max_usd: f64) -> Self {
        Self {
            max_llm_calls,
            max_usd,
            llm_calls: 0,
            embedding_calls: 0,
            spend_usd: 0.0,
            unpriced_calls: false,
        }
    }

    pub fn reserve_llm(&mut self) -> bool {
        if self.exhausted() {
            return false;
        }
        self.llm_calls += 1;
        true
    }

    pub fn reserve_embed(&mut self) -> bool {
        if self.exhausted() || self.embedding_calls >= self.max_llm_calls.saturating_mul(2) {
            return false;
        }
        self.embedding_calls += 1;
        true
    }

    pub fn record_spend(&mut self, usd: f64) {
        if usd.is_finite() && usd >= 0.0 {
            self.spend_usd += usd;
        } else {
            self.unpriced_calls = true;
        }
    }

    pub fn exhausted(&self) -> bool {
        let spend = crate::costs::current_spend();
        self.llm_calls >= self.max_llm_calls
            || !self.max_usd.is_finite()
            || self.max_usd <= 0.0
            || self.unpriced_calls
            || spend.unpriced
            || self.spend_usd + spend.usd >= self.max_usd
    }

    pub fn from_json(value: Option<&JsonValue>) -> Self {
        let calls = value
            .and_then(|v| v.get("maxLlmCalls"))
            .and_then(JsonValue::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(25.0) as u32;
        let usd = value
            .and_then(|v| v.get("maxUsd"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(1.0);
        Self::new(calls, usd)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepReport {
    pub namespace: String,
    pub applied: bool,
    pub run_id: String,
    pub jobs_done: usize,
    pub jobs_failed: usize,
    pub jobs_left: usize,
    pub llm_calls: u32,
    pub embedding_calls: u32,
    pub spend_usd: f64,
    pub unpriced_calls: bool,
    pub stopped_at_budget: bool,
}

pub async fn run_sweep<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    opts: &MaintainOptions,
    budget: SweepBudget,
) -> Result<SweepReport, String> {
    super::handlers::capture_actions(Box::pin(run_sweep_inner(deps, ns, opts, budget))).await
}

async fn run_sweep_inner<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    opts: &MaintainOptions,
    mut budget: SweepBudget,
) -> Result<SweepReport, String> {
    super::queue::backfill(deps.storage, deps.data_dir, ns)
        .await
        .map_err(|e| e.to_string())?;
    let queue = job_queue_at(deps.data_dir);
    let mut report = SweepReport {
        namespace: ns.to_owned(),
        applied: opts.apply,
        run_id: format!("janitor-{}", uuid::Uuid::new_v4()),
        jobs_done: 0,
        jobs_failed: 0,
        jobs_left: 0,
        llm_calls: 0,
        embedding_calls: 0,
        spend_usd: 0.0,
        unpriced_calls: false,
        stopped_at_budget: false,
    };
    let started = std::time::Instant::now();
    loop {
        if report.jobs_done >= 1000 || started.elapsed() >= std::time::Duration::from_secs(50) {
            break;
        }
        if budget.exhausted() {
            report.stopped_at_budget = queue.count(ns).await.map_err(|e| e.to_string())? > 0;
            break;
        }
        let jobs = queue
            .claim(ns, &["memory", "entity"], 1, 600_000, 3)
            .await
            .map_err(|e| e.to_string())?;
        let Some(job) = jobs.first() else {
            break;
        };
        let llm_before = budget.llm_calls;
        let embed_before = budget.embedding_calls;
        let (outcome, spend) =
            crate::costs::capture_spend(run_claimed(deps, ns, job, &mut budget, opts.apply)).await;
        budget.llm_calls = budget.llm_calls.max(llm_before.saturating_add(spend.calls));
        budget.embedding_calls = budget
            .embedding_calls
            .max(embed_before.saturating_add(spend.embed_calls));
        budget.record_spend(spend.usd);
        if spend.unpriced {
            budget.record_spend(f64::NAN);
        }
        match outcome {
            Ok(JobOutcome::Done) => {
                queue.complete(job).await.map_err(|e| e.to_string())?;
                report.jobs_done += 1;
            }
            Ok(JobOutcome::Deferred) => {
                queue.defer(job).await.map_err(|e| e.to_string())?;
                report.stopped_at_budget = budget.exhausted();
                break;
            }
            Err(err) => {
                queue.release(job, 3).await.map_err(|e| e.to_string())?;
                report.jobs_failed += 1;
                eprintln!("memory: janitor job {} failed: {err}", job.id);
                if report.jobs_failed >= 3 {
                    break;
                }
            }
        }
        tokio::task::yield_now().await;
    }
    archive_batch(deps, ns, opts.apply).await?;
    if let Some(policy) = &deps.sweep {
        let now_ms = crate::parse_instant(&(deps.now)()).unwrap_or(f64::NAN);
        crate::maintain::run_sweeps(deps, policy, now_ms).await;
    }
    report.jobs_left = queue.count(ns).await.map_err(|e| e.to_string())?;
    report.llm_calls = budget.llm_calls;
    report.embedding_calls = budget.embedding_calls;
    report.spend_usd = budget.spend_usd;
    report.unpriced_calls = budget.unpriced_calls;
    let captured = super::handlers::current_actions();
    let actions: Vec<_> = captured.iter().map(|(a, _)| a.clone()).collect();
    let applied: Vec<_> = captured
        .iter()
        .filter(|(_, applied)| *applied)
        .map(|(a, _)| a.id.clone())
        .collect();
    let mut counts = [0u64; 5];
    for action in &actions {
        if let Some(i) = action.counter_index() {
            counts[i] += 1;
        }
    }
    let proposal = super::proposals::JanitorProposal {
        run_id: report.run_id.clone(),
        namespace: ns.to_owned(),
        at: (deps.now)(),
        mode: if opts.apply { "apply" } else { "propose" }.to_owned(),
        actions,
        applied,
    };
    super::proposals::write_proposal(deps.data_dir, &proposal)
        .await
        .map_err(|e| e.to_string())?;
    if opts.apply {
        crate::governance::write_manifest(
            deps.data_dir,
            &crate::governance::Manifest {
                run_id: report.run_id.clone(),
                namespace: ns.to_owned(),
                at: proposal.at.clone(),
                entries: super::handlers::current_manifest(),
                created_summaries: captured
                    .iter()
                    .filter(|(action, applied)| {
                        *applied && action.kind == "derivation" && action.older.is_some()
                    })
                    .filter_map(|(action, _)| action.memory_id.clone())
                    .filter(|id| id.starts_with("summary-"))
                    .collect(),
            },
        )
        .await?;
    }
    let entry = serde_json::json!({
        "at": (deps.now)(), "namespace": ns, "runId": report.run_id, "applied": opts.apply,
        "trigger": opts.trigger.as_deref().unwrap_or("manual"), "duplicates": counts[0],
        "contradictions": counts[1], "entityMerges": counts[2], "derivations": counts[3], "governanceActions": counts[4],
        "proposalPath":super::proposals::proposal_path_for(deps.data_dir,&report.run_id).to_string_lossy(),
        "jobsDone": report.jobs_done, "jobsFailed": report.jobs_failed, "jobsLeft": report.jobs_left,
        "llmCalls": report.llm_calls, "embeddingCalls": report.embedding_calls,
        "spendUsd": report.spend_usd, "unpricedCalls":report.unpriced_calls, "stoppedAtBudget": report.stopped_at_budget,
    });
    memory_store::ledger::append_line(
        &super::ledger::ledger_path_for(deps.data_dir),
        &format!("{entry}\n"),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(report)
}

async fn run_claimed<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    job: &memory_store::jobs::Job,
    budget: &mut SweepBudget,
    apply: bool,
) -> Result<JobOutcome, String> {
    let queue = job_queue_at(deps.data_dir);
    let work = super::handlers::run_job(deps, ns, job, budget, apply);
    tokio::pin!(work);
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
    tick.tick().await;
    loop {
        tokio::select! {
            outcome=&mut work => return outcome,
            _=tick.tick()=> {
                if !queue.renew(job,600_000).await.map_err(|e|e.to_string())? {
                    return Err("janitor job lease was lost".to_owned());
                }
            }
        }
    }
}

async fn archive_batch<S: StorageLike>(
    deps: &MaintainDeps<'_, S>,
    ns: &str,
    apply: bool,
) -> Result<(), String> {
    let days = deps.policy.archive_after_days;
    if !days.is_finite() || days <= 0.0 {
        return Ok(());
    }
    let now = (deps.now)();
    let Some(now_ms) = crate::parse_instant(&now) else {
        return Ok(());
    };
    let cutoff_ms = now_ms - days * 86_400_000.0;
    let Some(cutoff) = chrono::DateTime::from_timestamp_millis(cutoff_ms as i64) else {
        return Ok(());
    };
    let cutoff = cutoff.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let files = deps
        .storage
        .archive_candidates(ns, &cutoff, &now, &deps.policy.protected_categories, 128)
        .await
        .map_err(|e| e.to_string())?;
    for file in files {
        if crate::governance::is_protected(&file, &deps.policy) {
            continue;
        }
        let Some(id) = file.frontmatter.id() else {
            continue;
        };
        let change = super::proposals::governance_change(
            id,
            "archived",
            "decayed_unused",
            "past the archive-after-days policy",
            &|key| (key == id).then(|| file.clone()),
        );
        let job = memory_store::jobs::Job {
            id: format!(
                "archive-{}",
                crate::governance::hash_of(&format!("{ns}:{id}"))
            ),
            namespace: ns.to_owned(),
            kind: "archive".to_owned(),
            key: id.to_owned(),
            payload: String::new(),
            status: memory_store::jobs::JobStatus::Leased,
            lease_until: 0,
            lease: String::new(),
            attempts: 1,
            revision: crate::parse_instant(
                file.frontmatter
                    .get("updated")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(&now),
            )
            .unwrap_or(now_ms) as i64,
            created_at: now_ms as i64,
        };
        super::handlers::record_change(
            deps,
            ns,
            &job,
            super::handlers::version_targets(change, &[file]),
            apply,
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_stop_before_the_next_call() {
        let mut budget = SweepBudget::new(2, 1.0);
        assert!(budget.reserve_llm());
        assert!(budget.reserve_llm());
        assert!(!budget.reserve_llm());
        assert_eq!(budget.llm_calls, 2);
        let mut budget = SweepBudget::new(10, 0.5);
        budget.record_spend(0.5);
        assert!(!budget.reserve_llm());
    }

    #[test]
    fn unpriced_calls_stop_further_spending() {
        let mut budget = SweepBudget::new(10, 1.0);
        budget.record_spend(f64::NAN);
        assert!(!budget.reserve_llm());
    }
}
