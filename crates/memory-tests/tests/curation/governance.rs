//! The curation golden lane (part of `tests/curation/*`).
//!
//! `fixtures/curation/curation-cases.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-curation-fixture.mjs`
//! (needs `pnpm install`). This lane replays:
//!
//! - `governance`: the seeded corpus is rebuilt in a real filesystem store
//!   with the same composer, `propose`'s actions are compared, an applied run
//!   is compared by its manifest bytes and the memories' frontmatter/content
//!   after it, and a restore is compared by its outcome and the memories after
//!   it;
//! - `vectors`: the sidecar bytes an upsert appends (the frozen format), a
//!   reload's ranked search and `missing`, and the space-mismatch refusal with
//!   the bytes after the re-embed rewrite.

use memory_core::js_json::JsonValue;
use memory_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope,
    sealed_to_memory_write,
};
use memory_service::embeddings::make_space;
use memory_service::governance::{
    GovernanceDeps, GovernanceOptions, RetentionPolicy, manifest_path_for, propose, restore_run,
    run_governance,
};
use memory_service::vector_store::{VectorStore, sidecar_path};
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::port::{StorageFactory as _, StorageLike as _, StoreError};
use memory_tests::{TempDir, memory_frontmatter_entries, temp_dir};

const FIXTURE: &str = include_str!("../../../../fixtures/curation/curation-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

/// Key order is not part of the contract: canonicalize before comparing.
fn canonical(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(canonical).collect()),
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            JsonValue::Object(sorted)
        }
        other => other.clone(),
    }
}

