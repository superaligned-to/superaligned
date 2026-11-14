use bfm_core::log;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_core::js_json::JsonValue;
use bfm_core::temporal::is_current;
use bfm_core::types::MemoryFile;
use bfm_store::port::{MemoryPatch, StorageLike};
use serde::Serialize;

use crate::agent::extract::run::{Extracted, ToolOptions, extract_via_tools};
use crate::buffer::{Role, Turn};
use crate::chunk::{Chunk, ChunkOptions, chunk_document};
use crate::extraction::{ExtractedFact, extraction_guidance};
use crate::llm::LlmClient;
use crate::persist::{PersistDeps, PersistRequest, persist_facts};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, Default)]
pub struct ImportRequest {
    pub slug: String,
    pub text: String,
    pub namespace: String,
    pub title: Option<String>,
    pub chunk_options: ChunkOptions,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    pub chunks_total: usize,
    pub chunks_done: usize,
    pub chunks_skipped: usize,
    pub written: usize,
    pub retired: usize,
    pub restated: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub slug: String,
    pub namespace: String,
    pub chunks_total: usize,
    pub chunks_done: usize,
    pub chunks_skipped: usize,
    pub written: usize,
    pub retired: usize,
    pub restated: usize,
    pub written_ids: Vec<String>,
    pub retired_ids: Vec<String>,
    pub restated_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkPersisted {
    pub written_ids: Vec<String>,
    pub kept_ids: Vec<String>,
}

pub trait ImportDeps: Send + Sync {
    fn read_memories<'a>(&'a self, ns: &'a str) -> BoxFut<'a, Result<Vec<MemoryFile>, String>>;
    fn retire<'a>(&'a self, id: &'a str, at: &'a str) -> BoxFut<'a, Result<(), String>>;
    fn extract<'a>(&'a self, chunk: &'a Chunk) -> BoxFut<'a, Result<Vec<ExtractedFact>, String>>;
    fn persist<'a>(
        &'a self,
        facts: &'a [ExtractedFact],
        chunk: &'a Chunk,
    ) -> BoxFut<'a, Result<ChunkPersisted, String>>;
    fn now(&self) -> String;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportError(pub String);

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImportError {}

const DOCUMENT_GUIDANCE: &str = "The turn below is an excerpt from a document, not a conversation. A fact it states about a system, tool or the world is subject \"world\"; use \"user\" only when the document speaks in the first person about its author, and \"agent\" only for what it attributes to an assistant.";

#[must_use]
pub fn document_guidance(base: Option<&str>) -> String {
    let base = base.map_or_else(extraction_guidance, str::to_owned);

    format!("{}\n\n{DOCUMENT_GUIDANCE}", base.trim_end())
}

pub async fn extract_chunk(
    client: &LlmClient,
    chunk: &Chunk,
    mut opts: ToolOptions,
) -> Result<Extracted, String> {
    let turns = [Turn {
        role: Role::User,
        content: chunk.text.clone(),
        at: opts.at.clone(),
        token_id: None,
    }];

    opts.guidance = Some(document_guidance(opts.guidance.as_deref()));

    let mut done = extract_via_tools(client, &turns, opts)
        .await
        .map_err(|err| err.message)?;

    for fact in &mut done.output.facts {
        if fact.subject.is_none() {
            fact.subject = Some("world".to_owned());
        }
    }

    Ok(done)
}

pub async fn persist_via_facts<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    namespace: &str,
    namespaces: &[String],
    agent: Option<&str>,
    slug: &str,
    facts: &[ExtractedFact],
    chunk: &Chunk,
) -> Result<ChunkPersisted, String> {
    let req = PersistRequest {
        workspace: None,
        facts: facts.to_vec(),
        namespace: namespace.to_owned(),
        namespaces: namespaces.to_vec(),
        agent: agent.map(str::to_owned),
        session_key: format!("import:{slug}"),
        source: "import".to_owned(),
        document_ref: Some(slug.to_owned()),
        chunk_hash: Some(chunk.hash.clone()),
        observed_at: None,
        turns: Vec::new(),
    };
    let out = persist_facts(deps, &req, &mut |_| {}).await?;
    let kept_ids = out
        .rejected
        .iter()
        .filter(|r| r.reason == "duplicate" || r.reason == "semantic_duplicate")
        .filter_map(|r| r.kept_id.clone())
        .collect();
    let written_ids = out
        .written
        .iter()
        .filter_map(|f| f.frontmatter.id().map(str::to_owned))
        .collect();
    Ok(ChunkPersisted {
        written_ids,
        kept_ids,
    })
}

