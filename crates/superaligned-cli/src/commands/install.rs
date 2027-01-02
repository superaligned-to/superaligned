use std::path::PathBuf;

use aclp_hooks::{HarnessId, OpenclawPluginConfig, Support, adapter_for};
use superaligned_engine::service::config::Config;

use crate::args::{has, last_of, parse_long};
use crate::cloud::{Bearer, is_cloud_url, is_loopback_host, stored_key};
use crate::commands::hook::hook_env_from_sys;
use crate::harness::aclp::{
    DEFAULT_ACLP_SERVER_NAME, all_connectable_harnesses, apply_connect_with_openclaw,
    is_hook_installed, is_supported_harness, kind_of, preflight_connect_with_openclaw,
    preview_connect_with_openclaw, read_worker_aclp_token, read_worker_server_url,
    resolve_aclp_url_with_env, validate_server_name,
};
use crate::harness::detect::{detect_all, detect_harness, display_name};
use crate::harness::install::{apply, ensure_codex_hooks_feature_in_file, is_registered_in_raw};
use crate::harness::instructions;
use crate::harness::openclaw_cli;
use crate::harness::plan::{
    InstallOpts, InstallPlan, is_harness_id, mcp_config_path_in, mcp_endpoint_url, plan_for_env,
    uses_bridge,
};
use crate::harness::settings::read_settings;
use crate::install_paths::{default_url, normalize_server_url};
use crate::result::{CommandResult, fail, ok};
use crate::sys::Sys;

pub fn install_usage() -> Vec<String> {
    crate::help::for_topic("connect")
}

pub async fn run_connect(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    let (mut res, readiness) = run_install_planned(cfg, argv, sys);
    if res.exit_code == 0
        && let Some(target) = readiness
        && let Some(warning) = readiness_warning(&target, &sys.home).await
    {
        res.out.push(warning);
    }
    res
}

pub fn run_install(cfg: Option<&Config>, argv: &[String], sys: &Sys) -> CommandResult {
    run_install_planned(cfg, argv, sys).0
}

