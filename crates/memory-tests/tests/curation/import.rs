//! The import golden lane (part of `tests/curation/*`).
//!
//! `fixtures/curation/import-cases.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-import-fixture.mjs` with a
//! stub model and a loopback server. The lane replays the chunker, the slug
//! rule, whole imports (progress events, outcome, memory bytes, model
//! requests), the job table and document manifest, and the source guards
//! (body parsing, path guard, public-address check, URL fetch).

#![recursion_limit = "256"]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use memory_core::js_json::JsonValue;
use memory_core::types::MemoryFile;
use memory_service::buffer::{Role, Turn};
use memory_service::chunk::Chunk;
use memory_service::chunk::{ChunkOptions, chunk_document};
use memory_service::extraction::{
    ExtractedFact, extraction_instruction, parse_extraction_output, transcript,
};
use memory_service::import::{
    BoxFut, ChunkPersisted, ImportDeps, ImportRequest, normalise_slug, persist_via_facts,
    retire_memory, run_import,
};
use memory_service::import_admin::{
    DocumentSource, ImportJobStart, ImportJobs, JobState, content_hash_of, documents_path_for,
    list_documents,
};
use memory_service::import_sources::{
    ImportSourceCode, ImportSourceError, ImportSourceKind, UrlFetchOptions, fetch_url_source,
    is_public_address, parse_import_source, read_path_source,
};
use memory_service::llm::{
    CompleteRequest, CompletionResult, LlmClient, LlmError, LlmOptions, Schema, Tier, Transport,
    TransportFuture, TransportRequest, create_llm_client, system_message, user_message,
};
use memory_service::persist::PersistDeps;
use memory_store::filesystem::{FS_STORAGE_FACTORY, FsStorage};
use memory_store::port::{StorageFactory as _, StorageLike as _};
use memory_tests::temp_dir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const FIXTURE: &str = include_str!("../../../../fixtures/curation/import-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|err| panic!("fixture is not JSON: {err}"))
}

