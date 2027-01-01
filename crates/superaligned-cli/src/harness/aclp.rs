use std::path::{Path, PathBuf};

use aclp_hooks::{
    ALL_HARNESSES, Change, ChangeAction, Credential, HarnessId, HarnessScope, HookEnv, HookRuntime,
    OpenclawPluginConfig, Plan, PlanOptions, Scope, ServerAuth, ServerEntry, Support, adapter_for,
    add_server, delete_file_credential, describe, ensure_hook_binary, find_server, install,
    load_registry, plan, remove_server, save_file_credential, status, uninstall, validate,
    validate_endpoint, validate_name,
};
use serde_json::Value;
use superaligned_engine::core::compat::{Env, state_dir};

use super::install::disconnect;
use super::openclaw_cli;
use super::plan::{HARNESS_IDS, is_harness_id};
use crate::commands::hook::hook_env_from_sys;
use crate::harness::settings::{env_trimmed, read_worker_token};
use crate::install_paths::mcp_binary_path;
use crate::sys::Sys;

pub const DEFAULT_ACLP_SERVER_NAME: &str = "superaligned";
const LEGACY_ACLP_SERVER_NAME: &str = "bfm";
pub const DEFAULT_ACLP_PORT: u16 = 8788;

pub const WORKER_ACLP_EVENTS: [&str; 8] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.requested",
    "tool.finished",
    "model.finished",
    "context.compaction.requested",
    "workspace.changed",
];

