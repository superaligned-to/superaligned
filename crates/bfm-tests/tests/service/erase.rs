#![recursion_limit = "256"]

use bfm_core::access::{
    Access, Actor, CatalogScopes, Erase, Grants, GraphName, Lifecycle, Scope, Scopes,
};
use bfm_core::temporal::iso_instant;
use bfm_service::audit::{AUDIT_TAIL, read_audit_tail};
use bfm_service::correction::ledger::{CorrectionEvent, correction_id, write_correction};
use bfm_service::service::{Clock, ConfirmRequest, PurgeRequest, WriteRequest};
use bfm_store::port::{MemoryPatch, StorageLike};
use bfm_tests::recall_bench::{open_bench, open_service};
use bfm_tests::temp_dir;
use serde_json::{Value, json};

const NS: &str = "team";
const T0_MS: f64 = 1_790_000_000_000.0;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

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
async fn purge_requires_erase_scope_writes_audit_and_erases_all_versions_while_forget_keeps_status()
{
    let dir = temp_dir("memory-service-erase-");
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let bench = open_bench(dir.path(), NS, "hash", 8, Clock::fixed(&t0, T0_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let graph = bench.graph();
    let full = bench.access();

    // Write and update a memory to create multiple versions.
    let mut w1 = WriteRequest::new("secret version 1", "fact");
    w1.entity_ref = Some("person:ann".to_owned());
    let created = bench
        .svc
        .write(full.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &w1)
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let id = created.id.clone();

    let mut patch = MemoryPatch::new();
    patch.set("updated", iso_instant(T0_MS + 1000.0).unwrap_or_default());
    bench
        .storage
        .update_memory(&id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Forget stays a status change (keeps open row with status = forgotten, writes audit).
    bench
        .svc
        .forget(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &json!(id),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let forgotten = bench
        .storage
        .get_memory_by_id(&id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("forgotten memory should remain as a status change"));
    assert_eq!(
        forgotten.frontmatter.get("status").and_then(Value::as_str),
        Some("forgotten")
    );

    // Confirm for purge.
    let confirmed = bench
        .svc
        .confirm(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &ConfirmRequest { ids: json!([id]) },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(confirmed, 1);

    // Advance clock past 30-day minimum purge window on a fresh service handle over the same store/dir.
    let later_ms = T0_MS + 40.0 * DAY_MS;
    let later = iso_instant(later_ms).unwrap_or_default();
    let svc_later = open_service(
        dir.path(),
        bench.storage.clone(),
        bench.embeddings.clone(),
        Clock::fixed(&later, later_ms),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    // A token without Scope::Erase cannot obtain Permit<Erase>.
    let no_erase = access_with(&[Scope::Read, Scope::Write, Scope::Lifecycle]);
    assert!(no_erase.permit::<Erase>(&graph).is_err());

    let dry = svc_later
        .purge(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &PurgeRequest {
                window_days: Some(30.0),
                apply: false,
                expect: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert_eq!(dry.purged.len(), 1);
    assert_eq!(dry.purged[0].id, id);

    let before_purge_rev = bench
        .storage
        .revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let applied = svc_later
        .purge(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &PurgeRequest {
                window_days: Some(30.0),
                apply: true,
                expect: Some(1.0),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(applied.applied);
    assert_eq!(applied.purged.len(), 1);

    // Erased node is absent at every revision, and a content-free tombstone remains.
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
        Some(before_purge_rev + 1)
    );
    for r in 0..=rev {
        let at_r = bench
            .storage
            .nodes_at(Some(r))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            at_r.iter().all(|n| n.id != id),
            "erased node {id} appeared at revision {r}"
        );
    }

    // Audit trail recorded memory.forget and memory.purge.
    let audit = read_audit_tail(&dir.path().to_string_lossy(), AUDIT_TAIL)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let keys: Vec<&str> = audit
        .iter()
        .filter_map(|e| e.get("key").and_then(Value::as_str))
        .collect();
    assert!(keys.contains(&"memory.forget"), "{keys:?}");
    assert!(keys.contains(&"memory.purge"), "{keys:?}");
}

#[tokio::test]
async fn correction_undo_works_under_versioned_storage() {
    let dir = temp_dir("memory-service-undo-");
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let bench = open_bench(dir.path(), NS, "hash", 8, Clock::fixed(&t0, T0_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let graph = bench.graph();
    let full = bench.access();

    let old = bench
        .svc
        .write(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &WriteRequest::new("office is in London", "fact"),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let new = bench
        .svc
        .write(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &WriteRequest::new("office moved to Berlin", "fact"),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));

    let mut patch = MemoryPatch::new();
    patch.set("status", "superseded");
    patch.set("supersededBy", new.id.clone());
    patch.set("supersededAt", t0.clone());
    patch.set("invalid_at", t0.clone());
    patch.set("updated", t0.clone());
    bench
        .storage
        .update_memory(&old.id, &patch, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let event = CorrectionEvent {
        at: t0.clone(),
        namespace: NS.to_owned(),
        kind: "applied".to_owned(),
        trigger: "fact_update".to_owned(),
        polarity: Some("update".to_owned()),
        superseded_id: Some(old.id.clone()),
        successor_id: Some(new.id.clone()),
        previous_status: Some("active".to_owned()),
        token_id: Some("tok-test".to_owned()),
        ..CorrectionEvent::default()
    };
    let cid = correction_id(&event);
    let written = write_correction(dir.path(), &event).await;
    assert!(written.written, "{:?}", written.reason);

    let outcome = bench
        .svc
        .undo_correction(
            full.permit::<Lifecycle>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            &json!(cid),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    assert!(outcome.undone);

    let restored = bench
        .storage
        .get_memory_by_id(&old.id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("restored memory missing"));
    assert_eq!(
        restored.frontmatter.get("status").and_then(Value::as_str),
        Some("active")
    );
    assert_eq!(restored.frontmatter.get("supersededBy"), None);

    let audit = read_audit_tail(&dir.path().to_string_lossy(), AUDIT_TAIL)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        audit
            .iter()
            .any(|e| e.get("key").and_then(Value::as_str) == Some("correction.undo")),
        "{audit:?}"
    );
}

#[tokio::test]
async fn memory_service_erase_node_requires_erase_scope_leaves_tombstone_and_writes_audit() {
    let dir = temp_dir("memory-service-erase-node-");
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let bench = open_bench(dir.path(), NS, "hash", 8, Clock::fixed(&t0, T0_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let graph = bench.graph();
    let full = bench.access();

    let created = bench
        .svc
        .write(
            full.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &WriteRequest::new("sensitive fact to erase", "fact"),
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let id = created.id.clone();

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

    let audit = read_audit_tail(&dir.path().to_string_lossy(), AUDIT_TAIL)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        audit
            .iter()
            .any(|e| e.get("key").and_then(Value::as_str) == Some("node.erase")),
        "{audit:?}"
    );
}
