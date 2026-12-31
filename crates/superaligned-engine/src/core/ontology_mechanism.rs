use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{CompositeSchema, EdgeTypeDef, NodeTypeDef, is_false, valid_ontology_name};
use crate::core::vocab::NAME_MAX;

pub const META_CHANNEL: &str = "channel_spec";
pub const META_RULE: &str = "reactive_rule";
pub const META_LIFECYCLE_RULE: &str = "lifecycle_rule";
pub const META_SIGNAL: &str = "signal_spec";

pub const MAX_CHANNELS: usize = 16;
pub const MAX_RULES: usize = 32;
pub const MAX_LIFECYCLE_RULES: usize = 32;
pub const MAX_SIGNALS: usize = 64;
pub const MAX_RULE_DEPTH: usize = 4;
pub const MAX_RULE_THROUGH_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropMatch {
    pub prop: String,
    pub equals: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelMode {
    SubgraphChain,
    SubgraphBag,
    Pinned,
    Alerts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelEdgeGroup {
    #[serde(default)]
    pub edges: Vec<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dedup_root: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub include_closed: bool,
}

fn default_match_fields() -> Vec<String> {
    vec!["name".to_owned(), "intent".to_owned()]
}

fn default_scope_fields() -> Vec<String> {
    vec!["workspace".to_owned()]
}

fn default_channel_max_items() -> usize {
    2
}

fn default_channel_max_share() -> f64 {
    0.50
}

fn default_channel_small_budget_floor_tokens() -> usize {
    500
}

fn default_rule_max_depth() -> usize {
    1
}

fn default_inc_delta() -> i64 {
    1
}

fn default_ewma_default() -> f64 {
    0.5
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelSpec {
    pub name: String,
    pub mode: ChannelMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub root_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_types: Vec<String>,
    #[serde(default = "default_match_fields")]
    pub match_fields: Vec<String>,
    #[serde(default = "default_scope_fields")]
    pub scope_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_edges: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequence_edges: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_groups: Vec<ChannelEdgeGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost_prop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub penalty_when: Option<PropMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_when: Option<PropMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_prop: Option<String>,
    #[serde(default = "default_channel_max_items")]
    pub max_items: usize,
    #[serde(default = "default_channel_max_share")]
    pub max_share: f64,
    #[serde(default = "default_channel_small_budget_floor_tokens")]
    pub small_budget_floor_tokens: usize,
    #[serde(default)]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_status_prop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_badge_prop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_title_prop: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_body_prop: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_subfields: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationTrigger {
    NodeClosed,
    NodeRetracted,
    NodeSuperseded,
    EdgeAdded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReactiveRuleSpec {
    pub name: String,
    #[serde(default)]
    pub on: Vec<MutationTrigger>,
    #[serde(default)]
    pub walk_incoming: Vec<String>,
    #[serde(default = "default_rule_max_depth")]
    pub max_depth: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub through: Vec<String>,
    #[serde(default)]
    pub target_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_when: Option<PropMatch>,
    #[serde(default)]
    pub set: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LifecycleRuleSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub target_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_prop_equals: Option<PropMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_counter_prop: Option<(String, i64)>,
    pub idle_days_gt: u32,
    #[serde(default)]
    pub set: BTreeMap<String, Value>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoldAttachTarget {
    #[default]
    Root,
    Item,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FoldOp {
    Inc {
        prop: String,
        #[serde(default = "default_inc_delta")]
        delta: i64,
        #[serde(default, skip_serializing_if = "is_false")]
        per_session: bool,
    },
    Set {
        prop: String,
        value: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when_present: Option<String>,
    },
    Clear {
        prop: String,
    },
    Ewma {
        prop: String,
        target: f64,
        alpha: f64,
        #[serde(default = "default_ewma_default")]
        default: f64,
    },
    AttachEdge {
        edge: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node_type: Option<String>,
        content_field: String,
        #[serde(default)]
        target: FoldAttachTarget,
    },
    PatchItem {
        prop: String,
        payload_field: String,
        #[serde(default, skip_serializing_if = "is_false")]
        append: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalSpec {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_types: Vec<String>,
    #[serde(default)]
    pub ops: Vec<FoldOp>,
}

#[must_use]
pub fn valid_signal_kind(kind: &str) -> bool {
    let mut chars = kind.chars();
    let head_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
    head_ok
        && chars.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' || c == '.'
        })
        && kind.len() <= NAME_MAX
}

#[must_use]
pub fn prop_matches(props: &Map<String, Value>, matcher: &PropMatch) -> bool {
    match props.get(&matcher.prop) {
        Some(val) => match (val, &matcher.equals) {
            (Value::String(a), Value::String(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
            (a, b) => a == b,
        },
        None => false,
    }
}

#[must_use]
pub fn synthesize_composite_channel(spec: &CompositeSchema) -> ChannelSpec {
    let name = if spec.root_types.iter().any(|t| t == "playbook") {
        "playbooks".to_owned()
    } else {
        "composite".to_owned()
    };
    let mut edge_groups = Vec::new();
    if !spec.guard_edges.is_empty() {
        edge_groups.push(ChannelEdgeGroup {
            edges: spec.guard_edges.clone(),
            label: "guard".to_owned(),
            dedup_root: true,
            include_closed: false,
        });
    }
    if !spec.recovery_edges.is_empty() {
        edge_groups.push(ChannelEdgeGroup {
            edges: spec.recovery_edges.clone(),
            label: "on_failure".to_owned(),
            dedup_root: false,
            include_closed: false,
        });
    }
    ChannelSpec {
        name,
        mode: ChannelMode::SubgraphChain,
        root_types: spec.root_types.clone(),
        item_types: spec.item_types.clone(),
        match_fields: default_match_fields(),
        scope_fields: default_scope_fields(),
        context_fields: Vec::new(),
        entry_edges: spec.entry_edges.clone(),
        sequence_edges: spec.sequence_edges.clone(),
        edge_groups,
        boost_prop: Some("success_count".to_owned()),
        penalty_when: Some(PropMatch {
            prop: "lifecycle".to_owned(),
            equals: Value::String("stale".to_owned()),
        }),
        exclude_when: Some(PropMatch {
            prop: "lifecycle".to_owned(),
            equals: Value::String("dormant".to_owned()),
        }),
        alert_prop: Some("stale_reason".to_owned()),
        max_items: default_channel_max_items(),
        max_share: default_channel_max_share(),
        small_budget_floor_tokens: default_channel_small_budget_floor_tokens(),
        priority: 0,
        header_status_prop: Some("lifecycle".to_owned()),
        header_badge_prop: Some("success_count".to_owned()),
        item_title_prop: Some("title".to_owned()),
        item_body_prop: Some("action".to_owned()),
        item_subfields: vec!["verify".to_owned(), "on_failure".to_owned()],
    }
}

#[must_use]
pub fn synthesize_composite_rules(spec: &CompositeSchema) -> Vec<ReactiveRuleSpec> {
    let mut walk_incoming: BTreeSet<String> = BTreeSet::new();
    for e in &spec.dependency_edges {
        walk_incoming.insert(e.clone());
    }
    for e in &spec.guard_edges {
        walk_incoming.insert(e.clone());
    }
    if walk_incoming.is_empty() {
        return Vec::new();
    }
    let mut through: BTreeSet<String> = BTreeSet::new();
    for e in &spec.entry_edges {
        through.insert(e.clone());
    }
    for e in &spec.sequence_edges {
        through.insert(e.clone());
    }
    let mut set = BTreeMap::new();
    set.insert("lifecycle".to_owned(), Value::String("stale".to_owned()));
    set.insert(
        "stale_reason".to_owned(),
        Value::String("Dependency changed: {{trigger.label}}".to_owned()),
    );
    vec![ReactiveRuleSpec {
        name: "composite_staleness".to_owned(),
        on: vec![
            MutationTrigger::NodeClosed,
            MutationTrigger::NodeRetracted,
            MutationTrigger::NodeSuperseded,
        ],
        walk_incoming: walk_incoming.into_iter().collect(),
        max_depth: 1,
        through: through.into_iter().collect(),
        target_types: spec.root_types.clone(),
        skip_when: Some(PropMatch {
            prop: "lifecycle".to_owned(),
            equals: Value::String("dormant".to_owned()),
        }),
        set,
    }]
}

#[must_use]
pub fn synthesize_composite_lifecycle_rules(spec: &CompositeSchema) -> Vec<LifecycleRuleSpec> {
    let mut set = BTreeMap::new();
    set.insert("lifecycle".to_owned(), Value::String("dormant".to_owned()));
    vec![LifecycleRuleSpec {
        name: Some("composite_dormancy".to_owned()),
        target_types: spec.root_types.clone(),
        when_prop_equals: Some(PropMatch {
            prop: "lifecycle".to_owned(),
            equals: Value::String("active".to_owned()),
        }),
        max_counter_prop: Some(("success_count".to_owned(), 1)),
        idle_days_gt: 30,
        set,
    }]
}

#[must_use]
pub fn synthesize_composite_signals(spec: &CompositeSchema) -> Vec<SignalSpec> {
    let mut failed_ops = vec![
        FoldOp::Inc {
            prop: "failure_count".to_owned(),
            delta: 1,
            per_session: true,
        },
        FoldOp::Set {
            prop: "last_agent".to_owned(),
            value: Value::String("$agent".to_owned()),
            when_present: None,
        },
        FoldOp::Set {
            prop: "lifecycle".to_owned(),
            value: Value::String("stale".to_owned()),
            when_present: Some("$stale_note".to_owned()),
        },
        FoldOp::Set {
            prop: "stale_reason".to_owned(),
            value: Value::String("$stale_note".to_owned()),
            when_present: None,
        },
        FoldOp::PatchItem {
            prop: "on_failure".to_owned(),
            payload_field: "recovery".to_owned(),
            append: true,
        },
    ];
    if let Some(guard_edge) = spec.guard_edges.first() {
        failed_ops.push(FoldOp::AttachEdge {
            edge: guard_edge.clone(),
            node_type: None,
            content_field: "guard_content".to_owned(),
            target: FoldAttachTarget::Item,
        });
    }
    let mut recovered_ops = vec![
        FoldOp::Inc {
            prop: "failure_count".to_owned(),
            delta: 1,
            per_session: true,
        },
        FoldOp::Inc {
            prop: "success_count".to_owned(),
            delta: 1,
            per_session: true,
        },
        FoldOp::Set {
            prop: "last_verified_at".to_owned(),
            value: Value::String("$now".to_owned()),
            when_present: None,
        },
        FoldOp::Set {
            prop: "last_agent".to_owned(),
            value: Value::String("$agent".to_owned()),
            when_present: None,
        },
        FoldOp::Clear {
            prop: "stale_reason".to_owned(),
        },
        FoldOp::Set {
            prop: "lifecycle".to_owned(),
            value: Value::String("active".to_owned()),
            when_present: None,
        },
        FoldOp::PatchItem {
            prop: "on_failure".to_owned(),
            payload_field: "recovery".to_owned(),
            append: true,
        },
    ];
    if let Some(guard_edge) = spec.guard_edges.first() {
        recovered_ops.push(FoldOp::AttachEdge {
            edge: guard_edge.clone(),
            node_type: None,
            content_field: "guard_content".to_owned(),
            target: FoldAttachTarget::Item,
        });
    }
    vec![
        SignalSpec {
            kind: "playbook.succeeded".to_owned(),
            target_types: spec.root_types.clone(),
            ops: vec![
                FoldOp::Inc {
                    prop: "success_count".to_owned(),
                    delta: 1,
                    per_session: true,
                },
                FoldOp::Set {
                    prop: "last_verified_at".to_owned(),
                    value: Value::String("$now".to_owned()),
                    when_present: None,
                },
                FoldOp::Set {
                    prop: "last_agent".to_owned(),
                    value: Value::String("$agent".to_owned()),
                    when_present: None,
                },
                FoldOp::Clear {
                    prop: "stale_reason".to_owned(),
                },
                FoldOp::Set {
                    prop: "lifecycle".to_owned(),
                    value: Value::String("active".to_owned()),
                    when_present: None,
                },
            ],
        },
        SignalSpec {
            kind: "playbook.failed".to_owned(),
            target_types: spec.root_types.clone(),
            ops: failed_ops,
        },
        SignalSpec {
            kind: "playbook.recovered".to_owned(),
            target_types: spec.root_types.clone(),
            ops: recovered_ops,
        },
        SignalSpec {
            kind: "playbook.stale".to_owned(),
            target_types: spec.root_types.clone(),
            ops: vec![
                FoldOp::Set {
                    prop: "lifecycle".to_owned(),
                    value: Value::String("stale".to_owned()),
                    when_present: None,
                },
                FoldOp::Set {
                    prop: "stale_reason".to_owned(),
                    value: Value::String("$note".to_owned()),
                    when_present: None,
                },
            ],
        },
        SignalSpec {
            kind: "playbook.dormant".to_owned(),
            target_types: spec.root_types.clone(),
            ops: vec![FoldOp::Set {
                prop: "lifecycle".to_owned(),
                value: Value::String("dormant".to_owned()),
                when_present: None,
            }],
        },
    ]
}

pub fn validate_mechanisms(
    node_types: &BTreeMap<String, NodeTypeDef>,
    edge_types: &BTreeMap<String, EdgeTypeDef>,
    channels: &[ChannelSpec],
    rules: &[ReactiveRuleSpec],
    lifecycle_rules: &[LifecycleRuleSpec],
    signals: &[SignalSpec],
) -> Result<(), String> {
    if channels.len() > MAX_CHANNELS {
        return Err(format!("schema exceeds max channels ({MAX_CHANNELS})"));
    }
    if rules.len() > MAX_RULES {
        return Err(format!("schema exceeds max rules ({MAX_RULES})"));
    }
    if lifecycle_rules.len() > MAX_LIFECYCLE_RULES {
        return Err(format!(
            "schema exceeds max lifecycle_rules ({MAX_LIFECYCLE_RULES})"
        ));
    }
    if signals.len() > MAX_SIGNALS {
        return Err(format!("schema exceeds max signals ({MAX_SIGNALS})"));
    }

    let mut channel_names: BTreeSet<&str> = BTreeSet::new();
    for ch in channels {
        if !valid_ontology_name(&ch.name) {
            return Err(format!("invalid channel name {:?}", ch.name));
        }
        if !channel_names.insert(ch.name.as_str()) {
            return Err(format!("channel {:?} is defined twice", ch.name));
        }
        if ch.root_types.is_empty() {
            return Err(format!(
                "channel {:?} must declare at least one root_type",
                ch.name
            ));
        }
        for rt in &ch.root_types {
            if !node_types.contains_key(rt) {
                return Err(format!(
                    "channel {:?} references unknown root node type {rt:?}",
                    ch.name
                ));
            }
        }
        for it in &ch.item_types {
            if !node_types.contains_key(it) {
                return Err(format!(
                    "channel {:?} references unknown item node type {it:?}",
                    ch.name
                ));
            }
        }
        for edge in ch.entry_edges.iter().chain(ch.sequence_edges.iter()) {
            if !edge_types.contains_key(edge) {
                return Err(format!(
                    "channel {:?} references unknown edge type {edge:?}",
                    ch.name
                ));
            }
        }
        for grp in &ch.edge_groups {
            if grp.label.trim().is_empty() {
                return Err(format!(
                    "channel {:?} edge_group label must not be empty",
                    ch.name
                ));
            }
            if grp.edges.is_empty() {
                return Err(format!(
                    "channel {:?} edge_group {:?} must declare at least one edge",
                    ch.name, grp.label
                ));
            }
            for edge in &grp.edges {
                if !edge_types.contains_key(edge) {
                    return Err(format!(
                        "channel {:?} edge_group {:?} references unknown edge type {edge:?}",
                        ch.name, grp.label
                    ));
                }
            }
        }
        if ch.max_items == 0 || ch.max_items > 32 {
            return Err(format!(
                "channel {:?} max_items must be between 1 and 32",
                ch.name
            ));
        }
        if !ch.max_share.is_finite() || ch.max_share <= 0.0 || ch.max_share > 1.0 {
            return Err(format!("channel {:?} max_share must be in (0, 1]", ch.name));
        }
        if ch.mode == ChannelMode::Alerts && ch.alert_prop.is_none() && ch.penalty_when.is_none() {
            return Err(format!(
                "alerts channel {:?} requires alert_prop or penalty_when",
                ch.name
            ));
        }
    }

    let mut rule_names: BTreeSet<&str> = BTreeSet::new();
    for rule in rules {
        if !valid_ontology_name(&rule.name) {
            return Err(format!("invalid rule name {:?}", rule.name));
        }
        if !rule_names.insert(rule.name.as_str()) {
            return Err(format!("rule {:?} is defined twice", rule.name));
        }
        if rule.on.is_empty() {
            return Err(format!(
                "rule {:?} must declare at least one mutation trigger in `on`",
                rule.name
            ));
        }
        if rule.walk_incoming.is_empty() {
            return Err(format!(
                "rule {:?} must declare at least one edge in `walk_incoming`",
                rule.name
            ));
        }
        for edge in rule.walk_incoming.iter().chain(rule.through.iter()) {
            if !edge_types.contains_key(edge) {
                return Err(format!(
                    "rule {:?} references unknown edge type {edge:?}",
                    rule.name
                ));
            }
        }
        if rule.max_depth == 0 || rule.max_depth > MAX_RULE_DEPTH {
            return Err(format!(
                "rule {:?} max_depth {} must be between 1 and {MAX_RULE_DEPTH}",
                rule.name, rule.max_depth
            ));
        }
        if rule.target_types.is_empty() {
            return Err(format!(
                "rule {:?} must declare at least one target_type",
                rule.name
            ));
        }
        for tt in &rule.target_types {
            if !node_types.contains_key(tt) {
                return Err(format!(
                    "rule {:?} references unknown target node type {tt:?}",
                    rule.name
                ));
            }
        }
        if rule.set.is_empty() {
            return Err(format!(
                "rule {:?} must declare at least one property in `set`",
                rule.name
            ));
        }
    }

    for (idx, lr) in lifecycle_rules.iter().enumerate() {
        let label = lr
            .name
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("lifecycle_rules[{idx}]"));
        if let Some(name) = &lr.name
            && !valid_ontology_name(name)
        {
            return Err(format!("invalid lifecycle_rule name {name:?}"));
        }
        if lr.target_types.is_empty() {
            return Err(format!(
                "lifecycle_rule {label:?} must declare at least one target_type"
            ));
        }
        for tt in &lr.target_types {
            if !node_types.contains_key(tt) {
                return Err(format!(
                    "lifecycle_rule {label:?} references unknown target node type {tt:?}"
                ));
            }
        }
        if lr.idle_days_gt == 0 {
            return Err(format!(
                "lifecycle_rule {label:?} idle_days_gt must be >= 1"
            ));
        }
        if lr.set.is_empty() {
            return Err(format!(
                "lifecycle_rule {label:?} must declare at least one property in `set`"
            ));
        }
    }

    for sig in signals {
        if !valid_signal_kind(&sig.kind) {
            return Err(format!("invalid signal kind {:?}", sig.kind));
        }
        for tt in &sig.target_types {
            if !node_types.contains_key(tt) {
                return Err(format!(
                    "signal {:?} references unknown target node type {tt:?}",
                    sig.kind
                ));
            }
        }
        if sig.ops.is_empty() {
            return Err(format!(
                "signal {:?} must declare at least one fold operation",
                sig.kind
            ));
        }
        for op in &sig.ops {
            match op {
                FoldOp::Inc { prop, .. } | FoldOp::Set { prop, .. } | FoldOp::Clear { prop } => {
                    if prop.trim().is_empty() {
                        return Err(format!("signal {:?} has op with empty prop", sig.kind));
                    }
                }
                FoldOp::Ewma {
                    prop,
                    target,
                    alpha,
                    default,
                } => {
                    if prop.trim().is_empty() {
                        return Err(format!("signal {:?} ewma has empty prop", sig.kind));
                    }
                    if !alpha.is_finite() || *alpha <= 0.0 || *alpha > 1.0 {
                        return Err(format!(
                            "signal {:?} ewma alpha must be in (0, 1]",
                            sig.kind
                        ));
                    }
                    if !target.is_finite() || !default.is_finite() {
                        return Err(format!(
                            "signal {:?} ewma target and default must be finite numbers",
                            sig.kind
                        ));
                    }
                }
                FoldOp::AttachEdge {
                    edge,
                    node_type,
                    content_field,
                    ..
                } => {
                    if !edge_types.contains_key(edge) {
                        return Err(format!(
                            "signal {:?} attach_edge references unknown edge type {edge:?}",
                            sig.kind
                        ));
                    }
                    if let Some(nt) = node_type
                        && !node_types.contains_key(nt)
                    {
                        return Err(format!(
                            "signal {:?} attach_edge references unknown node type {nt:?}",
                            sig.kind
                        ));
                    }
                    if content_field.trim().is_empty() {
                        return Err(format!(
                            "signal {:?} attach_edge content_field must not be empty",
                            sig.kind
                        ));
                    }
                }
                FoldOp::PatchItem {
                    prop,
                    payload_field,
                    ..
                } => {
                    if prop.trim().is_empty() || payload_field.trim().is_empty() {
                        return Err(format!(
                            "signal {:?} patch_item requires non-empty prop and payload_field",
                            sig.kind
                        ));
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn patch_item_append_defaults_false_and_skips_when_false() {
        let parsed: FoldOp = serde_json::from_value(json!({
            "op": "patch_item",
            "prop": "on_failure",
            "payload_field": "recovery"
        }))
        .unwrap_or_else(|e| panic!("deserialize default patch_item: {e}"));
        assert_eq!(
            parsed,
            FoldOp::PatchItem {
                prop: "on_failure".to_owned(),
                payload_field: "recovery".to_owned(),
                append: false,
            }
        );

        let serialized = serde_json::to_value(&parsed)
            .unwrap_or_else(|e| panic!("serialize default patch_item: {e}"));
        assert_eq!(
            serialized,
            json!({
                "op": "patch_item",
                "prop": "on_failure",
                "payload_field": "recovery"
            })
        );

        let appended = FoldOp::PatchItem {
            prop: "on_failure".to_owned(),
            payload_field: "recovery".to_owned(),
            append: true,
        };
        let serialized_append = serde_json::to_value(&appended)
            .unwrap_or_else(|e| panic!("serialize append patch_item: {e}"));
        assert_eq!(
            serialized_append,
            json!({
                "op": "patch_item",
                "prop": "on_failure",
                "payload_field": "recovery",
                "append": true
            })
        );
        let roundtrip: FoldOp = serde_json::from_value(serialized_append)
            .unwrap_or_else(|e| panic!("deserialize append patch_item: {e}"));
        assert_eq!(roundtrip, appended);
    }

    #[test]
    fn synthesize_composite_signals_sets_append_on_failure_and_single_recovered_counts() {
        let spec = CompositeSchema {
            root_types: vec!["playbook".to_owned()],
            item_types: vec!["step".to_owned()],
            entry_edges: vec!["starts_at".to_owned()],
            sequence_edges: vec!["next".to_owned()],
            guard_edges: vec!["guarded_by".to_owned()],
            dependency_edges: vec!["depends_on".to_owned()],
            recovery_edges: vec!["on_failure".to_owned()],
            extractable_root_types: vec!["playbook".to_owned()],
        };
        let signals = synthesize_composite_signals(&spec);
        for kind in ["playbook.failed", "playbook.recovered"] {
            let sig = signals
                .iter()
                .find(|s| s.kind == kind)
                .unwrap_or_else(|| panic!("missing signal {kind}"));
            let patch_ops: Vec<&FoldOp> = sig
                .ops
                .iter()
                .filter(|op| matches!(op, FoldOp::PatchItem { .. }))
                .collect();
            assert_eq!(
                patch_ops,
                vec![&FoldOp::PatchItem {
                    prop: "on_failure".to_owned(),
                    payload_field: "recovery".to_owned(),
                    append: true,
                }],
                "signal {kind}"
            );
        }

        let recovered = signals
            .iter()
            .find(|s| s.kind == "playbook.recovered")
            .unwrap_or_else(|| panic!("missing playbook.recovered"));
        let inc_props: Vec<(&str, i64)> = recovered
            .ops
            .iter()
            .filter_map(|op| match op {
                FoldOp::Inc { prop, delta, .. } => Some((prop.as_str(), *delta)),
                _ => None,
            })
            .collect();
        assert_eq!(inc_props, vec![("failure_count", 1), ("success_count", 1)]);
    }
}
