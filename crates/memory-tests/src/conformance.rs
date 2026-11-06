//! The backend-agnostic storage contract: every scenario is generic over a
//! `StorageFactory` (memories) or a `StateStore` (documents and streams), and
//! each backend's lane runs them all. Layout-specific checks (paths on disk,
//! locator text) stay in that backend's own lane.

use std::path::Path;
use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_core::types::{MemoryCategory, MemoryFile, MemoryFrontmatter, MemoryWrite};
use memory_store::port::{MemoryPatch, StateStore, StorageFactory, StorageLike, StoreError};
use memory_store::vectors::{AnyVectorStore, SpaceHeader, VectorRow};

pub fn ok<T>(res: Result<T, StoreError>, what: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{what}: {err}"),
    }
}

#[must_use]
pub fn memory(id: &str, ns: &str) -> MemoryFrontmatter {
    MemoryFrontmatter::new(
        id,
        MemoryCategory::Fact,
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "test",
        ns,
    )
}

#[must_use]
pub fn write_in(id: &str, ns: &str) -> MemoryWrite {
    MemoryWrite {
        frontmatter: memory(id, ns),
        content: "the staging cluster runs on port 3000".to_owned(),
    }
}

#[must_use]
pub fn write(id: &str) -> MemoryWrite {
    write_in(id, "default")
}

#[must_use]
pub fn patch(entries: &[(&str, JsonValue)]) -> MemoryPatch {
    let mut p = MemoryPatch::new();
    for (k, v) in entries {
        p.set(*k, v.clone());
    }
    p
}

/// A storage over `dir` with every static cache cleared, as a fresh process
/// would open it.
pub async fn fresh<F: StorageFactory>(f: &F, dir: &Path) -> F::Storage {
    f.clear_all_static_caches();
    let s = f.create(dir);
    ok(s.ensure_directories().await, "ensure_directories");
    s.invalidate_cache();
    s
}

pub fn recreated<F: StorageFactory>(f: &F, dir: &Path) -> F::Storage {
    f.clear_all_static_caches();
    f.create(dir)
}

async fn get<S: StorageLike>(s: &S, id: &str) -> MemoryFile {
    ok(s.get_memory_by_id(id, None).await, "get").unwrap_or_else(|| panic!("{id} must exist"))
}

pub async fn a_written_memory_reads_back<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let target = ok(s.write_memory(write("mem-round-trip")).await, "write");
    let back = ok(s.read_memory_by_locator(&target).await, "read by locator")
        .unwrap_or_else(|| panic!("a written memory must be readable by its locator"));
    assert_eq!(back.content, write("mem-round-trip").content);
    assert_eq!(back.frontmatter.id(), Some("mem-round-trip"));
}

pub async fn a_written_memory_is_retrievable_by_id<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-round-trip")).await, "write");
    let back = get(&s, "mem-round-trip").await;
    assert_eq!(back.frontmatter.category(), Some(MemoryCategory::Fact));
}

pub async fn structured_attributes_round_trip<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let attrs = |pairs: [(&str, &str); 2]| {
        JsonValue::Object(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), JsonValue::from(*v)))
                .collect(),
        )
    };
    let mut a = memory("mem-a", "default");
    a.set(
        "structuredAttributes",
        attrs([("city", "NYC"), ("country", "US")]),
    );
    let mut b = memory("mem-b", "default");
    b.set(
        "structuredAttributes",
        attrs([("country", "US"), ("city", "NYC")]),
    );
    let ta = ok(
        s.write_memory(MemoryWrite {
            frontmatter: a,
            content: "a".to_owned(),
        })
        .await,
        "write a",
    );
    let tb = ok(
        s.write_memory(MemoryWrite {
            frontmatter: b,
            content: "b".to_owned(),
        })
        .await,
        "write b",
    );
    let of = |file: Option<MemoryFile>| {
        file.as_ref()
            .and_then(|file| file.frontmatter.get("structuredAttributes"))
            .and_then(JsonValue::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .cloned()
                    .collect::<std::collections::BTreeMap<String, JsonValue>>()
            })
            .unwrap_or_default()
    };
    let ra = of(ok(s.read_memory_by_locator(&ta).await, "read a"));
    let rb = of(ok(s.read_memory_by_locator(&tb).await, "read b"));
    assert_eq!(ra, rb, "attribute order must not survive as a difference");
    assert_eq!(ra.len(), 2, "both attributes must survive the round trip");
}

