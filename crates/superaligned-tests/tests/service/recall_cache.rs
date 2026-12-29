#![recursion_limit = "256"]
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use superaligned_engine::core::access::{Access, GraphName};
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::entity_alias::{AliasEntry, Verdict};
use superaligned_engine::core::ontology::GraphOntology;
use superaligned_engine::core::types::{MemoryFrontmatter, MemoryWrite, SupersessionCause};
use superaligned_engine::memory::recall::RecallResult;
use superaligned_engine::memory::service::{RecallIn, RecallOverrides, recall};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::ontology::compile_document;
use superaligned_engine::service::service::{
    ApplyRequest, BatchOp, BatchOpResult, BatchRetractOp, BatchWriteOp, Clock, MemoryService,
    ServiceDeps,
};
use superaligned_engine::store::port::{MemoryPatch, StorageLike};
use superaligned_tests::recall_bench::{Bench, Prompt, open_bench};
use superaligned_tests::temp_dir;

const NOW_MS: f64 = 1_790_000_000_000.0;
const AT: &str = "2026-06-01T00:00:00.000Z";
const NS: &str = "team";

const WORDS: [&str; 16] = [
    "staging",
    "cluster",
    "deploy",
    "postgres",
    "replica",
    "cache",
    "invoice",
    "billing",
    "oncall",
    "rotation",
    "latency",
    "budget",
    "schema",
    "migration",
    "token",
    "gateway",
];
const ENTITIES: [&str; 5] = ["svc-api", "svc-db", "team-ops", "proj-x", "vendor-y"];

fn mem(i: usize, content: &str, entity: &str) -> MemoryWrite {
    let mut fm = MemoryFrontmatter::new(format!("mem-{i:08x}"), "fact", AT, AT, "test", NS);
    fm.set("status", "active");
    fm.set("entityRef", entity);
    fm.set("threadId", format!("thread-{}", i % 4));
    MemoryWrite {
        frontmatter: fm,
        content: content.to_owned(),
    }
}

fn prompt(text: &str) -> Prompt {
    Prompt {
        text: text.to_owned(),
        overrides: RecallOverrides::default(),
    }
}

