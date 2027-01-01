use std::path::Path;

use aclp_hooks::adapters::openclaw_hermes::openclaw_plugin_ready;
use aclp_hooks::{
    ALL_HARNESSES, Credential, HarnessId, HarnessScope, HookEnv, HookRuntime, PlanOptions, Scope,
    ServerAuth, ServerEntry, add_server, describe, find_server, install as apply_plan, plan,
    remove_server, save_file_credential,
};

pub const SERVER: &str = "superaligned";
const LEGACY_SERVER: &str = "bfm";

pub const EVENTS: [&str; 8] = [
    "session.started",
    "session.ended",
    "input.submitted",
    "tool.requested",
    "tool.finished",
    "model.finished",
    "context.compaction.requested",
    "workspace.changed",
];

pub const REQUESTS: [&str; 4] = [
    "session.started",
    "input.submitted",
    "tool.requested",
    "tool.finished",
];

#[must_use]
pub fn url(listen: &str, port: u16) -> String {
    let host = match listen.trim() {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" | "::0" => "::1",
        h => h,
    };
    if host.contains(':') {
        format!("http://[{host}]:{port}/aclp")
    } else {
        format!("http://{host}:{port}/aclp")
    }
}

pub fn parse_harness(raw: &str) -> Result<HarnessId, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized == "copilot" {
        return Ok(HarnessId::CopilotCli);
    }
    HarnessId::parse(&normalized).ok_or_else(|| {
        let supported: Vec<&str> = ALL_HARNESSES.iter().map(|h| h.as_str()).collect();
        format!(
            "unknown harness {raw:?}: expected one of {}",
            supported.join(", ")
        )
    })
}

fn superaligned_bin_name() -> &'static str {
    if cfg!(windows) {
        "superaligned.exe"
    } else {
        "superaligned"
    }
}

#[must_use]
pub fn resolve_superaligned_bin(current_exe: Option<&Path>) -> String {
    if let Some(parent) = current_exe.and_then(Path::parent) {
        let sibling = parent.join(superaligned_bin_name());
        if sibling.is_file() {
            return sibling.to_string_lossy().into_owned();
        }
    }
    "superaligned".to_owned()
}

#[must_use]
pub fn runtime_for(current_exe: Option<&Path>) -> HookRuntime {
    HookRuntime::superaligned(resolve_superaligned_bin(current_exe))
}

fn merged_server_entry(
    existing: Option<&ServerEntry>,
    harness: HarnessId,
    endpoint: String,
    token: bool,
) -> ServerEntry {
    let harnesses = match existing.map(|s| &s.harnesses) {
        Some(HarnessScope::All) => HarnessScope::All,
        Some(HarnessScope::Only(list)) => {
            let mut next = list.clone();
            if !next.contains(&harness) {
                next.push(harness);
            }
            HarnessScope::Only(next)
        }
        None => HarnessScope::Only(vec![harness]),
    };
    let mut events: Vec<String> = existing.map_or_else(Vec::new, |s| s.events.clone());
    for ev in EVENTS {
        if !events.iter().any(|e| e == ev) {
            events.push(ev.to_owned());
        }
    }
    let mut requests: Vec<String> = existing.map_or_else(Vec::new, |s| s.requests.clone());
    for req in REQUESTS {
        if !requests.iter().any(|r| r == req) {
            requests.push(req.to_owned());
        }
    }
    ServerEntry {
        name: SERVER.to_owned(),
        endpoint,
        harnesses,
        events,
        requests,
        auth: if token {
            ServerAuth::Token
        } else {
            existing.map_or_else(ServerAuth::default, |s| s.auth.clone())
        },
        on_error: existing.and_then(|s| s.on_error),
    }
}

