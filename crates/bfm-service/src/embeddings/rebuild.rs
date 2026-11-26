//! Rebuilding the stored embeddings after a model or dimension change.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bfm_core::temporal::is_indexable;
use bfm_store::port::StorageLike;
use bfm_store::registry::vector_store_at;
use bfm_store::vectors::Owner;

use crate::embeddings::vector_store::vector_store_for;
use crate::embeddings::{EmbedOpts, EmbeddingFailure, EmbeddingSpace, Embeddings, is_retryable};

const ROUNDS: u32 = 5;
const WAIT_CAP_MS: u64 = 30_000;
const CHECK_CHUNK: usize = 500;

pub struct RebuildDeps<'a, S> {
    pub storage: &'a S,
    pub data_dir: &'a Path,
    pub embeddings: &'a dyn Embeddings,
}

#[derive(Clone, Debug)]
pub struct RebuildOpts {
    pub namespaces: Vec<String>,
    pub batch: usize,
    pub dry_run: bool,
    pub prune_old: bool,
    pub backoff_base_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NsReport {
    pub namespace: String,
    pub eligible: usize,
    pub present: usize,
    pub embedded: usize,
    pub remaining: usize,
    pub pruned: u64,
    pub turns: usize,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub space: Option<String>,
    pub reports: Vec<NsReport>,
    pub error: Option<String>,
}

pub struct Progress<'a> {
    pub namespace: &'a str,
    pub done: usize,
    pub total: usize,
    pub per_sec: f64,
    pub eta_secs: u64,
}

fn jitter(ms: u64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    ms + nanos % (ms / 4 + 1)
}

async fn embed_rounds(
    emb: &dyn Embeddings,
    texts: &[String],
    base_ms: u64,
) -> Result<Vec<Vec<f64>>, String> {
    let mut round = 0u32;
    loop {
        match emb.embed(texts, EmbedOpts::default()).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                let retry = e.kind == EmbeddingFailure::Unreachable
                    || (e.kind == EmbeddingFailure::Rejected && e.status.is_some_and(is_retryable));
                if !retry || round >= ROUNDS {
                    return Err(e.message);
                }
                let wait = base_ms.saturating_mul(1 << round).min(WAIT_CAP_MS);
                let wait = jitter(wait).max(e.retry_after_ms.unwrap_or(0));
                tokio::time::sleep(Duration::from_millis(wait)).await;
                round += 1;
            }
        }
    }
}

async fn resolve_space(emb: &dyn Embeddings, dry_run: bool) -> Result<EmbeddingSpace, String> {
    if let Ok(space) = emb.space() {
        return Ok(space);
    }
    if dry_run {
        return Err("the embedding width is not known; set embeddingDimensions to preview".into());
    }
    emb.embed(&["dimension probe".to_owned()], EmbedOpts::default())
        .await
        .map_err(|e| e.message)?;
    emb.space().map_err(|e| e.message)
}

async fn missing_ids(
    store: &crate::embeddings::vector_store::VectorStore,
    items: &[(String, String)],
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for chunk in items.chunks(CHECK_CHUNK) {
        for (id, content, _) in store.missing(chunk).await {
            out.push((id, content));
        }
    }
    out
}