async fn open(dir: &Path) -> Bench {
    let iso = superaligned_engine::core::temporal::iso_instant(NOW_MS).unwrap_or_default();
    open_bench(dir, NS, Clock::fixed(&iso, NOW_MS))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn seed(bench: &Bench) {
    for i in 0..60 {
        let content = format!(
            "the {} {} uses {} with {}",
            WORDS[i % WORDS.len()],
            WORDS[(i * 7 + 3) % WORDS.len()],
            WORDS[(i * 5 + 1) % WORDS.len()],
            WORDS[(i * 3 + 2) % WORDS.len()]
        );
        bench
            .storage
            .write_memory(mem(i, &content, ENTITIES[i % ENTITIES.len()]))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

async fn both(bench: &Bench, text: &str) -> (RecallResult, RecallResult) {
    let p = prompt(text);
    let access = bench.access();
    let graph = bench.graph();
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &bench.recall_in(&p),
    )
    .await
    .unwrap_or_else(|e| panic!("{text}: {e}"));
    let refr = bench
        .reference(&p, NOW_MS)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    (out.result, refr)
}

async fn ids(bench: &Bench, text: &str) -> Vec<String> {
    let (got, want) = both(bench, text).await;
    assert_eq!(
        got, want,
        "{text}: the cached recall differs from a rebuild"
    );
    got.included_memories.into_iter().map(|m| m.id).collect()
}

#[tokio::test]
async fn the_cached_recall_matches_a_rebuild_per_call() {
    let dir = temp_dir("memory-recall-cache-");
    let bench = open(dir.path()).await;
    seed(&bench).await;
    let mut hits = 0;
    for (i, w) in WORDS.iter().enumerate() {
        let text = format!(
            "what about the {w} and the {}?",
            WORDS[(i + 5) % WORDS.len()]
        );
        hits += ids(&bench, &text).await.len();
        hits += ids(&bench, &text).await.len();
    }
    assert!(hits > 0, "the fixture must select something");
}

#[tokio::test]
async fn a_graph_ontology_is_used_by_writes_and_recall() {
    let dir = temp_dir("memory-ontology-recall-");
    let doc = serde_json::from_value(serde_json::json!({
        "node_types": [
            {"name": "maintenance", "kind": "category", "base_importance": 0.7, "fallback": true},
            {"name": "facility", "kind": "entity"}
        ],
        "edge_types": [
            {"name": "concerns", "role": "mention", "weight": 0.2, "timeless": true}
        ]
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let compiled = Arc::new(compile_document(&doc).unwrap_or_else(|e| panic!("{e}")));
    let raw = serde_json::json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(superaligned_engine::store::testing::store_at(dir.path()));
    let open = || {
        let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
        deps.ontology = Some((Arc::clone(&compiled), GraphOntology::Unset));
        deps.clock = Clock::fixed(AT, NOW_MS);
        MemoryService::open_graph(deps, NS).unwrap_or_else(|e| panic!("{e}"))
    };
    let access = Access::full("test-ontology");
    let graph = GraphName::parse(NS).unwrap_or_default();
    let service = open();
    let content = "The marmot boiler needs a service every April";
    let mut write = BatchWriteOp::new(content, "maintenance");
    write.entity_ref = Some("facility:marmot".to_owned());
    let saved = service
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let saved_id = match &saved.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    let recalled = recall(
        &service,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &RecallIn::new(content),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        recalled
            .result
            .included_memories
            .iter()
            .any(|m| m.id == saved_id)
    );
}

#[tokio::test]
async fn writing_the_same_content_twice_answers_with_the_first_memory() {
    let dir = temp_dir("memory-write-duplicate-");
    let bench = open(dir.path()).await;
    let access = bench.access();
    let graph = bench.graph();
    let w = BatchWriteOp::new("the marmot ledger closes on the last friday", "fact");
    let first = bench
        .svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(w.clone())],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let first_id = match &first.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    let again = bench
        .svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(w)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        again.results,
        vec![BatchOpResult::Deduplicated {
            kept_id: first_id,
            superseded_ids: Vec::new(),
        }]
    );
}

#[tokio::test]
async fn every_write_path_is_seen_by_the_next_recall() {
    let dir = temp_dir("memory-recall-cache-");
    let bench = open(dir.path()).await;
    seed(&bench).await;
    ids(&bench, "staging cluster").await;

    let access = bench.access();
    let graph = bench.graph();
    let w = BatchWriteOp::new("the zephyrine gateway answers on port 7443", "fact");
    let written = bench
        .svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(w)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let written_id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    assert!(ids(&bench, "zephyrine gateway").await.contains(&written_id));

    bench
        .svc
        .apply_batch(
            None,
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Retract(BatchRetractOp::new(
                    &written_id,
                    SupersessionCause::Correction,
                ))],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&bench, "zephyrine gateway").await.contains(&written_id));

    let direct = mem(
        0x100,
        "the quokka billing replica lives in eu-west",
        "svc-db",
    );
    bench
        .storage
        .write_memory(direct)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let id = format!("mem-{:08x}", 0x100);
    assert!(ids(&bench, "quokka replica").await.contains(&id));

    let mut sup = MemoryPatch::new();
    sup.set("supersededBy", "mem-00000001");
    sup.set("invalid_at", AT);
    sup.set("updated", AT);
    bench
        .storage
        .update_memory(&id, &sup, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&bench, "quokka replica").await.contains(&id));

    let other = mem(0x101, "the quokka invoice schema was migrated", "svc-api");
    bench
        .storage
        .write_memory(other)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let id = format!("mem-{:08x}", 0x101);
    assert!(ids(&bench, "quokka invoice").await.contains(&id));
    let mut archive = MemoryPatch::new();
    archive.set("status", "archived");
    archive.set("updated", AT);
    bench
        .storage
        .update_memory(&id, &archive, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&bench, "quokka invoice").await.contains(&id));

    let mut restore = MemoryPatch::new();
    restore.set("status", "active");
    restore.set("updated", AT);
    bench
        .storage
        .update_memory(&id, &restore, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ids(&bench, "quokka invoice").await.contains(&id));
    bench
        .storage
        .erase_node(&id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&bench, "quokka invoice").await.contains(&id));

    let merge = AliasEntry {
        from: "svc-db".to_owned(),
        to: "svc-api".to_owned(),
        verdict: Verdict::Same,
        at: AT.to_owned(),
        reason: None,
    };
    let (before, _) = both(&bench, "invoice replica").await;
    bench
        .storage
        .add_node(superaligned_engine::store::testing::alias_node(NS, &merge))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (after, want) = both(&bench, "invoice replica").await;
    assert_eq!(after, want);
    assert_ne!(
        before.context, after.context,
        "the merge must reach the entity section"
    );

    let held = bench
        .storage
        .get_memory_by_id("mem-00000002", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("mem-00000002 is stored"));
    bench
        .storage
        .write_memory(MemoryWrite {
            frontmatter: held.frontmatter,
            content: format!("{} with a wombat", held.content.trim_end()),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        ids(&bench, "wombat")
            .await
            .contains(&"mem-00000002".to_owned())
    );
}

