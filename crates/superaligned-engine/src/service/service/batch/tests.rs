use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::core::access::{
    Access, CatalogScopes, Grants, GraphName, Lifecycle, Permit, Scope, Scopes, Write,
};
use crate::core::compat::Env;
use crate::core::temporal::{LifecycleKind, lifecycle_of};
use crate::core::types::{MemoryOrigin, MemoryWrite, SupersessionCause};
use crate::store::postgres::PostgresStorage;
use crate::store::testing::{TempDir, temp_dir};

use super::*;
use crate::service::config::parse_config;
use crate::service::service::{Clock, ServiceDeps};

fn open_service(dir: &TempDir) -> MemoryService<PostgresStorage> {
    let raw = serde_json::json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
    MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
}

fn kept(id: &str) -> BatchOpResult {
    BatchOpResult::Deduplicated {
        kept_id: id.to_owned(),
        superseded_ids: Vec::new(),
    }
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
    let dir = temp_dir("superaligned-batch-tx-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let rev_before = svc.storage.memory_revision().await.unwrap();

    let failing = ApplyRequest {
        idempotency_key: Some("tx-fail-1".to_owned()),
        session_key: Some("sess-1".to_owned()),
        agent: None,
        operations: vec![
            BatchOp::Write(BatchWriteOp::new("should roll back", "fact")),
            BatchOp::Retract(BatchRetractOp::new(
                "mem-000000000000000000000000",
                SupersessionCause::Correction,
            )),
        ],
    };
    let err = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &failing,
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::NotFound));

    let all = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap();
    assert!(all.is_empty(), "rolled back write must not persist");
    assert_eq!(svc.storage.memory_revision().await.unwrap(), rev_before);

    let ok_batch = ApplyRequest {
        idempotency_key: Some("tx-fail-1".to_owned()),
        session_key: Some("sess-1".to_owned()),
        agent: None,
        operations: vec![
            BatchOp::Write(BatchWriteOp::new("first atomic fact", "fact")),
            BatchOp::Write(BatchWriteOp::new("second atomic fact", "fact")),
        ],
    };
    let outcome = svc
        .apply_batch(Some(write_permit(&access, &graph)), None, &ok_batch)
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
    let dir = temp_dir("superaligned-batch-cond-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut w1 = BatchWriteOp::new("Alice prefers tea", "preference");
    w1.entity_ref = Some("user:alice".to_owned());
    w1.structured_attributes = Some(vec![("beverage".to_owned(), "tea".to_owned())]);
    w1.valid_at = Some("2026-05-01T00:00:00.000Z".to_owned());

    let batch1 = ApplyRequest {
        idempotency_key: Some("idem-key-1".to_owned()),
        session_key: None,
        agent: None,
        operations: vec![BatchOp::Write(w1.clone())],
    };
    let out1 = svc
        .apply_batch(Some(write_permit(&access, &graph)), None, &batch1)
        .await
        .unwrap();
    assert!(!out1.idempotent_replay);
    let id1 = match &out1.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let replay = svc
        .apply_batch(Some(write_permit(&access, &graph)), None, &batch1)
        .await
        .unwrap();
    assert!(replay.idempotent_replay);
    assert_eq!(replay.revision, out1.revision);
    assert_eq!(replay.results, out1.results);

    let hashed_after_unhashed = svc
        .apply_request(
            Some(write_permit(&access, &graph)),
            None,
            &batch1,
            Some("body-a"),
        )
        .await
        .unwrap();
    assert!(
        hashed_after_unhashed.idempotent_replay,
        "a key stored before hashes were kept still replays"
    );

    let mut w_dup = BatchWriteOp::new("Alice prefers tea", "preference");
    w_dup.condition = WriteCondition::IfAbsentByHash;
    let out_dup = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(w_dup)],
            },
        )
        .await
        .unwrap();
    assert_eq!(out_dup.results, vec![kept(&id1)]);

    let mut w2 = BatchWriteOp::new("Alice now prefers coffee", "preference");
    w2.entity_ref = Some("user:alice".to_owned());
    w2.structured_attributes = Some(vec![("beverage".to_owned(), "coffee".to_owned())]);
    w2.valid_at = Some("2026-06-01T00:00:00.000Z".to_owned());
    w2.condition = WriteCondition::SupersedeByKey {
        cause: Some(SupersessionCause::Direct),
    };

    let out2 = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(w2)],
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
    let dir = temp_dir("superaligned-batch-intra-");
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
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![
                    BatchOp::Write(w1),
                    BatchOp::Write(w1_dup),
                    BatchOp::Write(w2),
                ],
            },
        )
        .await
        .unwrap();

    let id1 = match &out.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    assert_eq!(out.results[1], kept(&id1));
    match &out.results[2] {
        BatchOpResult::Written { superseded_ids, .. } => {
            assert_eq!(superseded_ids, &vec![id1]);
        }
        other => panic!("expected Written with supersession, got {other:?}"),
    }
}

fn owner(project: &str, name: &str) -> BatchWriteOp {
    let mut op = BatchWriteOp::new(&format!("{name} owns {project}"), "fact");
    op.entity_ref = Some(format!("project:{project}"));
    op.structured_attributes = Some(vec![("owner".to_owned(), name.to_owned())]);
    op.condition = WriteCondition::SupersedeByKey { cause: None };
    op
}

#[tokio::test]
async fn a_batch_without_dates_acts_like_one_write_after_another_at_any_speed() {
    for step_ms in [0, 7] {
        let dir = temp_dir("superaligned-batch-undated-");
        let mut svc = open_service(&dir);
        svc.clock = Clock::moving(1_780_272_000_000.0, step_ms);
        let mut absent = BatchWriteOp::new("deploys run on friday", "fact");
        absent.condition = WriteCondition::IfAbsentByHash;
        let mut wrong = BatchWriteOp::new("the queue is empty", "fact");
        wrong.ref_id = Some("wrong".to_owned());
        let outcome = apply_ops(
            &svc,
            vec![
                BatchOp::Write(owner("atlas", "ana")),
                BatchOp::Write(owner("atlas", "bo")),
                BatchOp::Write(BatchWriteOp::new("deploys run on friday", "fact")),
                BatchOp::Write(BatchWriteOp::new("deploys run on friday", "fact")),
                BatchOp::Write(absent),
                BatchOp::Write(owner("comet", "ana")),
                BatchOp::Write(owner("comet", "bo")),
                BatchOp::Write(wrong),
                BatchOp::Retract(BatchRetractOp::new(
                    "$wrong".to_owned(),
                    SupersessionCause::Correction,
                )),
            ],
        )
        .await;
        let ids: Vec<&str> = outcome
            .results
            .iter()
            .map(|res| match res {
                BatchOpResult::Written { id, .. }
                | BatchOpResult::Retracted { id, .. }
                | BatchOpResult::Deduplicated { kept_id: id, .. } => id.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        let written = |i: usize, superseded: &[usize]| BatchOpResult::Written {
            id: ids[i].to_owned(),
            superseded_ids: superseded.iter().map(|i| ids[*i].to_owned()).collect(),
        };
        let kept = || kept(ids[2]);
        assert_eq!(
            outcome.results,
            [
                written(0, &[]),
                written(1, &[0]),
                written(2, &[]),
                kept(),
                kept(),
                written(5, &[]),
                written(6, &[5]),
                written(7, &[]),
                BatchOpResult::Retracted {
                    id: ids[7].to_owned(),
                    replay: false,
                },
            ],
            "a clock that moves {step_ms} ms a call"
        );
        let mut created = Vec::new();
        for i in [0, 1, 2, 5, 6, 7] {
            created.push(
                stored(&svc, ids[i])
                    .await
                    .frontmatter
                    .created()
                    .map(str::to_owned),
            );
        }
        assert!(created.is_sorted_by(|a, b| a < b), "{created:?}");
    }
}

#[tokio::test]
async fn a_copy_that_a_batch_closes_again_does_not_hide_the_open_one() {
    for i in 0..8 {
        let dir = temp_dir("superaligned-batch-copies-");
        let mut svc = open_service(&dir);
        svc.clock = Clock::moving(1_780_272_000_000.0, 7);
        let text = format!("copy {i}");
        let mut old = BatchWriteOp::new(&text, "fact");
        old.invalid_at = Some("2026-05-01T00:00:00.000Z".to_owned());
        old.valid_at = Some("2026-04-01T00:00:00.000Z".to_owned());
        let old = write_ids(&svc, vec![old]).await.remove(0).0;
        let mut next = BatchWriteOp::new("the next one", "fact");
        next.supersedes = vec![old.clone()];
        write_ids(&svc, vec![next]).await;
        let open = write_ids(&svc, vec![BatchWriteOp::new(&text, "fact")])
            .await
            .remove(0)
            .0;
        let outcome = apply_ops(
            &svc,
            vec![
                BatchOp::Write(BatchWriteOp::new("something else", "fact")),
                BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: old,
                    corroborate_session: Some("s-1".to_owned()),
                    ..Default::default()
                }),
                BatchOp::Write(BatchWriteOp::new(&text, "fact")),
            ],
        )
        .await;
        assert_eq!(outcome.results[2], kept(&open), "{text}");
    }
}

#[tokio::test]
async fn a_batch_ends_after_the_time_of_its_last_memory() {
    let dir = temp_dir("superaligned-batch-lead-");
    let mut svc = open_service(&dir);
    svc.clock = Clock::system();
    let ops = (0..300)
        .map(|i| BatchOp::Write(BatchWriteOp::new(&format!("note {i}"), "fact")))
        .collect();
    let outcome = apply_ops(&svc, ops).await;
    let now = svc.now();
    let Some(BatchOpResult::Written { id: last, .. }) = outcome.results.last() else {
        panic!("expected Written, got {:?}", outcome.results.last());
    };
    let created = stored(&svc, last).await.frontmatter;
    assert!(
        created.created() < Some(now.as_str()),
        "{created:?} at {now}"
    );
    let again = BatchOp::Write(BatchWriteOp::new("note 299", "fact"));
    assert_eq!(apply_ops(&svc, vec![again]).await.results, [kept(last)]);
}

