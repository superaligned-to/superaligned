use std::sync::Arc;

use memory_core::category_vocab::{CategoryDef, CategoryVocab};
use memory_core::entity_alias::build_alias_table;
use memory_core::js_json::JsonValue;
use memory_core::search::port::{SearchBackend, SearchOk, SearchOutcome, SearchQuery};
use memory_core::temporal::{is_current, parse_instant};
use memory_core::types::MemoryFile;
use memory_service::agent::extract::lookup::{Lookup, Snapshot};
use memory_service::correction_apply::{
    CorrectionApplyDeps, CorrectionApplyOutcome, CorrectionSuccessorFact, NoteCorrectionInput,
    apply_note_correction,
};
use memory_service::correction_ledger::read_corrections;
use memory_service::extraction::ExtractedFact;
use memory_service::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};
use memory_service::persist::{PersistDeps, PersistRequest, persist_facts};
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::port::{StorageFactory, StorageLike, StoreError};
use memory_tests::temp_dir;

const AT: &str = "2026-03-01T10:00:00.000Z";
const LATER: &str = "2026-03-02T10:00:00.000Z";
const OLD: &str = "Auth tokens last 15 minutes because refunds timed out in the billing module";
const NEW: &str = "Auth tokens last 20 minutes because refunds still timed out in billing";

struct Silent;

impl Transport for Silent {
    fn complete<'a>(
        &'a self,
        _request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async { Err(LlmError::message("no model in this test")) })
    }
}

struct NoSearch;

impl SearchBackend for NoSearch {
    fn search(&mut self, _query: &SearchQuery) -> SearchOutcome {
        SearchOutcome::Ok(SearchOk {
            lexical: Vec::new(),
            vector: Vec::new(),
            degraded: false,
            degraded_reason: None,
        })
    }

    fn reindex(&mut self, _namespace: &str) -> usize {
        0
    }
}

fn client() -> LlmClient {
    create_llm_client(LlmOptions {
        transport: Arc::new(Silent),
        max_in_flight: 1,
        max_queue: 1,
        models: Box::new(|| ("fast".to_owned(), "deep".to_owned())),
    })
}

fn vocab() -> CategoryVocab {
    CategoryVocab::extended(vec![CategoryDef {
        name: "fix_pattern".to_owned(),
        desc: String::new(),
        base_importance: 0.7,
    }])
    .unwrap_or_default()
}

fn fact(content: &str) -> ExtractedFact {
    ExtractedFact {
        content: content.to_owned(),
        category: "fix_pattern".to_owned(),
        subject: None,
        confidence: None,
        entity_ref: Some("module:auth".to_owned()),
        structured_attributes: None,
        tags: None,
        when: None,
        valid_at: None,
        quote: None,
        relations: Vec::new(),
        links: Vec::new(),
    }
}

