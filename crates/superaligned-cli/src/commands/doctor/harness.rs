use aclp_hooks::{
    ALL_HARNESSES, Edit, HarnessId, HookEnv, MANAGED, REGISTRY_VERSION, Support, VERSION,
    adapter_for, has_legacy_command, owns_command, plan,
};
use serde_json::Value;
use superaligned_engine::core::compat::Env;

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
                if e.section == "plugins.entries" && e.key == "aclp" {
                    cur.get(&e.key).or_else(|| cur.get("superaligned")).cloned()
                } else {
                    cur.get(&e.key).cloned()
                }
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
        Edit::Toml(e) => superaligned_engine::core::toml_json::parse(raw)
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

fn openclaw_native_superaligned_ready(raw: &str) -> bool {
    let Ok(doc) = serde_json::from_str::<Value>(&strip_jsonc(raw)) else {
        return false;
    };
    let entry_enabled = doc
        .pointer("/plugins/entries/superaligned")
        .is_some_and(|v| v.get("enabled").and_then(Value::as_bool) != Some(false));
    let slot_active =
        doc.pointer("/plugins/slots/memory").and_then(Value::as_str) == Some("superaligned");
    entry_enabled || (slot_active && doc.pointer("/plugins/entries/superaligned").is_none())
}

pub fn installed_aclp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, Vec<String>, bool)> {
    let hook_env = hook_env_for(home, env);
    let opts = plan_options(&hook_env);
    ALL_HARNESSES
        .iter()
        .filter_map(|&h| {
            if h == HarnessId::Openclaw {
                let openclaw_cfg = hook_env
                    .home
                    .join(".openclaw")
                    .join("openclaw.json")
                    .to_string_lossy()
                    .into_owned();
                if read(&openclaw_cfg).is_some_and(|raw| openclaw_native_superaligned_ready(&raw)) {
                    return Some((h.as_str(), vec![openclaw_cfg], false));
                }
            }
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

pub(crate) fn missing_aclp_hooks_from(
    found: &[(&'static str, String, Vec<String>)],
    aclp_found: &[(&'static str, Vec<String>, bool)],
) -> Vec<String> {
    found
        .iter()
        .filter_map(|(h, _, _)| {
            let hid = HarnessId::parse(h)?;
            if adapter_for(hid).support() == Support::Mcp {
                return None;
            }
            let has_complete_hook = aclp_found
                .iter()
                .any(|(ah, _, partial)| ah == h && !*partial);
            (!has_complete_hook).then(|| (*h).to_owned())
        })
        .collect()
}

pub(crate) fn missing_aclp_hooks(home: &str, env: &Env) -> Vec<String> {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let found = installed(home, env, &read);
    let aclp_found = installed_aclp(home, env, &read);
    missing_aclp_hooks_from(&found, &aclp_found)
}

fn server_covers_harness(obj: &serde_json::Map<String, Value>, harness: &str) -> bool {
    match obj.get("harnesses") {
        Some(Value::String(s)) => s == "all" || s == "*",
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s == harness || s == "all" || s == "*"),
        _ => false,
    }
}

fn check_aclp_registry(
    hook_env: &HookEnv,
    aclp_harnesses: &[&str],
    read: &dyn Fn(&str) -> Option<String>,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let has_aclp_hooks = !aclp_harnesses.is_empty();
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
    let mut valid_servers: Vec<&serde_json::Map<String, Value>> = Vec::new();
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
        valid_servers.push(obj);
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
    out.push(format!(
        "aclp hook log: {}",
        hook_env.hook_log_path().to_string_lossy()
    ));
    for &h in aclp_harnesses {
        let covered = valid_servers
            .iter()
            .any(|obj| server_covers_harness(obj, h));
        if !covered {
            out.push(format!(
                "warning: aclp hook ({h}) is not covered by any server in {reg_path} (run: superaligned connect {h})"
            ));
        }
    }
    failed
}

fn openclaw_aclp_conflict_warning(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let hook_env = hook_env_for(home, env);
    let openclaw_dir = hook_env.home.join(".openclaw");
    let openclaw_cfg = openclaw_dir
        .join("openclaw.json")
        .to_string_lossy()
        .into_owned();
    let raw = read(&openclaw_cfg)?;
    if !openclaw_native_superaligned_ready(&raw) {
        return None;
    }
    let doc = serde_json::from_str::<Value>(&strip_jsonc(&raw)).ok()?;
    let has_aclp_entry = doc
        .pointer("/plugins/entries/aclp")
        .is_some_and(|v| v.get("enabled").and_then(Value::as_bool) != Some(false));
    let aclp_ext_dir = openclaw_dir.join("extensions").join("aclp");
    let aclp_ext_str = aclp_ext_dir.to_string_lossy().into_owned();
    let has_aclp_dir = dir_exists(&aclp_ext_str)
        || ["index.js", "openclaw.plugin.json", "package.json"]
            .iter()
            .any(|file| read(&aclp_ext_dir.join(file).to_string_lossy()).is_some());
    let mut conflicts = Vec::new();
    if has_aclp_entry {
        conflicts.push(format!("plugins.entries.aclp in {openclaw_cfg}"));
    }
    if has_aclp_dir {
        conflicts.push(aclp_ext_str);
    }
    (!conflicts.is_empty()).then(|| {
        format!(
            "warning: openclaw has native @superaligned/openclaw enabled alongside legacy aclp extension ({}); remove the duplicate aclp extension so tools/hooks do not double-register",
            conflicts.join(" and ")
        )
    })
}

pub fn check_mcp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let found = installed(home, env, read);
    let aclp_found = installed_aclp(home, env, read);
    let aclp_harnesses: Vec<&str> = aclp_found.iter().map(|(h, _, _)| *h).collect();
    let hook_env = hook_env_for(home, env);
    let reg_failed = check_aclp_registry(&hook_env, &aclp_harnesses, read, out, err);
    if found.is_empty() && aclp_found.is_empty() {
        err.push(format!(
            "mcp server: {MCP_NAME} is not registered with any harness. Run: superaligned connect claude-code"
        ));
        return true;
    }
    let missing_hooks = missing_aclp_hooks_from(&found, &aclp_found);
    let legacy_hook_configs = legacy_hook_configs(&aclp_found, read);
    let instr_found = crate::harness::instructions::installed(home, env, read);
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
    for (h, path) in instr_found {
        out.push(format!("instructions ({h}): {path}"));
    }
    for h in missing_hooks {
        out.push(format!(
            "warning: mcp server ({h}) has no aclp hook installed (run: superaligned connect {h})"
        ));
    }
    for (h, paths) in legacy_hook_configs {
        out.push(format!(
            "warning: aclp hook ({h}) still uses a legacy command in {} (run: superaligned connect {h})",
            paths.join(", ")
        ));
    }
    if let Some(conflict) = openclaw_aclp_conflict_warning(home, env, read, dir_exists) {
        out.push(conflict);
    }
    reg_failed
}

fn legacy_hook_configs(
    aclp_found: &[(&'static str, Vec<String>, bool)],
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, Vec<String>)> {
    aclp_found
        .iter()
        .filter_map(|(h, paths, _)| {
            let legacy: Vec<String> = paths
                .iter()
                .filter(|p| read(p).is_some_and(|raw| has_legacy_command(&raw, h)))
                .cloned()
                .collect();
            (!legacy.is_empty()).then_some((*h, legacy))
        })
        .collect()
}

fn only_native_openclaw(home: &str, env: &Env, read: &dyn Fn(&str) -> Option<String>) -> bool {
    let cfg = hook_env_for(home, env)
        .home
        .join(".openclaw")
        .join("openclaw.json")
        .to_string_lossy()
        .into_owned();
    read(&cfg).is_some_and(|raw| openclaw_native_superaligned_ready(&raw))
        && installed_aclp(home, env, read)
            .iter()
            .all(|(h, _, _)| *h == HarnessId::Openclaw.as_str())
}

pub fn check_hook_binary(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    hook_version: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
    out: &mut Vec<String>,
) {
    let hook_env = hook_env_for(home, env);
    let stable = hook_env.hook_binary_path().to_string_lossy().into_owned();
    match hook_version(&stable) {
        Some(line) => {
            let installed = line.trim().trim_start_matches("aclp-hook ").to_owned();
            if installed == VERSION {
                out.push(format!("aclp hook binary: {installed} in {stable}"));
            } else {
                out.push(format!(
                    "warning: aclp hook binary is {installed} but this superaligned is {VERSION} (run: superaligned update)"
                ));
            }
        }
        None if only_native_openclaw(home, env, read) => {}
        None => out.push(format!(
            "warning: aclp hook binary not found or not runnable at {stable} (run: superaligned connect <harness>)"
        )),
    }
    let runtime = hook_env
        .config_dir()
        .join("runtime")
        .to_string_lossy()
        .into_owned();
    if dir_exists(&runtime) {
        out.push(format!(
            "warning: legacy aclp runtime directory {runtime} is no longer used and can be deleted"
        ));
    }
}
