//! Pluggable source connector abstraction for the standalone BFM worker.
//!
//! Connectors decode queued items (`QueueItem`) from heterogeneous sources into
//! normalized [`ConnectorUnit`] records ready for ontology-driven extraction or
//! direct fact writes.
//! Three connectors ship out of the box:
//! - [`FactConnector`] (`fact`)
//! - [`DocumentImportConnector`] (`document` / `doc` / `import`)
//! - [`AgentSessionConnector`] (`turn` / `session` / `buffer`)

pub mod agent_session;
pub mod document;
pub mod fact;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::queue::QueueItem;

pub use agent_session::{AgentSessionConnector, TurnPayload};
pub use document::DocumentImportConnector;
pub use fact::FactConnector;

/// Origin identity carried by a queued payload.
///
/// Only `principal` and `token` (or legacy `access.tokenId`) are read.
/// Stored grants are NEVER read or replayed; the engine evaluates the live
/// intersection of the worker's delegating token and the origin token on every request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Origin {
    pub principal: String,
    pub token: String,
}

pub(crate) fn deserialize_origin<'de, D: Deserializer<'de>>(de: D) -> Result<Origin, D::Error> {
    #[derive(Deserialize)]
    struct Stored {
        #[serde(default)]
        principal: String,
        #[serde(default, alias = "tokenId")]
        token: String,
    }
    let stored = Stored::deserialize(de)?;
    Ok(Origin {
        principal: stored.principal,
        token: stored.token,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkEnvelopeHeader {
    #[serde(default)]
    at: String,
    #[serde(default, alias = "access", deserialize_with = "deserialize_origin")]
    origin: Origin,
}

/// Unwraps `{ "origin": ..., "body": { ... } }` queue payloads produced by
/// `POST /v1/ingest` while remaining compatible with flat payloads.
pub(crate) fn unwrap_work_body<T: DeserializeOwned>(
    raw_json: &str,
    label: &str,
) -> Result<(T, Option<Origin>, Option<String>), String> {
    let raw: Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("invalid {label} payload JSON: {e}"))?;
    if let Some(body) = raw.get("body").filter(|v| !v.is_null()) {
        let env: WorkEnvelopeHeader = serde_json::from_value(raw.clone())
            .map_err(|e| format!("invalid wrapped {label} payload JSON: {e}"))?;
        let parsed: T = serde_json::from_value(body.clone())
            .map_err(|e| format!("invalid {label} payload body JSON: {e}"))?;
        Ok((parsed, Some(env.origin), Some(env.at)))
    } else {
        let parsed: T = serde_json::from_value(raw)
            .map_err(|e| format!("invalid {label} payload JSON: {e}"))?;
        Ok((parsed, None, None))
    }
}

pub(crate) fn merge_origin(
    mut origin: Origin,
    top_origin: Option<Origin>,
    item_actor: Option<&str>,
) -> Origin {
    if let Some(top) = top_origin {
        if origin.token.is_empty() {
            origin.token = top.token;
        }
        if origin.principal.is_empty() {
            origin.principal = top.principal;
        }
    }
    if origin.token.is_empty()
        && let Some(actor) = item_actor
    {
        origin.token = actor.to_owned();
    }
    origin
}

pub(crate) fn resolve_at(at: String, top_at: Option<String>, item_at: &str) -> String {
    if !at.trim().is_empty() {
        return at;
    }
    if let Some(top) = top_at
        && !top.trim().is_empty()
    {
        return top;
    }
    item_at.to_owned()
}

/// Normalized extraction unit decoded by a [`SourceConnector`].
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectorUnit {
    pub session_key: String,
    pub observation_id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    pub origin: Origin,
    /// When true, the worker records this unit via `POST /v1/graphs/{graph}/source-turns`.
    pub record_source_turn: bool,
    /// When true, the unit is pushed to `bfm_worker.signal_buffer` instead of immediate extraction.
    pub buffer_only: bool,
    /// Optional document reference for document imports.
    pub document_ref: Option<String>,
    /// Optional provenance metadata attached to nodes and edges created from this unit.
    pub provenance: BTreeMap<String, Value>,
}

/// Pluggable connector decoding a queued item into one or more [`ConnectorUnit`]s.
pub trait SourceConnector: Send + Sync {
    /// Human-readable connector name (e.g. `"agent-session"`, `"document-import"`).
    fn name(&self) -> &'static str;

    /// Returns true if this connector handles items with the given `(source, kind)`.
    fn supports(&self, source: &str, kind: &str) -> bool;

    /// Decodes `item` into one or more normalized [`ConnectorUnit`]s.
    fn decode(&self, item: &QueueItem) -> Result<Vec<ConnectorUnit>, String>;
}

/// Ordered registry of [`SourceConnector`] implementations.
#[derive(Default)]
pub struct ConnectorRegistry {
    connectors: Vec<Arc<dyn SourceConnector>>,
}

impl ConnectorRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry pre-populated with the shipped connectors:
    /// [`FactConnector`], [`DocumentImportConnector`], and [`AgentSessionConnector`].
    #[must_use]
    pub fn with_defaults() -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(FactConnector));
        reg.register(Arc::new(DocumentImportConnector::default()));
        reg.register(Arc::new(AgentSessionConnector));
        reg
    }

    /// Registers a connector. Custom connectors registered later take precedence
    /// if prepended or can be appended; `register` appends in priority order.
    pub fn register(&mut self, connector: Arc<dyn SourceConnector>) {
        self.connectors.push(connector);
    }

    /// Inserts a connector at the front of the registry so it overrides defaults
    /// for matching `(source, kind)` pairs.
    pub fn register_first(&mut self, connector: Arc<dyn SourceConnector>) {
        self.connectors.insert(0, connector);
    }

    /// Resolves the first connector that supports `(source, kind)`.
    #[must_use]
    pub fn resolve(&self, source: &str, kind: &str) -> Option<&dyn SourceConnector> {
        self.connectors
            .iter()
            .find(|c| c.supports(source, kind))
            .map(Arc::as_ref)
    }

    /// Decodes `item` using the matching connector.
    pub fn decode(&self, item: &QueueItem) -> Result<(&'static str, Vec<ConnectorUnit>), String> {
        let connector = self.resolve(&item.source, &item.kind).ok_or_else(|| {
            format!(
                "no source connector registered for source={:?} kind={:?}",
                item.source, item.kind
            )
        })?;
        let units = connector.decode(item)?;
        Ok((connector.name(), units))
    }
}