fn field<'a>(val: &'a JsonValue, key: &str) -> &'a JsonValue {
    val.get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(val: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(val, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(val: &'a JsonValue, key: &str) -> &'a str {
    field(val, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn opt_str(val: &JsonValue, key: &str) -> Option<String> {
    val.get(key).and_then(JsonValue::as_str).map(str::to_owned)
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn s(val: &str) -> JsonValue {
    JsonValue::String(val.to_owned())
}

fn canonical(val: &JsonValue) -> JsonValue {
    match val {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(canonical).collect()),
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(k, v)| (k.clone(), canonical(v)))
                .collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            JsonValue::Object(sorted)
        }
        other => other.clone(),
    }
}

fn to_json<T: serde::Serialize>(val: &T) -> JsonValue {
    let line = serde_json::to_string(val).unwrap_or_else(|err| panic!("{err}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|err| panic!("{err}"))
}

fn uint(val: &JsonValue, key: &str) -> Option<usize> {
    val.get(key).and_then(JsonValue::as_f64).map(|n| n as usize)
}

fn result_of<T>(res: Result<T, String>, ok: impl FnOnce(T) -> JsonValue) -> JsonValue {
    match res {
        Ok(v) => obj(vec![("ok", ok(v))]),
        Err(msg) => obj(vec![("error", s(&msg))]),
    }
}

fn source_result(res: Result<String, ImportSourceError>) -> JsonValue {
    match res {
        Ok(v) => obj(vec![("ok", s(&v))]),
        Err(err) => obj(vec![
            ("error", s(&err.msg)),
            (
                "code",
                s(match err.code {
                    ImportSourceCode::BadRequest => "bad_request",
                    ImportSourceCode::TooLarge => "too_large",
                }),
            ),
        ]),
    }
}

fn expect_result(case: &JsonValue, actual: &JsonValue, name: &str) {
    for key in ["ok", "error", "code"] {
        assert_eq!(
            case.get(key).map(canonical),
            actual.get(key).map(canonical),
            "{name}: {key}"
        );
    }
}

#[test]
fn slugs_normalise_like_node() {
    for case in array(&fixture(), "slugs") {
        let input = field(case, "input");
        let actual = result_of(normalise_slug(input).map_err(|e| e.0), |v| s(&v));
        expect_result(case, &actual, &input.to_json_string());
    }
}

fn chunk_json(c: &Chunk) -> JsonValue {
    obj(vec![
        ("index", JsonValue::Number(c.index as f64)),
        (
            "breadcrumb",
            JsonValue::Array(c.breadcrumb.iter().map(|b| s(b)).collect()),
        ),
        ("text", s(&c.text)),
        ("hash", s(&c.hash)),
    ])
}

#[test]
fn chunks_split_like_node() {
    for case in array(&fixture(), "chunks") {
        let name = text(case, "name");
        let opts = ChunkOptions {
            max_chars: uint(field(case, "opts"), "maxChars"),
            max_chunks: uint(field(case, "opts"), "maxChunks"),
        };
        let actual = result_of(
            chunk_document(text(case, "text"), &opts).map_err(|e| e.0),
            |v| JsonValue::Array(v.iter().map(chunk_json).collect()),
        );
        expect_result(case, &actual, name);
    }
}

struct ModelStub {
    answers: BTreeMap<String, String>,
    seen: Mutex<Vec<(String, String)>>,
}

impl Transport for ModelStub {
    fn complete<'a>(
        &'a self,
        req: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let sys = req
                .messages
                .first()
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let user = req
                .messages
                .get(1)
                .map(|m| m.content.clone())
                .unwrap_or_default();
            self.seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((sys, user.clone()));
            match self.answers.get(&user) {
                Some(content) => Ok(CompletionResult {
                    content: content.clone(),
                    usage: None,
                }),
                None => Err(LlmError::message("the model refused the chunk")),
            }
        })
    }
}

fn model_answers(fx: &JsonValue) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let legacy = obj(vec![(
        "modelCalls",
        field(field(fx, "jobs"), "legacyModelCalls").clone(),
    )]);
    let groups = [
        array(fx, "imports").to_vec(),
        array(field(fx, "jobs"), "runs").to_vec(),
        vec![legacy],
    ];
    for step in groups.iter().flatten() {
        for call in step
            .get("modelCalls")
            .and_then(JsonValue::as_array)
            .unwrap_or(&[])
        {
            if let Some(answer) = call.get("answer") {
                out.insert(text(call, "user").to_owned(), answer.to_json_string());
            }
        }
    }
    out
}

fn stub_client(stub: Arc<ModelStub>) -> LlmClient {
    create_llm_client(LlmOptions {
        transport: stub,
        max_in_flight: 4,
        max_queue: 16,
        models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
    })
}

struct JsonSchema;

impl Schema for JsonSchema {
    fn parse(&self, val: &JsonValue) -> Result<JsonValue, String> {
        parse_extraction_output(val)
            .map(|out| out.to_json())
            .map_err(|issues| issues.message())
    }
}

fn legacy_instruction() -> String {
    [
        extraction_instruction().as_str(),
        "",
        "The turn below is an excerpt from a document, not a conversation. A fact it",
        "states about a system, tool or the world is subject \"world\"; use \"user\" only",
        "when the document speaks in the first person about its author, and \"agent\"",
        "only for what it attributes to an assistant.",
    ]
    .join("\n")
}

async fn extract_json(
    client: &LlmClient,
    now: &str,
    chunk: &Chunk,
) -> Result<Vec<ExtractedFact>, String> {
    let turns = [Turn {
        role: Role::User,
        content: chunk.text.clone(),
        at: now.to_owned(),
        token_id: None,
    }];
    let req = CompleteRequest::new(
        Tier::Fast,
        vec![
            system_message(legacy_instruction()),
            user_message(transcript(&turns)),
        ],
    );
    let val = client
        .parse_with_schema(&req, &JsonSchema)
        .await
        .map_err(|err| err.message)?;
    let out = parse_extraction_output(&val).map_err(|issues| issues.message())?;

    Ok(out
        .facts
        .into_iter()
        .map(|mut fact| {
            if fact.subject.is_none() {
                fact.subject = Some("world".to_owned());
            }
            fact
        })
        .collect())
}

struct Deps {
    storage: Arc<FsStorage>,
    client: Arc<LlmClient>,
    now: String,
    ns: String,
    slug: String,
}

impl ImportDeps for Deps {
    fn read_memories<'a>(&'a self, ns: &'a str) -> BoxFut<'a, Result<Vec<MemoryFile>, String>> {
        Box::pin(async move {
            self.storage
                .read_all_memories(Some(ns))
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn retire<'a>(&'a self, id: &'a str, at: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(retire_memory(self.storage.as_ref(), id, at))
    }

    fn extract<'a>(&'a self, chunk: &'a Chunk) -> BoxFut<'a, Result<Vec<ExtractedFact>, String>> {
        Box::pin(extract_json(&self.client, &self.now, chunk))
    }

    fn persist<'a>(
        &'a self,
        facts: &'a [ExtractedFact],
        chunk: &'a Chunk,
    ) -> BoxFut<'a, Result<ChunkPersisted, String>> {
        let storage = Arc::clone(&self.storage);
        let client = Arc::clone(&self.client);
        let (now, ns, slug) = (self.now.clone(), self.ns.clone(), self.slug.clone());
        let (facts, chunk) = (facts.to_vec(), chunk.clone());
        let handle = tokio::runtime::Handle::current();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                handle.block_on(async move {
                    let at = now.clone();
                    let now_fn = move || at.clone();
                    let deps = PersistDeps {
                        categories: None,
                        judge_fragment: None,
                        storage: storage.as_ref(),
                        client: client.as_ref(),
                        vectors: None,
                        embeddings: None,
                        never_store: Vec::new(),
                        semantic_dedup_threshold: 0.92,
                        importance_threshold: None,
                        judge_enabled: Some(false),
                        now: &now_fn,
                    };
                    persist_via_facts(&deps, &ns, &[], None, &slug, &facts, &chunk).await
                })
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn now(&self) -> String {
        self.now.clone()
    }
}

async fn new_store(prefix: &str) -> (memory_tests::TempDir, Arc<FsStorage>) {
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let dir = temp_dir(prefix);
    let storage = Arc::new(FS_STORAGE_FACTORY.create(dir.path()));
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (dir, storage)
}

fn deps_for(
    storage: &Arc<FsStorage>,
    client: &Arc<LlmClient>,
    now: &str,
    ns: &str,
    slug: &str,
) -> Deps {
    Deps {
        storage: Arc::clone(storage),
        client: Arc::clone(client),
        now: now.to_owned(),
        ns: ns.to_owned(),
        slug: slug.to_owned(),
    }
}

fn md_files(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path, out);
            } else if path.extension().is_some_and(|e| e == "md") {
                let rel = path
                    .strip_prefix(root)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                out.insert(rel, std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    visit(root, root, &mut out);
    out
}

fn seen_json(stub: &ModelStub, from: usize) -> Vec<JsonValue> {
    let seen = stub.seen.lock().unwrap_or_else(|e| e.into_inner());
    seen[from..]
        .iter()
        .map(|(sys, user)| obj(vec![("system", s(sys)), ("user", s(user))]))
        .collect()
}

fn expected_calls(step: &JsonValue) -> Vec<JsonValue> {
    array(step, "modelCalls")
        .iter()
        .map(|c| {
            obj(vec![
                ("system", s(text(c, "system"))),
                ("user", s(text(c, "user"))),
            ])
        })
        .collect()
}

fn slug_or_empty(raw: &str) -> String {
    normalise_slug(&s(raw)).unwrap_or_default()
}

#[tokio::test]
async fn the_recorded_imports_replay() {
    let fx = fixture();
    let stub = Arc::new(ModelStub {
        answers: model_answers(&fx),
        seen: Mutex::new(Vec::new()),
    });
    let client = Arc::new(stub_client(Arc::clone(&stub)));
    let (dir, storage) = new_store("memory-import-lane-").await;
    for step in array(&fx, "imports") {
        let name = text(step, "name");
        let seen_before = stub.seen.lock().unwrap_or_else(|e| e.into_inner()).len();
        let slug = slug_or_empty(text(step, "slug"));
        let deps = deps_for(
            &storage,
            &client,
            text(step, "now"),
            text(step, "namespace"),
            &slug,
        );
        let mut req = ImportRequest {
            slug: text(step, "slug").to_owned(),
            text: text(step, "text").to_owned(),
            namespace: text(step, "namespace").to_owned(),
            ..ImportRequest::default()
        };
        req.chunk_options.max_chunks = uint(step, "maxChunks");
        let mut progress: Vec<JsonValue> = Vec::new();
        let res = run_import(&deps, &req, &mut |p| progress.push(to_json(p))).await;
        let actual = result_of(res.map_err(|e| e.0), |o| to_json(&o));
        expect_result(step, &actual, name);
        assert_eq!(
            canonical(&JsonValue::Array(progress)),
            canonical(field(step, "progress")),
            "{name}: progress"
        );
        assert_eq!(
            seen_json(&stub, seen_before),
            expected_calls(step),
            "{name}: model requests"
        );
        let want: BTreeMap<String, String> = array(step, "files")
            .iter()
            .map(|f| (text(f, "path").to_owned(), text(f, "body").to_owned()))
            .collect();
        assert_eq!(md_files(dir.path()), want, "{name}: memory files");
    }
}

async fn settle(jobs: &ImportJobs, id: &str) -> JsonValue {
    for _ in 0..500 {
        if let Some(job) = jobs.get(id)
            && job.state != JobState::Running
        {
            return to_json(&job);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("job {id} did not settle");
}

#[tokio::test]
async fn the_recorded_jobs_and_manifest_replay() {
    let fx = fixture();
    let jobs_fx = field(&fx, "jobs");
    let stub = Arc::new(ModelStub {
        answers: model_answers(&fx),
        seen: Mutex::new(Vec::new()),
    });
    let client = Arc::new(stub_client(Arc::clone(&stub)));
    let (dir, storage) = new_store("memory-import-jobs-lane-").await;
    let clock = Arc::new(Mutex::new(String::new()));
    let tick = Arc::clone(&clock);
    let jobs = ImportJobs::new(dir.path(), move || {
        tick.lock().unwrap_or_else(|e| e.into_inner()).clone()
    });
    let after_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    for run in array(jobs_fx, "runs") {
        let name = text(run, "name");
        let now = text(run, "now");
        *clock.lock().unwrap_or_else(|e| e.into_inner()) = now.to_owned();
        let seen_before = stub.seen.lock().unwrap_or_else(|e| e.into_inner()).len();
        let (ns, slug) = (text(run, "ns"), text(run, "slug"));
        let src = field(run, "source");
        let kind = match text(src, "kind") {
            "path" => ImportSourceKind::Path,
            "url" => ImportSourceKind::Url,
            _ => ImportSourceKind::Text,
        };
        let throws = run.get("afterThrows").and_then(JsonValue::as_bool) == Some(true);
        let calls = Arc::clone(&after_calls);
        let id = jobs.start(ImportJobStart {
            namespace: ns.to_owned(),
            slug: slug.to_owned(),
            title: text(run, "title").to_owned(),
            source: DocumentSource {
                kind,
                value: opt_str(src, "value"),
            },
            text: text(run, "text").to_owned(),
            max_chunks: uint(run, "maxChunks"),
            deps: Arc::new(deps_for(&storage, &client, now, ns, slug)),
            after: Box::new(move |ns| {
                Box::pin(async move {
                    calls.lock().unwrap_or_else(|e| e.into_inner()).push(ns);
                    if throws {
                        return Err("after failed".to_owned());
                    }
                    Ok(())
                })
            }),
        });
        assert_eq!(id, text(run, "jobId"), "{name}: job id");
        let job = settle(&jobs, &id).await;
        assert_eq!(canonical(&job), canonical(field(run, "job")), "{name}: job");
        let made = stub.seen.lock().unwrap_or_else(|e| e.into_inner()).len() - seen_before;
        assert_eq!(made, array(run, "modelCalls").len(), "{name}: model calls");
    }
    assert_eq!(
        canonical(&JsonValue::Array(
            after_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|n| s(n))
                .collect()
        )),
        canonical(field(jobs_fx, "afterCalls"))
    );
    assert!(jobs.get("imp_missing").is_none());

    *clock.lock().unwrap_or_else(|e| e.into_inner()) = "2026-09-06T00:00:00.000Z".to_owned();
    let deps = deps_for(
        &storage,
        &client,
        "2026-09-06T00:00:00.000Z",
        "legacy",
        "old-doc",
    );
    let req = ImportRequest {
        slug: "old-doc".to_owned(),
        text: "# Old\n\n- an old claim\n\n## Part\n\n- another old claim".to_owned(),
        namespace: "legacy".to_owned(),
        ..ImportRequest::default()
    };
    run_import(&deps, &req, &mut |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let manifest = documents_path_for(dir.path(), "main");
    let rel = manifest
        .strip_prefix(dir.path())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert_eq!(rel, text(jobs_fx, "manifestPath"));
    assert_eq!(
        std::fs::read_to_string(&manifest).unwrap_or_default(),
        text(jobs_fx, "manifestBytes")
    );
    assert_eq!(
        documents_path_for(dir.path(), "legacy").exists(),
        jobs_fx.get("legacyManifest").and_then(JsonValue::as_bool) == Some(true)
    );
    for (ns, key) in [
        ("main", "listMain"),
        ("legacy", "listLegacy"),
        ("nobody", "listNone"),
    ] {
        let views = list_documents(dir.path(), storage.as_ref(), ns)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(to_json(&views), field(jobs_fx, key).clone(), "{key}");
    }
    assert_eq!(content_hash_of("héllo"), text(jobs_fx, "hashOfText"));
}

#[test]
fn source_bodies_parse_like_node() {
    for case in array(field(&fixture(), "sources"), "parse") {
        let res = parse_import_source(field(case, "body"));
        let actual = match res {
            Ok(src) => obj(vec![(
                "ok",
                obj(vec![
                    (
                        "kind",
                        s(match src.kind {
                            ImportSourceKind::Text => "text",
                            ImportSourceKind::Path => "path",
                            ImportSourceKind::Url => "url",
                        }),
                    ),
                    ("value", s(&src.val)),
                ]),
            )]),
            Err(err) => source_result(Err(err)),
        };
        expect_result(case, &actual, &field(case, "body").to_json_string());
    }
}

#[test]
fn public_addresses_match_node() {
    for case in array(field(&fixture(), "sources"), "addresses") {
        let addr = text(case, "addr");
        assert_eq!(
            Some(is_public_address(addr)),
            field(case, "public").as_bool(),
            "{addr}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn the_path_guard_replays() {
    let fx = fixture();
    let paths = field(field(&fx, "sources"), "paths");
    let root = temp_dir("memory-import-paths-lane-");
    let base = root.path().canonicalize().unwrap_or_else(|e| panic!("{e}"));
    for entry in array(paths, "tree") {
        let p = base.join(text(entry, "path"));
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        match text(entry, "kind") {
            "dir" => std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}")),
            "symlink" => std::os::unix::fs::symlink(text(entry, "target"), &p)
                .unwrap_or_else(|e| panic!("{e}")),
            _ => {
                let body = match uint(entry, "size") {
                    Some(n) => "x".repeat(n),
                    None => text(entry, "content").to_owned(),
                };
                std::fs::write(&p, body).unwrap_or_else(|e| panic!("{e}"));
            }
        }
    }
    let data = base.join("data");
    for case in array(paths, "cases") {
        let raw = text(case, "value");
        let val = raw.replace("<T>", &base.to_string_lossy());
        let actual = match read_path_source(&val, &data).await {
            Ok(body) if body.len() > 100 => obj(vec![(
                "ok",
                obj(vec![("length", JsonValue::Number(body.len() as f64))]),
            )]),
            other => source_result(other),
        };
        expect_result(case, &actual, raw);
    }
    let bare = temp_dir("memory-import-noroot-lane-");
    std::fs::create_dir_all(bare.path().join("data")).unwrap_or_else(|e| panic!("{e}"));
    let actual = source_result(read_path_source("a.md", &bare.path().join("data")).await);
    expect_result(field(paths, "noRoot"), &actual, "no import root");
}

fn json_str(val: &str) -> String {
    serde_json::to_string(val).unwrap_or_default()
}

async fn respond(mut sock: tokio::net::TcpStream, specs: Arc<JsonValue>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match sock.read(&mut tmp).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let mut lines = head.split("\r\n");
    let target = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .unwrap_or("/")
        .to_owned();
    let hdr = |name: &str| {
        lines
            .clone()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim().to_owned())
            })
            .unwrap_or_default()
    };
    let name = target
        .split('?')
        .next()
        .unwrap_or("")
        .trim_start_matches('/');
    let Some(spec) = specs.get(name) else {
        let _ = sock
            .write_all(b"HTTP/1.1 418 X\r\ncontent-length: 7\r\nconnection: close\r\n\r\nunknown")
            .await;
        return;
    };
    if spec.get("mode").and_then(JsonValue::as_str) == Some("echo") {
        let body = format!(
            "{{\"host\":{},\"url\":{},\"accept\":{}}}",
            json_str(&hdr("host")),
            json_str(&target),
            json_str(&hdr("accept"))
        );
        let out = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(out.as_bytes()).await;
        return;
    }
    if spec.get("hang").and_then(JsonValue::as_bool) == Some(true) {
        tokio::time::sleep(Duration::from_secs(60)).await;
        return;
    }
    let status = uint(spec, "status").unwrap_or(200);
    let mut out = format!("HTTP/1.1 {status} X\r\n");
    for (k, v) in spec
        .get("headers")
        .and_then(JsonValue::as_object)
        .unwrap_or(&[])
    {
        out.push_str(&format!("{k}: {}\r\n", v.as_str().unwrap_or_default()));
    }
    if let Some(chunks) = spec.get("chunks").and_then(JsonValue::as_array) {
        out.push_str("transfer-encoding: chunked\r\nconnection: close\r\n\r\n");
        for c in chunks {
            let c = c.as_str().unwrap_or_default();
            out.push_str(&format!("{:x}\r\n{c}\r\n", c.len()));
        }
        if spec.get("stall").and_then(JsonValue::as_bool) != Some(true) {
            out.push_str("0\r\n\r\n");
            let _ = sock.write_all(out.as_bytes()).await;
            return;
        }
        let _ = sock.write_all(out.as_bytes()).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        return;
    }
    let body = spec
        .get("body")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if status != 204 {
        out.push_str(&format!("content-length: {}\r\n", body.len()));
    }
    out.push_str(&format!("connection: close\r\n\r\n{body}"));
    let _ = sock.write_all(out.as_bytes()).await;
}

async fn serve(listener: TcpListener, specs: Arc<JsonValue>) {
    loop {
        let Ok((sock, _)) = listener.accept().await else {
            return;
        };
        tokio::spawn(respond(sock, Arc::clone(&specs)));
    }
}

#[tokio::test]
async fn the_url_fetch_guards_replay() {
    memory_bench::replay::install_crypto_provider();
    let fx = fixture();
    let urls = field(field(&fx, "sources"), "urls");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let dead = {
        let probe = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        probe.local_addr().map(|a| a.port()).unwrap_or(0)
    };
    let server = tokio::spawn(serve(listener, Arc::new(field(urls, "specs").clone())));
    for case in array(urls, "cases") {
        let name = text(case, "name");
        let url = text(case, "url")
            .replace("<PORT>", &port.to_string())
            .replace("<DEAD>", &dead.to_string());
        let mut opts = UrlFetchOptions::default();
        match case.get("resolve") {
            Some(JsonValue::Array(addrs)) => {
                let addrs: Vec<String> = addrs
                    .iter()
                    .filter_map(|a| a.as_str().map(str::to_owned))
                    .collect();
                opts.resolve = Some(Arc::new(move |_| {
                    let addrs = addrs.clone();
                    Box::pin(async move { Ok(addrs) })
                }));
            }
            Some(_) => {
                opts.resolve = Some(Arc::new(|_| {
                    Box::pin(async { Err("ENOTFOUND".to_owned()) })
                }));
            }
            None => {}
        }
        if case.get("allow").is_some() {
            opts.allow = Some(Arc::new(|a| a == "127.0.0.1"));
        }
        opts.cap = uint(case, "cap");
        opts.deadline_ms = uint(case, "deadlineMs").map(|n| n as u64);
        let actual = source_result(fetch_url_source(&url, &opts).await);
        let normalised = JsonValue::from_json_str(
            &actual
                .to_json_string()
                .replace(&port.to_string(), "<PORT>")
                .replace(&dead.to_string(), "<DEAD>"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        expect_result(case, &normalised, name);
    }
    server.abort();
}