pub async fn both_validity_bounds_survive<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let mut fm = memory("mem-round-trip", "default");
    fm.set("valid_at", "2026-03-01T00:00:00.000Z");
    fm.set("invalid_at", "2026-06-01T00:00:00.000Z");
    let target = ok(
        s.write_memory(MemoryWrite {
            frontmatter: fm,
            content: "bounded".to_owned(),
        })
        .await,
        "write",
    );
    let back = ok(s.read_memory_by_locator(&target).await, "read")
        .unwrap_or_else(|| panic!("the record must read back"));
    assert_eq!(
        back.frontmatter.valid_at(),
        Some("2026-03-01T00:00:00.000Z")
    );
    assert_eq!(
        back.frontmatter.invalid_at(),
        Some("2026-06-01T00:00:00.000Z")
    );
}

pub async fn an_unknown_id_reads_as_none<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    assert_eq!(ok(s.get_memory_by_id("mem-nope", None).await, "get"), None);
    assert_eq!(
        ok(
            s.get_memory_by_id("mem-nope", Some("default")).await,
            "scoped get"
        ),
        None
    );
}

pub async fn read_all_returns_every_memory_once<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-1")).await, "write 1");
    ok(s.write_memory(write("mem-2")).await, "write 2");
    let mut ids: Vec<String> = ok(s.read_all_memories(None).await, "read all")
        .iter()
        .map(|m| m.frontmatter.id().unwrap_or_default().to_owned())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["mem-1", "mem-2"]);
}

pub async fn update_patches_frontmatter_only<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-round-trip")).await, "write");
    let updated = ok(
        s.update_memory(
            "mem-round-trip",
            &patch(&[("status", JsonValue::from("superseded"))]),
            &[],
        )
        .await,
        "update",
    )
    .unwrap_or_else(|| panic!("a patch must return the record"));
    assert_eq!(
        updated.frontmatter.status(),
        Some(memory_core::types::MemoryStatus::Superseded)
    );
    assert_eq!(updated.content, write("mem-round-trip").content);
    let again = get(&recreated(f, dir), "mem-round-trip").await;
    assert_eq!(again.frontmatter.status(), updated.frontmatter.status());
}

pub async fn reads_are_scoped_by_namespace<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let ns = "project:alice@example.com";
    ok(s.write_memory(write_in("mine", ns)).await, "write mine");
    ok(
        s.write_memory(write_in("theirs", "default")).await,
        "write theirs",
    );
    let mine = ok(s.read_all_memories(Some(ns)).await, "scoped read");
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].frontmatter.id(), Some("mine"));
    let theirs = ok(s.read_all_memories(Some("default")).await, "default read");
    assert_eq!(theirs.len(), 1);
    assert_eq!(theirs[0].frontmatter.id(), Some("theirs"));
    assert!(
        ok(
            s.get_memory_by_id("mine", Some("default")).await,
            "cross get"
        )
        .is_none()
    );
    let again = ok(
        recreated(f, dir).read_all_memories(Some(ns)).await,
        "fresh scoped read",
    );
    assert_eq!(
        again[0]
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str),
        Some(ns)
    );
}

pub async fn remove_drops_the_record<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("gone")).await, "write");
    let file = get(&s, "gone").await;
    ok(
        s.remove_memory_file(Path::new(&file.locator)).await,
        "remove",
    );
    assert_eq!(
        ok(s.get_memory_by_id("gone", None).await, "get after remove"),
        None
    );
    assert!(ok(s.read_all_memories(None).await, "read all").is_empty());
    assert_eq!(
        ok(
            recreated(f, dir).get_memory_by_id("gone", None).await,
            "fresh get"
        ),
        None
    );
    ok(
        s.remove_memory_file(Path::new(&file.locator)).await,
        "removing an absent record",
    );
}

pub async fn a_locator_round_trips<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-1")).await, "write");
    let file = get(&s, "mem-1").await;
    assert!(!Path::new(&file.locator).is_absolute(), "{}", file.locator);
    assert!(!file.locator.contains(&dir.to_string_lossy().into_owned()));
    let back = ok(
        s.read_memory_by_locator(Path::new(&file.locator)).await,
        "read by locator",
    )
    .unwrap_or_else(|| panic!("the locator must read back"));
    assert_eq!(back.frontmatter.id(), Some("mem-1"));
    assert_eq!(back.locator, file.locator);
}

