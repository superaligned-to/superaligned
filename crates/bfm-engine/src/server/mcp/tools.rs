use std::sync::OnceLock;

use serde_json::Value;

use crate::server::routes::Need;

const TOOLS_JSON: &str = include_str!("tools.json");

pub fn tools() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| match serde_json::from_str::<Value>(TOOLS_JSON) {
        Ok(Value::Array(items)) => items,
        _ => Vec::new(),
    })
}

#[must_use]
pub fn find_tool(name: &str) -> Option<&'static Value> {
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
pub fn has_graph_arg(tool: &Value) -> bool {
    tool.get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key("graph"))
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
                tool.get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|d| !d.is_empty()),
                "{name} missing description"
            );
            assert!(
                tool.get("inputSchema")
                    .and_then(|s| s.get("type"))
                    .and_then(Value::as_str)
                    == Some("object"),
                "{name} inputSchema must be object"
            );
        }
    }

    #[test]
    fn structured_schemas_cover_batch_ops_ontology_import_and_list_where() {
        assert_eq!(tools().len(), 23);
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

        let import =
            find_tool("ontology_import").unwrap_or_else(|| panic!("ontology_import missing"));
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
}