pub fn install(
    env: &HookEnv,
    runtime: &HookRuntime,
    harness: &str,
    listen: &str,
    port: u16,
    token: Option<&str>,
    dry: bool,
) -> Result<Vec<String>, String> {
    let token = token.map(str::trim).filter(|t| !t.is_empty());
    let harness_id = parse_harness(harness)?;
    if harness_id == HarnessId::Openclaw {
        openclaw_plugin_ready(env, false)?;
    }
    let opts = PlanOptions {
        scope: Scope::User,
        runtime: runtime.clone(),
    };
    let hook_plan = plan(harness_id, env, &opts);
    let endpoint = url(listen, port);
    let existing = find_server(env, SERVER).map_err(|e| format!("read aclp registry: {e}"))?;
    let legacy = find_server(env, LEGACY_SERVER)
        .map_err(|e| format!("read aclp registry: {e}"))?
        .filter(|s| s.endpoint == endpoint);
    let seed = existing.as_ref().or(legacy.as_ref());
    let desired = merged_server_entry(seed, harness_id, endpoint.clone(), token.is_some());

    if dry {
        let mut out = describe(&hook_plan);
        if existing.as_ref() == Some(&desired) && legacy.is_none() {
            out.push(format!(
                "superaligned-worker is already registered for {} at {endpoint}",
                harness_id.as_str()
            ));
        } else {
            out.push(format!(
                "register {SERVER} in {} for {} at {endpoint} (events: {}; requests: {})",
                env.registry_path().display(),
                harness_id.as_str(),
                desired.events.join(","),
                desired.requests.join(",")
            ));
        }
        return Ok(out);
    }

    apply_plan(&hook_plan)
        .map_err(|e| format!("install aclp hooks for {}: {e}", harness_id.as_str()))?;
    if let Some(tok) = token {
        save_file_credential(env, SERVER, &Credential::token(tok))
            .map_err(|e| format!("save aclp credential: {e}"))?;
    }
    let mut out = vec![format!("aclp hook installed for {}", harness_id.as_str())];
    if existing.as_ref() == Some(&desired) && legacy.is_none() {
        out.push(format!(
            "superaligned-worker is already registered for {} at {endpoint}",
            harness_id.as_str()
        ));
    } else {
        add_server(env, desired).map_err(|e| format!("register aclp server {SERVER}: {e}"))?;
        if legacy.is_some() {
            let _ = remove_server(env, LEGACY_SERVER);
        }
        out.push(format!(
            "registered superaligned-worker for {} at {endpoint}",
            harness_id.as_str()
        ));
    }
    Ok(out)
}

