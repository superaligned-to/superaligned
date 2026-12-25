use std::sync::OnceLock;

use serde_json::Value;

use crate::server::routes::Need;

pub const MEMORY_READ_ONLY_ENV: &str = "SUPERALIGNED_MEMORY_READ_ONLY";

const TOOLS_JSON: &str = include_str!("tools.json");

#[must_use]
pub fn is_read_only_value(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true")
}

#[must_use]
pub fn is_memory_read_only_env() -> bool {
    std::env::var(MEMORY_READ_ONLY_ENV)
        .ok()
        .is_some_and(|val| is_read_only_value(&val))
}

#[must_use]
pub fn is_read_only_tool(tool: &Value) -> bool {
    tool.get("annotations")
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[must_use]
pub fn is_read_only_tool_name(name: &str) -> bool {
    find_tool(name).is_some_and(is_read_only_tool)
}

#[must_use]
pub fn read_only_tool_message(tool_name: &str) -> String {
    format!(
        "memory is in read-only mode ({MEMORY_READ_ONLY_ENV}=1): tool \"{tool_name}\" is disabled"
    )
}

pub fn tools() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| match serde_json::from_str::<Value>(TOOLS_JSON) {
        Ok(Value::Array(items)) => items,
        _ => Vec::new(),
    })
}

const OLD_NAMES: [(&str, &str); 3] = [
    ("ontology_get", "schema_get"),
    ("ontology_bind", "schema_bind"),
    ("ontology_import", "schema_import"),
];

#[must_use]
pub fn find_tool(name: &str) -> Option<&'static Value> {
    let name = OLD_NAMES
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, new)| *new);
    tools()
        .iter()
        .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
}

#[must_use]
pub fn need_of(tool: &Value) -> Option<Need> {
    tool.get("scope")
        .and_then(Value::as_str)
        .and_then(Need::parse)
}

#[must_use]
pub fn known_args(tool: &Value) -> Vec<&str> {
    tool.get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .map(|p| p.iter().map(|(k, _)| k.as_str()).collect())
        .unwrap_or_default()
}

#[must_use]
pub fn accepts_arg(tool: &Value, arg: &str) -> bool {
    let known = known_args(tool);
    known.contains(&arg) || (arg == "ontology" && known.contains(&"schema"))
}

#[must_use]
pub fn has_graph_arg(tool: &Value) -> bool {
    tool.get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key("graph"))
}