pub const WORKER_ACLP_REQUESTS: [&str; 4] = [
    "session.started",
    "input.submitted",
    "tool.requested",
    "tool.finished",
];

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
pub(crate) fn aclp_endpoint(listen_address: &str, port: u16) -> String {
    let host = match listen_address.trim() {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" | "::0" => "::1",
        other => other,
    };
    if host.contains(':') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

#[must_use]
pub fn read_worker_aclp_port(home: &str) -> u16 {
    let path = worker_config_path(home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DEFAULT_ACLP_PORT;
    };
    let Ok(doc) = superaligned_engine::core::toml_json::parse(&raw) else {
        return DEFAULT_ACLP_PORT;
    };
    doc.get("aclp_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ACLP_PORT)
}

#[must_use]
pub fn read_worker_aclp_listen_address(home: &str) -> String {
    let path = worker_config_path(home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return "127.0.0.1".to_owned();
    };
    let Ok(doc) = superaligned_engine::core::toml_json::parse(&raw) else {
        return "127.0.0.1".to_owned();
    };
    let addr = doc
        .get("aclp_listen_address")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("127.0.0.1");
    match addr {
        "" | "0.0.0.0" => "127.0.0.1".to_owned(),
        "::" | "::0" => "::1".to_owned(),
        other => other.to_owned(),
    }
}

#[must_use]
pub fn read_worker_aclp_token(home: &str, env: &Env) -> Option<String> {
    if let Some(tok) = read_worker_token(env) {
        return Some(tok);
    }
    let path = worker_config_path(home);
    let raw = std::fs::read_to_string(path).ok()?;
    let doc = superaligned_engine::core::toml_json::parse(&raw).ok()?;
    doc.get("aclp_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn read_worker_server_url(home: &str) -> Option<String> {
    let path = worker_config_path(home);
    let raw = std::fs::read_to_string(path).ok()?;
    let doc = superaligned_engine::core::toml_json::parse(&raw).ok()?;
    doc.get("server_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn resolve_aclp_url_with_env(
    explicit: Option<&str>,
    home: &str,
    env: &Env,
) -> Result<String, String> {
    let url = match explicit {
        Some(u) => u.trim().to_owned(),
        None => env_trimmed(env, "SUPERALIGNED_ACLP_URL").unwrap_or_else(|| {
            format!(
                "{}/aclp",
                aclp_endpoint(
                    &read_worker_aclp_listen_address(home),
                    read_worker_aclp_port(home)
                )
            )
        }),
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
pub fn plan_options(env: &HookEnv) -> PlanOptions {
    plan_options_with_openclaw(env, None)
}

#[must_use]
pub fn plan_options_with_openclaw(
    env: &HookEnv,
    openclaw_config: Option<OpenclawPluginConfig>,
) -> PlanOptions {
    let mut runtime = HookRuntime::stable(
        env.hook_binary_path().to_string_lossy().into_owned(),
        mcp_binary_path(),
    );
    if let Some(cfg) = openclaw_config {
        runtime = runtime.with_openclaw_config(cfg);
    }
    PlanOptions {
        scope: Scope::User,
        runtime,
    }
}

#[must_use]
pub fn plan_for_sys(harness: HarnessId, sys: &Sys) -> (HookEnv, Plan) {
    plan_for_sys_with_openclaw(harness, None, sys)
}

#[must_use]
pub fn plan_for_sys_with_openclaw(
    harness: HarnessId,
    openclaw_config: Option<OpenclawPluginConfig>,
    sys: &Sys,
) -> (HookEnv, Plan) {
    let env = hook_env_from_sys(sys);
    let p = plan(
        harness,
        &env,
        &plan_options_with_openclaw(&env, openclaw_config),
    );
    (env, p)
}

#[must_use]
pub fn preview_connect_with_openclaw(
    harness: HarnessId,
    server_name: &str,
    aclp_url: &str,
    openclaw_config: Option<OpenclawPluginConfig>,
    sys: &Sys,
) -> (Vec<String>, Vec<String>) {
    if harness == HarnessId::Openclaw && openclaw_cli::find(sys).is_some() {
        let env = hook_env_from_sys(sys);
        let cfg = openclaw_config.unwrap_or_default();
        let mut lines: Vec<String> = openclaw_cli::connect_steps(&cfg, sys)
            .iter()
            .map(|s| format!("aclp hook: run {}", s.describe()))
            .collect();
        lines.extend(
            openclaw_cli::legacy_files(sys)
                .iter()
                .map(|f| format!("aclp hook: remove {}", f.display())),
        );
        lines.push(format!(
            "aclp server: register {server_name} ({aclp_url}) in {}",
            env.registry_path().display()
        ));
        return (lines, Vec::new());
    }
    let to_cloud = openclaw_config.as_ref().is_some_and(|c| c.cloud);
    let (env, p) = plan_for_sys_with_openclaw(harness, openclaw_config, sys);
    let mut lines: Vec<String> = describe(&p)
        .into_iter()
        .map(|d| format!("aclp hook: {d}"))
        .collect();
    if to_cloud {
        let old = openclaw_cli::mcp_entries(sys).into_iter();
        lines.extend(old.map(|name| format!("aclp hook: remove mcp.servers.{name}")));
    }
    lines.push(format!(
        "aclp server: register {server_name} ({aclp_url}) in {}",
        env.registry_path().display()
    ));
    (lines, p.notes)
}

pub fn preflight_connect_with_openclaw(
    harness: HarnessId,
    openclaw_config: Option<OpenclawPluginConfig>,
    sys: &Sys,
) -> Result<(), String> {
    if harness == HarnessId::Openclaw && openclaw_cli::find(sys).is_some() {
        return Ok(());
    }
    let (_, p) = plan_for_sys_with_openclaw(harness, openclaw_config, sys);
    validate(&p).map_err(|e| e.to_string())
}

pub fn apply_connect_with_openclaw(
    harness: HarnessId,
    server_name: &str,
    aclp_url: &str,
    openclaw_config: Option<OpenclawPluginConfig>,
    sys: &Sys,
) -> Result<(Vec<String>, Vec<String>), String> {
    let aclp_token = read_worker_aclp_token(&sys.home, &sys.env);
    let effective_openclaw = if harness == HarnessId::Openclaw {
        let mut cfg = openclaw_config.unwrap_or_default();
        if cfg.aclp_url.is_none() {
            cfg.aclp_url = Some(aclp_url.to_owned());
        }
        if cfg.aclp_token.is_none() {
            cfg.aclp_token = aclp_token.clone();
        }
        Some(cfg)
    } else {
        openclaw_config
    };
    if harness == HarnessId::Openclaw
        && let Some(bin) = openclaw_cli::find(sys)
    {
        return connect_openclaw_cli(
            &bin,
            server_name,
            aclp_url,
            &effective_openclaw.unwrap_or_default(),
            aclp_token.as_deref(),
            sys,
        );
    }
    let to_cloud = effective_openclaw.as_ref().is_some_and(|c| c.cloud);
    let (env, p) = plan_for_sys_with_openclaw(harness, effective_openclaw, sys);
    let mut notes = p.notes.clone();
    if let Err(e) = ensure_hook_binary(&env) {
        notes.push(format!(
            "warning: could not install {}: {e}; hooks will not run until the aclp-hook binary is installed",
            env.hook_binary_path().display()
        ));
    }
    if to_cloud
        && let Some((_, note)) =
            disconnect(harness.as_str(), &sys.home, &sys.env, false).map_err(|e| e.0)?
    {
        notes.extend(note);
    }
    let changes = install(&p).map_err(|e| e.to_string())?;
    register_worker_server_with_token(&env, server_name, aclp_url, harness, aclp_token.as_deref())?;
    notes.extend(changes.iter().filter_map(backup_note));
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
    Ok((lines, notes))
}

fn connect_openclaw_cli(
    bin: &Path,
    server_name: &str,
    aclp_url: &str,
    cfg: &OpenclawPluginConfig,
    aclp_token: Option<&str>,
    sys: &Sys,
) -> Result<(Vec<String>, Vec<String>), String> {
    let env = hook_env_from_sys(sys);
    let mut lines = Vec::new();
    for step in openclaw_cli::connect_steps(cfg, sys) {
        openclaw_cli::run(bin, &step)?;
        lines.push(format!("{} (aclp-hook)", step.describe()));
    }
    for f in openclaw_cli::remove_legacy(sys)? {
        lines.push(format!("{} (aclp-hook, remove)", f.display()));
    }
    register_worker_server_with_token(
        &env,
        server_name,
        aclp_url,
        HarnessId::Openclaw,
        aclp_token,
    )?;
    lines.push(format!(
        "{} (aclp-server {server_name} -> {aclp_url})",
        env.registry_path().display()
    ));
    Ok((lines, Vec::new()))
}

fn backup_note(c: &Change) -> Option<String> {
    c.backup.as_ref().map(|bak| {
        format!(
            "{} was rewritten as plain JSON, so its comments and trailing commas are gone; the original is at {}",
            c.path.display(),
            bak.display()
        )
    })
}

fn push_unique(list: &mut Vec<String>, items: &[&str]) {
    for &item in items {
        if !list.iter().any(|existing| existing == item) {
            list.push(item.to_owned());
        }
    }
}

pub fn register_worker_server_with_token(
    env: &HookEnv,
    server_name: &str,
    aclp_url: &str,
    harness: HarnessId,
    aclp_token: Option<&str>,
) -> Result<(), String> {
    let token = aclp_token.map(str::trim).filter(|t| !t.is_empty());
    if let Some(tok) = token {
        save_file_credential(env, server_name, &Credential::token(tok))
            .map_err(|e| e.to_string())?;
    }
    let existing = find_server(env, server_name).map_err(|e| e.to_string())?;
    let legacy = if server_name == DEFAULT_ACLP_SERVER_NAME {
        find_server(env, LEGACY_ACLP_SERVER_NAME)
            .map_err(|e| e.to_string())?
            .filter(|s| s.endpoint == aclp_url)
    } else {
        None
    };
    let mut entry = match existing {
        Some(mut cur) => {
            cur.endpoint = aclp_url.to_owned();
            if let HarnessScope::Only(ref mut harnesses) = cur.harnesses
                && !harnesses.contains(&harness)
            {
                harnesses.push(harness);
            }
            push_unique(&mut cur.events, &WORKER_ACLP_EVENTS);
            push_unique(&mut cur.requests, &WORKER_ACLP_REQUESTS);
            if token.is_some() {
                cur.auth = ServerAuth::Token;
            }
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
            auth: if token.is_some() {
                ServerAuth::Token
            } else {
                ServerAuth::None
            },
            on_error: None,
        },
    };
    if let Some(old) = legacy {
        match (&mut entry.harnesses, old.harnesses) {
            (HarnessScope::Only(cur), HarnessScope::Only(prev)) => {
                for h in prev {
                    if !cur.contains(&h) {
                        cur.push(h);
                    }
                }
            }
            (_, HarnessScope::All) => {
                entry.harnesses = HarnessScope::All;
            }
            (HarnessScope::All, _) => {}
        }
        let _ = remove_server(env, LEGACY_ACLP_SERVER_NAME);
        let _ = delete_file_credential(env, LEGACY_ACLP_SERVER_NAME);
    }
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
    if harness == HarnessId::Openclaw && openclaw_cli::find(sys).is_some() {
        for s in openclaw_cli::disconnect_steps(sys) {
            lines.push(format!(
                "would remove ACLP hook for openclaw via {}",
                s.describe()
            ));
        }
        for f in openclaw_cli::legacy_files(sys) {
            lines.push(format!(
                "would remove ACLP hook for openclaw from {}",
                f.display()
            ));
        }
    } else if has_installed_hook(&p) {
        for edit in &p.edits {
            let line = format!(
                "would remove ACLP hook for {} from {}",
                harness.as_str(),
                edit.path().display()
            );
            if !lines.contains(&line) {
                lines.push(line);
            }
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
    let mut lines = Vec::new();
    if harness == HarnessId::Openclaw
        && let Some(bin) = openclaw_cli::find(sys)
    {
        for step in openclaw_cli::disconnect_steps(sys) {
            openclaw_cli::run(&bin, &step)?;
            lines.push(format!(
                "removed ACLP hook for openclaw via {}",
                step.describe()
            ));
        }
        for f in openclaw_cli::remove_legacy(sys)? {
            lines.push(format!(
                "removed ACLP hook for openclaw from {}",
                f.display()
            ));
        }
    } else {
        for c in uninstall(&p).map_err(|e| e.to_string())? {
            if c.action == ChangeAction::Remove {
                lines.push(format!(
                    "removed ACLP hook for {} from {}",
                    harness.as_str(),
                    c.path.display()
                ));
            }
            lines.extend(backup_note(&c));
        }
    }
    if prune_harness_from_registry(&env, server_name, harness)? {
        lines.push(format!(
            "removed {} from ACLP server {server_name} in {}",
            harness.as_str(),
            env.registry_path().display()
        ));
    }
    if server_name == DEFAULT_ACLP_SERVER_NAME
        && prune_harness_from_registry(&env, LEGACY_ACLP_SERVER_NAME, harness)?
    {
        lines.push(format!(
            "removed {} from ACLP server {LEGACY_ACLP_SERVER_NAME} in {}",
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
        let _ = delete_file_credential(env, server_name);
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

#[cfg(test)]
mod tests {
    use aclp_hooks::read_file_credential;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;
    use crate::args::strs;
    use crate::commands::hook::run_hook_with_stdin;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-aclp-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::new(),
        }
    }

    #[tokio::test]
    async fn connect_syncs_aclp_token_from_worker_toml_and_hook_sends_bearer_auth() {
        let sys = temp_sys("token-sync");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        let secret = "aclp_secret_worker_token_42";
        std::fs::write(
            sa_dir.join("worker.toml"),
            format!("server_url = \"http://127.0.0.1:8787\"\naclp_token = \"{secret}\"\n"),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let expected_auth = format!("authorization: bearer {secret}");
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let expected = expected_auth.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16_384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let (headers, body_in) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
                    let authed = headers.to_ascii_lowercase().contains(&expected);
                    let response = if !authed {
                        "HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    } else {
                        let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
                        match rpc.get("id").cloned() {
                            Some(req_id) => {
                                let body = json!({
                                    "jsonrpc": "2.0",
                                    "id": req_id,
                                    "result": {"context": [{"content": "Authorized recall context."}]},
                                })
                                .to_string();
                                format!(
                                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                            }
                            None => "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                                .to_owned(),
                        }
                    };
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let aclp_url = format!("http://{addr}/aclp");
        let (lines, _) = apply_connect_with_openclaw(
            HarnessId::ClaudeCode,
            "superaligned",
            &aclp_url,
            None,
            &sys,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!lines.join("\n").contains(secret));

        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned server"));
        assert_eq!(srv.auth, ServerAuth::Token);
        let cred = read_file_credential(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned credential"));
        assert_eq!(cred.access_token, secret);

        let res = run_hook_with_stdin(
            &strs(&["claude-code", "UserPromptSubmit"]),
            r#"{"session_id":"s-auth","prompt":"remember me"}"#,
            &sys,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(
            res.out.join("\n").contains("Authorized recall context."),
            "{:?}",
            res.out
        );

        let _ = apply_disconnect(HarnessId::ClaudeCode, "superaligned", &sys);
        assert_eq!(
            read_file_credential(&env, "superaligned").unwrap_or_else(|e| panic!("{e}")),
            None
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn env_worker_and_aclp_tokens_override_worker_toml() {
        let mut sys = temp_sys("token-env");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(sa_dir.join("worker.toml"), "aclp_token = \"file-tok\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            read_worker_aclp_token(&sys.home, &sys.env).as_deref(),
            Some("file-tok")
        );

        sys.env.insert(
            "SUPERALIGNED_ACLP_TOKEN".to_owned(),
            "env-aclp-tok".to_owned(),
        );
        assert_eq!(
            read_worker_aclp_token(&sys.home, &sys.env).as_deref(),
            Some("env-aclp-tok")
        );

        sys.env.insert(
            "SUPERALIGNED_WORKER_TOKEN".to_owned(),
            "env-worker-tok".to_owned(),
        );
        assert_eq!(
            read_worker_aclp_token(&sys.home, &sys.env).as_deref(),
            Some("env-worker-tok")
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn default_aclp_url_follows_worker_listen_address() {
        let sys = temp_sys("listen-addr");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("worker.toml"),
            "aclp_listen_address = \"100.64.0.7\"\naclp_port = 9100\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            resolve_aclp_url_with_env(None, &sys.home, &sys.env).as_deref(),
            Ok("http://100.64.0.7:9100/aclp")
        );
        std::fs::write(sa_dir.join("worker.toml"), "aclp_listen_address = \"::\"\n")
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            resolve_aclp_url_with_env(None, &sys.home, &sys.env).as_deref(),
            Ok("http://[::1]:8788/aclp")
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn register_worker_server_includes_mid_turn_events_and_requests() {
        let sys = temp_sys("mid-turn-reg");
        let env = hook_env_from_sys(&sys);
        register_worker_server_with_token(
            &env,
            "superaligned",
            "http://127.0.0.1:8788/aclp",
            HarnessId::ClaudeCode,
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned server"));
        assert_eq!(
            srv.events,
            WORKER_ACLP_EVENTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            srv.requests,
            WORKER_ACLP_REQUESTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        );
        assert!(srv.events.contains(&"tool.requested".to_owned()));
        assert_eq!(
            srv.requests,
            vec![
                "session.started".to_owned(),
                "input.submitted".to_owned(),
                "tool.requested".to_owned(),
                "tool.finished".to_owned(),
            ]
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
