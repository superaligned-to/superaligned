use std::sync::Arc;

use serde_json::{Value, json};

use crate::core::access::{Access, GraphName, Lifecycle, Read, Write};
use crate::core::compat::Env;
use crate::core::content_hash::sha256_hex;
use crate::core::graph::types::{Edge, Node};
use crate::core::rank::{Weights, boost};
use crate::core::types::{
    MemoryFile, MemoryFrontmatter, MemoryOrigin, MemoryStatus, SupersessionCause,
};
use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::service::config::parse_config;
use crate::service::service::{
    ApplyRequest, BatchAddNodeOp, BatchOp, BatchOpResult, BatchUpdateLifecycleOp, BatchWriteOp,
    Clock, ConsolidateOptions, ConsolidateReport, MemoryService, ServiceDeps, WriteCondition,
};
use crate::store::port::{MemoryEmbeddingRow, StorageLike};
use crate::store::testing::temp_dir;

#[test]
fn type_specific_decay_preserves_enduring_rules_while_fading_ephemeral_moments() {
    let created = "2026-01-01T00:00:00.000Z";
    let now_120d_ms = crate::core::temporal::parse_instant("2026-05-01T00:00:00.000Z")
        .unwrap_or_else(|| panic!("parse instant"));
    let mut principle_fm =
        MemoryFrontmatter::new("p1", "principle", created, created, "t", "default");
    principle_fm.set("importance", json!({ "score": 0.5 }));
    let principle = MemoryFile {
        locator: "p1".to_owned(),
        frontmatter: principle_fm,
        content: "Never print .env lines".to_owned(),
    };
    let mut moment_fm = MemoryFrontmatter::new("m1", "moment", created, created, "t", "default");
    moment_fm.set("importance", json!({ "score": 0.5 }));
    let moment = MemoryFile {
        locator: "m1".to_owned(),
        frontmatter: moment_fm,
        content: "Debug PID 59682 stall".to_owned(),
    };

    let typed = Weights {
        importance: 0.5,
        unscored: 0.35,
        recency: 0.3,
        recency_days: 30.0,
        undated: 0.5,
        mmr_lambda: 0.7,
        boosts: Vec::new(),
        type_decay: true,
    };
    let flat = Weights {
        type_decay: false,
        ..typed.clone()
    };

    let p_typed = boost(&principle, 1.0, now_120d_ms, &typed);
    let m_typed = boost(&moment, 1.0, now_120d_ms, &typed);
    assert!(
        p_typed > m_typed * 1.15,
        "enduring principle ({p_typed}) must clearly outrank 120d moment ({m_typed})"
    );

    let p_flat = boost(&principle, 1.0, now_120d_ms, &flat);
    let m_flat = boost(&moment, 1.0, now_120d_ms, &flat);
    assert!(
        (p_flat - m_flat).abs() < 1e-9,
        "when type_decay is disabled, both use flat 30d curve"
    );
}

