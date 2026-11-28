//! Service primitives exposed for first-party workers via graph-scoped HTTP routes:
//! recurrence counters, provenance-filtered correction candidate search, and
//! extraction corpus/entity snapshots.

use std::collections::HashSet;

use crate::core::access::{Permit, Read, Write};
use crate::core::correction::CorrectionCandidate;
use crate::core::entity_alias::AliasEntry;
use crate::core::graph::types::{ENTITY_PREFIX, NodeKind};
use crate::core::search::port::{SearchBackend, SearchOutcome, SearchQuery};
use crate::core::source::MemorySource;
use crate::core::temporal::{is_current, is_indexable, parse_instant};
use crate::core::types::MemoryFile;
use crate::store::port::StorageLike;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::service::correction::provenance_matches;
use crate::service::entity_alias::read_alias_log;
use crate::service::fault::Fault;
use crate::service::sanitize::screen_content;

use super::write::ensure_screened;
use super::{ArmedSearch, MemoryService, arm_one};

const MAX_PROVENANCE_LIMIT: usize = 100;
const DEFAULT_PROVENANCE_LIMIT: usize = 5;

/// Query parameters for scored provenance-session candidate search.
#[derive(Clone, Debug)]
pub struct ProvenanceSearchRequest {
    pub query: String,
    pub sessions: Option<Vec<String>>,
    pub exclude_ids: Vec<String>,
    pub limit: Option<usize>,
    pub as_of: Option<String>,
}

/// Scored candidate search output matching provenance-session constraints.
#[derive(Clone, Debug)]
pub struct ProvenanceSearchResult {
    pub candidates: Vec<CorrectionCandidate>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
}

/// Corpus memory item returned in an extraction lookup snapshot.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMemory {
    pub id: String,
    pub locator: String,
    pub frontmatter: Map<String, Value>,
    pub content: String,
}

/// Canonical entity node returned in an extraction lookup snapshot.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEntity {
    pub id: String,
    pub slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    pub importance: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<String>,
    pub degree: usize,
}

/// Complete extraction-lookup snapshot for one graph.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionSnapshot {
    pub graph: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    pub as_of: String,
    pub as_of_ms: f64,
    pub corpus: Vec<SnapshotMemory>,
    pub entities: Vec<SnapshotEntity>,
    pub aliases: Vec<AliasEntry>,
}

pub(crate) fn frontmatter_map(file: &MemoryFile) -> Map<String, Value> {
    file.frontmatter
        .entries()
        .map(|(k, v)| (k.to_owned(), v.clone()))
        .collect()
}

