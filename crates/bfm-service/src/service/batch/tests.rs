use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bfm_core::access::{
    Access, CatalogScopes, Grants, GraphName, Lifecycle, Permit, Scope, Scopes, Write,
};
use bfm_core::compat::Env;
use bfm_core::temporal::{LifecycleKind, lifecycle_of};
use bfm_core::types::SupersessionCause;
use bfm_store::postgres::PostgresStorage;
use bfm_store::testing::{TempDir, temp_dir};

use super::*;
use crate::audit::read_audit_tail;
use crate::config::parse_config;
use crate::embeddings::{EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space};
use crate::http::TransportFuture;
use crate::persist::{
    ExtractedFact, PersistDeps, PersistRequest, VectorFuture, VectorIndex, persist_facts,
};
use crate::sanitize::never_store_rule;
use crate::service::{Clock, ServiceDeps};

struct CountingEmbeddings {
    calls: AtomicUsize,
}

impl CountingEmbeddings {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Embeddings for CountingEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        make_space("test-embed", 4.0, None).map_err(|e| EmbeddingError::malformed(e.to_string()))
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let vecs = texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect();
        Box::pin(async move { Ok(vecs) })
    }
}

struct EmptyVectors;

impl VectorIndex for EmptyVectors {
    fn search<'a>(
        &'a self,
        _vector: &'a [f64],
        _limit: usize,
    ) -> VectorFuture<'a, Vec<(String, f64)>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn upsert<'a>(&'a self, _entries: &'a [(String, String, Vec<f64>)]) -> VectorFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn open_service(
    dir: &TempDir,
    embeddings: Option<Arc<dyn Embeddings>>,
    never_store: Vec<NeverStoreRule>,
) -> MemoryService<PostgresStorage> {
    let raw = serde_json::json!({"data_dir": dir.path()});
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.embeddings = embeddings;
    deps.never_store = never_store;
    deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
    MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
}

fn write_permit<'a>(access: &'a Access, graph: &'a GraphName) -> Permit<'a, Write> {
    access.permit(graph).unwrap_or_else(|e| panic!("{e}"))
}

fn lifecycle_permit<'a>(access: &'a Access, graph: &'a GraphName) -> Permit<'a, Lifecycle> {
    access.permit(graph).unwrap_or_else(|e| panic!("{e}"))
}

fn fault_code(fault: &Fault) -> Option<ServiceCode> {
    match fault {
        Fault::Service(err) => Some(err.code),
        _ => None,
    }
}

#[tokio::test]
async fn batch_is_one_transaction_returns_revision_and_rolls_back_on_failure() {
    let dir = temp_dir("bfm-batch-tx-");
    let svc = open_service(&dir, None, Vec::new());
    let access = Access::full("tester");
    let graph = GraphName::default();

    let rev_before = svc.storage.memory_revision().await.unwrap();

    // Batch with op 1 = valid write, op 2 = retract non-existent id -> must roll back op 1.
    let failing = MutationBatchRequest {
        idempotency_key: Some("tx-fail-1".to_owned()),
        session_key: Some("sess-1".to_owned()),
        operations: vec![
            BatchMutation::Write(BatchWriteOp::new("should roll back", "fact")),
            BatchMutation::Retract(BatchRetractOp::new(
                "mem-000000000000000000000000",
                SupersessionCause::Correction,
            )),
        ],
    };
    let err = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &failing,
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::NotFound));

    // Op 1 was rolled back and revision did not advance.
    let all = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap();
    assert!(all.is_empty(), "rolled back write must not persist");
    assert_eq!(svc.storage.memory_revision().await.unwrap(), rev_before);

    // Now run a valid batch with two writes -> commits atomically and advances revision.
    // Also reuse the same idempotency_key from the rolled-back batch to prove failed tx
    // did not record the idempotency marker.
    let ok_batch = MutationBatchRequest {
        idempotency_key: Some("tx-fail-1".to_owned()),
        session_key: Some("sess-1".to_owned()),
        operations: vec![
            BatchMutation::Write(BatchWriteOp::new("first atomic fact", "fact")),
            BatchMutation::Write(BatchWriteOp::new("second atomic fact", "fact")),
        ],
    };
    let outcome = svc
        .mutate_batch(Some(write_permit(&access, &graph)), None, &ok_batch)
        .await
        .unwrap();
    assert!(!outcome.idempotent_replay);
    assert!(outcome.revision.is_some());
    assert_ne!(outcome.revision, rev_before);
    assert_eq!(outcome.results.len(), 2);

    let all = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    // Provenance stamped from Permit's Actor.
    assert_eq!(
        all[0]
            .frontmatter
            .get("actor")
            .and_then(|a| a.get("principal"))
            .and_then(Value::as_str),
        Some("tester")
    );
}