#[must_use]
pub fn public_tool(tool: &Value) -> Value {
    let Some(obj) = tool.as_object() else {
        return tool.clone();
    };
    let mut cleaned = obj.clone();
    cleaned.remove("scope");
    Value::Object(cleaned)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_tool_declares_the_scope_it_needs() {
        assert!(!tools().is_empty());
        let mut names = HashSet::new();
        for tool in tools() {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("tool missing name: {tool}"));
            assert!(names.insert(name), "duplicate tool name: {name}");
            assert!(need_of(tool).is_some(), "{tool}");
            assert!(
                tool.get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.is_empty()),
                "{name} missing title"
            );
            assert!(
                tool.get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|d| !d.is_empty()),
                "{name} missing description"
            );
            let ann = tool
                .get("annotations")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("{name} missing annotations"));
            for flag in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    ann.get(flag).and_then(Value::as_bool).is_some(),
                    "{name} missing boolean annotation {flag}"
                );
            }
            assert!(
                public_tool(tool).get("scope").is_none(),
                "{name} public_tool must strip internal scope"
            );
            assert!(
                tool.get("inputSchema")
                    .and_then(|s| s.get("type"))
                    .and_then(Value::as_str)
                    == Some("object"),
                "{name} inputSchema must be object"
            );
        }
        assert_eq!(
            find_tool("recall").and_then(|t| t["annotations"]["readOnlyHint"].as_bool()),
            Some(true)
        );
        assert_eq!(
            find_tool("forget").and_then(|t| t["annotations"]["destructiveHint"].as_bool()),
            Some(true)
        );
    }

    #[test]
    fn structured_schemas_cover_batch_ops_schema_import_and_list_where() {
        assert_eq!(tools().len(), 26);
        assert!(find_tool("graph_rename").is_some());
        assert!(find_tool("playbook_report").is_some());
        assert!(find_tool("emit_event").is_some());
        let batch = find_tool("batch").unwrap_or_else(|| panic!("batch missing"));
        let variants = batch["inputSchema"]["properties"]["operations"]["items"]["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("batch operations.items.oneOf missing"));
        let ops: HashSet<&str> = variants
            .iter()
            .filter_map(|v| v["properties"]["op"]["const"].as_str())
            .collect();
        for expected in [
            "write",
            "retract",
            "add_links",
            "update_attributes",
            "add_node",
            "set_node",
            "close_node",
            "add_edge",
            "set_edge",
            "close_edge",
        ] {
            assert!(ops.contains(expected), "missing op schema: {expected}");
        }

        let import = find_tool("schema_import").unwrap_or_else(|| panic!("schema_import missing"));
        assert_eq!(
            import["inputSchema"]["properties"]["node_types"]["items"]["type"].as_str(),
            Some("object")
        );
        assert_eq!(
            import["inputSchema"]["properties"]["edge_types"]["items"]["type"].as_str(),
            Some("object")
        );

        let list = find_tool("list").unwrap_or_else(|| panic!("list missing"));
        let where_props = &list["inputSchema"]["properties"]["where"]["additionalProperties"]["oneOf"]
            [0]["properties"];
        for op in [
            "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$exists", "$prefix",
        ] {
            assert!(where_props.get(op).is_some(), "missing where operator {op}");
        }

        for retired in [
            "recall_run",
            "graph_apply",
            "graph_search_lexical",
            "graph_node_erase",
            "graph_nodes_list",
            "graph_node_get",
            "graph_edges_list",
            "graph_edge_get",
            "graph_query",
            "graph_traverse",
            "graph_ontology_get",
            "graph_ontology_bind",
            "graph_ontology_import",
        ] {
            assert!(
                find_tool(retired).is_none(),
                "retired tool still exposed: {retired}"
            );
        }
    }

    #[test]
    fn old_ontology_names_find_the_schema_tools_and_are_not_listed() {
        assert!(!TOOLS_JSON.to_lowercase().contains("ontolog"));
        for (old, new) in OLD_NAMES {
            let tool = find_tool(old).unwrap_or_else(|| panic!("{old}"));
            assert_eq!(tool["name"], new);
            assert_eq!(is_read_only_tool_name(old), is_read_only_tool_name(new));
        }
        for name in ["graph_create", "schema_bind"] {
            let tool = find_tool(name).unwrap_or_else(|| panic!("{name}"));
            assert!(!known_args(tool).contains(&"ontology"), "{name}");
            assert!(accepts_arg(tool, "schema"), "{name}");
            assert!(accepts_arg(tool, "ontology"), "{name}");
            assert!(!accepts_arg(tool, "ontologies"), "{name}");
        }
        let recall = find_tool("recall").unwrap_or_else(|| panic!("recall"));
        assert!(!accepts_arg(recall, "ontology"));
    }

    #[test]
    fn read_only_helpers_match_env_values_and_read_only_tool_allowlist() {
        for truthy in ["1", "true", "TRUE", " True ", " 1 "] {
            assert!(is_read_only_value(truthy), "{truthy:?}");
        }
        for falsy in ["", "0", "false", "FALSE", "no", "2", "yes"] {
            assert!(!is_read_only_value(falsy), "{falsy:?}");
        }
        let allowed = [
            "recall",
            "search",
            "get",
            "list",
            "neighbors",
            "graph_list",
            "graph_get",
            "graph_stats",
            "schema_get",
        ];
        let blocked = [
            "remember",
            "correct",
            "forget",
            "retract",
            "update",
            "batch",
            "link",
            "entity_create",
            "entity_close",
            "graph_create",
            "graph_delete",
            "graph_gc",
            "graph_rename",
            "schema_import",
            "schema_bind",
            "playbook_report",
            "emit_event",
        ];
        assert_eq!(allowed.len() + blocked.len(), tools().len());
        for name in allowed {
            assert!(is_read_only_tool_name(name), "{name} should be read-only");
        }
        for name in blocked {
            assert!(
                !is_read_only_tool_name(name),
                "{name} should be blocked in read-only mode"
            );
        }
        assert!(!is_read_only_tool_name("unknown_tool"));
    }
}
