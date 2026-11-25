//! The backend-agnostic storage contract: every scenario is generic over a
//! `StateStore` (documents and streams) or runs on a vector store, and each
//! backend's lane runs them all. Layout-specific checks stay in that
//! backend's own lane.

use bfm_core::types::{MemoryCategory, MemoryFrontmatter, MemoryWrite};
use bfm_store::port::{StateStore, StoreError};
use bfm_store::vectors::{AnyVectorStore, SpaceHeader, VectorRow};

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
    let key = "team/ingest-log.jsonl";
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