#[tokio::test]
async fn explicit_vs_inferred_corroboration_supersession_and_contradictions() {
    let dir = temp_dir("memory-p2-learning-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let t1 = "2026-06-01T10:00:00.000Z";
    let t1_ms = crate::core::temporal::parse_instant(t1).unwrap_or_else(|| panic!("t1"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::moving(t1_ms, 1);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut explicit_op = BatchWriteOp::new(
        "Never print .env lines into terminal output or logs.",
        "principle",
    );
    explicit_op.origin = Some(MemoryOrigin::Explicit);
    explicit_op.scope = Some("user".to_owned());
    explicit_op.workspace = Some("superaligned".to_owned());
    explicit_op.condition = WriteCondition::Always;

    let mut inferred_op = BatchWriteOp::new(
        "User prefers compact bullet lists for architecture summaries.",
        "preference",
    );
    inferred_op.origin = Some(MemoryOrigin::Inferred);
    inferred_op.workspace = Some("superaligned".to_owned());
    inferred_op.session_key = Some("sess-1".to_owned());
    inferred_op.condition = WriteCondition::Always;

    let mut luca_old = BatchWriteOp::new("Luca is the Founding Engineer on superaligned.", "fact");
    luca_old.entity_ref = Some("person:luca".to_owned());
    luca_old.workspace = Some("superaligned".to_owned());
    luca_old.valid_at = Some("2026-01-01T00:00:00.000Z".to_owned());
    luca_old.condition = WriteCondition::Always;

    let res = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-1".to_owned()),
                agent: None,
                operations: vec![
                    BatchOp::Write(explicit_op),
                    BatchOp::Write(inferred_op),
                    BatchOp::Write(luca_old),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let BatchOpResult::Written {
        id: explicit_id, ..
    } = &res.results[0]
    else {
        panic!("expected written explicit");
    };
    let BatchOpResult::Written {
        id: inferred_id, ..
    } = &res.results[1]
    else {
        panic!("expected written inferred");
    };
    let BatchOpResult::Written {
        id: luca_old_id, ..
    } = &res.results[2]
    else {
        panic!("expected written luca_old");
    };

    let r_explicit = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Can I print .env lines into logs?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_explicit
            .result
            .included_memories
            .iter()
            .any(|m| m.id == *explicit_id)
    );

    let r_cand_hidden = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "compact bullet lists architecture summaries".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_cand_hidden.result.included_memories.is_empty(),
        "uncorroborated inferred candidate must stay out of default recall"
    );

    let promo = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-2".to_owned()),
                agent: None,
                operations: vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: inferred_id.clone(),
                    corroborate_session: Some("sess-2".to_owned()),
                    ..BatchUpdateLifecycleOp::default()
                })],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        promo.results[0],
        BatchOpResult::LifecycleUpdated {
            id: inferred_id.clone(),
            status: "active".to_owned(),
            corroborations: 2,
            changed: true,
        }
    );

    let r_cand_promoted = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "compact bullet lists architecture summaries".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_cand_promoted
            .result
            .included_memories
            .iter()
            .any(|m| m.id == *inferred_id)
    );

    let mut luca_new = BatchWriteOp::new(
        "Luca was offboarded from superaligned in May 2026.",
        "correction",
    );
    luca_new.origin = Some(MemoryOrigin::Explicit);
    luca_new.entity_ref = Some("person:luca".to_owned());
    luca_new.workspace = Some("superaligned".to_owned());
    luca_new.valid_at = Some("2026-05-15T00:00:00.000Z".to_owned());
    luca_new.supersedes = vec![luca_old_id.clone()];
    luca_new.supersession_cause = Some(SupersessionCause::Correction);

    let sup_res = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("sess-2".to_owned()),
                agent: None,
                operations: vec![BatchOp::Write(luca_new)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written {
        id: luca_new_id,
        superseded_ids,
    } = &sup_res.results[0]
    else {
        panic!("expected written luca_new");
    };
    assert_eq!(superseded_ids, std::slice::from_ref(luca_old_id));

    let r_now = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "What is Luca's role on superaligned?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_now
            .result
            .included_memories
            .iter()
            .any(|m| m.id == *luca_new_id),
        "new offboarding fact must be recalled"
    );
    assert!(
        r_now
            .result
            .included_memories
            .iter()
            .all(|m| m.id != *luca_old_id),
        "superseded Founding Engineer fact must be excluded from default recall"
    );

    let r_past = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "What is Luca's role on superaligned?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: Some("2026-03-01T00:00:00.000Z".to_owned()),
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_past
            .result
            .included_memories
            .iter()
            .any(|m| m.id == *luca_old_id),
        "as_of time-travel must return pre-supersession history"
    );
}

