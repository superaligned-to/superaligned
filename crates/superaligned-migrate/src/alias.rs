use std::collections::HashSet;

use serde_json::Value;

use crate::hash::sha256_hex;

pub const DEFAULT_GRAPH_NAME: &str = "default";
pub const DEFAULT_ONTOLOGY_GRAPH: &str = "ontology_default";
pub const METAMODEL_GRAPH: &str = "__metamodel__";

#[must_use]
pub fn is_valid_cloud_graph_name(name: &str) -> bool {
    if name == DEFAULT_GRAPH_NAME {
        return true;
    }
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 21 {
        return false;
    }
    if name.starts_with("u_") {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[must_use]
pub fn is_old_space_graph(cloud_graph: &str) -> bool {
    cloud_graph
        .strip_prefix("p_")
        .is_some_and(|id| is_hex(id, 16))
}

fn is_space_graph(name: &str) -> bool {
    is_old_space_graph(name)
        || name
            .strip_prefix("project_")
            .is_some_and(|id| is_hex(&id.replace('_', ""), 32))
}

#[must_use]
pub fn cloud_graph_alias(local_graph: &str) -> String {
    let trimmed = local_graph.trim();
    if trimmed.is_empty() {
        return DEFAULT_GRAPH_NAME.to_owned();
    }
    let normalized = trimmed.to_ascii_lowercase().replace('-', "_");
    if is_space_graph(&normalized) {
        return DEFAULT_GRAPH_NAME.to_owned();
    }
    if is_valid_cloud_graph_name(&normalized) {
        return normalized;
    }
    let digest = sha256_hex(&normalized);
    format!("g_{}", &digest[..16])
}

#[must_use]
pub fn is_system_ontology_graph(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        DEFAULT_ONTOLOGY_GRAPH | METAMODEL_GRAPH | "metamodel"
    )
}

#[must_use]
pub fn is_custom_ontology_graph(graph_meta: &Value) -> bool {
    let Some(name) = graph_meta
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    if is_system_ontology_graph(name) {
        return false;
    }
    match graph_meta.get("ontology") {
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("metamodel"),
        Some(Value::Object(map)) => map
            .get("mode")
            .and_then(Value::as_str)
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("metamodel")),
        _ => false,
    }
}

#[must_use]
pub fn pinned_ontology_graph_name(ontology_json: Option<&Value>) -> Option<String> {
    let val = ontology_json?;
    match val {
        Value::Object(map) => {
            let mode = map
                .get("mode")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            if matches!(mode.as_deref(), Some("none" | "unset" | "metamodel")) {
                return None;
            }
            map.get("graph")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty() && !is_system_ontology_graph(s) && *s != DEFAULT_GRAPH_NAME
                })
                .map(str::to_owned)
        }
        Value::String(raw) => {
            let base = raw.trim().split('@').next().unwrap_or_default().trim();
            if base.is_empty()
                || is_system_ontology_graph(base)
                || base.eq_ignore_ascii_case("default")
                || base.eq_ignore_ascii_case("none")
                || base.eq_ignore_ascii_case("unset")
                || base.eq_ignore_ascii_case("pinned")
            {
                return None;
            }
            Some(base.to_owned())
        }
        _ => None,
    }
}

fn resolve_custom_ontology_alias(
    graph_name: &str,
    custom_ontologies: &HashSet<String>,
) -> Option<String> {
    let trimmed = graph_name.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case(DEFAULT_GRAPH_NAME)
        || is_system_ontology_graph(trimmed)
    {
        return Some(DEFAULT_GRAPH_NAME.to_owned());
    }
    let alias = cloud_graph_alias(trimmed);
    if custom_ontologies.contains(trimmed) || custom_ontologies.contains(&alias) {
        return Some(alias);
    }
    Some(DEFAULT_GRAPH_NAME.to_owned())
}