#[tokio::test]
async fn batch_conditions_if_absent_by_hash_supersede_by_key_and_idempotency_key() {
    let dir = temp_dir("bfm-batch-cond-");
    let svc = open_service(&dir, None, Vec::new());
    let access = Access::full("tester");
    let graph = GraphName::default();

    // 1. Seed a memory with a supersession key and test idempotency replay.
    let mut w1 = BatchWriteOp::new("Alice prefers tea", "preference");
    w1.entity_ref = Some("user:alice".to_owned());
    w1.structured_attributes = Some(vec![("beverage".to_owned(), "tea".to_owned())]);
    w1.valid_at = Some("2026-05-01T00:00:00.000Z".to_owned());

    let batch1 = MutationBatchRequest {
        idempotency_key: Some("idem-key-1".to_owned()),
        session_key: None,
        operations: vec![BatchMutation::Write(w1.clone())],
    };
    let out1 = svc
        .mutate_batch(Some(write_permit(&access, &graph)), None, &batch1)
        .await
        .unwrap();
    assert!(!out1.idempotent_replay);
    let id1 = match &out1.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    // Replaying with the same idempotency_key returns the cached outcome without writing.
    let replay = svc
        .mutate_batch(Some(write_permit(&access, &graph)), None, &batch1)
        .await
        .unwrap();
    assert!(replay.idempotent_replay);
    assert_eq!(replay.revision, out1.revision);
    assert_eq!(replay.results, out1.results);

    // 2. IfAbsentByHash deduplicates against existing content.
    let mut w_dup = BatchWriteOp::new("Alice prefers tea", "preference");
    w_dup.condition = WriteCondition::IfAbsentByHash;
    let out_dup = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(w_dup)],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        out_dup.results,
        vec![BatchOpResult::Deduplicated {
            kept_id: id1.clone()
        }]
    );

    // 3. SupersedeByKey closes the predecessor inside the batch.
    let mut w2 = BatchWriteOp::new("Alice now prefers coffee", "preference");
    w2.entity_ref = Some("user:alice".to_owned());
    w2.structured_attributes = Some(vec![("beverage".to_owned(), "tea".to_owned())]);
    w2.valid_at = Some("2026-06-01T00:00:00.000Z".to_owned());
    w2.condition = WriteCondition::SupersedeByKey {
        cause: Some(SupersessionCause::Direct),
    };

    let out2 = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(w2)],
            },
        )
        .await
        .unwrap();
    let id2 = match &out2.results[0] {
        BatchOpResult::Written { id, superseded_ids } => {
            assert_eq!(superseded_ids, &vec![id1.clone()]);
            id.clone()
        }
        other => panic!("expected Written, got {other:?}"),
    };
    let old = svc
        .storage
        .get_memory_by_id(&id1, Some("default"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old.frontmatter.superseded_by(), Some(id2.as_str()));
    assert_eq!(
        old.frontmatter.supersession_cause(),
        Some(SupersessionCause::Direct)
    );
}

#[tokio::test]
async fn batch_runs_deterministic_dedup_and_supersession_within_one_batch() {
    let dir = temp_dir("bfm-batch-intra-");
    let svc = open_service(&dir, None, Vec::new());
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut w1 = BatchWriteOp::new("Port is 8080", "fact");
    w1.entity_ref = Some("svc:api".to_owned());
    w1.structured_attributes = Some(vec![("port".to_owned(), "value".to_owned())]);
    w1.valid_at = Some("2026-05-01T00:00:00.000Z".to_owned());

    let w1_dup = BatchWriteOp::new("Port is 8080", "fact");

    let mut w2 = BatchWriteOp::new("Port is 9090", "fact");
    w2.entity_ref = Some("svc:api".to_owned());
    w2.structured_attributes = Some(vec![("port".to_owned(), "value".to_owned())]);
    w2.valid_at = Some("2026-06-01T00:00:00.000Z".to_owned());

    let out = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![
                    BatchMutation::Write(w1),
                    BatchMutation::Write(w1_dup),
                    BatchMutation::Write(w2),
                ],
            },
        )
        .await
        .unwrap();

    let id1 = match &out.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    assert_eq!(
        out.results[1],
        BatchOpResult::Deduplicated {
            kept_id: id1.clone()
        }
    );
    match &out.results[2] {
        BatchOpResult::Written { superseded_ids, .. } => {
            assert_eq!(superseded_ids, &vec![id1]);
        }
        other => panic!("expected Written with supersession, got {other:?}"),
    }
}

