use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use super::links::{Link, Source};

/// Why a memory was superseded or retracted in a batch mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SupersessionCause {
    /// Direct user/caller retraction or replacement.
    Direct,
    /// Correction of a prior claim.
    Correction,
    /// Invalidated because a dependency changed.
    Dependency,
}

/// Precondition controlling how a [`BatchWrite`] behaves inside a batch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum BatchWriteCondition {
    /// Always write (subject to deterministic dedup and supersession).
    #[default]
    Always,
    /// Write only if no current memory in the graph has the same content hash.
    IfAbsentByHash,
    /// Supersede current memories matching the candidate's supersession key.
    SupersedeByKey {
        /// Optional supersession cause recorded on superseded predecessors.
        cause: Option<SupersessionCause>,
    },
}

impl Serialize for BatchWriteCondition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct SupersedeBody {
            #[serde(skip_serializing_if = "Option::is_none")]
            cause: Option<SupersessionCause>,
        }
        #[derive(Serialize)]
        struct SupersedeWrapper {
            supersede_by_key: SupersedeBody,
        }
        match self {
            Self::Always => serializer.serialize_str("always"),
            Self::IfAbsentByHash => serializer.serialize_str("if_absent_by_hash"),
            Self::SupersedeByKey { cause: None } => serializer.serialize_str("supersede_by_key"),
            Self::SupersedeByKey { cause } => SupersedeWrapper {
                supersede_by_key: SupersedeBody { cause: *cause },
            }
            .serialize(serializer),
        }
    }
}

/// Add a graph node inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchAddNode {
    #[serde(skip_serializing_if = "Option::is_none")]
    ref_id: Option<String>,
    #[serde(rename = "type")]
    node_type: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invalid_at: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    provenance: BTreeMap<String, Value>,
}

impl BatchAddNode {
    /// Create a node of `node_type`.
    pub fn new(node_type: impl Into<String>) -> Self {
        Self {
            ref_id: None,
            node_type: node_type.into(),
            properties: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            provenance: BTreeMap::new(),
        }
    }

    /// Assign an intra-batch `ref_id` that later edges in the same batch can reference.
    #[must_use]
    pub fn ref_id(mut self, ref_id: impl Into<String>) -> Self {
        self.ref_id = Some(ref_id.into());
        self
    }

    /// Set a single node property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    /// Set all node properties.
    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    /// Set `valid_at` (ISO 8601).
    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    /// Set `invalid_at` (ISO 8601).
    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    /// Set provenance metadata on the created node.
    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

/// Replace an open graph node inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchSetNode {
    id: String,
    #[serde(rename = "type")]
    node_type: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invalid_at: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    provenance: BTreeMap<String, Value>,
}

impl BatchSetNode {
    /// Update node `id` with `node_type`.
    pub fn new(id: impl Into<String>, node_type: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            node_type: node_type.into(),
            properties: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            provenance: BTreeMap::new(),
        }
    }

    /// Set a single node property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    /// Set all node properties.
    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    /// Set `valid_at` (ISO 8601).
    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    /// Set `invalid_at` (ISO 8601).
    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    /// Set provenance metadata on the new node version.
    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

/// Add a graph edge inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchAddEdge {
    #[serde(rename = "type")]
    edge_type: String,
    from: String,
    to: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invalid_at: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    provenance: BTreeMap<String, Value>,
}

impl BatchAddEdge {
    /// Add an edge of `edge_type` from `from` to `to` (node ids or batch `ref_id`s).
    pub fn new(
        edge_type: impl Into<String>,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        Self {
            edge_type: edge_type.into(),
            from: from.into(),
            to: to.into(),
            properties: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            provenance: BTreeMap::new(),
        }
    }

    /// Set a single edge property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    /// Set all edge properties.
    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    /// Set `valid_at` (ISO 8601).
    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    /// Set `invalid_at` (ISO 8601).
    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    /// Set provenance metadata on the created edge.
    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

/// Replace an open graph edge inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchSetEdge {
    id: String,
    #[serde(rename = "type")]
    edge_type: String,
    from: String,
    to: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    properties: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invalid_at: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    provenance: BTreeMap<String, Value>,
}

