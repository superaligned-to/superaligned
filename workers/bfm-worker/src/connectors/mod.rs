//! Pluggable source connector abstraction for the standalone BFM worker.
//!
//! Connectors decode queued items (`QueueItem`) from heterogeneous sources into
//! normalized [`ConnectorUnit`] records ready for ontology-driven extraction.
//! Two connectors ship out of the box:
//! - [`AgentSessionConnector`] (`turn` / `session` / `buffer`)
//! - [`DocumentImportConnector`] (`document` / `doc` / `import`)

pub mod agent_session;
pub mod document;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::queue::QueueItem;

pub use agent_session::{AgentSessionConnector, TurnPayload};
pub use document::DocumentImportConnector;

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

    /// Creates a registry pre-populated with the two shipped connectors:
    /// [`AgentSessionConnector`] and [`DocumentImportConnector`].
    #[must_use]
    pub fn with_defaults() -> Self {
        let mut reg = Self::new();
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