pub async fn a_previous_instance_writes_are_read<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("persisted")).await, "write");
    let second = recreated(f, dir);
    let all = ok(second.read_all_memories(None).await, "read all");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].frontmatter.id(), Some("persisted"));
    ok(second.invalidate_memory("persisted").await, "invalidate");
    assert!(ok(second.get_memory_by_id("persisted", None).await, "get").is_some());
}

pub async fn updating_an_unknown_id_creates_nothing<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let res = ok(
        s.update_memory(
            "ghost",
            &patch(&[("status", JsonValue::from("archived"))]),
            &[],
        )
        .await,
        "update",
    );
    assert_eq!(res, None);
    assert!(
        ok(s.read_all_memories(None).await, "read all").is_empty(),
        "an unknown id must not create a record"
    );
}

pub async fn record_recurrence_counts_and_leaves_the_rest<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let mut fm = memory("mem-1", "default");
    fm.set("accessCount", 3.0);
    fm.set("lastAccessed", "2026-02-01T00:00:00.000Z");
    ok(
        s.write_memory(MemoryWrite {
            frontmatter: fm,
            content: "original body".to_owned(),
        })
        .await,
        "write",
    );
    let before = get(&s, "mem-1").await;
    ok(
        s.record_recurrence("mem-1", "2026-03-02T00:00:00.000Z")
            .await,
        "bump 1",
    );
    ok(
        s.record_recurrence("mem-1", "2026-03-03T00:00:00.000Z")
            .await,
        "bump 2",
    );
    let after = get(&recreated(f, dir), "mem-1").await;
    let rec = after
        .frontmatter
        .get("recurrence")
        .unwrap_or_else(|| panic!("the bump must be stored"));
    assert_eq!(rec.get("count").and_then(JsonValue::as_f64), Some(2.0));
    assert_eq!(
        rec.get("firstSeen").and_then(JsonValue::as_str),
        Some("2026-03-02T00:00:00.000Z")
    );
    assert_eq!(
        rec.get("lastSeen").and_then(JsonValue::as_str),
        Some("2026-03-03T00:00:00.000Z")
    );
    assert_eq!(
        after.frontmatter.get("updated"),
        before.frontmatter.get("updated")
    );
    assert_eq!(after.content, before.content);
    assert_eq!(
        after
            .frontmatter
            .get("accessCount")
            .and_then(JsonValue::as_f64),
        Some(3.0)
    );
    assert_eq!(
        after
            .frontmatter
            .get("lastAccessed")
            .and_then(JsonValue::as_str),
        Some("2026-02-01T00:00:00.000Z")
    );
}

/// Needs a multi-threaded runtime.
pub async fn parallel_recurrence_across_instances_counts_every_bump<F>(f: &F, dir: &Path)
where
    F: StorageFactory,
    F::Storage: 'static,
{
    let first = fresh(f, dir).await;
    ok(first.write_memory(write("mem-1")).await, "write");
    let a = Arc::new(first);
    let b = Arc::new(recreated(f, dir));
    let mut tasks = Vec::new();
    for i in 0..20 {
        let s = if i % 2 == 0 {
            Arc::clone(&a)
        } else {
            Arc::clone(&b)
        };
        tasks.push(tokio::spawn(async move {
            s.record_recurrence("mem-1", "2026-03-04T00:00:00.000Z")
                .await
        }));
    }
    for t in tasks {
        ok(
            t.await.unwrap_or_else(|err| panic!("{err}")),
            "parallel bump",
        );
    }
    let rec = get(b.as_ref(), "mem-1")
        .await
        .frontmatter
        .get("recurrence")
        .cloned()
        .unwrap_or_else(|| panic!("the bumps must be stored"));
    assert_eq!(rec.get("count").and_then(JsonValue::as_f64), Some(20.0));
    assert_eq!(
        rec.get("firstSeen").and_then(JsonValue::as_str),
        Some("2026-03-04T00:00:00.000Z")
    );
}