#[tokio::test]
async fn retraction_is_a_primitive_requiring_lifecycle_permit_and_recording_audit() {
    let dir = temp_dir("bfm-batch-retract-");
    let svc = open_service(&dir, None, Vec::new());
    let access = Access::full("retractor");
    let graph = GraphName::default();

    let write_out = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(BatchWriteOp::new(
                    "temporary claim",
                    "fact",
                ))],
            },
        )
        .await
        .unwrap();
    let target_id = match &write_out.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    // Retracting without Lifecycle permit fails with Forbidden.
    let mut retract_op = BatchRetractOp::new(&target_id, SupersessionCause::Correction);
    retract_op.reason = Some("claim was false".to_owned());
    let forbidden = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Retract(retract_op.clone())],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&forbidden), Some(ServiceCode::Forbidden));

    // Retracting with Lifecycle permit succeeds, sets Retracted lifecycle, and audits.
    let retract_out = svc
        .retract(lifecycle_permit(&access, &graph), &retract_op)
        .await
        .unwrap();
    assert_eq!(
        retract_out.results,
        vec![BatchOpResult::Retracted {
            id: target_id.clone(),
            replay: false
        }]
    );
    assert!(retract_out.revision.is_some());

    let stored = svc
        .storage
        .get_memory_by_id(&target_id, Some("default"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        lifecycle_of(&stored.frontmatter).map(|e| e.kind),
        Some(LifecycleKind::Retracted)
    );
    assert_eq!(
        stored
            .frontmatter
            .get("retractionReason")
            .and_then(Value::as_str),
        Some("claim was false")
    );
    assert_eq!(stored.frontmatter.superseded_by(), None);

    let audit = read_audit_tail(dir.path().to_str().unwrap(), 10)
        .await
        .unwrap();
    assert!(
        audit
            .iter()
            .any(|entry| entry.get("key").and_then(Value::as_str) == Some("memory.retract"))
    );

    // Write-only token cannot retract.
    let write_only = Access {
        actor: Actor {
            principal: "w".to_owned(),
            token: "t".to_owned(),
            on_behalf_of: None,
        },
        grants: Grants::new(Scopes::default().with(Scope::Write), Vec::new()),
        catalog: CatalogScopes::default(),
        delegate: false,
    };
    assert!(write_only.permit::<Lifecycle>(&graph).is_err());
}