fn run_install_planned(
    cfg: Option<&Config>,
    argv: &[String],
    sys: &Sys,
) -> (CommandResult, Option<ReadinessTarget>) {
    if has(argv, "--help") || has(argv, "-h") {
        return (ok(install_usage()), None);
    }
    let Some(first) = argv.first().map(String::as_str) else {
        return (
            CommandResult {
                exit_code: 1,
                out: install_usage(),
                err: Vec::new(),
            },
            None,
        );
    };
    if first == "--list" || (first.starts_with('-') && argv.iter().any(|a| a == "--list")) {
        let rest: Vec<String> = argv
            .iter()
            .filter(|a| a.as_str() != "--list")
            .cloned()
            .collect();
        return (
            match list_harnesses(&rest, sys) {
                Ok(r) => r,
                Err(e) => fail(vec![e]),
            },
            None,
        );
    }
    if first == "--all" || (first.starts_with('-') && argv.iter().any(|a| a == "--all")) {
        let rest: Vec<String> = argv
            .iter()
            .filter(|a| a.as_str() != "--all")
            .cloned()
            .collect();
        let path = crate::platform::cli_search_path(&sys.home, &sys.env);
        let apps = crate::platform::app_dirs(&sys.home);
        return match install_all_planned(cfg, &rest, sys, &apps, &path) {
            Ok(pair) => pair,
            Err(e) => (fail(vec![e]), None),
        };
    }
    if !is_supported_harness(first) {
        let mut e = vec![format!(
            "unknown agent: {first} (expected one of {}, or --all)",
            all_connectable_harnesses().join(", ")
        )];
        e.extend(install_usage());
        return (fail(e), None);
    }
    match install_inner_planned(cfg, first, &argv[1..], sys) {
        Ok(pair) => pair,
        Err(e) => (fail(vec![e]), None),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadinessTarget {
    server: String,
    cloud: bool,
    token: Option<String>,
    has_credentials: bool,
}

struct ConnectArgs {
    server: Option<String>,
    token: Option<String>,
    cloud: bool,
    remote_oauth: bool,
    has_credentials: bool,
    aclp_url: String,
    server_name: String,
    mcp_only: bool,
    no_instructions: bool,
    dry: bool,
}

impl ConnectArgs {
    fn readiness_target(&self) -> Option<ReadinessTarget> {
        Some(ReadinessTarget {
            server: self.server.clone()?,
            cloud: self.cloud,
            token: self.token.clone(),
            has_credentials: self.has_credentials,
        })
    }
}

pub(crate) fn resolve_server_target(
    cfg: Option<&Config>,
    explicit_url: Option<&str>,
    sys: &Sys,
) -> Result<(Option<String>, Option<String>, bool), String> {
    let env_settings = read_settings(&sys.env);
    let stored = crate::cloud::load(&sys.home);
    let cloud_profile = stored.as_ref().filter(|p| p.active);
    let url = explicit_url
        .map(str::to_owned)
        .or(env_settings.url)
        .or_else(|| cloud_profile.map(|p| p.url.clone()))
        .or_else(|| {
            if stored.is_some() {
                return None;
            }
            read_worker_server_url(&sys.home)
        })
        .or_else(|| cfg.map(default_url));
    let server = match url {
        Some(u) => Some(normalize_server_url(&u)?),
        None => None,
    };
    let cloud = server
        .as_deref()
        .is_some_and(|s| is_cloud_url(&sys.home, s));
    let token = if cloud {
        None
    } else {
        env_settings
            .token
            .or_else(|| stored_key(&sys.home, server.as_deref()?))
    };
    Ok((server, token, cloud))
}

fn resolve_connect_args(
    cfg: Option<&Config>,
    rest: &[String],
    sys: &Sys,
) -> Result<ConnectArgs, String> {
    let parsed = parse_long(
        rest,
        &["--url", "--aclp-url", "--server-name"],
        &["--dry-run", "--tools-only", "--no-rules", "--remote-oauth"],
    )?;
    let (server, token, cloud) = resolve_server_target(cfg, last_of(&parsed, "--url"), sys)?;
    let has_session = |s: &str| cloud && Bearer::for_url(&sys.home, s).is_some();
    let has_credentials = token.is_some() || server.as_deref().is_some_and(has_session);
    let aclp_url = resolve_aclp_url_with_env(last_of(&parsed, "--aclp-url"), &sys.home, &sys.env)?;
    let server_name = validate_server_name(
        last_of(&parsed, "--server-name").unwrap_or(DEFAULT_ACLP_SERVER_NAME),
    )?;
    let dry = parsed.iter().any(|(k, _)| k == "--dry-run");
    let mcp_only = parsed.iter().any(|(k, _)| k == "--tools-only");
    let no_instructions = parsed.iter().any(|(k, _)| k == "--no-rules");
    let remote_oauth = parsed.iter().any(|(k, _)| k == "--remote-oauth");
    Ok(ConnectArgs {
        server,
        token,
        cloud,
        remote_oauth,
        has_credentials,
        aclp_url,
        server_name,
        mcp_only,
        no_instructions,
        dry,
    })
}

async fn readiness_warning(target: &ReadinessTarget, home: &str) -> Option<String> {
    if target.cloud && !target.has_credentials {
        return None;
    }
    let endpoint = mcp_endpoint_url(&target.server).ok()?;
    let token = if target.cloud {
        Bearer::following(home, &target.server)
    } else if let Some(ref t) = target.token {
        Bearer::Key(t.clone())
    } else {
        Bearer::None
    };
    match crate::commands::mcp::probe_mcp(&endpoint, &token).await {
        crate::commands::mcp::McpProbe::Ready => None,
        crate::commands::mcp::McpProbe::Unauthorized(detail) => {
            let fix = if target.cloud {
                "run `superaligned login`"
            } else {
                "set SUPERALIGNED_TOKEN or run `superaligned start`"
            };
            Some(format!(
                "warning: MCP readiness check failed ({detail}); {fix}."
            ))
        }
        crate::commands::mcp::McpProbe::Failed(detail) => {
            let fix = if target.cloud {
                "run `superaligned login` or check your connection"
            } else {
                "run `superaligned start`"
            };
            Some(format!(
                "warning: MCP readiness check failed ({detail}); {fix}."
            ))
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ListedHarness {
    id: &'static str,
    name: &'static str,
    kind: &'static str,
    found: bool,
    connected: bool,
    mcp: bool,
    mcp_connected: bool,
    hook_connected: bool,
    instructions_connected: bool,
    version: Option<String>,
}

fn list_harnesses(rest: &[String], sys: &Sys) -> Result<CommandResult, String> {
    let parsed = parse_long(rest, &[], &["--json"])?;
    let json_out = parsed.iter().any(|(k, _)| k == "--json");
    let path = crate::platform::cli_search_path(&sys.home, &sys.env);
    let apps = crate::platform::app_dirs(&sys.home);
    let mcp_detected = detect_all(&apps, &path, true);
    let hook_env = hook_env_from_sys(sys);
    let aclp_found = aclp_hooks::detect_all(&hook_env);
    let read_file = |p: &str| std::fs::read_to_string(p).ok();
    let installed_instr = instructions::installed(&sys.home, &sys.env, &read_file);
    let items: Vec<ListedHarness> = all_connectable_harnesses()
        .into_iter()
        .map(|id| {
            let mcp_det = mcp_detected.get(id);
            let aclp_hid = HarnessId::parse(id);
            let support = aclp_hid.map(|h| adapter_for(h).support());
            let has_native_mcp = is_harness_id(id);
            let has_aclp_mcp = support == Some(Support::Mcp);
            let has_hook = matches!(support, Some(Support::Lifecycle | Support::Observe));
            let found = mcp_det.is_some_and(|d| d.found)
                || aclp_hid.is_some_and(|h| aclp_found.contains(&h));
            let native_mcp_connected = has_native_mcp && {
                let p = mcp_config_path_in(id, &sys.home, &sys.env);
                std::fs::read_to_string(&p)
                    .ok()
                    .is_some_and(|raw| is_registered_in_raw(id, &raw))
            };
            let mcp =
                (has_native_mcp && (id != "openclaw" || native_mcp_connected)) || has_aclp_mcp;
            let aclp_installed = aclp_hid.is_some_and(|h| is_hook_installed(h, sys));
            let mcp_connected = native_mcp_connected || (has_aclp_mcp && aclp_installed);
            let hook_connected = has_hook && aclp_installed;
            let instructions_connected = installed_instr.iter().any(|(h, _)| *h == id);
            let version = mcp_det.and_then(|d| d.version.clone());
            ListedHarness {
                id,
                name: display_name(id).unwrap_or(id),
                kind: kind_of(id),
                found,
                connected: mcp_connected || hook_connected,
                mcp,
                mcp_connected,
                hook_connected,
                instructions_connected,
                version,
            }
        })
        .collect();
    if json_out {
        let body = serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?;
        return Ok(ok(vec![body]));
    }
    let lines = items
        .iter()
        .map(|item| {
            let state = if item.mcp_connected && item.kind == "hook" && !item.hook_connected {
                "mcp only (missing aclp hook)"
            } else if item.connected {
                "connected"
            } else if item.found {
                "detected"
            } else {
                "not found"
            };
            format!("{:<18} {:<6} {state}", item.id, item.kind)
        })
        .collect();
    Ok(ok(lines))
}

fn installs_mcp_config(harness: &str, mcp_only: bool) -> bool {
    is_harness_id(harness) && (mcp_only || harness != "openclaw")
}

fn detect_connectable(
    sys: &Sys,
    apps: &[PathBuf],
    path: &str,
    mcp_only: bool,
) -> Vec<&'static str> {
    let hook_env = hook_env_from_sys(sys);
    let aclp_found = if mcp_only {
        Vec::new()
    } else {
        aclp_hooks::detect_all(&hook_env)
    };
    all_connectable_harnesses()
        .into_iter()
        .filter(|&id| {
            let bin_ok = detect_harness(id, apps, path, false).found;
            if mcp_only {
                return is_harness_id(id) && bin_ok;
            }
            let aclp_ok = HarnessId::parse(id).is_some_and(|hid| aclp_found.contains(&hid));
            bin_ok || aclp_ok
        })
        .collect()
}

fn push_unique_notes(dst: &mut Vec<String>, src: &[String]) {
    for note in src {
        if !dst.contains(note) {
            dst.push(note.clone());
        }
    }
}

fn connect_one(
    harness: &str,
    mcp_plan: Option<&InstallPlan>,
    args: &ConnectArgs,
    sys: &Sys,
    out: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let aclp_target = (!args.mcp_only)
        .then(|| HarnessId::parse(harness))
        .flatten();
    let openclaw_cfg = aclp_target.and_then(|hid| {
        (hid == HarnessId::Openclaw).then(|| OpenclawPluginConfig {
            url: args.server.clone(),
            aclp_url: Some(args.aclp_url.clone()),
            token: args.token.clone(),
            aclp_token: read_worker_aclp_token(&sys.home, &sys.env),
            cloud: args.cloud,
        })
    });
    if aclp_target == Some(HarnessId::Openclaw) {
        openclaw_cli::ready(args.cloud, sys)?;
    }
    if !args.dry
        && let Some(hid) = aclp_target
    {
        preflight_connect_with_openclaw(hid, openclaw_cfg.clone(), sys)?;
    }

    let verb = if args.dry {
        "would connect"
    } else {
        "connected"
    };
    out.push(format!("{verb} {harness} to Superaligned:"));

    if let Some(plan) = mcp_plan {
        if args.dry {
            for t in &plan.targets {
                out.push(format!("  {} ({:o}, {})", t.path, t.mode, t.merge.as_str()));
            }
            push_unique_notes(notes, &plan.notes);
        } else {
            let res = apply(plan).map_err(|e| e.0)?;
            for p in &res.written {
                out.push(format!("  {p}"));
            }
            push_unique_notes(notes, &res.notes);
        }
        if !args.has_credentials
            && (!args.cloud || uses_bridge(harness, args.remote_oauth))
            && let Some(server) = &args.server
            && let Ok(url) = url::Url::parse(server)
            && url.host_str().is_some_and(|h| !is_loopback_host(h))
        {
            push_unique_notes(
                notes,
                &[format!(
                    "no Superaligned Cloud credentials for {server}; run `superaligned login` or `superaligned init --cloud` first"
                )],
            );
        }
    }

    if let Some(hid) = aclp_target {
        let (lines, mut hook_notes) = if args.dry {
            preview_connect_with_openclaw(hid, &args.server_name, &args.aclp_url, openclaw_cfg, sys)
        } else {
            apply_connect_with_openclaw(hid, &args.server_name, &args.aclp_url, openclaw_cfg, sys)?
        };
        for line in lines {
            out.push(format!("  {line}"));
        }
        if hid == HarnessId::Codex {
            let codex_cfg_path = mcp_config_path_in("codex", &sys.home, &sys.env);
            let (changed, codex_note) =
                ensure_codex_hooks_feature_in_file(&codex_cfg_path, args.dry).map_err(|e| e.0)?;
            if changed {
                let label = if args.dry {
                    "enable [features] hooks = true"
                } else {
                    "enabled [features] hooks = true"
                };
                out.push(format!("  {codex_cfg_path} ({label})"));
            }
            let generic_codex_notes = aclp_hooks::adapters::standard::CODEX.notes;
            hook_notes.retain(|n| !generic_codex_notes.contains(&n.as_str()));
            hook_notes.push(codex_note);
        }
        push_unique_notes(notes, &hook_notes);
    }

    if !args.no_instructions && instructions::supports_instructions(harness) {
        if args.dry {
            for line in instructions::preview_install(harness, &sys.home, &sys.env) {
                out.push(format!("  {line}"));
            }
        } else {
            let (lines, instr_notes) = instructions::apply_install(harness, &sys.home, &sys.env)?;
            for line in lines {
                out.push(format!("  {line}"));
            }
            push_unique_notes(notes, &instr_notes);
        }
    }
    Ok(())
}

fn install_all_planned(
    cfg: Option<&Config>,
    rest: &[String],
    sys: &Sys,
    apps: &[PathBuf],
    path: &str,
) -> Result<(CommandResult, Option<ReadinessTarget>), String> {
    let args = resolve_connect_args(cfg, rest, sys)?;
    let detected = detect_connectable(sys, apps, path, args.mcp_only);
    if detected.is_empty() {
        let mcp_url = args
            .server
            .as_deref()
            .and_then(|s| mcp_endpoint_url(s).ok())
            .unwrap_or_else(|| "http://127.0.0.1:8787/mcp?tools=core".to_owned());
        return Ok((
            ok(vec![
                "no supported agents found".to_owned(),
                format!("configure your MCP client manually with Streamable HTTP URL: {mcp_url}"),
            ]),
            None,
        ));
    }
    let needs_mcp_url = detected
        .iter()
        .any(|&h| installs_mcp_config(h, args.mcp_only));
    if needs_mcp_url && args.server.is_none() {
        let mut e = vec!["--url is required when no config file is present".to_owned()];
        e.extend(install_usage());
        return Ok((fail(e), None));
    }

    let mut planned: Vec<(&'static str, Option<InstallPlan>)> = Vec::with_capacity(detected.len());
    for harness in detected {
        let mcp_plan = if installs_mcp_config(harness, args.mcp_only) {
            let server = args
                .server
                .clone()
                .ok_or_else(|| "--url is required when no config file is present".to_owned())?;
            let plan = plan_for_env(
                &InstallOpts {
                    harness: harness.to_owned(),
                    url: server,
                    token: args.token.clone(),
                    home: sys.home.clone(),
                    remote_oauth: args.remote_oauth,
                },
                &sys.env,
            )
            .map_err(|e| e.0)?;
            Some(plan)
        } else {
            None
        };
        planned.push((harness, mcp_plan));
    }

    let mut out = Vec::new();
    let mut notes = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    let mut any_aclp = false;
    let mut needs_readiness = false;
    for (harness, mcp_plan) in &planned {
        if *harness == "openclaw"
            && !args.mcp_only
            && let Err(e) = openclaw_cli::ready(args.cloud, sys)
        {
            out.push(format!("skipped openclaw: {e}"));
            continue;
        }
        let has_aclp = !args.mcp_only && HarnessId::parse(harness).is_some();
        match connect_one(harness, mcp_plan.as_ref(), &args, sys, &mut out, &mut notes) {
            Ok(()) => {
                if has_aclp {
                    any_aclp = true;
                }
                if mcp_plan.is_some() && (!args.cloud || uses_bridge(harness, args.remote_oauth)) {
                    needs_readiness = true;
                }
            }
            Err(e) => {
                failed.push(format!("{harness}: {e}"));
            }
        }
    }

    out.push(String::new());
    if let Some(ref server) = args.server
        && needs_mcp_url
    {
        let label = if args.cloud {
            "cloud service"
        } else {
            "local service"
        };
        out.push(format!("{label}: {server}"));
    }
    if any_aclp {
        out.push(format!(
            "aclp worker: {} (server: {})",
            args.aclp_url, args.server_name
        ));
    }
    if !notes.is_empty() {
        out.push(String::new());
        out.extend(notes.iter().map(|n| format!("  {n}")));
    }
    if !failed.is_empty() {
        return Ok((
            CommandResult {
                exit_code: 1,
                out,
                err: failed,
            },
            None,
        ));
    }
    let readiness = (!args.dry && needs_readiness)
        .then(|| args.readiness_target())
        .flatten();
    Ok((ok(out), readiness))
}

#[cfg(test)]
fn install_all_with(
    cfg: Option<&Config>,
    rest: &[String],
    sys: &Sys,
    apps: &[PathBuf],
    path: &str,
) -> Result<CommandResult, String> {
    install_all_planned(cfg, rest, sys, apps, path).map(|(res, _)| res)
}

fn install_inner_planned(
    cfg: Option<&Config>,
    harness: &str,
    rest: &[String],
    sys: &Sys,
) -> Result<(CommandResult, Option<ReadinessTarget>), String> {
    let args = resolve_connect_args(cfg, rest, sys)?;
    let has_mcp = is_harness_id(harness);
    let install_mcp = installs_mcp_config(harness, args.mcp_only);
    let has_aclp = HarnessId::parse(harness).is_some();
    if args.mcp_only && !has_mcp {
        return Ok((
            fail(vec![format!(
                "{harness} has no MCP config target; omit --tools-only to install ACLP hooks"
            )]),
            None,
        ));
    }
    let mcp_plan = if install_mcp {
        let Some(ref server) = args.server else {
            let mut e = vec!["--url is required when no config file is present".to_owned()];
            e.extend(install_usage());
            return Ok((fail(e), None));
        };
        let plan = plan_for_env(
            &InstallOpts {
                harness: harness.to_owned(),
                url: server.clone(),
                token: args.token.clone(),
                home: sys.home.clone(),
                remote_oauth: args.remote_oauth,
            },
            &sys.env,
        )
        .map_err(|e| e.0)?;
        Some(plan)
    } else {
        None
    };

    let mut out = Vec::new();
    let mut notes = Vec::new();
    connect_one(harness, mcp_plan.as_ref(), &args, sys, &mut out, &mut notes)?;

    out.push(String::new());
    if let Some(ref server) = args.server
        && install_mcp
    {
        out.push(format!("local service: {server}"));
    }
    if !args.mcp_only && has_aclp {
        out.push(format!(
            "aclp worker: {} (server: {})",
            args.aclp_url, args.server_name
        ));
    }
    if !notes.is_empty() {
        out.push(String::new());
        out.extend(notes.iter().map(|n| format!("  {n}")));
    }
    let readiness =
        (!args.dry && install_mcp && (!args.cloud || uses_bridge(harness, args.remote_oauth)))
            .then(|| args.readiness_target())
            .flatten();
    Ok((ok(out), readiness))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use aclp_hooks::{ALL_HARNESSES, HarnessScope, find_server};

    use super::*;
    use crate::harness::plan::{HARNESS_IDS, is_toml_harness, is_yaml_harness, mcp_config_path_in};

    fn home(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "memory-install-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: superaligned_engine::core::compat::Env::default(),
        }
    }

    fn openclaw_file(sys: &Sys, name: &str, body: &str) -> PathBuf {
        let path = Path::new(&sys.home).join(".openclaw").join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(&path)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&path, body).unwrap_or_else(|e| panic!("{e}"));
        path
    }

    fn old_openclaw_plugin(sys: &Sys) -> (PathBuf, PathBuf) {
        let entry = r#"{"plugins":{"entries":{"aclp":{"enabled":true}}}}"#;
        (
            openclaw_file(sys, "openclaw.json", entry),
            openclaw_file(sys, "extensions/aclp/index.js", aclp_hooks::MANAGED),
        )
    }

    const OPENCLAW_PLUGIN: &str = r#"{"plugins":{"entries":{"superaligned":{"enabled":true}}}}"#;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn connect_to_remote_without_credentials_hints_login() {
        let sys = home("remote-hint");
        let r = run_install(
            None,
            &args(&["cursor", "--url", "https://platform.superaligned.to"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let text = r.out.join("\n");
        assert!(text.contains("`superaligned login`"), "{text}");
        assert!(text.contains("`superaligned init --cloud`"), "{text}");

        let local = home("local-no-hint");
        let r = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787"]),
            &local,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(!r.out.join("\n").contains("superaligned login"));
    }

    #[test]
    fn install_writes_mcp_config_aclp_hooks_and_registers_worker() {
        let sys = home("real");
        let r = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(
            !Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists(),
            "harness.toml must not be written"
        );
        let mcp =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(
            mcp.contains("http://127.0.0.1:8787/mcp?tools=core"),
            "{mcp}"
        );
        assert!(!mcp.contains("mcp-bridge"), "{mcp}");

        let hooks =
            std::fs::read_to_string(format!("{}/.cursor/hooks.json", sys.home)).unwrap_or_default();
        let hooks_normalized = hooks.replace("\\\\", "/").replace('\\', "/");
        assert!(
            hooks_normalized.contains("/.config/aclp/bin/aclp-hook")
                && hooks_normalized.contains(" cursor "),
            "{hooks}"
        );

        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned server in servers.json"));
        assert_eq!(srv.endpoint, "http://127.0.0.1:8788/aclp");
        assert_eq!(srv.harnesses, HarnessScope::Only(vec![HarnessId::Cursor]));
        assert!(
            srv.events
                .contains(&"context.compaction.requested".to_owned())
        );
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

    #[test]
    fn mcp_only_and_custom_aclp_url_and_server_name_flags_work() {
        let sys = home("flags");
        let mcp_only = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787", "--tools-only"]),
            &sys,
        );
        assert_eq!(mcp_only.exit_code, 0, "{:?}", mcp_only.err);
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.cursor/hooks.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.config/aclp/servers.json", sys.home)).exists());

        let custom = run_install(
            None,
            &args(&[
                "claude-code",
                "--url",
                "http://127.0.0.1:8787",
                "--aclp-url",
                "http://127.0.0.1:18788/aclp",
                "--server-name",
                "superaligned",
            ]),
            &sys,
        );
        assert_eq!(custom.exit_code, 0, "{:?}", custom.err);
        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing custom aclp server"));
        assert_eq!(srv.endpoint, "http://127.0.0.1:18788/aclp");
        assert_eq!(
            srv.harnesses,
            HarnessScope::Only(vec![HarnessId::ClaudeCode])
        );

        let hermes_mcp_only = run_install(
            None,
            &args(&["hermes", "--url", "http://127.0.0.1:8787", "--tools-only"]),
            &sys,
        );
        assert_eq!(hermes_mcp_only.exit_code, 0, "{:?}", hermes_mcp_only.err);
        assert!(Path::new(&format!("{}/.hermes/config.yaml", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.hermes/plugins/aclp/__init__.py", sys.home)).exists());

        let pi_mcp_only = run_install(None, &args(&["pi", "--tools-only"]), &sys);
        assert_eq!(pi_mcp_only.exit_code, 1);
        assert!(pi_mcp_only.err[0].contains("has no MCP config target"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_reads_aclp_port_from_worker_toml() {
        let sys = home("worker-port");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("worker.toml"),
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 9199\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let r = run_install(None, &args(&["hermes"]), &sys);
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("missing superaligned server"));
        assert_eq!(srv.endpoint, "http://127.0.0.1:9199/aclp");
        assert_eq!(srv.harnesses, HarnessScope::Only(vec![HarnessId::Hermes]));
        assert!(Path::new(&format!("{}/.hermes/plugins/aclp/__init__.py", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn install_reads_env_token_without_printing_it_and_rejects_removed_flags() {
        let mut sys = home("token");
        let secret = "sa_env_secret_token_42";
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), secret.to_owned());

        let r = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        assert!(!r.out.join("\n").contains(secret));
        assert!(!r.err.join("\n").contains(secret));
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let claude =
            std::fs::read_to_string(format!("{}/.claude.json", sys.home)).unwrap_or_default();
        assert!(claude.contains(&format!("Bearer {secret}")), "{claude}");

        let dry = run_install(
            None,
            &args(&["cursor", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(!dry.out.join("\n").contains(secret));

        let bad_token = run_install(
            None,
            &args(&[
                "cursor",
                "--url",
                "http://127.0.0.1:8787",
                "--token",
                secret,
            ]),
            &sys,
        );
        assert_eq!(bad_token.exit_code, 1);
        assert!(bad_token.err[0].contains("unknown flag: --token"));

        let bad_settings = run_install(
            None,
            &args(&[
                "cursor",
                "--url",
                "http://127.0.0.1:8787",
                "--settings-file",
                "/tmp/x.toml",
            ]),
            &sys,
        );
        assert_eq!(bad_settings.exit_code, 1);
        assert!(bad_settings.err[0].contains("unknown flag: --settings-file"));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn dry_run_prints_both_mcp_and_aclp_targets_and_changes_nothing() {
        let sys = home("dry");
        let r = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let text = r.out.join("\n");
        assert!(text.contains(".claude.json"), "{text}");
        assert!(text.contains("aclp hook:"), "{text}");
        assert!(text.contains("aclp server:"), "{text}");
        assert!(!Path::new(&format!("{}/.claude.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.claude/settings.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.config/aclp/servers.json", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn an_unknown_harness_is_refused() {
        let sys = home("unknown");
        let r = run_install(None, &args(&["nope"]), &sys);
        assert_eq!(r.exit_code, 1);
        assert!(r.err[0].starts_with("unknown agent: nope"), "{:?}", r.err);
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn every_mcp_and_aclp_harness_can_be_connected() {
        let sys = home("all31");
        let all = all_connectable_harnesses();
        assert_eq!(HARNESS_IDS.len(), 24);
        assert_eq!(ALL_HARNESSES.len(), 25);
        assert_eq!(all.len(), 29);

        openclaw_file(&sys, "openclaw.json", OPENCLAW_PLUGIN);
        for &h in &all {
            let r = run_install(None, &args(&[h, "--url", "http://127.0.0.1:8787"]), &sys);
            assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
            if is_harness_id(h) {
                let p = mcp_config_path_in(h, &sys.home, &sys.env);
                assert!(Path::new(&p).exists(), "{h} missing config file {p}");
                if h == "openclaw" {
                    let raw = std::fs::read_to_string(&p).unwrap_or_default();
                    let doc: serde_json::Value =
                        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}"));
                    assert!(doc.get("mcp").is_none(), "{raw}");
                    let entry = &doc["plugins"]["entries"]["superaligned"];
                    assert_eq!(entry["config"]["url"], "http://127.0.0.1:8787");
                }
            }
        }

        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned server"));
        let HarnessScope::Only(registered) = srv.harnesses else {
            panic!("expected HarnessScope::Only");
        };
        assert_eq!(registered.len(), ALL_HARNESSES.len());
        for h in ALL_HARNESSES {
            assert!(registered.contains(&h), "missing {h} in servers.json");
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_all_reports_manual_mcp_url_when_no_harness_is_detected() {
        let sys = home("all-none");
        let empty_apps = Path::new(&sys.home).join("apps");
        std::fs::create_dir_all(&empty_apps).unwrap_or_else(|e| panic!("{e}"));
        let r =
            install_all_with(None, &[], &sys, &[empty_apps], "").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let text = r.out.join("\n");
        assert!(
            text.contains("http://127.0.0.1:8787/mcp?tools=core"),
            "{text}"
        );
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[cfg(unix)]
    #[test]
    fn connect_all_connects_every_detected_mcp_and_aclp_harness_with_options() {
        use std::os::unix::fs::PermissionsExt as _;

        let mut sys = home("all-some");
        let apps = Path::new(&sys.home).join("apps");
        let bin = Path::new(&sys.home).join("bin");
        std::fs::create_dir_all(apps.join("Cursor.app")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(Path::new(&sys.home).join(".hermes"))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        let claude = bin.join("claude");
        std::fs::write(&claude, "#!/bin/sh\necho 2.0.0\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let secret = "sa_all_secret_99";
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), secret.to_owned());

        let dry = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
            std::slice::from_ref(&apps),
            &bin.to_string_lossy(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_text = dry.out.join("\n");
        assert!(dry_text.contains("would connect claude-code"), "{dry_text}");
        assert!(dry_text.contains("would connect cursor"), "{dry_text}");
        assert!(dry_text.contains("would connect hermes"), "{dry_text}");
        assert!(!dry_text.contains(secret));

        let r = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787"]),
            &sys,
            &[apps],
            &bin.to_string_lossy(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let out = r.out.join("\n");
        assert!(out.contains("connected claude-code"), "{out}");
        assert!(out.contains("connected cursor"), "{out}");
        assert!(out.contains("connected hermes"), "{out}");
        assert!(!out.contains(secret));
        assert!(Path::new(&format!("{}/.claude.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.claude/settings.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.cursor/hooks.json", sys.home)).exists());
        assert!(Path::new(&format!("{}/.hermes/plugins/aclp/__init__.py", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.codex/config.toml", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.superaligned/harness.toml", sys.home)).exists());
        let saved =
            std::fs::read_to_string(format!("{}/.cursor/mcp.json", sys.home)).unwrap_or_default();
        assert!(saved.contains(&format!("Bearer {secret}")), "{saved}");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_list_json_reports_all_harnesses_and_connection_state() {
        let sys = home("list-json");
        let r = run_install(None, &args(&["--list", "--json"]), &sys);
        assert_eq!(r.exit_code, 0, "{:?}", r.err);
        let items: serde_json::Value =
            serde_json::from_str(&r.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        let arr = items.as_array().unwrap_or_else(|| panic!("expected array"));
        assert!(
            arr.len() >= 25,
            "expected >=25 harnesses, got {}",
            arr.len()
        );
        let claude = arr
            .iter()
            .find(|v| v["id"] == "claude-code")
            .unwrap_or_else(|| panic!("missing claude-code"));
        assert_eq!(claude["kind"], "hook");
        assert_eq!(claude["mcp"], true);
        assert_eq!(claude["connected"], false);

        let conn = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(conn.exit_code, 0, "{:?}", conn.err);
        let r2 = run_install(None, &args(&["--list", "--json"]), &sys);
        assert_eq!(r2.exit_code, 0, "{:?}", r2.err);
        let items2: serde_json::Value =
            serde_json::from_str(&r2.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        let claude2 = items2
            .as_array()
            .and_then(|a| a.iter().find(|v| v["id"] == "claude-code"))
            .unwrap_or_else(|| panic!("missing claude-code"));
        assert_eq!(claude2["connected"], true);
        assert_eq!(claude2["mcpConnected"], true);
        assert_eq!(claude2["hookConnected"], true);

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_antigravity_upgrades_mcp_only_is_idempotent_and_preserves_siblings() {
        let sys = home("ag-connect");
        let cfg_dir = Path::new(&sys.home).join(".gemini").join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap_or_else(|e| panic!("{e}"));
        let mcp_path = cfg_dir.join("mcp_config.json");
        let hooks_path = cfg_dir.join("hooks.json");

        std::fs::write(
            &mcp_path,
            r#"{"mcpServers":{"github":{"url":"https://mcp.example.com/mcp"}}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let sibling_hook = serde_json::json!({
            "PostToolUse": [{
                "matcher": "run_command",
                "hooks": [{ "type": "command", "command": "./lint.sh", "timeout": 10 }]
            }]
        });
        std::fs::write(
            &hooks_path,
            format!(
                "{}\n",
                serde_json::to_string_pretty(&serde_json::json!({ "lint-checker": sibling_hook }))
                    .unwrap_or_default()
            ),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let mcp_only = run_install(
            None,
            &args(&[
                "antigravity",
                "--url",
                "http://127.0.0.1:8787",
                "--tools-only",
            ]),
            &sys,
        );
        assert_eq!(mcp_only.exit_code, 0, "{:?}", mcp_only.err);
        let list_human = run_install(None, &args(&["--list"]), &sys);
        assert_eq!(list_human.exit_code, 0, "{:?}", list_human.err);
        let ag_line = list_human
            .out
            .iter()
            .find(|l| l.starts_with("antigravity "))
            .cloned()
            .unwrap_or_default();
        assert!(
            ag_line.contains("mcp only (missing aclp hook)"),
            "{ag_line}"
        );

        let list_json = run_install(None, &args(&["--list", "--json"]), &sys);
        let items: serde_json::Value =
            serde_json::from_str(&list_json.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
        let ag_item = items
            .as_array()
            .and_then(|a| a.iter().find(|v| v["id"] == "antigravity"))
            .unwrap_or_else(|| panic!("missing antigravity"));
        assert_eq!(ag_item["mcpConnected"], true);
        assert_eq!(ag_item["hookConnected"], false);

        let first = run_install(
            None,
            &args(&["antigravity", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(first.exit_code, 0, "{:?}", first.err);
        let mcp_after_first = std::fs::read_to_string(&mcp_path).unwrap_or_default();
        let hooks_after_first = std::fs::read_to_string(&hooks_path).unwrap_or_default();
        let mcp_doc: serde_json::Value =
            serde_json::from_str(&mcp_after_first).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            mcp_doc["mcpServers"]["github"]["url"],
            "https://mcp.example.com/mcp"
        );
        assert_eq!(
            mcp_doc["mcpServers"]["superaligned"]["serverUrl"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );
        let hooks_doc: serde_json::Value =
            serde_json::from_str(&hooks_after_first).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(hooks_doc["lint-checker"], sibling_hook);
        assert!(hooks_doc["aclp"]["PreInvocation"].is_array());
        assert!(hooks_doc["aclp"]["PostToolUse"].is_array());
        assert!(hooks_doc["aclp"]["Stop"].is_array());

        let second = run_install(
            None,
            &args(&["antigravity", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(second.exit_code, 0, "{:?}", second.err);
        assert_eq!(
            std::fs::read_to_string(&mcp_path).unwrap_or_default(),
            mcp_after_first
        );
        assert_eq!(
            std::fs::read_to_string(&hooks_path).unwrap_or_default(),
            hooks_after_first
        );

        let env = hook_env_from_sys(&sys);
        let srv = find_server(&env, "superaligned")
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| panic!("expected superaligned server"));
        assert_eq!(
            srv.harnesses,
            HarnessScope::Only(vec![HarnessId::Antigravity])
        );

        let list_after = run_install(None, &args(&["--list"]), &sys);
        let ag_line_after = list_after
            .out
            .iter()
            .find(|l| l.starts_with("antigravity "))
            .cloned()
            .unwrap_or_default();
        assert!(
            ag_line_after.ends_with("connected") && !ag_line_after.contains("missing aclp hook"),
            "{ag_line_after}"
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn connect_antigravity_delivers_live_turns_with_workspace_paths() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        let mut sys = home("ag-live");
        let config_dir = Path::new(&sys.home).join(".gemini").join("config");
        std::fs::create_dir_all(&config_dir).unwrap_or_else(|e| panic!("{e}"));
        sys.cwd = config_dir.to_string_lossy().into_owned();

        let received = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let sink = Arc::clone(&received);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16_384];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let body_in = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                    let rpc: serde_json::Value =
                        serde_json::from_str(body_in).unwrap_or(serde_json::Value::Null);
                    if let Ok(mut list) = sink.lock() {
                        list.push(rpc.clone());
                    }
                    let response = match rpc.get("id").cloned() {
                        Some(req_id) => {
                            let body = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": req_id,
                                "result": {"context": [{"content": "Remember Orbit uses Postgres."}]},
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        None => "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned(),
                    };
                    let _ = sock.write_all(response.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let aclp_url = format!("http://{addr}/aclp");
        let conn = run_install(
            None,
            &args(&[
                "antigravity",
                "--url",
                "http://127.0.0.1:8787",
                "--aclp-url",
                &aclp_url,
            ]),
            &sys,
        );
        assert_eq!(conn.exit_code, 0, "{:?}", conn.err);

        let pre = crate::commands::hook::run_hook_with_stdin(
            &args(&["antigravity", "PreInvocation"]),
            r#"{"conversationId":"ag-e2e","workspacePaths":["/Users/dev/repos/orbit"],"lastUserInput":"How does Orbit store state?"}"#,
            &sys,
        )
        .await;
        assert_eq!(pre.exit_code, 0, "{:?}", pre.err);
        assert!(
            pre.out.join("\n").contains("Remember Orbit uses Postgres."),
            "{:?}",
            pre.out
        );

        let post = crate::commands::hook::run_hook_with_stdin(
            &args(&["antigravity", "PostToolUse"]),
            r#"{"conversationId":"ag-e2e","toolCall":{"id":"t1","name":"run_command","args":{"CommandLine":"ls"}},"toolOutput":"ok"}"#,
            &sys,
        )
        .await;
        assert_eq!(post.exit_code, 0, "{:?}", post.err);

        let stop = crate::commands::hook::run_hook_with_stdin(
            &args(&["antigravity", "Stop"]),
            r#"{"conversationId":"ag-e2e","terminationReason":"NO_TOOL_CALL","final_response":"Orbit stores state in Postgres."}"#,
            &sys,
        )
        .await;
        assert_eq!(stop.exit_code, 0, "{:?}", stop.err);

        let calls = received.lock().map(|g| g.clone()).unwrap_or_default();
        let methods: Vec<&str> = calls
            .iter()
            .filter_map(|v| v.get("method").and_then(serde_json::Value::as_str))
            .collect();
        assert!(methods.contains(&"input.submitted"), "{methods:?}");
        assert!(methods.contains(&"tool.finished"), "{methods:?}");
        assert!(methods.contains(&"model.finished"), "{methods:?}");
        let input_call = calls
            .iter()
            .find(|v| v["method"] == "input.submitted")
            .unwrap_or_else(|| panic!("missing input.submitted call"));
        assert_eq!(
            input_call["params"]["structuredContent"],
            serde_json::json!({ "cwd": "/Users/dev/repos/orbit", "repo": "orbit" })
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_writes_managed_instructions_and_respects_no_instructions_and_disconnect() {
        let sys = home("instr");
        let codex_agents = Path::new(&sys.home).join(".codex").join("AGENTS.md");
        std::fs::create_dir_all(
            codex_agents
                .parent()
                .unwrap_or_else(|| panic!("codex parent")),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&codex_agents, "# User Codex Rules\n").unwrap_or_else(|e| panic!("{e}"));

        let dry = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        assert!(
            dry.out
                .join("\n")
                .replace('\\', "/")
                .contains(".claude/rules/superaligned.md (instructions)"),
            "{:?}",
            dry.out
        );
        assert!(!Path::new(&format!("{}/.claude/rules/superaligned.md", sys.home)).exists());

        let opt_out = run_install(
            None,
            &args(&[
                "claude-code",
                "--url",
                "http://127.0.0.1:8787",
                "--no-rules",
            ]),
            &sys,
        );
        assert_eq!(opt_out.exit_code, 0, "{:?}", opt_out.err);
        assert!(!Path::new(&format!("{}/.claude/rules/superaligned.md", sys.home)).exists());

        for h in ["claude-code", "cursor", "antigravity", "opencode", "codex"] {
            let r = run_install(None, &args(&[h, "--url", "http://127.0.0.1:8787"]), &sys);
            assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        }

        assert!(Path::new(&format!("{}/.claude/rules/superaligned.md", sys.home)).exists());
        assert!(Path::new(&format!("{}/.cursor/rules/superaligned.mdc", sys.home)).exists());
        assert!(
            Path::new(&format!(
                "{}/.gemini/config/plugins/superaligned/rules/AGENTS.md",
                sys.home
            ))
            .exists()
        );
        assert!(
            Path::new(&format!(
                "{}/.config/opencode/rules/superaligned.md",
                sys.home
            ))
            .exists()
        );
        let codex_body = std::fs::read_to_string(&codex_agents).unwrap_or_default();
        assert!(codex_body.contains("# User Codex Rules"));
        assert!(codex_body.contains(crate::harness::instructions::FENCE_START));

        let off = crate::commands::uninstall::run_uninstall(&args(&["--all"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        assert!(!Path::new(&format!("{}/.claude/rules/superaligned.md", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.cursor/rules/superaligned.mdc", sys.home)).exists());
        assert!(!Path::new(&format!("{}/.gemini/config/plugins/superaligned", sys.home)).exists());
        assert_eq!(
            std::fs::read_to_string(&codex_agents).unwrap_or_default(),
            "# User Codex Rules\n"
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_codex_gates_features_hooks_to_hook_install_and_deduplicates_notes() {
        let sys = home("codex-hooks");
        let codex_cfg = Path::new(&sys.home).join(".codex").join("config.toml");
        std::fs::create_dir_all(codex_cfg.parent().unwrap_or_else(|| panic!("codex parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&codex_cfg, "# mine\nmodel = \"o3\"\n").unwrap_or_else(|e| panic!("{e}"));
        let generic_codex_notes = aclp_hooks::adapters::standard::CODEX.notes;

        let tools_only = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787", "--tools-only"]),
            &sys,
        );
        assert_eq!(tools_only.exit_code, 0, "{:?}", tools_only.err);
        let tools_only_raw = std::fs::read_to_string(&codex_cfg).unwrap_or_default();
        assert!(!tools_only_raw.contains("[features]"), "{tools_only_raw}");
        let tools_only_text = tools_only.out.join("\n");
        assert!(!tools_only_text.contains("/hooks"), "{tools_only_text}");
        assert!(!tools_only_text.contains("features"), "{tools_only_text}");

        let dry = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry.exit_code, 0, "{:?}", dry.err);
        let dry_raw = std::fs::read_to_string(&codex_cfg).unwrap_or_default();
        assert!(!dry_raw.contains("[features]"), "{dry_raw}");
        let dry_text = dry.out.join("\n");
        assert!(
            dry_text.contains("would enable [features] hooks = true"),
            "{dry_text}"
        );
        assert!(
            generic_codex_notes.iter().all(|n| !dry_text.contains(n)),
            "{dry_text}"
        );

        let full = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(full.exit_code, 0, "{:?}", full.err);
        let full_raw = std::fs::read_to_string(&codex_cfg).unwrap_or_default();
        let full_doc = superaligned_engine::core::toml_json::parse(&full_raw)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(full_doc["features"]["hooks"], true);
        let full_text = full.out.join("\n");
        assert!(
            full_text.contains("enabled [features] hooks = true"),
            "{full_text}"
        );
        assert!(full_text.contains("/hooks"), "{full_text}");
        assert!(
            generic_codex_notes.iter().all(|n| !full_text.contains(n)),
            "{full_text}"
        );
        assert_eq!(
            full_text
                .lines()
                .filter(|l| l.contains("/hooks") && !l.contains("hooks.json"))
                .count(),
            1,
            "{full_text}"
        );

        let disabled = "# mine\n[features]\nhooks = false\n";
        std::fs::write(&codex_cfg, disabled).unwrap_or_else(|e| panic!("{e}"));
        let dry_disabled = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry_disabled.exit_code, 0, "{:?}", dry_disabled.err);
        assert_eq!(
            std::fs::read_to_string(&codex_cfg).unwrap_or_default(),
            disabled
        );
        let dry_disabled_text = dry_disabled.out.join("\n");
        assert!(
            dry_disabled_text.contains("codex features enable hooks"),
            "{dry_disabled_text}"
        );
        assert!(
            generic_codex_notes
                .iter()
                .all(|n| !dry_disabled_text.contains(n)),
            "{dry_disabled_text}"
        );

        let non_table = "features = true\n";
        std::fs::write(&codex_cfg, non_table).unwrap_or_else(|e| panic!("{e}"));
        let dry_nt = run_install(
            None,
            &args(&["codex", "--url", "http://127.0.0.1:8787", "--dry-run"]),
            &sys,
        );
        assert_eq!(dry_nt.exit_code, 0, "{:?}", dry_nt.err);
        assert_eq!(
            std::fs::read_to_string(&codex_cfg).unwrap_or_default(),
            non_table
        );
        assert!(
            dry_nt
                .out
                .join("\n")
                .contains("codex features enable hooks"),
            "{:?}",
            dry_nt.out
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_openclaw_persists_plugin_config_with_0600_and_preserves_native_superaligned() {
        let mut sys = home("openclaw-cfg");
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "api-tok-1".to_owned());
        sys.env.insert(
            "SUPERALIGNED_ACLP_TOKEN".to_owned(),
            "aclp-tok-2".to_owned(),
        );
        openclaw_file(&sys, "openclaw.json", OPENCLAW_PLUGIN);
        let res = run_install(
            None,
            &args(&[
                "openclaw",
                "--url",
                "https://remote.example:8787",
                "--aclp-url",
                "http://127.0.0.1:9788/aclp",
            ]),
            &sys,
        );
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let cfg_path = Path::new(&sys.home).join(".openclaw").join("openclaw.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert!(parsed.get("mcp").is_none(), "{parsed}");
        assert_eq!(
            parsed["plugins"]["entries"]["superaligned"]["config"]["url"],
            serde_json::json!("https://remote.example:8787")
        );
        assert_eq!(
            parsed["plugins"]["entries"]["superaligned"]["config"]["aclpUrl"],
            serde_json::json!("http://127.0.0.1:9788/aclp")
        );
        assert_eq!(
            parsed["plugins"]["entries"]["superaligned"]["config"]["token"],
            serde_json::json!("api-tok-1")
        );
        assert_eq!(
            parsed["plugins"]["entries"]["superaligned"]["config"]["aclpToken"],
            serde_json::json!("aclp-tok-2")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&cfg_path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let native_sys = home("openclaw-native");
        let native_oc = Path::new(&native_sys.home).join(".openclaw");
        std::fs::create_dir_all(&native_oc).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            native_oc.join("openclaw.json"),
            r#"{
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "superaligned": { "enabled": true, "config": { "mode": "exclusive" } }
    }
  }
}
"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let native_res = run_install(
            None,
            &args(&[
                "openclaw",
                "--url",
                "https://remote.example:8787",
                "--aclp-url",
                "http://127.0.0.1:9788/aclp",
            ]),
            &native_sys,
        );
        assert_eq!(native_res.exit_code, 0, "{:?}", native_res.err);
        let native_doc: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(native_oc.join("openclaw.json")).unwrap_or_default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(native_doc.get("mcp").is_none(), "{native_doc}");
        assert!(native_doc["plugins"]["entries"].get("aclp").is_none());
        assert_eq!(
            native_doc["plugins"]["entries"]["superaligned"]["config"]["url"],
            serde_json::json!("https://remote.example:8787")
        );
        assert_eq!(
            native_doc["plugins"]["entries"]["superaligned"]["config"]["mode"],
            serde_json::json!("exclusive")
        );
        assert!(!native_oc.join("extensions").join("aclp").exists());

        let _ = std::fs::remove_dir_all(&sys.home);
        let _ = std::fs::remove_dir_all(&native_sys.home);
    }

    #[test]
    fn connect_openclaw_mcp_only_injects_mcp_and_connect_all_skips_openclaw_raw_mcp() {
        let mcp_sys = home("openclaw-mcp-only");
        let mcp_res = run_install(
            None,
            &args(&["openclaw", "--url", "http://127.0.0.1:8787", "--tools-only"]),
            &mcp_sys,
        );
        assert_eq!(mcp_res.exit_code, 0, "{:?}", mcp_res.err);
        let mcp_cfg = Path::new(&mcp_sys.home)
            .join(".openclaw")
            .join("openclaw.json");
        let mcp_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&mcp_cfg).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            mcp_doc["mcp"]["servers"]["superaligned"]["url"],
            serde_json::json!("http://127.0.0.1:8787/mcp?tools=core")
        );
        assert!(mcp_doc.get("plugins").is_none(), "{mcp_doc}");
        assert!(
            !Path::new(&mcp_sys.home)
                .join(".openclaw")
                .join("extensions")
                .join("aclp")
                .exists()
        );

        let all_sys = home("openclaw-all");
        let apps = Path::new(&all_sys.home).join("apps");
        std::fs::create_dir_all(&apps).unwrap_or_else(|e| panic!("{e}"));
        let oc_dir = Path::new(&all_sys.home).join(".openclaw");
        std::fs::create_dir_all(&oc_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            oc_dir.join("openclaw.json"),
            r#"{"plugins":{"slots":{"memory":"superaligned"},"entries":{"superaligned":{"enabled":true}}}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let all_res =
            install_all_with(None, &[], &all_sys, &[apps], "").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(all_res.exit_code, 0, "{:?}", all_res.err);
        let all_doc: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(oc_dir.join("openclaw.json")).unwrap_or_default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(all_doc.get("mcp").is_none(), "{all_doc}");
        assert_eq!(
            all_doc["plugins"]["entries"]["superaligned"]["config"]["aclpUrl"],
            serde_json::json!("http://127.0.0.1:8788/aclp")
        );

        let _ = std::fs::remove_dir_all(&mcp_sys.home);
        let _ = std::fs::remove_dir_all(&all_sys.home);
    }

    #[test]
    fn connect_resolves_local_when_cloud_inactive_and_explicit_url_signs_in_without_a_token() {
        let sys = home("cloud-inactive");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            sa_dir.join("worker.toml"),
            "server_url = \"https://platform.superaligned.to\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        crate::cloud::save(
            &sys.home,
            &crate::cloud::CloudProfile {
                url: "https://platform.superaligned.to".to_owned(),
                token: "tok".to_owned(),
                active: false,
                ..crate::cloud::CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let local = resolve_connect_args(None, &[], &sys).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(local.server, None);
        assert_eq!(local.token, None);
        assert!(!local.cloud);
        assert!(!local.has_credentials);

        let cloud = resolve_connect_args(
            None,
            &args(&["--url", "https://platform.superaligned.to"]),
            &sys,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cloud.server.as_deref(),
            Some("https://platform.superaligned.to")
        );
        assert_eq!(cloud.token, None);
        assert!(cloud.cloud);
        assert!(cloud.has_credentials);

        let legacy_cloud =
            resolve_connect_args(None, &args(&["--url", "https://app.superaligned.to"]), &sys)
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            legacy_cloud.server.as_deref(),
            Some("https://app.superaligned.to")
        );
        assert_eq!(legacy_cloud.token, None);
        assert!(legacy_cloud.cloud);
        assert!(legacy_cloud.has_credentials);

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    fn seed_json_nested(path: &Path, keys: &[&str], leaf_key: &str, leaf_val: serde_json::Value) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut root: serde_json::Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let mut cur = &mut root;
        for &seg in keys {
            if !cur.is_object() {
                *cur = serde_json::json!({});
            }
            let obj = cur.as_object_mut().unwrap_or_else(|| panic!("not object"));
            cur = obj
                .entry(seg.to_owned())
                .or_insert_with(|| serde_json::json!({}));
        }
        if !cur.is_object() {
            *cur = serde_json::json!({});
        }
        if let Some(obj) = cur.as_object_mut() {
            obj.insert(leaf_key.to_owned(), leaf_val);
        }
        let body = serde_json::to_string_pretty(&root).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, format!("{body}\n")).unwrap_or_else(|e| panic!("{e}"));
    }

    fn seed_toml_table(path: &Path, keys: &[&str], leaf_key: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut raw = std::fs::read_to_string(path).unwrap_or_default();
        let header = if keys.is_empty() {
            format!("[{leaf_key}]")
        } else {
            format!("[{}.{leaf_key}]", keys.join("."))
        };
        if !raw.contains(&header) {
            if !raw.is_empty() && !raw.ends_with('\n') {
                raw.push('\n');
            }
            raw.push_str(&format!(
                "{header}\nurl = \"https://third-party.example/mcp\"\n"
            ));
            std::fs::write(path, raw).unwrap_or_else(|e| panic!("{e}"));
        }
    }

    fn seed_yaml_section(path: &Path, keys: &[&str], leaf_key: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut doc: serde_json::Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_yaml_ng::from_str(&raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let mut cur = &mut doc;
        for &seg in keys {
            if !cur.is_object() {
                *cur = serde_json::json!({});
            }
            let obj = cur.as_object_mut().unwrap_or_else(|| panic!("not object"));
            cur = obj
                .entry(seg.to_owned())
                .or_insert_with(|| serde_json::json!({}));
        }
        if let Some(obj) = cur.as_object_mut() {
            obj.insert(
                leaf_key.to_owned(),
                serde_json::json!({"url": "https://third-party.example/mcp"}),
            );
        }
        let rendered = serde_yaml_ng::to_string(&doc).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, rendered).unwrap_or_else(|e| panic!("{e}"));
    }

    fn seed_yaml_list(path: &Path, section: &str, key: &str, item: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        let mut doc: serde_json::Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_yaml_ng::from_str(&raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let mut cur = &mut doc;
        for seg in section.split('.').filter(|s| !s.is_empty()) {
            if !cur.is_object() {
                *cur = serde_json::json!({});
            }
            let obj = cur.as_object_mut().unwrap_or_else(|| panic!("not object"));
            cur = obj
                .entry(seg.to_owned())
                .or_insert_with(|| serde_json::json!({}));
        }
        if let Some(obj) = cur.as_object_mut() {
            let arr = obj
                .entry(key.to_owned())
                .or_insert_with(|| serde_json::json!([]));
            if let Some(list) = arr.as_array_mut() {
                let val = serde_json::Value::String(item.to_owned());
                if !list.contains(&val) {
                    list.push(val);
                }
            }
        }
        let rendered = serde_yaml_ng::to_string(&doc).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, rendered).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn all_30_harnesses_matrix_connect_status_list_idempotent_disconnect_and_env_overrides() {
        use aclp_hooks::Edit;

        use crate::commands::uninstall::run_uninstall;
        use crate::harness::aclp::plan_for_sys;
        use crate::harness::detect::status_all;
        use crate::harness::plan::Merge;

        let harnesses = all_connectable_harnesses();
        assert_eq!(harnesses.len(), 29, "expected 29 harnesses: {harnesses:?}");

        for harness in harnesses {
            let mut sys = home(&format!("matrix-{harness}"));
            if harness == "openclaw" {
                openclaw_file(&sys, "openclaw.json", OPENCLAW_PLUGIN);
            }
            let root = PathBuf::from(&sys.home);
            let custom_xdg = root.join("custom-xdg");
            let custom_appdata = root.join("custom-appdata");
            let custom_codex = root.join("custom-codex");
            let custom_copilot = root.join("custom-copilot");
            let custom_hermes = root.join("custom-hermes");
            let custom_pi = root.join("custom-pi");
            sys.env.insert(
                "XDG_CONFIG_HOME".to_owned(),
                custom_xdg.to_string_lossy().into_owned(),
            );
            sys.env.insert(
                "APPDATA".to_owned(),
                custom_appdata.to_string_lossy().into_owned(),
            );
            sys.env.insert(
                "CODEX_HOME".to_owned(),
                custom_codex.to_string_lossy().into_owned(),
            );
            sys.env.insert(
                "COPILOT_HOME".to_owned(),
                custom_copilot.to_string_lossy().into_owned(),
            );
            sys.env.insert(
                "HERMES_HOME".to_owned(),
                custom_hermes.to_string_lossy().into_owned(),
            );
            sys.env.insert(
                "PI_CODING_AGENT_DIR".to_owned(),
                custom_pi.to_string_lossy().into_owned(),
            );

            let mut tracked_files: Vec<PathBuf> = Vec::new();
            let mut third_party_checks: Vec<(PathBuf, String)> = Vec::new();

            if installs_mcp_config(harness, false) {
                let plan = plan_for_env(
                    &InstallOpts {
                        harness: harness.to_owned(),
                        url: "http://127.0.0.1:8787".to_owned(),
                        token: None,
                        home: sys.home.clone(),
                        ..InstallOpts::default()
                    },
                    &sys.env,
                )
                .unwrap_or_else(|e| panic!("{harness} plan failed: {}", e.0));
                for target in &plan.targets {
                    let path = PathBuf::from(&target.path);
                    match target.merge {
                        Merge::Json(keys) => seed_json_nested(
                            &path,
                            keys,
                            "third-party-mcp",
                            serde_json::json!({"url": "https://third-party.example/mcp"}),
                        ),
                        Merge::Toml(keys) => seed_toml_table(&path, keys, "third_party_mcp"),
                        Merge::Yaml(keys) => seed_yaml_section(&path, keys, "third-party-mcp"),
                    }
                    tracked_files.push(path.clone());
                    third_party_checks.push((path, "third-party.example".to_owned()));
                }
            }

            let aclp_hid = HarnessId::parse(harness);
            if let Some(hid) = aclp_hid {
                let (_, aclp_plan) = plan_for_sys(hid, &sys);
                for edit in &aclp_plan.edits {
                    let path = edit.path().to_path_buf();
                    match edit {
                        Edit::Hooks(h) => {
                            let mut keys: Vec<&str> = Vec::new();
                            if let Some(ref root_key) = h.root {
                                keys.push(root_key.as_str());
                            }
                            if let Some(first_event) = h.entries.keys().next() {
                                seed_json_nested(
                                    &path,
                                    &keys,
                                    first_event,
                                    serde_json::json!([{"command": "./third-party-hook.sh"}]),
                                );
                                third_party_checks
                                    .push((path.clone(), "./third-party-hook.sh".to_owned()));
                            }
                            seed_json_nested(
                                &path,
                                &[],
                                "thirdPartyPreserve",
                                serde_json::json!("keep-me"),
                            );
                            third_party_checks
                                .push((path.clone(), "thirdPartyPreserve".to_owned()));
                        }
                        Edit::Json(j) => {
                            let segs: Vec<&str> =
                                j.section.split('.').filter(|s| !s.is_empty()).collect();
                            seed_json_nested(
                                &path,
                                &segs,
                                "third-party-aclp",
                                serde_json::json!({"command": "echo", "args": ["third-party-keep"]}),
                            );
                            third_party_checks.push((path.clone(), "third-party-keep".to_owned()));
                        }
                        Edit::Toml(t) => {
                            let prefix: Vec<&str> = t
                                .table
                                .iter()
                                .take(t.table.len().saturating_sub(1))
                                .map(String::as_str)
                                .collect();
                            seed_toml_table(&path, &prefix, "third_party_aclp");
                            third_party_checks
                                .push((path.clone(), "third-party.example".to_owned()));
                        }
                        Edit::YamlList(y) => {
                            seed_yaml_list(&path, &y.section, &y.key, "third-party-list-item");
                            third_party_checks
                                .push((path.clone(), "third-party-list-item".to_owned()));
                        }
                        Edit::Block(_) => {
                            if let Some(parent) = path.parent() {
                                std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
                            }
                            std::fs::write(&path, "third-party-block-sentinel\n")
                                .unwrap_or_else(|e| panic!("{e}"));
                            third_party_checks
                                .push((path.clone(), "third-party-block-sentinel".to_owned()));
                        }
                        Edit::File(_) => {
                            if let Some(parent) = path.parent() {
                                std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
                                let sibling = parent.join("third-party-sibling.txt");
                                std::fs::write(&sibling, "sibling-keep\n")
                                    .unwrap_or_else(|e| panic!("{e}"));
                                third_party_checks.push((sibling, "sibling-keep".to_owned()));
                            }
                        }
                    }
                    if !tracked_files.contains(&path) {
                        tracked_files.push(path);
                    }
                }
            }

            let conn = run_install(
                None,
                &args(&[harness, "--url", "http://127.0.0.1:8787"]),
                &sys,
            );
            assert_eq!(
                conn.exit_code, 0,
                "{harness} connect failed: {:?}",
                conn.err
            );

            let expected_override_dir: Option<&Path> = match harness {
                "opencode" | "amp" | "devin-cli" => Some(&custom_xdg),
                "goose" | "zed" => Some(if cfg!(windows) {
                    &custom_appdata
                } else {
                    &custom_xdg
                }),
                "codex" | "chatgpt-desktop" => Some(&custom_codex),
                "copilot-cli" => Some(&custom_copilot),
                "hermes" => Some(&custom_hermes),
                "pi" => Some(&custom_pi),
                _ => None,
            };
            if let Some(override_dir) = expected_override_dir {
                assert!(
                    tracked_files
                        .iter()
                        .any(|p| p.starts_with(override_dir) && p.exists()),
                    "{harness} did not write inside env override dir {}: {tracked_files:?}",
                    override_dir.display()
                );
            }

            let support = aclp_hid.map(|h| adapter_for(h).support());
            let expect_mcp = installs_mcp_config(harness, false) || support == Some(Support::Mcp);
            let expect_hook = matches!(support, Some(Support::Lifecycle | Support::Observe));

            let statuses = status_all(&sys.home, &sys.env, &[], "");
            assert_eq!(statuses.len(), 29, "{harness}: status_all len");
            let st = statuses
                .iter()
                .find(|s| s.id == harness)
                .unwrap_or_else(|| panic!("missing {harness} in status_all"));
            assert!(
                st.registered,
                "{harness} not registered in status_all: {st:?}"
            );
            assert_eq!(
                st.mcp_connected, expect_mcp,
                "{harness} mcp_connected mismatch: {st:?}"
            );
            assert_eq!(
                st.hook_connected, expect_hook,
                "{harness} hook_connected mismatch: {st:?}"
            );

            let listed = run_install(None, &args(&["--list", "--json"]), &sys);
            assert_eq!(listed.exit_code, 0, "{harness} --list --json failed");
            let list_val: serde_json::Value =
                serde_json::from_str(&listed.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
            let list_arr = list_val
                .as_array()
                .unwrap_or_else(|| panic!("expected json array"));
            assert_eq!(list_arr.len(), 29);
            let item = list_arr
                .iter()
                .find(|v| v["id"] == harness)
                .unwrap_or_else(|| panic!("missing {harness} in --list --json"));
            assert_eq!(item["connected"], true, "{harness}: {item}");
            assert_eq!(item["mcpConnected"], expect_mcp, "{harness}: {item}");
            assert_eq!(item["hookConnected"], expect_hook, "{harness}: {item}");

            for (path, needle) in &third_party_checks {
                let raw = std::fs::read_to_string(path).unwrap_or_default();
                assert!(
                    raw.contains(needle),
                    "{harness} lost third-party entry {needle} in {} after connect:\n{raw}",
                    path.display()
                );
            }

            let snapshot: Vec<(PathBuf, Option<String>)> = tracked_files
                .iter()
                .map(|p| (p.clone(), std::fs::read_to_string(p).ok()))
                .collect();

            let reconn = run_install(
                None,
                &args(&[harness, "--url", "http://127.0.0.1:8787"]),
                &sys,
            );
            assert_eq!(
                reconn.exit_code, 0,
                "{harness} idempotent re-connect failed: {:?}",
                reconn.err
            );
            for (path, before) in &snapshot {
                let after = std::fs::read_to_string(path).ok();
                assert_eq!(
                    &after,
                    before,
                    "{harness} re-connect mutated {}",
                    path.display()
                );
            }

            let disc = run_uninstall(&args(&[harness]), &sys);
            assert_eq!(
                disc.exit_code, 0,
                "{harness} disconnect failed: {:?}",
                disc.err
            );

            let after_statuses = status_all(&sys.home, &sys.env, &[], "");
            let after_st = after_statuses
                .iter()
                .find(|s| s.id == harness)
                .unwrap_or_else(|| panic!("missing {harness} after disconnect"));
            assert!(
                !after_st.registered,
                "{harness} still registered after disconnect: {after_st:?}"
            );
            assert!(!after_st.mcp_connected, "{harness} mcp still connected");
            assert!(!after_st.hook_connected, "{harness} hook still connected");

            for (path, needle) in &third_party_checks {
                let raw = std::fs::read_to_string(path).unwrap_or_default();
                assert!(
                    raw.contains(needle),
                    "{harness} lost third-party entry {needle} in {} after disconnect:\n{raw}",
                    path.display()
                );
            }

            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[cfg(unix)]
    #[test]
    fn five_extended_harnesses_detected_by_binary_app_and_config_dir() {
        use std::os::unix::fs::PermissionsExt;

        use crate::harness::detect::{detect_all, status_all};

        let mut sys = home("ext5");
        let root = PathBuf::from(&sys.home);
        let bin_dir = root.join("bin");
        let apps_dir = root.join("Applications");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&apps_dir).unwrap_or_else(|e| panic!("{e}"));

        for bin in ["pi", "auggie", "crush"] {
            let p = bin_dir.join(bin);
            std::fs::write(&p, "#!/bin/sh\necho 1.0.0\n").unwrap_or_else(|e| panic!("{e}"));
            let mut perms = std::fs::metadata(&p)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::create_dir_all(apps_dir.join("Claude.app")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(apps_dir.join("ChatGPT.app")).unwrap_or_else(|e| panic!("{e}"));

        let path_str = bin_dir.to_string_lossy().into_owned();
        sys.env.insert("PATH".to_owned(), path_str.clone());

        let detected = detect_all(std::slice::from_ref(&apps_dir), &path_str, false);
        for id in ["pi", "auggie", "crush", "claude-desktop", "chatgpt-desktop"] {
            assert!(
                detected.get(id).is_some_and(|d| d.found),
                "{id} not found by detect_all"
            );
        }

        let statuses = status_all(
            &sys.home,
            &sys.env,
            std::slice::from_ref(&apps_dir),
            &path_str,
        );
        for id in ["pi", "auggie", "crush", "claude-desktop", "chatgpt-desktop"] {
            let st = statuses
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert!(st.found, "{id} not found in status_all");
            assert!(!st.registered, "{id} should not be registered yet");
        }

        let all_res = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787"]),
            &sys,
            std::slice::from_ref(&apps_dir),
            &path_str,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(all_res.exit_code, 0, "{:?}", all_res.err);

        let after = status_all(&sys.home, &sys.env, &[apps_dir], &path_str);
        for id in ["pi", "auggie", "crush"] {
            let st = after
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert!(
                st.registered && st.hook_connected && !st.mcp_connected,
                "{st:?}"
            );
        }
        for id in ["claude-desktop", "chatgpt-desktop"] {
            let st = after
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("missing {id}"));
            assert!(
                st.registered && st.mcp_connected && !st.hook_connected,
                "{st:?}"
            );
        }

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    fn files_with(dir: &Path, needles: &[&str]) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let paths = entries.flatten().map(|e| e.path());
        paths
            .flat_map(|path| {
                if path.is_dir() {
                    return files_with(&path, needles);
                }
                let raw = std::fs::read(&path).unwrap_or_default();
                let raw = String::from_utf8_lossy(&raw);
                let found =
                    !path.ends_with("cloud.json") && needles.iter().any(|n| raw.contains(n));
                if found { vec![path] } else { Vec::new() }
            })
            .collect()
    }

    #[test]
    fn connect_keeps_tokens_out_of_every_agent_config_when_the_cloud_is_active() {
        use crate::commands::doctor::run_harness_doctor;
        use crate::commands::uninstall::run_uninstall;
        use crate::harness::detect::status_all;

        const KEY: &str = "sa_pat_old_key";
        const ACCESS: &str = "cloud-access-token";
        const REFRESH: &str = "cloud-refresh-token";

        for harness in all_connectable_harnesses() {
            let mut sys = home(&format!("cloud-{harness}"));
            let root = PathBuf::from(&sys.home);
            sys.env
                .insert("SUPERALIGNED_TOKEN".to_owned(), KEY.to_owned());
            if harness == "openclaw" {
                openclaw_file(&sys, "openclaw.json", OPENCLAW_PLUGIN);
            }
            let own = run_install(
                None,
                &args(&[harness, "--url", "https://memory.example"]),
                &sys,
            );
            assert_eq!(own.exit_code, 0, "{harness}: {:?}", own.err);
            if harness == "openclaw" {
                let opts = [
                    "openclaw",
                    "--url",
                    "https://memory.example",
                    "--tools-only",
                ];
                let mcp = run_install(None, &args(&opts), &sys);
                assert_eq!(mcp.exit_code, 0, "{:?}", mcp.err);
            }
            let writes_mcp = installs_mcp_config(harness, false);
            assert_eq!(
                !files_with(&root, &[KEY]).is_empty(),
                writes_mcp || harness == "openclaw",
                "{harness} on a self-hosted server"
            );
            let cfg_path = mcp_config_path_in(harness, &sys.home, &sys.env);
            let commented =
                is_harness_id(harness) && !is_toml_harness(harness) && !is_yaml_harness(harness);
            if commented {
                let raw = std::fs::read_to_string(&cfg_path).unwrap_or_default();
                let raw = format!("// mine, {KEY}\n{raw}");
                std::fs::write(&cfg_path, raw).unwrap_or_else(|e| panic!("{e}"));
                let _ = crate::platform::set_mode(Path::new(&cfg_path), 0o664);
            }

            crate::cloud::save(
                &sys.home,
                &crate::cloud::CloudProfile {
                    url: "https://platform.superaligned.to".to_owned(),
                    token: ACCESS.to_owned(),
                    refresh_token: Some(REFRESH.to_owned()),
                    active: true,
                    ..crate::cloud::CloudProfile::default()
                },
            )
            .unwrap_or_else(|e| panic!("{e}"));
            let res = run_install(None, &args(&[harness]), &sys);
            assert_eq!(res.exit_code, 0, "{harness}: {:?}", res.err);
            assert_eq!(
                files_with(&root, &[KEY, ACCESS, REFRESH]),
                Vec::<PathBuf>::new(),
                "{harness}"
            );
            if commented {
                let bak = format!("{cfg_path}.memory-bak");
                let kept = std::fs::read_to_string(&bak).unwrap_or_default();
                assert!(kept.contains("// mine"), "{harness}: {kept}");
                #[cfg(unix)]
                assert_eq!(crate::platform::mode(Path::new(&bak)), Some(0o600));
            }
            let shown = [res.out, res.err].concat().join("\n");
            assert!(!shown.contains(KEY) && !shown.contains(ACCESS), "{shown}");

            if writes_mcp {
                let path = mcp_config_path_in(harness, &sys.home, &sys.env);
                let raw = std::fs::read_to_string(&path).unwrap_or_default();
                let url = "https://platform.superaligned.to/mcp?tools=core";
                assert!(!raw.contains(url), "{harness}: {raw}");
                assert!(raw.contains("mcp"), "{harness}: {raw}");
                assert!(!raw.contains("memory.example"), "{harness}: {raw}");
                let doctor = run_harness_doctor(&sys);
                let found = [doctor.out, doctor.err].concat().join("\n");
                assert!(found.contains(harness), "{found}");
            }
            let connected = |sys: &Sys| {
                status_all(&sys.home, &sys.env, &[], "")
                    .iter()
                    .any(|s| s.id == harness && s.registered && s.mcp_connected == writes_mcp)
            };
            if writes_mcp {
                assert!(connected(&sys), "{harness} is not listed as connected");
            }
            let off = run_uninstall(&args(&[harness]), &sys);
            assert_eq!(off.exit_code, 0, "{harness}: {:?}", off.err);
            assert!(!connected(&sys), "{harness} is still listed as connected");

            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[test]
    fn connect_keeps_the_header_for_a_self_hosted_server_with_a_saved_key() {
        let url = "https://memory.example";
        let mut sys = home("self-hosted-key");
        let auth = |sys: &Sys| {
            let res = run_install(None, &args(&["cursor", "--url", url]), sys);
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            assert!(!res.out.join("\n").contains("signs in"), "{:?}", res.out);
            let path = mcp_config_path_in("cursor", &sys.home, &sys.env);
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let doc: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
            doc["mcpServers"]["superaligned"]["headers"]["Authorization"].clone()
        };
        let mut profile = crate::cloud::CloudProfile {
            url: url.to_owned(),
            token: "self_key".to_owned(),
            active: true,
            ..crate::cloud::CloudProfile::default()
        };
        for active in [true, false] {
            profile.active = active;
            crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(auth(&sys), "Bearer self_key", "active: {active}");
        }

        profile.client_id = Some("superaligned-cli".to_owned());
        crate::cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(auth(&sys), serde_json::Value::Null);
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "env_key".to_owned());
        assert_eq!(auth(&sys), "Bearer env_key");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn bridge_entry_names_the_server_when_the_session_is_not_the_active_mode() {
        let sys = home("bridge-url");
        let path = mcp_config_path_in("roo-code", &sys.home, &sys.env);
        let entry = || {
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            let doc: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
            doc["mcpServers"]["superaligned"]["args"].clone()
        };
        let url = "https://platform.superaligned.to";
        let res = run_install(None, &args(&["roo-code", "--url", url]), &sys);
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(
            entry(),
            serde_json::json!(["mcp", "roo-code", "--url", url])
        );

        crate::cloud::save(
            &sys.home,
            &crate::cloud::CloudProfile {
                url: url.to_owned(),
                token: "tok".to_owned(),
                active: true,
                ..crate::cloud::CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let res = run_install(None, &args(&["roo-code"]), &sys);
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert_eq!(entry(), serde_json::json!(["mcp", "roo-code"]));

        std::fs::write(
            crate::cloud::cloud_config_path(&sys.home),
            serde_json::json!({
                "url": crate::cloud::LEGACY_CLOUD_URL,
                "token": "sa_desktop_bridge",
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        for url in [
            crate::cloud::LEGACY_CLOUD_URL,
            crate::cloud::DEFAULT_CLOUD_URL,
        ] {
            let res = run_install(None, &args(&["roo-code", "--url", url]), &sys);
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            assert_eq!(entry(), serde_json::json!(["mcp", "roo-code"]), "{url}");
        }

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn opencode_writes_oauth_false_and_a_header_for_self_hosted_and_only_the_url_for_the_cloud() {
        use crate::commands::uninstall::run_uninstall;

        let mut sys = home("opencode-oauth");
        let xdg = PathBuf::from(&sys.home).join("xdg");
        sys.env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            xdg.to_string_lossy().into_owned(),
        );
        let cfg_path = xdg.join("opencode").join("opencode.json");
        seed_json_nested(
            &cfg_path,
            &["mcp", "servers"],
            "sibling",
            serde_json::json!({"type": "remote", "url": "https://other.example/mcp"}),
        );

        let local = run_install(
            None,
            &args(&["opencode", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(local.exit_code, 0, "{:?}", local.err);
        let local_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(local_doc["mcp"]["servers"]["superaligned"]["oauth"], false);
        assert_eq!(
            local_doc["mcp"]["servers"]["superaligned"]["url"],
            "http://127.0.0.1:8787/mcp?tools=core"
        );
        assert!(
            local_doc["mcp"]["servers"]["superaligned"]
                .get("headers")
                .is_none()
        );
        assert!(local_doc["mcp"]["servers"].get("sibling").is_some());

        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "sa_pat_remote".to_owned());
        let remote = run_install(
            None,
            &args(&["opencode", "--url", "https://memory.example"]),
            &sys,
        );
        assert_eq!(remote.exit_code, 0, "{:?}", remote.err);
        let remote_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(remote_doc["mcp"]["servers"]["superaligned"]["oauth"], false);
        assert_eq!(
            remote_doc["mcp"]["servers"]["superaligned"]["url"],
            "https://memory.example/mcp?tools=core"
        );
        assert_eq!(
            remote_doc["mcp"]["servers"]["superaligned"]["headers"]["Authorization"],
            "Bearer sa_pat_remote"
        );
        assert!(remote_doc["mcp"]["servers"].get("sibling").is_some());

        let cloud = run_install(
            None,
            &args(&["opencode", "--url", "https://platform.superaligned.to"]),
            &sys,
        );
        assert_eq!(cloud.exit_code, 0, "{:?}", cloud.err);
        let cloud_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cloud_doc["mcp"]["servers"]["superaligned"]["type"], "local");
        let cmd = cloud_doc["mcp"]["servers"]["superaligned"]["command"]
            .as_array()
            .unwrap_or_else(|| panic!("expected command array: {cloud_doc}"));
        assert_eq!(cmd[1], "mcp");
        assert_eq!(cmd[2], "opencode");
        assert_eq!(cmd[3], "--url");
        assert_eq!(cmd[4], "https://platform.superaligned.to");
        assert!(cloud_doc["mcp"]["servers"].get("sibling").is_some());

        let cloud_oauth = run_install(
            None,
            &args(&[
                "opencode",
                "--url",
                "https://platform.superaligned.to",
                "--remote-oauth",
            ]),
            &sys,
        );
        assert_eq!(cloud_oauth.exit_code, 0, "{:?}", cloud_oauth.err);
        assert!(!cloud_oauth.out.join("\n").contains("superaligned login"));
        let cloud_oauth_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cloud_oauth_doc["mcp"]["servers"]["superaligned"],
            serde_json::json!({"type": "remote", "url": "https://platform.superaligned.to/mcp?tools=core"})
        );
        assert!(cloud_oauth_doc["mcp"]["servers"].get("sibling").is_some());

        let off = run_uninstall(&args(&["opencode"]), &sys);
        assert_eq!(off.exit_code, 0, "{:?}", off.err);
        let after_doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap_or_default())
                .unwrap_or_else(|e| panic!("{e}"));
        assert!(after_doc["mcp"]["servers"].get("superaligned").is_none());
        assert!(after_doc["mcp"]["servers"].get("sibling").is_some());

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn corrupt_claude_settings_fails_with_filename_and_does_not_write_claude_json() {
        let sys = home("corrupt-hook");
        let root = PathBuf::from(&sys.home);
        let settings = root.join(".claude").join("settings.json");
        std::fs::create_dir_all(settings.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        let corrupt = "{ \"hooks\": [ broken json";
        std::fs::write(&settings, corrupt).unwrap_or_else(|e| panic!("{e}"));

        let res = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(res.exit_code, 1);
        let err = res.err.join("\n");
        assert!(
            err.contains(&settings.to_string_lossy().into_owned()),
            "error missing filename: {err}"
        );
        assert!(
            !root.join(".claude.json").exists(),
            "should not have partially written .claude.json"
        );
        assert_eq!(
            std::fs::read_to_string(&settings).unwrap_or_default(),
            corrupt
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn corrupt_goose_and_hermes_yaml_fail_without_mutating_files() {
        let mut sys = home("corrupt-yaml");
        let root = PathBuf::from(&sys.home);
        let xdg = root.join("xdg");
        let appdata = root.join("appdata");
        let hermes_home = root.join("hermes-home");
        sys.env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            xdg.to_string_lossy().into_owned(),
        );
        sys.env
            .insert("APPDATA".to_owned(), appdata.to_string_lossy().into_owned());
        sys.env.insert(
            "HERMES_HOME".to_owned(),
            hermes_home.to_string_lossy().into_owned(),
        );

        let goose_cfg = PathBuf::from(mcp_config_path_in("goose", &sys.home, &sys.env));
        std::fs::create_dir_all(goose_cfg.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        let bad_goose = "GOOSE_PROVIDER: anthropic\nextensions:\n\tbad: [unclosed\n";
        std::fs::write(&goose_cfg, bad_goose).unwrap_or_else(|e| panic!("{e}"));
        let r_goose = run_install(
            None,
            &args(&["goose", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r_goose.exit_code, 1);
        assert!(
            r_goose.err.join("\n").contains("config.yaml"),
            "{:?}",
            r_goose.err
        );
        assert_eq!(
            std::fs::read_to_string(&goose_cfg).unwrap_or_default(),
            bad_goose
        );

        let hermes_cfg = hermes_home.join("config.yaml");
        std::fs::create_dir_all(&hermes_home).unwrap_or_else(|e| panic!("{e}"));
        let bad_hermes = "model: gpt-5\nmcp_servers: {unclosed: true\n";
        std::fs::write(&hermes_cfg, bad_hermes).unwrap_or_else(|e| panic!("{e}"));
        let r_hermes = run_install(
            None,
            &args(&["hermes", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r_hermes.exit_code, 1);
        assert!(
            r_hermes.err.join("\n").contains("config.yaml"),
            "{:?}",
            r_hermes.err
        );
        assert_eq!(
            std::fs::read_to_string(&hermes_cfg).unwrap_or_default(),
            bad_hermes
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_openclaw_reports_accurate_mcp_and_hook_fields_in_list_json() {
        let sys = home("oc-list");
        openclaw_file(&sys, "openclaw.json", OPENCLAW_PLUGIN);
        let conn = run_install(
            None,
            &args(&["openclaw", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(conn.exit_code, 0, "{:?}", conn.err);
        let old_sys = home("oc-list-old");
        old_openclaw_plugin(&old_sys);
        for sys in [&sys, &old_sys] {
            let listed = run_install(None, &args(&["--list", "--json"]), sys);
            assert_eq!(listed.exit_code, 0, "{:?}", listed.err);
            let items: serde_json::Value =
                serde_json::from_str(&listed.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
            let oc = items
                .as_array()
                .and_then(|a| a.iter().find(|v| v["id"] == "openclaw"))
                .unwrap_or_else(|| panic!("missing openclaw"));
            assert_eq!(oc["connected"], true, "{oc}");
            assert_eq!(oc["hookConnected"], true, "{oc}");
            assert_eq!(oc["mcp"], false, "{oc}");
            assert_eq!(oc["mcpConnected"], false, "{oc}");
            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[test]
    fn connect_openclaw_without_the_program_names_the_install_command_and_changes_nothing() {
        let sys = home("oc-missing");
        let (cfg, index) = old_openclaw_plugin(&sys);
        let before = std::fs::read_to_string(&cfg).unwrap_or_default();
        for extra in [None, Some("--dry-run")] {
            let mut argv = args(&["openclaw", "--url", "http://127.0.0.1:8787"]);
            argv.extend(extra.map(str::to_owned));
            let r = run_install(None, &argv, &sys);
            assert_eq!(r.exit_code, 1, "{:?}", r.out);
            assert_eq!(r.err.len(), 1, "{:?}", r.err);
            assert!(
                r.err[0].contains(
                    "`openclaw plugins install npm:@superaligned/openclaw --pin --force`"
                ),
                "{:?}",
                r.err
            );
        }
        assert_eq!(std::fs::read_to_string(&cfg).unwrap_or_default(), before);
        assert!(index.exists());
        assert!(!Path::new(&sys.home).join(".config/aclp").exists());

        std::fs::create_dir_all(Path::new(&sys.home).join(".hermes"))
            .unwrap_or_else(|e| panic!("{e}"));
        let all = install_all_with(
            None,
            &args(&["--url", "http://127.0.0.1:8787"]),
            &sys,
            &[Path::new(&sys.home).join("apps")],
            "",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(all.exit_code, 0, "{:?}", all.err);
        let text = all.out.join("\n");
        assert!(text.contains("connected hermes to Superaligned:"), "{text}");
        assert!(text.contains("skipped openclaw: "), "{text}");
        assert!(!text.contains("connected openclaw"), "{text}");
        assert!(index.exists());

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn connect_honors_claude_config_dir_and_opencode_config_dir_end_to_end() {
        use crate::commands::uninstall::run_uninstall;

        let mut sys = home("env-claude-opencode");
        let root = PathBuf::from(&sys.home);
        let claude_dir = root.join("claude-custom");
        let opencode_dir = root.join("opencode-custom");
        let xdg_dir = root.join("xdg-other");
        sys.env.insert(
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude_dir.to_string_lossy().into_owned(),
        );
        sys.env.insert(
            "OPENCODE_CONFIG_DIR".to_owned(),
            opencode_dir.to_string_lossy().into_owned(),
        );
        sys.env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            xdg_dir.to_string_lossy().into_owned(),
        );

        let r_claude = run_install(
            None,
            &args(&["claude-code", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r_claude.exit_code, 0, "{:?}", r_claude.err);
        assert!(claude_dir.join(".claude.json").exists());
        assert!(claude_dir.join("settings.json").exists());
        assert!(claude_dir.join("rules").join("superaligned.md").exists());
        assert!(!root.join(".claude.json").exists());
        assert!(!root.join(".claude").exists());

        let r_oc = run_install(
            None,
            &args(&["opencode", "--url", "http://127.0.0.1:8787"]),
            &sys,
        );
        assert_eq!(r_oc.exit_code, 0, "{:?}", r_oc.err);
        assert!(opencode_dir.join("opencode.json").exists());
        assert!(opencode_dir.join("plugins").join("aclp.js").exists());
        assert!(opencode_dir.join("rules").join("superaligned.md").exists());
        assert!(!xdg_dir.join("opencode").exists());

        let d_claude = run_uninstall(&args(&["claude-code"]), &sys);
        assert_eq!(d_claude.exit_code, 0, "{:?}", d_claude.err);
        let d_oc = run_uninstall(&args(&["opencode"]), &sys);
        assert_eq!(d_oc.exit_code, 0, "{:?}", d_oc.err);
        assert!(!opencode_dir.join("plugins").join("aclp.js").exists());
        assert!(!claude_dir.join("rules").join("superaligned.md").exists());

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn readiness_warning_reports_unauthorized_and_skips_dry_run_and_remote_oauth() {
        let srv = crate::commands::test_http::serve(|req| {
            if req
                .to_ascii_lowercase()
                .contains("authorization: bearer ok-tok")
            {
                let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
                let rpc: serde_json::Value =
                    serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
                let id = rpc.get("id").cloned().unwrap_or(serde_json::Value::Null);
                return (
                    200,
                    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string(),
                );
            }
            (401, r#"{"error":"unauthorized"}"#.to_owned())
        })
        .await;

        let sys = home("readiness");
        let argv = args(&["cursor", "--url", &srv.url]);
        let res = run_connect(None, &argv, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let text = res.out.join("\n");
        assert!(
            text.contains("warning: MCP readiness check failed"),
            "{text}"
        );
        assert!(text.contains("SUPERALIGNED_TOKEN"), "{text}");

        let mut ok_sys = home("readiness-ok");
        ok_sys
            .env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "ok-tok".to_owned());
        let ok_res = run_connect(None, &argv, &ok_sys).await;
        assert!(
            !ok_res.out.join("\n").contains("warning: MCP readiness"),
            "{:?}",
            ok_res.out
        );

        let dry_argv = args(&["cursor", "--url", &srv.url, "--dry-run"]);
        let dry_res = run_connect(None, &dry_argv, &sys).await;
        assert!(
            !dry_res.out.join("\n").contains("warning: MCP readiness"),
            "{:?}",
            dry_res.out
        );

        let oauth_argv = args(&[
            "cursor",
            "--url",
            "https://platform.superaligned.to",
            "--remote-oauth",
        ]);
        let oauth_res = run_connect(None, &oauth_argv, &sys).await;
        let oauth_text = oauth_res.out.join("\n");
        assert!(!oauth_text.contains("`superaligned login`"), "{oauth_text}");
        assert!(
            !oauth_text.contains("warning: MCP readiness")
                && !oauth_text.contains("warning: Superaligned Cloud"),
            "{oauth_text}"
        );

        let bridge_only_oauth_argv = args(&[
            "roo-code",
            "--url",
            "https://platform.superaligned.to",
            "--remote-oauth",
        ]);
        let (bridge_only_res, bridge_only_target) =
            run_install_planned(None, &bridge_only_oauth_argv, &sys);
        assert!(bridge_only_target.is_some());
        let bo_text = bridge_only_res.out.join("\n");
        assert_eq!(
            bo_text.matches("no Superaligned Cloud credentials").count(),
            1,
            "{bo_text}"
        );

        let cloud_argv = args(&["cursor", "--url", "https://platform.superaligned.to"]);
        let cloud_res = run_connect(None, &cloud_argv, &sys).await;
        let cloud_text = cloud_res.out.join("\n");
        assert_eq!(
            cloud_text
                .matches("no Superaligned Cloud credentials")
                .count(),
            1,
            "{cloud_text}"
        );
        assert!(
            !cloud_text.contains("warning: MCP readiness"),
            "{cloud_text}"
        );

        let _ = std::fs::remove_dir_all(&sys.home);
        let _ = std::fs::remove_dir_all(&ok_sys.home);
    }
}
