#![recursion_limit = "256"]
use std::path::Path;
use std::sync::Arc;

use bfm_engine::core::access::{Access, GraphName};
use bfm_engine::core::compat::Env;
use bfm_engine::core::entity_alias::{AliasEntry, Verdict};
use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite, SupersessionCause};
use bfm_engine::memory::recall::RecallResult;
use bfm_engine::memory::service::{RecallIn, RecallOverrides, recall};
use bfm_engine::service::config::parse_config;
use bfm_engine::service::entity_alias::append_alias_entries;
use bfm_engine::service::service::{
    BatchMutation, BatchOpResult, BatchRetractOp, BatchWriteOp, Clock, MemoryService,
    MutationBatchRequest, ServiceDeps,
};
use bfm_engine::store::port::{MemoryPatch, StorageLike};
use bfm_tests::recall_bench::{Bench, Prompt, open_bench};
use bfm_tests::temp_dir;
use serde_json::Value;

#[path = "semantic_budget.rs"]
mod semantic_budget;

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
    let iso = bfm_engine::core::temporal::iso_instant(NOW_MS).unwrap_or_default();
    open_bench(dir, NS, "hash", 8, Clock::fixed(&iso, NOW_MS))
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
async fn a_configured_profile_is_shared_by_writes_and_graph_reads() {
    let dir = temp_dir("memory-profile-recall-");
    let profile_path = dir.path().join("catalog.toml");
    let profile = |weight| {
        let text = format!(
            r#"id = "catalog"
[[categories]]
name = "maintenance"
desc = "Maintenance record"
base_importance = 0.7
[[entity_types]]
prefix = "facility"
desc = "A facility"
[[edge_types]]
name = "concerns"
desc = "A note about a facility"
role = "mention"
weight = {weight}
timeless = true
"#
        );
        std::fs::write(&profile_path, text).unwrap_or_else(|e| panic!("{e}"));
    };
    profile(0.2);
    let raw = serde_json::json!({"data_dir": dir.path(), "default_ontology": "catalog"});
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(bfm_engine::store::testing::store_at(dir.path()));
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let open = || {
        let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
        deps.profile_dir = Some(dir.path().to_owned());
        deps.clock = Clock::fixed(AT, NOW_MS);
        MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))
    };
    let access = Access::full("test-profile");
    let graph = GraphName::parse(NS).unwrap_or_default();
    let service = open();
    let content = "The marmot boiler needs a service every April";
    let mut write = BatchWriteOp::new(content, "maintenance");
    write.entity_ref = Some("facility:marmot".to_owned());
    let saved = service
        .mutate_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(write)],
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

    let view = service
        .graph_view(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            None,
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(view["edges"][0]["kind"], "concerns");
    assert_eq!(view["edges"][0]["weight"], 0.2);
    profile(0.9);
    let still_open = service
        .graph_view(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            None,
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(still_open["edges"][0]["weight"], 0.2);
    let reopened = open()
        .graph_view(
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
            None,
            false,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(reopened["edges"][0]["weight"], 0.9);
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
        .mutate_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(w.clone())],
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
        .mutate_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(w)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        again.results,
        vec![BatchOpResult::Deduplicated { kept_id: first_id }]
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
        .mutate_batch(
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            None,
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Write(w)],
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
        .mutate_batch(
            None,
            Some(access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))),
            &MutationBatchRequest {
                idempotency_key: None,
                session_key: None,
                operations: vec![BatchMutation::Retract(BatchRetractOp::new(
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
    let (before, _) = both(&bench, "postgres replica").await;
    append_alias_entries(dir.path(), NS, &[merge])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (after, want) = both(&bench, "postgres replica").await;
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
    assert_eq!(
        got.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        packed
    );
    let stored: std::collections::HashMap<String, String> = bench
        .storage
        .read_all_memories(Some(NS))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .filter_map(|f| Some((f.frontmatter.id()?.to_owned(), f.content)))
        .collect();
    for (id, content) in &got {
        assert_eq!(Some(content), stored.get(id), "{id}");
    }
    let json = out.to_json();
    let listed = json
        .get("memories")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert_eq!(listed, packed.len());
}