#[must_use]
pub fn normalize_cloud_ontology_binding(
    ontology_json: Option<&Value>,
    custom_ontologies: &HashSet<String>,
) -> Option<String> {
    let Some(val) = ontology_json else {
        return Some(DEFAULT_GRAPH_NAME.to_owned());
    };
    match val {
        Value::Null => Some(DEFAULT_GRAPH_NAME.to_owned()),
        Value::String(raw) => {
            let trimmed = raw.trim();
            let base = trimmed.split('@').next().unwrap_or_default().trim();
            let lower = base.to_ascii_lowercase();
            match lower.as_str() {
                "" | "unset" | "default" | "pinned" | DEFAULT_ONTOLOGY_GRAPH => {
                    Some(DEFAULT_GRAPH_NAME.to_owned())
                }
                "none" => Some("none".to_owned()),
                "metamodel" => Some("metamodel".to_owned()),
                _ => resolve_custom_ontology_alias(base, custom_ontologies),
            }
        }
        Value::Object(map) => {
            let mode = map
                .get("mode")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase());
            match mode.as_deref() {
                Some("none") => Some("none".to_owned()),
                Some("metamodel") => Some("metamodel".to_owned()),
                Some("unset") => Some(DEFAULT_GRAPH_NAME.to_owned()),
                Some("pinned") | None => match map
                    .get("graph")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(g) => resolve_custom_ontology_alias(g, custom_ontologies),
                    None => Some(DEFAULT_GRAPH_NAME.to_owned()),
                },
                Some(_) => Some(DEFAULT_GRAPH_NAME.to_owned()),
            }
        }
        _ => Some(DEFAULT_GRAPH_NAME.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cloud_graph_alias_matches_canonical_rules() {
        assert_eq!(cloud_graph_alias(""), "default");
        assert_eq!(cloud_graph_alias("   "), "default");
        assert_eq!(cloud_graph_alias("default"), "default");
        assert_eq!(cloud_graph_alias("Default"), "default");
        assert_eq!(cloud_graph_alias("my-graph"), "my_graph");
        assert_eq!(cloud_graph_alias("Alpha_01"), "alpha_01");
        assert_eq!(
            cloud_graph_alias("aaaaaaaaaaaaaaaaaaaaa"),
            "aaaaaaaaaaaaaaaaaaaaa"
        );
        assert!(cloud_graph_alias("aaaaaaaaaaaaaaaaaaaaaa").starts_with("g_"));
        assert_eq!(cloud_graph_alias("aaaaaaaaaaaaaaaaaaaaaa").len(), 18);

        for name in [
            "project_550e8400-e29b-41d4-a716-446655440000",
            "project-550e8400-e29b-41d4-a716-446655440000",
            "project_550e8400e29b41d4a716446655440000",
            "PROJECT_550E8400-E29B-41D4-A716-446655440000",
            "p_550e8400e29b41d4",
        ] {
            assert_eq!(cloud_graph_alias(name), "default", "{name}");
        }
        assert_eq!(cloud_graph_alias("p_notes"), "p_notes");

        let proj_bad_hex = cloud_graph_alias("project_zzzz8400-e29b-41d4-a716-446655440000");
        assert!(proj_bad_hex.starts_with("g_"));

        let u_prefix = cloud_graph_alias("u_personal");
        assert!(u_prefix.starts_with("g_"));
        assert_eq!(u_prefix.len(), 18);

        let digit_start = cloud_graph_alias("123graph");
        assert!(digit_start.starts_with("g_"));
        assert_eq!(digit_start.len(), 18);
    }

    #[test]
    fn normalize_cloud_ontology_binding_never_emits_pinned_or_unset() {
        let mut custom = HashSet::new();
        custom.insert("my-domain-ont".to_owned());
        custom.insert("my_domain_ont".to_owned());

        assert_eq!(
            normalize_cloud_ontology_binding(None, &custom).as_deref(),
            Some("default")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(Some(&json!({"mode": "unset"})), &custom).as_deref(),
            Some("default")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(
                Some(&json!({"mode": "pinned", "graph": "ontology_default", "revision": 5})),
                &custom
            )
            .as_deref(),
            Some("default")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(Some(&json!({"mode": "none"})), &custom).as_deref(),
            Some("none")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(Some(&json!({"mode": "metamodel"})), &custom)
                .as_deref(),
            Some("metamodel")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(
                Some(&json!({"mode": "pinned", "graph": "my-domain-ont", "revision": 2})),
                &custom
            )
            .as_deref(),
            Some("my_domain_ont")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(
                Some(&json!({"mode": "pinned", "graph": "unknown_ont", "revision": 1})),
                &custom
            )
            .as_deref(),
            Some("default")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(Some(&json!("pinned")), &custom).as_deref(),
            Some("default")
        );
        assert_eq!(
            normalize_cloud_ontology_binding(Some(&json!("unset")), &custom).as_deref(),
            Some("default")
        );
    }
}