pub fn normalise_slug(raw: &JsonValue) -> Result<String, ImportError> {
    let JsonValue::String(raw) = raw else {
        return Err(ImportError("slug must be a string".to_owned()));
    };
    let lowered = bfm_core::js_text::js_trim(raw).to_lowercase();
    let mut slug = String::new();
    let mut gap = false;
    for c in lowered.chars() {
        if c.is_alphanumeric() {
            if gap {
                slug.push('-');
                gap = false;
            }
            slug.push(c);
        } else {
            gap = true;
        }
    }
    if gap {
        slug.push('-');
    }
    let slug = slug.strip_prefix('-').unwrap_or(&slug);
    let slug = slug.strip_suffix('-').unwrap_or(slug);
    if slug.is_empty() {
        return Err(ImportError(
            "slug must contain a letter or a digit".to_owned(),
        ));
    }
    Ok(slug.to_owned())
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

fn push_unique(set: &mut Vec<String>, id: String) {
    if !set.contains(&id) {
        set.push(id);
    }
}

pub async fn run_import(
    deps: &dyn ImportDeps,
    req: &ImportRequest,
    on_progress: &mut (dyn FnMut(&ImportProgress) + Send),
) -> Result<ImportOutcome, ImportError> {
    let slug = normalise_slug(&JsonValue::String(req.slug.clone()))?;
    let chunks = chunk_document(&req.text, &req.chunk_options).map_err(|err| ImportError(err.0))?;
    if chunks.is_empty() {
        return Err(ImportError("document is empty".to_owned()));
    }

    let at_ms = now_ms();
    let prior: Vec<MemoryFile> = deps
        .read_memories(&req.namespace)
        .await
        .map_err(ImportError)?
        .into_iter()
        .filter(|m| {
            m.frontmatter.get("documentRef").and_then(JsonValue::as_str) == Some(slug.as_str())
                && is_current(&m.frontmatter, at_ms)
        })
        .collect();
    let mut prior_ids: Vec<String> = Vec::new();
    for m in &prior {
        if let Some(id) = m.frontmatter.id() {
            push_unique(&mut prior_ids, id.to_owned());
        }
    }
    let mut by_chunk: HashMap<String, Vec<String>> = HashMap::new();
    for m in &prior {
        let Some(h) = m.frontmatter.get("chunkHash").and_then(JsonValue::as_str) else {
            continue;
        };
        if let Some(id) = m.frontmatter.id() {
            by_chunk
                .entry(h.to_owned())
                .or_default()
                .push(id.to_owned());
        }
    }

    let mut written_ids: Vec<String> = Vec::new();
    let mut restated_ids: Vec<String> = Vec::new();
    let mut skipped = 0;
    let mut done = 0;
    let total = chunks.len();
    macro_rules! report {
        () => {
            on_progress(&ImportProgress {
                chunks_total: total,
                chunks_done: done,
                chunks_skipped: skipped,
                written: written_ids.len(),
                retired: 0,
                restated: restated_ids.len(),
            })
        };
    }
    report!();

    for chunk in &chunks {
        if let Some(unchanged) = by_chunk.get(&chunk.hash).filter(|v| !v.is_empty()) {
            for id in unchanged {
                push_unique(&mut restated_ids, id.clone());
            }
            skipped += 1;
            done += 1;
            report!();
            continue;
        }
        let step = async {
            let facts = deps.extract(chunk).await?;
            deps.persist(&facts, chunk).await
        }
        .await;
        match step {
            Ok(p) => {
                written_ids.extend(p.written_ids);
                for id in p.kept_ids {
                    push_unique(&mut restated_ids, id);
                }
            }
            Err(err) => log::warn(
                "service",
                "import chunk failed",
                &[
                    ("slug", JsonValue::String(slug.to_string())),
                    ("chunk", JsonValue::String(chunk.index.to_string())),
                    ("error", JsonValue::String(err.to_string())),
                ],
            ),
        }
        done += 1;
        report!();
    }

    let keep: HashSet<&String> = written_ids.iter().chain(restated_ids.iter()).collect();
    let at = deps.now();
    let mut retired_ids: Vec<String> = Vec::new();
    for id in prior_ids.iter().filter(|id| !keep.contains(id)) {
        deps.retire(id, &at).await.map_err(ImportError)?;
        retired_ids.push(id.clone());
    }

    log::info(
        "service",
        "import complete",
        &[
            ("slug", JsonValue::String(slug.to_string())),
            ("chunks", JsonValue::String(total.to_string())),
            ("unchanged", JsonValue::String(skipped.to_string())),
            ("written", JsonValue::String(written_ids.len().to_string())),
            (
                "restated",
                JsonValue::String(restated_ids.len().to_string()),
            ),
            ("retired", JsonValue::String(retired_ids.len().to_string())),
        ],
    );

    Ok(ImportOutcome {
        slug,
        namespace: req.namespace.clone(),
        chunks_total: total,
        chunks_done: done,
        chunks_skipped: skipped,
        written: written_ids.len(),
        retired: retired_ids.len(),
        restated: restated_ids.len(),
        written_ids,
        retired_ids,
        restated_ids,
    })
}

pub async fn retire_memory<S: StorageLike>(storage: &S, id: &str, at: &str) -> Result<(), String> {
    let mut patch = MemoryPatch::new();
    patch.set("invalid_at", JsonValue::String(at.to_owned()));
    patch.set(
        "supersessionCause",
        JsonValue::String("dependency".to_owned()),
    );
    storage
        .update_memory(id, &patch, &[])
        .await
        .map(|_| ())
        .map_err(|err| err.to_string())
}