#[tokio::test]
async fn retraction_is_a_primitive_requiring_lifecycle_permit() {
    let dir = temp_dir("superaligned-batch-retract-");
    let svc = open_service(&dir);
    let access = Access::full("retractor");
    let graph = GraphName::default();

    let write_out = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(BatchWriteOp::new("temporary claim", "fact"))],
            },
        )
        .await
        .unwrap();
    let target_id = match &write_out.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let mut retract_op = BatchRetractOp::new(&target_id, SupersessionCause::Correction);
    retract_op.reason = Some("claim was false".to_owned());
    let forbidden = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Retract(retract_op.clone())],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(fault_code(&forbidden), Some(ServiceCode::Forbidden));

    let retract_out = svc
        .apply_batch(
            None,
            Some(lifecycle_permit(&access, &graph)),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Retract(retract_op.clone())],
            },
        )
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
    let dir = temp_dir("superaligned-batch-replay-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();
    let written = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(BatchWriteOp::new("fact one", "fact"))],
            },
        )
        .await
        .unwrap();
    let id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    let op = BatchRetractOp::new(&id, SupersessionCause::Correction);
    let retract_req = ApplyRequest {
        idempotency_key: None,
        session_key: None,
        agent: None,
        operations: vec![BatchOp::Retract(op)],
    };
    let first = svc
        .apply_batch(None, Some(lifecycle_permit(&access, &graph)), &retract_req)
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
        .apply_batch(None, Some(lifecycle_permit(&access, &graph)), &retract_req)
        .await
        .unwrap();
    assert_eq!(
        again.results,
        vec![BatchOpResult::Retracted { id, replay: true }]
    );
}

struct Counted {
    inner: PostgresStorage,
    full: AtomicUsize,
}

impl StorageLike for Counted {
    async fn aliases(
        &self,
        ns: &str,
    ) -> Result<Vec<crate::core::entity_alias::AliasEntry>, StoreError> {
        self.inner.aliases(ns).await
    }
    async fn idem_get(&self, fp: &str) -> Result<Option<String>, StoreError> {
        self.inner.idem_get(fp).await
    }
    async fn idem_put(&self, fp: &str, body: &str) -> Result<(), StoreError> {
        self.inner.idem_put(fp, body).await
    }
    fn with_lock<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: crate::store::port::LockedWork<'a, T>,
    ) -> crate::store::port::LockedWork<'a, T> {
        self.inner.with_lock(key, work)
    }
    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        self.inner.write_memory(write).await
    }
    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.get_memory_by_id(id, namespace).await
    }
    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.full.fetch_add(1, Ordering::SeqCst);
        self.inner.read_all_memories(namespace).await
    }
    async fn read_memories_where(
        &self,
        namespace: &str,
        field: &'static str,
        val: &str,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.inner.read_memories_where(namespace, field, val).await
    }
    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.inner.update_memory(id, patch, clear).await
    }
    async fn record_access(&self, id: &str, at: &str) -> Result<(), StoreError> {
        self.inner.record_access(id, at).await
    }
    async fn record_recurrence(&self, id: &str, at: &str) -> Result<(), StoreError> {
        self.inner.record_recurrence(id, at).await
    }
    async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
        self.inner.memory_revision().await
    }
    async fn nodes_at(&self, rev: Option<i64>) -> Result<Vec<Node>, StoreError> {
        self.full.fetch_add(1, Ordering::SeqCst);
        self.inner.nodes_at(rev).await
    }
    async fn edges_at(&self, rev: Option<i64>) -> Result<Vec<Edge>, StoreError> {
        self.full.fetch_add(1, Ordering::SeqCst);
        self.inner.edges_at(rev).await
    }
    async fn graph_stats(&self) -> Result<crate::core::graph::types::GraphStats, StoreError> {
        self.inner.graph_stats().await
    }
    async fn graph_gc(
        &self,
        vocab: &crate::core::vocab::Vocabulary,
        dry_run: bool,
    ) -> Result<crate::core::graph::types::GraphGcReport, StoreError> {
        self.inner.graph_gc(vocab, dry_run).await
    }
    async fn node_kinds(&self, ids: &[String]) -> Result<BTreeMap<String, String>, StoreError> {
        self.inner.node_kinds(ids).await
    }
    async fn edges_touching(&self, ids: &[String]) -> Result<Vec<Edge>, StoreError> {
        self.inner.edges_touching(ids).await
    }
    async fn node_by_id(&self, id: &str, rev: Option<i64>) -> Result<Option<Node>, StoreError> {
        self.inner.node_by_id(id, rev).await
    }
    async fn nodes_by_types(&self, kinds: &[String]) -> Result<Vec<Node>, StoreError> {
        self.inner.nodes_by_types(kinds).await
    }
    async fn nodes_by_ids(&self, ids: &[String]) -> Result<Vec<Node>, StoreError> {
        self.inner.nodes_by_ids(ids).await
    }
    async fn latest_nodes_by_ids(&self, ids: &[String]) -> Result<Vec<(Node, bool)>, StoreError> {
        self.inner.latest_nodes_by_ids(ids).await
    }
    async fn edges_from_types(
        &self,
        srcs: &[String],
        kinds: &[String],
    ) -> Result<Vec<Edge>, StoreError> {
        self.inner.edges_from_types(srcs, kinds).await
    }
    async fn edges_to_types(
        &self,
        dsts: &[String],
        kinds: &[String],
    ) -> Result<Vec<Edge>, StoreError> {
        self.inner.edges_to_types(dsts, kinds).await
    }
    async fn add_node(&self, node: Node) -> Result<Node, StoreError> {
        self.inner.add_node(node).await
    }
    async fn set_node(&self, node: &Node) -> Result<bool, StoreError> {
        self.inner.set_node(node).await
    }
    async fn close_node(&self, id: &str) -> Result<bool, StoreError> {
        self.inner.close_node(id).await
    }
    async fn add_edge(&self, edge: Edge) -> Result<Edge, StoreError> {
        self.inner.add_edge(edge).await
    }
}

async fn apply(svc: &MemoryService<Counted>, ops: Vec<BatchOp>) -> Result<ApplyOutcome, Fault> {
    let access = Access::full("tester");
    let graph = GraphName::default();
    let req = ApplyRequest {
        idempotency_key: None,
        session_key: None,
        agent: None,
        operations: ops,
    };
    svc.apply_batch(
        Some(write_permit(&access, &graph)),
        Some(lifecycle_permit(&access, &graph)),
        &req,
    )
    .await
}

fn node(name: &str, kind: &str) -> BatchOp {
    let mut properties = Map::new();
    properties.insert("name".to_owned(), Value::String(name.to_owned()));
    BatchOp::AddNode(BatchAddNodeOp {
        ref_id: Some(name.to_owned()),
        kind: kind.to_owned(),
        properties,
        ..Default::default()
    })
}

fn edge(from: &str, to: &str) -> BatchOp {
    BatchOp::AddEdge(BatchAddEdgeOp {
        kind: "relation".to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
        ..Default::default()
    })
}

fn claim(content: &str, valid_at: &str) -> BatchOp {
    let mut op = BatchWriteOp::new(content, "fact");
    op.entity_ref = Some("orbit".to_owned());
    op.structured_attributes = Some(vec![("field".to_owned(), "owner".to_owned())]);
    op.valid_at = Some(valid_at.to_owned());
    op.condition = WriteCondition::SupersedeByKey { cause: None };
    BatchOp::Write(op)
}

