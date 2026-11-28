//! Direct fact connector (`fact` queue items).
//!
//! `kind == "fact"` items represent pre-extracted memories enqueued via
//! `POST /v1/ingest` (wrapped in `{ "origin": ..., "body": { ... } }`) or
//! directly in the queue as flat JSON objects. They bypass the LLM extractor
//! and commit directly via `POST /v1/graphs/{graph}/mutate` (`BatchWrite`).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use crate::connectors::{
    ConnectorUnit, Origin, SourceConnector, deserialize_origin, merge_origin, resolve_at,
    unwrap_work_body,
};
use crate::queue::QueueItem;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactPayload {
    #[serde(default, alias = "text")]
    content: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default, alias = "entity_ref")]
    entity_ref: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default, alias = "session_key")]
    session_key: Option<String>,
    #[serde(default, alias = "valid_at")]
    valid_at: Option<String>,
    #[serde(default, alias = "observed_at")]
    observed_at: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    importance: Option<f64>,
    #[serde(default)]
    at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    origin: Origin,
}

/// Decoded `kind == "fact"` item ready for direct `BatchWrite` commit.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedFact {
    pub session_key: String,
    pub observation_id: String,
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub entity_ref: Option<String>,
    pub tags: Vec<String>,
    pub valid_at: Option<String>,
    pub observed_at: String,
    pub confidence: Option<f64>,
    pub importance: Option<f64>,
    pub origin: Origin,
}

/// Shipped source connector for direct `kind == "fact"` queue items.
#[derive(Clone, Copy, Debug, Default)]
pub struct FactConnector;

impl FactConnector {
    /// Decodes a `kind == "fact"` queue item (wrapped `{ body: ... }` or flat)
    /// into a [`DecodedFact`] for direct `BatchWrite` persistence.
    pub fn decode_fact(item: &QueueItem) -> Result<DecodedFact, String> {
        let (parsed, top_origin, top_at) =
            unwrap_work_body::<FactPayload>(&item.payload, "fact")?;

        let content = parsed.content.trim().to_owned();
        if content.is_empty() {
            return Err("fact payload missing non-empty content".to_owned());
        }
        let category = parsed.category.trim();
        let category = if category.is_empty() {
            "fact".to_owned()
        } else {
            category.to_owned()
        };

        let session_key = parsed
            .session_key
            .filter(|s| !s.trim().is_empty())
            .or_else(|| item.session.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| "direct".to_owned());

        let observation_id = item
            .external_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("fact-{}", item.id));

        let observed_at = parsed
            .observed_at
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| resolve_at(parsed.at, top_at, &item.at));

        let origin = merge_origin(parsed.origin, top_origin, item.actor.as_deref());

        let tags = parsed
            .tags
            .into_iter()
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();

        Ok(DecodedFact {
            session_key,
            observation_id,
            content,
            category,
            subject: parsed.subject.filter(|s| !s.trim().is_empty()),
            entity_ref: parsed.entity_ref.filter(|s| !s.trim().is_empty()),
            tags,
            valid_at: parsed.valid_at.filter(|s| !s.trim().is_empty()),
            observed_at,
            confidence: parsed.confidence,
            importance: parsed.importance,
            origin,
        })
    }
}

impl SourceConnector for FactConnector {
    fn name(&self) -> &'static str {
        "fact"
    }

    fn supports(&self, _source: &str, kind: &str) -> bool {
        kind == "fact"
    }

    fn decode(&self, item: &QueueItem) -> Result<Vec<ConnectorUnit>, String> {
        let fact = Self::decode_fact(item)?;
        let mut provenance = BTreeMap::new();
        provenance.insert("source".to_owned(), json!("fact"));
        provenance.insert("category".to_owned(), json!(fact.category));
        if let Some(ref entity_ref) = fact.entity_ref {
            provenance.insert("entity_ref".to_owned(), json!(entity_ref));
        }
        if let Some(importance) = fact.importance {
            provenance.insert("importance".to_owned(), json!(importance));
        }
        Ok(vec![ConnectorUnit {
            session_key: fact.session_key,
            observation_id: fact.observation_id,
            role: "fact".to_owned(),
            content: fact.content,
            at: fact.observed_at,
            origin: fact.origin,
            record_source_turn: false,
            buffer_only: false,
            document_ref: None,
            provenance,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Status;

    fn sample_fact_item(payload: serde_json::Value) -> QueueItem {
        QueueItem {
            id: 19,
            graph: "ops".to_owned(),
            source: "ci".to_owned(),
            kind: "fact".to_owned(),
            external_id: Some("fact-ext-1".to_owned()),
            at: "2026-11-28T10:00:00Z".to_owned(),
            session: Some("sess-ci".to_owned()),
            actor: Some("tok-actor".to_owned()),
            payload: payload.to_string(),
            status: Status::Claimed,
            attempts: 0,
            claimed_by: None,
            lease_until_ms: None,
            not_before_ms: 0,
            last_error: None,
            created_ms: 0,
            updated_ms: 0,
        }
    }

    #[test]
    fn decodes_wrapped_and_flat_fact_payloads() {
        let wrapped = sample_fact_item(json!({
            "origin": { "principal": "ada", "token": "tok-ada" },
            "label": "deploy-bot",
            "body": {
                "content": "Production database uses PostgreSQL 17",
                "category": "fact",
                "entityRef": "service:postgres",
                "tags": ["infra", "db"],
                "validAt": "2026-11-01T00:00:00Z",
                "importance": 0.9
            }
        }));
        let decoded = FactConnector::decode_fact(&wrapped).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(decoded.content, "Production database uses PostgreSQL 17");
        assert_eq!(decoded.category, "fact");
        assert_eq!(decoded.entity_ref.as_deref(), Some("service:postgres"));
        assert_eq!(decoded.tags, vec!["infra", "db"]);
        assert_eq!(decoded.valid_at.as_deref(), Some("2026-11-01T00:00:00Z"));
        assert_eq!(decoded.importance, Some(0.9));
        assert_eq!(decoded.session_key, "sess-ci");
        assert_eq!(decoded.origin.token, "tok-ada");
        assert_eq!(decoded.origin.principal, "ada");

        let flat = sample_fact_item(json!({
            "content": "Failover SLA is 60 seconds",
            "category": "decision",
            "sessionKey": "runbook-review"
        }));
        let decoded_flat = FactConnector::decode_fact(&flat).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(decoded_flat.content, "Failover SLA is 60 seconds");
        assert_eq!(decoded_flat.category, "decision");
        assert_eq!(decoded_flat.session_key, "runbook-review");
        assert_eq!(decoded_flat.origin.token, "tok-actor");
    }
}