async fn store() -> (memory_tests::TempDir, impl StorageLike) {
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let dir = temp_dir("memory-note-corrections-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|error| panic!("{error}"));

    (dir, storage)
}

async fn put<S: StorageLike>(storage: &S, ns: &str, content: &str) -> MemoryFile {
    let client = client();
    let categories = vocab();
    let now = || AT.to_owned();
    let outcome = persist_facts(
        &PersistDeps {
            categories: Some(&categories),
            judge_fragment: None,
            storage,
            client: &client,
            vectors: None,
            embeddings: None,
            never_store: Vec::new(),
            semantic_dedup_threshold: 0.92,
            importance_threshold: None,
            judge_enabled: Some(false),
            now: &now,
        },
        &PersistRequest {
            workspace: None,
            facts: vec![fact(content)],
            namespace: ns.to_owned(),
            namespaces: vec![ns.to_owned()],
            agent: None,
            session_key: "s1".to_owned(),
            source: "observe".to_owned(),
            document_ref: None,
            chunk_hash: None,
            observed_at: None,
            turns: Vec::new(),
        },
        &mut |_| {},
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    outcome
        .written
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("nothing written"))
}

fn id_of(file: &MemoryFile) -> String {
    file.frontmatter.id().unwrap_or_default().to_owned()
}

async fn correct<S: StorageLike>(
    dir: &std::path::Path,
    storage: &S,
    ns: &str,
    id: &str,
    text: Option<&str>,
) -> (CorrectionApplyOutcome, Option<MemoryFile>) {
    let client = client();
    let categories = vocab();
    let now = || LATER.to_owned();
    let namespace = ns.to_owned();
    let successor = |f: CorrectionSuccessorFact| -> TransportFuture<'_, Result<Option<MemoryFile>, StoreError>> {
        let (client, categories, now, namespace) = (&client, &categories, &now, namespace.clone());

        Box::pin(async move {
            let outcome = persist_facts(
                &PersistDeps {
                    categories: Some(categories),
                    judge_fragment: None,
                    storage,
                    client,
                    vectors: None,
                    embeddings: None,
                    never_store: Vec::new(),
                    semantic_dedup_threshold: 0.92,
                    importance_threshold: None,
                    judge_enabled: Some(false),
                    now,
                },
                &PersistRequest {
                    workspace: None,
                    facts: vec![ExtractedFact {
                        category: f.category,
                        entity_ref: f.entity_ref,
                        ..fact(&f.content)
                    }],
                    namespace: namespace.clone(),
                    namespaces: vec![namespace],
                    agent: None,
                    session_key: "s1".to_owned(),
                    source: "observe".to_owned(),
                    document_ref: None,
                    chunk_hash: None,
                    observed_at: None,
                    turns: Vec::new(),
                },
                &mut |_| {},
            )
            .await
            .map_err(StoreError::message)?;

            Ok(outcome.written.into_iter().next())
        })
    };
    let mut search = NoSearch;
    let mut deps = CorrectionApplyDeps {
        data_dir: dir,
        storage,
        search: &mut search,
        now: &now,
        confidence_floor: 0.5,
        persist_successor: &successor,
        alarm: None,
    };
    let res = apply_note_correction(
        &mut deps,
        &NoteCorrectionInput {
            namespace: ns.to_owned(),
            session_key: "s1".to_owned(),
            token_id: "t1".to_owned(),
            id: id.to_owned(),
            text: text.map(str::to_owned),
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    (res.outcome, res.successor)
}

async fn read<S: StorageLike>(storage: &S, id: &str) -> MemoryFile {
    storage
        .get_memory_by_id(id, None)
        .await
        .unwrap_or_else(|error| panic!("{error}"))
        .unwrap_or_else(|| panic!("memory {id} not found"))
}

fn text_of(file: &MemoryFile, key: &str) -> Option<String> {
    file.frontmatter
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

#[tokio::test]
async fn an_update_by_id_writes_a_successor_that_keeps_the_category_and_closes_the_target() {
    let (dir, storage) = store().await;
    let old = put(&storage, "main", OLD).await;
    let id = id_of(&old);

    let (outcome, successor) = correct(dir.path(), &storage, "main", &id, Some(NEW)).await;

    assert_eq!(outcome, CorrectionApplyOutcome::Applied);
    let successor = successor.unwrap_or_else(|| panic!("no successor"));
    assert_eq!(successor.frontmatter.category_name(), Some("fix_pattern"));
    assert_eq!(successor.content.trim(), NEW);

    let target = read(&storage, &id).await;
    assert_eq!(text_of(&target, "supersededBy"), Some(id_of(&successor)));
    assert_eq!(
        text_of(&target, "supersessionCause").as_deref(),
        Some("correction")
    );
    assert!(!is_current(
        &target.frontmatter,
        parse_instant(LATER).unwrap_or(f64::NAN)
    ));

    let ledger = read_corrections(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let applied: Vec<_> = ledger.iter().filter(|r| r.kind == "applied").collect();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].superseded_id.as_deref(), Some(id.as_str()));
    assert_eq!(
        applied[0].successor_id.as_deref(),
        Some(id_of(&successor).as_str())
    );
    assert_eq!(applied[0].polarity.as_deref(), Some("update"));
}

#[tokio::test]
async fn a_retraction_by_id_closes_the_target_and_writes_no_successor() {
    let (dir, storage) = store().await;
    let old = put(&storage, "main", OLD).await;
    let id = id_of(&old);

    let (outcome, successor) = correct(dir.path(), &storage, "main", &id, None).await;

    assert_eq!(outcome, CorrectionApplyOutcome::Applied);
    assert!(successor.is_none());

    let target = read(&storage, &id).await;
    assert!(text_of(&target, "supersededBy").is_none());
    assert!(!is_current(
        &target.frontmatter,
        parse_instant(LATER).unwrap_or(f64::NAN)
    ));

    let all = storage
        .read_all_memories(Some("main"))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(all.len(), 1);

    let ledger = read_corrections(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let applied: Vec<_> = ledger.iter().filter(|r| r.kind == "applied").collect();
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].polarity.as_deref(), Some("retract"));
    assert!(applied[0].successor_id.is_none());
}

#[tokio::test]
async fn an_unknown_id_changes_nothing() {
    let (dir, storage) = store().await;
    let old = put(&storage, "main", OLD).await;

    let (outcome, successor) =
        correct(dir.path(), &storage, "main", "mem-00000000", Some(NEW)).await;

    assert_eq!(outcome, CorrectionApplyOutcome::Unresolved);
    assert!(successor.is_none());
    assert!(text_of(&read(&storage, &id_of(&old)).await, "supersededBy").is_none());
}

#[tokio::test]
async fn an_id_in_another_namespace_is_not_corrected() {
    let (dir, storage) = store().await;
    let other = put(&storage, "other", OLD).await;
    let id = id_of(&other);

    let (outcome, successor) = correct(dir.path(), &storage, "main", &id, Some(NEW)).await;

    assert_eq!(outcome, CorrectionApplyOutcome::Unresolved);
    assert!(successor.is_none());

    let target = read(&storage, &id).await;
    assert!(text_of(&target, "supersededBy").is_none());
    assert!(is_current(
        &target.frontmatter,
        parse_instant(LATER).unwrap_or(f64::NAN)
    ));
}

#[tokio::test]
async fn a_second_correction_of_the_same_id_is_not_applied() {
    let (dir, storage) = store().await;
    let old = put(&storage, "main", OLD).await;
    let id = id_of(&old);

    let (first, _) = correct(dir.path(), &storage, "main", &id, Some(NEW)).await;
    let (second, successor) = correct(
        dir.path(),
        &storage,
        "main",
        &id,
        Some("Auth tokens last 30 minutes"),
    )
    .await;

    assert_eq!(first, CorrectionApplyOutcome::Applied);
    assert_eq!(second, CorrectionApplyOutcome::Unresolved);
    assert!(successor.is_none());
}

#[tokio::test]
async fn the_corrected_target_reads_as_replaced_and_the_successor_as_current() {
    let (dir, storage) = store().await;
    let old = put(&storage, "main", OLD).await;
    let id = id_of(&old);

    let (_, successor) = correct(dir.path(), &storage, "main", &id, Some(NEW)).await;
    let successor = successor.unwrap_or_else(|| panic!("no successor"));

    let files = storage
        .read_all_memories(Some("main"))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let snap = Snapshot::build(
        &files,
        build_alias_table(&[]),
        parse_instant(LATER).unwrap_or(f64::NAN),
        "main",
    );
    let mut left = 0usize;
    let view = snap
        .recall(
            "module:auth",
            1,
            false,
            &mut left,
            &mut std::collections::HashSet::new(),
        )
        .unwrap_or_else(|error| panic!("{error}"));

    let line_of = |needle: &str| {
        view.lines()
            .find(|l| l.starts_with(needle))
            .unwrap_or_default()
            .to_owned()
    };
    assert!(line_of(&id).contains("replaced"), "{view}");
    assert!(line_of(&id_of(&successor)).contains("current"), "{view}");
    assert!(snap.corrigible(&id).is_err());
    assert!(snap.corrigible(&id_of(&successor)).is_ok());
}
