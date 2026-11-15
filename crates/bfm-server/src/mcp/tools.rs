use std::sync::OnceLock;

use serde_json::Value;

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

#[must_use]
pub fn is_admin_only(tool: &Value) -> bool {
    tool.get("adminOnly").and_then(Value::as_bool) == Some(true)
}

#[must_use]
pub fn known_args(tool: &Value) -> Vec<&str> {
    tool.get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object)
        .map(|p| p.iter().map(|(k, _)| k.as_str()).collect())
        .unwrap_or_default()
}
