//! Three-level ontology metamodel, graph-to-vocabulary compiler, and validator.
//!
//! Level 0 (Metamodel, fixed in the engine):
//! - Meta node types: `node_type`, `edge_type`, `property_def`
//! - Meta edge types: `extends`, `has-property`, `domain`, `range`
//!
//! Level 1 (Ontology graphs):
//! - Regular BFM graphs whose nodes and edges conform to the fixed metamodel.
//! - Compiled to a [`CompiledOntology`] (containing [`OntologySchema`] and
//!   [`Vocabulary`]) cached per `(ontology_graph, revision)`.
//!
//! Level 2 (Instance graphs):
//! - Regular BFM graphs pinned to an `(ontology_graph, revision)`, or explicitly
//!   schemaless (`none`). Every mutation batch is validated against the pinned
//!   schema and stamps the ontology revision into version provenance.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::graph::types::{Edge, Node, RELATION, SUPERSEDES};
use crate::temporal::parse_instant;
use crate::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, NAME_MAX, Vocabulary, valid_name};

/// Synthetic ontology graph identifier for graphs governed by the fixed metamodel.
pub const METAMODEL_GRAPH: &str = "__metamodel__";

/// Fixed metamodel node types.
pub const META_NODE_TYPE: &str = "node_type";
pub const META_EDGE_TYPE: &str = "edge_type";
pub const META_PROPERTY_DEF: &str = "property_def";

/// Fixed metamodel edge types.
pub const META_EXTENDS: &str = "extends";
pub const META_HAS_PROPERTY: &str = "has-property";
pub const META_DOMAIN: &str = "domain";
pub const META_RANGE: &str = "range";

/// Default safety caps for ontology compilation.
pub const MAX_NODE_TYPES: usize = 256;
pub const MAX_EDGE_TYPES: usize = 256;
pub const MAX_PROPERTIES: usize = 1024;
pub const MAX_INHERITANCE_DEPTH: usize = 16;

/// Caps enforced when compiling an ontology graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OntologyLimits {
    pub max_node_types: usize,
    pub max_edge_types: usize,
    pub max_properties: usize,
    pub max_inheritance_depth: usize,
}

impl Default for OntologyLimits {
    fn default() -> Self {
        Self {
            max_node_types: MAX_NODE_TYPES,
            max_edge_types: MAX_EDGE_TYPES,
            max_properties: MAX_PROPERTIES,
            max_inheritance_depth: MAX_INHERITANCE_DEPTH,
        }
    }
}

/// A pinned reference to an ontology graph at a specific revision.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OntologyRef {
    pub graph: String,
    pub revision: i64,
}

/// Tri-state ontology binding recorded on a graph in the catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GraphOntology {
    /// No ontology binding has been recorded yet (legacy/uninitialized default graph).
    #[default]
    Unset,
    /// Explicitly schemaless (`none`).
    None,
    /// This graph is itself an ontology graph governed by the fixed metamodel.
    Metamodel,
    /// Pinned to an ontology graph at a specific revision.
    Pinned(OntologyRef),
}

impl GraphOntology {
    #[must_use]
    pub fn is_metamodel(&self) -> bool {
        matches!(self, Self::Metamodel)
    }

    #[must_use]
    pub fn is_schemaless(&self) -> bool {
        matches!(self, Self::None)
    }

    #[must_use]
    pub fn pinned(&self) -> Option<&OntologyRef> {
        match self {
            Self::Pinned(r) => Some(r),
            _ => None,
        }
    }
}

/// Tri-state ontology selection when creating a new graph.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CreateGraphOntology {
    /// Absent: resolve `default_ontology` from config.
    #[default]
    Default,
    /// Explicit `none`: create a schemaless graph.
    None,
    /// Pin an existing ontology graph (at `revision`, or its current revision if absent).
    Ref {
        graph: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<i64>,
    },
    /// Create an ontology graph governed by the fixed metamodel.
    Metamodel,
}

/// Supported property value types in the metamodel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PropertyType {
    String,
    Number,
    Integer,
    Boolean,
    Timestamp,
    Array,
    Object,
    Any,
}

impl PropertyType {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            "integer" => Some(Self::Integer),
            "boolean" => Some(Self::Boolean),
            "timestamp" => Some(Self::Timestamp),
            "array" => Some(Self::Array),
            "object" => Some(Self::Object),
            "any" => Some(Self::Any),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Boolean => "boolean",
            Self::Timestamp => "timestamp",
            Self::Array => "array",
            Self::Object => "object",
            Self::Any => "any",
        }
    }

    #[must_use]
    pub fn matches(self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Number => value.is_number(),
            Self::Integer => value.as_i64().is_some() || value.as_u64().is_some(),
            Self::Boolean => value.is_boolean(),
            Self::Timestamp => value.as_str().is_some_and(|s| parse_instant(s).is_some()),
            Self::Array => value.is_array(),
            Self::Object => value.is_object(),
            Self::Any => true,
        }
    }
}

/// A compiled property definition attached to a node type or edge type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyDef {
    pub name: String,
    pub value_type: PropertyType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A compiled node type definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeTypeDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, PropertyDef>,
    /// Optional profile classification (`"category"` or `"entity"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_importance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<bool>,
    #[serde(default)]
    pub fallback: bool,
}

/// A compiled edge type definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeTypeDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub ranges: Vec<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, PropertyDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// Compiled graph schema used to validate node and edge mutations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OntologySchema {
    schemaless: bool,
    metamodel: bool,
    node_types: BTreeMap<String, NodeTypeDef>,
    edge_types: BTreeMap<String, EdgeTypeDef>,
    node_ancestors: HashMap<String, HashSet<String>>,
    edge_ancestors: HashMap<String, HashSet<String>>,
    effective_node_props: HashMap<String, BTreeMap<String, PropertyDef>>,
    effective_edge_props: HashMap<String, BTreeMap<String, PropertyDef>>,
    effective_domains: HashMap<String, Vec<String>>,
    effective_ranges: HashMap<String, Vec<String>>,
}

