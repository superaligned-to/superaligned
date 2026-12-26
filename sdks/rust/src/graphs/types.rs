use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

#[derive(Serialize)]
struct PinnedRef<'a> {
    graph: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum GraphSchemaInit {
    #[default]
    Default,
    None,
    Metamodel,
    Profile(String),
    Pinned {
        graph: String,
        revision: Option<u64>,
    },
}

impl Serialize for GraphSchemaInit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Default => serializer.serialize_str("default"),
            Self::None => serializer.serialize_str("none"),
            Self::Metamodel => serializer.serialize_str("metamodel"),
            Self::Profile(spec) => serializer.serialize_str(spec),
            Self::Pinned { graph, revision } => PinnedRef {
                graph,
                revision: *revision,
            }
            .serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum GraphSchemaTarget {
    #[default]
    Default,
    None,
    Profile(String),
    Pinned {
        graph: String,
        revision: Option<u64>,
    },
}

impl Serialize for GraphSchemaTarget {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Default => serializer.serialize_str("default"),
            Self::None => serializer.serialize_str("none"),
            Self::Profile(spec) => serializer.serialize_str(spec),
            Self::Pinned { graph, revision } => PinnedRef {
                graph,
                revision: *revision,
            }
            .serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindGraphSchema {
    schema: GraphSchemaTarget,
}

impl BindGraphSchema {
    pub fn new(schema: GraphSchemaTarget) -> Self {
        Self { schema }
    }

    pub fn default_schema() -> Self {
        Self::new(GraphSchemaTarget::Default)
    }

    #[deprecated(note = "use default_schema")]
    pub fn default_ontology() -> Self {
        Self::default_schema()
    }

    pub fn none() -> Self {
        Self::new(GraphSchemaTarget::None)
    }

    pub fn profile(spec: impl Into<String>) -> Self {
        Self::new(GraphSchemaTarget::Profile(spec.into()))
    }