#[tokio::test]
async fn another_namespace_stays_outside_the_access_context_read_set() {
    let dir = temp_dir("memory-recall-cache-");
    let bench = open(dir.path()).await;
    assert_eq!(bench.graph().as_str(), NS);
    seed(&bench).await;
    ids(&bench, "staging cluster").await;
    let mut fm = MemoryFrontmatter::new("mem-0000ffff", "fact", AT, AT, "test", "ops");
    fm.set("status", "active");
    bench
        .storage
        .write_memory(MemoryWrite {
            frontmatter: fm,
            content: "the ops numbat runbook".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !ids(&bench, "numbat runbook")
            .await
            .contains(&"mem-0000ffff".to_owned())
    );
}

#[tokio::test]
async fn with_memories_returns_the_packed_records_in_packed_order() {
    let dir = temp_dir("memory-recall-cache-");
    let bench = open(dir.path()).await;
    seed(&bench).await;
    let access = bench.access();
    let graph = bench.graph();
    let mut req = bench.recall_in(&prompt("staging cluster deploy"));
    let plain = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(plain.memories.is_none());
    assert!(plain.to_json().get("memories").is_none());

    req.with_memories = true;
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let packed: Vec<String> = out
        .result
        .included_memories
        .iter()
        .map(|m| m.id.clone())
        .collect();
    assert!(!packed.is_empty(), "the fixture must pack something");
    let got = out.memories.clone().unwrap_or_default();
    assert_eq!(got.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), packed);
    let stored: std::collections::HashMap<String, String> = bench
        .storage
        .read_all_memories(Some(NS))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter_map(|f| Some((f.frontmatter.id()?.to_owned(), f.content)))
        .collect();
    for m in &got {
        assert_eq!(Some(&m.content), stored.get(&m.id), "{}", m.id);
        assert_eq!(m.category.as_deref(), Some("fact"), "{}", m.id);
        assert!(m.entity_ref.is_some(), "{}", m.id);
    }
    let json = out.to_json();
    let listed = json
        .get("memories")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert_eq!(listed, packed.len());
}

#[tokio::test]
async fn with_memories_populates_metadata_workspace_and_relations() {
    let dir = temp_dir("memory-recall-enriched-");
    let bench = open(dir.path()).await;
    let access = bench.access();
    let graph = bench.graph();

    let mut target = BatchWriteOp::new("The cobalt ledger runs on sqlite", "fact");
    target.entity_ref = Some("person:alice".to_owned());
    target.workspace = Some("repo/superaligned".to_owned());
    let first = bench
        .svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(target)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let first_id = match &first.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let mut second = BatchWriteOp::new("The cobalt ledger switched to postgres", "decision");
    second.entity_ref = Some("person:alice".to_owned());
    second.workspace = Some("repo/superaligned".to_owned());
    second.links = Some(serde_json::json!([
        {"kind": "contradicts", "targetId": first_id}
    ]));
    second.relations = vec![("depends_on".to_owned(), "project:orbit".to_owned())];
    let second_res = bench
        .svc
        .apply_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(second)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let second_id = match &second_res.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let mut req = RecallIn::new("cobalt ledger postgres");
    req.with_memories = true;
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &req,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    assert!(out.result.context.contains("## Active schema"));
    assert!(out.result.context.contains("  -> contradicts "));
    assert!(out.result.context.contains("  -> depends_on project:orbit"));

    let memories = out.memories.clone().unwrap_or_default();
    let hit = memories
        .iter()
        .find(|m| m.id == second_id)
        .unwrap_or_else(|| panic!("second memory not returned: {memories:?}"));
    assert_eq!(hit.category.as_deref(), Some("decision"));
    assert_eq!(hit.entity_ref.as_deref(), Some("person:alice"));
    assert_eq!(hit.workspace.as_deref(), Some("repo/superaligned"));
    assert!(
        hit.relations
            .iter()
            .any(|r| r.edge == "contradicts" && r.target == first_id),
        "{:?}",
        hit.relations
    );
    assert!(
        hit.relations.iter().any(|r| {
            r.edge == "depends_on"
                && r.target == "entity:project:orbit"
                && r.target_label.as_deref() == Some("project:orbit")
        }),
        "{:?}",
        hit.relations
    );

    let json = out.to_json();
    let json_hit = json["memories"]
        .as_array()
        .and_then(|arr| arr.iter().find(|v| v["id"] == second_id))
        .unwrap_or_else(|| panic!("second memory missing from JSON: {json}"));
    assert_eq!(json_hit["category"], "decision");
    assert_eq!(json_hit["entityRef"], "person:alice");
    assert_eq!(json_hit["workspace"], "repo/superaligned");
    assert!(
        json_hit["relations"]
            .as_array()
            .is_some_and(|arr| arr.len() == 2),
        "{json_hit}"
    );
}