fn ok<T>(result: Result<T, StoreError>, what: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> JsonValue {
    let line = serde_json::to_string(value).unwrap_or_else(|error| panic!("{error}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

/// Build the lane's store from the fixture's seed specs, using the same
/// composer the Node recorder used.
async fn seeded_store(case: &JsonValue) -> (TempDir, memory_store::filesystem::FsStorage) {
    let dir = temp_dir("memory-curation-governance-");
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    ok(storage.ensure_directories().await, "ensure_directories");
    storage.invalidate_cache();
    for seed in array(case, "seeds") {
        let name = text(seed, "name");
        let created = text(seed, "created");
        let derived_from: Option<Vec<String>> = seed
            .get("derivedFrom")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().unwrap_or_default().to_owned())
                    .collect()
            });
        let input = MemoryWriteInput {
            content: text(seed, "content").to_owned(),
            category: seed
                .get("category")
                .and_then(JsonValue::as_str)
                .unwrap_or("fact")
                .to_owned(),
            source: "fixture".to_owned(),
            namespace: text(case, "namespace").to_owned(),
            id: None,
            subject: None,
            confidence: None,
            tags: None,
            valid_at: None,
            invalid_at: None,
            observed_at: None,
            entity_ref: None,
            document_ref: None,
            chunk_hash: None,
            thread_id: None,
            agent: None,
            structured_attributes: None,
            importance: None,
            sources: None,
            links: None,
            supersedes: None,
            derived_from,
        };
        let mut sealed = compose_memory_envelope(
            &input,
            &EnvelopeContext {
                now: created.to_owned(),
                session_key: "fixture".to_owned(),
            },
            ComposeOptions { salvage: true },
        )
        .unwrap_or_else(|error| panic!("{name}: {}", error.message));
        sealed
            .frontmatter
            .set("id", JsonValue::String(format!("mem-{name}")));
        sealed
            .frontmatter
            .set("created", JsonValue::String(created.to_owned()));
        sealed
            .frontmatter
            .set("updated", JsonValue::String(created.to_owned()));
        for key in ["lastAccessed", "invalid_at", "supersededBy", "supersededAt"] {
            if let Some(value) = seed.get(key) {
                sealed.frontmatter.set(key, value.clone());
            }
        }
        for key in ["confidence", "importance", "status"] {
            if let Some(value) = seed.get(key) {
                sealed.frontmatter.set(key, value.clone());
            }
        }
        ok(
            storage.write_memory(sealed_to_memory_write(&sealed)).await,
            "write_memory",
        );
    }
    (dir, storage)
}

fn policy_of(case: &JsonValue) -> RetentionPolicy {
    let policy = field(case, "policy");
    RetentionPolicy {
        archive_after_days: field(policy, "archiveAfterDays").as_f64().unwrap_or(0.0),
        protected_categories: array(policy, "protectedCategories")
            .iter()
            .map(|item| item.as_str().unwrap_or_default().to_owned())
            .collect(),
    }
}

fn snapshot_json(files: &[memory_core::types::MemoryFile]) -> JsonValue {
    let mut out: Vec<JsonValue> = files
        .iter()
        .map(|file| {
            JsonValue::Object(vec![
                (
                    "id".to_owned(),
                    JsonValue::String(file.frontmatter.id().unwrap_or_default().to_owned()),
                ),
                (
                    "frontmatter".to_owned(),
                    JsonValue::Object(memory_frontmatter_entries(&file.frontmatter)),
                ),
                (
                    "content".to_owned(),
                    JsonValue::String(file.content.clone()),
                ),
            ])
        })
        .collect();
    out.sort_by(|left, right| text(left, "id").cmp(text(right, "id")));
    JsonValue::Array(out)
}

#[tokio::test]
async fn the_recorded_governance_pass_replays() {
    let fixture = fixture();
    let case = field(&fixture, "governance");
    let (_dir, storage) = seeded_store(case).await;
    let namespace = text(case, "namespace");
    let policy = policy_of(case);
    let now = text(case, "now");

    // propose, over the same corpus read.
    let corpus = ok(storage.read_all_memories(Some(namespace)).await, "read");
    let actions = propose(
        &corpus,
        &policy,
        memory_core::temporal::parse_instant(now).unwrap_or_default(),
    );
    assert_eq!(
        canonical(&JsonValue::Array(actions.iter().map(to_json).collect())),
        canonical(field(case, "propose")),
        "propose"
    );

    let deps = GovernanceDeps {
        storage: &storage,
        data_dir: _dir.path(),
        policy,
        now: &|| now.to_owned(),
    };
    let applied = run_governance(
        &deps,
        namespace,
        GovernanceOptions {
            apply: true,
            ..GovernanceOptions::default()
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
    let recorded = field(case, "apply");
    assert_eq!(applied.run_id, text(recorded, "runId"));
    assert!(applied.applied);
    assert_eq!(
        canonical(&JsonValue::Array(
            applied.actions.iter().map(to_json).collect()
        )),
        canonical(field(recorded, "actions")),
        "the applied action list"
    );
    let manifest_path = manifest_path_for(_dir.path(), &applied.run_id);
    let bytes = std::fs::read_to_string(&manifest_path).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(recorded, "manifestBytes"), "the manifest bytes");
    let after_apply = ok(storage.read_all_memories(Some(namespace)).await, "read");
    assert_eq!(
        canonical(&snapshot_json(&after_apply)),
        canonical(field(case, "afterApply")),
        "the memories after the applied run"
    );

    // restore is idempotent and puts the previous state back.
    let restored = restore_run(&deps, &applied.run_id)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let recorded_restore = field(case, "restore");
    assert_eq!(restored.run_id, text(recorded_restore, "runId"));
    assert_eq!(
        restored.restored,
        field(recorded_restore, "restored").as_f64().unwrap_or(0.0) as u32
    );
    assert_eq!(
        restored.already_current,
        field(recorded_restore, "alreadyCurrent")
            .as_f64()
            .unwrap_or(0.0) as u32
    );
    let after_restore = ok(storage.read_all_memories(Some(namespace)).await, "read");
    assert_eq!(
        canonical(&snapshot_json(&after_restore)),
        canonical(field(case, "afterRestore")),
        "the memories after the restore"
    );
    // A second restore is a no-op.
    let second = restore_run(&deps, &applied.run_id)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(second.already_current, restored.restored);
    assert_eq!(second.restored, 0);
}

#[tokio::test]
async fn the_recorded_sidecar_format_replays() {
    let fixture = fixture();
    let case = field(&fixture, "vectors");
    let dir = temp_dir("memory-curation-vectors-");
    let space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space")
            .get("revision")
            .and_then(JsonValue::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let store = VectorStore::open(dir.path(), "team", &space);
    let rows: Vec<(String, String, Vec<f64>)> = array(case, "rows")
        .iter()
        .map(|row| {
            (
                text(row, "id").to_owned(),
                text(row, "content").to_owned(),
                array(row, "vector")
                    .iter()
                    .map(|value| value.as_f64().unwrap_or(0.0))
                    .collect(),
            )
        })
        .collect();
    store
        .upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));
    let bytes = std::fs::read_to_string(sidecar_path(dir.path(), "team"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(case, "bytes"), "the sidecar bytes");

    // A fresh load ranks the same way.
    let reloaded = VectorStore::open(dir.path(), "team", &space);
    reloaded.load().await;
    let hits = reloaded
        .search(&[1.0, 0.0, 0.0], 2)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let expected = array(case, "search");
    assert_eq!(hits.len(), expected.len());
    for (hit, expected) in hits.iter().zip(expected) {
        assert_eq!(hit.id, text(expected, "id"));
        let expected_score = field(expected, "score").as_f64().unwrap_or_default();
        assert!(
            (hit.score - expected_score).abs() < 1e-12,
            "{}: {} vs {expected_score}",
            hit.id,
            hit.score
        );
    }

    // missing() reports only what is absent or stale: the recorder asked with
    // `mem-a`/alpha (present) and `mem-new`/delta (absent), and the fixture
    // holds the answer.
    let missing = reloaded
        .missing(&[
            ("mem-a".to_owned(), "alpha".to_owned()),
            ("mem-new".to_owned(), "delta".to_owned()),
        ])
        .await;
    let expected = array(case, "missing");
    assert_eq!(missing.len(), expected.len());
    for (entry, expected) in missing.iter().zip(expected) {
        assert_eq!(entry.0, text(expected, "id"));
        assert_eq!(entry.1, text(expected, "content"));
        assert_eq!(entry.2, text(expected, "hash"));
    }
}

#[tokio::test]
async fn the_recorded_space_mismatch_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "vectors"), "spaceMismatch");
    let dir = temp_dir("memory-curation-vectors-space-");
    // The recorded bytes came after the first space's rows; rebuild that file
    // through the sidecar's own writer.
    let source = field(&fixture, "vectors");
    let base_space = make_space(
        text(field(source, "space"), "model"),
        field(field(source, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        None,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let base = VectorStore::open(dir.path(), "team", &base_space);
    let rows: Vec<(String, String, Vec<f64>)> = array(source, "rows")
        .iter()
        .map(|row| {
            (
                text(row, "id").to_owned(),
                text(row, "content").to_owned(),
                array(row, "vector")
                    .iter()
                    .map(|value| value.as_f64().unwrap_or(0.0))
                    .collect(),
            )
        })
        .collect();
    base.upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    let other_space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space")
            .get("revision")
            .and_then(JsonValue::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let other = VectorStore::open(dir.path(), "team", &other_space);
    assert!(other.needs_reembedding().await);
    let error = other
        .search(&[1.0, 0.0, 0.0], 1)
        .await
        .err()
        .unwrap_or_else(|| panic!("a stale space must refuse to search"));
    assert_eq!(error, text(case, "searchError"));
    other
        .upsert(&[("mem-d".to_owned(), "delta".to_owned(), vec![0.0, 0.0, 1.0])])
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));
    let bytes = std::fs::read_to_string(sidecar_path(dir.path(), "team"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(case, "bytesAfterUpsert"), "the rewrite bytes");
}