impl OntologySchema {
    /// Open schema that accepts any well-formed node/edge type and properties.
    #[must_use]
    pub fn schemaless() -> Self {
        Self {
            schemaless: true,
            ..Self::default()
        }
    }

    /// Fixed metamodel schema that governs ontology graphs.
    #[must_use]
    pub fn metamodel() -> Self {
        let mut node_types = BTreeMap::new();
        let prop = |name: &str, value_type: PropertyType, required: bool| {
            (
                name.to_owned(),
                PropertyDef {
                    name: name.to_owned(),
                    value_type,
                    required,
                    description: None,
                },
            )
        };

        node_types.insert(
            META_NODE_TYPE.to_owned(),
            NodeTypeDef {
                name: META_NODE_TYPE.to_owned(),
                description: Some("Declares a node type in an ontology".to_owned()),
                extends: Vec::new(),
                properties: BTreeMap::from([
                    prop("name", PropertyType::String, true),
                    prop("description", PropertyType::String, false),
                    prop("kind", PropertyType::String, false),
                    prop("base_importance", PropertyType::Number, false),
                    prop("actor", PropertyType::Boolean, false),
                    prop("dashed", PropertyType::Boolean, false),
                    prop("extract", PropertyType::Boolean, false),
                    prop("fallback", PropertyType::Boolean, false),
                ]),
                kind: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                fallback: false,
            },
        );
        node_types.insert(
            META_EDGE_TYPE.to_owned(),
            NodeTypeDef {
                name: META_EDGE_TYPE.to_owned(),
                description: Some("Declares an edge type in an ontology".to_owned()),
                extends: Vec::new(),
                properties: BTreeMap::from([
                    prop("name", PropertyType::String, true),
                    prop("description", PropertyType::String, false),
                    prop("weight", PropertyType::Number, false),
                    prop("timeless", PropertyType::Boolean, false),
                    prop("role", PropertyType::String, false),
                ]),
                kind: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                fallback: false,
            },
        );
        node_types.insert(
            META_PROPERTY_DEF.to_owned(),
            NodeTypeDef {
                name: META_PROPERTY_DEF.to_owned(),
                description: Some("Declares a property definition in an ontology".to_owned()),
                extends: Vec::new(),
                properties: BTreeMap::from([
                    prop("name", PropertyType::String, true),
                    prop("value_type", PropertyType::String, true),
                    prop("required", PropertyType::Boolean, false),
                    prop("description", PropertyType::String, false),
                ]),
                kind: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                fallback: false,
            },
        );

        let mut edge_types = BTreeMap::new();
        edge_types.insert(
            META_EXTENDS.to_owned(),
            EdgeTypeDef {
                name: META_EXTENDS.to_owned(),
                description: Some("Subtype inheritance between types".to_owned()),
                extends: Vec::new(),
                domains: vec![META_NODE_TYPE.to_owned(), META_EDGE_TYPE.to_owned()],
                ranges: vec![META_NODE_TYPE.to_owned(), META_EDGE_TYPE.to_owned()],
                properties: BTreeMap::new(),
                weight: None,
                timeless: Some(true),
                role: None,
            },
        );
        edge_types.insert(
            META_HAS_PROPERTY.to_owned(),
            EdgeTypeDef {
                name: META_HAS_PROPERTY.to_owned(),
                description: Some("Attaches a property definition to a type".to_owned()),
                extends: Vec::new(),
                domains: vec![META_NODE_TYPE.to_owned(), META_EDGE_TYPE.to_owned()],
                ranges: vec![META_PROPERTY_DEF.to_owned()],
                properties: BTreeMap::new(),
                weight: None,
                timeless: Some(true),
                role: None,
            },
        );
        edge_types.insert(
            META_DOMAIN.to_owned(),
            EdgeTypeDef {
                name: META_DOMAIN.to_owned(),
                description: Some(
                    "Constrains allowed source node types of an edge type".to_owned(),
                ),
                extends: Vec::new(),
                domains: vec![META_EDGE_TYPE.to_owned()],
                ranges: vec![META_NODE_TYPE.to_owned()],
                properties: BTreeMap::new(),
                weight: None,
                timeless: Some(true),
                role: None,
            },
        );
        edge_types.insert(
            META_RANGE.to_owned(),
            EdgeTypeDef {
                name: META_RANGE.to_owned(),
                description: Some(
                    "Constrains allowed target node types of an edge type".to_owned(),
                ),
                extends: Vec::new(),
                domains: vec![META_EDGE_TYPE.to_owned()],
                ranges: vec![META_NODE_TYPE.to_owned()],
                properties: BTreeMap::new(),
                weight: None,
                timeless: Some(true),
                role: None,
            },
        );

        let effective_node_props = node_types
            .iter()
            .map(|(k, v)| (k.clone(), v.properties.clone()))
            .collect();
        let effective_edge_props = edge_types
            .iter()
            .map(|(k, v)| (k.clone(), v.properties.clone()))
            .collect();
        let effective_domains = edge_types
            .iter()
            .map(|(k, v)| (k.clone(), v.domains.clone()))
            .collect();
        let effective_ranges = edge_types
            .iter()
            .map(|(k, v)| (k.clone(), v.ranges.clone()))
            .collect();

        Self {
            schemaless: false,
            metamodel: true,
            node_types,
            edge_types,
            node_ancestors: HashMap::new(),
            edge_ancestors: HashMap::new(),
            effective_node_props,
            effective_edge_props,
            effective_domains,
            effective_ranges,
        }
    }

    #[must_use]
    pub fn is_schemaless(&self) -> bool {
        self.schemaless
    }

