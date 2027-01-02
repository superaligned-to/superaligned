use std::collections::BTreeMap;
use std::fmt;

use aclp_hooks::{
    ALL_HARNESSES, Edit, HarnessId, HookEnv, MANAGED, REGISTRY_VERSION, Support, VERSION,
    adapter_for, has_legacy_command, owns_command, plan,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use superaligned_engine::core::compat::Env;

use super::DoctorCheck;
use crate::harness::aclp::{json_has_owned_command, plan_options};
use crate::harness::install::{
    http_mcp_url, mcp_bearer_token, registered_in_raw, registered_keys_in_raw, strip_jsonc,
};
use crate::harness::plan::{HARNESS_IDS, MCP_NAME, mcp_config_path_in};

const HOOK_LOG_WINDOW_HOURS: i64 = 24;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RemoteMcpEndpoint {
    pub url: String,
    pub bearer_token: Option<String>,
    pub harnesses: Vec<&'static str>,
}

impl fmt::Debug for RemoteMcpEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteMcpEndpoint")
            .field("url", &super::sanitize_url_for_display(&self.url))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("harnesses", &self.harnesses)
            .finish()
    }
}

pub(crate) fn is_hook_harness(harness: &str) -> bool {
    HarnessId::parse(harness).is_some_and(|hid| {
        hid != HarnessId::Openclaw
            && matches!(
                adapter_for(hid).support(),
                Support::Lifecycle | Support::Observe
            )
    })
}

