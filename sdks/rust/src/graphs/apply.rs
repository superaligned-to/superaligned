use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use super::links::{Link, Source};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SupersessionCause {
    Direct,
    Correction,
    Dependency,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum BatchWriteCondition {
    #[default]
    Always,
    IfAbsentByHash,
    SupersedeByKey {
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

    #[must_use]
    pub fn ref_id(mut self, ref_id: impl Into<String>) -> Self {
        self.ref_id = Some(ref_id.into());
        self
    }

    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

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

    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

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

    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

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

    #[must_use]
    pub fn property(mut self, key: impl Into<String>, value: Value) -> Self {
        self.properties.insert(key.into(), value);
        self
    }

    #[must_use]
    pub fn properties(mut self, properties: BTreeMap<String, Value>) -> Self {
        self.properties = properties;
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn invalid_at(mut self, instant: impl Into<String>) -> Self {
        self.invalid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn provenance(mut self, provenance: BTreeMap<String, Value>) -> Self {
        self.provenance = provenance;
        self
    }
}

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

    #[must_use]
    pub fn ref_id(mut self, ref_id: impl Into<String>) -> Self {
        self.ref_id = Some(ref_id.into());
        self
    }

    #[must_use]
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    #[must_use]
    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    #[must_use]
    pub fn entity_ref(mut self, entity_ref: impl Into<String>) -> Self {
        self.entity_ref = Some(entity_ref.into());
        self
    }

    #[must_use]
    pub fn tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tags = Some(tags.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn valid_at(mut self, instant: impl Into<String>) -> Self {
        self.valid_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn observed_at(mut self, instant: impl Into<String>) -> Self {
        self.observed_at = Some(instant.into());
        self
    }

    #[must_use]
    pub fn confidence(mut self, confidence: f64) -> Self {
        self.confidence = Some(confidence);
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn document_ref(mut self, document_ref: impl Into<String>) -> Self {
        self.document_ref = Some(document_ref.into());
        self
    }

    #[must_use]
    pub fn chunk_hash(mut self, chunk_hash: impl Into<String>) -> Self {
        self.chunk_hash = Some(chunk_hash.into());
        self
    }

    #[must_use]
    pub fn source(mut self, source: Source) -> Self {
        self.sources.get_or_insert_with(Vec::new).push(source);
        self
    }

    #[must_use]
    pub fn link(mut self, link: Link) -> Self {
        self.links.get_or_insert_with(Vec::new).push(link);
        self
    }

    #[must_use]
    pub fn condition(mut self, condition: BatchWriteCondition) -> Self {
        self.condition = Some(condition);
        self
    }
}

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
    pub fn new(target_id: impl Into<String>) -> Self {
        Self {
            target_id: target_id.into(),
            cause: None,
            reason: None,
            session_key: None,
        }
    }

    #[must_use]
    pub fn cause(mut self, cause: SupersessionCause) -> Self {
        self.cause = Some(cause);
        self
    }

    #[must_use]
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BatchOp(BatchOpInner);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
enum BatchOpInner {
    Typed(TypedBatchOp),
    Raw(Value),
}

impl BatchOp {
    pub fn add_node(op: BatchAddNode) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddNode(op)))
    }

    pub fn set_node(op: BatchSetNode) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::SetNode(op)))
    }

    pub fn close_node(id: impl Into<String>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::CloseNode {
            id: id.into(),
        }))
    }

    pub fn add_edge(op: BatchAddEdge) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddEdge(op)))
    }

    pub fn set_edge(op: BatchSetEdge) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::SetEdge(op)))
    }

    pub fn close_edge(id: impl Into<String>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::CloseEdge {
            id: id.into(),
        }))
    }

    pub fn write(op: BatchWrite) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::Write(Box::new(op))))
    }

    pub fn retract(op: BatchRetract) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::Retract(op)))
    }

    pub fn add_links(target_id: impl Into<String>, links: Vec<Link>) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::AddLinks {
            target_id: target_id.into(),
            links,
        }))
    }

    pub fn update_attributes(target_id: impl Into<String>, patch: Value) -> Self {
        Self(BatchOpInner::Typed(TypedBatchOp::UpdateAttributes {
            target_id: target_id.into(),
            patch,
        }))
    }

    pub fn raw(op: Value) -> Self {
        Self(BatchOpInner::Raw(op))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ApplyBatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    operations: Vec<BatchOp>,
}

impl ApplyBatch {
    pub fn new(operations: impl IntoIterator<Item = BatchOp>) -> Self {
        Self {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations: operations.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    #[must_use]
    pub fn push(mut self, op: BatchOp) -> Self {
        self.operations.push(op);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum BatchOpResult {
    Written {
        id: String,
        superseded_ids: Vec<String>,
    },
    Deduplicated {
        kept_id: String,
    },
    Retracted {
        id: String,
        replay: bool,
    },
    LinksAdded {
        id: String,
        changed: bool,
    },
    AttributesUpdated {
        id: String,
        changed: bool,
    },
    NodeAdded {
        id: String,
        #[serde(default)]
        ref_id: Option<String>,
    },
    NodeUpdated {
        id: String,
        changed: bool,
    },
    NodeClosed {
        id: String,
        closed: bool,
    },
    EdgeAdded {
        id: String,
    },
    EdgeUpdated {
        id: String,
        changed: bool,
    },
    EdgeClosed {
        id: String,
        closed: bool,
    },
    Rejected {
        reason: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ApplyBatchResponse {
    pub revision: i64,
    pub idempotent_replay: bool,
    pub results: Vec<BatchOpResult>,
}