/// Needs a multi-threaded runtime.
pub async fn a_bump_and_a_patch_serialize<F>(f: &F, dir: &Path)
where
    F: StorageFactory,
    F::Storage: 'static,
{
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-1")).await, "write");
    let s = Arc::new(s);
    let (patcher, bumper) = (Arc::clone(&s), Arc::clone(&s));
    let patched = tokio::spawn(async move {
        patcher
            .update_memory(
                "mem-1",
                &patch(&[
                    ("status", JsonValue::from("superseded")),
                    ("supersededBy", JsonValue::from("mem-2")),
                    ("updated", JsonValue::from("2026-03-01T00:00:00.000Z")),
                ]),
                &[],
            )
            .await
    });
    let bumped = tokio::spawn(async move {
        bumper
            .record_recurrence("mem-1", "2026-03-02T00:00:00.000Z")
            .await
    });
    ok(patched.await.unwrap_or_else(|err| panic!("{err}")), "patch");
    ok(bumped.await.unwrap_or_else(|err| panic!("{err}")), "bump");
    let after = get(&recreated(f, dir), "mem-1").await;
    assert_eq!(
        after.frontmatter.superseded_by(),
        Some("mem-2"),
        "the supersession patch must survive"
    );
    assert_eq!(
        after
            .frontmatter
            .get("recurrence")
            .and_then(|r| r.get("count"))
            .and_then(JsonValue::as_f64),
        Some(1.0),
        "the bump must survive"
    );
}

pub async fn recurrence_on_an_unknown_id_is_a_no_op<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    ok(
        s.record_recurrence("ghost", "2026-03-05T00:00:00.000Z")
            .await,
        "bump",
    );
    assert!(ok(s.read_all_memories(None).await, "read all").is_empty());
}

pub async fn two_roots_are_isolated<F: StorageFactory>(f: &F, a: &Path, b: &Path) {
    f.clear_all_static_caches();
    let sa = f.create(a);
    let sb = f.create(b);
    ok(sa.ensure_directories().await, "ensure a");
    ok(sb.ensure_directories().await, "ensure b");
    ok(sa.write_memory(write("only-in-a")).await, "write a");
    assert_eq!(
        ok(sb.get_memory_by_id("only-in-a", None).await, "get b"),
        None,
        "one root must not see another's records"
    );
    f.clear_all_static_caches();
}

pub async fn clear_removes_fields<F: StorageFactory>(f: &F, dir: &Path) {
    let s = fresh(f, dir).await;
    let mut fm = memory("mem-1", "default");
    fm.set("supersededBy", "mem-2");
    ok(
        s.write_memory(MemoryWrite {
            frontmatter: fm,
            content: "body".to_owned(),
        })
        .await,
        "write",
    );
    let updated = ok(
        s.update_memory(
            "mem-1",
            &patch(&[("status", JsonValue::from("active"))]),
            &["supersededBy"],
        )
        .await,
        "update",
    )
    .unwrap_or_else(|| panic!("the record must exist"));
    assert!(updated.frontmatter.get("supersededBy").is_none());
    let again = get(&recreated(f, dir), "mem-1").await;
    assert!(again.frontmatter.get("supersededBy").is_none());
}

/// Needs a multi-threaded runtime.
pub async fn concurrent_patches_to_one_id_all_land<F>(f: &F, dir: &Path)
where
    F: StorageFactory,
    F::Storage: 'static,
{
    let s = fresh(f, dir).await;
    ok(s.write_memory(write("mem-1")).await, "write");
    let s = Arc::new(s);
    let mut tasks = Vec::new();
    for i in 0..10 {
        let s = Arc::clone(&s);
        tasks.push(tokio::spawn(async move {
            let k = format!("k{i}");
            s.update_memory(
                "mem-1",
                &patch(&[(k.as_str(), JsonValue::from("set"))]),
                &[],
            )
            .await
        }));
    }
    for t in tasks {
        ok(
            t.await.unwrap_or_else(|err| panic!("{err}")),
            "concurrent patch",
        );
    }
    let after = get(&recreated(f, dir), "mem-1").await;
    for i in 0..10 {
        assert_eq!(
            after.frontmatter.get(&format!("k{i}")),
            Some(&JsonValue::from("set")),
            "k{i} was lost to a concurrent patch"
        );
    }
}

