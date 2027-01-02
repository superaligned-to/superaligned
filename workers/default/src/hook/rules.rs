use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};
use superaligned::RecalledMemory;
use superaligned::graphs::{GraphNodeRecord, NodeQuery, QueryOrder};

use super::session::admits_role_for;
use super::{CONSTRAINT_CATEGORIES, format_recalled_memory};
use crate::curator::estimate_tokens;
use crate::space;

const MAX_CANDIDATES: usize = 40;
const MAX_ITEMS: usize = 10;
const MAX_TOKENS: usize = 400;
const PAGE: u32 = 100;
const SERVER_TIMEOUT_MS: u32 = 1000;
const DEFAULT_IMPORTANCE: f64 = 0.35;
const OPEN: &str = "<superaligned-memory>";
const CLOSE: &str = "</superaligned-memory>";

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Reader<'a> {
    pub workspace: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub agent_type: Option<&'a str>,
    pub space: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(super) struct Rule {
    pub memory: RecalledMemory,
    is_local: bool,
    importance: f64,
    seen_ms: i64,
}

fn category_query(category: &str) -> NodeQuery {
    NodeQuery::new()
        .node_type(category)
        .filter("status", json!("active"))
        .filter("origin", json!({ "$ne": "inferred" }))
        .order_by("observedAt")
        .order(QueryOrder::Desc)
        .limit(PAGE)
        .timeout_ms(SERVER_TIMEOUT_MS)
}

pub(super) fn queries(workspace: Option<&str>) -> Vec<NodeQuery> {
    CONSTRAINT_CATEGORIES
        .iter()
        .flat_map(|category| {
            let global = category_query(category).filter("workspace", json!({ "$exists": false }));
            let local = workspace.map(|ws| category_query(category).workspace(ws));
            local.into_iter().chain([global])
        })
        .collect()
}

fn text<'a>(props: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a str> {
    props
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn instant_ms(raw: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.timestamp_millis())
}

fn is_same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn is_local(memory: &RecalledMemory, workspace: Option<&str>) -> Option<bool> {
    let is_here = |name: &str| workspace.is_some_and(|ws| is_same_name(name, ws));
    let home = memory.workspace.as_deref();
    if home.is_some_and(|name| !is_here(name)) {
        return None;
    }
    let about = memory.entity_ref.as_deref().unwrap_or("user");
    match about.split_once(':') {
        Some((kind, name)) if is_same_name(kind, "project") => is_here(name).then_some(true),
        Some((kind, _)) if is_same_name(kind, "person") => None,
        Some(_) => Some(home.is_some()),
        None if is_here(about) => Some(true),
        None if home.is_some() || is_same_name(about, "user") => Some(home.is_some()),
        None => None,
    }
}

fn rule_of(node: GraphNodeRecord, reader: Reader<'_>) -> Option<Rule> {
    let props = &node.properties;
    let is_rule = CONSTRAINT_CATEGORIES.contains(&node.kind.as_str())
        && text(props, "status") == Some("active")
        && text(props, "origin") != Some("inferred")
        && !text(props, "scope").is_some_and(|s| s.eq_ignore_ascii_case("task"))
        && props.get("archived").and_then(Value::as_bool) != Some(true);
    let content = node.content.as_deref().map(str::trim).unwrap_or_default();
    if !is_rule || content.is_empty() {
        return None;
    }
    let memory: RecalledMemory = serde_json::from_value(json!({
        "id": node.id,
        "content": content.split_whitespace().collect::<Vec<_>>().join(" "),
        "category": node.kind,
        "entityRef": text(props, "entityRef"),
        "workspace": text(props, "workspace"),
        "tags": props.get("tags").cloned().unwrap_or_else(|| json!([])),
    }))
    .ok()?;
    let has_space = memory.tags.iter().any(|tag| space::is_space_tag(tag));
    let tags = memory.tags.iter().map(String::as_str);
    let is_admitted = admits_role_for(&memory.tags, reader.agent_id, reader.agent_type)
        && space::admits(tags, reader.space)
        && (reader.space.is_some() || !has_space);
    if !is_admitted {
        return None;
    }
    let is_local = is_local(&memory, reader.workspace)?;
    Some(Rule {
        is_local,
        importance: props
            .get("importance")
            .and_then(|v| v.get("score"))
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_IMPORTANCE),
        seen_ms: ["observedAt", "created"]
            .iter()
            .find_map(|key| instant_ms(text(props, key)?))
            .unwrap_or(i64::MIN),
        memory,
    })
}

pub(super) fn choose(
    nodes: impl IntoIterator<Item = GraphNodeRecord>,
    reader: Reader<'_>,
) -> Vec<Rule> {
    let mut rules: Vec<Rule> = nodes
        .into_iter()
        .filter_map(|node| rule_of(node, reader))
        .collect();
    rules.sort_by(|a, b| {
        b.is_local
            .cmp(&a.is_local)
            .then_with(|| b.importance.total_cmp(&a.importance))
            .then_with(|| b.seen_ms.cmp(&a.seen_ms))
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    let mut seen = HashSet::new();
    rules.retain(|rule| {
        seen.insert(rule.memory.id.clone()) && seen.insert(rule.memory.content.to_lowercase())
    });
    rules.truncate(MAX_CANDIDATES);
    rules
}

pub(super) fn render(
    workspace: Option<&str>,
    rules: &[Rule],
) -> Option<(String, Vec<(String, String)>)> {
    let header = match workspace {
        Some(ws) => format!("Saved rules for `{ws}` and global ones. Follow them in this session:"),
        None => "Saved global rules. Follow them in this session:".to_owned(),
    };
    let cost = |line: &str| estimate_tokens(line) + 1;
    let mut used = cost(OPEN) + cost(&header) + cost(CLOSE);
    let mut lines = Vec::new();
    let mut shown = Vec::new();
    for rule in rules {
        if shown.len() == MAX_ITEMS {
            break;
        }
        let entry = format_recalled_memory(&rule.memory);
        let line = format!("- {entry}");
        if used + cost(&line) > MAX_TOKENS {
            continue;
        }
        used += cost(&line);
        lines.push(line);
        shown.push((rule.memory.id.clone(), entry));
    }
    if shown.is_empty() {
        return None;
    }
    Some((
        format!("{OPEN}\n{header}\n{}\n{CLOSE}", lines.join("\n")),
        shown,
    ))
}