#[tokio::test]
async fn unmatched_prompt_returns_empty_and_limit_caps_packed_memories() {
    let dir = temp_dir("memory-empty-and-limit-");
    let bench = open(dir.path()).await;
    seed(&bench).await;
    bench
        .storage
        .write_memory(mem(
            999,
            "quartz falcon zephyr cobalt nebula prism velvet mango obsidian",
            "svc-api",
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let access = bench.access();
    let graph = bench.graph();

    let miss = RecallIn::new("unrelated acknowledgement okay thanks");
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &miss,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.result.context.is_empty());
    assert!(out.result.included_memories.is_empty());

    let hit = RecallIn::new("quartz falcon zephyr cobalt nebula prism velvet mango obsidian");
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &hit,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.result
            .included_memories
            .iter()
            .any(|m| m.id == "mem-000003e7")
    );

    let mut capped = RecallIn::new("staging cluster deploy postgres");
    capped.overrides.limit = Some(5.0);
    capped.with_memories = true;
    let out = recall(
        &bench.svc,
        access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
        &capped,
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(out.result.included_memories.len() <= 5);
    assert!(out.memories.as_ref().map_or(0, Vec::len) <= 5);
}

#[tokio::test]
async fn lexical_search_after_write_patches_within_budget_and_matches_rebuild() {
    use std::time::{Duration, Instant};
    use superaligned_engine::service::service::NodeView;

    let dir = temp_dir("memory-search-lexical-budget-");
    let bench = open(dir.path()).await;
    let total = 1500usize;
    bench
        .storage
        .with_lock(
            "seed-lexical",
            Box::pin(async {
                for i in 0..total {
                    let content = format!(
                        "record {i} about {} {} {} {} with operational guidelines and deployment guardrails for service {} in environment {}",
                        WORDS[i % WORDS.len()],
                        WORDS[(i * 7 + 3) % WORDS.len()],
                        WORDS[(i * 5 + 1) % WORDS.len()],
                        WORDS[(i * 3 + 2) % WORDS.len()],
                        ENTITIES[i % ENTITIES.len()],
                        i % 13,
                    );
                    bench
                        .storage
                        .write_memory(mem(i, &content, ENTITIES[i % ENTITIES.len()]))
                        .await?;
                }
                Ok(())
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let access = bench.access();
    let graph = bench.svc.graph().clone();
    let warm = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView::default(),
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!warm.hits.is_empty());

    let new_id = format!("mem-{:08x}", total + 1);
    bench
        .storage
        .write_memory(mem(
            total + 1,
            "fresh guidelines guard entry for incremental patch verification",
            "svc-api",
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let t_write = Instant::now();
    let after_write = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView::default(),
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let patch_after_write = t_write.elapsed();
    assert!(
        patch_after_write < Duration::from_secs(1),
        "incremental lexical search after write exceeded budget: {patch_after_write:?}"
    );
    assert!(after_write.hits.iter().any(|h| h.node.id == new_id));

    let rev = bench
        .storage
        .graph_revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("graph revision must exist"));
    let fresh_after_write = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView {
                revision: Some(rev),
                as_of_ms: None,
            },
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let pairs = |r: &superaligned_engine::service::service::Ranking| {
        r.hits
            .iter()
            .map(|h| (h.node.id.clone(), h.score))
            .collect::<Vec<_>>()
    };
    assert_eq!(pairs(&after_write), pairs(&fresh_after_write));

    let mut archive = MemoryPatch::new();
    archive.set("status", "archived");
    archive.set("updated", AT);
    bench
        .storage
        .update_memory(&new_id, &archive, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let t_retract = Instant::now();
    let after_retract = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView::default(),
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let patch_after_retract = t_retract.elapsed();
    assert!(
        patch_after_retract < Duration::from_secs(1),
        "incremental lexical search after retraction exceeded budget: {patch_after_retract:?}"
    );
    assert!(!after_retract.hits.iter().any(|h| h.node.id == new_id));

    let rev = bench
        .storage
        .graph_revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("graph revision must exist"));
    let fresh_after_retract = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView {
                revision: Some(rev),
                as_of_ms: None,
            },
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(pairs(&after_retract), pairs(&fresh_after_retract));

    let erase_id = format!("mem-{:08x}", 0usize);
    assert!(
        bench
            .storage
            .erase_node(&erase_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );

    let t_erase = Instant::now();
    let after_erase = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView::default(),
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let patch_after_erase = t_erase.elapsed();
    assert!(
        patch_after_erase < Duration::from_secs(1),
        "incremental lexical search after erase exceeded budget: {patch_after_erase:?}"
    );
    assert!(!after_erase.hits.iter().any(|h| h.node.id == erase_id));

    let rev = bench
        .storage
        .graph_revision()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("graph revision must exist"));
    let fresh_after_erase = bench
        .svc
        .search_lexical(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            NodeView {
                revision: Some(rev),
                as_of_ms: None,
            },
            "guidelines guard",
            10,
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(pairs(&after_erase), pairs(&fresh_after_erase));
}
