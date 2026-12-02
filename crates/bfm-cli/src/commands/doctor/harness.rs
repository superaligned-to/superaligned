use bfm_engine::core::compat::Env;

use crate::harness::install::registered_keys_in_raw;
use crate::harness::plan::{HARNESS_IDS, MCP_NAME, mcp_config_path_in};

pub fn installed(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String, Vec<String>)> {
    HARNESS_IDS
        .iter()
        .filter_map(|h| {
            let path = mcp_config_path_in(h, home, env);
            let raw = read(&path)?;
            let keys = registered_keys_in_raw(h, &raw);
            (!keys.is_empty()).then_some((*h, path, keys))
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
            "mcp server: {MCP_NAME} is not registered with any harness. Run: superaligned connect claude-code"
        ));
        return true;
    }
    for (h, path, keys) in found {
        out.push(format!("mcp server ({h}): {} in {path}", keys.join(", ")));
    }
    false
}