pub async fn state_documents_and_streams<S: StateStore>(s: &S) {
    let key = "state/sample.json";
    assert_eq!(ok(s.read(key).await, "read missing"), None);
    let r0 = ok(s.revision().await, "revision");
    ok(s.write(key, "a").await, "write");
    assert_ne!(
        ok(s.revision().await, "revision"),
        r0,
        "a write moves the revision"
    );
    assert_eq!(ok(s.read(key).await, "read"), Some("a".to_owned()));
    ok(s.append(key, "b\n").await, "append");
    assert_eq!(ok(s.read(key).await, "read"), Some("ab\n".to_owned()));
    ok(s.write(key, "c").await, "rewrite");
    assert_eq!(ok(s.read(key).await, "read"), Some("c".to_owned()));
    ok(s.append("events/log.jsonl", "x\n").await, "append new");
    assert_eq!(
        ok(s.read("events/log.jsonl").await, "read stream"),
        Some("x\n".to_owned())
    );
    ok(s.write("state/empty.json", "").await, "write empty");
    assert_eq!(
        ok(s.read("state/empty.json").await, "read empty"),
        Some(String::new())
    );
    ok(s.remove(key).await, "remove");
    assert_eq!(ok(s.read(key).await, "read removed"), None);
    ok(s.remove(key).await, "remove absent");
    for bad in ["", "/abs", "a/../b", "a\\b"] {
        assert!(s.read(bad).await.is_err(), "{bad:?} must be refused");
    }
}

pub async fn state_lists_by_prefix<S: StateStore>(s: &S) {
    ok(s.write("costs/a.json", "{}").await, "write a");
    ok(s.append("costs/nested/b.jsonl", "{}\n").await, "append b");
    ok(s.write("other/x.json", "{}").await, "write x");
    assert_eq!(
        ok(s.list("costs/").await, "list"),
        ["costs/a.json", "costs/nested/b.jsonl"]
    );
    assert_eq!(
        ok(s.list("").await, "list all"),
        ["costs/a.json", "costs/nested/b.jsonl", "other/x.json"]
    );
    assert!(ok(s.list("none/").await, "list none").is_empty());
}

pub async fn state_reads_a_tail_window<S: StateStore>(s: &S) {
    assert!(s.has_read_tail());
    let key = "team/ingest-journal.jsonl";
    for i in 1..=5 {
        ok(s.append(key, &format!("l{i}\n")).await, "append");
    }
    let tail = s
        .read_tail(key, 6)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("an existing stream has a tail"));
    assert_eq!(tail.text, "l4\nl5\n");
    assert!(!tail.from_start);
    let tail = s
        .read_tail(key, 7)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("an existing stream has a tail"));
    assert_eq!(tail.text, "\nl4\nl5\n", "the window cuts inside a row");
    let whole = s
        .read_tail(key, 15)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("an existing stream has a tail"));
    assert_eq!(whole.text, "l1\nl2\nl3\nl4\nl5\n");
    assert!(whole.from_start);
    assert!(matches!(
        s.read_tail("team/missing.jsonl", 10).await,
        Ok(None)
    ));

    ok(s.write("doc.jsonl", "head\n").await, "write");
    ok(s.append("doc.jsonl", "x\n").await, "append");
    let both = s
        .read_tail("doc.jsonl", 1000)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("a document has a tail"));
    assert_eq!(both.text, "head\nx\n");
    assert!(both.from_start);
    let cut = s
        .read_tail("doc.jsonl", 4)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("a document has a tail"));
    assert_eq!(cut.text, "d\nx\n");
    assert!(!cut.from_start);
}

/// Needs a multi-threaded runtime.
pub async fn state_with_lock_serializes_read_modify_write<S>(s: &S)
where
    S: StateStore + Clone + 'static,
{
    let key = "state/counter.json";
    ok(s.write(key, "0").await, "seed");
    let mut tasks = Vec::new();
    for _ in 0..20 {
        let s = s.clone();
        tasks.push(tokio::spawn(async move {
            let inner = s.clone();
            s.with_lock(key, || async move {
                let n: u32 = ok(inner.read(key).await, "read")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or_default();
                tokio::task::yield_now().await;
                ok(inner.write(key, &(n + 1).to_string()).await, "write");
            })
            .await;
        }));
    }
    for t in tasks {
        t.await.unwrap_or_else(|err| panic!("{err}"));
    }
    assert_eq!(ok(s.read(key).await, "read"), Some("20".to_owned()));
}

fn space(id: &str, dims: u32) -> SpaceHeader {
    SpaceHeader {
        id: id.to_owned(),
        model: "m".to_owned(),
        dimensions: dims,
        revision: None,
    }
}