pub fn install_current(
    harness: &str,
    listen: &str,
    port: u16,
    token: Option<&str>,
    dry: bool,
) -> Result<Vec<String>, String> {
    let env = HookEnv::current();
    let exe = std::env::current_exe().ok();
    let runtime = runtime_for(exe.as_deref());
    install(&env, &runtime, harness, listen, port, token, dry)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use aclp_hooks::{load_registry, save_registry};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-install-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        dir
    }

    #[test]
    fn dry_run_plans_hooks_and_registry_without_writing_files() {
        let dir = temp_dir("dry");
        let env = HookEnv::with_paths(&dir, &dir);
        let rt = HookRuntime::superaligned("superaligned");
        let out = install(&env, &rt, "claude-code", "127.0.0.1", 8788, None, true)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.iter().any(|l| l.contains("settings.json")), "{out:?}");
        assert!(
            out.iter().any(|l| l.contains("http://127.0.0.1:8788/aclp")
                && l.contains("context.compaction.requested")
                && l.contains("tool.requested")
                && l.contains(
                    "requests: session.started,input.submitted,tool.requested,tool.finished"
                )),
            "{out:?}"
        );
        assert!(!dir.join(".claude").join("settings.json").exists());
        assert!(!env.registry_path().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_openclaw_needs_the_npm_plugin_and_changes_nothing_without_it() {
        let dir = temp_dir("openclaw");
        let env = HookEnv::with_paths(&dir, &dir);
        let rt = HookRuntime::superaligned("superaligned");
        for dry in [true, false] {
            let err = install(&env, &rt, "openclaw", "127.0.0.1", 8788, None, dry).unwrap_err();
            assert!(
                err.contains("`openclaw plugins install npm:@superaligned/openclaw --pin --force`"),
                "{err}"
            );
        }
        assert!(!dir.join(".openclaw").exists());
        assert!(!env.registry_path().exists());

        let cfg = dir.join(".openclaw").join("openclaw.json");
        std::fs::create_dir_all(dir.join(".openclaw")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &cfg,
            r#"{"plugins":{"entries":{"superaligned":{"enabled":false}}}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        install(&env, &rt, "openclaw", "127.0.0.1", 8788, None, false)
            .unwrap_or_else(|e| panic!("{e}"));
        let after = std::fs::read_to_string(&cfg).unwrap_or_default();
        assert!(after.contains("\"enabled\": true"), "{after}");
        assert!(env.registry_path().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_writes_native_superaligned_hooks_and_registers_server_with_compaction() {
        let dir = temp_dir("real");
        let env = HookEnv::with_paths(&dir, &dir);
        let rt = HookRuntime::superaligned("/opt/bin/superaligned");
        let out = install(&env, &rt, "claude-code", "127.0.0.1", 9123, None, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(out[0], "aclp hook installed for claude-code");
        assert_eq!(
            out[1],
            "registered superaligned-worker for claude-code at http://127.0.0.1:9123/aclp"
        );

        let settings = std::fs::read_to_string(dir.join(".claude").join("settings.json"))
            .unwrap_or_else(|e| panic!("read settings: {e}"));
        assert!(settings.contains("/opt/bin/superaligned"), "{settings}");
        assert!(
            settings.contains("hook claude-code UserPromptSubmit"),
            "{settings}"
        );
        assert!(
            settings.contains("hook claude-code PreCompact"),
            "{settings}"
        );
        assert!(!settings.contains("npx"), "{settings}");
        assert!(!settings.contains("node"), "{settings}");

        let reg = load_registry(&env).unwrap_or_else(|e| panic!("read registry: {e}"));
        assert_eq!(reg.servers.len(), 1);
        let entry = &reg.servers[0];
        assert_eq!(entry.name, "superaligned");
        assert_eq!(entry.endpoint, "http://127.0.0.1:9123/aclp");
        assert_eq!(
            entry.harnesses,
            HarnessScope::Only(vec![HarnessId::ClaudeCode])
        );
        assert_eq!(
            entry.events,
            EVENTS.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()
        );
        assert_eq!(
            entry.requests,
            REQUESTS.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()
        );
        assert!(entry.events.iter().any(|e| e == "workspace.changed"));

        let again = install(&env, &rt, "claude-code", "127.0.0.1", 9123, None, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            again[1],
            "superaligned-worker is already registered for claude-code at http://127.0.0.1:9123/aclp"
        );

        let second = install(&env, &rt, "codex", "127.0.0.1", 9123, None, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            second[1],
            "registered superaligned-worker for codex at http://127.0.0.1:9123/aclp"
        );
        let reg = load_registry(&env).unwrap_or_else(|e| panic!("read registry: {e}"));
        assert_eq!(
            reg.servers[0].harnesses,
            HarnessScope::Only(vec![HarnessId::ClaudeCode, HarnessId::Codex])
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_registers_listen_address_and_worker_token() {
        let dir = temp_dir("token");
        let env = HookEnv::with_paths(&dir, &dir);
        let rt = HookRuntime::superaligned("superaligned");
        let out = install(
            &env,
            &rt,
            "claude-code",
            "100.64.0.7",
            9100,
            Some("worker-tok"),
            false,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            out[1],
            "registered superaligned-worker for claude-code at http://100.64.0.7:9100/aclp"
        );
        let reg = load_registry(&env).unwrap_or_else(|e| panic!("read: {e}"));
        assert_eq!(reg.servers[0].endpoint, "http://100.64.0.7:9100/aclp");
        assert_eq!(reg.servers[0].auth, ServerAuth::Token);
        let cred = aclp_hooks::read_file_credential(&env, SERVER)
            .unwrap_or_else(|e| panic!("read cred: {e}"))
            .unwrap_or_else(|| panic!("expected credential"));
        assert_eq!(cred.access_token, "worker-tok");
        assert_eq!(url("::", 8788), "http://[::1]:8788/aclp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_all_scope_is_preserved_and_missing_events_are_added() {
        let dir = temp_dir("merge");
        let env = HookEnv::with_paths(&dir, &dir);
        let initial = aclp_hooks::Registry {
            version: aclp_hooks::REGISTRY_VERSION,
            servers: vec![ServerEntry {
                name: SERVER.to_owned(),
                endpoint: "http://127.0.0.1:8788/aclp".to_owned(),
                harnesses: HarnessScope::All,
                events: vec!["input.submitted".to_owned()],
                requests: Vec::new(),
                auth: ServerAuth::None,
                on_error: None,
            }],
        };
        save_registry(&env, &initial).unwrap_or_else(|e| panic!("save: {e}"));

        let rt = HookRuntime::superaligned("superaligned");
        let out = install(&env, &rt, "codex", "127.0.0.1", 9000, None, false)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            out[1],
            "registered superaligned-worker for codex at http://127.0.0.1:9000/aclp"
        );
        let reg = load_registry(&env).unwrap_or_else(|e| panic!("read: {e}"));
        assert_eq!(reg.servers[0].harnesses, HarnessScope::All);
        assert_eq!(reg.servers[0].endpoint, "http://127.0.0.1:9000/aclp");
        assert!(
            reg.servers[0]
                .events
                .iter()
                .any(|e| e == "context.compaction.requested")
        );
        assert_eq!(
            reg.servers[0].requests,
            REQUESTS.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_sibling_superaligned_binary_or_falls_back_to_path_name() {
        let dir = temp_dir("bin");
        let worker_exe = dir.join("superaligned-worker");
        assert_eq!(resolve_superaligned_bin(Some(&worker_exe)), "superaligned");
        let sibling = dir.join(superaligned_bin_name());
        std::fs::write(&sibling, b"").unwrap_or_else(|e| panic!("write bin: {e}"));
        assert_eq!(
            resolve_superaligned_bin(Some(&worker_exe)),
            sibling.to_string_lossy()
        );
        assert_eq!(resolve_superaligned_bin(None), "superaligned");
        assert!(parse_harness("unknown-agent").is_err());
        assert_eq!(parse_harness("copilot"), Ok(HarnessId::CopilotCli));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
