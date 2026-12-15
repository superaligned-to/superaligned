use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::Value;

use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{
    MAX_RULE_DEPTH, MAX_RULE_THROUGH_DEPTH, MutationTrigger, ReactiveRuleSpec, prop_matches,
};
use crate::service::fault::Fault;
use crate::store::port::StorageLike;

use super::MemoryService;
use super::playbooks::node_label;

#[derive(Clone, Debug)]
pub(crate) struct CapturedMutation {
    pub trigger: MutationTrigger,
    pub node_id: String,
    pub label: Option<String>,
}

pub(crate) fn close_rule_edge_types(rules: &[ReactiveRuleSpec]) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for rule in rules {
        if rule.on.contains(&MutationTrigger::NodeClosed) {
            for edge in rule.walk_incoming.iter().chain(rule.through.iter()) {
                set.insert(edge.clone());
            }
        }
    }
    set.into_iter().collect()
}

fn interpolate_rule_value(val: &Value, trigger_label: &str) -> Value {
    match val {
        Value::String(template) if template.contains("{{trigger.label}}") => {
            Value::String(template.replace("{{trigger.label}}", trigger_label))
        }
        other => other.clone(),
    }
}

fn incoming_from_pre_captured(
    pre_captured_by_dst: &HashMap<String, Vec<Edge>>,
    dsts: &[String],
    edge_kinds: &[String],
) -> Vec<Edge> {
    let mut out = Vec::new();
    for dst in dsts {
        if let Some(edges) = pre_captured_by_dst.get(dst) {
            for edge in edges {
                if edge_kinds.iter().any(|k| k == &edge.kind) {
                    out.push(edge.clone());
                }
            }
        }
    }
    out
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn execute_reactive_rules_tx(
        &self,
        rules: &[ReactiveRuleSpec],
        mutations: &[CapturedMutation],
        pre_captured_by_dst: &HashMap<String, Vec<Edge>>,
        closed_ids: &HashSet<String>,
        now_iso: &str,
    ) -> Result<usize, Fault> {
        if rules.is_empty() || mutations.is_empty() {
            return Ok(0);
        }

        let missing_ids: Vec<String> = mutations
            .iter()
            .filter(|m| m.label.is_none() && !m.node_id.is_empty())
            .map(|m| m.node_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let resolved_labels: HashMap<String, String> = if missing_ids.is_empty() {
            HashMap::new()
        } else {
            self.storage
                .latest_nodes_by_ids(&missing_ids)
                .await?
                .into_iter()
                .map(|(n, _)| {
                    let lbl = node_label(&n);
                    (n.id, lbl)
                })
                .collect()
        };

        let mut target_applications: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();

        for (rule_idx, rule) in rules.iter().enumerate() {
            let mut seed_ids: Vec<String> = Vec::new();
            let mut label_of: HashMap<String, String> = HashMap::new();
            for m in mutations {
                if !rule.on.contains(&m.trigger) || m.node_id.is_empty() {
                    continue;
                }
                if !label_of.contains_key(&m.node_id) {
                    let lbl = m
                        .label
                        .clone()
                        .or_else(|| resolved_labels.get(&m.node_id).cloned())
                        .unwrap_or_else(|| m.node_id.clone());
                    label_of.insert(m.node_id.clone(), lbl);
                    seed_ids.push(m.node_id.clone());
                }
            }
            if seed_ids.is_empty() || rule.walk_incoming.is_empty() {
                continue;
            }

            let max_depth = rule.max_depth.clamp(1, MAX_RULE_DEPTH);
            let mut visited_walk: HashSet<String> = seed_ids.iter().cloned().collect();
            let mut frontier: Vec<String> = seed_ids;
            let mut reached: BTreeMap<String, String> = BTreeMap::new();

            for _ in 0..max_depth {
                if frontier.is_empty() {
                    break;
                }
                let mut edges =
                    incoming_from_pre_captured(pre_captured_by_dst, &frontier, &rule.walk_incoming);
                let live_edges = self
                    .storage
                    .edges_to_types(&frontier, &rule.walk_incoming)
                    .await?;
                edges.extend(live_edges);

                let mut next_frontier: Vec<String> = Vec::new();
                for edge in edges {
                    if visited_walk.insert(edge.from.clone()) {
                        let lbl = label_of
                            .get(&edge.to)
                            .cloned()
                            .unwrap_or_else(|| edge.to.clone());
                        label_of.insert(edge.from.clone(), lbl.clone());
                        reached.entry(edge.from.clone()).or_insert(lbl);
                        next_frontier.push(edge.from);
                    }
                }
                frontier = next_frontier;
            }

            if reached.is_empty() {
                continue;
            }

            let mut through_frontier: Vec<String> = reached.keys().cloned().collect();
            let mut through_visited: HashSet<String> = reached.keys().cloned().collect();
            let mut through_label: HashMap<String, String> = reached.into_iter().collect();
            let mut rule_targets: BTreeMap<String, String> = BTreeMap::new();

            for _ in 0..=MAX_RULE_THROUGH_DEPTH {
                if through_frontier.is_empty() {
                    break;
                }
                let kinds = self.storage.node_kinds(&through_frontier).await?;
                let mut non_targets: Vec<String> = Vec::new();
                for id in &through_frontier {
                    if closed_ids.contains(id) {
                        continue;
                    }
                    let Some(kind) = kinds.get(id) else {
                        continue;
                    };
                    if rule.target_types.iter().any(|t| t == kind) {
                        if let Some(lbl) = through_label.get(id) {
                            rule_targets
                                .entry(id.clone())
                                .or_insert_with(|| lbl.clone());
                        }
                    } else {
                        non_targets.push(id.clone());
                    }
                }
                if non_targets.is_empty() || rule.through.is_empty() {
                    break;
                }
                let mut edges =
                    incoming_from_pre_captured(pre_captured_by_dst, &non_targets, &rule.through);
                let live_edges = self
                    .storage
                    .edges_to_types(&non_targets, &rule.through)
                    .await?;
                edges.extend(live_edges);

                let mut next_frontier: Vec<String> = Vec::new();
                for edge in edges {
                    if through_visited.insert(edge.from.clone()) {
                        let lbl = through_label
                            .get(&edge.to)
                            .cloned()
                            .unwrap_or_else(|| edge.to.clone());
                        through_label.insert(edge.from.clone(), lbl);
                        next_frontier.push(edge.from);
                    }
                }
                through_frontier = next_frontier;
            }

            for (target_id, lbl) in rule_targets {
                target_applications
                    .entry(target_id)
                    .or_default()
                    .push((rule_idx, lbl));
            }
        }

        if target_applications.is_empty() {
            return Ok(0);
        }

        let target_ids: Vec<String> = target_applications.keys().cloned().collect();
        let loaded = self.storage.nodes_by_ids(&target_ids).await?;
        let mut to_update: Vec<Node> = Vec::with_capacity(loaded.len());

        for mut node in loaded {
            if closed_ids.contains(&node.id) {
                continue;
            }
            let Some(apps) = target_applications.get(&node.id) else {
                continue;
            };
            let mut changed = false;
            for (rule_idx, trigger_label) in apps {
                let rule = &rules[*rule_idx];
                if rule
                    .skip_when
                    .as_ref()
                    .is_some_and(|sw| prop_matches(&node.properties, sw))
                {
                    continue;
                }
                for (prop, val) in &rule.set {
                    let resolved = interpolate_rule_value(val, trigger_label);
                    node.properties.insert(prop.clone(), resolved);
                }
                changed = true;
            }
            if changed {
                node.provenance
                    .insert("updated_at".to_owned(), Value::String(now_iso.to_owned()));
                to_update.push(node);
            }
        }

        if to_update.is_empty() {
            return Ok(0);
        }
        Ok(self.storage.set_nodes_batch(&to_update).await?)
    }
}