#[tokio::test]
async fn a_single_memory_apply_reads_only_the_memories_it_matches() {
    let dir = temp_dir("superaligned-batch-memory-reads-");
    let raw = serde_json::json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let st = Arc::new(Counted {
        inner: dir.storage(),
        full: AtomicUsize::new(0),
    });
    let svc =
        MemoryService::open(ServiceDeps::new(cfg, st.clone())).unwrap_or_else(|e| panic!("{e}"));
    let seeded = apply(
        &svc,
        vec![
            claim("ana", "2026-01-01T00:00:00.000Z"),
            BatchOp::Write(BatchWriteOp::new("unrelated", "fact")),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let first = match &seeded.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    st.full.store(0, Ordering::SeqCst);

    let out = apply(
        &svc,
        vec![
            BatchOp::Write(BatchWriteOp::new("ana", "fact")),
            claim("bo", "2026-02-01T00:00:00.000Z"),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let second = match &out.results[..] {
        [
            BatchOpResult::Deduplicated { kept_id, .. },
            BatchOpResult::Written { id, superseded_ids },
        ] if *kept_id == first && *superseded_ids == [first.clone()] => id.clone(),
        other => panic!("unexpected results {other:?}"),
    };

    let out = apply(
        &svc,
        vec![
            BatchOp::Retract(BatchRetractOp::new(&second, SupersessionCause::Correction)),
            BatchOp::Write(BatchWriteOp::new("bo", "fact")),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        &out.results[..],
        [
            BatchOpResult::Retracted { replay: false, .. },
            BatchOpResult::Written { .. }
        ]
    ));
    assert_eq!(st.full.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_single_node_apply_reads_only_the_nodes_it_names() {
    let dir = temp_dir("superaligned-batch-reads-");
    let raw = serde_json::json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let st = Arc::new(Counted {
        inner: dir.storage(),
        full: AtomicUsize::new(0),
    });
    let svc =
        MemoryService::open(ServiceDeps::new(cfg, st.clone())).unwrap_or_else(|e| panic!("{e}"));
    let seeded = apply(
        &svc,
        vec![
            node("a", "person"),
            node("b", "project"),
            node("c", "person"),
            edge("a", "b"),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let ids: Vec<String> = seeded
        .results
        .iter()
        .filter_map(|r| match r {
            BatchOpResult::NodeAdded { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    st.full.store(0, Ordering::SeqCst);
    let rev = st.inner.graph_revision().await.unwrap();

    let mut properties = Map::new();
    properties.insert("name".to_owned(), Value::String("a".to_owned()));
    let out = apply(
        &svc,
        vec![
            BatchOp::SetNode(BatchSetNodeOp {
                id: ids[0].clone(),
                kind: "company".to_owned(),
                properties,
                ..Default::default()
            }),
            edge(&ids[0], &ids[2]),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        out.results[..],
        [
            BatchOpResult::NodeUpdated { changed: true, .. },
            BatchOpResult::EdgeAdded { .. }
        ]
    ));
    assert_eq!(st.inner.graph_revision().await.unwrap(), rev.map(|r| r + 1));

    let err = apply(&svc, vec![edge(&ids[1], "n-missing")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("n-missing is not an open node"), "{err}");
    assert_eq!(st.full.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn entity_node_names_normalize_matching_prefixes_on_add_and_set() {
    let dir = temp_dir("superaligned-batch-norm-entity-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut add_props = Map::new();
    add_props.insert(
        "name".to_owned(),
        Value::String("project:superaligned".to_owned()),
    );
    let mut mismatch_props = Map::new();
    mismatch_props.insert(
        "name".to_owned(),
        Value::String("person:superaligned".to_owned()),
    );

    let added = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        kind: "project".to_owned(),
                        properties: add_props,
                        ..Default::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        kind: "project".to_owned(),
                        properties: mismatch_props,
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let (id_norm, id_mismatch) = match (&added.results[0], &added.results[1]) {
        (BatchOpResult::NodeAdded { id: a, .. }, BatchOpResult::NodeAdded { id: b, .. }) => {
            (a.clone(), b.clone())
        }
        other => panic!("unexpected results: {other:?}"),
    };

    let n1 = svc
        .storage
        .node_by_id(&id_norm, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("node missing"));
    assert_eq!(
        n1.properties.get("name").and_then(Value::as_str),
        Some("superaligned")
    );

    let n2 = svc
        .storage
        .node_by_id(&id_mismatch, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("node missing"));
    assert_eq!(
        n2.properties.get("name").and_then(Value::as_str),
        Some("person:superaligned")
    );

    let mut set_props = Map::new();
    set_props.insert(
        "name".to_owned(),
        Value::String("  PROJECT: orbit ".to_owned()),
    );
    let updated = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::SetNode(BatchSetNodeOp {
                    id: id_norm.clone(),
                    kind: "project".to_owned(),
                    properties: set_props,
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        updated.results[0],
        BatchOpResult::NodeUpdated { changed: true, .. }
    ));
    let after = svc
        .storage
        .node_by_id(&id_norm, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("node missing"));
    assert_eq!(
        after.properties.get("name").and_then(Value::as_str),
        Some("orbit")
    );
}

#[tokio::test]
async fn uncited_turn_batches_are_rejected_while_cited_turn_batches_succeed() {
    let dir = temp_dir("superaligned-batch-turns-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let make_turn = |ref_id: &str, session: &str, content: &str| {
        let mut properties = Map::new();
        properties.insert("session".to_owned(), Value::String(session.to_owned()));
        properties.insert("content".to_owned(), Value::String(content.to_owned()));
        BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(ref_id.to_owned()),
            kind: "turn".to_owned(),
            properties,
            ..Default::default()
        })
    };

    let uncited = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    make_turn("t0", "s1", "hello"),
                    make_turn("t1", "s1", "world"),
                ],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected uncited turn batch rejection"));
    assert_eq!(fault_code(&uncited), Some(ServiceCode::BadRequest));
    assert!(
        uncited
            .message()
            .contains("uncited turn nodes cannot be written without a source edge"),
        "{uncited}"
    );

    let mut w = BatchWriteOp::new("Cited memory fact", "fact");
    w.ref_id = Some("m1".to_owned());
    let mixed_sessions = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    make_turn("t0", "s1", "cited session"),
                    make_turn("t_other", "s2", "uncited session"),
                    BatchOp::Write(w.clone()),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "source".to_owned(),
                        from: "m1".to_owned(),
                        to: "t0".to_owned(),
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected mixed session rejection"));
    assert_eq!(fault_code(&mixed_sessions), Some(ServiceCode::BadRequest));

    let cited = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    make_turn("t0", "s1", "context before"),
                    make_turn("t1", "s1", "cited turn"),
                    BatchOp::Write(w),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "source".to_owned(),
                        from: "m1".to_owned(),
                        to: "t1".to_owned(),
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("cited batch must succeed: {e}"));
    assert_eq!(cited.results.len(), 4);
}

#[tokio::test]
async fn strict_pinned_ontology_without_fallback_entity_rejects_untyped_entity_refs() {
    use crate::core::ontology::{GraphOntology, OntologyDocument, OntologyRef};
    use crate::service::ontology::compile_document;

    let dir = temp_dir("superaligned-batch-strict-entity-");
    let raw = serde_json::json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let doc: OntologyDocument = serde_json::from_value(serde_json::json!({
        "name": "strict",
        "node_types": [
            {"name": "fact", "kind": "category", "base_importance": 0.4, "fallback": true},
            {"name": "project", "kind": "entity"}
        ],
        "edge_types": [
            {"name": "about", "role": "mention", "weight": 0.7, "timeless": true}
        ]
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let compiled = compile_document(&doc).unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.ontology = Some((
        Arc::new(compiled),
        GraphOntology::Pinned(OntologyRef {
            graph: "onto_strict".to_owned(),
            revision: 1,
        }),
    ));
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut untyped = BatchWriteOp::new("Untyped entity claim", "fact");
    untyped.entity_ref = Some("superaligned".to_owned());
    let err = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::Write(untyped)],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected untyped entityRef rejection"));
    assert_eq!(fault_code(&err), Some(ServiceCode::BadRequest));
    assert!(
        err.message().contains("explicit entity type prefix"),
        "{err}"
    );

    let mut untyped_rel = BatchWriteOp::new("Typed entity with untyped relation", "fact");
    untyped_rel.entity_ref = Some("project:superaligned".to_owned());
    untyped_rel.relations = vec![("depends_on".to_owned(), "postgres".to_owned())];
    let rel_err = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::Write(untyped_rel)],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected untyped relation target rejection"));
    assert_eq!(fault_code(&rel_err), Some(ServiceCode::BadRequest));
    assert!(
        rel_err.message().contains("explicit entity type prefix"),
        "{rel_err}"
    );

    let mut typed = BatchWriteOp::new("Typed entity claim", "fact");
    typed.entity_ref = Some("project:superaligned".to_owned());
    typed.relations = vec![("depends_on".to_owned(), "project:core".to_owned())];
    let ok = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::Write(typed)],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("typed write must succeed: {e}"));
    assert_eq!(ok.results.len(), 1);
}

#[tokio::test]
async fn add_node_and_set_node_reject_memory_categories_while_entities_and_writes_succeed() {
    use crate::core::ontology::{CompiledOntology, GraphOntology, OntologyDocument, OntologyRef};
    use crate::service::ontology::compile_document;

    let dir = temp_dir("superaligned-batch-memory-guard-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut prop_content = Map::new();
    prop_content.insert(
        "content".to_owned(),
        Value::String("postgres listens on 5432".to_owned()),
    );
    let err_prop = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "fact".to_owned(),
                    properties: prop_content.clone(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("add_node on memory category with properties.content must fail"));
    assert_eq!(fault_code(&err_prop), Some(ServiceCode::BadRequest));
    assert!(err_prop.message().contains("write"), "{err_prop}");
    assert!(err_prop.message().contains("content"), "{err_prop}");

    let err_empty = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "decision".to_owned(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("add_node on memory category with empty properties must fail"));
    assert_eq!(fault_code(&err_empty), Some(ServiceCode::BadRequest));
    assert!(err_empty.message().contains("write"), "{err_empty}");

    let mut person_props = Map::new();
    person_props.insert("name".to_owned(), Value::String("Ada".to_owned()));
    let mut turn_props = Map::new();
    turn_props.insert("session".to_owned(), Value::String("s1".to_owned()));
    turn_props.insert(
        "content".to_owned(),
        Value::String("quoted user turn".to_owned()),
    );
    let mut alias_props = Map::new();
    alias_props.insert("namespace".to_owned(), Value::String("default".to_owned()));
    alias_props.insert("from".to_owned(), Value::String("ada".to_owned()));
    alias_props.insert("to".to_owned(), Value::String("ada lovelace".to_owned()));
    let mut write_op = BatchWriteOp::new("Ada maintains the engine", "fact");
    write_op.ref_id = Some("m1".to_owned());

    let ok_batch = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("p1".to_owned()),
                        kind: "person".to_owned(),
                        properties: person_props,
                        ..Default::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("t1".to_owned()),
                        kind: "turn".to_owned(),
                        properties: turn_props,
                        ..Default::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        kind: "alias".to_owned(),
                        properties: alias_props,
                        ..Default::default()
                    }),
                    BatchOp::Write(write_op),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "source".to_owned(),
                        from: "m1".to_owned(),
                        to: "t1".to_owned(),
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("valid entities and write must succeed: {e}"));
    let person_id = match &ok_batch.results[0] {
        BatchOpResult::NodeAdded { id, .. } => id.clone(),
        other => panic!("expected NodeAdded, got {other:?}"),
    };

    let err_set = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::SetNode(BatchSetNodeOp {
                    id: person_id.clone(),
                    kind: "principle".to_owned(),
                    properties: prop_content.clone(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("set_node targeting memory category must fail"));
    assert_eq!(fault_code(&err_set), Some(ServiceCode::BadRequest));
    assert!(err_set.message().contains("write"), "{err_set}");

    let mut renamed = Map::new();
    renamed.insert("name".to_owned(), Value::String("Ada Lovelace".to_owned()));
    let ok_set = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::SetNode(BatchSetNodeOp {
                    id: person_id,
                    kind: "person".to_owned(),
                    properties: renamed,
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("set_node on entity must succeed: {e}"));
    assert!(matches!(
        ok_set.results[0],
        BatchOpResult::NodeUpdated { changed: true, .. }
    ));

    let custom_dir = temp_dir("superaligned-batch-custom-cat-guard-");
    let cfg = parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let doc: OntologyDocument = serde_json::from_value(serde_json::json!({
        "name": "coding",
        "node_types": [
            {"name": "fact", "kind": "category", "fallback": true},
            {"name": "incident", "kind": "category", "base_importance": 0.8},
            {"name": "service", "kind": "entity"}
        ]
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let compiled = compile_document(&doc).unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::new(custom_dir.storage()));
    deps.ontology = Some((
        Arc::new(compiled),
        GraphOntology::Pinned(OntologyRef {
            graph: "onto_coding".to_owned(),
            revision: 1,
        }),
    ));
    let custom_svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let err_custom = custom_svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "incident".to_owned(),
                    properties: prop_content.clone(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("custom schema category must be rejected on add_node"));
    assert_eq!(fault_code(&err_custom), Some(ServiceCode::BadRequest));

    let free_dir = temp_dir("superaligned-batch-schemaless-node-");
    let mut free_deps = ServiceDeps::new(cfg, Arc::new(free_dir.storage()));
    free_deps.ontology = Some((
        Arc::new(CompiledOntology::schemaless()),
        GraphOntology::None,
    ));
    let free_svc = MemoryService::open(free_deps).unwrap_or_else(|e| panic!("{e}"));
    let free_ok = free_svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "note".to_owned(),
                    properties: prop_content,
                    ..Default::default()
                })],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("schemaless add_node must succeed: {e}"));
    assert_eq!(free_ok.results.len(), 1);
}

#[tokio::test]
async fn dollar_prefixed_ref_ids_resolve_and_write_supersession_sets_reason_with_write_scope() {
    let dir = temp_dir("superaligned-batch-dollar-ref-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut turn_props = Map::new();
    turn_props.insert("session".to_owned(), Value::String("s-ref".to_owned()));
    turn_props.insert(
        "content".to_owned(),
        Value::String("user mentioned rust".to_owned()),
    );

    let mut tool_props = Map::new();
    tool_props.insert("name".to_owned(), Value::String("rust".to_owned()));

    let mut m1 = BatchWriteOp::new("Project uses Rust 2024.", "fact");
    m1.ref_id = Some("m1".to_owned());

    let mut m2 = BatchWriteOp::new("Project uses Rust 2024 edition.", "correction");
    m2.ref_id = Some("m2".to_owned());
    m2.supersedes = vec!["$m1".to_owned()];
    m2.supersession_cause = Some(SupersessionCause::Correction);
    m2.retraction_reason = Some("clarified wording".to_owned());

    let outcome = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("turn1".to_owned()),
                        kind: "turn".to_owned(),
                        properties: turn_props,
                        ..Default::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("t1".to_owned()),
                        kind: "tool".to_owned(),
                        properties: tool_props,
                        ..Default::default()
                    }),
                    BatchOp::Write(m1),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "about".to_owned(),
                        from: "$m1".to_owned(),
                        to: "$t1".to_owned(),
                        ..Default::default()
                    }),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "source".to_owned(),
                        from: "$m1".to_owned(),
                        to: "$turn1".to_owned(),
                        ..Default::default()
                    }),
                    BatchOp::Write(m2),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("$ref_id batch must succeed under write scope: {e}"));

    let BatchOpResult::Written { id: m1_id, .. } = &outcome.results[2] else {
        panic!("expected Written for m1");
    };
    let BatchOpResult::Written {
        id: m2_id,
        superseded_ids,
    } = &outcome.results[5]
    else {
        panic!("expected Written for m2");
    };
    assert_eq!(superseded_ids, std::slice::from_ref(m1_id));

    let old_file = svc
        .storage()
        .get_memory_by_id(m1_id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("missing m1"));
    assert_eq!(
        old_file.frontmatter.get("status").and_then(Value::as_str),
        Some("superseded")
    );
    assert_eq!(
        old_file
            .frontmatter
            .get("supersededBy")
            .and_then(Value::as_str),
        Some(m2_id.as_str())
    );
    assert_eq!(
        old_file
            .frontmatter
            .get("retractionReason")
            .and_then(Value::as_str),
        Some("clarified wording")
    );

    let mut m3 = BatchWriteOp::new("Candidate note.", "fact");
    m3.ref_id = Some("$cand1".to_owned());
    m3.status = Some(MemoryStatus::Candidate);
    let lc_outcome = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &ApplyRequest {
                operations: vec![
                    BatchOp::Write(m3),
                    BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                        target_id: "$cand1".to_owned(),
                        status: Some(MemoryStatus::Superseded),
                        superseded_by: Some("$m2".to_owned()),
                        ..Default::default()
                    }),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("$ref_id in update_lifecycle must succeed: {e}"));
    assert!(matches!(
        lc_outcome.results[1],
        BatchOpResult::LifecycleUpdated { changed: true, .. }
    ));
}

#[tokio::test]
async fn batch_confirm_keeps_a_dormant_memory_and_clears_dormant_reason() {
    let dir = temp_dir("superaligned-batch-keep-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();
    let run = async |ops: Vec<BatchOp>| {
        svc.apply_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &ApplyRequest {
                operations: ops,
                ..Default::default()
            },
        )
        .await
    };
    let out = run(vec![BatchOp::Write(BatchWriteOp::new(
        "Retries live in `src/retry.rs` via `run_update()`.",
        "fact",
    ))])
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id, .. } = &out.results[0] else {
        panic!("expected Written");
    };
    run(vec![
        BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
            target_id: id.clone(),
            status: Some(MemoryStatus::Dormant),
            ..Default::default()
        }),
        BatchOp::UpdateAttributes(BatchUpdateAttributesOp {
            target_id: id.clone(),
            patch: serde_json::json!({"dormantReason": "stale: src/retry.rs not found", "owner": "core"}),
        }),
    ])
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    run(vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
        target_id: id.clone(),
        confirm: true,
        ..Default::default()
    })])
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let kept = svc
        .storage()
        .get_memory_by_id(id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("missing memory"));
    assert_eq!(kept.frontmatter.status(), Some(MemoryStatus::Active));
    assert_eq!(
        kept.frontmatter.get("structuredAttributes"),
        Some(&serde_json::json!({"owner": "core", "anchorsKept": true}))
    );
    let out = crate::memory::service::recall(
        &svc,
        access
            .permit::<crate::core::access::Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &crate::memory::service::RecallIn {
            prompt: Some(serde_json::Value::String(
                "where do retries run_update live".to_owned(),
            )),
            workspace: None,
            with_memories: true,
            overrides: crate::memory::service::RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let mems = out.memories.unwrap_or_default();
    let m = mems
        .iter()
        .find(|m| m.id == *id)
        .unwrap_or_else(|| panic!("kept memory not recalled"));
    assert!(m.code_paths.is_empty() && m.code_symbols.is_empty());
}

#[tokio::test]
async fn batch_rejects_untagged_task_brief_rules_and_writes_the_rest() {
    let dir = temp_dir("superaligned-batch-brief-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let brief = BatchWriteOp::new(
        "For Orbit repository tasks, do not modify files outside the card worktree.",
        "preference",
    );
    let rule = BatchWriteOp::new("Always use yarn workspaces for Acme scripts.", "principle");
    let mut role = BatchWriteOp::new(
        "Reviewer role: do not edit files and report verified findings.",
        "principle",
    );
    role.tags = Some(vec!["role:reviewer".to_owned()]);

    let out = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-brief".to_owned()),
                agent: None,
                operations: vec![
                    BatchOp::Write(brief),
                    BatchOp::Write(rule),
                    BatchOp::Write(role),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(
        out.results[0],
        BatchOpResult::Rejected {
            reason: "task_brief".to_owned()
        }
    );
    assert!(matches!(out.results[1], BatchOpResult::Written { .. }));
    assert!(matches!(out.results[2], BatchOpResult::Written { .. }));
    let contents: Vec<String> = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .iter()
        .map(|m| m.content.trim().to_owned())
        .collect();
    assert_eq!(contents.len(), 2);
    assert!(!contents.iter().any(|c| c.contains("Orbit repository")));
}

#[tokio::test]
async fn batch_skips_ops_referencing_rejected_task_brief_ref_ids_without_aborting() {
    let dir = temp_dir("superaligned-batch-brief-refs-");
    let svc = open_service(&dir);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut entity_props = Map::new();
    entity_props.insert("name".to_owned(), Value::String("orbit".to_owned()));

    let mut brief = BatchWriteOp::new(
        "You are the reviewer of orbit#412; do not edit files.",
        "preference",
    );
    brief.ref_id = Some("m1".to_owned());

    let mut rule = BatchWriteOp::new(
        "Keep public API response fields in snake_case across Orbit services.",
        "principle",
    );
    rule.ref_id = Some("m2".to_owned());
    rule.supersedes = vec!["m1".to_owned()];

    let out = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-brief-refs".to_owned()),
                agent: None,
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("e1".to_owned()),
                        kind: "project".to_owned(),
                        properties: entity_props,
                        ..Default::default()
                    }),
                    BatchOp::Write(brief),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "about".to_owned(),
                        from: "m1".to_owned(),
                        to: "e1".to_owned(),
                        ..Default::default()
                    }),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "about".to_owned(),
                        from: "$m1".to_owned(),
                        to: "$e1".to_owned(),
                        ..Default::default()
                    }),
                    BatchOp::UpdateAttributes(BatchUpdateAttributesOp {
                        target_id: "m1".to_owned(),
                        patch: serde_json::json!({"scope": "task"}),
                    }),
                    BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                        target_id: "$m1".to_owned(),
                        confirm: true,
                        ..Default::default()
                    }),
                    BatchOp::Write(rule),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "about".to_owned(),
                        from: "m2".to_owned(),
                        to: "e1".to_owned(),
                        ..Default::default()
                    }),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("batch with rejected ref_id must succeed: {e}"));

    let rejected = BatchOpResult::Rejected {
        reason: "task_brief".to_owned(),
    };
    assert!(matches!(out.results[0], BatchOpResult::NodeAdded { .. }));
    assert_eq!(out.results[1], rejected);
    assert_eq!(out.results[2], rejected);
    assert_eq!(out.results[3], rejected);
    assert_eq!(out.results[4], rejected);
    assert_eq!(out.results[5], rejected);
    let BatchOpResult::Written {
        id: rule_id,
        superseded_ids,
    } = &out.results[6]
    else {
        panic!("expected Written for m2, got {:?}", out.results[6]);
    };
    assert!(superseded_ids.is_empty());
    assert!(matches!(out.results[7], BatchOpResult::EdgeAdded { .. }));

    let stored = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].frontmatter.id(), Some(rule_id.as_str()));
}

