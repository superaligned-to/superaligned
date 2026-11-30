use serde_json::Value;

use crate::harness::install::{is_current_mcp_client, servers_at};
use crate::harness::plan::{HARNESS_IDS, MCP_NAME, mcp_config_path, mcp_key};

pub fn installed(home: &str, read: &dyn Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    HARNESS_IDS
        .iter()
        .filter_map(|h| {
            let path = mcp_config_path(h, home);
            let raw = read(&path)?;
            let doc: Value = if *h == "codex" {
                bfm_engine::core::toml_json::parse(&raw).ok()?
            } else {
                serde_json::from_str(&crate::harness::install::strip_jsonc(&raw)).ok()?
            };
            let servers = servers_at(doc.as_object()?, mcp_key(h))?;
            servers
                .values()
                .any(is_current_mcp_client)
                .then_some((*h, path))
        })
        .collect()
}

pub fn check_mcp(
    home: &str,
    read: &dyn Fn(&str) -> Option<String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let found = installed(home, read);
    if found.is_empty() {
        err.push(format!(
            "mcp server: {MCP_NAME} is not registered with any harness. Run: bfm install claude-code"
        ));
        return true;
    }
    for (h, path) in found {
        out.push(format!("mcp server ({h}): {MCP_NAME} in {path}"));
    }
    false
}
