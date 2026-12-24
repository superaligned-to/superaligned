#![recursion_limit = "256"]

use serde_json::json;
use superaligned_engine::core::access::{
    Access, Actor, CatalogScopes, Erase, Grants, GraphName, Scope, Scopes,
};
use superaligned_engine::core::temporal::iso_instant;
use superaligned_engine::service::service::{
    ApplyRequest, BatchOp, BatchOpResult, BatchWriteOp, Clock,
};
use superaligned_engine::store::port::{MemoryPatch, StorageLike};
use superaligned_tests::recall_bench::open_bench;
use superaligned_tests::temp_dir;

const NS: &str = "team";
const T0_MS: f64 = 1_790_000_000_000.0;

fn access_with(scopes: &[Scope]) -> Access {
    let mut set = Scopes::from_bits(0);
    for s in scopes {
        set = set.with(*s);
    }
    let graph = GraphName::parse(NS).unwrap_or_else(|| panic!("valid graph name"));
    Access {
        actor: Actor {
            principal: "tok-test".to_owned(),
            token: "tok-test".to_owned(),
            on_behalf_of: None,
        },
        grants: Grants::new(Scopes::from_bits(0), vec![(graph, set)]),
        catalog: CatalogScopes::from_bits(0),
        delegate: false,
    }
}

#[tokio::test]
async fn memory_service_erase_node_requires_erase_scope_and_leaves_tombstone() {
    let dir = temp_dir("memory-service-erase-node-");
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let bench = open_bench(dir.path(), NS, Clock::fixed(&t0, T0_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let graph = bench.graph();
    let full = bench.access();

    let written = bench
        .svc
        .apply_batch(
            Some(full.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(BatchWriteOp::new(
                    "sensitive fact to erase",
                    "fact",
                ))],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let mut patch = MemoryPatch::new();
    patch.set("updated", iso_instant(T0_MS + 1000.0).unwrap_or_default());
    bench
        .storage
        .update_memory(&id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let no_erase = access_with(&[Scope::Read, Scope::Write, Scope::Lifecycle]);
    assert!(no_erase.permit::<Erase>(&graph).is_err());

    let before_erase_rev = bench
        .storage
        .revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let erased = bench
        .svc
        .erase_node(full.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &id)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(erased);

    let rev = bench
        .storage
        .revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        bench
            .storage
            .tombstone(&id)
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        Some(before_erase_rev + 1)
    );
    for r in 0..=rev {
        let at_r = bench
            .storage
            .nodes_at(Some(r))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(at_r.iter().all(|n| n.id != id), "rev {r}");
    }

    let again = bench
        .svc
        .erase_node(full.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &id)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(!again);
}

#[tokio::test]
async fn erase_node_scrubs_all_versions() {
    use std::sync::Arc;

    use superaligned_engine::core::compat::Env;
    use superaligned_engine::service::config::parse_config;
    use superaligned_engine::service::service::{MemoryService, ServiceDeps};

    let dir = temp_dir("memory-service-erase-complete-");
    let storage = Arc::new(dir.storage());
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::fixed(&t0, T0_MS);
    let svc = MemoryService::open_graph(deps, NS).unwrap_or_else(|e| panic!("{e}"));

    let access = access_with(&[Scope::Read, Scope::Write, Scope::Erase, Scope::Lifecycle]);
    let graph = GraphName::parse(NS).unwrap_or_else(|| panic!("valid graph name"));
    let secret = "ERASE_SECRET_TOKEN_987654";

    let mut op = BatchWriteOp::new(&format!("Primary claim {secret}"), "fact");
    op.session_key = Some("s-erase".to_owned());
    let written = svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("s-erase".to_owned()),
                agent: None,
                operations: vec![BatchOp::Write(op)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let mut patch = MemoryPatch::new();
    patch.set(
        "updated",
        json!(iso_instant(T0_MS + 1000.0).unwrap_or_default()),
    );
    storage
        .update_memory(&id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert!(
        svc.erase_node(access.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &id)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message()))
    );

    assert!(
        storage
            .node_versions(&id)
            .await
            .unwrap_or_default()
            .is_empty()
    );
}
