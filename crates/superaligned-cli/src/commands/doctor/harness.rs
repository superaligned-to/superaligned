use aclp_hooks::{ALL_HARNESSES, Edit, HookEnv, MANAGED, REGISTRY_VERSION, owns_command, plan};
use bfm_engine::core::compat::Env;
use serde_json::Value;

use crate::harness::aclp::plan_options;
use crate::harness::install::{registered_keys_in_raw, strip_jsonc};
use crate::harness::plan::{HARNESS_IDS, MCP_NAME, mcp_config_path_in};

fn hook_env_for(home: &str, env: &Env) -> HookEnv {
    let mut hook_env = HookEnv::with_paths(home, home);
    for (k, v) in env {
        hook_env.vars.insert(k.clone(), v.clone());
    }
    hook_env
}

fn json_has_owned_command(val: &Value, harness: &str) -> bool {
    match val {
        Value::String(s) => owns_command(s, harness),
        Value::Array(items) => items.iter().any(|v| json_has_owned_command(v, harness)),
        Value::Object(map) => map.values().any(|v| json_has_owned_command(v, harness)),
        _ => false,
    }
}

fn edit_present(edit: &Edit, harness: &str, raw: &str) -> bool {
    match edit {
        Edit::File(_) | Edit::Block(_) => raw.contains(MANAGED) || owns_command(raw, harness),
        Edit::Hooks(_) => {
            raw.contains(MANAGED)
                || owns_command(raw, harness)
                || serde_json::from_str::<Value>(&strip_jsonc(raw))
                    .ok()
                    .is_some_and(|v| json_has_owned_command(&v, harness))
        }
        Edit::Json(e) => serde_json::from_str::<Value>(&strip_jsonc(raw))
            .ok()
            .and_then(|v| {
                let mut cur = v.as_object()?;
                for seg in e.section.split('.').filter(|s| !s.is_empty()) {
                    cur = cur.get(seg)?.as_object()?;
                }
                cur.get(&e.key).cloned()
            })
            .is_some_and(|val| {
                if e.section == "plugins.entries" {
                    val.get("enabled").and_then(Value::as_bool) != Some(false)
                } else {
                    val.get("args")
                        .and_then(Value::as_array)
                        .is_some_and(|args| {
                            args.iter().any(|a| a.as_str() == Some("mcp"))
                                && args.iter().any(|a| a.as_str() == Some(harness))
                        })
                }
            }),
        Edit::Toml(e) => bfm_engine::core::toml_json::parse(raw)
            .ok()
            .and_then(|v| {
                let mut cur = v.as_object()?;
                for seg in &e.table {
                    cur = cur.get(seg)?.as_object()?;
                }
                Some(cur.clone())
            })
            .is_some_and(|tbl| {
                tbl.get("args")
                    .and_then(Value::as_array)
                    .is_some_and(|args| {
                        args.iter().any(|a| a.as_str() == Some("mcp"))
                            && args.iter().any(|a| a.as_str() == Some(harness))
                    })
            }),
        Edit::YamlList(e) => serde_yaml_ng::from_str::<Value>(raw)
            .ok()
            .and_then(|v| {
                let mut cur = v.as_object()?;
                for seg in e.section.split('.').filter(|s| !s.is_empty()) {
                    cur = cur.get(seg)?.as_object()?;
                }
                cur.get(&e.key)?.as_array().cloned()
            })
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str() == Some(e.item.as_str()))
            }),
    }
}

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

pub fn installed_aclp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, Vec<String>, bool)> {
    let hook_env = hook_env_for(home, env);
    let opts = plan_options();
    ALL_HARNESSES
        .iter()
        .filter_map(|&h| {
            let p = plan(h, &hook_env, &opts);
            let mut matched = Vec::new();
            for edit in &p.edits {
                let path = edit.path().to_string_lossy().into_owned();
                if let Some(raw) = read(&path)
                    && edit_present(edit, h.as_str(), &raw)
                {
                    matched.push(path);
                }
            }
            if matched.is_empty() {
                None
            } else {
                let partial = matched.len() < p.edits.len();
                Some((h.as_str(), matched, partial))
            }
        })
        .collect()
}

fn has_file_credential(
    cred_path: &str,
    server_name: &str,
    read: &dyn Fn(&str) -> Option<String>,
) -> bool {
    let Some(raw) = read(cred_path) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(encoded) = doc.get(server_name).and_then(Value::as_str) else {
        return false;
    };
    serde_json::from_str::<Value>(encoded)
        .ok()
        .and_then(|v| {
            v.get("accessToken")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
        })
        .unwrap_or(false)
}

fn format_scope(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) if s == "all" => "all harnesses".to_owned(),
        Some(Value::Array(items)) => {
            let names: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            if names.is_empty() {
                "no harnesses".to_owned()
            } else {
                names.join(", ")
            }
        }
        _ => "no harnesses".to_owned(),
    }
}

fn check_aclp_registry(
    hook_env: &HookEnv,
    has_aclp_hooks: bool,
    read: &dyn Fn(&str) -> Option<String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let reg_path = hook_env.registry_path().to_string_lossy().into_owned();
    let Some(raw) = read(&reg_path) else {
        if has_aclp_hooks {
            err.push(format!(
                "aclp registry: missing {reg_path} (run: superaligned connect <harness>)"
            ));
            return true;
        }
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        err.push(format!("aclp registry: invalid JSON in {reg_path}"));
        return true;
    };
    let version_ok =
        doc.get("version").and_then(Value::as_u64) == Some(u64::from(REGISTRY_VERSION));
    let Some(servers) = doc.get("servers").and_then(Value::as_array) else {
        err.push(format!("aclp registry: invalid schema in {reg_path}"));
        return true;
    };
    if !version_ok {
        err.push(format!("aclp registry: unsupported version in {reg_path}"));
        return true;
    }
    if servers.is_empty() {
        if has_aclp_hooks {
            err.push(format!(
                "aclp registry: no servers registered in {reg_path} (run: superaligned connect <harness>)"
            ));
            return true;
        }
        return false;
    }

    let cred_path = hook_env.credentials_path().to_string_lossy().into_owned();
    let mut failed = false;
    for srv in servers {
        let Some(obj) = srv.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(endpoint) = obj.get("endpoint").and_then(Value::as_str) else {
            continue;
        };
        let scope = format_scope(obj.get("harnesses"));
        out.push(format!(
            "aclp registry ({name}): {endpoint} ({scope}) in {reg_path}"
        ));
        if srv.pointer("/auth/type").and_then(Value::as_str) == Some("token")
            && !has_file_credential(&cred_path, name, read)
        {
            err.push(format!(
                "aclp registry ({name}): token auth configured but credential missing in {cred_path}"
            ));
            failed = true;
        }
    }
    failed
}

pub fn check_mcp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let found = installed(home, env, read);
    let aclp_found = installed_aclp(home, env, read);
    let hook_env = hook_env_for(home, env);
    let reg_failed = check_aclp_registry(&hook_env, !aclp_found.is_empty(), read, out, err);
    if found.is_empty() && aclp_found.is_empty() {
        err.push(format!(
            "mcp server: {MCP_NAME} is not registered with any harness. Run: superaligned connect claude-code"
        ));
        return true;
    }
    for (h, path, keys) in found {
        out.push(format!("mcp server ({h}): {} in {path}", keys.join(", ")));
    }
    for (h, paths, partial) in aclp_found {
        let label = if partial {
            format!("aclp hook ({h}, partial)")
        } else {
            format!("aclp hook ({h})")
        };
        out.push(format!("{label}: {}", paths.join(", ")));
    }
    reg_failed
}
