use std::path::{Path, PathBuf};

use aclp_hooks::{
    ALL_HARNESSES, ChangeAction, HarnessId, HarnessScope, HookEnv, HookRuntime, Plan, PlanOptions,
    Scope, ServerAuth, ServerEntry, Support, adapter_for, add_server, describe, find_server,
    install, load_registry, plan, remove_server, status, uninstall, validate_endpoint,
    validate_name,
};
use bfm_engine::core::compat::state_dir;
use serde_json::Value;

use super::plan::{HARNESS_IDS, is_harness_id};
use crate::commands::hook::hook_env_from_sys;
use crate::install_paths::aclp_hook_binary_path;
use crate::sys::Sys;

pub const DEFAULT_ACLP_SERVER_NAME: &str = "bfm";
pub const DEFAULT_ACLP_PORT: u16 = 8788;

pub const WORKER_ACLP_EVENTS: [&str; 6] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.finished",
    "model.finished",
    "context.compaction.requested",
];

pub const WORKER_ACLP_REQUESTS: [&str; 1] = ["input.submitted"];

#[must_use]
pub fn is_supported_harness(raw: &str) -> bool {
    is_harness_id(raw) || HarnessId::parse(raw).is_some()
}

#[must_use]
pub fn all_connectable_harnesses() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = HARNESS_IDS.to_vec();
    for h in ALL_HARNESSES {
        let id = h.as_str();
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

#[must_use]
pub fn worker_config_path(home: &str) -> PathBuf {
    Path::new(&state_dir(home)).join("worker.toml")
}

#[must_use]
pub fn read_worker_aclp_port(home: &str) -> u16 {
    let path = worker_config_path(home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DEFAULT_ACLP_PORT;
    };
    let Ok(doc) = bfm_engine::core::toml_json::parse(&raw) else {
        return DEFAULT_ACLP_PORT;
    };
    doc.get("aclp_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ACLP_PORT)
}

pub fn resolve_aclp_url(explicit: Option<&str>, home: &str) -> Result<String, String> {
    let url = match explicit {
        Some(u) => u.trim().to_owned(),
        None => format!("http://127.0.0.1:{}/aclp", read_worker_aclp_port(home)),
    };
    validate_endpoint(&url).map_err(|e| e.to_string())?;
    Ok(url)
}

pub fn validate_server_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    validate_name(name).map_err(|e| e.to_string())?;
    Ok(name.to_owned())
}

#[must_use]
pub fn plan_options() -> PlanOptions {
    PlanOptions {
        scope: Scope::User,
        runtime: HookRuntime::superaligned(aclp_hook_binary_path()),
    }
}

#[must_use]
pub fn plan_for_sys(harness: HarnessId, sys: &Sys) -> (HookEnv, Plan) {
    let env = hook_env_from_sys(sys);
    let p = plan(harness, &env, &plan_options());
    (env, p)
}

#[must_use]
pub fn preview_connect(
    harness: HarnessId,
    server_name: &str,
    aclp_url: &str,
    sys: &Sys,
) -> (Vec<String>, Vec<String>) {
    let (env, p) = plan_for_sys(harness, sys);
    let mut lines: Vec<String> = describe(&p)
        .into_iter()
        .map(|d| format!("aclp hook: {d}"))
        .collect();
    lines.push(format!(
        "aclp server: register {server_name} ({aclp_url}) in {}",
        env.registry_path().display()
    ));
    (lines, p.notes)
}

pub fn apply_connect(
    harness: HarnessId,
    server_name: &str,
    aclp_url: &str,
    sys: &Sys,
) -> Result<(Vec<String>, Vec<String>), String> {
    let (env, p) = plan_for_sys(harness, sys);
    let changes = install(&p).map_err(|e| e.to_string())?;
    register_worker_server(&env, server_name, aclp_url, harness)?;
    let mut lines: Vec<String> = changes
        .into_iter()
        .map(|c| {
            let tag = match c.action {
                ChangeAction::Write => "write",
                ChangeAction::Merge => "merge",
                ChangeAction::Remove => "remove",
                ChangeAction::Unchanged => "unchanged",
            };
            format!("{} (aclp-hook, {tag})", c.path.display())
        })
        .collect();
    lines.push(format!(
        "{} (aclp-server {server_name} -> {aclp_url})",
        env.registry_path().display()
    ));
    Ok((lines, p.notes))
}

fn push_unique(list: &mut Vec<String>, items: &[&str]) {
    for &item in items {
        if !list.iter().any(|existing| existing == item) {
            list.push(item.to_owned());
        }
    }
}

pub fn register_worker_server(
    env: &HookEnv,
    server_name: &str,
    aclp_url: &str,
    harness: HarnessId,
) -> Result<(), String> {
    let existing = find_server(env, server_name).map_err(|e| e.to_string())?;
    let entry = match existing {
        Some(mut cur) => {
            cur.endpoint = aclp_url.to_owned();
            if let HarnessScope::Only(ref mut harnesses) = cur.harnesses
                && !harnesses.contains(&harness)
            {
                harnesses.push(harness);
            }
            push_unique(&mut cur.events, &WORKER_ACLP_EVENTS);
            push_unique(&mut cur.requests, &WORKER_ACLP_REQUESTS);
            cur
        }
        None => ServerEntry {
            name: server_name.to_owned(),
            endpoint: aclp_url.to_owned(),
            harnesses: HarnessScope::Only(vec![harness]),
            events: WORKER_ACLP_EVENTS.iter().map(|s| (*s).to_owned()).collect(),
            requests: WORKER_ACLP_REQUESTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            auth: ServerAuth::None,
            on_error: None,
        },
    };
    add_server(env, entry).map_err(|e| e.to_string())?;
    Ok(())
}

fn has_installed_hook(plan: &Plan) -> bool {
    if let Ok(st) = status(plan)
        && (st.installed || st.partial)
    {
        return true;
    }
    let harness = plan.harness.as_str();
    plan.edits.iter().any(|edit| {
        std::fs::read_to_string(edit.path())
            .ok()
            .is_some_and(|raw| {
                raw.contains(aclp_hooks::MANAGED) || aclp_hooks::owns_command(&raw, harness)
            })
    })
}

fn harness_in_registry(env: &HookEnv, server_name: &str, harness: HarnessId) -> bool {
    let Ok(registry) = load_registry(env) else {
        return false;
    };
    registry.servers.iter().any(|s| {
        s.name == server_name
            && match &s.harnesses {
                HarnessScope::Only(list) => list.contains(&harness),
                HarnessScope::All => false,
            }
    })
}

#[must_use]
pub fn preview_disconnect(harness: HarnessId, server_name: &str, sys: &Sys) -> Vec<String> {
    let (env, p) = plan_for_sys(harness, sys);
    let mut lines = Vec::new();
    if has_installed_hook(&p) {
        for edit in &p.edits {
            lines.push(format!(
                "would remove ACLP hook for {} from {}",
                harness.as_str(),
                edit.path().display()
            ));
        }
    }
    if harness_in_registry(&env, server_name, harness) {
        lines.push(format!(
            "would prune {} from ACLP server {server_name} in {}",
            harness.as_str(),
            env.registry_path().display()
        ));
    }
    lines
}

pub fn apply_disconnect(
    harness: HarnessId,
    server_name: &str,
    sys: &Sys,
) -> Result<Vec<String>, String> {
    let (env, p) = plan_for_sys(harness, sys);
    let changes = uninstall(&p).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for c in changes {
        if c.action == ChangeAction::Remove {
            lines.push(format!(
                "removed ACLP hook for {} from {}",
                harness.as_str(),
                c.path.display()
            ));
        }
    }
    if prune_harness_from_registry(&env, server_name, harness)? {
        lines.push(format!(
            "removed {} from ACLP server {server_name} in {}",
            harness.as_str(),
            env.registry_path().display()
        ));
    }
    Ok(lines)
}

pub fn prune_harness_from_registry(
    env: &HookEnv,
    server_name: &str,
    harness: HarnessId,
) -> Result<bool, String> {
    let Some(mut entry) = find_server(env, server_name).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let HarnessScope::Only(ref mut list) = entry.harnesses else {
        return Ok(false);
    };
    let before = list.len();
    list.retain(|&h| h != harness);
    if list.len() == before {
        return Ok(false);
    }
    if list.is_empty() {
        remove_server(env, server_name).map_err(|e| e.to_string())?;
    } else {
        add_server(env, entry).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

#[must_use]
pub fn is_hook_installed(harness: HarnessId, sys: &Sys) -> bool {
    let (_, p) = plan_for_sys(harness, sys);
    has_installed_hook(&p)
}

#[must_use]
pub fn kind_of(id: &str) -> &'static str {
    match HarnessId::parse(id).map(|h| adapter_for(h).support()) {
        Some(Support::Lifecycle | Support::Observe) => "hook",
        _ => "mcp",
    }
}
