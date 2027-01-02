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
    pub pinned: bool,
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

fn project_ref(raw: &str) -> Option<&str> {
    let (kind, name) = raw.trim().split_once(':')?;
    let name = name.trim();
    (is_same_name(kind, "project") && !name.is_empty()).then_some(name)
}

pub(super) fn matches_workspace(memory: &RecalledMemory, workspace: Option<&str>) -> bool {
    let active = workspace.map(str::trim).filter(|s| !s.is_empty());
    let is_here = |name: &str| active.is_some_and(|ws| is_same_name(name, ws));
    if let Some(home) = memory
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !is_here(home)
    {
        return false;
    }
    if let Some(name) = memory.entity_ref.as_deref().and_then(project_ref)
        && !is_here(name)
    {
        return false;
    }
    memory
        .tags
        .iter()
        .filter_map(|tag| project_ref(tag))
        .all(is_here)
}

pub(crate) fn admits_constraint_workspace(
    memory: &RecalledMemory,
    workspace: Option<&str>,
) -> bool {
    if !memory
        .category
        .as_deref()
        .is_some_and(|c| CONSTRAINT_CATEGORIES.contains(&c))
    {
        return true;
    }
    let active = workspace.map(str::trim).filter(|s| !s.is_empty());
    let is_here = |name: &str| active.is_some_and(|ws| is_same_name(name, ws));
    if let Some(name) = memory.entity_ref.as_deref().and_then(project_ref)
        && !is_here(name)
    {
        return false;
    }
    if !memory
        .tags
        .iter()
        .filter_map(|tag| project_ref(tag))
        .all(is_here)
    {
        return false;
    }
    let is_cross_workspace_scope = memory.scope.as_deref().is_some_and(|s| {
        let trimmed = s.trim();
        trimmed.eq_ignore_ascii_case("user") || trimmed.eq_ignore_ascii_case("org")
    });
    if is_cross_workspace_scope {
        return true;
    }
    memory
        .workspace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(is_here)
}

