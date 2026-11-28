//! Document import source connector (`document`, `doc`, and `import` queue items).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use crate::connectors::{
    ConnectorUnit, Origin, SourceConnector, deserialize_origin, merge_origin, resolve_at,
    unwrap_work_body,
};
use crate::queue::QueueItem;

pub const DEFAULT_MAX_CHUNK_CHARS: usize = 4_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocumentPayload {
    #[serde(default, alias = "document_ref")]
    document_ref: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default, alias = "text")]
    content: String,
    #[serde(default)]
    chunks: Vec<String>,
    #[serde(default, alias = "max_chunk_chars")]
    max_chunk_chars: Option<usize>,
    #[serde(default)]
    at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    origin: Origin,
}

/// Shipped source connector for importing documents (markdown, notes, runbooks, RFCs).
#[derive(Clone, Copy, Debug)]
pub struct DocumentImportConnector {
    pub max_chunk_chars: usize,
}

impl Default for DocumentImportConnector {
    fn default() -> Self {
        Self {
            max_chunk_chars: DEFAULT_MAX_CHUNK_CHARS,
        }
    }
}

impl SourceConnector for DocumentImportConnector {
    fn name(&self) -> &'static str {
        "document-import"
    }

    fn supports(&self, source: &str, kind: &str) -> bool {
        matches!(kind, "document" | "doc" | "import")
            || matches!(source, "document" | "import" | "file")
    }

    fn decode(&self, item: &QueueItem) -> Result<Vec<ConnectorUnit>, String> {
        let (parsed, top_origin, top_at) =
            unwrap_work_body::<DocumentPayload>(&item.payload, "document")?;

        let doc_ref = parsed
            .document_ref
            .filter(|s| !s.trim().is_empty())
            .or_else(|| parsed.slug.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| parsed.path.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| item.external_id.clone().filter(|s| !s.trim().is_empty()))
            .or_else(|| parsed.title.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| format!("doc-{}", item.id));

        let at = resolve_at(parsed.at, top_at, &item.at);
        let origin = merge_origin(parsed.origin, top_origin, item.actor.as_deref());

        let limit = parsed
            .max_chunk_chars
            .filter(|&n| n > 0)
            .unwrap_or(self.max_chunk_chars);

        let chunks: Vec<String> = if !parsed.chunks.is_empty() {
            parsed
                .chunks
                .into_iter()
                .map(|c| c.trim().to_owned())
                .filter(|c| !c.is_empty())
                .collect()
        } else {
            chunk_text(&parsed.content, limit)
        };

        let chunk_count = chunks.len();
        let session_key = item
            .session
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("doc:{doc_ref}"));

        let mut units = Vec::with_capacity(chunk_count);
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let obs_id = if chunk_count <= 1 {
                doc_ref.clone()
            } else {
                format!("{doc_ref}#chunk-{idx}")
            };
            let text = match &parsed.title {
                Some(title) if !title.trim().is_empty() => format!("# {title}\n\n{chunk}"),
                _ => chunk,
            };
            let mut provenance = BTreeMap::new();
            provenance.insert("source".to_owned(), json!("document"));
            provenance.insert("document_ref".to_owned(), json!(doc_ref));
            provenance.insert("chunk_index".to_owned(), json!(idx));
            provenance.insert("chunk_count".to_owned(), json!(chunk_count));
            if let Some(title) = &parsed.title {
                provenance.insert("title".to_owned(), json!(title));
            }
            if let Some(slug) = &parsed.slug {
                provenance.insert("slug".to_owned(), json!(slug));
            }
            if let Some(path) = &parsed.path {
                provenance.insert("path".to_owned(), json!(path));
            }
            units.push(ConnectorUnit {
                session_key: session_key.clone(),
                observation_id: obs_id,
                role: "document".to_owned(),
                content: text,
                at: at.clone(),
                origin: origin.clone(),
                record_source_turn: false,
                buffer_only: false,
                document_ref: Some(doc_ref.clone()),
                provenance,
            });
        }

        Ok(units)
    }
}