#[tokio::test]
async fn consolidation_merges_duplicates_promotes_candidates_links_contradictions_and_marks_dormant()
 {
    let dir = temp_dir("memory-p2-consolidate-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let now_iso = "2026-06-30T00:00:00.000Z";
    let now_ms = crate::core::temporal::parse_instant(now_iso).unwrap_or_else(|| panic!("now"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::moving(now_ms, 1);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut dup1 = BatchWriteOp::new(
        "Always run pnpm check:all before pushing TypeScript and Rust changes.",
        "principle",
    );
    dup1.workspace = Some("superaligned".to_owned());
    dup1.entity_ref = Some("project:superaligned".to_owned());

    let mut dup2 = BatchWriteOp::new(
        "Always run pnpm check:all before pushing Rust and TypeScript changes to main.",
        "principle",
    );
    dup2.workspace = Some("superaligned".to_owned());
    dup2.entity_ref = Some("project:superaligned".to_owned());

    let mut cand1 = BatchWriteOp::new(
        "Prefers terse single-line commit messages in git history.",
        "preference",
    );
    cand1.origin = Some(MemoryOrigin::Inferred);
    cand1.workspace = Some("superaligned".to_owned());
    cand1.session_key = Some("s-alpha".to_owned());

    let mut cand2 = BatchWriteOp::new(
        "Prefers terse single-line commit messages in git commits.",
        "preference",
    );
    cand2.origin = Some(MemoryOrigin::Inferred);
    cand2.workspace = Some("superaligned".to_owned());
    cand2.session_key = Some("s-beta".to_owned());

    let mut contra_a = BatchWriteOp::new(
        "Keep /team and /how-it-works routes published on the website.",
        "decision",
    );
    contra_a.workspace = Some("website".to_owned());
    contra_a.entity_ref = Some("project:website".to_owned());

    let mut contra_b = BatchWriteOp::new(
        "Never publish /team and /how-it-works routes; removed from the website.",
        "decision",
    );
    contra_b.workspace = Some("website".to_owned());
    contra_b.entity_ref = Some("project:website".to_owned());

    svc.apply_batch(
        Some(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
        ),
        Some(
            access
                .permit::<Lifecycle>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
        ),
        &ApplyRequest {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations: vec![
                BatchOp::Write(dup1),
                BatchOp::Write(dup2),
                BatchOp::Write(cand1),
                BatchOp::Write(cand2),
                BatchOp::Write(contra_a),
                BatchOp::Write(contra_b),
            ],
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let old_created = "2026-06-01T00:00:00.000Z";
    let mut old_fm = MemoryFrontmatter::new(
        "mem-old-moment",
        "moment",
        old_created,
        old_created,
        "write",
        "default",
    );
    old_fm.set("status", "active");
    old_fm.set("workspace", "superaligned");
    storage
        .write_memory(crate::core::types::MemoryWrite {
            frontmatter: old_fm,
            content: "Temporary debug PID 59682 stall on local branch.".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let first = svc
        .consolidate(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            ConsolidateOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(first.candidates_promoted, 1, "{first:?}");
    assert_eq!(first.candidates_merged, 1, "{first:?}");
    assert_eq!(first.duplicate_clusters_merged, 1, "{first:?}");
    assert_eq!(first.duplicates_superseded, 2, "{first:?}");
    assert_eq!(first.contradictions_linked, 1, "{first:?}");
    assert_eq!(first.dormant_marked, 1, "{first:?}");
    assert!(first.ops_applied > 0);
    assert!(names_a_change(&first), "{first:?}");

    let r_canon = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "pnpm check:all before pushing changes".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        r_canon.result.included_memories.len(),
        1,
        "consolidated canonical memory must replace both duplicates in default recall"
    );

    let r_contra = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "/team and /how-it-works routes website".to_owned(),
            )),
            workspace: Some("website".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        r_contra.result.included_memories.len(),
        1,
        "unresolved contradicting memories must not be silently injected side by side: {:?}",
        r_contra.memories
    );

    let r_dormant = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("PID 59682 stall local branch".to_owned())),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        r_dormant.result.included_memories.is_empty(),
        "expired ephemeral moment marked dormant must leave default recall"
    );

    let second = svc
        .consolidate(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            ConsolidateOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        second.ops_applied, 0,
        "consolidation must be idempotent: {second:?}"
    );
}

#[tokio::test]
async fn graph_stored_principal_anchors_first_person_cofounder_recall_end_to_end() {
    let dir = temp_dir("memory-issue9-principal-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let t1 = "2026-06-01T10:00:00.000Z";
    let t1_ms = crate::core::temporal::parse_instant(t1).unwrap_or_else(|| panic!("t1"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::moving(t1_ms, 1);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut alice_props = serde_json::Map::new();
    alice_props.insert("name".to_owned(), json!("Alice"));
    alice_props.insert("principal".to_owned(), json!(true));

    let mut alice_mem = BatchWriteOp::new("Alice drives product roadmap and fundraising.", "fact");
    alice_mem.entity_ref = Some("person:alice".to_owned());
    alice_mem.workspace = Some("openclaw:dm:main".to_owned());
    alice_mem.relations = vec![("cofounder_of".to_owned(), "company:acme".to_owned())];
    alice_mem.condition = WriteCondition::Always;

    let mut bob_mem =
        BatchWriteOp::new("Bob builds distributed storage and Rust internals.", "fact");
    bob_mem.entity_ref = Some("person:bob".to_owned());
    bob_mem.workspace = Some("openclaw:dm:main".to_owned());
    bob_mem.relations = vec![("cofounder_of".to_owned(), "company:acme".to_owned())];
    bob_mem.condition = WriteCondition::Always;

    let mut carol_mem = BatchWriteOp::new("Carol oversees visual design and onboarding.", "fact");
    carol_mem.entity_ref = Some("person:carol".to_owned());
    carol_mem.workspace = Some("openclaw:dm:main".to_owned());
    carol_mem.relations = vec![("cofounder_of".to_owned(), "company:acme".to_owned())];
    carol_mem.condition = WriteCondition::Always;

    let req = ApplyRequest {
        idempotency_key: None,
        session_key: Some("sess-principal".to_owned()),
        agent: None,
        operations: vec![
            BatchOp::AddNode(BatchAddNodeOp {
                ref_id: Some("p-alice".to_owned()),
                kind: "person".to_owned(),
                properties: alice_props,
                valid_at: None,
                invalid_at: None,
                provenance: serde_json::Map::new(),
                ..BatchAddNodeOp::default()
            }),
            BatchOp::Write(alice_mem),
            BatchOp::Write(bob_mem),
            BatchOp::Write(carol_mem),
        ],
    };
    let applied = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &req,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(applied.results.len(), 4);

    let dm_out = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("who are my co-founders".to_owned())),
            workspace: Some("openclaw:dm:main".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let contents: Vec<String> = dm_out
        .memories
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.content)
        .collect();
    assert!(
        contents.iter().any(|c| c.contains("Bob")),
        "expected Bob from graph-stored principal: {contents:?}"
    );
    assert!(
        contents.iter().any(|c| c.contains("Carol")),
        "expected Carol from graph-stored principal: {contents:?}"
    );

    let group_out = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("who are my co-founders".to_owned())),
            workspace: Some("openclaw:group:whatsapp:777".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        group_out.result.included_memories.is_empty(),
        "DM memories must not leak into group recall via graph principal: {:?}",
        group_out.memories
    );
}

#[tokio::test]
async fn consolidation_drops_untyped_legacy_entity_ref_under_strict_ontology() {
    let dir = temp_dir("memory-consolidate-legacy-entity-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let now_iso = "2026-06-30T00:00:00.000Z";
    let now_ms = crate::core::temporal::parse_instant(now_iso).unwrap_or_else(|| panic!("now"));

    let mut legacy_deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
    legacy_deps.clock = Clock::moving(now_ms, 1);
    let legacy_svc = MemoryService::open(legacy_deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut m1 = BatchWriteOp::new(
        "Deployments run via gitops reconciliation after CI finishes.",
        "fact",
    );
    m1.entity_ref = Some("agent_deployments".to_owned());
    m1.condition = WriteCondition::Always;
    let mut m2 = BatchWriteOp::new(
        "Deployments run via gitops reconciliation after CI finishes cleanly.",
        "fact",
    );
    m2.entity_ref = Some("agent_deployments".to_owned());
    m2.condition = WriteCondition::Always;

    legacy_svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: Some("legacy".to_owned()),
                agent: None,
                operations: vec![BatchOp::Write(m1), BatchOp::Write(m2)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let raw = include_str!("../../../../../docs/schemas/founder.yaml");
    let doc: crate::core::ontology::OntologyDocument =
        serde_yaml_ng::from_str(raw).unwrap_or_else(|e| panic!("{e}"));
    let compiled = Arc::new(
        crate::service::ontology::compile_document(&doc).unwrap_or_else(|e| panic!("{e}")),
    );
    assert!(compiled.vocab.fallback_entity().is_none());

    let mut strict_deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    strict_deps.clock = Clock::moving(now_ms + 1000.0, 1);
    strict_deps.ontology = Some((compiled, crate::core::ontology::GraphOntology::Unset));
    let strict_svc = MemoryService::open(strict_deps).unwrap_or_else(|e| panic!("{e}"));

    let report = strict_svc
        .consolidate(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            ConsolidateOptions {
                dry_run: false,
                limit: 50,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report.duplicate_clusters_merged, 1);
    assert_eq!(report.duplicates_superseded, 2);
}

#[tokio::test]
async fn consolidation_in_a_fresh_service_finds_vector_duplicates_from_postgres() {
    let dir = temp_dir("memory-consolidate-vectors-");
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": "http://127.0.0.1:9/v1",
                "model": "mock-embed-v1"
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let access = Access::full("local");
    let graph = GraphName::default();
    let writer = MemoryService::open(ServiceDeps::new(cfg.clone(), Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let mut a = BatchWriteOp::new("Production deploys go to Fly.io in Frankfurt.", "decision");
    a.workspace = Some("superaligned".to_owned());
    let mut b = BatchWriteOp::new(
        "Production deploys go to Fly.io in Frankfurt and roll out one machine at a time.",
        "decision",
    );
    b.workspace = Some("superaligned".to_owned());
    writer
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(a), BatchOp::Write(b)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let model = writer.embeddings().model_identity();
    let unit = crate::core::search::vector::encode_f16_le(&[0.6, 0.8, 0.0, 0.0])
        .unwrap_or_else(|| panic!("encode"));
    let rows: Vec<MemoryEmbeddingRow> = storage
        .list_pending_embeddings(&model, None, 10)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .map(|p| MemoryEmbeddingRow {
            node_id: p.node_id,
            content_hash: p.content_hash,
            model_id: model.clone(),
            dims: 4,
            vec: unit.clone(),
        })
        .collect();
    assert_eq!(rows.len(), 2);
    storage
        .upsert_memory_embeddings(&rows)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(writer);

    let fresh = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let report = fresh
        .consolidate(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            ConsolidateOptions {
                dry_run: true,
                ..ConsolidateOptions::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report.duplicate_clusters_merged, 1, "{report:?}");
}

#[tokio::test]
async fn procedure_from_one_observed_command_stays_hidden_until_corroborated() {
    let dir = temp_dir("memory-procedure-gate-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let t1 = "2026-12-17T10:00:00.000Z";
    let t1_ms = crate::core::temporal::parse_instant(t1).unwrap_or_else(|| panic!("t1"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.clock = Clock::moving(t1_ms, 1);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();
    let write = |session: &str, ops: Vec<BatchOp>| ApplyRequest {
        idempotency_key: None,
        session_key: Some(session.to_owned()),
        agent: Some("claude-code".to_owned()),
        operations: ops,
    };

    let mut observed = BatchWriteOp::new(
        "Worktree builds under /Users/rhighs/repos share the main checkout's cargo target dir via CARGO_TARGET_DIR=/Users/rhighs/repos/varco/target.",
        "procedure",
    );
    observed.confidence = Some(0.6);
    observed.workspace = Some("rhighs".to_owned());
    let mut stated = BatchWriteOp::new(
        "Run cargo clippy with CARGO_INCREMENTAL=0 before pushing varco worktrees.",
        "procedure",
    );
    stated.origin = Some(MemoryOrigin::Explicit);
    stated.workspace = Some("rhighs".to_owned());
    let mut briefed = BatchWriteOp::new(
        "Reviewer subagents remain read-only and never edit files.",
        "principle",
    );
    briefed.workspace = Some("rhighs".to_owned());
    briefed.tags = Some(vec!["role:reviewer".to_owned()]);

    let res = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &write(
                "sess-oct",
                vec![
                    BatchOp::Write(observed),
                    BatchOp::Write(stated),
                    BatchOp::Write(briefed),
                ],
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ids: Vec<String> = res
        .results
        .iter()
        .map(|r| match r {
            BatchOpResult::Written { id, .. } => id.clone(),
            other => panic!("expected written, got {other:?}"),
        })
        .collect();
    let stored = svc
        .storage
        .read_all_memories(Some("default"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let fm = |id: &str| {
        stored
            .iter()
            .find(|m| m.frontmatter.id() == Some(id))
            .map(|m| m.frontmatter.clone())
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    assert_eq!(
        fm(&ids[0]).get("status").and_then(Value::as_str),
        Some("candidate")
    );
    assert_eq!(fm(&ids[0]).origin(), Some(MemoryOrigin::Inferred));
    assert_eq!(
        fm(&ids[1]).get("status").and_then(Value::as_str),
        Some("active")
    );

    let recall_ids = |prompt: &'static str, agent_id: Option<&'static str>| {
        let svc = &svc;
        let access = &access;
        let graph = &graph;
        async move {
            let out = recall(
                svc,
                access
                    .permit::<Read>(graph)
                    .unwrap_or_else(|e| panic!("{e}")),
                &RecallIn {
                    prompt: Some(Value::String(prompt.to_owned())),
                    workspace: Some("rhighs".to_owned()),
                    with_memories: true,
                    overrides: RecallOverrides::default(),
                    session_key: None,
                    as_of: None,
                    principal: None,
                    agent: Some("claude-code".to_owned()),
                    agent_id: agent_id.map(str::to_owned),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
            out.memories.unwrap_or_default()
        }
    };

    let hidden = recall_ids("worktree builds cargo target dir varco", None).await;
    assert!(
        hidden.iter().all(|m| m.id != ids[0]),
        "a procedure observed once must not be recalled for injection: {hidden:?}"
    );
    let untyped_briefs = recall_ids("reviewer subagents read-only edit files", None).await;
    assert!(
        untyped_briefs.iter().all(|m| m.id != ids[2]),
        "role memory must not leak without matching agent_id: {untyped_briefs:?}"
    );
    let briefs = recall_ids("reviewer subagents read-only edit files", Some("reviewer")).await;
    let brief = briefs
        .iter()
        .find(|m| m.id == ids[2])
        .unwrap_or_else(|| panic!("role memory not recalled: {briefs:?}"));
    assert_eq!(brief.tags, vec!["role:reviewer".to_owned()]);

    svc.apply_batch(
        Some(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
        ),
        None,
        &write(
            "sess-dec",
            vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                target_id: ids[0].clone(),
                corroborate_session: Some("sess-dec".to_owned()),
                ..BatchUpdateLifecycleOp::default()
            })],
        ),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let promoted = recall_ids("worktree builds cargo target dir varco", None).await;
    assert!(
        promoted.iter().any(|m| m.id == ids[0]),
        "corroborated procedure must be recalled: {promoted:?}"
    );
}

async fn consolidate_code_memories(learning: Value) -> Vec<(String, String, Option<String>)> {
    let dir = temp_dir("memory-code-dormancy-");
    let cfg = parse_config(
        &json!({"database_url": dir.database_url(), "learning": learning}),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let now_iso = "2026-06-30T00:00:00.000Z";
    let now_ms = crate::core::temporal::parse_instant(now_iso).unwrap_or_else(|| panic!("now"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = Clock::moving(now_ms, 1);
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();
    let old = "2026-05-01T00:00:00.000Z";
    let rows = [
        (
            "mem-00000000000000000000c0d1",
            "Retries live in `crates/engine/src/retry.rs` via `run_update()`.",
            None,
        ),
        (
            "mem-00000000000000000000fac7",
            "The team prefers short retry loops.",
            None,
        ),
        (
            "mem-00000000000000000000c0d2",
            "Backoff is in `src/backoff.ts` as `backoffMs`.",
            Some("2026-06-20T00:00:00.000Z"),
        ),
    ];
    for (id, content, confirmed) in rows {
        let mut fm = MemoryFrontmatter::new(id, "fact", old, old, "write", "default");
        fm.set("status", "active");
        if let Some(at) = confirmed {
            fm.set("confirmedAt", at);
        }
        storage
            .write_memory(crate::core::types::MemoryWrite {
                frontmatter: fm,
                content: content.to_owned(),
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    svc.consolidate(
        access
            .permit::<Write>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        Some(
            access
                .permit::<Lifecycle>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
        ),
        ConsolidateOptions::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let mut out = Vec::new();
    for (id, _, _) in rows {
        let f = storage
            .get_memory_by_id(id, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing {id}"));
        let reason = f
            .frontmatter
            .get("structuredAttributes")
            .and_then(|a| a.get("dormantReason"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let status = f.frontmatter.status().map_or("", |s| s.as_str()).to_owned();
        out.push((id.to_owned(), status, reason));
    }
    out
}

#[tokio::test]
async fn consolidate_expires_unused_code_anchored_memories_after_dormancy_days_code() {
    let got = consolidate_code_memories(json!({})).await;
    assert_eq!(
        got,
        vec![
            (
                "mem-00000000000000000000c0d1".to_owned(),
                "dormant".to_owned(),
                Some("unused for 28 days".to_owned())
            ),
            (
                "mem-00000000000000000000fac7".to_owned(),
                "active".to_owned(),
                None
            ),
            (
                "mem-00000000000000000000c0d2".to_owned(),
                "active".to_owned(),
                None
            ),
        ]
    );
}

#[tokio::test]
async fn consolidate_code_dormancy_zero_turns_expiry_off() {
    let got = consolidate_code_memories(json!({"dormancy_days_code": 0})).await;
    assert!(
        got.iter().all(|(_, s, r)| s == "active" && r.is_none()),
        "{got:?}"
    );
}

async fn open_after_consolidation(category: &str, statements: &[&str]) -> Vec<String> {
    let dir = temp_dir("memory-consolidate-distinct-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();
    let operations = statements
        .iter()
        .enumerate()
        .map(|(day, text)| {
            let mut op = BatchWriteOp::new(text, category);
            op.valid_at = Some(format!("2026-03-{:02}T00:00:00.000Z", day + 1));
            BatchOp::Write(op)
        })
        .collect();
    let write = || {
        access
            .permit::<Write>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    svc.apply_batch(
        Some(write()),
        None,
        &ApplyRequest {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let lifecycle = access
        .permit::<Lifecycle>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    svc.consolidate(write(), Some(lifecycle), ConsolidateOptions::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let mut open: Vec<String> = storage
        .read_all_memories(Some(graph.as_str()))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter(|m| m.frontmatter.invalid_at().is_none())
        .map(|m| m.content)
        .collect();
    open.sort();
    open
}

#[tokio::test]
async fn consolidation_keeps_facts_that_say_different_things() {
    let groups: [&[&str]; 10] = [
        &[
            "Customer database number 1 listens on port 5431.",
            "Customer database number 2 listens on port 5432.",
            "Customer database number 3 listens on port 5433.",
        ],
        &[
            "Invoice batch 1 for the client is due on March 3.",
            "Invoice batch 2 for the client is due on March 9.",
        ],
        &[
            "The checkout service always deploys from the main branch.",
            "The checkout service never deploys from the main branch.",
        ],
        &[
            "The checkout service deploys from the main branch.",
            "The checkout service does not deploy from the main branch.",
        ],
        &[
            "The spare key for the pump room is stored with the maintenance team.",
            "The spare key for the pump room is stored with the finance team.",
        ],
        &[
            "Copy the nightly backup from staging to production.",
            "Copy the nightly backup from production to staging.",
        ],
        &[
            "The nightly backup of plan A runs on the small server.",
            "The nightly backup of plan B runs on the small server.",
        ],
        &[
            "The release script builds the web app and the worker.",
            "The release script builds the web app and the worker except on Fridays.",
        ],
        &[
            "The release script builds the web app, the worker and the docs.",
            "The release script builds the web app and the worker.",
        ],
        &[
            "The staging cluster runs in region eu-1.",
            "The staging cluster runs in region eu-1 and eu-2.",
        ],
    ];
    for group in groups {
        let mut expected: Vec<String> = group.iter().map(|s| (*s).to_owned()).collect();
        expected.sort();
        assert_eq!(open_after_consolidation("fact", group).await, expected);
    }
}

#[tokio::test]
async fn consolidation_still_merges_a_fact_that_a_newer_one_repeats_or_completes() {
    let groups: [&[&str]; 3] = [
        &[
            "The release script builds the web app and the worker.",
            "the release script builds the web app and the worker",
        ],
        &[
            "The release script builds the web app and the worker.",
            "The release script builds the web app and the worker in parallel.",
        ],
        &[
            "Run the linter and formatter before every push.",
            "Run the formatter and linter before every single push.",
        ],
    ];
    for group in groups {
        assert_eq!(
            open_after_consolidation("principle", group).await,
            [group[1]],
        );
    }
}

async fn after_consolidation(
    writes: Vec<BatchWriteOp>,
) -> (ConsolidateReport, Vec<String>, Vec<MemoryFile>) {
    after_consolidation_with(json!({}), true, writes).await
}

async fn after_consolidation_with(
    learning: Value,
    may_retire: bool,
    writes: Vec<BatchWriteOp>,
) -> (ConsolidateReport, Vec<String>, Vec<MemoryFile>) {
    let dir = temp_dir("memory-consolidate-spaces-");
    let cfg = parse_config(
        &json!({"database_url": dir.database_url(), "learning": learning}),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();
    let write = || {
        access
            .permit::<Write>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let ids = svc
        .apply_batch(
            Some(write()),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: writes.into_iter().map(BatchOp::Write).collect(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .results
        .into_iter()
        .map(|result| match result {
            BatchOpResult::Written { id, .. } => id,
            other => panic!("expected Written, got {other:?}"),
        })
        .collect();
    let lifecycle = access
        .permit::<Lifecycle>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    let report = svc
        .consolidate(
            write(),
            may_retire.then_some(lifecycle),
            ConsolidateOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let open = storage
        .read_all_memories(Some(graph.as_str()))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter(|m| m.frontmatter.invalid_at().is_none())
        .collect();
    (report, ids, open)
}

fn tagged(content: &str, category: &str, tags: &[&str]) -> BatchWriteOp {
    let mut op = BatchWriteOp::new(content, category);
    op.tags = Some(tags.iter().map(|tag| (*tag).to_owned()).collect());
    op
}

#[tokio::test]
async fn consolidation_merges_inside_one_space_and_keeps_only_that_tag() {
    let write = |end: &str, tags: &[&str]| {
        tagged(
            &format!("The team moves to Berlin on Monday{end}"),
            "fact",
            tags,
        )
    };
    let (report, ids, open) = after_consolidation(vec![
        write(".", &["space:a", "office", "draft"]),
        write("!", &["space:b"]),
        write(";", &["office", "task:pr#84"]),
        write(":", &["space:a", "office"]),
        write(",", &["space:b", "draft"]),
        write("", &["office", "task:pr#84"]),
    ])
    .await;
    assert_eq!(report.duplicate_clusters_merged, 3, "{report:?}");
    let sorted = |mut merged: Vec<Value>| {
        merged.sort_by_key(Value::to_string);
        merged
    };
    let sources = |a: usize, b: usize| {
        let mut pair = [&ids[a], &ids[b]];
        pair.sort();
        pair
    };
    assert_eq!(
        sorted(
            open.iter()
                .map(|m| json!([m.frontmatter.get("tags"), m.frontmatter.get("derivedFrom")]))
                .collect()
        ),
        sorted(vec![
            json!([["space:a"], sources(0, 3)]),
            json!([["space:b"], sources(1, 4)]),
            json!([null, sources(2, 5)]),
        ])
    );
}

#[tokio::test]
async fn consolidation_counts_and_links_only_inside_one_space() {
    let learned = |end: &str, session: &str, tags: &[&str]| {
        let mut op = tagged(
            &format!("Prefers short release notes with one line per change{end}"),
            "preference",
            tags,
        );
        op.origin = Some(MemoryOrigin::Inferred);
        op.session_key = Some(session.to_owned());
        op
    };
    let stated = |text: &str, tags: &[&str]| {
        let mut op = tagged(text, "fact", tags);
        op.entity_ref = Some("service:checkout".to_owned());
        op
    };
    for (one, other, expected) in [
        (&["space:a"][..], &["space:b"][..], 0),
        (&["space:a"], &["draft"], 0),
        (&["space:a"], &["space:a", "draft"], 1),
        (&[], &["draft"], 1),
    ] {
        let (report, ids, open) = after_consolidation(vec![
            learned(".", "monday", one),
            learned("!", "tuesday", other),
            stated("The checkout service deploys from the main branch.", one),
            stated(
                "The checkout service never deploys from the main branch.",
                other,
            ),
        ])
        .await;
        assert_eq!(
            [
                report.candidates_promoted,
                report.candidates_merged,
                report.contradictions_linked
            ],
            [expected; 3],
            "{one:?} {other:?}"
        );
        assert_eq!(open.len(), ids.len() - expected, "{one:?} {other:?}");
    }
}

#[tokio::test]
async fn consolidation_keeps_the_pin_of_a_repeated_memory() {
    for (pins, expected) in [
        ([Some(true), None], true),
        ([None, Some(true)], true),
        ([Some(false), None], false),
    ] {
        for proposed in [false, true] {
            let write = |end: &str, session: &str, pinned: Option<bool>| {
                let mut op = tagged(&format!("Deploys go out on Tuesday{end}"), "fact", &[]);
                op.pinned = pinned;
                if proposed {
                    op.origin = Some(MemoryOrigin::Inferred);
                    op.session_key = Some(session.to_owned());
                }
                op
            };
            let (report, _, open) = after_consolidation(vec![
                write(".", "monday", pins[0]),
                write("!", "tuesday", pins[1]),
            ])
            .await;
            assert_eq!(
                [report.duplicate_clusters_merged, report.candidates_merged],
                [usize::from(!proposed), usize::from(proposed)],
                "{report:?}"
            );
            assert_eq!(open.len(), 1, "{open:?}");
            let kept = &open[0].frontmatter;
            assert_eq!(kept.status(), Some(MemoryStatus::Active), "{kept:?}");
            assert_eq!(
                kept.get("pinned") == Some(&json!(true)),
                expected,
                "{pins:?} {proposed}: {kept:?}"
            );
        }
    }
}

#[tokio::test]
async fn consolidation_leaves_a_playbook_that_was_edited_while_it_waited() {
    let dir = temp_dir("memory-consolidate-edited-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let node = |id: &str, kind: &str, properties: Value| Node {
        id: id.to_owned(),
        kind: kind.to_owned(),
        properties: properties.as_object().cloned().unwrap_or_default(),
        ..Node::default()
    };
    let mut steps = Vec::new();
    for _ in 0..2 {
        let root = storage
            .add_node(node("", "playbook", json!({"name": "Desktop release"})))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let step = storage
            .add_node(node(
                "",
                "step",
                json!({"title": "Tag", "action": "git tag v1"}),
            ))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        storage
            .add_edge(Edge {
                kind: "starts_at".to_owned(),
                from: root.id,
                to: step.id.clone(),
                ..Edge::default()
            })
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        steps.push(step.id);
    }
    let edited: Vec<Node> = steps
        .iter()
        .enumerate()
        .map(|(i, id)| {
            node(
                id,
                "step",
                json!({"title": "Tag", "action": format!("git tag v{}", i + 2)}),
            )
        })
        .collect();

    let graph = GraphName::default();
    let lock = format!("write:{}", sha256_hex(graph.as_str()));
    let pass = storage
        .with_lock(
            &lock,
            Box::pin(async {
                for step in &edited {
                    storage.set_node(step).await?;
                }
                let pass = tokio::spawn(async move {
                    let access = Access::full("local");
                    let write = access
                        .permit::<Write>(&graph)
                        .unwrap_or_else(|e| panic!("{e}"));
                    svc.consolidate(write, None, ConsolidateOptions::default())
                        .await
                        .unwrap_or_else(|e| panic!("{e}"))
                });
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                assert!(!pass.is_finished(), "the pass did not wait for the edit");
                Ok(pass)
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let report = pass.await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report.playbooks_merged, 0, "{report:?}");
    assert_eq!(report.ops_applied, 0, "{report:?}");
    let kept = storage
        .nodes_by_ids(&steps)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(kept.len(), 2, "{kept:?}");
    for step in &edited {
        let found = kept.iter().find(|n| n.id == step.id);
        assert_eq!(found.map(|n| &n.properties), Some(&step.properties));
    }
}

fn names_a_change(report: &ConsolidateReport) -> bool {
    let report = serde_json::to_value(report).unwrap_or_else(|e| panic!("{e}"));
    report
        .as_object()
        .into_iter()
        .flatten()
        .any(|(name, n)| name != "opsApplied" && n.as_u64().is_some_and(|n| n > 0))
}

#[tokio::test]
async fn consolidation_reports_a_proposed_memory_that_gained_a_session() {
    let learned = |end: &str, session: &str| {
        let mut op = tagged(
            &format!("Prefers short release notes with one line per change{end}"),
            "preference",
            &[],
        );
        op.origin = Some(MemoryOrigin::Inferred);
        op.session_key = Some(session.to_owned());
        op
    };
    let (report, _, open) = after_consolidation_with(
        json!({"corroboration_threshold": 3}),
        false,
        vec![learned(".", "monday"), learned("!", "tuesday")],
    )
    .await;
    assert_eq!(open.len(), 2, "{open:?}");
    assert_eq!(report.ops_applied, 1, "{report:?}");
    assert_eq!(report.candidates_corroborated, 1, "{report:?}");
    assert!(names_a_change(&report), "{report:?}");
}