#[tokio::test]
async fn credential_in_content_string_property_or_edge_is_refused_before_embedding() {
    let dir = temp_dir("bfm-batch-cred-");
    let emb = Arc::new(CountingEmbeddings::new());
    let rule = never_store_rule("project_codename_secret").unwrap();
    let svc = open_service(&dir, Some(emb.clone()), vec![rule]);
    let access = Access::full("tester");
    let graph = GraphName::default();

    // 1. Credential in content -> refused, 0 embedding calls.
    let err = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(BatchWriteOp::new(
                    "key is sk-abcdefghij0123456789xy",
                    "fact",
                ))],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
    assert_eq!(emb.call_count(), 0);

    // 2. Credential in structuredAttributes -> refused, 0 embedding calls.
    let mut attr_cred = BatchWriteOp::new("clean content", "fact");
    attr_cred.structured_attributes = Some(vec![(
        "token".to_owned(),
        "sk-ant-abcdefghij0123456789xy".to_owned(),
    )]);
    let err = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(attr_cred)],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
    assert_eq!(emb.call_count(), 0);

    // 3. Never-store rule in edge/relation property -> refused, 0 embedding calls.
    let mut rel_rule = BatchWriteOp::new("clean content", "fact");
    rel_rule.relations = vec![("related".to_owned(), "project_codename_secret".to_owned())];
    let err = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(rel_rule)],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
    assert_eq!(emb.call_count(), 0);

    // 4. persist_facts with CountingEmbeddings + EmptyVectors also refuses property credentials
    // before calling embed().
    let policy = svc.ingest_policy().unwrap();
    let now = || svc.now();
    let vectors = EmptyVectors;
    let mut fact = ExtractedFact {
        content: "clean content".to_owned(),
        category: "fact".to_owned(),
        subject: None,
        confidence: None,
        entity_ref: None,
        structured_attributes: Some(vec![(
            "secret".to_owned(),
            "AKIAIOSFODNN7EXAMPLE".to_owned(),
        )]),
        tags: None,
        when: None,
        valid_at: None,
        quote: None,
        relations: Vec::new(),
        links: Vec::new(),
    };
    let outcome = persist_facts(
        &PersistDeps {
            vocab: &policy.vocab,
            judge_fragment: None,
            storage: &*svc.storage,
            vectors: Some(&vectors),
            embeddings: Some(emb.as_ref()),
            never_store: policy.never_store.clone(),
            semantic_dedup_threshold: policy.semantic_dedup_threshold,
            importance_threshold: None,
            judge: None,
            now: &now,
        },
        &PersistRequest {
            facts: vec![fact.clone()],
            namespace: "default".to_owned(),
            namespaces: vec!["default".to_owned()],
            session_key: "s".to_owned(),
            source: "write".to_owned(),
            ..PersistRequest::default()
        },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(outcome.rejected.len(), 1);
    assert_eq!(outcome.rejected[0].reason, "credential");
    assert_eq!(emb.call_count(), 0);

    // Edge properties helper also refuses credentials.
    let mut props = Map::new();
    props.insert(
        "secret".to_owned(),
        Value::String("postgres://user:hunter2@host/db".to_owned()),
    );
    assert!(screen_edge_for_batch("related", &props, &policy.never_store).is_err());
    fact.structured_attributes = None;
    let _ = fact;
}

#[tokio::test]
async fn correction_ledger_replay_and_burst_guards_hold_for_batch_callers() {
    let dir = temp_dir("bfm-batch-burst-");
    let svc = open_service(&dir, None, Vec::new());
    let access = Access::full("tester");
    let graph = GraphName::default();

    // Write 11 memories in one batch.
    let writes: Vec<BatchMutation> = (0..11)
        .map(|i| BatchMutation::Write(BatchWriteOp::new(&format!("fact number {i}"), "fact")))
        .collect();
    let written = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: Some("sess-burst".to_owned()),
                operations: writes,
            },
        )
        .await
        .unwrap();
    let ids: Vec<String> = written
        .results
        .into_iter()
        .map(|r| match r {
            BatchOpResult::Written { id, .. } => id,
            other => panic!("expected Written, got {other:?}"),
        })
        .collect();

    // Retract 10 of them (up to CORRECTION_BURST_LIMIT) -> succeeds.
    let ten_retracts: Vec<BatchMutation> = ids[..10]
        .iter()
        .map(|id| BatchMutation::Retract(BatchRetractOp::new(id, SupersessionCause::Correction)))
        .collect();
    let out_10 = svc
        .mutate_batch(
            None,
            Some(lifecycle_permit(&access, &graph)),
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: Some("sess-burst".to_owned()),
                operations: ten_retracts,
            },
        )
        .await
        .unwrap();
    assert_eq!(out_10.results.len(), 10);

    // Replaying the first retraction is guarded as a replay (does not hit burst limit).
    let replay = svc
        .retract(
            lifecycle_permit(&access, &graph),
            &BatchRetractOp {
                target_id: ids[0].clone(),
                cause: SupersessionCause::Correction,
                reason: None,
                session_key: Some("sess-burst".to_owned()),
                trigger: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        replay.results,
        vec![BatchOpResult::Retracted {
            id: ids[0].clone(),
            replay: true
        }]
    );

    // Retracting the 11th memory exceeds CORRECTION_BURST_LIMIT and fails with RateLimited.
    let burst_err = svc
        .retract(
            lifecycle_permit(&access, &graph),
            &BatchRetractOp::new(&ids[10], SupersessionCause::Correction),
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&burst_err), Some(ServiceCode::RateLimited));

    // And the 11th memory remains current because the batch rolled back.
    let mem10 = svc
        .storage
        .get_memory_by_id(&ids[10], Some("default"))
        .await
        .unwrap()
        .unwrap();
    assert!(is_current(&mem10.frontmatter, 1_780_272_000_000.0));
}