impl BatchSetEdge {
    /// Update edge `id` with `edge_type`, `from`, and `to`.
    pub fn new(
        id: impl Into<String>,
        edge_type: impl Into<String>,
        from: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            edge_type: edge_type.into(),
            from: from.into(),
            to: to.into(),
            properties: BTreeMap::new(),
            valid_at: None,
            invalid_at: None,
            provenance: BTreeMap::new(),
        }
    }

    /// Set a single edge property.
    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    /// Set all edge properties.
    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    /// Set `valid_at` (ISO 8601).
    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    /// Set `invalid_at` (ISO 8601).
    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    /// Set provenance metadata on the updated edge.
    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

/// Write a memory inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchWrite {
    #[serde(skip_serializing_if = "Option::is_none")]
    ref_id: Option<String>,
    content: String,
    category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entity_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    document_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chunk_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Vec<Source>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<Vec<Link>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    condition: Option<BatchWriteCondition>,
}

impl BatchWrite {
    /// Prepare a memory write with `content` and `category`.
    pub fn new(content: impl Into<String>, category: impl Into<String>) -> Self {
        Self {
            ref_id: None,
            content: content.into(),
            category: category.into(),
            subject: None,
            session_key: None,
            entity_ref: None,
            tags: None,
            valid_at: None,
            observed_at: None,
            confidence: None,
            workspace: None,
            document_ref: None,
            chunk_hash: None,
            sources: None,
            links: None,
            condition: None,
        }
    }

    /// Assign an intra-batch `ref_id` that later edges in the same batch can reference.
    #[must_use]
    pub fn ref_id(mut self, ref_id: impl Into<String>) -> Self {
        self.ref_id = Some(ref_id.into());
        self
    }

    /// Who asserted the memory (`user`, `agent`, or `world`).
    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Conversation session key.
    #[must_use]
    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    /// Entity reference slug.
    #[must_use]
    pub fn entity_ref(mut self, entity_ref: impl Into<String>) -> Self {
        self.entity_ref = Some(entity_ref.into());
        self
    }

    /// Tags attached to the memory.
    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = Some(tags.into_iter().map(Into::into).collect());
        self
    }

    /// When the fact starts holding (ISO 8601).
    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    /// When the source was observed (ISO 8601).
    #[must_use]
    pub fn observed_at(mut self, instant: impl Into<String>) -> Self {
        self.observed_at = Some(instant.into());
        self
    }

    /// Confidence score (0..=1).
    #[must_use]
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// Workspace identifier.
    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    /// Document reference.
    #[must_use]
    pub fn document_ref(mut self, document_ref: impl Into<String>) -> Self {
        self.document_ref = Some(document_ref.into());
        self
    }

    /// Content chunk hash.
    #[must_use]
    pub fn chunk_hash(mut self, chunk_hash: impl Into<String>) -> Self {
        self.chunk_hash = Some(chunk_hash.into());
        self
    }

    /// Add one source citation.
    #[must_use]
    pub fn source(mut self, source: Source) -> Self {
        self.sources.get_or_insert_with(Vec::new).push(source);
        self
    }

    /// Add one outgoing link.
    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.get_or_insert_with(Vec::new).push(link);
        self
    }

    /// Set the batch write precondition.
    #[must_use]
    pub fn condition(mut self, condition: BatchWriteCondition) -> Self {
        self.condition = Some(condition);
        self
    }
}

/// Retract a current memory inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchRetract {
    target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<SupersessionCause>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
}

impl BatchRetract {
    /// Retract `target_id`.
    pub fn new(target_id: impl Into<String>) -> Self {
        Self {
            target_id: target_id.into(),
            cause: None,
            reason: None,
            session_key: None,
        }
    }

    /// Set retraction cause (`direct`, `correction`, or `dependency`).
    #[must_use]
    pub fn cause(mut self, cause: SupersessionCause) -> Self {
        self.cause = Some(cause);
        self
    }