fn validate_node_id(raw: &str) -> Result<&str, Fault> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b == 0 || b == b'/' || b == b'\n' || b == b'\r')
    {
        return Err(Fault::bad_request(
            "node id must be a safe non-empty string",
        ));
    }
    Ok(trimmed)
}

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Increments the recurrence counter of a current memory node in the permitted graph.
    pub async fn bump_recurrence(
        &self,
        p: Permit<'_, Write>,
        id: &str,
        at: Option<&str>,
    ) -> Result<Value, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(id, &policy.never_store))?;
        if let Some(raw_at) = at {
            ensure_screened(screen_content(raw_at, &policy.never_store))?;
        }
        let id = validate_node_id(id)?;
        let at_iso = match at.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => {
                if parse_instant(raw).is_none() {
                    return Err(Fault::bad_request(format!(
                        "invalid ISO-8601 timestamp: {raw}"
                    )));
                }
                raw.to_owned()
            }
            None => self.now(),
        };
        let ns = p.graph().as_str();
        let now_ms = (self.clock.wall_ms)();
        let Some(file) = self.storage.get_memory_by_id(id, None).await? else {
            return Err(Fault::not_found(format!("no such memory node: {id}")));
        };
        if file.frontmatter.get("namespace").and_then(Value::as_str) != Some(ns)
            || !is_indexable(&file.frontmatter)
            || !is_current(&file.frontmatter, now_ms)
        {
            return Err(Fault::not_found(format!("no such memory node: {id}")));
        }
        self.storage.record_recurrence(id, &at_iso).await?;
        let updated = self.storage.get_memory_by_id(id, None).await?;
        let recurrence = updated
            .as_ref()
            .and_then(|f| f.frontmatter.get("recurrence").cloned())
            .unwrap_or_else(|| {
                json!({
                    "count": 1,
                    "firstSeen": at_iso,
                    "lastSeen": at_iso,
                })
            });
        Ok(json!({
            "id": id,
            "recurrence": recurrence,
        }))
    }

    /// Runs lexical + vector search in the permitted graph and retains only current
    /// memory candidates matching the requested provenance session filter.
    pub async fn search_provenance_candidates(
        &self,
        p: Permit<'_, Read>,
        req: ProvenanceSearchRequest,
    ) -> Result<ProvenanceSearchResult, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(&req.query, &policy.never_store))?;
        if let Some(sessions) = &req.sessions {
            for session in sessions {
                ensure_screened(screen_content(session, &policy.never_store))?;
            }
        }
        for id in &req.exclude_ids {
            ensure_screened(screen_content(id, &policy.never_store))?;
        }
        if let Some(as_of) = &req.as_of {
            ensure_screened(screen_content(as_of, &policy.never_store))?;
        }
        let query = req.query.trim();
        if query.is_empty() {
            return Err(Fault::bad_request("query must be a non-empty string"));
        }
        let limit = match req.limit {
            None => DEFAULT_PROVENANCE_LIMIT,
            Some(0) => return Err(Fault::bad_request("limit must be greater than 0")),
            Some(n) if n > MAX_PROVENANCE_LIMIT => {
                return Err(Fault::bad_request(format!(
                    "limit must not exceed {MAX_PROVENANCE_LIMIT}"
                )));
            }
            Some(n) => n,
        };
        let now_ms = match req
            .as_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => parse_instant(raw).ok_or_else(|| {
                Fault::bad_request(format!("invalid as_of ISO-8601 timestamp: {raw}"))
            })?,
            None => (self.clock.wall_ms)(),
        };
        let ns = p.graph().as_str();
        let vectors = arm_one(&self.data_dir, self.embeddings(), query, limit as i64, None).await;
        let proj = self
            .projections
            .get(&*self.storage, &self.data_dir, &[ns.to_owned()])
            .await?;
        let mut armed =
            ArmedSearch::new(&proj.snap, vectors).primed(proj.key.clone(), proj.bm25.clone());
        let found = match armed.search(&SearchQuery::new(query, ns, limit as i64)) {
            SearchOutcome::Ok(ok) => ok,
            SearchOutcome::Err { error } => return Err(Fault::unavailable(error)),
        };

        let excluded: HashSet<&str> = req.exclude_ids.iter().map(String::as_str).collect();
        let mut candidates: Vec<CorrectionCandidate> = Vec::new();
        for hit in found.lexical.iter().chain(found.vector.iter()) {
            if let Some(existing) = candidates
                .iter_mut()
                .find(|c| c.file.frontmatter.id() == Some(hit.id.as_str()))
            {
                if hit.score > existing.score {
                    existing.score = hit.score;
                }
                continue;
            }
            let Some(file) = self.storage.get_memory_by_id(&hit.id, None).await? else {
                continue;
            };
            let fm = &file.frontmatter;
            let id = fm.id().unwrap_or_default();
            if fm.get("namespace").and_then(Value::as_str) != Some(ns) {
                continue;
            }
            if excluded.contains(id) {
                continue;
            }
            if let Some(sessions) = req.sessions.as_deref()
                && !provenance_matches(&file, sessions)
            {
                continue;
            }
            if !is_current(fm, now_ms) {
                continue;
            }
            candidates.push(CorrectionCandidate {
                file,
                score: hit.score,
            });
        }

        Ok(ProvenanceSearchResult {
            candidates,
            degraded: found.degraded,
            degraded_reason: found.degraded_reason,
        })
    }

    /// Builds a consistent snapshot of the graph's stored memory corpus, canonical entity
    /// nodes, and alias log entries for extraction-time lookup.
    pub async fn extraction_snapshot(
        &self,
        p: Permit<'_, Read>,
        include_superseded: bool,
    ) -> Result<ExtractionSnapshot, Fault> {
        self.check_graph(p)?;
        let ns = p.graph().as_str();
        let proj = self
            .projections
            .get(&*self.storage, &self.data_dir, &[ns.to_owned()])
            .await?;
        let aliases = read_alias_log(&self.data_dir, ns).await?;
        let revision = self.storage.graph_revision().await?;
        let as_of = self.now();
        let as_of_ms = parse_instant(&as_of).unwrap_or_else(|| (self.clock.wall_ms)());

        let corpus: Vec<SnapshotMemory> = proj
            .snap
            .memories(ns)
            .iter()
            .filter(|f| include_superseded || is_current(&f.frontmatter, as_of_ms))
            .filter_map(|f| {
                let id = f.frontmatter.id()?.to_owned();
                Some(SnapshotMemory {
                    id,
                    locator: f.locator.clone(),
                    frontmatter: frontmatter_map(f),
                    content: f.content.clone(),
                })
            })
            .collect();

        let view = proj.graph();
        let entities: Vec<SnapshotEntity> = view
            .nodes
            .values()
            .filter(|node| node.kind == NodeKind::Entity)
            .map(|node| {
                let slug = node
                    .id
                    .strip_prefix(ENTITY_PREFIX)
                    .unwrap_or(&node.id)
                    .to_owned();
                SnapshotEntity {
                    id: node.id.clone(),
                    slug,
                    subtype: node.subtype.clone(),
                    importance: node.importance,
                    valid_at: node.valid_at.clone(),
                    invalid_at: node.invalid_at.clone(),
                    degree: view.adjacency.get(&node.id).map_or(0, Vec::len),
                }
            })
            .collect();

        Ok(ExtractionSnapshot {
            graph: ns.to_owned(),
            revision,
            as_of,
            as_of_ms,
            corpus,
            entities,
            aliases,
        })
    }
}
