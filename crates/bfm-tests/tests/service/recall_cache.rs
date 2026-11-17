#![recursion_limit = "256"]
use std::path::Path;

use bfm_core::entity_alias::{AliasEntry, Verdict};
use bfm_core::recall::RecallResult;
use bfm_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use bfm_service::entity_alias::append_alias_entries;
use bfm_service::service::{Clock, RecallOverrides, WriteRequest};
use bfm_store::port::{MemoryPatch, StorageLike};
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
    let mut fm = MemoryFrontmatter::new(
        format!("mem-{i:08x}"),
        MemoryCategory::Fact,
        AT,
        AT,
        "test",
        NS,
    );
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
        selected: Vec::new(),
    }
}

async fn open(dir: &Path) -> Bench {
    let iso = bfm_core::temporal::iso_instant(NOW_MS).unwrap_or_default();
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
    let out = bench
        .svc
        .recall(&bench.access_context(), &bench.recall_in(&p))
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
async fn writing_the_same_content_twice_answers_with_the_first_memory() {
    let dir = temp_dir("memory-write-duplicate-");
    let bench = open(dir.path()).await;
    let w = WriteRequest::new("the marmot ledger closes on the last friday", "fact");
    let first = bench
        .svc
        .write(&bench.access_context(), &w)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!first.duplicate);
    let again = bench
        .svc
        .write(&bench.access_context(), &w)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(again.duplicate);
    assert_eq!(again.id, first.id);
}

#[tokio::test]
async fn every_write_path_is_seen_by_the_next_recall() {
    let dir = temp_dir("memory-recall-cache-");
    let bench = open(dir.path()).await;
    seed(&bench).await;
    ids(&bench, "staging cluster").await;

    let w = WriteRequest::new("the zephyrine gateway answers on port 7443", "fact");
    let written = bench
        .svc
        .write(&bench.access_context(), &w)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ids(&bench, "zephyrine gateway").await.contains(&written.id));

    bench
        .svc
        .forget(&bench.access_context(), &Value::String(written.id.clone()))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!ids(&bench, "zephyrine gateway").await.contains(&written.id));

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
    let stored = bench
        .storage
        .get_memory_by_id(&id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("{id} is stored"));
    bench
        .storage
        .remove_memory_file(Path::new(&stored.locator))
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
    let access = bench.access_context();
    assert_eq!(access.read_namespaces.len(), 1);
    assert_eq!(access.read_namespaces[0], NS);
    assert_eq!(access.write_namespace, NS);
    seed(&bench).await;
    ids(&bench, "staging cluster").await;
    let mut fm =
        MemoryFrontmatter::new("mem-0000ffff", MemoryCategory::Fact, AT, AT, "test", "ops");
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
    let mut req = bench.recall_in(&prompt("staging cluster deploy"));
    let plain = bench
        .svc
        .recall(&bench.access_context(), &req)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(plain.memories.is_none());
    assert!(plain.to_json().get("memories").is_none());

    req.with_memories = true;
    let out = bench
        .svc
        .recall(&bench.access_context(), &req)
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
