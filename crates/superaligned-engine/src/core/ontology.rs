use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::graph::types::{Edge, Node, RELATION, SUPERSEDES};
use crate::core::temporal::parse_instant;
use crate::core::vocab::{
    CategoryDef, DEFAULT_BASE_IMPORTANCE, EdgeDef, EdgeRole, EntityDef, NAME_MAX, Vocabulary,
    valid_name,
};

#[path = "ontology_mechanism.rs"]
mod mechanism;
pub use mechanism::*;

pub const METAMODEL_GRAPH: &str = "__metamodel__";

pub const META_NODE_TYPE: &str = "node_type";
pub const META_EDGE_TYPE: &str = "edge_type";
pub const META_PROPERTY_DEF: &str = "property_def";

pub const META_EXTENDS: &str = "extends";
pub const META_HAS_PROPERTY: &str = "has-property";
pub const META_DOMAIN: &str = "domain";
pub const META_RANGE: &str = "range";

pub const MAX_NODE_TYPES: usize = 256;
pub const MAX_EDGE_TYPES: usize = 256;
pub const MAX_PROPERTIES: usize = 1024;
pub const MAX_INHERITANCE_DEPTH: usize = 16;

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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OntologyRef {
    pub graph: String,
    pub revision: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GraphOntology {
    #[default]
    Unset,
    None,
    Metamodel,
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CreateGraphOntology {
    #[default]
    Default,
    None,
    Ref {
        graph: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<i64>,
    },
    Metamodel,
}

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyDef {
    pub name: String,
    pub value_type: PropertyType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub const NODE_ROLE_COMPOSITE: &str = "composite";
pub const NODE_ROLE_COMPOSITE_ITEM: &str = "composite_item";
pub const EDGE_ROLE_ENTRY: &str = "entry";
pub const EDGE_ROLE_SEQUENCE: &str = "sequence";
pub const EDGE_ROLE_GUARD: &str = "guard";
pub const EDGE_ROLE_DEPENDENCY: &str = "dependency";
pub const EDGE_ROLE_RECOVERY: &str = "recovery";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompositeSchema {
    pub root_types: Vec<String>,
    pub item_types: Vec<String>,
    pub entry_edges: Vec<String>,
    pub sequence_edges: Vec<String>,
    pub guard_edges: Vec<String>,
    pub dependency_edges: Vec<String>,
    pub recovery_edges: Vec<String>,
    pub extractable_root_types: Vec<String>,
}

impl CompositeSchema {
    #[must_use]
    pub fn is_root_type(&self, kind: &str) -> bool {
        self.root_types.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_item_type(&self, kind: &str) -> bool {
        self.item_types.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_entry_edge(&self, kind: &str) -> bool {
        self.entry_edges.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_sequence_edge(&self, kind: &str) -> bool {
        self.sequence_edges.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_guard_edge(&self, kind: &str) -> bool {
        self.guard_edges.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_dependency_edge(&self, kind: &str) -> bool {
        self.dependency_edges.iter().any(|k| k == kind)
    }

    #[must_use]
    pub fn is_recovery_edge(&self, kind: &str) -> bool {
        self.recovery_edges.iter().any(|k| k == kind)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeTypeDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, PropertyDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_importance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upsert_by: Vec<String>,
    #[serde(default)]
    pub fallback: bool,
}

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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OntologySchema {
    schemaless: bool,
    metamodel: bool,
    node_types: BTreeMap<String, NodeTypeDef>,
    edge_types: BTreeMap<String, EdgeTypeDef>,
    node_ancestors: HashMap<String, HashSet<String>>,
    effective_node_props: HashMap<String, BTreeMap<String, PropertyDef>>,
    effective_edge_props: HashMap<String, BTreeMap<String, PropertyDef>>,
    effective_domains: HashMap<String, Vec<String>>,
    effective_ranges: HashMap<String, Vec<String>>,
    declared_channels: Vec<ChannelSpec>,
    declared_rules: Vec<ReactiveRuleSpec>,
    declared_lifecycle_rules: Vec<LifecycleRuleSpec>,
    declared_signals: Vec<SignalSpec>,
    channels: Vec<ChannelSpec>,
    rules: Vec<ReactiveRuleSpec>,
    lifecycle_rules: Vec<LifecycleRuleSpec>,
    signals: Vec<SignalSpec>,
}

impl OntologySchema {
    #[must_use]
    pub fn schemaless() -> Self {
        Self {
            schemaless: true,
            ..Self::default()
        }
    }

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
                    prop("role", PropertyType::String, false),
                    prop("base_importance", PropertyType::Number, false),
                    prop("actor", PropertyType::Boolean, false),
                    prop("dashed", PropertyType::Boolean, false),
                    prop("extract", PropertyType::Boolean, false),
                    prop("extract_guidance", PropertyType::String, false),
                    prop("upsert_by", PropertyType::Array, false),
                    prop("fallback", PropertyType::Boolean, false),
                ]),
                kind: None,
                role: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                extract_guidance: None,
                upsert_by: Vec::new(),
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
                role: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                extract_guidance: None,
                upsert_by: Vec::new(),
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
                role: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                extract_guidance: None,
                upsert_by: Vec::new(),
                fallback: false,
            },
        );
        for (meta_name, desc) in [
            (META_CHANNEL, "Declares a recall channel specification"),
            (META_RULE, "Declares a reactive graph maintenance rule"),
            (
                META_LIFECYCLE_RULE,
                "Declares a consolidation lifecycle rule",
            ),
            (META_SIGNAL, "Declares an atomic event folding signal"),
        ] {
            node_types.insert(
                meta_name.to_owned(),
                NodeTypeDef {
                    name: meta_name.to_owned(),
                    description: Some(desc.to_owned()),
                    extends: Vec::new(),
                    properties: BTreeMap::from([
                        prop("name", PropertyType::String, true),
                        prop("spec", PropertyType::Object, true),
                        prop("ord", PropertyType::Integer, false),
                    ]),
                    kind: None,
                    role: None,
                    base_importance: None,
                    actor: None,
                    dashed: None,
                    extract: None,
                    extract_guidance: None,
                    upsert_by: Vec::new(),
                    fallback: false,
                },
            );
        }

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
            effective_node_props,
            effective_edge_props,
            effective_domains,
            effective_ranges,
            declared_channels: Vec::new(),
            declared_rules: Vec::new(),
            declared_lifecycle_rules: Vec::new(),
            declared_signals: Vec::new(),
            channels: Vec::new(),
            rules: Vec::new(),
            lifecycle_rules: Vec::new(),
            signals: Vec::new(),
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
    pub fn enforces_types(&self) -> bool {
        !self.schemaless && !self.metamodel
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
    pub fn channels(&self) -> &[ChannelSpec] {
        &self.channels
    }

    #[must_use]
    pub fn rules(&self) -> &[ReactiveRuleSpec] {
        &self.rules
    }

    #[must_use]
    pub fn lifecycle_rules(&self) -> &[LifecycleRuleSpec] {
        &self.lifecycle_rules
    }

    #[must_use]
    pub fn signals(&self) -> &[SignalSpec] {
        &self.signals
    }

    #[must_use]
    pub fn effective_node_props(&self, kind: &str) -> Option<&BTreeMap<String, PropertyDef>> {
        self.effective_node_props.get(kind)
    }

    #[must_use]
    pub fn composite_spec(&self) -> Option<CompositeSchema> {
        if self.schemaless || self.metamodel {
            return None;
        }
        let mut root_types = Vec::new();
        let mut extractable_root_types = Vec::new();
        let mut item_types = Vec::new();
        for nt in self.node_types.values() {
            match nt.role.as_deref() {
                Some(NODE_ROLE_COMPOSITE) => {
                    root_types.push(nt.name.clone());
                    if nt.extract != Some(false) {
                        extractable_root_types.push(nt.name.clone());
                    }
                }
                Some(NODE_ROLE_COMPOSITE_ITEM) => {
                    item_types.push(nt.name.clone());
                }
                _ => {}
            }
        }
        if root_types.is_empty() {
            return None;
        }
        let mut entry_edges = Vec::new();
        let mut sequence_edges = Vec::new();
        let mut guard_edges = Vec::new();
        let mut dependency_edges = Vec::new();
        let mut recovery_edges = Vec::new();
        for et in self.edge_types.values() {
            match et.role.as_deref() {
                Some(EDGE_ROLE_ENTRY) => entry_edges.push(et.name.clone()),
                Some(EDGE_ROLE_SEQUENCE) => sequence_edges.push(et.name.clone()),
                Some(EDGE_ROLE_GUARD) => guard_edges.push(et.name.clone()),
                Some(EDGE_ROLE_DEPENDENCY) => dependency_edges.push(et.name.clone()),
                Some(EDGE_ROLE_RECOVERY) => recovery_edges.push(et.name.clone()),
                _ => {}
            }
        }
        Some(CompositeSchema {
            root_types,
            item_types,
            entry_edges,
            sequence_edges,
            guard_edges,
            dependency_edges,
            recovery_edges,
            extractable_root_types,
        })
    }

    #[must_use]
    pub fn is_node_subtype(&self, sub: &str, sup: &str) -> bool {
        sub == sup
            || self
                .node_ancestors
                .get(sub)
                .is_some_and(|set| set.contains(sup))
    }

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
    let name_ok = if kind == META_SIGNAL {
        valid_signal_kind(name)
    } else {
        valid_ontology_name(name)
    };
    if !name_ok {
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
    if kind == META_NODE_TYPE
        && let Some(role) = properties.get("role").and_then(Value::as_str)
        && !is_valid_node_role(role)
    {
        return Err(format!("unknown node role {role:?}"));
    }
    if kind == META_NODE_TYPE
        && let Some(upsert) = properties.get("upsert_by")
    {
        let arr = upsert
            .as_array()
            .ok_or_else(|| format!("node_type {name:?} upsert_by must be an array of strings"))?;
        for item in arr {
            if item.as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(format!(
                    "node_type {name:?} upsert_by elements must be non-empty strings"
                ));
            }
        }
    }
    if kind == META_EDGE_TYPE
        && let Some(role) = properties.get("role").and_then(Value::as_str)
        && !is_valid_edge_role(role)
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
    if matches!(
        kind,
        META_CHANNEL | META_RULE | META_LIFECYCLE_RULE | META_SIGNAL
    ) && !properties.get("spec").is_some_and(Value::is_object)
    {
        return Err(format!(
            "{kind} {name:?} is missing object property \"spec\""
        ));
    }
    Ok(())
}

#[must_use]
pub fn valid_ontology_name(name: &str) -> bool {
    let mut chars = name.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    head_ok
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name.len() <= NAME_MAX
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledOntology {
    pub ontology_graph: Option<String>,
    pub ontology_revision: Option<i64>,
    pub schema: OntologySchema,
    pub vocab: Vocabulary,
}

impl CompiledOntology {
    #[must_use]
    pub fn schemaless() -> Self {
        Self {
            ontology_graph: None,
            ontology_revision: None,
            schema: OntologySchema::schemaless(),
            vocab: Vocabulary::default(),
        }
    }

    #[must_use]
    pub fn metamodel() -> Self {
        Self {
            ontology_graph: Some(METAMODEL_GRAPH.to_owned()),
            ontology_revision: Some(0),
            schema: OntologySchema::metamodel(),
            vocab: Vocabulary::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OntologyDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub node_types: Vec<NodeTypeSpec>,
    #[serde(default)]
    pub edge_types: Vec<EdgeTypeSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<ChannelSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<ReactiveRuleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_rules: Vec<LifecycleRuleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalSpec>,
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
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_importance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upsert_by: Vec<String>,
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

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a &bool predicate signature"
)]
fn is_false(b: &bool) -> bool {
    !*b
}

impl OntologyDocument {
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
                role: nt.role.clone(),
                base_importance: nt.base_importance,
                actor: nt.actor,
                dashed: nt.dashed,
                extract: nt.extract,
                extract_guidance: nt.extract_guidance.clone(),
                upsert_by: nt.upsert_by.clone(),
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
            channels: schema.declared_channels.clone(),
            rules: schema.declared_rules.clone(),
            lifecycle_rules: schema.declared_lifecycle_rules.clone(),
            signals: schema.declared_signals.clone(),
        }
    }
}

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
    let mut raw_channels: Vec<(i64, String, ChannelSpec)> = Vec::new();
    let mut raw_rules: Vec<(i64, String, ReactiveRuleSpec)> = Vec::new();
    let mut raw_lifecycle_rules: Vec<(i64, String, LifecycleRuleSpec)> = Vec::new();
    let mut raw_signals: Vec<(i64, String, SignalSpec)> = Vec::new();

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
                    role: prop_str(&node.properties, "role"),
                    base_importance: prop_f64(&node.properties, "base_importance"),
                    actor: prop_bool(&node.properties, "actor"),
                    dashed: prop_bool(&node.properties, "dashed"),
                    extract: prop_bool(&node.properties, "extract"),
                    extract_guidance: prop_str(&node.properties, "extract_guidance"),
                    upsert_by: prop_string_vec(&node.properties, "upsert_by"),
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
            META_CHANNEL => {
                validate_metamodel_node(META_CHANNEL, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "channel_spec missing name".to_owned())?;
                let ord = prop_i64(&node.properties, "ord").unwrap_or(i64::MAX);
                let spec_val = node
                    .properties
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| format!("channel_spec {name:?} missing spec"))?;
                let spec: ChannelSpec = serde_json::from_value(spec_val)
                    .map_err(|e| format!("invalid channel_spec {name:?}: {e}"))?;
                raw_channels.push((ord, name, spec));
            }
            META_RULE => {
                validate_metamodel_node(META_RULE, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "reactive_rule missing name".to_owned())?;
                let ord = prop_i64(&node.properties, "ord").unwrap_or(i64::MAX);
                let spec_val = node
                    .properties
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| format!("reactive_rule {name:?} missing spec"))?;
                let spec: ReactiveRuleSpec = serde_json::from_value(spec_val)
                    .map_err(|e| format!("invalid reactive_rule {name:?}: {e}"))?;
                raw_rules.push((ord, name, spec));
            }
            META_LIFECYCLE_RULE => {
                validate_metamodel_node(META_LIFECYCLE_RULE, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "lifecycle_rule missing name".to_owned())?;
                let ord = prop_i64(&node.properties, "ord").unwrap_or(i64::MAX);
                let spec_val = node
                    .properties
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| format!("lifecycle_rule {name:?} missing spec"))?;
                let spec: LifecycleRuleSpec = serde_json::from_value(spec_val)
                    .map_err(|e| format!("invalid lifecycle_rule {name:?}: {e}"))?;
                raw_lifecycle_rules.push((ord, name, spec));
            }
            META_SIGNAL => {
                validate_metamodel_node(META_SIGNAL, &node.properties)?;
                let name = prop_str(&node.properties, "name")
                    .ok_or_else(|| "signal_spec missing name".to_owned())?;
                let ord = prop_i64(&node.properties, "ord").unwrap_or(i64::MAX);
                let spec_val = node
                    .properties
                    .get("spec")
                    .cloned()
                    .ok_or_else(|| format!("signal_spec {name:?} missing spec"))?;
                let spec: SignalSpec = serde_json::from_value(spec_val)
                    .map_err(|e| format!("invalid signal_spec {name:?}: {e}"))?;
                raw_signals.push((ord, name, spec));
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
    let (_, edge_topo) =
        resolve_hierarchy(&edge_parents, limits.max_inheritance_depth, "edge_type")?;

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

    raw_channels.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    raw_rules.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    raw_lifecycle_rules.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    raw_signals.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let declared_channels: Vec<ChannelSpec> = raw_channels.into_iter().map(|(_, _, s)| s).collect();
    let declared_rules: Vec<ReactiveRuleSpec> = raw_rules.into_iter().map(|(_, _, s)| s).collect();
    let declared_lifecycle_rules: Vec<LifecycleRuleSpec> =
        raw_lifecycle_rules.into_iter().map(|(_, _, s)| s).collect();
    let declared_signals: Vec<SignalSpec> = raw_signals.into_iter().map(|(_, _, s)| s).collect();

    validate_mechanisms(
        &node_types,
        &edge_types,
        &declared_channels,
        &declared_rules,
        &declared_lifecycle_rules,
        &declared_signals,
    )?;

    let vocab = build_vocabulary(&node_types, &edge_types)?;
    let mut schema = OntologySchema {
        schemaless: false,
        metamodel: false,
        node_types,
        edge_types,
        node_ancestors,
        effective_node_props,
        effective_edge_props,
        effective_domains,
        effective_ranges,
        declared_channels,
        declared_rules,
        declared_lifecycle_rules,
        declared_signals,
        channels: Vec::new(),
        rules: Vec::new(),
        lifecycle_rules: Vec::new(),
        signals: Vec::new(),
    };

    let composite = schema.composite_spec();
    schema.channels = if !schema.declared_channels.is_empty() {
        schema.declared_channels.clone()
    } else if let Some(ref comp) = composite {
        vec![synthesize_composite_channel(comp)]
    } else {
        Vec::new()
    };
    schema.rules = if !schema.declared_rules.is_empty() {
        schema.declared_rules.clone()
    } else if let Some(ref comp) = composite {
        synthesize_composite_rules(comp)
    } else {
        Vec::new()
    };
    schema.lifecycle_rules = if !schema.declared_lifecycle_rules.is_empty() {
        schema.declared_lifecycle_rules.clone()
    } else if let Some(ref comp) = composite {
        synthesize_composite_lifecycle_rules(comp)
    } else {
        Vec::new()
    };
    schema.signals = if !schema.declared_signals.is_empty() {
        schema.declared_signals.clone()
    } else if let Some(ref comp) = composite {
        synthesize_composite_signals(comp)
    } else {
        Vec::new()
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

#[expect(
    clippy::too_many_arguments,
    reason = "recursive DFS passes hierarchy inputs alongside four mutable traversal accumulators"
)]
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
    let mut node_ancestors = HashSet::new();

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
            node_ancestors.insert(p.clone());
            if let Some(parent_ancestors) = ancestors.get(p) {
                node_ancestors.extend(parent_ancestors.iter().cloned());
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
    ancestors.insert(node.to_owned(), node_ancestors);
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
    let mut fallback_entity: Option<String> = None;

    for nt in node_types.values() {
        match nt.kind.as_deref() {
            Some("category") => {
                if valid_name(&nt.name, NAME_MAX) {
                    if nt.fallback {
                        fallback = nt.name.clone();
                    }
                    categories.push(CategoryDef {
                        name: nt.name.clone(),
                        base_importance: nt.base_importance.unwrap_or(DEFAULT_BASE_IMPORTANCE),
                    });
                }
            }
            Some("entity") => {
                if nt.fallback {
                    if let Some(prev) = &fallback_entity {
                        return Err(format!(
                            "ontology declares multiple fallback entity types: {prev:?} and {:?}",
                            nt.name
                        ));
                    }
                    fallback_entity = Some(nt.name.clone());
                }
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

    let mut vocab = Vocabulary::new(categories, &fallback, entities, edges)?;
    if let Some(fe) = fallback_entity {
        vocab = vocab.with_fallback_entity(fe)?;
    }
    Ok(vocab)
}

#[must_use]
pub fn is_valid_node_role(raw: &str) -> bool {
    matches!(raw, NODE_ROLE_COMPOSITE | NODE_ROLE_COMPOSITE_ITEM)
}

#[must_use]
pub fn is_valid_edge_role(raw: &str) -> bool {
    parse_edge_role(raw).is_some()
        || matches!(
            raw,
            EDGE_ROLE_ENTRY
                | EDGE_ROLE_SEQUENCE
                | EDGE_ROLE_GUARD
                | EDGE_ROLE_DEPENDENCY
                | EDGE_ROLE_RECOVERY
        )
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

fn prop_str(props: &Map<String, Value>, key: &str) -> Option<String> {
    props.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn prop_f64(props: &Map<String, Value>, key: &str) -> Option<f64> {
    props.get(key).and_then(Value::as_f64)
}

fn prop_bool(props: &Map<String, Value>, key: &str) -> Option<bool> {
    props.get(key).and_then(Value::as_bool)
}

fn prop_i64(props: &Map<String, Value>, key: &str) -> Option<i64> {
    props.get(key).and_then(Value::as_i64)
}

fn prop_string_vec(props: &Map<String, Value>, key: &str) -> Vec<String> {
    props
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
#[path = "ontology_tests.rs"]
mod tests;