async fn prune_old(data_dir: &Path, keep: &str, dry_run: bool) -> Result<u64, String> {
    let Some(db) = vector_store_at(data_dir) else {
        return Ok(0);
    };
    let layout = db.layout().await.map_err(|e| e.to_string())?;
    let mut n = 0;
    for (owner, header) in layout {
        if owner != Owner::Node || header.id == keep {
            continue;
        }
        if dry_run {
            n += db
                .count(owner, &header.id)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            n += db
                .drop_space(owner, &header.id)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(n)
}

async fn rebuild_ns<S: StorageLike>(
    deps: &RebuildDeps<'_, S>,
    opts: &RebuildOpts,
    space: &EmbeddingSpace,
    ns: &str,
    progress: &mut dyn FnMut(&Progress<'_>),
) -> (NsReport, Option<String>) {
    let mut report = NsReport {
        namespace: ns.to_owned(),
        ..NsReport::default()
    };
    let all = match deps.storage.read_all_memories(Some(ns)).await {
        Ok(all) => all,
        Err(e) => return (report, Some(format!("{ns}: {e}"))),
    };
    let mut by_content: std::collections::BTreeMap<String, String> = Default::default();
    for f in all.iter().filter(|f| is_indexable(&f.frontmatter)) {
        let Some(id) = f.frontmatter.id() else {
            continue;
        };
        if f.content.trim().is_empty() {
            continue;
        }
        let kept = by_content
            .entry(f.content.clone())
            .or_insert_with(|| id.to_owned());
        if id < kept.as_str() {
            *kept = id.to_owned();
        }
    }
    let items: Vec<(String, String)> = by_content.into_iter().map(|(c, id)| (id, c)).collect();
    report.eligible = items.len();
    let store = vector_store_for(deps.data_dir, Owner::Node, space);
    let todo = missing_ids(&store, &items).await;
    report.present = items.len() - todo.len();
    report.remaining = todo.len();
    if opts.dry_run {
        if opts.prune_old {
            match prune_old(deps.data_dir, &space.id, true).await {
                Ok(n) => report.pruned = n,
                Err(e) => return (report, Some(format!("{ns}: {e}"))),
            }
        }
        return (report, None);
    }
    let started = Instant::now();
    for chunk in todo.chunks(opts.batch.max(1)) {
        let texts: Vec<String> = chunk.iter().map(|(_, c)| c.clone()).collect();
        let vectors = match embed_rounds(deps.embeddings, &texts, opts.backoff_base_ms).await {
            Ok(v) if v.len() == chunk.len() => v,
            Ok(v) => {
                let msg = format!("{ns}: asked for {} vectors, got {}", chunk.len(), v.len());
                return (report, Some(msg));
            }
            Err(e) => return (report, Some(format!("{ns}: {e}"))),
        };
        let entries: Vec<(String, String, Vec<f64>)> = chunk
            .iter()
            .zip(vectors)
            .map(|((id, content), v)| (id.clone(), content.clone(), v))
            .collect();
        if let Err(e) = store.upsert(&entries).await {
            return (report, Some(format!("{ns}: {}", e.message)));
        }
        report.embedded += chunk.len();
        report.remaining -= chunk.len();
        let secs = started.elapsed().as_secs_f64().max(0.001);
        let per_sec = report.embedded as f64 / secs;
        progress(&Progress {
            namespace: ns,
            done: report.present + report.embedded,
            total: report.eligible,
            per_sec,
            eta_secs: (report.remaining as f64 / per_sec) as u64,
        });
    }
    if opts.prune_old {
        let gap = missing_ids(&store, &items).await.len();
        if gap > 0 {
            let msg = format!(
                "{ns}: not pruning, {gap} memories still have no vector in {}",
                space.id
            );
            return (report, Some(msg));
        }
        match prune_old(deps.data_dir, &space.id, false).await {
            Ok(n) => report.pruned = n,
            Err(e) => return (report, Some(format!("{ns}: {e}"))),
        }
    }
    (report, None)
}

async fn rebuild_turns<S>(
    deps: &RebuildDeps<'_, S>,
    opts: &RebuildOpts,
    space: &EmbeddingSpace,
    ns: &str,
) -> Result<usize, String> {
    let turns = crate::sources::read(deps.data_dir, ns)
        .await
        .map_err(|e| format!("{ns}: {e}"))?;
    let items: Vec<(String, String)> = turns.into_iter().map(|t| (t.id, t.text)).collect();
    let store = vector_store_for(deps.data_dir, Owner::Turn, space);
    let todo = missing_ids(&store, &items).await;
    if opts.dry_run {
        return Ok(todo.len());
    }
    for chunk in todo.chunks(opts.batch.max(1)) {
        let texts: Vec<String> = chunk.iter().map(|(_, c)| c.clone()).collect();
        let vectors = embed_rounds(deps.embeddings, &texts, opts.backoff_base_ms)
            .await
            .map_err(|e| format!("{ns}: {e}"))?;
        if vectors.len() != chunk.len() {
            return Err(format!(
                "{ns}: asked for {} vectors, got {}",
                chunk.len(),
                vectors.len()
            ));
        }
        let entries: Vec<(String, String, Vec<f64>)> = chunk
            .iter()
            .zip(vectors)
            .map(|((id, content), v)| (id.clone(), content.clone(), v))
            .collect();
        store
            .upsert(&entries)
            .await
            .map_err(|e| format!("{ns}: {}", e.message))?;
    }
    Ok(todo.len())
}

pub async fn rebuild<S: StorageLike>(
    deps: &RebuildDeps<'_, S>,
    opts: &RebuildOpts,
    progress: &mut dyn FnMut(&Progress<'_>),
) -> Outcome {
    let space = match resolve_space(deps.embeddings, opts.dry_run).await {
        Ok(space) => space,
        Err(e) => {
            return Outcome {
                error: Some(e),
                ..Outcome::default()
            };
        }
    };
    let mut out = Outcome {
        space: Some(space.id.clone()),
        ..Outcome::default()
    };
    for ns in &opts.namespaces {
        let (mut report, mut error) = rebuild_ns(deps, opts, &space, ns, progress).await;
        if error.is_none() {
            match rebuild_turns(deps, opts, &space, ns).await {
                Ok(n) => report.turns = n,
                Err(e) => error = Some(e),
            }
        }
        out.reports.push(report);
        if error.is_some() {
            out.error = error;
            break;
        }
    }
    out
}
