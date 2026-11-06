use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use memory_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::jobs::JobStatus;
use memory_store::port::{StorageFactory, StorageLike};

use super::*;
use crate::embeddings::{EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings};
use crate::governance::RetentionPolicy;
use crate::llm::{
    CompletionResult, LlmError, LlmOptions, Transport, TransportFuture, TransportRequest,
    create_llm_client,
};
use crate::maintain::JanitorPolicy;

struct Judge {
    calls: AtomicUsize,
    verdict: &'static str,
}

impl Transport for Judge {
    fn complete<'a>(
        &'a self,
        req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let content = if req.messages[0].content == SUMMARY_SYSTEM {
            serde_json::json!({"content": "Memory keeps durable project memories."}).to_string()
        } else {
            let pair: serde_json::Value = serde_json::from_str(&req.messages[1].content)
                .unwrap_or_else(|err| panic!("{err}"));
            let names = [
                pair["left"]["name"].as_str().unwrap_or(""),
                pair["right"]["name"].as_str().unwrap_or(""),
            ];
            let canonical = if names.contains(&"memory") {
                "memory"
            } else {
                names[0]
            };
            serde_json::json!({"verdict":self.verdict,"reason":"fixture evidence","canonical":canonical}).to_string()
        };
        Box::pin(async move {
            Ok(CompletionResult {
                content,
                usage: None,
            })
        })
    }
}

struct NameEmbeddings(AtomicUsize);

impl Embeddings for NameEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Ok(EmbeddingSpace {
            id: "entity-fixture:2".to_owned(),
            model: "entity-fixture".to_owned(),
            dimensions: 2,
            revision: None,
        })
    }
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect()) })
    }
}

fn job(name: &str) -> Job {
    Job {
        id: format!("job-{}", compute_hash(name)),
        namespace: "team".to_owned(),
        kind: "entity".to_owned(),
        key: name.to_owned(),
        payload: "{}".to_owned(),
        status: JobStatus::Leased,
        lease_until: i64::MAX,
        lease: "fixture".to_owned(),
        attempts: 1,
        revision: 1,
        created_at: 0,
    }
}

async fn seed<S: StorageLike>(storage: &S, name: &str, start: usize, count: usize) {
    for idx in start..start + count {
        let mut fm = MemoryFrontmatter::new(
            format!("{name}-{idx}"),
            MemoryCategory::Fact,
            "2026-06-15T03:00:00.000Z",
            "2026-06-15T03:00:00.000Z",
            "fixture",
            "team",
        );
        fm.set("entityRef", JsonValue::String(name.to_owned()));
        storage
            .write_memory(MemoryWrite {
                frontmatter: fm,
                content: format!("{name} observation {idx}"),
            })
            .await
            .unwrap_or_else(|err| panic!("{err}"));
    }
}

fn policy(merge: bool, derive: bool) -> JanitorPolicy {
    JanitorPolicy {
        merge_entities: merge,
        derive_conclusions: derive,
        ..JanitorPolicy::default()
    }
}

fn client(judge: Arc<Judge>) -> crate::llm::LlmClient {
    create_llm_client(LlmOptions {
        transport: judge,
        max_in_flight: 1,
        max_queue: 2,
        models: Box::new(|| ("fixture".to_owned(), "fixture".to_owned())),
    })
}

#[test]
fn canonical_names_are_idempotent_and_keep_short_identifiers_distinct() {
    let name = canonical(" Project_Foo / ");
    assert_eq!(name, "project-foo");
    assert_eq!(canonical(&name), name);
    assert_ne!(canonical("track-a"), canonical("track-b"));
    assert!(overlap("track-a", "track-e") < 0.8);
}