    pub fn pinned(graph: impl Into<String>, revision: Option<u64>) -> Self {
        Self::new(GraphSchemaTarget::Pinned {
            graph: graph.into(),
            revision,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateGraph {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<GraphSchemaInit>,
}

impl CreateGraph {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            schema: None,
        }
    }

    #[must_use]
    pub fn schema(mut self, schema: GraphSchemaInit) -> Self {
        self.schema = Some(schema);
        self
    }

    #[deprecated(note = "use schema")]
    #[must_use]
    pub fn ontology(self, schema: GraphSchemaInit) -> Self {
        self.schema(schema)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphSchemaBinding {
    pub mode: String,
    #[serde(default)]
    pub graph: Option<String>,
    #[serde(default)]
    pub revision: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpdateGraph {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_default: Option<bool>,
}

impl UpdateGraph {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    #[must_use]
    pub fn is_default(mut self, is_default: bool) -> Self {
        self.is_default = Some(is_default);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphInfo {
    pub name: String,
    pub schema: GraphSchemaBinding,
    #[deprecated(note = "use schema")]
    pub ontology: GraphSchemaBinding,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub revision: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphList {
    pub graphs: Vec<GraphInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphDeleted {
    pub name: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphStats {
    pub graph: String,
    pub revision: i64,
    pub schema: GraphSchemaBinding,
    #[deprecated(note = "use schema")]
    pub ontology: GraphSchemaBinding,
    pub nodes: u64,
    pub edges: u64,
    pub untyped_nodes: u64,
    #[serde(default)]
    pub node_types: BTreeMap<String, u64>,
    #[serde(default)]
    pub edge_types: BTreeMap<String, u64>,
    #[serde(default)]
    pub agents: BTreeMap<String, u64>,
    #[serde(default)]
    pub node_statuses: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GraphGc {
    #[serde(skip_serializing_if = "Option::is_none")]
    dry_run: Option<bool>,
}

impl GraphGc {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = Some(dry_run);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct GraphGcResponse {
    pub graph: String,
    pub dry_run: bool,
    pub revision: i64,
    pub orphan_turns_pruned: u64,
    pub co_occurs_edges_removed: u64,
    pub duplicate_nodes_merged: u64,
    pub prefixed_nodes_normalized: u64,
    pub edges_rewired: u64,
    pub edges_deduplicated: u64,
    #[serde(default)]
    pub memories_promoted: u64,
    #[serde(default)]
    pub empty_memories_closed: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphView {
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
}

impl GraphView {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeListQuery {
    pub(crate) node_type: Option<String>,
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: Option<u64>,
}

impl NodeListQuery {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn node_type(mut self, node_type: impl Into<String>) -> Self {
        self.node_type = Some(node_type.into());
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphNodeRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub valid_at: Option<String>,
    #[serde(default)]
    pub invalid_at: Option<String>,
    #[serde(default)]
    pub provenance: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct NodeList {
    pub graph: String,
    pub revision: i64,
    pub nodes: Vec<GraphNodeRecord>,
    #[serde(default)]
    pub has_more: Option<bool>,
    #[serde(default)]
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct NodeErased {
    pub id: String,
    pub erased: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EdgeListQuery {
    pub(crate) edge_type: Option<String>,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) revision: Option<u64>,
    pub(crate) as_of: Option<String>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: Option<u64>,
}

impl EdgeListQuery {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn edge_type(mut self, edge_type: impl Into<String>) -> Self {
        self.edge_type = Some(edge_type.into());
        self
    }

    #[must_use]
    pub fn from(mut self, from: impl Into<String>) -> Self {
        self.from = Some(from.into());
        self
    }

    #[must_use]
    pub fn to(mut self, to: impl Into<String>) -> Self {
        self.to = Some(to.into());
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphEdgeRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub properties: BTreeMap<String, Value>,
    #[serde(default)]
    pub valid_at: Option<String>,
    #[serde(default)]
    pub invalid_at: Option<String>,
    #[serde(default)]
    pub provenance: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct EdgeList {
    pub graph: String,
    pub revision: i64,
    pub edges: Vec<GraphEdgeRecord>,
    #[serde(default)]
    pub has_more: Option<bool>,
    #[serde(default)]
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphSearchHit {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub score: f64,
    #[serde(default)]
    pub lexical_rank: Option<u32>,
    pub node: GraphNodeRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LexicalSearch {
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
    #[serde(rename = "taskContext", skip_serializing_if = "Option::is_none")]
    task_context: Option<String>,
    #[serde(rename = "sessionKey", skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
}

impl LexicalSearch {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            as_of: None,
            revision: None,
            limit: None,
            offset: None,
            timeout_ms: None,
            task_context: None,
            session_key: None,
            workspace: None,
        }
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn offset(mut self, offset: u32) -> Self {
        self.offset = Some(offset);
        self
    }

    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    #[must_use]
    pub fn task_context(mut self, mode: impl Into<String>) -> Self {
        self.task_context = Some(mode.into());
        self
    }

    #[must_use]
    pub fn session_key(mut self, key: impl Into<String>) -> Self {
        self.session_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }
}

impl From<&str> for LexicalSearch {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for LexicalSearch {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&LexicalSearch> for LexicalSearch {
    fn from(search: &LexicalSearch) -> Self {
        search.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct GraphSearchResponse {
    pub graph: String,
    pub revision: i64,
    pub hits: Vec<GraphSearchHit>,
    #[serde(default)]
    pub has_more: Option<bool>,
    #[serde(default)]
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum QueryOrder {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct NodeQuery {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    node_type: Option<String>,
    #[serde(rename = "where", skip_serializing_if = "Option::is_none")]
    where_filter: Option<BTreeMap<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    order: Option<QueryOrder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replaced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u32>,
}

impl NodeQuery {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn node_type(mut self, node_type: impl Into<String>) -> Self {
        self.node_type = Some(node_type.into());
        self
    }

    #[must_use]
    pub fn about(self, entity_ref: impl Into<String>) -> Self {
        self.filter("entityRef", Value::String(entity_ref.into()))
    }

    #[must_use]
    pub fn workspace(self, workspace: impl Into<String>) -> Self {
        self.filter("workspace", Value::String(workspace.into()))
    }

    #[must_use]
    pub fn filter(mut self, property: impl Into<String>, condition: Value) -> Self {
        self.where_filter
            .get_or_insert_with(BTreeMap::new)
            .insert(property.into(), condition);
        self
    }

    #[must_use]
    pub fn where_map(mut self, filters: BTreeMap<String, Value>) -> Self {
        self.where_filter = Some(filters);
        self
    }

    #[must_use]
    pub fn order_by(mut self, property: impl Into<String>) -> Self {
        self.order_by = Some(property.into());
        self
    }

    #[must_use]
    pub fn order(mut self, order: QueryOrder) -> Self {
        self.order = Some(order);
        self
    }

    #[must_use]
    pub fn replaced(mut self, replaced: bool) -> Self {
        self.replaced = Some(replaced);
        self
    }

    #[must_use]
    pub fn as_of(mut self, instant: impl Into<String>) -> Self {
        self.as_of = Some(instant.into());
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: u64) -> Self {
        self.revision = Some(revision);
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }

    #[must_use]
    pub fn offset(mut self, offset: u32) -> Self {
        self.offset = Some(offset);
        self
    }

    #[must_use]
    pub fn timeout_ms(mut self, timeout_ms: u32) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SchemaDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub node_types: Vec<Value>,
    #[serde(default)]
    pub edge_types: Vec<Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct SchemaImportOutcome {
    pub graph: String,
    pub revision: i64,
    pub node_types: u64,
    pub edge_types: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct GraphEventRecord {
    pub id: i64,
    pub at: String,
    pub kind: String,
    pub actor: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub session_key: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub payload: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmitEvent {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<BTreeMap<String, Value>>,
}

impl EmitEvent {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            targets: None,
            target_id: None,
            item_id: None,
            agent: None,
            session_key: None,
            workspace: None,
            payload: None,
        }
    }

    #[must_use]
    pub fn targets(mut self, targets: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.targets = Some(targets.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn target_id(mut self, id: impl Into<String>) -> Self {
        self.target_id = Some(id.into());
        self
    }

    #[must_use]
    pub fn item_id(mut self, id: impl Into<String>) -> Self {
        self.item_id = Some(id.into());
        self
    }

    #[must_use]
    pub fn agent(mut self, agent: impl Into<String>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    #[must_use]
    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn payload(mut self, payload: BTreeMap<String, Value>) -> Self {
        self.payload = Some(payload);
        self
    }

    #[must_use]
    pub fn payload_field(mut self, key: impl Into<String>, value: Value) -> Self {
        self.payload
            .get_or_insert_with(BTreeMap::new)
            .insert(key.into(), value);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct EmitEventResponse {
    pub event: GraphEventRecord,
    #[serde(default)]
    pub updated_nodes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListEventsQuery {
    pub(crate) after: Option<i64>,
    pub(crate) kinds: Option<Vec<String>>,
    pub(crate) workspace: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) limit: Option<u64>,
}

impl ListEventsQuery {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn after(mut self, cursor: i64) -> Self {
        self.after = Some(cursor);
        self
    }

    #[must_use]
    pub fn kinds(mut self, kinds: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.kinds = Some(kinds.into_iter().map(Into::into).collect());
        self
    }

    #[must_use]
    pub fn workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }

    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ListEventsResponse {
    pub graph: String,
    #[serde(default)]
    pub events: Vec<GraphEventRecord>,
    pub next_cursor: i64,
}

#[deprecated(note = "use GraphSchemaInit")]
pub type GraphOntologyInit = GraphSchemaInit;

#[deprecated(note = "use GraphSchemaTarget")]
pub type GraphOntologyTarget = GraphSchemaTarget;

#[deprecated(note = "use GraphSchemaBinding")]
pub type GraphOntologyBinding = GraphSchemaBinding;

#[deprecated(note = "use BindGraphSchema")]
pub type BindGraphOntology = BindGraphSchema;

#[deprecated(note = "use SchemaDocument")]
pub type OntologyDocument = SchemaDocument;

#[deprecated(note = "use SchemaImportOutcome")]
pub type OntologyImportOutcome = SchemaImportOutcome;