    /// Explanation for the retraction.
    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Session key that triggered the retraction.
    #[must_use]
    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum TypedBatchOp {
    AddNode(BatchAddNode),
    SetNode(BatchSetNode),
    CloseNode { id: String },
    AddEdge(BatchAddEdge),
    SetEdge(BatchSetEdge),
    CloseEdge { id: String },
    Write(Box<BatchWrite>),
    Retract(BatchRetract),
    AddLinks { target_id: String, links: Vec<Link> },
    UpdateAttributes { target_id: String, patch: Value },
}

/// One operation inside a [`MutateBatch`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchOp(BatchOpInner);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
enum BatchOpInner {
    Typed(TypedBatchOp),
    Raw(Value),
}

impl BatchOp {
    /// Add a graph node.
    pub fn add_node(op: BatchAddNode) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddNode(op)))
    }

    /// Replace an open graph node.
    pub fn set_node(op: BatchSetNode) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::SetNode(op)))
    }

    /// Close an open graph node and its incident edges.
    pub fn close_node(id: impl Into<String>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::CloseNode {
            id: id.into(),
        }))
    }

    /// Add a graph edge.
    pub fn add_edge(op: BatchAddEdge) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddEdge(op)))
    }

    /// Replace an open graph edge.
    pub fn set_edge(op: BatchSetEdge) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::SetEdge(op)))
    }

    /// Close an open graph edge.
    pub fn close_edge(id: impl Into<String>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::CloseEdge {
            id: id.into(),
        }))
    }

    /// Write a memory inside the batch.
    pub fn write(op: BatchWrite) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::Write(Box::new(op))))
    }

    /// Retract a memory inside the batch.
    pub fn retract(op: BatchRetract) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::Retract(op)))
    }

    /// Append links to a stored memory inside the batch.
    pub fn add_links(target_id: impl Into<String>, links: Vec<Link>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddLinks {
            target_id: target_id.into(),
            links,
        }))
    }

    /// Patch structured attributes on a stored memory inside the batch.
    pub fn update_attributes(target_id: impl Into<String>, patch: Value) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::UpdateAttributes {
            target_id: target_id.into(),
            patch,
        }))
    }

    /// Construct an untyped JSON operation object directly.
    pub fn raw(op: Value) -> Self {
        Self(BatchOpInner::Raw(op))
    }
}

/// Atomic batch of graph mutations for [`super::Graphs::mutate`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct MutateBatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    operations: Vec<BatchOp>,
}

impl MutateBatch {
    /// Start a mutation batch from `operations`.
    pub fn new(operations: impl IntoIterator<Item = BatchOp>) -> Self {
        Self {
            idempotency_key: None,
            session_key: None,
            operations: operations.into_iter().collect(),
        }
    }

    /// Make retries idempotent under `key`.
    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    /// Associate the batch with `session_key`.
    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    /// Append one operation to the batch.
    #[must_use]
    pub fn push(mut self, op: BatchOp) -> Self {
        self.operations.push(op);
        self
    }
}

/// Per-operation outcome in [`MutateBatchResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum BatchOpResult {
    /// A memory was written.
    Written {
        /// Created memory id.
        id: String,
        /// Ids of superseded predecessors.
        superseded_ids: Vec<String>,
    },
    /// A memory write matched an existing memory and deduplicated.
    Deduplicated {
        /// Existing memory id kept.
        kept_id: String,
    },
    /// A memory was retracted.
    Retracted {
        /// Retracted memory id.
        id: String,
        /// Whether this retraction was a replay of an already retracted target.
        replay: bool,
    },
    /// Links were added to a memory.
    LinksAdded {
        /// Memory id.
        id: String,
        /// Whether new links were added.
        changed: bool,
    },
    /// Attributes were patched on a memory.
    AttributesUpdated {
        /// Memory id.
        id: String,
        /// Whether attributes changed.
        changed: bool,
    },
    /// A graph node was added.
    NodeAdded {
        /// Created node id.
        id: String,
        /// Optional intra-batch `ref_id`.
        #[serde(default)]
        ref_id: Option<String>,
    },
    /// A graph node was updated.
    NodeUpdated {
        /// Updated node id.
        id: String,
        /// Whether a new version was written.
        changed: bool,
    },
    /// A graph node was closed.
    NodeClosed {
        /// Target node id.
        id: String,
        /// Whether the node was closed.
        closed: bool,
    },
    /// A graph edge was added.
    EdgeAdded {
        /// Created edge id.
        id: String,
    },
    /// A graph edge was updated.
    EdgeUpdated {
        /// Updated edge id.
        id: String,
        /// Whether a new version was written.
        changed: bool,
    },
    /// A graph edge was closed.
    EdgeClosed {
        /// Target edge id.
        id: String,
        /// Whether the edge was closed.
        closed: bool,
    },
    /// Any future result kind returned by a newer server.
    #[serde(other)]
    Unknown,
}

/// Result of [`super::Graphs::mutate`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct MutateBatchResponse {
    /// Graph revision after the batch committed.
    pub revision: i64,
    /// `true` when `idempotency_key` replayed an earlier committed batch.
    pub idempotent_replay: bool,
    /// Per-operation results in request order.
    pub results: Vec<BatchOpResult>,
}