#[tokio::test]
async fn semantic_candidates_resolve_renames_without_hand_aliases() {
    let dir = crate::test_support::temp_dir("nm-entity-renames-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    for name in ["mnemesh", "nanoremnic", "memory"] {
        seed(&storage, name, 0, 1).await;
    }
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "same",
    });
    let client = client(Arc::clone(&judge));
    let emb = NameEmbeddings(AtomicUsize::new(0));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        embeddings: Some(&emb),
        semantic_dedup_threshold: 0.92,
        janitor_policy: policy(true, false),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    for name in ["mnemesh", "nanoremnic", "memory"] {
        assert_eq!(
            run_entity(&deps, "team", &job(name), &mut budget, true)
                .await
                .unwrap_or_else(|err| panic!("{err}")),
            JobOutcome::Done
        );
    }
    let aliases = read_alias_table(dir.path(), "team")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(aliases.resolve("mnemesh"), "memory");
    assert_eq!(aliases.resolve("nanoremnic"), "memory");
    assert_eq!(judge.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn distinct_pairs_stay_distinct_and_are_not_judged_twice() {
    let dir = crate::test_support::temp_dir("nm-entity-distinct-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    for name in ["track-a", "track-b", "track-e"] {
        seed(&storage, name, 0, 1).await;
    }
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "distinct",
    });
    let client = client(Arc::clone(&judge));
    let emb = NameEmbeddings(AtomicUsize::new(0));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        embeddings: Some(&emb),
        semantic_dedup_threshold: 0.92,
        janitor_policy: policy(true, false),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    for _ in 0..2 {
        for name in ["track-a", "track-b", "track-e"] {
            run_entity(&deps, "team", &job(name), &mut budget, true)
                .await
                .unwrap_or_else(|err| panic!("{err}"));
        }
    }
    let aliases = read_alias_table(dir.path(), "team")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    for name in ["track-a", "track-b", "track-e"] {
        assert_eq!(aliases.resolve(name), name);
    }
    assert_eq!(judge.calls.load(Ordering::SeqCst), 3);
    assert_eq!(emb.0.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn summaries_refresh_after_changes_and_preserve_the_prior_summary() {
    let dir = crate::test_support::temp_dir("nm-entity-summary-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    seed(&storage, "memory", 0, 10).await;
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "same",
    });
    let client = client(Arc::clone(&judge));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        janitor_policy: policy(false, true),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    run_entity(&deps, "team", &job("memory"), &mut budget, true)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    run_entity(&deps, "team", &job("memory"), &mut budget, true)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(judge.calls.load(Ordering::SeqCst), 1);
    seed(&storage, "memory", 10, 10).await;
    let refreshed = super::super::sweeper::run_sweep(
        &deps,
        "team",
        &crate::maintain::MaintainOptions {
            apply: true,
            trigger: Some("schedule".to_owned()),
        },
        SweepBudget::new(20, 1.0),
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(judge.calls.load(Ordering::SeqCst), 2);
    let files = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let summaries = files
        .iter()
        .filter(|file| is_derived(&file.frontmatter))
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 2);
    assert_eq!(
        summaries
            .iter()
            .filter(|file| is_current(
                &file.frontmatter,
                crate::parse_instant(&now()).unwrap_or_default()
            ))
            .count(),
        1
    );
    assert_eq!(
        files
            .iter()
            .filter(|file| !is_derived(&file.frontmatter))
            .count(),
        20
    );
    assert!(
        summaries
            .iter()
            .any(|file| file.frontmatter.get("supersededBy").is_some())
    );
    seed(&storage, "memory", 20, 10).await;
    let latest = super::super::sweeper::run_sweep(
        &deps,
        "team",
        &crate::maintain::MaintainOptions {
            apply: true,
            trigger: Some("schedule".to_owned()),
        },
        SweepBudget::new(20, 1.0),
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let before_restore: SummaryState = read_json(
        &root(dir.path(), "team").join(format!("summary-{}.json", compute_hash("memory"))),
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    crate::governance::restore_run(
        &crate::governance::GovernanceDeps {
            storage: &storage,
            data_dir: dir.path(),
            policy: deps.policy.clone(),
            now: &now,
        },
        &refreshed.run_id,
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let restored = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(restored.iter().any(
        |file| file.frontmatter.id() == before_restore.current.as_deref()
            && is_current(
                &file.frontmatter,
                crate::parse_instant(&now()).unwrap_or_default()
            )
    ));
    crate::governance::restore_run(
        &crate::governance::GovernanceDeps {
            storage: &storage,
            data_dir: dir.path(),
            policy: deps.policy.clone(),
            now: &now,
        },
        &latest.run_id,
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let restored = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        restored
            .iter()
            .filter(|file| is_derived(&file.frontmatter)
                && is_current(
                    &file.frontmatter,
                    crate::parse_instant(&now()).unwrap_or_default()
                ))
            .count(),
        1
    );
}

#[tokio::test]
async fn an_unsure_match_is_only_proposed_even_in_apply_mode() {
    let dir = crate::test_support::temp_dir("nm-entity-unsure-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    for name in ["track-a", "track-b"] {
        seed(&storage, name, 0, 1).await;
    }
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "unsure",
    });
    let client = client(Arc::clone(&judge));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        janitor_policy: policy(true, false),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    for name in ["track-a", "track-b", "track-b"] {
        run_entity(&deps, "team", &job(name), &mut budget, true)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
    }
    let aliases = read_alias_table(dir.path(), "team")
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(aliases.entries().is_empty());
    assert_eq!(judge.calls.load(Ordering::SeqCst), 1);
    let proposals = memory_store::registry::list_state_files(
        &dir.path().join("state").join("janitor-proposals"),
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(proposals.len(), 1);
}

#[tokio::test]
async fn merging_entities_retires_both_previous_summary_lineages() {
    let dir = crate::test_support::temp_dir("nm-entity-lineage-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    for name in ["mnemesh", "memory"] {
        seed(&storage, name, 0, 10).await;
    }
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "same",
    });
    let client = client(Arc::clone(&judge));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        janitor_policy: policy(false, true),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    for name in ["mnemesh", "memory"] {
        run_entity(&deps, "team", &job(name), &mut budget, true)
            .await
            .unwrap_or_else(|err| panic!("{err}"));
    }
    append_alias_entries(
        dir.path(),
        "team",
        &[AliasEntry {
            from: "mnemesh".to_owned(),
            to: "memory".to_owned(),
            verdict: Verdict::Same,
            at: now(),
            reason: None,
        }],
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let merged = super::super::sweeper::run_sweep(
        &deps,
        "team",
        &crate::maintain::MaintainOptions {
            apply: true,
            trigger: Some("schedule".to_owned()),
        },
        SweepBudget::new(20, 1.0),
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let files = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let summaries = files
        .iter()
        .filter(|file| is_derived(&file.frontmatter))
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 3);
    assert_eq!(
        summaries
            .iter()
            .filter(|file| is_current(
                &file.frontmatter,
                crate::parse_instant(&now()).unwrap_or_default()
            ))
            .count(),
        1
    );
    assert_eq!(judge.calls.load(Ordering::SeqCst), 3);
    crate::governance::restore_run(
        &crate::governance::GovernanceDeps {
            storage: &storage,
            data_dir: dir.path(),
            policy: deps.policy.clone(),
            now: &now,
        },
        &merged.run_id,
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    let restored = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        restored
            .iter()
            .filter(|file| is_derived(&file.frontmatter)
                && is_current(
                    &file.frontmatter,
                    crate::parse_instant(&now()).unwrap_or_default()
                ))
            .count(),
        1
    );
    let mut patch = memory_store::port::MemoryPatch::new();
    patch.set("status", "forgotten");
    for name in ["memory", "mnemesh"] {
        for idx in 0..10 {
            storage
                .update_memory(&format!("{name}-{idx}"), &patch, &[])
                .await
                .unwrap_or_else(|err| panic!("{err}"));
        }
    }
    run_entity(&deps, "team", &job("memory"), &mut budget, true)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let files = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        files
            .iter()
            .filter(|file| is_derived(&file.frontmatter)
                && is_current(
                    &file.frontmatter,
                    crate::parse_instant(&now()).unwrap_or_default()
                ))
            .count(),
        0
    );
    assert_eq!(judge.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn an_approved_summary_proposal_becomes_the_next_refresh_predecessor() {
    let dir = crate::test_support::temp_dir("nm-entity-summary-approval-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    seed(&storage, "memory", 0, 10).await;
    let judge = Arc::new(Judge {
        calls: AtomicUsize::new(0),
        verdict: "same",
    });
    let client = client(Arc::clone(&judge));
    let now = || "2026-06-16T03:00:00.000Z".to_owned();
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
        janitor_policy: policy(false, true),
    };
    let mut budget = SweepBudget::new(20, 1.0);
    run_entity(&deps, "team", &job("memory"), &mut budget, false)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let proposal_root = dir.path().join("state").join("janitor-proposals");
    let name = memory_store::registry::list_state_files(&proposal_root)
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .pop()
        .unwrap_or_else(|| panic!("proposal missing"));
    let raw = read_state(&proposal_root.join(name))
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .unwrap_or_else(|| panic!("proposal missing"));
    let proposal: super::super::proposals::JanitorProposal =
        serde_json::from_str(&raw).unwrap_or_else(|err| panic!("{err}"));
    super::super::admin::apply_proposal(
        &crate::governance::ApplyDeps {
            storage: &storage,
            data_dir: dir.path(),
            now: &now,
        },
        &proposal,
        &proposal.actions,
    )
    .await
    .unwrap_or_else(|err| panic!("{err}"));
    run_entity(&deps, "team", &job("memory"), &mut budget, true)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(judge.calls.load(Ordering::SeqCst), 1);
    seed(&storage, "memory", 10, 10).await;
    run_entity(&deps, "team", &job("memory"), &mut budget, true)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let files = storage
        .read_all_memories(Some("team"))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let summaries = files
        .iter()
        .filter(|file| is_derived(&file.frontmatter))
        .collect::<Vec<_>>();
    assert_eq!(summaries.len(), 2);
    assert_eq!(
        summaries
            .iter()
            .filter(|file| is_current(
                &file.frontmatter,
                crate::parse_instant(&now()).unwrap_or_default()
            ))
            .count(),
        1
    );
    assert_eq!(judge.calls.load(Ordering::SeqCst), 2);
}
