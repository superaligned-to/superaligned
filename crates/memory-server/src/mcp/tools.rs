use std::sync::OnceLock;

use memory_core::js_json::JsonValue;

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

pub fn tools() -> &'static [JsonValue] {
    static TOOLS: OnceLock<Vec<JsonValue>> = OnceLock::new();
    TOOLS.get_or_init(|| match JsonValue::from_json_str(TOOLS_JSON) {
        Ok(JsonValue::Array(items)) => items,
        _ => Vec::new(),
    })
}

#[must_use]
pub fn find_tool(name: &str) -> Option<&'static JsonValue> {
    tools()
        .iter()
        .find(|t| t.get("name").and_then(JsonValue::as_str) == Some(name))
}

#[must_use]
pub fn is_admin_only(tool: &JsonValue) -> bool {
    tool.get("adminOnly").and_then(JsonValue::as_bool) == Some(true)
}

#[must_use]
pub fn known_args(tool: &JsonValue) -> Vec<&str> {
    tool.get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(JsonValue::as_object)
        .map(|p| p.iter().map(|(k, _)| k.as_str()).collect())
        .unwrap_or_default()
}
