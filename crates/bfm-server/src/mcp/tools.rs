use std::sync::OnceLock;

use serde_json::Value;

use crate::routes::Need;

const TOOLS_JSON: &str = include_str!("tools.json");

pub const LIST_PAGE_MAX: usize = 50;
pub const LIST_ROW_BUDGET: usize = 500;
pub const LIST_BUDGET_WINDOW_MS: u64 = 60_000;
pub const GET_MANY_MAX: usize = 50;

pub const COUNT_GROUPINGS: [&str; 8] = [
    "category",
    "entityRef",
    "source",
    "tag",
    "subject",
    "threadId",
    "day",
    "week",
];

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

/// What a caller must hold to call `tool`: the `scope` every entry of
/// `tools.json` declares. `None` means the entry declares none it can parse,
/// and such a tool is refused.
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

/// Whether `tool` accepts a `graph` argument selecting a target graph rather
/// than operating solely on the caller's default graph.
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
}