fn is_local(memory: &RecalledMemory, workspace: Option<&str>) -> Option<bool> {
    if !matches_workspace(memory, workspace) {
        return None;
    }
    let is_here = |name: &str| workspace.is_some_and(|ws| is_same_name(name, ws));
    let home = memory.workspace.as_deref();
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
    let pinned = props.get("pinned").and_then(Value::as_bool) == Some(true);
    let memory: RecalledMemory = serde_json::from_value(json!({
        "id": node.id,
        "content": content.split_whitespace().collect::<Vec<_>>().join(" "),
        "category": node.kind,
        "entityRef": text(props, "entityRef"),
        "workspace": text(props, "workspace"),
        "tags": props.get("tags").cloned().unwrap_or_else(|| json!([])),
        "pinned": pinned,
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
        pinned: memory.pinned,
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

pub(super) fn suppress_cooling_down(
    rules: Vec<Rule>,
    usefulness: &crate::usefulness::UsefulnessTracker,
    now_secs: i64,
) -> (Vec<Rule>, Vec<String>) {
    let mut kept = Vec::new();
    let mut suppressed = Vec::new();
    for rule in rules {
        if !rule.pinned && usefulness.penalty_factor(&rule.memory.id, rule.pinned, now_secs) < 1.0 {
            suppressed.push(rule.memory.id);
        } else {
            kept.push(rule);
        }
    }
    (kept, suppressed)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mem(workspace: Option<&str>, entity_ref: Option<&str>, tags: &[&str]) -> RecalledMemory {
        serde_json::from_value(json!({
            "id": "m1",
            "content": "rule",
            "category": "principle",
            "workspace": workspace,
            "entityRef": entity_ref,
            "tags": tags,
        }))
        .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn matches_workspace_blocks_foreign_workspace_and_project_refs_and_keeps_global() {
        let global = mem(None, Some("user"), &["global"]);
        assert!(matches_workspace(&global, Some("designkit")));
        assert!(matches_workspace(&global, None));

        let bare_global = mem(Some("  "), Some("  "), &[]);
        assert!(matches_workspace(&bare_global, Some("designkit")));
        assert!(matches_workspace(&bare_global, None));

        let person_ref = mem(None, Some("person:alice"), &[]);
        assert!(matches_workspace(&person_ref, Some("designkit")));
        assert!(matches_workspace(&person_ref, None));

        let ws_endurance = mem(Some("Endurance"), None, &[]);
        assert!(matches_workspace(&ws_endurance, Some("endurance")));
        assert!(!matches_workspace(&ws_endurance, Some("designkit")));
        assert!(!matches_workspace(&ws_endurance, None));

        let ref_endurance = mem(None, Some("project:Endurance"), &[]);
        assert!(matches_workspace(&ref_endurance, Some("endurance")));
        assert!(!matches_workspace(&ref_endurance, Some("designkit")));
        assert!(!matches_workspace(&ref_endurance, None));

        let tag_endurance = mem(Some("designkit"), None, &["project:endurance"]);
        assert!(!matches_workspace(&tag_endurance, Some("designkit")));
        assert!(!matches_workspace(&tag_endurance, None));

        let tag_matching = mem(None, None, &["PROJECT:DesignKit"]);
        assert!(matches_workspace(&tag_matching, Some("designkit")));
        assert!(!matches_workspace(&tag_matching, Some("endurance")));
        assert!(!matches_workspace(&tag_matching, None));
    }

    #[test]
    fn admits_constraint_workspace_exempts_user_and_org_scope_unless_bound_to_foreign_project() {
        let scoped = |ws: Option<&str>,
                      entity_ref: Option<&str>,
                      tags: &[&str],
                      scope: Option<&str>,
                      category: Option<&str>|
         -> RecalledMemory {
            serde_json::from_value(json!({
                "id": "m1",
                "content": "rule",
                "category": category,
                "workspace": ws,
                "entityRef": entity_ref,
                "tags": tags,
                "scope": scope,
            }))
            .unwrap_or_else(|e| panic!("{e}"))
        };

        let user_ws = scoped(
            Some("endurance"),
            None,
            &[],
            Some("USER"),
            Some("preference"),
        );
        assert!(admits_constraint_workspace(&user_ws, Some("designkit")));
        assert!(admits_constraint_workspace(&user_ws, None));

        let org_ws = scoped(Some("endurance"), None, &[], Some("org"), Some("principle"));
        assert!(admits_constraint_workspace(&org_ws, Some("designkit")));
        assert!(admits_constraint_workspace(&org_ws, None));

        let user_foreign_ref = scoped(
            Some("endurance"),
            Some("project:endurance"),
            &[],
            Some("user"),
            Some("correction"),
        );
        assert!(!admits_constraint_workspace(
            &user_foreign_ref,
            Some("designkit")
        ));
        assert!(!admits_constraint_workspace(&user_foreign_ref, None));
        assert!(admits_constraint_workspace(
            &user_foreign_ref,
            Some("endurance")
        ));

        let org_foreign_tag = scoped(
            None,
            None,
            &["project:endurance"],
            Some("org"),
            Some("preference"),
        );
        assert!(!admits_constraint_workspace(
            &org_foreign_tag,
            Some("designkit")
        ));
        assert!(!admits_constraint_workspace(&org_foreign_tag, None));

        let fact_foreign = scoped(
            Some("endurance"),
            Some("project:endurance"),
            &[],
            None,
            Some("fact"),
        );
        assert!(admits_constraint_workspace(
            &fact_foreign,
            Some("designkit")
        ));
    }

    #[test]
    fn suppress_cooling_down_drops_ignored_rules_and_exempts_pinned_rules() {
        let make_node = |id: &str, pinned: bool| -> GraphNodeRecord {
            serde_json::from_value(json!({
                "id": id,
                "type": "principle",
                "content": format!("Rule {id}"),
                "properties": {
                    "status": "active",
                    "pinned": pinned
                }
            }))
            .unwrap_or_else(|e| panic!("{e}"))
        };
        let chosen = choose(
            [make_node("r-noisy", false), make_node("r-pinned", true)],
            Reader::default(),
        );
        let tracker = crate::usefulness::UsefulnessTracker::new();
        let now = crate::usefulness::now_secs();
        let items = vec![
            crate::injection::InjectedItem {
                id: "r-noisy".to_owned(),
                kind: crate::injection::ItemKind::Memory,
                tokens: 5,
                content: "Rule r-noisy".to_owned(),
            },
            crate::injection::InjectedItem {
                id: "r-pinned".to_owned(),
                kind: crate::injection::ItemKind::Memory,
                tokens: 5,
                content: "Rule r-pinned".to_owned(),
            },
        ];
        for i in 0..crate::usefulness::IGNORED_MIN_INJECTIONS {
            tracker.record_injected_with_meta(
                &format!("s-{i}"),
                &items,
                None,
                &HashSet::new(),
                now,
            );
        }
        let (kept, suppressed) = suppress_cooling_down(chosen, &tracker, now);
        assert_eq!(suppressed, vec!["r-noisy".to_owned()]);
        let kept_ids: Vec<&str> = kept.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["r-pinned"]);
    }
}
