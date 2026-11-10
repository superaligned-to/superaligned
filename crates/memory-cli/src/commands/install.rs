use std::path::Path;

use memory_service::config::Config;
use memory_service::env_compat::Env;

use crate::args::read_flag;
use crate::harness::aclp_registry::{has_stale_memory, registry_path, remove_stale_memory};
use crate::harness::install::apply;
use crate::harness::openclaw::{activate, activation, run_quiet};
use crate::harness::plan::shell_quote;
use crate::harness::plan::{
    HARNESS_IDS, InstallOpts, hermes_dir, is_absolute, is_harness_id, plan_for_env,
};
use crate::harness::settings::read_settings;
use crate::install_paths::{default_url, hook_binary_path, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn install_usage() -> Vec<String> {
    vec![
        format!(
            "usage: memory install <{}> [options]",
            HARNESS_IDS.join("|")
        ),
        String::new(),
        "  --url <url>           local service base URL".to_owned(),
        "  --namespace <name>    namespace the harness reads and writes".to_owned(),
        "  --settings-file <path>  settings path for native integrations".to_owned(),
        "  --dry-run             print what would be written and change nothing".to_owned(),
        String::new(),
        "hermes installs into $HERMES_HOME (default ~/.hermes).".to_owned(),
        "Native plugins follow OMP_PROFILE/PI_PROFILE, PI_CONFIG_DIR, PI_CODING_AGENT_DIR,"
            .to_owned(),
        "XDG_CONFIG_HOME (Amp/Devin), and COPILOT_HOME. Settings paths must be absolute."
            .to_owned(),
    ]
}

const HERMES_ACTIVATE: [&str; 4] = ["config", "set", "memory.provider", "memory"];

fn stale_registry(harness: &str, home: &str) -> bool {
    matches!(harness, "claude-code" | "codex" | "opencode")
        && std::fs::read_to_string(registry_path(home)).is_ok_and(|raw| has_stale_memory(&raw))
}

pub fn hermes_home(env: &Env) -> Option<String> {
    env.get("HERMES_HOME")
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
}

fn on_path(name: &str, env: &Env) -> Option<String> {
    env.get("PATH")?
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn activate_hermes(dir: &str, env: &Env, dry: bool) -> String {
    let cmd = format!("hermes {}", HERMES_ACTIVATE.join(" "));
    let shown = match hermes_home(env) {
        Some(_) => format!("HERMES_HOME={} {cmd}", shell_quote(dir, true)),
        None => cmd.clone(),
    };
    let Some(bin) = on_path("hermes", env) else {
        return format!("hermes is not on PATH; activate with: {shown}");
    };
    if Path::new(dir).join("gateway.pid").exists() {
        return format!("the Hermes gateway is running; stop it, then run: {shown}");
    }
    if dry {
        return format!("would run: {shown}");
    }
    let mut child = std::process::Command::new(&bin);
    child
        .args(HERMES_ACTIVATE)
        .env_clear()
        .env("HERMES_HOME", dir)
        .stdin(std::process::Stdio::null());
    for k in ["PATH", "HOME"] {
        if let Some(v) = env.get(k) {
            child.env(k, v);
        }
    }
    match child.output() {
        Ok(o) if o.status.success() => format!("activated: ran {shown}"),
        Ok(o) => format!(
            "{cmd} failed (exit {}); run it yourself: {shown}",
            o.status.code().unwrap_or(-1)
        ),
        Err(e) => format!("{cmd} could not start ({e}); run it yourself: {shown}"),
    }
}

pub async fn run_install(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    let Some(harness) = argv.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: install_usage(),
            err: Vec::new(),
            linger: false,
        };
    };
    if harness == "--help" || harness == "-h" {
        return ok(install_usage());
    }
    if !is_harness_id(harness) {
        let mut e = vec![format!(
            "unknown harness: {harness} (expected one of {})",
            HARNESS_IDS.join(", ")
        )];
        e.extend(install_usage());
        return fail(e);
    }
    match install_inner(cfg, harness, &argv[1..], sys).await {
        Ok(r) => r,
        Err(e) => fail(vec![e]),
    }
}

