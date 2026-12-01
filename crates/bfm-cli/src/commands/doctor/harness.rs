use bfm_engine::core::compat::Env;

use crate::harness::install::is_registered_in_raw;
use crate::harness::plan::{HARNESS_IDS, MCP_NAME, mcp_config_path_in};

pub fn installed(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    HARNESS_IDS
        .iter()
        .filter_map(|h| {
            let path = mcp_config_path_in(h, home, env);
            let raw = read(&path)?;
            is_registered_in_raw(h, &raw).then_some((*h, path))
        })
        .collect()
}

pub fn check_mcp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let found = installed(home, env, read);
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
