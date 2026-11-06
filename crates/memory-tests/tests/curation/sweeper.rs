use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_service::governance::RetentionPolicy;
use memory_service::janitor::sweeper::{SweepBudget, run_sweep};
use memory_service::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use memory_service::maintain::{JanitorPolicy, MaintainDeps, MaintainOptions};
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::jobs::NewJob;
use memory_store::port::{StorageFactory as _, StorageLike as _};
use memory_store::registry::job_queue_at;

struct NoCalls(AtomicUsize);

impl Transport for NoCalls {
    fn complete<'a>(
        &'a self,
        _: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { panic!("empty maintenance must not call a model") })
    }
}

#[tokio::test]
async fn unchanged_runs_make_no_model_calls_and_unknown_jobs_stay_queued() {
    let dir = memory_tests::temp_dir("memory-sweep-empty-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    let calls = Arc::new(NoCalls(AtomicUsize::new(0)));
    let client = create_llm_client(LlmOptions {
        transport: calls.clone(),
        max_in_flight: 1,
        max_queue: 2,
        models: Box::new(|| ("fixture".to_owned(), "fixture".to_owned())),
    });
    let now = || "2026-10-23T00:00:00.000Z".to_owned();
    let deps = MaintainDeps {
        storage: &storage,
        data_dir: dir.path(),
        policy: RetentionPolicy {
            archive_after_days: 90.0,
            protected_categories: Vec::new(),
        },
        now: &now,
        never_store: Vec::new(),
        sweep: None,
        client: &client,
        embeddings: None,
        semantic_dedup_threshold: 0.92,
        janitor_policy: JanitorPolicy::default(),
    };
    let opts = MaintainOptions {
        apply: true,
        trigger: Some("schedule".to_owned()),
    };
    for _ in 0..2 {
        let report = run_sweep(&deps, "team", &opts, SweepBudget::new(25, 1.0))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(report.jobs_done, 0);
        assert_eq!(report.llm_calls, 0);
        assert_eq!(report.embedding_calls, 0);
    }
    let queue = job_queue_at(dir.path());
    queue
        .enqueue(&[NewJob {
            namespace: "team".to_owned(),
            kind: "future-kind".to_owned(),
            key: "x".to_owned(),
            payload: "{}".to_owned(),
        }])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let report = run_sweep(&deps, "team", &opts, SweepBudget::new(25, 1.0))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report.jobs_left, 1);
    assert_eq!(report.jobs_done, 0);
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
    let entries = memory_service::janitor::ledger::read_ledger(dir.path(), 10, Some("team"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(entries.len(), 3);
}

#[tokio::test]
async fn archive_candidates_skip_protected_categories_and_recent_accesses() {
    let dir = memory_tests::temp_dir("memory-sweep-archive-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    for (id, category, last) in [
        ("old", MemoryCategory::Fact, None),
        ("decision", MemoryCategory::Decision, None),
        (
            "recent",
            MemoryCategory::Fact,
            Some("2026-10-22T00:00:00.000Z"),
        ),
    ] {
        let mut fm = MemoryFrontmatter::new(
            id,
            category,
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:00:00.000Z",
            "fixture",
            "team",
        );
        if let Some(last) = last {
            fm.set("lastAccessed", JsonValue::String(last.to_owned()));
        }
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: id.to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let protected = vec!["decision".to_owned()];
    let candidates = storage
        .archive_candidates(
            "team",
            "2026-07-01T00:00:00.000Z",
            "2026-10-23T00:00:00.000Z",
            &protected,
            128,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].frontmatter.id(), Some("old"));
}