/// Splits text deterministically on paragraph boundaries up to `max_chars` per chunk.
#[must_use]
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(1);
    if trimmed.chars().count() <= limit {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for para in trimmed.split("\n\n") {
        let p = para.trim();
        if p.is_empty() {
            continue;
        }
        let p_len = p.chars().count();
        if p_len > limit {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            // Split oversized paragraph cleanly on char boundaries.
            let mut buf = String::new();
            let mut count = 0usize;
            for ch in p.chars() {
                if count >= limit {
                    chunks.push(std::mem::take(&mut buf));
                    count = 0;
                }
                buf.push(ch);
                count += 1;
            }
            if !buf.is_empty() {
                chunks.push(buf);
            }
            continue;
        }
        let sep_len = if current.is_empty() { 0 } else { 2 };
        if current_len + sep_len + p_len > limit {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
            current_len += 2;
        }
        current.push_str(p);
        current_len += p_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Status;

    #[test]
    fn chunks_large_document_and_sets_provenance() {
        let item = QueueItem {
            id: 7,
            graph: "ops".to_owned(),
            source: "document".to_owned(),
            kind: "document".to_owned(),
            external_id: Some("runbooks/payments.md".to_owned()),
            at: "2026-11-27T12:00:00Z".to_owned(),
            session: None,
            actor: Some("tok-ada".to_owned()),
            payload: json!({
                "title": "Payments Runbook",
                "path": "runbooks/payments.md",
                "maxChunkChars": 40,
                "content": "First paragraph about payments-api.\n\nSecond paragraph about failover steps."
            })
            .to_string(),
            status: Status::Claimed,
            attempts: 0,
            claimed_by: None,
            lease_until_ms: None,
            not_before_ms: 0,
            last_error: None,
            created_ms: 0,
            updated_ms: 0,
        };

        let units = DocumentImportConnector::default()
            .decode(&item)
            .unwrap_or_else(|e| panic!("decode doc: {e}"));
        assert_eq!(units.len(), 2);
        assert!(!units[0].record_source_turn);
        assert_eq!(units[0].document_ref.as_deref(), Some("runbooks/payments.md"));
        assert_eq!(units[0].observation_id, "runbooks/payments.md#chunk-0");
        assert_eq!(units[1].observation_id, "runbooks/payments.md#chunk-1");
        assert!(units[0].content.contains("# Payments Runbook"));
        assert_eq!(
            units[0].provenance.get("source"),
            Some(&json!("document"))
        );
        assert_eq!(units[0].origin.token, "tok-ada");
    }

    #[test]
    fn decodes_wrapped_ingest_document_body_with_text_and_title_fallback() {
        let item = QueueItem {
            id: 12,
            graph: "ops".to_owned(),
            source: "cli".to_owned(),
            kind: "document".to_owned(),
            external_id: None,
            at: "2026-11-28T09:00:00Z".to_owned(),
            session: None,
            actor: Some("tok-fallback".to_owned()),
            payload: json!({
                "origin": { "principal": "ada", "token": "tok-ada" },
                "label": "cli-import",
                "agent": { "kind": "cli", "id": "bfm" },
                "body": {
                    "title": "Runbook",
                    "text": "Restart the gateway before draining connections.",
                    "maxChunks": 4
                }
            })
            .to_string(),
            status: Status::Claimed,
            attempts: 0,
            claimed_by: None,
            lease_until_ms: None,
            not_before_ms: 0,
            last_error: None,
            created_ms: 0,
            updated_ms: 0,
        };

        let units = DocumentImportConnector::default()
            .decode(&item)
            .unwrap_or_else(|e| panic!("decode wrapped doc: {e}"));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].document_ref.as_deref(), Some("Runbook"));
        assert_eq!(units[0].observation_id, "Runbook");
        assert_eq!(units[0].session_key, "doc:Runbook");
        assert_eq!(
            units[0].content,
            "# Runbook\n\nRestart the gateway before draining connections."
        );
        assert_eq!(units[0].origin.token, "tok-ada");
        assert_eq!(units[0].origin.principal, "ada");
    }
}