async fn install_inner(
    cfg: Option<&Config>,
    harness: &str,
    rest: &[String],
    sys: &Sys,
) -> Result<CommandResult, String> {
    for flag in rest.iter().filter(|arg| arg.starts_with("--")) {
        if !matches!(
            flag.as_str(),
            "--url" | "--namespace" | "--settings-file" | "--dry-run"
        ) {
            return Err(format!("unknown install option: {flag}"));
        }
    }
    crate::harness::native::preflight(harness, &sys.home, &sys.cwd, &sys.env)
        .map_err(|error| error.0)?;
    let native = crate::harness::native::IDS.contains(&harness);
    let requested_settings = read_flag(rest, "settings-file")?;
    let selected_native = native
        && (requested_settings.is_some()
            || sys
                .env
                .get("MEMORY_HARNESS_CONFIG")
                .is_some_and(|path| !path.is_empty()));
    let settings_file = requested_settings
        .or_else(|| native.then(|| crate::harness::settings::settings_path(&sys.env, &sys.home)));
    if let Some(f) = &settings_file
        && !is_absolute(f)
    {
        return Err(format!("--settings-file must be an absolute path: {f}"));
    }
    let settings_env = if native {
        let mut env = sys.env.clone();
        env.remove("MEMORY_NAMESPACE");
        env.insert(
            "MEMORY_HARNESS_CONFIG".into(),
            settings_file.clone().unwrap_or_default(),
        );
        env
    } else {
        sys.env.clone()
    };
    let settings = read_settings(&settings_env, &sys.home);
    let url = match read_flag(rest, "url")?
        .or_else(|| selected_native.then(|| settings.url.clone()).flatten())
        .or_else(|| cfg.map(default_url))
    {
        Some(u) => u,
        None => {
            let mut e = vec!["--url is required when no config file is present".to_owned()];
            e.extend(install_usage());
            return Ok(fail(e));
        }
    };
    let server = normalize_server_url(&url)?;
    let namespace = match read_flag(rest, "namespace")? {
        Some(n) => n,
        None if selected_native => settings.namespace,
        None => match cfg {
            Some(c) => c.default_namespace.clone(),
            None => settings.namespace,
        },
    };
    let aclp = selected_native
        .then(|| settings.aclp_url.clone())
        .flatten()
        .or_else(|| crate::install_paths::aclp_url(&server, cfg));
    let dry = rest.iter().any(|a| a == "--dry-run");
    let path = sys.env.get("PATH").map_or("", String::as_str);
    let hermes = hermes_home(&sys.env);
    let hdir = hermes_dir(&InstallOpts {
        home: sys.home.clone(),
        hermes_home: hermes.clone(),
        ..InstallOpts::default()
    });
    let plan_for_namespace = || {
        plan_for_env(
            &InstallOpts {
                harness: harness.to_owned(),
                bin: hook_binary_path(),
                url: server.clone(),
                namespace: namespace.clone(),
                home: sys.home.clone(),
                settings_file: settings_file.clone(),
                hermes_home: hermes.clone(),
                aclp_url: aclp.clone(),
            },
            &sys.env,
        )
        .map_err(|e| e.0)
    };
    if dry {
        let plan = plan_for_namespace()?;
        let mut out = vec![format!("would install memory hooks for {}:", plan.harness)];
        out.extend(
            plan.targets
                .iter()
                .map(|t| format!("  {} ({:o}, {})", t.path, t.mode, t.merge.as_str())),
        );
        out.extend(
            plan.commands
                .iter()
                .map(|c| format!("  run: {}", c.join(" "))),
        );
        if stale_registry(harness, &sys.home) {
            out.push(format!(
                "  remove: the earlier memory entry in {}",
                registry_path(&sys.home)
            ));
        }
        out.push(String::new());
        out.push(format!("local service: {server}"));
        if let Some(a) = &aclp {
            out.push(format!("aclp endpoint: {a}"));
        }
        out.push(format!("namespace: {namespace}"));
        out.push(String::new());
        out.extend(plan.notes.iter().map(|n| format!("  {n}")));
        if harness == "openclaw" {
            out.push(String::new());
            out.push("would activate with:".to_owned());
            out.extend(activation(aclp.as_deref()).iter().map(|c| {
                format!(
                    "  {}",
                    c.iter()
                        .map(|a| shell_quote(a, false))
                        .collect::<Vec<_>>()
                        .join(" ")
                )
            }));
        }
        if harness == "hermes" {
            out.push(activate_hermes(&hdir, &sys.env, true));
        }
        return Ok(ok(out));
    }
    let plan = plan_for_namespace()?;
    let res = apply(&plan, &sys.home, path).map_err(|e| e.0)?;
    let mut out = vec![format!("installed memory hooks for {}:", plan.harness)];
    out.extend(res.written.iter().map(|p| format!("  {p}")));
    if stale_registry(harness, &sys.home) && remove_stale_memory(&sys.home).map_err(|e| e.0)? {
        out.push(format!(
            "  removed the earlier memory entry from {}",
            registry_path(&sys.home)
        ));
    }
    out.push(String::new());
    out.push(format!("local service: {server}"));
    if let Some(a) = &aclp {
        out.push(format!("aclp endpoint: {a}"));
    }
    out.push(format!("namespace: {namespace}"));
    out.push(String::new());
    out.extend(res.notes.iter().map(|n| format!("  {n}")));
    if harness == "openclaw" {
        out.push(String::new());
        out.extend(activate(
            &activation(aclp.as_deref()),
            sys.env.get("PATH").map(String::as_str),
            &mut |a| run_quiet(a, &sys.home),
        ));
    }
    if harness == "hermes" {
        out.push(activate_hermes(&hdir, &sys.env, false));
    }
    Ok(ok(out))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const OLD: &str = r#"{"version":1,"servers":[
        {"id":"memory","manifest":{"transport":{"type":"stdio","command":"/b/memory","args":["aclp","serve"]}}},
        {"id":"endurance","endpoint":"https://e.example/aclp"}
    ]}"#;

    fn home(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!("memory-install-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".config/aclp")).unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::default(),
        }
    }

    fn seed(sys: &Sys) -> String {
        let path = registry_path(&sys.home);
        std::fs::write(&path, OLD).unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .unwrap_or_else(|e| panic!("{e}"));
        path
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[tokio::test]
    async fn install_removes_only_the_stale_registry_entry_and_records_the_aclp_endpoint() {
        let sys = home("real");
        let path = seed(&sys);
        let r = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        )
        .await;
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            raw.contains("endurance") && !raw.contains("\"serve\""),
            "{raw}"
        );
        let mode = std::fs::metadata(&path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o600);
        let settings = std::fs::read_to_string(format!("{}/.memory/harness.json", sys.home))
            .unwrap_or_default();
        assert!(
            settings.contains("\"aclpUrl\": \"http://127.0.0.1:8788/aclp\""),
            "{settings}"
        );
        assert!(
            r.out
                .iter()
                .any(|l| l == "aclp endpoint: http://127.0.0.1:8788/aclp")
        );
        assert!(
            r.out
                .iter()
                .any(|l| l.contains("removed the earlier memory entry"))
        );

        let again = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        )
        .await;
        assert_eq!(again.exit_code, 0, "{:?}", again.err);
        assert!(!again.out.iter().any(|l| l.contains("earlier memory entry")));
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn dry_run_reports_the_registry_removal_and_changes_nothing() {
        let sys = home("dry");
        let path = seed(&sys);
        let r = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        )
        .await;
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(
            r.out
                .iter()
                .any(|l| l.contains("remove: the earlier memory entry"))
        );
        assert!(
            r.out
                .iter()
                .any(|l| l == "aclp endpoint: http://127.0.0.1:8788/aclp")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap_or_default(), OLD);
        assert!(!std::path::Path::new(&format!("{}/.memory/harness.json", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
