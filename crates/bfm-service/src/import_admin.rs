use bfm_core::log;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bfm_core::js_json::JsonValue;
use bfm_core::namespaces::encode_namespace;
use bfm_core::temporal::is_current;
use bfm_store::ledger::one_per_file;
use bfm_store::port::StorageLike;
use bfm_store::registry::read_state;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::import::{BoxFut, ImportDeps, ImportOutcome, ImportProgress, ImportRequest, run_import};
use crate::import_sources::ImportSourceKind;
use crate::sha1::sha1_hex;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSource {
    pub kind: ImportSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRevision {
    pub hash: String,
    pub at: String,
    pub chunks: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DocumentRecord {
    slug: String,
    title: String,
    source: DocumentSource,
    revisions: Vec<DocumentRevision>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentView {
    pub slug: String,
    pub title: String,
    pub source: DocumentSource,
    pub content_hash: String,
    pub imported_at: String,
    pub chunks: usize,
    pub memories: usize,
    pub revisions: Vec<DocumentRevision>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum JobProgress {
    Counts(ImportProgress),
    Done(ImportOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportJob {
    pub id: String,
    pub slug: String,
    pub namespace: String,
    pub state: JobState,
    pub started_at: String,
    pub progress: JobProgress,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ImportOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[must_use]
pub fn content_hash_of(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[must_use]
pub fn documents_path_for(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir
        .join(encode_namespace(namespace))
        .join("documents.json")
}

async fn read_records(data_dir: &Path, namespace: &str) -> Result<Vec<DocumentRecord>, String> {
    let raw = match read_state(&documents_path_for(data_dir, namespace)).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(Vec::new()),
        Err(err) if err.is_persistence() => return Err(err.to_string()),
        Err(_) => return Ok(Vec::new()),
    };
    #[derive(Deserialize)]
    struct Manifest {
        documents: Vec<DocumentRecord>,
    }
    Ok(serde_json::from_str::<Manifest>(&raw).map_or_else(|_| Vec::new(), |m| m.documents))
}

async fn write_records(
    data_dir: &Path,
    namespace: &str,
    records: &[DocumentRecord],
) -> Result<(), String> {
    #[derive(Serialize)]
    struct Manifest<'a> {
        documents: &'a [DocumentRecord],
    }
    let body = serde_json::to_string_pretty(&Manifest { documents: records })
        .map_err(|err| err.to_string())?;
    bfm_store::registry::write_state_file(
        &documents_path_for(data_dir, namespace),
        &format!("{body}\n"),
    )
    .await
    .map_err(|err| err.to_string())
}

#[derive(Clone, Debug)]
pub struct RevisionEntry {
    pub slug: String,
    pub title: String,
    pub source: DocumentSource,
    pub hash: String,
    pub at: String,
    pub chunks: usize,
}

pub async fn record_revision(
    data_dir: &Path,
    namespace: &str,
    entry: RevisionEntry,
) -> Result<(), String> {
    let target = documents_path_for(data_dir, namespace);
    one_per_file(&target, || async move {
        let records = read_records(data_dir, namespace).await?;
        let mut revisions: Vec<DocumentRevision> = records
            .iter()
            .find(|r| r.slug == entry.slug)
            .map(|r| r.revisions.clone())
            .unwrap_or_default();
        revisions.retain(|r| r.hash != entry.hash);
        revisions.push(DocumentRevision {
            hash: entry.hash,
            at: entry.at,
            chunks: entry.chunks,
        });
        let mut next: Vec<DocumentRecord> = records
            .into_iter()
            .filter(|r| r.slug != entry.slug)
            .collect();
        next.push(DocumentRecord {
            slug: entry.slug,
            title: entry.title,
            source: entry.source,
            revisions,
        });
        write_records(data_dir, namespace, &next).await
    })
    .await
}

struct SlugAcc {
    memories: usize,
    chunks: Vec<String>,
    latest: String,
}

pub async fn list_documents<S: StorageLike>(
    data_dir: &Path,
    storage: &S,
    namespace: &str,
) -> Result<Vec<DocumentView>, String> {
    let records = read_records(data_dir, namespace).await?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64);
    let mut order: Vec<String> = Vec::new();
    let mut by_slug: HashMap<String, SlugAcc> = HashMap::new();
    let memories = storage
        .read_all_memories(Some(namespace))
        .await
        .map_err(|err| err.to_string())?;
    for m in &memories {
        let Some(slug) = m.frontmatter.get("documentRef").and_then(JsonValue::as_str) else {
            continue;
        };
        if !by_slug.contains_key(slug) {
            order.push(slug.to_owned());
        }
        let acc = by_slug.entry(slug.to_owned()).or_insert_with(|| SlugAcc {
            memories: 0,
            chunks: Vec::new(),
            latest: String::new(),
        });
        if is_current(&m.frontmatter, now_ms) {
            acc.memories += 1;
            if let Some(h) = m.frontmatter.get("chunkHash").and_then(JsonValue::as_str)
                && !acc.chunks.iter().any(|c| c == h)
            {
                acc.chunks.push(h.to_owned());
            }
        }
        if let Some(created) = m.frontmatter.created()
            && created > acc.latest.as_str()
        {
            acc.latest = created.to_owned();
        }
    }

    let mut views: Vec<DocumentView> = Vec::new();
    for r in &records {
        let acc = by_slug.get(&r.slug);
        let latest = r.revisions.last();
        let mut older: Vec<DocumentRevision> =
            r.revisions[..r.revisions.len().saturating_sub(1)].to_vec();
        older.reverse();
        views.push(DocumentView {
            slug: r.slug.clone(),
            title: r.title.clone(),
            source: r.source.clone(),
            content_hash: latest.map(|l| l.hash.clone()).unwrap_or_default(),
            imported_at: latest
                .map(|l| l.at.clone())
                .or_else(|| acc.map(|a| a.latest.clone()))
                .unwrap_or_default(),
            chunks: latest
                .map(|l| l.chunks)
                .or_else(|| acc.map(|a| a.chunks.len()))
                .unwrap_or(0),
            memories: acc.map_or(0, |a| a.memories),
            revisions: older,
        });
    }
    for slug in &order {
        if records.iter().any(|r| &r.slug == slug) {
            continue;
        }
        let Some(acc) = by_slug.get(slug) else {
            continue;
        };
        let mut hashes = acc.chunks.clone();
        hashes.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        views.push(DocumentView {
            slug: slug.clone(),
            title: slug.clone(),
            source: DocumentSource {
                kind: ImportSourceKind::Text,
                value: None,
            },
            content_hash: content_hash_of(&hashes.join("\n")),
            imported_at: acc.latest.clone(),
            chunks: acc.chunks.len(),
            memories: acc.memories,
            revisions: Vec::new(),
        });
    }
    views.sort_by(|a, b| {
        b.imported_at
            .encode_utf16()
            .cmp(a.imported_at.encode_utf16())
    });
    Ok(views)
}

pub type AfterFn = Box<dyn FnOnce(String) -> BoxFut<'static, Result<(), String>> + Send>;

pub struct ImportJobStart {
    pub namespace: String,
    pub slug: String,
    pub title: String,
    pub source: DocumentSource,
    pub text: String,
    pub max_chunks: Option<usize>,
    pub deps: Arc<dyn ImportDeps>,
    pub after: AfterFn,
}

const MAX_JOBS: usize = 64;

type Now = Arc<dyn Fn() -> String + Send + Sync>;

#[derive(Clone)]
pub struct ImportJobs {
    data_dir: PathBuf,
    now: Now,
    jobs: Arc<Mutex<Vec<ImportJob>>>,
}

fn with_job(jobs: &Mutex<Vec<ImportJob>>, id: &str, f: impl FnOnce(&mut ImportJob)) {
    let mut guard = jobs.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(job) = guard.iter_mut().find(|j| j.id == id) {
        f(job);
    }
}

async fn run_job(
    jobs: Arc<Mutex<Vec<ImportJob>>>,
    data_dir: PathBuf,
    now: Now,
    id: String,
    namespace: String,
    slug: String,
    opts: ImportJobStart,
) {
    let mut req = ImportRequest {
        slug: slug.clone(),
        text: opts.text.clone(),
        namespace: namespace.clone(),
        ..ImportRequest::default()
    };
    if let Some(n) = opts.max_chunks {
        req.chunk_options.max_chunks = Some(n);
    }
    let track = Arc::clone(&jobs);
    let track_id = id.clone();
    let mut on_progress = move |p: &ImportProgress| {
        with_job(&track, &track_id, |j| j.progress = JobProgress::Counts(*p));
    };
    let res = async {
        let outcome = run_import(opts.deps.as_ref(), &req, &mut on_progress)
            .await
            .map_err(|err| err.0)?;
        record_revision(
            &data_dir,
            &namespace,
            RevisionEntry {
                slug: slug.clone(),
                title: opts.title.clone(),
                source: opts.source.clone(),
                hash: content_hash_of(&opts.text),
                at: now(),
                chunks: outcome.chunks_total,
            },
        )
        .await?;
        (opts.after)(namespace.clone()).await?;
        Ok::<ImportOutcome, String>(outcome)
    }
    .await;
    match res {
        Ok(outcome) => with_job(&jobs, &id, |j| {
            j.state = JobState::Done;
            j.outcome = Some(outcome.clone());
            j.progress = JobProgress::Done(outcome);
        }),
        Err(err) => {
            log::warn(
                "service",
                "import failed",
                &[
                    ("slug", JsonValue::String(slug.to_string())),
                    ("error", JsonValue::String(err.to_string())),
                ],
            );
            with_job(&jobs, &id, |j| {
                j.state = JobState::Failed;
                j.error = Some(err);
            });
        }
    }
}

impl ImportJobs {
    pub fn new(data_dir: &Path, now: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            now: Arc::new(now),
            jobs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn start(&self, opts: ImportJobStart) -> String {
        let started_at = (self.now)();
        let digest =
            sha1_hex(format!("{}\0{}\0{}", opts.namespace, opts.slug, (self.now)()).as_bytes());
        let id = format!("imp_{}", &digest[..12]);
        let job = ImportJob {
            id: id.clone(),
            slug: opts.slug.clone(),
            namespace: opts.namespace.clone(),
            state: JobState::Running,
            started_at,
            progress: JobProgress::Counts(ImportProgress::default()),
            outcome: None,
            error: None,
        };
        {
            let mut guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            match guard.iter().position(|j| j.id == id) {
                Some(i) => guard[i] = job,
                None => guard.push(job),
            }
            if guard.len() > MAX_JOBS {
                guard.remove(0);
            }
        }
        tokio::spawn(run_job(
            Arc::clone(&self.jobs),
            self.data_dir.clone(),
            Arc::clone(&self.now),
            id.clone(),
            opts.namespace.clone(),
            opts.slug.clone(),
            opts,
        ));
        id
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<ImportJob> {
        let guard = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find(|j| j.id == id).cloned()
    }
}