#[tokio::test]
async fn task_scoped_writes_auto_expire_and_can_be_ended_early_via_update_lifecycle() {
    let dir = temp_dir("superaligned-batch-task-ttl-");
    let mut svc = open_service(&dir);
    svc.clock = Clock::moving(1_780_272_000_000.0, 1);
    let access = Access::full("tester");
    let graph = GraphName::default();

    let mut ended_task =
        BatchWriteOp::new("Merge ORB-785 PR and push the release branch", "preference");
    ended_task.scope = Some("task".to_owned());
    ended_task.tags = Some(vec!["task:orb-785".to_owned()]);

    let mut live_task = BatchWriteOp::new("Merge PR #92 and push the release branch", "fact");
    live_task.scope = Some("task".to_owned());
    live_task.tags = Some(vec!["task:pr#92".to_owned()]);

    let mut durable = BatchWriteOp::new(
        "The user wants to merge completed PR work to main and push the release branch",
        "preference",
    );
    durable.scope = Some("user".to_owned());

    let wrote = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-task-1".to_owned()),
                agent: None,
                operations: vec![
                    BatchOp::Write(ended_task),
                    BatchOp::Write(live_task),
                    BatchOp::Write(durable),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let BatchOpResult::Written { id: ended_id, .. } = &wrote.results[0] else {
        panic!(
            "task-scoped preference must not be rejected: {:?}",
            wrote.results[0]
        );
    };
    let BatchOpResult::Written { id: live_id, .. } = &wrote.results[1] else {
        panic!("expected Written for live task: {:?}", wrote.results[1]);
    };
    let BatchOpResult::Written { id: durable_id, .. } = &wrote.results[2] else {
        panic!(
            "expected Written for durable preference: {:?}",
            wrote.results[2]
        );
    };

    let stored_ended = svc
        .storage
        .get_memory_by_id(ended_id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("missing ended task memory"));
    let created_ms = stored_ended
        .frontmatter
        .created()
        .and_then(crate::core::temporal::parse_instant)
        .unwrap_or_else(|| panic!("missing created timestamp"));
    let invalid_ms = stored_ended
        .frontmatter
        .invalid_at()
        .and_then(crate::core::temporal::parse_instant)
        .unwrap_or_else(|| panic!("task-scoped write must get default invalid_at"));
    assert_eq!(
        invalid_ms - created_ms,
        crate::core::write_envelope::TASK_TTL_MS
    );

    let early_close_at = crate::core::temporal::iso_instant(created_ms - 1_000.0)
        .unwrap_or_else(|| panic!("invalid instant"));
    let closed = svc
        .apply_batch(
            Some(write_permit(&access, &graph)),
            Some(lifecycle_permit(&access, &graph)),
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-task-2".to_owned()),
                agent: None,
                operations: vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: ended_id.clone(),
                    invalid_at: Some(early_close_at),
                    ..Default::default()
                })],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        closed.results[0],
        BatchOpResult::LifecycleUpdated { changed: true, .. }
    ));

    let out = crate::memory::service::recall(
        &svc,
        access
            .permit::<crate::core::access::Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &crate::memory::service::RecallIn {
            prompt: Some(Value::String(
                "merge the PR and push the release branch".to_owned(),
            )),
            workspace: None,
            with_memories: true,
            overrides: crate::memory::service::RecallOverrides::default(),
            session_key: Some(Value::String("sess-task-1".to_owned())),
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let recalled_ids: Vec<String> = out
        .memories
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert!(
        !recalled_ids.contains(ended_id),
        "update_lifecycle-ended task must be absent: {recalled_ids:?}"
    );
    assert!(
        recalled_ids.contains(live_id),
        "live in-TTL task must be present: {recalled_ids:?}"
    );
    assert!(
        recalled_ids.contains(durable_id),
        "durable preference must be present: {recalled_ids:?}"
    );
}

const CHANGE_AT: &str = "2026-05-15T00:00:00.000Z";

fn session_store(value: &str, valid_at: &str, condition: WriteCondition) -> BatchWriteOp {
    let mut op = BatchWriteOp::new(&format!("checkout sessions live in {value}"), "decision");
    op.entity_ref = Some("service:checkout".to_owned());
    op.structured_attributes = Some(vec![("session_store".to_owned(), value.to_owned())]);
    op.valid_at = Some(valid_at.to_owned());
    op.condition = condition;
    op
}

fn in_workspace(mut op: BatchWriteOp, workspace: &str) -> BatchWriteOp {
    op.workspace = Some(workspace.to_owned());
    op
}

fn redis_since_april() -> BatchWriteOp {
    session_store("redis", "2026-04-01T00:00:00.000Z", WriteCondition::Always)
}

const EXPLICIT: WriteCondition = WriteCondition::SupersedeByKey {
    cause: Some(SupersessionCause::Correction),
};

async fn apply_ops(svc: &MemoryService<PostgresStorage>, ops: Vec<BatchOp>) -> ApplyOutcome {
    let access = Access::full("tester");
    let graph = GraphName::default();
    svc.apply_batch(
        Some(write_permit(&access, &graph)),
        Some(lifecycle_permit(&access, &graph)),
        &ApplyRequest {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations: ops,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

async fn write_ids(
    svc: &MemoryService<PostgresStorage>,
    ops: Vec<BatchWriteOp>,
) -> Vec<(String, Vec<String>)> {
    apply_ops(svc, ops.into_iter().map(BatchOp::Write).collect())
        .await
        .results
        .into_iter()
        .map(|result| match result {
            BatchOpResult::Written { id, superseded_ids } => (id, superseded_ids),
            other => panic!("expected Written, got {other:?}"),
        })
        .collect()
}

async fn stored(svc: &MemoryService<PostgresStorage>, id: &str) -> MemoryFile {
    svc.storage
        .get_memory_by_id(id, Some("default"))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("{id} is missing"))
}

async fn assert_open(svc: &MemoryService<PostgresStorage>, id: &str) {
    let memory = stored(svc, id).await;
    assert_eq!(memory.frontmatter.superseded_by(), None, "{id}");
    assert_eq!(memory.frontmatter.invalid_at(), None, "{id}");
}

async fn assert_replaced(svc: &MemoryService<PostgresStorage>, old: &str, new: &str) {
    let memory = stored(svc, old).await;
    assert_eq!(memory.frontmatter.superseded_by(), Some(new));
    assert_eq!(memory.frontmatter.invalid_at(), Some(CHANGE_AT));
    assert_eq!(
        memory.frontmatter.supersession_cause(),
        Some(SupersessionCause::Correction)
    );
    assert_open(svc, new).await;
}

#[tokio::test]
async fn an_explicit_changed_value_retires_the_old_fact_across_applies_and_keeps_its_history() {
    let dir = temp_dir("superaligned-explicit-across-");
    let svc = open_service(&dir);
    let old = write_ids(&svc, vec![redis_since_april()]).await.remove(0).0;
    let (new, superseded) = write_ids(
        &svc,
        vec![session_store("signed_cookies", CHANGE_AT, EXPLICIT)],
    )
    .await
    .remove(0);
    assert_eq!(superseded, std::slice::from_ref(&old));
    assert_replaced(&svc, &old, &new).await;

    let visible_at = async |iso: Option<&str>| {
        let view = crate::service::service::read::NodeView {
            revision: None,
            as_of_ms: iso.and_then(crate::core::temporal::parse_instant),
        };
        svc.visible_nodes(view, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .map(|node| node.id)
            .filter(|id| *id == old || *id == new)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        visible_at(Some("2026-05-14T00:00:00.000Z")).await,
        std::slice::from_ref(&old)
    );
    assert_eq!(
        visible_at(Some("2026-05-16T00:00:00.000Z")).await,
        std::slice::from_ref(&new)
    );
    assert_eq!(visible_at(None).await, std::slice::from_ref(&new));

    let (_, superseded) = write_ids(
        &svc,
        vec![session_store(
            "postgres",
            "2026-05-20T00:00:00.000Z",
            EXPLICIT,
        )],
    )
    .await
    .remove(0);
    assert_eq!(superseded, std::slice::from_ref(&new));
    assert_eq!(
        stored(&svc, &old).await.frontmatter.superseded_by(),
        Some(new.as_str()),
        "a closed fact keeps its first successor"
    );
}

#[tokio::test]
async fn an_explicit_changed_value_retires_the_old_fact_within_one_batch() {
    let dir = temp_dir("superaligned-explicit-within-");
    let svc = open_service(&dir);
    let written = write_ids(
        &svc,
        vec![
            redis_since_april(),
            session_store("signed_cookies", CHANGE_AT, EXPLICIT),
        ],
    )
    .await;
    assert_eq!(written[1].1, [written[0].0.clone()]);
    assert_replaced(&svc, &written[0].0, &written[1].0).await;
}

#[tokio::test]
async fn a_changed_value_without_an_explicit_condition_keeps_both_facts() {
    for condition in [WriteCondition::Always, WriteCondition::IfAbsentByHash] {
        let dir = temp_dir("superaligned-plain-changed-");
        let svc = open_service(&dir);
        let written = write_ids(
            &svc,
            vec![
                redis_since_april(),
                session_store("signed_cookies", CHANGE_AT, condition),
            ],
        )
        .await;
        assert_eq!(written[1].1, Vec::<String>::new());
        assert_open(&svc, &written[0].0).await;
        assert_open(&svc, &written[1].0).await;
    }
}

#[tokio::test]
async fn an_explicit_write_leaves_facts_of_other_workspaces_open() {
    for value in ["signed_cookies", "redis"] {
        for (older, newer) in [
            (
                in_workspace(redis_since_april(), "atlas"),
                in_workspace(session_store(value, CHANGE_AT, EXPLICIT), "orbit"),
            ),
            (
                redis_since_april(),
                in_workspace(session_store(value, CHANGE_AT, EXPLICIT), "orbit"),
            ),
            (
                in_workspace(redis_since_april(), "atlas"),
                session_store(value, CHANGE_AT, EXPLICIT),
            ),
        ] {
            let dir = temp_dir("superaligned-explicit-workspace-");
            let svc = open_service(&dir);
            let old = write_ids(&svc, vec![older]).await.remove(0).0;
            let (_, superseded) = write_ids(&svc, vec![newer]).await.remove(0);
            assert_eq!(superseded, Vec::<String>::new(), "{value}");
            assert_open(&svc, &old).await;
        }
    }
}

#[tokio::test]
async fn a_plain_write_of_an_identical_value_still_crosses_workspaces() {
    let dir = temp_dir("superaligned-plain-workspace-");
    let svc = open_service(&dir);
    let old = write_ids(&svc, vec![in_workspace(redis_since_april(), "atlas")])
        .await
        .remove(0)
        .0;
    let mut restated = in_workspace(
        session_store("redis", CHANGE_AT, WriteCondition::Always),
        "orbit",
    );
    restated.content = "orbit also keeps checkout sessions in redis".to_owned();
    let (_, superseded) = write_ids(&svc, vec![restated]).await.remove(0);
    assert_eq!(superseded, [old]);
}

#[tokio::test]
async fn an_explicit_write_that_is_not_newer_leaves_the_stored_fact_open() {
    for valid_at in ["2026-03-01T00:00:00.000Z", "2026-04-01T00:00:00.000Z"] {
        let dir = temp_dir("superaligned-explicit-late-");
        let svc = open_service(&dir);
        let stored_first = write_ids(&svc, vec![redis_since_april()]).await.remove(0).0;
        let (_, superseded) = write_ids(&svc, vec![session_store("memcached", valid_at, EXPLICIT)])
            .await
            .remove(0);
        assert_eq!(superseded, Vec::<String>::new());
        assert_open(&svc, &stored_first).await;
    }
}

fn standing(
    mut op: BatchWriteOp,
    origin: Option<MemoryOrigin>,
    status: Option<MemoryStatus>,
    scope: Option<&str>,
) -> BatchWriteOp {
    op.origin = origin;
    op.status = status;
    op.scope = scope.map(str::to_owned);
    op
}

async fn explicitly_retired(older: BatchWriteOp, newer: BatchWriteOp) -> bool {
    let dir = temp_dir("superaligned-explicit-standing-");
    let svc = open_service(&dir);
    let old = write_ids(&svc, vec![older]).await.remove(0).0;
    let (_, superseded) = write_ids(&svc, vec![newer]).await.remove(0);
    if superseded.is_empty() {
        assert_open(&svc, &old).await;
        return false;
    }
    assert_eq!(superseded, [old]);
    true
}

#[tokio::test]
async fn an_explicit_write_with_less_standing_leaves_the_stored_fact_open() {
    let inferred = Some(MemoryOrigin::Inferred);
    let mut kept = Vec::new();
    for (name, origin, status, scope) in [
        ("candidate", None, Some(MemoryStatus::Candidate), None),
        ("dormant", None, Some(MemoryStatus::Dormant), None),
        ("inferred candidate", inferred, None, None),
        (
            "inferred active",
            inferred,
            Some(MemoryStatus::Active),
            None,
        ),
        ("task scoped", None, None, Some("task")),
    ] {
        let newer = session_store("signed_cookies", CHANGE_AT, EXPLICIT);
        if !explicitly_retired(redis_since_april(), standing(newer, origin, status, scope)).await {
            kept.push(name);
        }
    }
    assert_eq!(
        kept,
        [
            "candidate",
            "dormant",
            "inferred candidate",
            "inferred active",
            "task scoped"
        ]
    );
}

#[tokio::test]
async fn an_explicit_write_with_equal_or_higher_standing_retires_the_stored_fact() {
    let inferred = Some(MemoryOrigin::Inferred);
    let candidate = Some(MemoryStatus::Candidate);
    let active = Some(MemoryStatus::Active);
    for (older, newer) in [
        ((inferred, candidate), (inferred, candidate)),
        ((inferred, candidate), (None, None)),
        ((inferred, active), (inferred, active)),
        ((inferred, active), (None, None)),
    ] {
        assert!(
            explicitly_retired(
                standing(redis_since_april(), older.0, older.1, None),
                standing(
                    session_store("signed_cookies", CHANGE_AT, EXPLICIT),
                    newer.0,
                    newer.1,
                    None
                ),
            )
            .await,
            "{older:?} -> {newer:?}"
        );
    }
}

#[tokio::test]
async fn an_explicit_write_leaves_facts_of_a_conflicting_scope_open() {
    for (older, newer, retired) in [
        (Some("org"), Some("user"), false),
        (Some("user"), Some("org"), false),
        (Some("org"), Some("org"), true),
        (None, Some("user"), true),
        (Some("user"), None, true),
    ] {
        assert_eq!(
            explicitly_retired(
                standing(redis_since_april(), None, None, older),
                standing(
                    session_store("signed_cookies", CHANGE_AT, EXPLICIT),
                    None,
                    None,
                    newer
                ),
            )
            .await,
            retired,
            "{older:?} -> {newer:?}"
        );
    }
}

#[tokio::test]
async fn an_explicit_write_that_starts_later_keeps_the_old_fact_visible_until_then() {
    let dir = temp_dir("superaligned-explicit-future-");
    let svc = open_service(&dir);
    let old = write_ids(&svc, vec![redis_since_april()]).await.remove(0).0;
    let (new, superseded) = write_ids(
        &svc,
        vec![session_store(
            "signed_cookies",
            "2026-07-01T00:00:00.000Z",
            EXPLICIT,
        )],
    )
    .await
    .remove(0);
    assert_eq!(superseded, std::slice::from_ref(&old));
    for (at, expected) in [
        ("2026-06-01T00:00:00.000Z", &old),
        ("2026-07-02T00:00:00.000Z", &new),
    ] {
        let view = crate::service::service::read::NodeView {
            revision: None,
            as_of_ms: crate::core::temporal::parse_instant(at),
        };
        let visible: Vec<String> = svc
            .visible_nodes(view, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .map(|node| node.id)
            .filter(|id| *id == old || *id == new)
            .collect();
        assert_eq!(visible, std::slice::from_ref(expected), "{at}");
    }
}

fn correction(content: &str, old: &str, origin: MemoryOrigin) -> BatchWriteOp {
    let mut op = BatchWriteOp::new(content, "correction");
    op.origin = Some(origin);
    op.supersedes = vec![old.to_owned()];
    op.supersession_cause = Some(SupersessionCause::Correction);
    op
}

async fn retract(
    svc: &MemoryService<PostgresStorage>,
    id: &str,
) -> Result<Vec<BatchOpResult>, Fault> {
    let access = Access::full("tester");
    let graph = GraphName::default();
    svc.apply_batch(
        Some(write_permit(&access, &graph)),
        Some(lifecycle_permit(&access, &graph)),
        &ApplyRequest {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations: vec![BatchOp::Retract(BatchRetractOp::new(
                id,
                SupersessionCause::Correction,
            ))],
        },
    )
    .await
    .map(|out| out.results)
}

#[tokio::test]
async fn correcting_a_replaced_memory_replaces_its_newest_version() {
    let dir = temp_dir("superaligned-correct-replaced-");
    let svc = open_service(&dir);
    let first = BatchWriteOp::new("Invoices go out on the first Monday", "fact");
    let a = write_ids(&svc, vec![first]).await.remove(0).0;
    let explicit = MemoryOrigin::Explicit;
    let b = correction("Invoices go out on the last Friday", &a, explicit);
    let (b, replaced) = write_ids(&svc, vec![b]).await.remove(0);
    assert_eq!(replaced, std::slice::from_ref(&a));
    let c = correction("Invoices go out every day", &a, explicit);
    let (c, replaced) = write_ids(&svc, vec![c]).await.remove(0);
    assert_eq!(replaced, std::slice::from_ref(&b));

    assert_eq!(
        stored(&svc, &a).await.frontmatter.superseded_by(),
        Some(b.as_str())
    );
    assert_eq!(
        stored(&svc, &b).await.frontmatter.superseded_by(),
        Some(c.as_str())
    );
    assert_open(&svc, &c).await;

    let err = retract(&svc, &a).await.unwrap_err();
    assert_eq!(fault_code(&err), Some(ServiceCode::Conflict));
    assert!(err.to_string().contains(&c), "{err}");
}

#[tokio::test]
async fn naming_every_version_replaces_the_newest_one_once() {
    let dir = temp_dir("superaligned-correct-chain-");
    let svc = open_service(&dir);
    let explicit = MemoryOrigin::Explicit;
    let first = BatchWriteOp::new("Invoices go out on the first Monday", "fact");
    let a = write_ids(&svc, vec![first]).await.remove(0).0;
    let b = correction("Invoices go out on the last Friday", &a, explicit);
    let b = write_ids(&svc, vec![b]).await.remove(0).0;
    let mut c = correction("Invoices go out every day", &a, explicit);
    c.supersedes.push(b.clone());
    let (_, replaced) = write_ids(&svc, vec![c]).await.remove(0);
    assert_eq!(replaced, [b]);
}

#[tokio::test]
async fn an_inferred_memory_with_an_old_id_leaves_what_the_user_said() {
    let dir = temp_dir("superaligned-correct-inferred-");
    let svc = open_service(&dir);
    let first = BatchWriteOp::new("Invoices go out on the first Monday", "fact");
    let a = write_ids(&svc, vec![first]).await.remove(0).0;
    let b = correction(
        "Invoices go out on the last Friday",
        &a,
        MemoryOrigin::Explicit,
    );
    let b = write_ids(&svc, vec![b]).await.remove(0).0;
    let c = correction("Invoices go out every day", &a, MemoryOrigin::Inferred);
    let (_, replaced) = write_ids(&svc, vec![c]).await.remove(0);
    assert_eq!(replaced, Vec::<String>::new());
    assert_open(&svc, &b).await;
}

#[tokio::test]
async fn correcting_an_old_memory_leaves_a_withdrawn_version_as_it_was() {
    let dir = temp_dir("superaligned-correct-withdrawn-");
    let svc = open_service(&dir);
    let explicit = MemoryOrigin::Explicit;
    let first = BatchWriteOp::new("Invoices go out on the first Monday", "fact");
    let a = write_ids(&svc, vec![first]).await.remove(0).0;
    let b = correction("Invoices go out on the last Friday", &a, explicit);
    let b = write_ids(&svc, vec![b]).await.remove(0).0;
    retract(&svc, &b).await.unwrap_or_else(|e| panic!("{e}"));
    let c = correction("Invoices go out every day", &a, explicit);
    let (c, replaced) = write_ids(&svc, vec![c]).await.remove(0);
    assert_eq!(replaced, Vec::<String>::new());
    assert_eq!(stored(&svc, &b).await.frontmatter.superseded_by(), None);
    assert_open(&svc, &c).await;
}

fn inferred(mut op: BatchWriteOp) -> BatchWriteOp {
    op.origin = Some(MemoryOrigin::Inferred);
    op
}

async fn set_status(svc: &MemoryService<PostgresStorage>, id: &str, status: MemoryStatus) {
    apply_ops(
        svc,
        vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
            target_id: id.to_owned(),
            status: Some(status),
            ..Default::default()
        })],
    )
    .await;
}

async fn assert_kept(svc: &MemoryService<PostgresStorage>, op: BatchWriteOp, id: &str) {
    let out = apply_ops(svc, vec![BatchOp::Write(op)]).await;
    assert!(
        matches!(&out.results[0], BatchOpResult::Deduplicated { kept_id, .. } if kept_id == id),
        "{:?}",
        out.results
    );
}

#[tokio::test]
async fn saying_a_learned_memory_again_makes_it_active() {
    let dir = temp_dir("superaligned-repeat-candidate-");
    let svc = open_service(&dir);
    let plain = || BatchWriteOp::new("Deploy with blue-green", "procedure");
    let id = write_ids(&svc, vec![inferred(plain())]).await.remove(0).0;
    let status = async || stored(&svc, &id).await.frontmatter.status();
    assert_eq!(status().await, Some(MemoryStatus::Candidate));

    let mut task = plain();
    task.origin = Some(MemoryOrigin::Explicit);
    task.scope = Some("task".to_owned());
    for op in [inferred(plain()), plain(), task] {
        assert_kept(&svc, op, &id).await;
        assert_eq!(status().await, Some(MemoryStatus::Candidate));
    }

    let mut said = plain();
    said.origin = Some(MemoryOrigin::Explicit);
    for before in [MemoryStatus::Candidate, MemoryStatus::Dormant] {
        set_status(&svc, &id, before).await;
        assert_kept(&svc, said.clone(), &id).await;
        let kept = stored(&svc, &id).await.frontmatter;
        assert_eq!(kept.status(), Some(MemoryStatus::Active));
        assert_eq!(kept.origin(), Some(MemoryOrigin::Explicit));
        assert!(kept.get("confirmedAt").is_some());
    }
}

#[tokio::test]
async fn a_memory_said_again_has_its_new_standing_in_the_rest_of_the_batch() {
    let dir = temp_dir("superaligned-repeat-standing-");
    let svc = open_service(&dir);
    let out = apply_ops(
        &svc,
        vec![
            BatchOp::Write(inferred(redis_since_april())),
            BatchOp::Write(redis_since_april()),
            BatchOp::Write(inferred(session_store("postgres", CHANGE_AT, EXPLICIT))),
        ],
    )
    .await;
    let BatchOpResult::Written { id, .. } = &out.results[0] else {
        panic!("expected Written, got {:?}", out.results[0]);
    };
    assert_open(&svc, id).await;
}

#[tokio::test]
async fn correcting_a_memory_to_a_text_that_is_already_known_retires_it() {
    let dir = temp_dir("superaligned-correct-known-");
    let svc = open_service(&dir);
    let texts = [
        "API listens on 8080",
        "API listens on 8787",
        "API listens on 9000",
    ];
    let known = async |text| {
        write_ids(&svc, vec![BatchWriteOp::new(text, "fact")])
            .await
            .remove(0)
            .0
    };
    let (x, y, z) = (
        &known(texts[0]).await,
        &known(texts[1]).await,
        &known(texts[2]).await,
    );
    let run = async |op: BatchWriteOp| {
        let mut out = apply_ops(&svc, vec![BatchOp::Write(op)]).await;
        serde_json::to_value(out.results.remove(0)).unwrap_or_else(|e| panic!("{e}"))
    };

    let explicit = MemoryOrigin::Explicit;
    assert_eq!(
        run(correction(texts[1], x, explicit)).await,
        serde_json::json!({"kind": "deduplicated", "kept_id": y, "superseded_ids": [x]})
    );
    let old = stored(&svc, x).await.frontmatter;
    assert_eq!(old.superseded_by(), Some(y.as_str()));
    assert_eq!(
        old.supersession_cause(),
        Some(SupersessionCause::Correction)
    );
    assert!(old.invalid_at().is_some());
    assert_open(&svc, y).await;

    for (text, old, kept) in [(texts[1], y, y), (texts[1], x, y)] {
        assert_eq!(
            run(correction(text, old, explicit)).await,
            serde_json::json!({"kind": "deduplicated", "kept_id": kept})
        );
    }
    assert_eq!(
        run(correction(texts[2], x, MemoryOrigin::Inferred)).await,
        serde_json::json!({"kind": "deduplicated", "kept_id": z})
    );
    for id in [y, z] {
        assert_open(&svc, id).await;
    }
    assert_eq!(
        run(correction(texts[2], x, explicit)).await,
        serde_json::json!({"kind": "deduplicated", "kept_id": z, "superseded_ids": [y]})
    );
}

fn tagged(mut op: BatchWriteOp, tags: &[&str]) -> BatchWriteOp {
    op.tags = Some(tags.iter().map(|tag| (*tag).to_owned()).collect());
    op
}

async fn place(svc: &MemoryService<PostgresStorage>, id: &str) -> [Value; 3] {
    let fm = stored(svc, id).await.frontmatter;
    ["tags", "entityRef", "workspace"].map(|k| fm.get(k).cloned().unwrap_or_default())
}

#[tokio::test]
async fn a_correction_keeps_only_the_space_of_the_old_memory() {
    let dir = temp_dir("superaligned-correct-tags-");
    let svc = open_service(&dir);
    let plain = || correction("", "", MemoryOrigin::Explicit);
    let [mut placed, mut about, mut direct] = [plain(), plain(), plain()];
    placed.workspace = Some("billing".to_owned());
    about.entity_ref = Some("project:office".to_owned());
    direct.supersession_cause = Some(SupersessionCause::Direct);
    let scoped = |scope: &str| {
        let mut op = plain();
        op.scope = Some(scope.to_owned());
        op
    };
    let both = &["office", "space:a"][..];
    let task = &["office", "task:pr#84"][..];
    let all = &["office", "space:a", "task:pr#84"][..];
    let space = &["space:a"][..];
    for (n, (old_tags, mut op, expected)) in [
        (both, plain(), space),
        (both, placed, space),
        (both, about, space),
        (both, scoped("user"), space),
        (both, tagged(plain(), &["hours"]), &["hours", "space:a"]),
        (both, tagged(plain(), &[]), space),
        (
            both,
            tagged(plain(), &["hours", "space:b"]),
            &["hours", "space:b"],
        ),
        (both, direct, &[]),
        (&["office"], plain(), &[]),
        (&["office"], tagged(plain(), &["hours"]), &["hours"]),
        (task, plain(), &[]),
        (task, scoped("user"), &[]),
        (task, scoped("workspace"), &[]),
        (task, scoped("org"), &[]),
        (all, plain(), space),
        (all, scoped("user"), space),
        (all, scoped("task"), space),
    ]
    .into_iter()
    .enumerate()
    {
        let old = BatchWriteOp::new(&format!("Office {n} opens at eight"), "fact");
        let old = write_ids(&svc, vec![tagged(old, old_tags)])
            .await
            .remove(0)
            .0;
        op.content = format!("Office {n} opens at nine");
        op.supersedes = vec![old.clone()];
        let ends = op.scope.as_deref() == Some("task");
        let (new, replaced) = write_ids(&svc, vec![op]).await.remove(0);
        assert_eq!(replaced, [old]);
        let fm = stored(&svc, &new).await.frontmatter;
        let tags = fm
            .get("tags")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        assert_eq!(tags, serde_json::json!(expected), "{n}");
        assert_eq!(fm.invalid_at().is_some(), ends, "{n}");
    }
}

#[tokio::test]
async fn a_second_correction_replaces_the_first_one_in_its_new_space() {
    let (correct, direct) = (SupersessionCause::Correction, SupersessionCause::Direct);
    for (old_tags, new_tags, cause) in [
        (&[][..], &["space:b"][..], correct),
        (&[], &["space:b"], direct),
        (&["space:a"], &["space:b"], correct),
        (&["space:a"], &[], direct),
    ] {
        let dir = temp_dir("superaligned-correct-moved-");
        let svc = open_service(&dir);
        let write = |text: &str, old: &str, tags: &[&str]| {
            let mut op = correction(text, old, MemoryOrigin::Explicit);
            op.supersession_cause = Some(cause);
            tagged(op, tags)
        };
        let old = tagged(BatchWriteOp::new("Office opens at seven", "fact"), old_tags);
        let old = write_ids(&svc, vec![old]).await.remove(0).0;

        let op = write("Office opens at eight", &old, new_tags);
        let (first, replaced) = write_ids(&svc, vec![op.clone()]).await.remove(0);
        assert_eq!(replaced, std::slice::from_ref(&old));
        let retired = stored(&svc, &old).await;
        let again = apply_ops(&svc, vec![BatchOp::Write(op)]).await;
        assert_eq!(again.results, [kept(&first)]);
        assert_eq!(stored(&svc, &old).await, retired);

        let op = write("Office opens at nine", &old, new_tags);
        let (second, replaced) = write_ids(&svc, vec![op]).await.remove(0);
        assert_eq!(replaced, [first]);
        assert_open(&svc, &second).await;

        let op = write("Office opens at ten", &second, &["space:c"]);
        let away = write_ids(&svc, vec![op]).await.remove(0).0;
        let op = write("Office opens at eleven", &away, new_tags);
        let back = write_ids(&svc, vec![op]).await.remove(0).0;
        let op = write("Office opens at noon", &old, new_tags);
        let (last, replaced) = write_ids(&svc, vec![op]).await.remove(0);
        assert_eq!(replaced, [second]);
        assert_open(&svc, &back).await;
        assert_open(&svc, &last).await;
    }
}

#[tokio::test]
async fn a_correction_leaves_a_later_version_of_another_space_alone() {
    let explicit = MemoryOrigin::Explicit;
    for versions in [1, 2] {
        let dir = temp_dir("superaligned-correct-space-");
        let svc = open_service(&dir);
        let mut first = BatchWriteOp::new("Billing listens on 8080", "fact");
        first.entity_ref = Some("service:billing".to_owned());
        let first = in_workspace(tagged(first, &["space:a"]), "billing");
        let named = write_ids(&svc, vec![first]).await.remove(0).0;
        let own = place(&svc, &named).await;
        let mut last = named.clone();
        if versions == 2 {
            let op = correction("Billing listens on 8081", &named, explicit);
            last = write_ids(&svc, vec![op]).await.remove(0).0;
        }
        let mut other = BatchWriteOp::new("Shop listens on 9000", "fact");
        other.entity_ref = Some("service:shop".to_owned());
        other.supersedes = vec![last.clone()];
        let other = in_workspace(tagged(other, &["space:b", "shop"]), "shop");
        let (other, replaced) = write_ids(&svc, vec![other]).await.remove(0);
        assert_eq!(replaced, std::slice::from_ref(&last));
        let untouched = stored(&svc, &other).await;

        let conflict = retract(&svc, &last).await.unwrap_err().to_string();
        for text in ["Billing listens on 8082", "Billing listens on 8083"] {
            let op = correction(text, &named, explicit);
            let (new, replaced) = write_ids(&svc, vec![op]).await.remove(0);
            assert_eq!(replaced, std::slice::from_ref(&last), "{versions}");
            assert_eq!(place(&svc, &new).await, own);
            assert_open(&svc, &new).await;
            assert_eq!(stored(&svc, &other).await, untouched);
            last = new;
        }
        assert!(!conflict.contains(&other), "{conflict}");
    }
}

#[tokio::test]
async fn a_key_or_an_equal_claim_replaces_only_inside_one_space() {
    for (value, condition, same_claim) in [
        ("postgres", EXPLICIT, false),
        ("redis", EXPLICIT, true),
        ("redis", WriteCondition::Always, true),
        ("redis", WriteCondition::IfAbsentByHash, true),
    ] {
        let dir = temp_dir("superaligned-replace-space-");
        let svc = open_service(&dir);
        let write = |tags: &[&str], mut op: BatchWriteOp| {
            op.content = format!("{} for {tags:?}", op.content);
            tagged(op, tags)
        };
        let old = write_ids(
            &svc,
            vec![
                write(&["space:a"], redis_since_april()),
                write(&["space:b"], redis_since_april()),
                write(&["checkout"], redis_since_april()),
            ],
        )
        .await;
        let newer = write(
            &["space:b", "checkout"],
            session_store(value, CHANGE_AT, condition),
        );
        let (new, replaced) = write_ids(&svc, vec![newer]).await.remove(0);
        assert_eq!(replaced, std::slice::from_ref(&old[1].0), "{value}");
        assert_open(&svc, &old[0].0).await;
        assert_open(&svc, &old[2].0).await;
        let fm = stored(&svc, &new).await.frontmatter;
        let linked: Vec<&str> = link_targets(fm.get("links")).collect();
        let expected: &[&str] = if same_claim { &[&old[1].0] } else { &[] };
        assert_eq!(linked, expected, "{value}");
    }
}

#[tokio::test]
async fn the_same_text_is_kept_once_for_each_space() {
    let spaces: [&[&str]; 3] = [&["space:a", "office"], &["space:b"], &["office"]];
    for (condition, closed) in [
        (WriteCondition::Always, false),
        (WriteCondition::IfAbsentByHash, false),
        (WriteCondition::IfAbsentByHash, true),
    ] {
        let dir = temp_dir("superaligned-same-text-");
        let svc = open_service(&dir);
        let write = |tags: &[&str]| {
            let mut op = BatchWriteOp::new("Invoices go out on the last Friday", "fact");
            op.condition = condition.clone();
            op.valid_at = closed.then(|| "2026-04-01T00:00:00.000Z".to_owned());
            op.invalid_at = closed.then(|| CHANGE_AT.to_owned());
            tagged(op, tags)
        };
        let mut ids = Vec::new();
        for tags in spaces {
            ids.push(write_ids(&svc, vec![write(tags)]).await.remove(0).0);
        }
        for (tags, id) in spaces.into_iter().zip(&ids) {
            assert_kept(&svc, write(tags), id).await;
        }
        assert_kept(&svc, write(&["space:a", "draft"]), &ids[0]).await;
        assert_kept(&svc, write(&[]), &ids[2]).await;

        let access = Access::full("tester");
        let graph = GraphName::default();
        let found = crate::memory::service::recall(
            &svc,
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &crate::memory::service::RecallIn {
                prompt: Some(Value::String("when do invoices go out".to_owned())),
                workspace: None,
                with_memories: true,
                overrides: crate::memory::service::RecallOverrides::default(),
                session_key: None,
                as_of: closed.then(|| "2026-04-15T00:00:00.000Z".to_owned()),
                principal: None,
                agent: None,
                agent_id: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let mut found: Vec<String> = found
            .memories
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.id)
            .collect();
        found.sort();
        ids.sort();
        assert_eq!(found, ids, "closed: {closed}");
    }
}

#[tokio::test]
async fn a_batch_keeps_the_copies_of_each_space_apart() {
    let dir = temp_dir("superaligned-same-text-batch-");
    let svc = open_service(&dir);
    let write = |tags: &[&str]| {
        let mut op = BatchWriteOp::new("Invoices go out on the last Friday", "fact");
        op.valid_at = Some("2026-04-01T00:00:00.000Z".to_owned());
        BatchOp::Write(tagged(op, tags))
    };
    let out = apply_ops(
        &svc,
        vec![
            write(&["space:a"]),
            write(&["space:b"]),
            write(&["space:a"]),
            write(&["space:b"]),
        ],
    )
    .await;
    let [
        BatchOpResult::Written { id: a, .. },
        BatchOpResult::Written { id: b, .. },
        BatchOpResult::Deduplicated { kept_id: again, .. },
        BatchOpResult::Deduplicated {
            kept_id: b_again, ..
        },
    ] = &out.results[..]
    else {
        panic!("{:?}", out.results);
    };
    assert_eq!([again, b_again], [a, b]);

    let out = apply_ops(
        &svc,
        vec![
            BatchOp::Retract(BatchRetractOp::new(a, SupersessionCause::Correction)),
            write(&["space:b"]),
            write(&["space:a"]),
        ],
    )
    .await;
    assert_eq!(out.results[1], kept(b));
    assert!(
        matches!(&out.results[2], BatchOpResult::Written { id, .. } if id != a),
        "{:?}",
        out.results[2]
    );
}

#[tokio::test]
async fn a_correction_to_a_text_of_another_space_is_written_for_its_own() {
    let dir = temp_dir("superaligned-correct-text-");
    let svc = open_service(&dir);
    let known = async |text: &str, space: &str| {
        write_ids(
            &svc,
            vec![tagged(BatchWriteOp::new(text, "fact"), &[space])],
        )
        .await
        .remove(0)
        .0
    };
    let text = "API listens on 8787";
    let other = known(text, "space:a").await;
    let old = known("API listens on 8080", "space:b").await;
    let op = correction(text, &old, MemoryOrigin::Explicit);
    let (new, replaced) = write_ids(&svc, vec![op]).await.remove(0);
    assert_eq!(replaced, [old]);
    assert_eq!(place(&svc, &new).await[0], serde_json::json!(["space:b"]));
    assert_open(&svc, &other).await;
}
