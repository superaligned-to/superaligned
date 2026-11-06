use std::path::Path;
use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_service::admin::eff::Eff;
use memory_service::config::Config;
use memory_service::costs::to_json_value;
use memory_service::embeddings::Embeddings;
use memory_service::fault::Fault;
use memory_service::governance::{GovernanceDeps, RetentionPolicy, restore_run};
use memory_service::janitor::sweeper::{SweepBudget, run_sweep};
use memory_service::llm::{LlmClient, TransportFuture};
use memory_service::maintain::{JanitorPolicy, MaintainDeps, MaintainOptions, MaintenanceSweep};
use memory_service::sanitize::NeverStoreRule;
use memory_service::service::{MaintenanceRunner, never_store_rules};
use memory_service::settings::{StoreEntries, read_store_async};
use memory_store::port::StorageLike;

use crate::boot::Edition;

pub struct Maint<S: StorageLike + 'static, E: Edition> {
    pub storage: Arc<S>,
    pub cfg: Config,
    pub client: Arc<LlmClient>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub never_store: Vec<NeverStoreRule>,
    pub edition: Arc<E>,
}

fn now() -> String {
    memory_service::costs::now_iso()
}

pub fn retention_of(entries: &StoreEntries) -> RetentionPolicy {
    let e = Eff(entries);
    RetentionPolicy {
        archive_after_days: e.num("retentionArchiveDays"),
        protected_categories: e
            .list("retentionProtectedCategories")
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    }
}

pub(crate) fn configured_namespaces(e: &Eff<'_>) -> Vec<String> {
    let mut namespaces: Vec<String> = e
        .list("namespaces")
        .iter()
        .filter_map(|namespace| namespace.get("name").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect();
    if let Some(default) = e.str("defaultNamespace")
        && !namespaces.iter().any(|namespace| namespace == default)
    {
        namespaces.push(default.to_owned());
    }
    namespaces.sort_unstable();
    namespaces.dedup();
    namespaces
}
pub fn sweep_of(entries: &StoreEntries, namespaces: Vec<String>) -> MaintenanceSweep {
    let e = Eff(entries);
    MaintenanceSweep {
        journal_retention_days: e.num("journalRetentionDays"),
        journal_max_age_days: e.num("journalMaxAgeDays"),
        recall_journal_retention_days: e
            .get("recallJournalRetentionDays")
            .and_then(JsonValue::as_f64),
        namespaces,
    }
}

impl<S: StorageLike + 'static, E: Edition> Maint<S, E> {
    async fn effective(&self) -> Result<StoreEntries, Fault> {
        let store = read_store_async(&self.cfg.data_dir)
            .await
            .map_err(|e| Fault::internal(e.text().to_owned()))?;
        Ok(self.edition.resolve_settings(&self.cfg, &store))
    }
}

impl<S: StorageLike + 'static, E: Edition> MaintenanceRunner for Maint<S, E> {
    fn run<'a>(
        &'a self,
        namespace: &'a str,
        apply: bool,
        trigger: &'a str,
    ) -> TransportFuture<'a, Result<JsonValue, Fault>> {
        Box::pin(async move {
            let entries = self.effective().await?;
            let e = Eff(&entries);
            if e.str("janitorMode") == Some("off") {
                return Err(Fault::bad_request(
                    "janitor is off; choose auto or propose before running maintenance",
                ));
            }
            let apply = apply && e.str("janitorMode") != Some("propose");
            let now_fn = now;
            let deps = MaintainDeps {
                storage: &*self.storage,
                data_dir: Path::new(&self.cfg.data_dir),
                policy: retention_of(&entries),
                now: &now_fn,
                never_store: never_store_rules(&self.never_store, e.get("neverStorePatterns"))
                    .map_err(Fault::internal)?,
                sweep: Some(sweep_of(
                    &entries,
                    self.edition.maintained_namespaces(&entries),
                )),
                client: &self.client,
                embeddings: self.embeddings.as_deref(),
                semantic_dedup_threshold: e.num("semanticDedupThreshold"),
                janitor_policy: JanitorPolicy::default(),
            };
            let report = run_sweep(
                &deps,
                namespace,
                &MaintainOptions {
                    apply,
                    trigger: Some(trigger.to_owned()),
                },
                SweepBudget::from_json(e.get("janitorBudget")),
            )
            .await
            .map_err(Fault::internal)?;
            Ok(to_json_value(&report))
        })
    }

    fn restore<'a>(&'a self, run_id: &'a str) -> TransportFuture<'a, Result<JsonValue, Fault>> {
        Box::pin(async move {
            let entries = self.effective().await?;
            let now_fn = now;
            let deps = GovernanceDeps {
                storage: &*self.storage,
                data_dir: Path::new(&self.cfg.data_dir),
                policy: retention_of(&entries),
                now: &now_fn,
            };
            let out = restore_run(&deps, run_id).await.map_err(Fault::internal)?;
            let mut v = vec![("runId".to_owned(), JsonValue::String(out.run_id))];
            if let Some(ns) = out.namespace {
                v.push(("namespace".to_owned(), JsonValue::String(ns)));
            }
            v.push((
                "restored".to_owned(),
                JsonValue::Number(f64::from(out.restored)),
            ));
            v.push((
                "alreadyCurrent".to_owned(),
                JsonValue::Number(f64::from(out.already_current)),
            ));
            Ok(JsonValue::Object(v))
        })
    }
}
