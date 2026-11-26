use bfm_core::vocab::Vocabulary as Compiled;
use bfm_service::persist::{
    PersistDeps, PersistOutcome, PersistRequest, Provenance, persist_facts,
};
use bfm_service::profile::{Category, compile, default_profile};
use bfm_store::port::StorageLike;
use bfm_tests::temp_dir;
use bfm_worker::extraction::ExtractedFact;
use serde_json::Value;

const AT: &str = "2026-03-01T10:00:00.000Z";
const PLAIN: &str = "a plain statement about the billing module that is long enough to count";

fn vocab(name: &str, base_importance: f64) -> Compiled {
    let mut profile = default_profile().clone();
    profile.categories.push(Category {
        name: name.to_owned(),
        desc: String::new(),
        extract: true,
        base_importance,
    });
    compile(&profile).unwrap_or_else(|e| panic!("{e}"))
}

fn fact(content: &str, category: &str) -> ExtractedFact {
    ExtractedFact {
        content: content.to_owned(),
        category: category.to_owned(),
        subject: None,
        confidence: None,
        entity_ref: None,
        structured_attributes: None,
        tags: None,
        when: None,
        valid_at: None,
        quote: None,
        relations: Vec::new(),
        links: Vec::new(),
    }
}

fn score_of(file: &bfm_core::types::MemoryFile) -> f64 {
    file.frontmatter
        .get("importance")
        .and_then(|value| value.get("score"))
        .and_then(Value::as_f64)
        .unwrap_or(-1.0)
}

async fn persist_one<S: StorageLike>(
    storage: &S,
    vocab: &Compiled,
    content: &str,
    category: &str,
) -> Result<PersistOutcome, String> {
    let now = || AT.to_owned();

    persist_facts(
        &PersistDeps {
            vocab,
            judge_fragment: None,
            storage,
            vectors: None,
            embeddings: None,
            never_store: Vec::new(),
            semantic_dedup_threshold: 0.92,
            importance_threshold: None,
            judge: None,
            now: &now,
        },
        &PersistRequest {
            workspace: None,
            facts: vec![fact(content, category)],
            namespace: "main".to_owned(),
            namespaces: vec!["main".to_owned()],
            agent: None,
            session_key: "s1".to_owned(),
            source: "write".to_owned(),
            document_ref: None,
            chunk_hash: None,
            observed_at: None,
            provenance: Provenance::default(),
            actor: None,
            turns: Vec::new(),
        },
        &mut |_| {},
    )
    .await
}

async fn store() -> (bfm_tests::TempDir, impl StorageLike) {
    let dir = temp_dir("memory-categories-");
    let storage = dir.storage();
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    (dir, storage)
}

#[tokio::test]
async fn a_custom_category_is_written_scored_and_read_back() {
    let (_dir, storage) = store().await;
    let fix = vocab("fix_pattern", 0.7);

    let outcome = persist_one(&storage, &fix, PLAIN, "fix_pattern")
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    let written = outcome
        .written
        .first()
        .unwrap_or_else(|| panic!("nothing written"));
    assert_eq!(written.frontmatter.category_name(), Some("fix_pattern"));
    assert_eq!(score_of(written), 0.7);

    let id = written.frontmatter.id().unwrap_or_default().to_owned();
    let read = storage
        .get_memory_by_id(&id, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"))
        .unwrap_or_else(|| panic!("memory not found"));
    assert_eq!(read.frontmatter.category_name(), Some("fix_pattern"));
}

#[tokio::test]
async fn a_boost_on_a_high_custom_base_importance_clamps_to_one() {
    let (_dir, storage) = store().await;
    let gotcha = vocab("gotcha", 0.95);

    let outcome = persist_one(
        &storage,
        &gotcha,
        "never expose the credential during the production migration, it is required",
        "gotcha",
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    let written = outcome
        .written
        .first()
        .unwrap_or_else(|| panic!("nothing written"));
    assert_eq!(score_of(written), 1.0);
}

#[tokio::test]
async fn an_unknown_category_is_a_clear_error_under_the_builtin_vocabulary() {
    let (_dir, storage) = store().await;

    let outcome = persist_one(&storage, &bfm_tests::vocab(), PLAIN, "fix_pattern").await;

    let message = outcome.map_or_else(|error| error, |_| String::new());
    assert!(
        message.starts_with("category must be one of: fact, decision"),
        "{message}"
    );
}

#[tokio::test]
async fn a_builtin_category_still_writes_without_a_vocabulary() {
    let (_dir, storage) = store().await;

    let outcome = persist_one(&storage, &bfm_tests::vocab(), PLAIN, "decision")
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    let written = outcome
        .written
        .first()
        .unwrap_or_else(|| panic!("nothing written"));
    assert_eq!(written.frontmatter.category_name(), Some("decision"));
    assert_eq!(score_of(written), 0.75);
}

#[tokio::test]
async fn relations_and_links_of_a_fact_are_stored_with_the_note() {
    let (_dir, storage) = store().await;
    let now = || AT.to_owned();
    let mut f = fact(PLAIN, "fact");
    f.entity_ref = Some("module:billing".to_owned());
    f.relations = vec![("depends_on".to_owned(), "module:auth".to_owned())];
    f.links = vec![("elaborates".to_owned(), "mem-aaaaaaaa".to_owned())];

    let outcome = persist_facts(
        &PersistDeps {
            vocab: &bfm_tests::vocab(),
            judge_fragment: None,
            storage: &storage,
            vectors: None,
            embeddings: None,
            never_store: Vec::new(),
            semantic_dedup_threshold: 0.92,
            importance_threshold: None,
            judge: None,
            now: &now,
        },
        &PersistRequest {
            workspace: None,
            facts: vec![f],
            namespace: "main".to_owned(),
            namespaces: vec!["main".to_owned()],
            agent: None,
            session_key: "s1".to_owned(),
            source: "observe".to_owned(),
            document_ref: None,
            chunk_hash: None,
            observed_at: None,
            provenance: Provenance::default(),
            actor: None,
            turns: Vec::new(),
        },
        &mut |_| {},
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    let id = outcome
        .written
        .first()
        .and_then(|w| w.frontmatter.id())
        .unwrap_or_default()
        .to_owned();
    let read = storage
        .get_memory_by_id(&id, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"))
        .unwrap_or_else(|| panic!("memory not found"));
    let rel = read
        .frontmatter
        .get("relations")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let links = read
        .frontmatter
        .get("links")
        .map(Value::to_string)
        .unwrap_or_default();

    assert_eq!(rel.get("type").and_then(Value::as_str), Some("depends_on"));
    assert_eq!(
        rel.get("target").and_then(Value::as_str),
        Some("module:auth")
    );
    assert!(
        links.contains("mem-aaaaaaaa") && links.contains("elaborates"),
        "{links}"
    );
}