    #[must_use]
    pub fn is_metamodel(&self) -> bool {
        self.metamodel
    }

    #[must_use]
    pub fn node_types(&self) -> &BTreeMap<String, NodeTypeDef> {
        &self.node_types
    }

    #[must_use]
    pub fn edge_types(&self) -> &BTreeMap<String, EdgeTypeDef> {
        &self.edge_types
    }

    #[must_use]
    pub fn is_node_subtype(&self, sub: &str, sup: &str) -> bool {
        sub == sup
            || self
                .node_ancestors
                .get(sub)
                .is_some_and(|anc| anc.contains(sup))
    }

    #[must_use]
    pub fn is_edge_subtype(&self, sub: &str, sup: &str) -> bool {
        sub == sup
            || self
                .edge_ancestors
                .get(sub)
                .is_some_and(|anc| anc.contains(sup))
    }

    #[must_use]
    pub fn effective_node_properties(&self, kind: &str) -> Option<&BTreeMap<String, PropertyDef>> {
        self.effective_node_props.get(kind)
    }

    #[must_use]
    pub fn effective_edge_properties(&self, kind: &str) -> Option<&BTreeMap<String, PropertyDef>> {
        self.effective_edge_props.get(kind)
    }

    /// Validates a node's type and properties against this schema.
    pub fn validate_node(&self, kind: &str, properties: &Map<String, Value>) -> Result<(), String> {
        if self.schemaless {
            if !valid_ontology_name(kind) {
                return Err(format!("invalid node type {kind:?}"));
            }
            return Ok(());
        }
        if !self.node_types.contains_key(kind) {
            return Err(format!("unknown node type {kind:?}"));
        }
        if let Some(props) = self.effective_node_props.get(kind) {
            validate_properties("node", kind, props, properties)?;
        }
        if self.metamodel {
            validate_metamodel_node(kind, properties)?;
        }
        Ok(())
    }

    /// Validates an edge's type, properties, and domain/range against this schema.
    pub fn validate_edge(
        &self,
        kind: &str,
        from_kind: &str,
        to_kind: &str,
        properties: &Map<String, Value>,
    ) -> Result<(), String> {
        if self.schemaless {
            if !valid_ontology_name(kind) {
                return Err(format!("invalid edge type {kind:?}"));
            }
            return Ok(());
        }
        if !self.edge_types.contains_key(kind) {
            return Err(format!("unknown edge type {kind:?}"));
        }
        if self.metamodel && kind == META_EXTENDS && from_kind != to_kind {
            return Err(format!(
                "meta-edge {META_EXTENDS} requires matching endpoint types, got {from_kind:?} -> {to_kind:?}"
            ));
        }
        if let Some(domains) = self.effective_domains.get(kind)
            && !domains.is_empty()
            && !domains.iter().any(|d| self.is_node_subtype(from_kind, d))
        {
            return Err(format!(
                "edge {kind:?} source node type {from_kind:?} is not in domain [{}]",
                domains.join(", ")
            ));
        }
        if let Some(ranges) = self.effective_ranges.get(kind)
            && !ranges.is_empty()
            && !ranges.iter().any(|r| self.is_node_subtype(to_kind, r))
        {
            return Err(format!(
                "edge {kind:?} target node type {to_kind:?} is not in range [{}]",
                ranges.join(", ")
            ));
        }
        if let Some(props) = self.effective_edge_props.get(kind) {
            validate_properties("edge", kind, props, properties)?;
        }
        Ok(())
    }
}