fn vrow(ns: &str, space: &str, hash: &str, id: &str, v: &[f32]) -> VectorRow {
    VectorRow {
        namespace: ns.to_owned(),
        space_id: space.to_owned(),
        hash: hash.to_owned(),
        memory_id: id.to_owned(),
        v: v.to_vec(),
    }
}

pub async fn vectors_upsert_search_and_forget_by_space(vecs: &AnyVectorStore) {
    let a = space("m@2", 2);
    let rev0 = ok(vecs.revision().await, "revision");
    ok(
        vecs.upsert(
            &a,
            vec![
                vrow("team", "m@2", "h1", "x", &[1.0, 0.0]),
                vrow("team", "m@2", "h2", "y", &[0.0, 1.0]),
                vrow("team", "m@2", "h3", "w", &[1.0, 0.0]),
                vrow("other", "m@2", "h4", "z", &[1.0, 0.1]),
            ],
        )
        .await,
        "upsert",
    );
    assert_ne!(ok(vecs.revision().await, "revision"), rev0);

    let team = ["team".to_owned()];
    let hits = ok(vecs.search(&team, "m@2", &[1.0, 0.0], 2).await, "search");
    let ids: Vec<&str> = hits.iter().map(|h| h.memory_id.as_str()).collect();
    assert_eq!(ids, ["w", "x"], "ties break on id");
    assert!((hits[0].score - 1.0).abs() < 1e-6, "{}", hits[0].score);
    let both = ok(
        vecs.search(
            &["team".to_owned(), "other".to_owned()],
            "m@2",
            &[1.0, 0.0],
            10,
        )
        .await,
        "search",
    );
    let ids: Vec<&str> = both.iter().map(|h| h.memory_id.as_str()).collect();
    assert_eq!(ids, ["w", "x", "z", "y"]);
    assert!(both[3].score.abs() < 1e-6, "{}", both[3].score);

    let bad = vecs
        .upsert(&a, vec![vrow("team", "m@2", "h9", "q", &[1.0])])
        .await;
    assert!(bad.is_err(), "a row of the wrong width must be refused");

    ok(
        vecs.upsert(
            &space("n@3", 3),
            vec![vrow("team", "n@3", "h1", "x", &[1.0, 0.0, 0.0])],
        )
        .await,
        "upsert",
    );
    let status = ok(vecs.space_status("team", "m@2").await, "status");
    assert!(status.configured_present);
    let others: Vec<&str> = status.other_spaces.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(others, ["n@3"]);
    assert_eq!(status.other_spaces[0].dimensions, 3);
    let fresh = ok(vecs.space_status("empty", "m@2").await, "status");
    assert!(!fresh.configured_present && fresh.other_spaces.is_empty());

    let looked = ok(
        vecs.lookup("team", "m@2", &["h2".to_owned(), "nope".to_owned()])
            .await,
        "lookup",
    );
    assert_eq!(looked.len(), 1);
    assert_eq!(looked[0].memory_id, "y");
    assert_eq!(looked[0].v, vec![0.0, 1.0]);

    ok(
        vecs.upsert(&a, vec![vrow("team", "m@2", "h2", "y2", &[0.5, 0.5])])
            .await,
        "re-upsert",
    );
    let looked = ok(
        vecs.lookup("team", "m@2", &["h2".to_owned()]).await,
        "lookup",
    );
    assert_eq!(looked[0].memory_id, "y2");
    assert_eq!(looked[0].v, vec![0.5, 0.5]);

    let before = ok(vecs.revision().await, "revision");
    ok(vecs.forget("team", "nobody").await, "forget");
    assert_eq!(ok(vecs.revision().await, "revision"), before);
    ok(vecs.forget("team", "x").await, "forget");
    assert_ne!(ok(vecs.revision().await, "revision"), before);
    assert_eq!(ok(vecs.count("team", "m@2").await, "count"), 2);
    assert_eq!(ok(vecs.count("team", "n@3").await, "count"), 0);
    let hits = ok(vecs.search(&team, "m@2", &[1.0, 0.0], 10).await, "search");
    assert!(
        hits.iter().all(|h| h.memory_id != "x"),
        "the cache must drop forgotten rows"
    );

    let page = ok(vecs.iter("team", "m@2", None, 1).await, "iter");
    assert_eq!(page.len(), 1);
    let rest = ok(
        vecs.iter("team", "m@2", Some(&page[0].hash), 10).await,
        "iter",
    );
    assert_eq!(rest.len(), 1);
    assert!(rest[0].hash > page[0].hash);
}
