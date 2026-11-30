use std::sync::Arc;

use crate::core::access::{
    Access, CatalogScopes, Grants, GraphName, Lifecycle, Permit, Scope, Scopes, Write,
};
use crate::core::compat::Env;
use crate::core::temporal::{LifecycleKind, lifecycle_of};
use crate::core::types::SupersessionCause;
use crate::store::postgres::PostgresStorage;
use crate::store::testing::{TempDir, temp_dir};

use super::*;
use crate::service::config::parse_config;
use crate::service::service::{Clock, ServiceDeps};

fn open_service(dir: &TempDir) -> MemoryService<PostgresStorage> {
    let raw = serde_json::json!({"data_dir": dir.path()});
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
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
    let svc = open_service(&dir);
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
    let svc = open_service(&dir);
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
    let svc = open_service(&dir);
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
async fn retraction_is_a_primitive_requiring_lifecycle_permit() {
    let dir = temp_dir("bfm-batch-retract-");
    let svc = open_service(&dir);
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

    // Retracting with Lifecycle permit succeeds and sets Retracted lifecycle.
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
async fn retracting_an_already_retracted_memory_is_a_replay() {
    let dir = temp_dir("bfm-batch-replay-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();
    let written = svc
        .mutate_batch(
            Some(write_permit(&access, &graph)),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(BatchWriteOp::new("fact one", "fact"))],
            },
        )
        .await
        .unwrap();
    let id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    let op = BatchRetractOp::new(&id, SupersessionCause::Correction);
    let first = svc
        .retract(lifecycle_permit(&access, &graph), &op)
        .await
        .unwrap();
    assert_eq!(
        first.results,
        vec![BatchOpResult::Retracted {
            id: id.clone(),
            replay: false
        }]
    );
    let again = svc
        .retract(lifecycle_permit(&access, &graph), &op)
        .await
        .unwrap();
    assert_eq!(
        again.results,
        vec![BatchOpResult::Retracted { id, replay: true }]
    );
}