fn validate_properties(
    subject: &str,
    kind: &str,
    defs: &BTreeMap<String, PropertyDef>,
    values: &Map<String, Value>,
) -> Result<(), String> {
    for (prop_name, def) in defs {
        match values.get(prop_name) {
            Some(Value::Null) | None if def.required => {
                return Err(format!(
                    "{subject} of type {kind:?} is missing required property {prop_name:?}"
                ));
            }
            Some(Value::Null) | None => {}
            Some(val) => {
                if !def.value_type.matches(val) {
                    return Err(format!(
                        "{subject} of type {kind:?} property {prop_name:?} expects type {}",
                        def.value_type.as_str()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_metamodel_node(kind: &str, properties: &Map<String, Value>) -> Result<(), String> {
    let name = properties
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{kind} is missing string property \"name\""))?;
    if !valid_ontology_name(name) {
        return Err(format!("invalid {kind} name {name:?}"));
    }
    if kind == META_PROPERTY_DEF {
        let vt = properties
            .get("value_type")
            .and_then(Value::as_str)
            .ok_or_else(|| "property_def is missing string property \"value_type\"".to_owned())?;
        if PropertyType::parse(vt).is_none() {
            return Err(format!("unknown property value_type {vt:?}"));
        }
    }
    if kind == META_EDGE_TYPE
        && let Some(role) = properties.get("role").and_then(Value::as_str)
        && parse_edge_role(role).is_none()
    {
        return Err(format!("unknown edge role {role:?}"));
    }
    if kind == META_NODE_TYPE
        && let Some(imp) = properties.get("base_importance").and_then(Value::as_f64)
        && !(0.0..=1.0).contains(&imp)
    {
        return Err(format!(
            "node_type {name:?} base_importance must be between 0 and 1"
        ));
    }
    if kind == META_EDGE_TYPE
        && let Some(w) = properties.get("weight").and_then(Value::as_f64)
        && !(0.0..=1.0).contains(&w)
    {
        return Err(format!("edge_type {name:?} weight must be between 0 and 1"));
    }
    Ok(())
}

/// Valid identifier for ontology type/property names: lowercase letter followed
/// by lowercase letters, digits, underscores, or hyphens, up to `NAME_MAX`.
#[must_use]
pub fn valid_ontology_name(name: &str) -> bool {
    let mut chars = name.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    head_ok
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name.len() <= NAME_MAX
}

/// Compiled ontology: both the rich [`OntologySchema`] for node/edge/property
/// validation and the [`Vocabulary`] used by memory scoring and graph derivation.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledOntology {
    pub ontology_graph: Option<String>,
    pub ontology_revision: Option<i64>,
    pub schema: OntologySchema,
    pub vocab: Vocabulary,
}

impl CompiledOntology {
    /// Open schemaless ontology.
    #[must_use]
    pub fn schemaless() -> Self {
        Self {
            ontology_graph: None,
            ontology_revision: None,
            schema: OntologySchema::schemaless(),
            vocab: Vocabulary::default(),
        }
    }

    /// Fixed metamodel ontology for ontology graphs themselves.
    #[must_use]
    pub fn metamodel() -> Self {
        Self {
            ontology_graph: Some(METAMODEL_GRAPH.to_owned()),
            ontology_revision: Some(0),
            schema: OntologySchema::metamodel(),
            vocab: Vocabulary::default(),
        }
    }

    /// Wraps a legacy profile-compiled [`Vocabulary`] with a schemaless node/edge
    /// schema for backwards-compatible standalone `MemoryService::open` callers.
    #[must_use]
    pub fn from_vocab(vocab: Vocabulary) -> Self {
        Self {
            ontology_graph: None,
            ontology_revision: None,
            schema: OntologySchema::schemaless(),
            vocab,
        }
    }
}

/// Wire/exchange representation of an ontology for JSON import/export.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OntologyDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub node_types: Vec<NodeTypeSpec>,
    #[serde(default)]
    pub edge_types: Vec<EdgeTypeSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeTypeSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<PropertyDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_importance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeTypeSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub range: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<PropertyDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeless: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

impl OntologyDocument {
    /// Extracts a portable [`OntologyDocument`] from a compiled ontology schema.
    #[must_use]
    pub fn from_schema(name: Option<String>, schema: &OntologySchema) -> Self {
        let node_types = schema
            .node_types
            .values()
            .map(|nt| NodeTypeSpec {
                name: nt.name.clone(),
                description: nt.description.clone(),
                extends: nt.extends.clone(),
                properties: nt.properties.values().cloned().collect(),
                kind: nt.kind.clone(),
                base_importance: nt.base_importance,
                actor: nt.actor,
                dashed: nt.dashed,
                extract: nt.extract,
                fallback: nt.fallback,
            })
            .collect();
        let edge_types = schema
            .edge_types
            .values()
            .map(|et| EdgeTypeSpec {
                name: et.name.clone(),
                description: et.description.clone(),
                extends: et.extends.clone(),
                domain: et.domains.clone(),
                range: et.ranges.clone(),
                properties: et.properties.values().cloned().collect(),
                weight: et.weight,
                timeless: et.timeless,
                role: et.role.clone(),
            })
            .collect();
        Self {
            name,
            node_types,
            edge_types,
        }
    }
}

/// Compiles an ontology graph's `(nodes, edges)` snapshot into a [`CompiledOntology`]
/// using the default safety limits.
pub fn compile_ontology(
    nodes: &[Node],
    edges: &[Edge],
    ontology_graph: Option<&str>,
    ontology_revision: Option<i64>,
) -> Result<CompiledOntology, String> {
    compile_ontology_with_limits(
        nodes,
        edges,
        ontology_graph,
        ontology_revision,
        OntologyLimits::default(),
    )
}

/// Compiles an ontology graph's `(nodes, edges)` snapshot with explicit limits.
pub fn compile_ontology_with_limits(
    nodes: &[Node],
    edges: &[Edge],
    ontology_graph: Option<&str>,
    ontology_revision: Option<i64>,
    limits: OntologyLimits,
) -> Result<CompiledOntology, String> {
    let mut node_type_by_id: HashMap<&str, String> = HashMap::new();
    let mut edge_type_by_id: HashMap<&str, String> = HashMap::new();
    let mut prop_def_by_id: HashMap<&str, PropertyDef> = HashMap::new();

    let mut node_types: BTreeMap<String, NodeTypeDef> = BTreeMap::new();
    let mut edge_types: BTreeMap<String, EdgeTypeDef> = BTreeMap::new();

    for node in nodes {
        match node.kind.as_str() {
            META_NODE_TYPE => {
                validate_metamodel_node(META_NODE_TYPE, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "node_type missing name".to_owned())?;
                if node_types.contains_key(&name) {
                    return Err(format!("node_type {name:?} is defined twice"));
                }
                if node_types.len() >= limits.max_node_types {
                    return Err(format!(
                        "ontology exceeds max node types ({})",
                        limits.max_node_types
                    ));
                }
                let def = NodeTypeDef {
                    name: name.clone(),
                    description: prop_str(&node.properties, "description"),
                    extends: Vec::new(),
                    properties: BTreeMap::new(),
                    kind: prop_str(&node.properties, "kind"),
                    base_importance: prop_f64(&node.properties, "base_importance"),
                    actor: prop_bool(&node.properties, "actor"),
                    dashed: prop_bool(&node.properties, "dashed"),
                    extract: prop_bool(&node.properties, "extract"),
                    fallback: prop_bool(&node.properties, "fallback").unwrap_or(false),
                };
                node_type_by_id.insert(node.id.as_str(), name.clone());
                node_types.insert(name, def);
            }
            META_EDGE_TYPE => {
                validate_metamodel_node(META_EDGE_TYPE, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "edge_type missing name".to_owned())?;
                if edge_types.contains_key(&name) {
                    return Err(format!("edge_type {name:?} is defined twice"));
                }
                if edge_types.len() >= limits.max_edge_types {
                    return Err(format!(
                        "ontology exceeds max edge types ({})",
                        limits.max_edge_types
                    ));
                }
                let def = EdgeTypeDef {
                    name: name.clone(),
                    description: prop_str(&node.properties, "description"),
                    extends: Vec::new(),
                    domains: Vec::new(),
                    ranges: Vec::new(),
                    properties: BTreeMap::new(),
                    weight: prop_f64(&node.properties, "weight"),
                    timeless: prop_bool(&node.properties, "timeless"),
                    role: prop_str(&node.properties, "role"),
                };
                edge_type_by_id.insert(node.id.as_str(), name.clone());
                edge_types.insert(name, def);
            }
            META_PROPERTY_DEF => {
                validate_metamodel_node(META_PROPERTY_DEF, &node.properties)?;
                if prop_def_by_id.len() >= limits.max_properties {
                    return Err(format!(
                        "ontology exceeds max properties ({})",
                        limits.max_properties
                    ));
                }
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "property_def missing name".to_owned())?;
                let vt_str = prop_str(&node.properties, "value_type")
                    .ok_or_else(|| "property_def missing value_type".to_owned())?;
                let value_type = PropertyType::parse(&vt_str)
                    .ok_or_else(|| format!("unknown property value_type {vt_str:?}"))?;
                let def = PropertyDef {
                    name,
                    value_type,
                    required: prop_bool(&node.properties, "required").unwrap_or(false),
                    description: prop_str(&node.properties, "description"),
                };
                prop_def_by_id.insert(node.id.as_str(), def);
            }
            other => {
                return Err(format!(
                    "ontology graph contains non-metamodel node type {other:?}"
                ));
            }
        }
    }

    let mut attached_props = 0usize;
    for edge in edges {
        match edge.kind.as_str() {
            META_EXTENDS => {
                if edge.from == edge.to {
                    return Err("cycle detected in extends: type cannot extend itself".to_owned());
                }
                if let (Some(sub), Some(sup)) = (
                    node_type_by_id.get(edge.from.as_str()),
                    node_type_by_id.get(edge.to.as_str()),
                ) {
                    if let Some(def) = node_types.get_mut(sub)
                        && !def.extends.contains(sup)
                    {
                        def.extends.push(sup.clone());
                    }
                } else if let (Some(sub), Some(sup)) = (
                    edge_type_by_id.get(edge.from.as_str()),
                    edge_type_by_id.get(edge.to.as_str()),
                ) {
                    if let Some(def) = edge_types.get_mut(sub)
                        && !def.extends.contains(sup)
                    {
                        def.extends.push(sup.clone());
                    }
                } else {
                    return Err(format!(
                        "extends edge {} -> {} must connect two node_types or two edge_types",
                        edge.from, edge.to
                    ));
                }
            }
            META_HAS_PROPERTY => {
                let Some(prop_def) = prop_def_by_id.get(edge.to.as_str()) else {
                    return Err(format!(
                        "has-property edge target {} is not a property_def",
                        edge.to
                    ));
                };
                attached_props += 1;
                if attached_props > limits.max_properties {
                    return Err(format!(
                        "ontology exceeds max properties ({})",
                        limits.max_properties
                    ));
                }
                if let Some(nt_name) = node_type_by_id.get(edge.from.as_str()) {
                    let def = node_types
                        .get_mut(nt_name)
                        .ok_or_else(|| format!("missing node_type {nt_name}"))?;
                    if def.properties.contains_key(&prop_def.name) {
                        return Err(format!(
                            "node_type {nt_name:?} defines property {:?} twice",
                            prop_def.name
                        ));
                    }
                    def.properties
                        .insert(prop_def.name.clone(), prop_def.clone());
                } else if let Some(et_name) = edge_type_by_id.get(edge.from.as_str()) {
                    let def = edge_types
                        .get_mut(et_name)
                        .ok_or_else(|| format!("missing edge_type {et_name}"))?;
                    if def.properties.contains_key(&prop_def.name) {
                        return Err(format!(
                            "edge_type {et_name:?} defines property {:?} twice",
                            prop_def.name
                        ));
                    }
                    def.properties
                        .insert(prop_def.name.clone(), prop_def.clone());
                } else {
                    return Err(format!(
                        "has-property edge source {} is not a node_type or edge_type",
                        edge.from
                    ));
                }
            }
            META_DOMAIN => {
                let Some(et_name) = edge_type_by_id.get(edge.from.as_str()) else {
                    return Err(format!(
                        "domain edge source {} is not an edge_type",
                        edge.from
                    ));
                };
                let Some(nt_name) = node_type_by_id.get(edge.to.as_str()) else {
                    return Err(format!("domain edge target {} is not a node_type", edge.to));
                };
                if let Some(def) = edge_types.get_mut(et_name)
                    && !def.domains.contains(nt_name)
                {
                    def.domains.push(nt_name.clone());
                }
            }
            META_RANGE => {
                let Some(et_name) = edge_type_by_id.get(edge.from.as_str()) else {
                    return Err(format!(
                        "range edge source {} is not an edge_type",
                        edge.from
                    ));
                };
                let Some(nt_name) = node_type_by_id.get(edge.to.as_str()) else {
                    return Err(format!("range edge target {} is not a node_type", edge.to));
                };
                if let Some(def) = edge_types.get_mut(et_name)
                    && !def.ranges.contains(nt_name)
                {
                    def.ranges.push(nt_name.clone());
                }
            }
            other => {
                return Err(format!(
                    "ontology graph contains non-metamodel edge type {other:?}"
                ));
            }
        }
    }

    for def in node_types.values_mut() {
        def.extends.sort();
    }
    for def in edge_types.values_mut() {
        def.extends.sort();
        def.domains.sort();
        def.ranges.sort();
    }

    // Resolve inheritance DAGs, rejecting cycles and enforcing max inheritance depth.
    let node_parents: HashMap<String, Vec<String>> = node_types
        .iter()
        .map(|(k, v)| (k.clone(), v.extends.clone()))
        .collect();
    let (node_ancestors, node_topo) =
        resolve_hierarchy(&node_parents, limits.max_inheritance_depth, "node_type")?;

    let edge_parents: HashMap<String, Vec<String>> = edge_types
        .iter()
        .map(|(k, v)| (k.clone(), v.extends.clone()))
        .collect();
    let (edge_ancestors, edge_topo) =
        resolve_hierarchy(&edge_parents, limits.max_inheritance_depth, "edge_type")?;

    // Compute effective properties in topological order (parents before children).
    let mut effective_node_props: HashMap<String, BTreeMap<String, PropertyDef>> = HashMap::new();
    for name in &node_topo {
        let mut merged = BTreeMap::new();
        if let Some(def) = node_types.get(name) {
            for parent in &def.extends {
                if let Some(p_props) = effective_node_props.get(parent) {
                    merge_inherited_props(&mut merged, p_props, name)?;
                }
            }
            merge_own_props(&mut merged, &def.properties, name)?;
        }
        effective_node_props.insert(name.clone(), merged);
    }

    let mut effective_edge_props: HashMap<String, BTreeMap<String, PropertyDef>> = HashMap::new();
    let mut effective_domains: HashMap<String, Vec<String>> = HashMap::new();
    let mut effective_ranges: HashMap<String, Vec<String>> = HashMap::new();
    for name in &edge_topo {
        let mut merged = BTreeMap::new();
        let mut domains: BTreeSet<String> = BTreeSet::new();
        let mut ranges: BTreeSet<String> = BTreeSet::new();
        if let Some(def) = edge_types.get(name) {
            for parent in &def.extends {
                if let Some(p_props) = effective_edge_props.get(parent) {
                    merge_inherited_props(&mut merged, p_props, name)?;
                }
            }
            merge_own_props(&mut merged, &def.properties, name)?;

            if !def.domains.is_empty() {
                domains.extend(def.domains.iter().cloned());
            } else {
                for parent in &def.extends {
                    if let Some(p_dom) = effective_domains.get(parent) {
                        domains.extend(p_dom.iter().cloned());
                    }
                }
            }
            if !def.ranges.is_empty() {
                ranges.extend(def.ranges.iter().cloned());
            } else {
                for parent in &def.extends {
                    if let Some(p_rng) = effective_ranges.get(parent) {
                        ranges.extend(p_rng.iter().cloned());
                    }
                }
            }
        }
        effective_edge_props.insert(name.clone(), merged);
        effective_domains.insert(name.clone(), domains.into_iter().collect());
        effective_ranges.insert(name.clone(), ranges.into_iter().collect());
    }

    let vocab = build_vocabulary(&node_types, &edge_types)?;
    let schema = OntologySchema {
        schemaless: false,
        metamodel: false,
        node_types,
        edge_types,
        node_ancestors,
        edge_ancestors,
        effective_node_props,
        effective_edge_props,
        effective_domains,
        effective_ranges,
    };

    Ok(CompiledOntology {
        ontology_graph: ontology_graph.map(str::to_owned),
        ontology_revision,
        schema,
        vocab,
    })
}

fn merge_inherited_props(
    dst: &mut BTreeMap<String, PropertyDef>,
    parent_props: &BTreeMap<String, PropertyDef>,
    type_name: &str,
) -> Result<(), String> {
    for (k, v) in parent_props {
        if let Some(existing) = dst.get_mut(k) {
            if existing.value_type != v.value_type {
                return Err(format!(
                    "type {type_name:?} inherits conflicting types for property {k:?}"
                ));
            }
            existing.required |= v.required;
        } else {
            dst.insert(k.clone(), v.clone());
        }
    }
    Ok(())
}

fn merge_own_props(
    dst: &mut BTreeMap<String, PropertyDef>,
    own_props: &BTreeMap<String, PropertyDef>,
    type_name: &str,
) -> Result<(), String> {
    for (k, v) in own_props {
        if let Some(existing) = dst.get_mut(k) {
            if existing.value_type != v.value_type {
                return Err(format!(
                    "type {type_name:?} overrides property {k:?} with incompatible type {} (parent has {})",
                    v.value_type.as_str(),
                    existing.value_type.as_str()
                ));
            }
            existing.required |= v.required;
            if v.description.is_some() {
                existing.description.clone_from(&v.description);
            }
        } else {
            dst.insert(k.clone(), v.clone());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

type AncestorMap = HashMap<String, HashSet<String>>;

/// Validates acyclicity and max inheritance depth, returning `(ancestors, topo_order)`
/// where `topo_order` lists parents before children.
fn resolve_hierarchy(
    parents: &HashMap<String, Vec<String>>,
    max_depth: usize,
    label: &str,
) -> Result<(AncestorMap, Vec<String>), String> {
    let mut state: HashMap<String, VisitState> = HashMap::new();
    let mut depth: HashMap<String, usize> = HashMap::new();
    let mut ancestors: HashMap<String, HashSet<String>> = HashMap::new();
    let mut topo: Vec<String> = Vec::with_capacity(parents.len());

    let mut keys: Vec<String> = parents.keys().cloned().collect();
    keys.sort();

    for key in keys {
        if state.contains_key(&key) {
            continue;
        }
        dfs_hierarchy(
            &key,
            parents,
            max_depth,
            label,
            &mut state,
            &mut depth,
            &mut ancestors,
            &mut topo,
        )?;
    }
    Ok((ancestors, topo))
}

#[allow(clippy::too_many_arguments)]
fn dfs_hierarchy(
    node: &str,
    parents: &HashMap<String, Vec<String>>,
    max_depth: usize,
    label: &str,
    state: &mut HashMap<String, VisitState>,
    depth: &mut HashMap<String, usize>,
    ancestors: &mut HashMap<String, HashSet<String>>,
    topo: &mut Vec<String>,
) -> Result<usize, String> {
    state.insert(node.to_owned(), VisitState::Visiting);
    let mut my_depth = 0usize;
    let mut my_anc = HashSet::new();

    if let Some(ps) = parents.get(node) {
        for p in ps {
            if !parents.contains_key(p) {
                return Err(format!("{label} {node:?} extends unknown {label} {p:?}"));
            }
            match state.get(p) {
                Some(VisitState::Visiting) => {
                    return Err(format!(
                        "cycle detected in {label} extends: {node:?} -> {p:?}"
                    ));
                }
                Some(VisitState::Visited) => {
                    let pd = depth.get(p).copied().unwrap_or(0);
                    my_depth = my_depth.max(pd + 1);
                }
                None => {
                    let pd =
                        dfs_hierarchy(p, parents, max_depth, label, state, depth, ancestors, topo)?;
                    my_depth = my_depth.max(pd + 1);
                }
            }
            my_anc.insert(p.clone());
            if let Some(p_anc) = ancestors.get(p) {
                my_anc.extend(p_anc.iter().cloned());
            }
        }
    }

    if my_depth > max_depth {
        return Err(format!(
            "{label} {node:?} inheritance depth {my_depth} exceeds max ({max_depth})"
        ));
    }

    state.insert(node.to_owned(), VisitState::Visited);
    depth.insert(node.to_owned(), my_depth);
    ancestors.insert(node.to_owned(), my_anc);
    topo.push(node.to_owned());
    Ok(my_depth)
}

fn build_vocabulary(
    node_types: &BTreeMap<String, NodeTypeDef>,
    edge_types: &BTreeMap<String, EdgeTypeDef>,
) -> Result<Vocabulary, String> {
    let mut categories = Vec::new();
    let mut fallback = String::new();
    let mut entities = Vec::new();

    for nt in node_types.values() {
        match nt.kind.as_deref() {
            Some("category") => {
                if valid_name(&nt.name, NAME_MAX) {
                    if nt.fallback {
                        fallback = nt.name.clone();
                    }
                    categories.push(CategoryDef {
                        name: nt.name.clone(),
                        base_importance: nt.base_importance.unwrap_or(0.4),
                    });
                }
            }
            Some("entity") => {
                entities.push(EntityDef {
                    prefix: nt.name.clone(),
                    actor: nt.actor.unwrap_or(false),
                    dashed: nt.dashed.unwrap_or(false),
                });
            }
            _ => {}
        }
    }

    if fallback.is_empty() && !categories.is_empty() {
        fallback = categories
            .iter()
            .find(|c| c.name == "fact")
            .unwrap_or(&categories[0])
            .name
            .clone();
    }

    let mut edges = Vec::new();
    for et in edge_types.values() {
        if !valid_name(&et.name, NAME_MAX) {
            continue;
        }
        let role = et
            .role
            .as_deref()
            .and_then(parse_edge_role)
            .unwrap_or(EdgeRole::Label);
        if role != EdgeRole::Label && et.name == SUPERSEDES {
            continue;
        }
        if et.name == RELATION && !matches!(role, EdgeRole::Link | EdgeRole::Label) {
            return Err(format!("edge {RELATION} must have role link or label"));
        }
        edges.push(EdgeDef {
            name: et.name.clone(),
            weight: et.weight.unwrap_or(0.5),
            timeless: et.timeless.unwrap_or(false),
            role,
        });
    }

    Vocabulary::new(categories, &fallback, entities, edges)
}

#[must_use]
pub fn parse_edge_role(raw: &str) -> Option<EdgeRole> {
    match raw {
        "mention" => Some(EdgeRole::Mention),
        "thread" => Some(EdgeRole::Thread),
        "contradiction" => Some(EdgeRole::Contradiction),
        "link" => Some(EdgeRole::Link),
        "label" => Some(EdgeRole::Label),
        _ => None,
    }
}

#[must_use]
pub const fn edge_role_str(role: EdgeRole) -> &'static str {
    match role {
        EdgeRole::Mention => "mention",
        EdgeRole::Thread => "thread",
        EdgeRole::Contradiction => "contradiction",
        EdgeRole::Link => "link",
        EdgeRole::Label => "label",
    }
}

fn prop_str(props: &Map<String, Value>, key: &str) -> Option<String> {
    props.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn prop_f64(props: &Map<String, Value>, key: &str) -> Option<f64> {
    props.get(key).and_then(Value::as_f64)
}

fn prop_bool(props: &Map<String, Value>, key: &str) -> Option<bool> {
    props.get(key).and_then(Value::as_bool)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn meta_node(id: &str, kind: &str, props: Value) -> Node {
        let properties = props.as_object().cloned().unwrap_or_default();
        Node {
            id: id.to_owned(),
            kind: kind.to_owned(),
            properties,
            ..Node::default()
        }
    }

    fn meta_edge(id: &str, kind: &str, from: &str, to: &str) -> Edge {
        Edge {
            id: id.to_owned(),
            kind: kind.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            ..Edge::default()
        }
    }

    #[test]
    fn compiles_extends_properties_and_domain_range() {
        let nodes = vec![
            meta_node(
                "n_person",
                META_NODE_TYPE,
                json!({"name": "person", "kind": "entity", "actor": true}),
            ),
            meta_node(
                "n_emp",
                META_NODE_TYPE,
                json!({"name": "employee", "kind": "entity", "actor": true}),
            ),
            meta_node(
                "n_comp",
                META_NODE_TYPE,
                json!({"name": "company", "kind": "entity"}),
            ),
            meta_node(
                "e_works",
                META_EDGE_TYPE,
                json!({"name": "works_at", "weight": 0.7, "role": "label"}),
            ),
            meta_node(
                "p_name",
                META_PROPERTY_DEF,
                json!({"name": "name", "value_type": "string", "required": true}),
            ),
            meta_node(
                "p_age",
                META_PROPERTY_DEF,
                json!({"name": "age", "value_type": "integer"}),
            ),
            meta_node(
                "p_since",
                META_PROPERTY_DEF,
                json!({"name": "since", "value_type": "timestamp"}),
            ),
        ];
        let edges = vec![
            meta_edge("e1", META_EXTENDS, "n_emp", "n_person"),
            meta_edge("e2", META_HAS_PROPERTY, "n_person", "p_name"),
            meta_edge("e3", META_HAS_PROPERTY, "n_emp", "p_age"),
            meta_edge("e4", META_DOMAIN, "e_works", "n_person"),
            meta_edge("e5", META_RANGE, "e_works", "n_comp"),
            meta_edge("e6", META_HAS_PROPERTY, "e_works", "p_since"),
        ];

        let compiled = compile_ontology(&nodes, &edges, Some("onto"), Some(3))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(compiled.ontology_graph.as_deref(), Some("onto"));
        assert_eq!(compiled.ontology_revision, Some(3));
        assert!(compiled.schema.is_node_subtype("employee", "person"));
        assert!(!compiled.schema.is_node_subtype("person", "employee"));
        assert!(compiled.vocab.is_actor("person"));
        assert!(compiled.vocab.is_actor("employee"));

        // Valid employee node (inherits required `name` from `person`)
        let ok_emp = json!({"name": "Ada", "age": 36})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(compiled.schema.validate_node("employee", &ok_emp).is_ok());

        // Missing inherited required property `name`
        let missing_name = json!({"age": 36}).as_object().cloned().unwrap_or_default();
        assert!(
            compiled
                .schema
                .validate_node("employee", &missing_name)
                .is_err()
        );

        // Wrong property type
        let bad_age = json!({"name": "Ada", "age": "thirty"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(compiled.schema.validate_node("employee", &bad_age).is_err());

        // Unknown node type
        assert!(compiled.schema.validate_node("alien", &Map::new()).is_err());

        // Domain/range with subtype: employee -> company is valid for works_at(person -> company)
        let ok_edge = json!({"since": "2024-01-01T00:00:00Z"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(
            compiled
                .schema
                .validate_edge("works_at", "employee", "company", &ok_edge)
                .is_ok()
        );

        // Reversed direction rejected
        assert!(
            compiled
                .schema
                .validate_edge("works_at", "company", "employee", &ok_edge)
                .is_err()
        );

        // Bad timestamp property rejected
        let bad_edge = json!({"since": "not-a-timestamp"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(
            compiled
                .schema
                .validate_edge("works_at", "employee", "company", &bad_edge)
                .is_err()
        );
    }

    #[test]
    fn rejects_extends_cycles() {
        let nodes = vec![
            meta_node("a", META_NODE_TYPE, json!({"name": "a"})),
            meta_node("b", META_NODE_TYPE, json!({"name": "b"})),
            meta_node("c", META_NODE_TYPE, json!({"name": "c"})),
        ];
        let edges = vec![
            meta_edge("e1", META_EXTENDS, "a", "b"),
            meta_edge("e2", META_EXTENDS, "b", "c"),
            meta_edge("e3", META_EXTENDS, "c", "a"),
        ];
        let Err(err) = compile_ontology(&nodes, &edges, None, None) else {
            panic!("expected cycle error");
        };
        assert!(err.contains("cycle"), "{err}");
    }

    #[test]
    fn enforces_type_property_and_depth_caps() {
        let limits = OntologyLimits {
            max_node_types: 2,
            max_edge_types: 2,
            max_properties: 2,
            max_inheritance_depth: 1,
        };

        // Depth cap: a -> b -> c has depth 2 > 1
        let nodes = vec![
            meta_node("a", META_NODE_TYPE, json!({"name": "a"})),
            meta_node("b", META_NODE_TYPE, json!({"name": "b"})),
            meta_node("c", META_NODE_TYPE, json!({"name": "c"})),
        ];
        let edges = vec![
            meta_edge("e1", META_EXTENDS, "a", "b"),
            meta_edge("e2", META_EXTENDS, "b", "c"),
        ];
        let Err(err) = compile_ontology_with_limits(
            &nodes,
            &edges,
            None,
            None,
            OntologyLimits {
                max_node_types: 10,
                ..limits
            },
        ) else {
            panic!("expected depth cap error");
        };
        assert!(err.contains("inheritance depth"), "{err}");

        // Node type cap: 3 > 2
        let Err(err) = compile_ontology_with_limits(&nodes, &[], None, None, limits) else {
            panic!("expected node type cap error");
        };
        assert!(err.contains("max node types"), "{err}");

        // Property cap: 3 > 2
        let pnodes = vec![
            meta_node(
                "p1",
                META_PROPERTY_DEF,
                json!({"name": "p1", "value_type": "string"}),
            ),
            meta_node(
                "p2",
                META_PROPERTY_DEF,
                json!({"name": "p2", "value_type": "string"}),
            ),
            meta_node(
                "p3",
                META_PROPERTY_DEF,
                json!({"name": "p3", "value_type": "string"}),
            ),
        ];
        let Err(err) = compile_ontology_with_limits(&pnodes, &[], None, None, limits) else {
            panic!("expected property cap error");
        };
        assert!(err.contains("max properties"), "{err}");
    }

    #[test]
    fn schemaless_accepts_arbitrary_valid_types() {
        let s = OntologySchema::schemaless();
        assert!(s.validate_node("anything", &Map::new()).is_ok());
        assert!(
            s.validate_edge("any_link", "foo", "bar", &Map::new())
                .is_ok()
        );
        assert!(s.validate_node("Bad Name", &Map::new()).is_err());
    }
}
