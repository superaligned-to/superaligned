//! The purge golden lane, part of `tests/curation/*`.
//!
//! `fixtures/curation/memory-ops-cases.json`'s `purge` section is recorded
//! from the running Node implementation by
//! `apps/server/scripts/generate-memory-ops-fixture.mjs`: a seeded corpus with
//! one record per gate, the three ledgers a purge erases from, and the vector
//! sidecar. Each run replays against a fresh store and compares the report,
//! the surviving memories and the bytes of every file the purge rewrites.

#[path = "memory_ops_common.rs"]
mod common;

use std::path::Path;

use common::{
    FaultyRemove, array, assert_bytes, canonical, field, file_bytes, fixture, flag, num,
    open_store, put_file, seed_all, snapshot_namespaces, text, to_json,
};
use memory_core::js_json::JsonValue;
use memory_service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
};
use memory_service::llm::TransportFuture;
use memory_service::purge::{PurgeDeps, PurgeOptions, purge_candidates, run_purge};
use memory_service::vector_store::vector_store_for;

struct Stub {
    space: EmbeddingSpace,
}

fn dim3(content: &str) -> Vec<f64> {
    let len = content.chars().count();
    vec![1.0, (len % 5) as f64, (len % 3) as f64]
}

impl Embeddings for Stub {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        Ok(self.space.clone())
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        Box::pin(async move { Ok(texts.iter().map(|text| dim3(text)).collect()) })
    }
}

async fn replay(fx: &JsonValue, run: &JsonValue) {
    let name = text(run, "name");
    let namespace = text(fx, "namespace");
    let now = text(fx, "now");
    let space = make_space(text(fx, "model"), num(fx, "dimensions"), None)
        .unwrap_or_else(|err| panic!("{err}"));
    let (dir, storage) = open_store("memory-purge-").await;
    seed_all(&storage, array(fx, "seeds")).await;
    let files = field(fx, "files").as_object().unwrap_or(&[]);
    for (rel, body) in files {
        if !rel.ends_with("vectors.jsonl") {
            put_file(dir.path(), rel, body.as_str().unwrap_or_default()).await;
        }
    }
    let with_embeddings = flag(run, "withEmbeddings");
    if with_embeddings {
        let rows: Vec<(String, String, Vec<f64>)> = array(fx, "vectorRows")
            .iter()
            .map(|row| {
                let vector = array(row, "vector")
                    .iter()
                    .map(|val| val.as_f64().unwrap_or(0.0))
                    .collect();
                (
                    text(row, "id").to_owned(),
                    text(row, "content").to_owned(),
                    vector,
                )
            })
            .collect();
        vector_store_for(dir.path(), namespace, &space)
            .upsert(&rows)
            .await
            .unwrap_or_else(|err| panic!("{}", err.message));
    }

    let fail_ids: Vec<String> = array(run, "failIds")
        .iter()
        .filter_map(|val| val.as_str().map(str::to_owned))
        .collect();
    let faulty = FaultyRemove {
        inner: &storage,
        fails: Box::new(move |locator: &Path| {
            let path = locator.to_string_lossy();
            fail_ids
                .iter()
                .any(|id| path.ends_with(&format!(":{id}")))
                .then(|| "disk on fire".to_owned())
        }),
    };
    let space_id = space.id.clone();
    let stub = Stub { space };
    let deps = PurgeDeps {
        storage: &faulty,
        data_dir: dir.path(),
        now: &|| now.to_owned(),
        embeddings: if with_embeddings { Some(&stub) } else { None },
    };
    let opts = PurgeOptions {
        window_days: num(run, "windowDays"),
        apply: flag(run, "apply"),
    };
    let report = run_purge(&deps, namespace, &opts)
        .await
        .unwrap_or_else(|err| panic!("{name}: {err}"));
    assert_eq!(
        canonical(&to_json(&report)),
        canonical(field(run, "report")),
        "{name}: report"
    );
    assert_eq!(
        snapshot_namespaces(&storage, &[namespace]).await,
        canonical(field(run, "memories")),
        "{name}: memories"
    );
    for (rel, expected) in field(run, "files").as_object().unwrap_or(&[]) {
        if rel.ends_with("vectors.jsonl") {
            if with_embeddings {
                let mut want: Vec<String> = expected
                    .as_str()
                    .unwrap_or_default()
                    .lines()
                    .skip(1)
                    .filter_map(|line| JsonValue::from_json_str(line).ok())
                    .filter_map(|row| row.get("id").and_then(JsonValue::as_str).map(str::to_owned))
                    .collect();
                want.sort();
                let db = memory_store::registry::vector_store_at(dir.path())
                    .unwrap_or_else(|| panic!("{name}: no vector store"));
                let mut got: Vec<String> = db
                    .iter(namespace, &space_id, None, 1000)
                    .await
                    .unwrap_or_else(|err| panic!("{err}"))
                    .into_iter()
                    .map(|row| row.memory_id)
                    .collect();
                got.sort();
                assert_eq!(got, want, "{name}: vector rows");
            }
            continue;
        }
        assert_bytes(name, rel, &file_bytes(dir.path(), rel).await, expected);
    }
}

#[tokio::test]
async fn the_recorded_purge_runs_replay() {
    let fx = fixture();
    let fx = field(&fx, "purge");
    for run in array(fx, "runs") {
        replay(fx, run).await;
    }
}

#[test]
fn candidates_are_ordered_by_id() {
    let fx = fixture();
    let fx = field(&fx, "purge");
    let files: Vec<memory_core::types::MemoryFile> = array(fx, "seeds")
        .iter()
        .map(|seed| memory_core::types::MemoryFile {
            locator: format!("main/{}.md", text(field(seed, "frontmatter"), "id")),
            frontmatter: common::write_of(seed).frontmatter,
            content: text(seed, "content").to_owned(),
        })
        .collect();
    let now = memory_core::temporal::parse_instant(text(fx, "now")).unwrap_or(f64::NAN);
    let ids: Vec<String> = purge_candidates(&files, 30.0, now)
        .into_iter()
        .map(|cand| cand.id)
        .collect();
    assert_eq!(ids, ["mem-arch-old", "mem-fails", "mem-forgot-old"]);
}
