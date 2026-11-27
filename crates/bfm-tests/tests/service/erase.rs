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

#[tokio::test]
async fn erase_node_scrubs_all_version_turns_vectors_ledgers_and_logs() {
    use std::sync::Arc;

    use bfm_core::compat::Env;
    use bfm_core::search::port::SearchHit;
    use bfm_core::source_turn::SourceTurn;
    use bfm_service::audit::{AuditEntry, append_audit_strict};
    use bfm_service::config::parse_config;
    use bfm_service::correction::ledger::{CorrectionSnapshot, read_corrections};
    use bfm_service::ingest_log::{LogEntry, append_log_entry, read_log};
    use bfm_service::recall::log::{
        RecallLogEntry, RecallParams, RecordedWalk, append_recall_entry, read_recall_log,
    };
    use bfm_service::service::{MemoryService, ServiceDeps};
    use bfm_service::sources;
    use bfm_store::registry::vector_store_at;
    use bfm_store::vectors::{Owner, SpaceHeader as DbSpace, VectorRow};

    let dir = temp_dir("memory-service-erase-complete-");
    let storage = Arc::new(dir.storage());
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let t0 = iso_instant(T0_MS).unwrap_or_default();
    let cfg = parse_config(
        &json!({
            "data_dir": dir.path(),
            "storage_driver": "postgres",
            "database_url": dir.database_url(),
            "embedding_driver": "none",
        }),
        &Env::new(),
        "/nonexistent-home",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::fixed(&t0, T0_MS);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    assert!(svc.embeddings().is_none());

    let access = access_with(&[Scope::Read, Scope::Write, Scope::Erase, Scope::Lifecycle]);
    let graph = GraphName::parse(NS).unwrap_or_else(|| panic!("valid graph name"));
    let secret = "ERASE_SECRET_TOKEN_987654";

    // Seed two source turns across two embedding spaces.
    let turn_v1 = sources::turn_id("obs-v1");
    let turn_v2 = sources::turn_id("obs-v2");
    sources::append(
        dir.path(),
        NS,
        &[
            SourceTurn {
                id: turn_v1.clone(),
                namespace: NS.to_owned(),
                session_key: "s-erase".to_owned(),
                pos: 0,
                role: "user".to_owned(),
                at: t0.clone(),
                text: format!("v1 saw {secret}"),
            },
            SourceTurn {
                id: turn_v2.clone(),
                namespace: NS.to_owned(),
                session_key: "s-erase".to_owned(),
                pos: 1,
                role: "user".to_owned(),
                at: t0.clone(),
                text: format!("v2 updated {secret}"),
            },
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let mut req = WriteRequest::new(&format!("Primary claim {secret}"), "fact");
    req.session_key = Some("s-erase".to_owned());
    let written = svc
        .write(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let id = written.id;

    // Version 1 holds turn_v1; Version 2 replaces sourceTurnIds with turn_v2 only.
    let mut p1 = MemoryPatch::new();
    p1.set("sourceTurnIds", json!([turn_v1]));
    p1.set("updated", json!(t0));
    storage
        .update_memory(&id, &p1, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let mut p2 = MemoryPatch::new();
    p2.set("sourceTurnIds", json!([turn_v2]));
    p2.set(
        "updated",
        json!(iso_instant(T0_MS + 1000.0).unwrap_or_default()),
    );
    storage
        .update_memory(&id, &p2, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Seed node and turn vectors in two different spaces while embedding_driver = "none".
    let db = vector_store_at(dir.path()).unwrap_or_else(|| panic!("vector store bound"));
    for space_id in ["space-a", "space-b"] {
        let sp = DbSpace {
            id: space_id.to_owned(),
            model: "m".to_owned(),
            dimensions: 3,
            revision: None,
        };
        db.upsert(
            &sp,
            vec![
                VectorRow {
                    owner: Owner::Node,
                    space_id: space_id.to_owned(),
                    hash: Some(format!("hn-{space_id}")),
                    memory_id: id.clone(),
                    v: vec![1.0, 0.0, 0.0],
                },
                VectorRow {
                    owner: Owner::Turn,
                    space_id: space_id.to_owned(),
                    hash: Some(format!("ht1-{space_id}")),
                    memory_id: turn_v1.clone(),
                    v: vec![0.0, 1.0, 0.0],
                },
                VectorRow {
                    owner: Owner::Turn,
                    space_id: space_id.to_owned(),
                    hash: Some(format!("ht2-{space_id}")),
                    memory_id: turn_v2.clone(),
                    v: vec![0.0, 0.0, 1.0],
                },
            ],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    }

    // Seed corrections.jsonl with detected, unresolved, and applied rows mentioning id/secret.
    let mut detected = CorrectionEvent::default();
    detected.at = t0.clone();
    detected.namespace = NS.to_owned();
    detected.kind = "detected".to_owned();
    detected.trigger = "explicit-correction".to_owned();
    detected.session_key = Some("s-erase".to_owned());
    detected.target_hint = Some(format!("Actually {secret}"));
    detected.proposal = Some(format!("Use {secret}"));
    write_correction(dir.path(), &detected).await;

    let mut unresolved = CorrectionEvent::default();
    unresolved.at = t0.clone();
    unresolved.namespace = NS.to_owned();
    unresolved.kind = "unresolved".to_owned();
    unresolved.trigger = "was-wrong".to_owned();
    unresolved.target_hint = Some("unrelated text".to_owned());
    unresolved.reason = Some(format!("matched {secret}"));
    unresolved.target_key = Some(format!("{NS}\0ent\0{secret}"));
    unresolved.previous = Some(CorrectionSnapshot {
        status: Some("active".to_owned()),
        superseded_by: Some(id.clone()),
        ..CorrectionSnapshot::default()
    });
    write_correction(dir.path(), &unresolved).await;

    let mut applied = CorrectionEvent::default();
    applied.at = t0.clone();
    applied.namespace = NS.to_owned();
    applied.kind = "applied".to_owned();
    applied.trigger = "explicit-correction".to_owned();
    applied.superseded_id = Some(id.clone());
    applied.target_hint = Some("applied hint".to_owned());
    applied.proposal = Some("applied proposal".to_owned());
    applied.reason = Some("applied reason".to_owned());
    applied.target_key = Some(format!("{NS}\0k\0v"));
    applied.previous = Some(CorrectionSnapshot {
        status: Some("active".to_owned()),
        ..CorrectionSnapshot::default()
    });
    write_correction(dir.path(), &applied).await;

    // Seed recall-log.jsonl, ingest-log.jsonl, and audit.jsonl referencing id and secret.
    append_recall_entry(
        dir.path(),
        &RecallLogEntry {
            at: t0.clone(),
            seq: 1,
            token_id: "tok-test".to_owned(),
            namespace: NS.to_owned(),
            session_key: Some("s-erase".to_owned()),
            context: Some(format!("Context holding {secret}")),
            context_hash: Some("ch1".to_owned()),
            prompt: Some(format!("Prompt holding {secret}")),
            prompt_hash: "ph1".to_owned(),
            params: RecallParams {
                budget_tokens: 100.0,
                limit: 5.0,
                max_hops: 1.0,
                beam_width: 5.0,
                min_score: 0.1,
                hop_decay: 0.5,
                mmr_lambda: 0.5,
            },
            seeds: vec![
                SearchHit {
                    id: id.clone(),
                    score: 0.9,
                },
                SearchHit {
                    id: "mem-keep".to_owned(),
                    score: 0.4,
                },
            ],
            selected_ids: vec![id.clone(), "mem-keep".to_owned()],
            walk: Some(vec![
                RecordedWalk {
                    id: id.clone(),
                    score: 0.9,
                    hops: 0.0,
                    from: None,
                },
                RecordedWalk {
                    id: "mem-keep".to_owned(),
                    score: 0.4,
                    hops: 1.0,
                    from: Some(id.clone()),
                },
            ]),
            scores: json!({ id.clone(): 0.9, "mem-keep": 0.4 }),
            packed_tokens: 10.0,
            truncated: false,
            latency_ms: 1.0,
        },
    )
    .await;

    append_log_entry(
        dir.path(),
        &LogEntry {
            at: t0.clone(),
            namespace: NS.to_owned(),
            session_key: "s-erase".to_owned(),
            observation_id: "obs-v1".to_owned(),
            stage: "observed".to_owned(),
            text: Some(format!("raw turn {secret}")),
            ..LogEntry::default()
        },
    )
    .await;
    append_log_entry(
        dir.path(),
        &LogEntry {
            at: t0.clone(),
            namespace: NS.to_owned(),
            session_key: "s-erase".to_owned(),
            observation_id: "obs-v2".to_owned(),
            stage: "persist".to_owned(),
            verdict: Some("written".to_owned()),
            memory_id: Some(id.clone()),
            text: Some(format!("Primary claim {secret}")),
            detail: Some(format!("wrote {id}")),
            ..LogEntry::default()
        },
    )
    .await;

    append_audit_strict(
        &dir.path().to_string_lossy(),
        &AuditEntry {
            at: t0.clone(),
            actor: access.actor.clone(),
            graph: NS.to_owned(),
            key: "memory.confirm".to_owned(),
            from: json!({ "ids": [id.clone()], "content": secret }),
            to: json!({ "confirmed": 1 }),
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert!(
        svc.erase_node(access.permit(&graph).unwrap_or_else(|e| panic!("{e}")), &id)
            .await
            .unwrap_or_else(|e| panic!("{}", e.message()))
    );

    // 1. Both closed-version turn_v1 and current-version turn_v2 are gone + all vectors deleted.
    let remaining_turns = sources::read(dir.path(), NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        remaining_turns.is_empty(),
        "orphan turns survived: {remaining_turns:?}"
    );
    for space_id in ["space-a", "space-b"] {
        assert_eq!(
            db.count(Owner::Node, space_id)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0,
            "node vectors remained in {space_id}"
        );
        assert_eq!(
            db.count(Owner::Turn, space_id)
                .await
                .unwrap_or_else(|e| panic!("{e}")),
            0,
            "turn vectors remained in {space_id}"
        );
    }

    // 2. Corrections ledger scrubbed across detected/unresolved/applied events & all sensitive fields.
    let corrections = read_corrections(dir.path())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(corrections.len(), 3);
    for c in &corrections {
        assert!(c.target_hint.is_none(), "{c:?}");
        assert!(c.proposal.is_none(), "{c:?}");
        assert!(c.reason.is_none(), "{c:?}");
        assert!(c.previous.is_none(), "{c:?}");
        assert!(c.target_key.is_none(), "{c:?}");
    }

    // 3. Recall log scrubbed of id and secret content while preserving unrelated ids.
    let recalls = read_recall_log(dir.path(), NS)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(recalls.len(), 1);
    let r = &recalls[0];
    assert!(r.context.is_none(), "{r:?}");
    assert!(r.prompt.is_none(), "{r:?}");
    assert!(r.seeds.iter().all(|h| h.id != id), "{r:?}");
    assert!(r.selected_ids.iter().all(|s| s != &id), "{r:?}");
    assert!(r.scores.get(&id).is_none(), "{r:?}");
    assert_eq!(r.selected_ids, vec!["mem-keep".to_owned()]);
    assert!(
        r.walk.as_ref().is_some_and(|w| w
            .iter()
            .all(|step| step.id != id && step.from.as_deref() != Some(&id))),
        "{r:?}"
    );

    // 4. Ingest log scrubbed of id and secret content.
    let ingest_entries = read_log(dir.path(), NS, 20)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ingest_entries.len(), 2);
    for entry in &ingest_entries {
        assert_ne!(entry.memory_id.as_deref(), Some(id.as_str()), "{entry:?}");
        assert_ne!(entry.kept_id.as_deref(), Some(id.as_str()), "{entry:?}");
        assert!(entry.text.is_none(), "{entry:?}");
        assert!(entry.detail.is_none(), "{entry:?}");
    }

    // 5. Audit log scrubbed of erased id and secret content while retaining node.erase.
    let audit = read_audit_tail(&dir.path().to_string_lossy(), AUDIT_TAIL)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        audit
            .iter()
            .any(|e| e.get("key").and_then(Value::as_str) == Some("node.erase")),
        "{audit:?}"
    );
    for entry in &audit {
        let raw_line = entry.to_string();
        assert!(
            !raw_line.contains(&id),
            "erased id leaked in audit: {raw_line}"
        );
        assert!(
            !raw_line.contains(secret),
            "erased secret leaked in audit: {raw_line}"
        );
    }
}