fn hook_env_for(home: &str, env: &Env) -> HookEnv {
    let mut hook_env = HookEnv::with_paths(home, home);
    for (k, v) in env {
        hook_env.vars.insert(k.clone(), v.clone());
    }
    hook_env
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
        Some(Value::String(s)) if s == "all" => "all agents".to_owned(),
        Some(Value::Array(items)) => {
            let names: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            if names.is_empty() {
                "no agents".to_owned()
            } else {
                names.join(", ")
            }
        }
        _ => "no agents".to_owned(),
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
    checks: &mut Vec<DoctorCheck>,
) -> bool {
    let push_ok = |out: &mut Vec<String>, checks: &mut Vec<DoctorCheck>, msg: String| {
        checks.push(DoctorCheck::new("aclp_registry", "ok", None, msg.clone()));
        out.push(msg);
    };
    let push_err = |err: &mut Vec<String>, checks: &mut Vec<DoctorCheck>, msg: String| {
        checks.push(DoctorCheck::new("aclp_registry", "fail", None, msg.clone()));
        err.push(msg);
    };
    let has_aclp_hooks = !aclp_harnesses.is_empty();
    let reg_path = hook_env.registry_path().to_string_lossy().into_owned();
    let Some(raw) = read(&reg_path) else {
        if has_aclp_hooks {
            push_err(
                err,
                checks,
                format!("aclp registry: missing {reg_path} (run: superaligned connect <agent>)"),
            );
            return true;
        }
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        push_err(
            err,
            checks,
            format!("aclp registry: invalid JSON in {reg_path}"),
        );
        return true;
    };
    let version_ok =
        doc.get("version").and_then(Value::as_u64) == Some(u64::from(REGISTRY_VERSION));
    let Some(servers) = doc.get("servers").and_then(Value::as_array) else {
        push_err(
            err,
            checks,
            format!("aclp registry: invalid schema in {reg_path}"),
        );
        return true;
    };
    if !version_ok {
        push_err(
            err,
            checks,
            format!("aclp registry: unsupported version in {reg_path}"),
        );
        return true;
    }
    if servers.is_empty() {
        if has_aclp_hooks {
            push_err(
                err,
                checks,
                format!(
                    "aclp registry: no servers registered in {reg_path} (run: superaligned connect <agent>)"
                ),
            );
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
        push_ok(
            out,
            checks,
            format!("aclp registry ({name}): {endpoint} ({scope}) in {reg_path}"),
        );
        if srv.pointer("/auth/type").and_then(Value::as_str) == Some("token")
            && !has_file_credential(&cred_path, name, read)
        {
            push_err(
                err,
                checks,
                format!(
                    "aclp registry ({name}): token auth configured but credential missing in {cred_path}"
                ),
            );
            failed = true;
        }
    }
    let hook_log_line = format!(
        "aclp hook log: {}",
        hook_env.hook_log_path().to_string_lossy()
    );
    checks.push(DoctorCheck::new(
        "hook_log",
        "ok",
        None,
        hook_log_line.clone(),
    ));
    out.push(hook_log_line);
    for &h in aclp_harnesses {
        let covered = valid_servers
            .iter()
            .any(|obj| server_covers_harness(obj, h));
        if !covered {
            let msg = format!(
                "warning: aclp hook ({h}) is not covered by any server in {reg_path} (run: superaligned connect {h})"
            );
            checks.push(DoctorCheck::new(
                "aclp_registry",
                "warn",
                Some(h),
                msg.clone(),
            ));
            out.push(msg);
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

pub(crate) fn remote_mcp_endpoints(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<RemoteMcpEndpoint> {
    let mut grouped: BTreeMap<(String, Option<String>), Vec<&'static str>> = BTreeMap::new();
    for &h in &HARNESS_IDS {
        let path = mcp_config_path_in(h, home, env);
        let Some(raw) = read(&path) else {
            continue;
        };
        for (_, entry) in registered_in_raw(h, &raw) {
            let Some(url) = http_mcp_url(&entry) else {
                continue;
            };
            let key = (url.to_string(), mcp_bearer_token(&entry));
            let list = grouped.entry(key).or_default();
            if !list.contains(&h) {
                list.push(h);
            }
        }
    }
    grouped
        .into_iter()
        .map(|((url, bearer_token), harnesses)| RemoteMcpEndpoint {
            url,
            bearer_token,
            harnesses,
        })
        .collect()
}

pub(crate) fn missing_mcp_harnesses_from(
    found: &[(&'static str, String, Vec<String>)],
    aclp_found: &[(&'static str, Vec<String>, bool)],
    home: &str,
    env: &Env,
) -> Vec<(&'static str, String)> {
    aclp_found
        .iter()
        .filter_map(|(h, _, _)| {
            if !is_hook_harness(h) || !HARNESS_IDS.contains(h) {
                return None;
            }
            if found.iter().any(|(fh, _, _)| fh == h) {
                return None;
            }
            Some((*h, mcp_config_path_in(h, home, env)))
        })
        .collect()
}

pub(crate) fn stale_instructions_checks(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<DoctorCheck> {
    crate::harness::instructions::stale_installed(home, env, read)
        .into_iter()
        .map(|s| {
            DoctorCheck::new(
                "stale_rules",
                "warn",
                Some(s.harness),
                format!(
                    "warning: stale managed {} ({}) at {} (run: superaligned doctor --fix)",
                    s.kind, s.harness, s.path
                ),
            )
        })
        .collect()
}

fn codex_hooks_enabled_in_raw(raw: &str) -> bool {
    let Ok(doc) = superaligned_engine::core::toml_json::parse(raw) else {
        return false;
    };
    match doc.pointer("/features/hooks") {
        Some(val) => val.as_bool() == Some(true),
        None => {
            doc.pointer("/features/codex_hooks")
                .and_then(Value::as_bool)
                == Some(true)
        }
    }
}

pub(crate) fn codex_hooks_feature_check(
    home: &str,
    env: &Env,
    aclp_found: &[(&'static str, Vec<String>, bool)],
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<DoctorCheck> {
    if !aclp_found
        .iter()
        .any(|(h, _, _)| *h == HarnessId::Codex.as_str())
    {
        return None;
    }
    let codex_cfg = mcp_config_path_in("codex", home, env);
    let enabled = read(&codex_cfg).is_some_and(|raw| codex_hooks_enabled_in_raw(&raw));
    (!enabled).then(|| {
        DoctorCheck::new(
            "codex_hooks_feature",
            "warn",
            Some("codex"),
            format!(
                "warning: codex hook feature is disabled or missing ([features] hooks = true) in {codex_cfg} (run: superaligned doctor --fix or codex features enable hooks)"
            ),
        )
    })
}

fn hook_log_checks(
    hook_env: &HookEnv,
    aclp_found: &[(&'static str, Vec<String>, bool)],
    read: &dyn Fn(&str) -> Option<String>,
    now: DateTime<Utc>,
) -> Vec<DoctorCheck> {
    let log_path = hook_env.hook_log_path().to_string_lossy().into_owned();
    let log_content = read(&log_path);
    let log_exists = log_content.is_some();
    let raw = log_content.as_deref().unwrap_or("");
    let cutoff = now - Duration::hours(HOOK_LOG_WINDOW_HOURS);
    let mut stats: BTreeMap<String, (usize, usize, Option<String>)> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(harness) = entry.get("harness").and_then(Value::as_str) else {
            continue;
        };
        let slot = stats.entry(harness.to_owned()).or_insert((0, 0, None));
        slot.0 += 1;
        let is_recent = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .is_some_and(|dt| dt.to_utc() >= cutoff);
        if !is_recent {
            continue;
        }
        let outcome = entry
            .get("outcome")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let err_msg = entry
            .get("error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let is_error = matches!(outcome.to_ascii_lowercase().as_str(), "failed" | "error")
            || err_msg.is_some();
        if is_error {
            slot.1 += 1;
            if let Some(msg) = err_msg {
                slot.2 = Some(msg.to_owned());
            }
        }
    }

    let mut out = Vec::new();
    for (h, _, _) in aclp_found {
        if !is_hook_harness(h) {
            continue;
        }
        match stats.get(*h) {
            None | Some((0, _, _)) => {
                let msg = if log_exists {
                    format!(
                        "warning: aclp hook ({h}) has 0 events in {log_path} (check hook config or restart {h})"
                    )
                } else {
                    format!(
                        "warning: aclp hook ({h}) has 0 events ({log_path} does not exist yet; check hook config or restart {h})"
                    )
                };
                out.push(DoctorCheck::new("hook_log", "warn", Some(*h), msg));
            }
            Some((_, recent_errors, last_err)) if *recent_errors > 0 => {
                let mut msg = format!(
                    "warning: aclp hook ({h}) had {recent_errors} failure(s) in the last 24h in {log_path}"
                );
                if let Some(err) = last_err {
                    msg.push_str(&format!("; last: {err}"));
                }
                out.push(DoctorCheck::new("hook_log", "warn", Some(*h), msg));
            }
            Some(_) => {}
        }
    }
    out
}

pub fn check_mcp(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
    out: &mut Vec<String>,
    err: &mut Vec<String>,
) -> bool {
    let mut sink = super::DoctorOutput::new();
    let failed = check_mcp_at_structured(home, env, read, dir_exists, Utc::now(), &mut sink);
    out.extend(sink.out);
    err.extend(sink.err);
    failed
}

pub(super) fn check_mcp_at_structured(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
    now: DateTime<Utc>,
    sink: &mut super::DoctorOutput,
) -> bool {
    let out = &mut sink.out;
    let err = &mut sink.err;
    let checks = &mut sink.checks;
    let found = installed(home, env, read);
    let aclp_found = installed_aclp(home, env, read);
    let aclp_harnesses: Vec<&str> = aclp_found.iter().map(|(h, _, _)| *h).collect();
    let hook_env = hook_env_for(home, env);
    let reg_failed = check_aclp_registry(&hook_env, &aclp_harnesses, read, out, err, checks);
    if found.is_empty() && aclp_found.is_empty() {
        let msg = format!(
            "mcp server: {MCP_NAME} is not registered with any agent. Run: superaligned connect claude-code"
        );
        checks.push(DoctorCheck::new("mcp_server", "fail", None, msg.clone()));
        err.push(msg);
        return true;
    }
    let missing_mcp = missing_mcp_harnesses_from(&found, &aclp_found, home, env);
    let missing_hooks = missing_aclp_hooks_from(&found, &aclp_found);
    let legacy_hook_configs = legacy_hook_configs(&aclp_found, read);
    let instr_found = crate::harness::instructions::installed(home, env, read);
    let stale_checks = stale_instructions_checks(home, env, read);
    let codex_hook_check = codex_hooks_feature_check(home, env, &aclp_found, read);
    let log_checks = hook_log_checks(&hook_env, &aclp_found, read, now);
    for (h, path, keys) in found {
        let msg = format!("mcp server ({h}): {} in {path}", keys.join(", "));
        checks.push(DoctorCheck::new("mcp_server", "ok", Some(h), msg.clone()));
        out.push(msg);
    }
    for (h, paths, partial) in aclp_found {
        let label = if partial {
            format!("aclp hook ({h}, partial)")
        } else {
            format!("aclp hook ({h})")
        };
        let msg = format!("{label}: {}", paths.join(", "));
        checks.push(DoctorCheck::new("aclp_hook", "ok", Some(h), msg.clone()));
        out.push(msg);
    }
    for (h, path) in instr_found {
        let msg = format!("instructions ({h}): {path}");
        checks.push(DoctorCheck::new("instructions", "ok", Some(h), msg.clone()));
        out.push(msg);
    }
    let missing_mcp_failed = !missing_mcp.is_empty();
    for (h, path) in missing_mcp {
        let msg = format!(
            "mcp server ({h}): missing matching MCP entry in {path} (run: superaligned doctor --fix or superaligned connect {h})"
        );
        checks.push(DoctorCheck::new(
            "mcp_missing",
            "fail",
            Some(h),
            msg.clone(),
        ));
        err.push(msg);
    }
    for h in missing_hooks {
        let msg = format!(
            "warning: mcp server ({h}) has no aclp hook installed (run: superaligned connect {h})"
        );
        checks.push(DoctorCheck::new(
            "mcp_server",
            "warn",
            Some(h.as_str()),
            msg.clone(),
        ));
        out.push(msg);
    }
    for (h, paths) in legacy_hook_configs {
        let msg = format!(
            "warning: aclp hook ({h}) still uses a legacy command in {} (run: superaligned connect {h})",
            paths.join(", ")
        );
        checks.push(DoctorCheck::new("aclp_hook", "warn", Some(h), msg.clone()));
        out.push(msg);
    }
    for c in stale_checks {
        out.push(c.message.clone());
        checks.push(c);
    }
    if let Some(c) = codex_hook_check {
        out.push(c.message.clone());
        checks.push(c);
    }
    for c in log_checks {
        out.push(c.message.clone());
        checks.push(c);
    }
    if let Some(conflict) = openclaw_aclp_conflict_warning(home, env, read, dir_exists) {
        checks.push(DoctorCheck::new(
            "aclp_hook",
            "warn",
            Some("openclaw"),
            conflict.clone(),
        ));
        out.push(conflict);
    }
    reg_failed || missing_mcp_failed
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
    let mut sink = super::DoctorOutput::new();
    check_hook_binary_structured(home, env, read, hook_version, dir_exists, &mut sink);
    out.extend(sink.out);
}

pub(super) fn check_hook_binary_structured(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
    hook_version: &dyn Fn(&str) -> Option<String>,
    dir_exists: &dyn Fn(&str) -> bool,
    sink: &mut super::DoctorOutput,
) {
    let out = &mut sink.out;
    let checks = &mut sink.checks;
    let hook_env = hook_env_for(home, env);
    let stable = hook_env.hook_binary_path().to_string_lossy().into_owned();
    match hook_version(&stable) {
        Some(line) => {
            let installed = line.trim().trim_start_matches("aclp-hook ").to_owned();
            if installed == VERSION {
                let msg = format!("aclp hook binary: {installed} in {stable}");
                checks.push(DoctorCheck::new("hook_binary", "ok", None, msg.clone()));
                out.push(msg);
            } else {
                let msg = format!(
                    "warning: aclp hook binary is {installed} but this superaligned is {VERSION} (run: superaligned update)"
                );
                checks.push(DoctorCheck::new("hook_binary", "warn", None, msg.clone()));
                out.push(msg);
            }
        }
        None if only_native_openclaw(home, env, read) => {}
        None => {
            let msg = format!(
                "warning: aclp hook binary not found or not runnable at {stable} (run: superaligned connect <agent>)"
            );
            checks.push(DoctorCheck::new("hook_binary", "warn", None, msg.clone()));
            out.push(msg);
        }
    }
    let runtime = hook_env
        .config_dir()
        .join("runtime")
        .to_string_lossy()
        .into_owned();
    if dir_exists(&runtime) {
        let msg = format!(
            "warning: legacy aclp runtime directory {runtime} is no longer used and can be deleted"
        );
        checks.push(DoctorCheck::new("hook_binary", "warn", None, msg.clone()));
        out.push(msg);
    }
}
