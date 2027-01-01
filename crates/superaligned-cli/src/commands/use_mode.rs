use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

use aclp_hooks::HarnessId;
use serde_json::json;
use superaligned_engine::core::compat::{Env, state_dir};
use superaligned_engine::service::config::{Config, load_config_file, read_config_path};
use toml_edit::DocumentMut;
use url::Url;

use crate::args::{has, last_of, parse_long};
use crate::cloud::{self, CloudProfile, is_loopback_host};
use crate::commands::auth::run_login;
use crate::commands::doctor::harness::{installed, installed_aclp};
use crate::commands::init::{
    DEFAULT_LISTEN_PORT, WorkerProviderChoice, default_cloud_provider_for,
    write_worker_config_preserving,
};
use crate::commands::init_wizard::signed_out_hint;
use crate::commands::install::run_install;
use crate::commands::service::{restart_worker_or_migrate, services_installed};
use crate::commands::tool::DEFAULT_URL;
use crate::commands::worker::{check_worker_learns_in_cloud, load_worker_config_summary_in};
use crate::harness::aclp::{is_hook_installed, worker_config_path};
use crate::harness::detect::display_name;
use crate::harness::instructions;
use crate::harness::plan::{CloudLogin, cloud_login, is_harness_id};
use crate::install_paths::{default_url, normalize_server_url};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn use_usage() -> Vec<String> {
    crate::help::for_topic("use")
}

#[derive(Clone, Debug, Default)]
pub(crate) struct CloudSwitchOptions {
    pub url: Option<String>,
    pub token: Option<String>,
    pub token_stdin: bool,
    pub no_browser: bool,
    pub connect_all: bool,
    pub no_connect: bool,
    pub mcp_only: bool,
    pub no_instructions: bool,
    pub restart_worker: bool,
    pub provider_choice: Option<WorkerProviderChoice>,
    pub harness_model: Option<String>,
    pub force_worker_config: bool,
}

pub(crate) struct CloudSwitchOutcome {
    pub profile: CloudProfile,
    pub out: Vec<String>,
    pub reconnected: Vec<String>,
    pub was_active: bool,
}

pub(crate) struct LocalSwitchOutcome {
    pub url: String,
    pub learning_off: Option<String>,
    pub out: Vec<String>,
    pub reconnected: Vec<String>,
}

fn resolve_config_path(cwd: &str, raw: &str) -> String {
    let p = Path::new(raw);
    if p.is_absolute() {
        raw.to_owned()
    } else {
        Path::new(cwd).join(p).to_string_lossy().into_owned()
    }
}

const DESKTOP_APP_IDS: [&str; 3] = [
    "to.superaligned.desktop",
    "to.superaligned.desktop.preview",
    "to.superaligned.desktop.dev",
];
const SERVICE_URL_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);

fn desktop_service_url_candidates(home: &str, env: &Env) -> Vec<PathBuf> {
    let mut out = vec![Path::new(&state_dir(home)).join("service.url")];
    if cfg!(target_os = "macos") {
        let base = Path::new(home).join("Library").join("Application Support");
        for id in DESKTOP_APP_IDS {
            out.push(base.join(id).join("engine").join("service.url"));
        }
    } else if cfg!(target_os = "windows") {
        if let Some(appdata) = env.get("APPDATA").filter(|v| !v.trim().is_empty()) {
            let base = PathBuf::from(appdata);
            for id in DESKTOP_APP_IDS {
                out.push(base.join(id).join("engine").join("service.url"));
            }
        }
    } else {
        let base = env
            .get("XDG_DATA_HOME")
            .filter(|v| Path::new(v).is_absolute())
            .map_or_else(
                || Path::new(home).join(".local").join("share"),
                PathBuf::from,
            );
        for id in DESKTOP_APP_IDS {
            out.push(base.join(id).join("engine").join("service.url"));
        }
    }
    out
}

fn read_loopback_service_url(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = normalize_server_url(trimmed).ok()?;
    let parsed = Url::parse(&normalized).ok()?;
    let host = parsed.host_str()?;
    (parsed.scheme() == "http"
        && is_loopback_host(host)
        && parsed.port().is_some()
        && matches!(parsed.path(), "" | "/"))
    .then_some(normalized)
}

pub(crate) fn is_loopback_url_reachable(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let (Some(host), Some(port)) = (parsed.host_str(), parsed.port()) else {
        return false;
    };
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    let Ok(addrs) = (clean_host, port).to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| TcpStream::connect_timeout(&addr, SERVICE_URL_CONNECT_TIMEOUT).is_ok())
}

fn shared_local_service_url(home: &str, env: &Env) -> Option<(String, bool)> {
    let candidates: Vec<String> = desktop_service_url_candidates(home, env)
        .into_iter()
        .filter_map(|p| read_loopback_service_url(&p))
        .collect();
    if let Some(live) = candidates.iter().find(|u| is_loopback_url_reachable(u)) {
        return Some((live.clone(), true));
    }
    candidates.into_iter().next().map(|u| (u, false))
}

pub(crate) fn local_config_for(
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Option<(String, Config)> {
    let raw_path = match explicit_config {
        Some(p) => p.to_owned(),
        None => read_config_path(&[], &sys.cwd, &sys.home).ok()?,
    };
    let resolved = resolve_config_path(&sys.cwd, &raw_path);
    if !Path::new(&resolved).exists() {
        return None;
    }
    let cfg = load_config_file(&resolved, &sys.env, false).ok()?;
    Some((resolved, cfg))
}

pub(crate) fn local_target_for(
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Option<(String, Option<Config>)> {
    if explicit_config.is_some() {
        return local_config_for(explicit_config, sys)
            .map(|(_, cfg)| (default_url(&cfg), Some(cfg)));
    }
    let cfg = local_config_for(None, sys).map(|(_, c)| c);
    match shared_local_service_url(&sys.home, &sys.env) {
        Some((live, true)) => Some((live, cfg)),
        _ if cfg.is_some() => cfg.map(|c| (default_url(&c), Some(c))),
        Some((fallback, false)) => Some((fallback, None)),
        None => None,
    }
}

pub(crate) fn local_base_url(explicit_config: Option<&str>, sys: &Sys) -> String {
    local_target_for(explicit_config, sys)
        .map(|(url, _)| url)
        .unwrap_or_else(|| DEFAULT_URL.to_owned())
}

pub(crate) fn current_mode_and_url(
    explicit_config: Option<&str>,
    sys: &Sys,
) -> (&'static str, String) {
    if let Some(profile) = cloud::active(&sys.home) {
        return ("cloud", profile.url);
    }
    ("local", local_base_url(explicit_config, sys))
}

pub(crate) fn set_worker_server_url(home: &str, url: &str) -> Result<bool, String> {
    let path = worker_config_path(home);
    if !path.exists() {
        return Ok(false);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mut doc = raw
        .parse::<DocumentMut>()
        .map_err(|e| format!("invalid TOML in {}: {e}", path.display()))?;
    doc["server_url"] = toml_edit::value(url);
    let mut body = doc.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let target = path.to_string_lossy().into_owned();
    write_private(&target, &body).map_err(|e| format!("could not write {target}: {e}"))?;
    Ok(true)
}

pub(crate) fn connected_harnesses(sys: &Sys) -> Vec<&'static str> {
    let read_file = |p: &str| std::fs::read_to_string(p).ok();
    let mut ids: Vec<&'static str> = installed(&sys.home, &sys.env, &read_file)
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    for (id, _, _) in installed_aclp(&sys.home, &sys.env, &read_file) {
        if id == "openclaw" && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

fn reconnect_harnesses(
    target_url: &str,
    connect_all: bool,
    mcp_only: bool,
    no_instructions: bool,
    cfg: Option<&Config>,
    sys: &Sys,
) -> (Vec<String>, Vec<String>) {
    let mut reconnected = Vec::new();
    let mut warnings = Vec::new();

    if connect_all {
        let mut args = vec![
            "--all".to_owned(),
            "--url".to_owned(),
            target_url.to_owned(),
        ];
        if mcp_only {
            args.push("--tools-only".to_owned());
        }
        if no_instructions {
            args.push("--no-rules".to_owned());
        }
        let res = run_install(cfg, &args, sys);
        if res.exit_code == 0 {
            for line in &res.out {
                if let Some(rest) = line.strip_prefix("connected ")
                    && let Some(id) = rest.strip_suffix(" to Superaligned:")
                {
                    reconnected.push(id.to_owned());
                } else if line.starts_with("skipped ") {
                    warnings.push(line.clone());
                }
            }
        } else {
            warnings.push(format!("harness connect skipped: {}", res.err.join("; ")));
        }
        return (reconnected, warnings);
    }

    let read_file = |p: &str| std::fs::read_to_string(p).ok();
    let installed_instr = instructions::installed(&sys.home, &sys.env, &read_file);
    let existing = connected_harnesses(sys);

    for id in existing {
        let mut args = vec![id.to_owned(), "--url".to_owned(), target_url.to_owned()];
        let has_hook = HarnessId::parse(id).is_some_and(|hid| is_hook_installed(hid, sys));
        if mcp_only || (id != "openclaw" && !has_hook) {
            args.push("--tools-only".to_owned());
        }
        let has_instr = installed_instr.iter().any(|(h, _)| *h == id);
        if no_instructions || !has_instr {
            args.push("--no-rules".to_owned());
        }
        let res = run_install(cfg, &args, sys);
        if res.exit_code == 0 {
            reconnected.push(id.to_owned());
        } else {
            warnings.push(format!("reconnect {id} skipped: {}", res.err.join("; ")));
        }
    }

    (reconnected, warnings)
}

pub(crate) fn sign_in_steps<'a>(
    ids: impl IntoIterator<Item = &'a str>,
) -> Vec<(&'static str, String)> {
    ids.into_iter()
        .filter(|id| is_harness_id(id))
        .filter_map(|id| {
            let how = match cloud_login(id) {
                CloudLogin::Session => return None,
                CloudLogin::Command(login) => login,
                CloudLogin::Browser => "approve it in the browser when it asks".to_owned(),
            };
            Some((display_name(id)?, how))
        })
        .collect()
}

fn sign_in_line(outcome: &CloudSwitchOutcome) -> Option<String> {
    let steps = sign_in_steps(outcome.reconnected.iter().map(String::as_str));
    if outcome.was_active || steps.is_empty() {
        return None;
    }
    let steps: Vec<String> = steps
        .into_iter()
        .map(|(name, how)| format!("{name}: {how}"))
        .collect();
    Some(format!(
        "sign in once in each agent, if you have not yet: {}",
        steps.join(" | ")
    ))
}

async fn restart_worker_line(mode: &str, explicit_config: Option<&str>, sys: &Sys) -> String {
    if !services_installed(sys).1 {
        return format!("worker: -> {mode}");
    }
    match restart_worker_or_migrate(explicit_config, sys).await {
        Ok(()) => format!("worker: -> {mode}"),
        Err(e) => format!("worker: -> {mode} (restart skipped: {e})"),
    }
}

pub(crate) async fn switch_to_cloud(
    opts: &CloudSwitchOptions,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Result<CloudSwitchOutcome, CommandResult> {
    let mut out = Vec::new();
    let existing = cloud::load(&sys.home);

    if existing.is_none() || opts.url.is_some() || opts.token.is_some() || opts.token_stdin {
        let mut login_args = Vec::new();
        if let Some(ref u) = opts.url {
            login_args.push("--url".to_owned());
            login_args.push(u.clone());
        }
        if let Some(ref t) = opts.token {
            login_args.push("--token".to_owned());
            login_args.push(t.clone());
        }
        if opts.token_stdin {
            login_args.push("--token-stdin".to_owned());
        }
        if opts.no_browser {
            login_args.push("--no-browser".to_owned());
        }
        let login = run_login(&login_args, sys).await;
        if login.exit_code != 0 {
            return Err(login);
        }
        out.extend(
            login
                .out
                .into_iter()
                .filter(|l| !l.starts_with("Next: run `superaligned init --cloud`")),
        );
    }

    let profile = match cloud::set_active(&sys.home, true) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Err(CommandResult::fail(vec![
                "Cloud credentials were not saved. Run `superaligned login` and retry.".to_owned(),
            ]));
        }
        Err(e) => return Err(CommandResult::fail(vec![e])),
    };

    let active_before = existing.as_ref().is_some_and(|p| p.active);
    let was_active = existing.is_some_and(|p| p.active && cloud::same_origin(&p.url, &profile.url));
    let undo = |mut res: CommandResult| {
        if let Err(e) = cloud::set_active(&sys.home, active_before) {
            res.err.push(e);
        }
        res
    };
    let worker_path = worker_config_path(&sys.home);
    let worker_exists = worker_path.exists();
    if !worker_exists || opts.force_worker_config || opts.provider_choice.is_some() {
        let choice = match &opts.provider_choice {
            Some(choice) => choice.clone(),
            None => default_cloud_provider_for(sys),
        };
        if choice == WorkerProviderChoice::Cloud
            && let Err(e) = check_worker_learns_in_cloud(sys).await
        {
            return Err(undo(CommandResult::fail(vec![e])));
        }
        let (_, kept) = match write_worker_config_preserving(
            &sys.home,
            DEFAULT_LISTEN_PORT,
            Some(&choice),
            opts.harness_model.as_deref(),
            None,
            None,
        ) {
            Ok(saved) => saved,
            Err(e) => return Err(undo(CommandResult::fail(vec![e]))),
        };
        out.push(format!(
            "{} {}",
            if worker_exists { "updated" } else { "wrote" },
            worker_path.display()
        ));
        out.extend(kept);
        if let WorkerProviderChoice::Harness(name) = &choice {
            out.extend(signed_out_hint(name, sys));
        }
    }
    if let Err(e) = set_worker_server_url(&sys.home, &profile.url) {
        return Err(undo(CommandResult::fail(vec![e])));
    }

    let mut reconnected = Vec::new();
    if !opts.no_connect {
        let (ids, warnings) = reconnect_harnesses(
            &profile.url,
            opts.connect_all,
            opts.mcp_only,
            opts.no_instructions,
            None,
            sys,
        );
        reconnected = ids;
        out.extend(warnings);
    }

    if opts.restart_worker {
        out.push(restart_worker_line("cloud", explicit_config, sys).await);
    }

    Ok(CloudSwitchOutcome {
        profile,
        out,
        reconnected,
        was_active,
    })
}

pub(crate) struct LocalAgents {
    pub reconnected: Vec<String>,
    pub warnings: Vec<String>,
    pub worker_updated: bool,
}

pub(crate) fn point_to_local(
    local_url: &str,
    connect_all: bool,
    cfg: Option<&Config>,
    sys: &Sys,
) -> Result<LocalAgents, String> {
    cloud::set_active(&sys.home, false)?;
    let worker_updated = set_worker_server_url(&sys.home, local_url)?;
    let (reconnected, warnings) =
        reconnect_harnesses(local_url, connect_all, false, false, cfg, sys);
    Ok(LocalAgents {
        reconnected,
        warnings,
        worker_updated,
    })
}

pub(crate) async fn switch_to_local(
    connect_all: bool,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> Result<LocalSwitchOutcome, CommandResult> {
    let Some((local_url, cfg)) = local_target_for(explicit_config, sys) else {
        return Err(CommandResult::fail(vec![
            "there is no local server yet; run `superaligned init`, then `superaligned use local` and `superaligned start`".to_owned(),
        ]));
    };

    let agents = point_to_local(&local_url, connect_all, cfg.as_ref(), sys)
        .map_err(|e| CommandResult::fail(vec![e]))?;

    let learning_off = load_worker_config_summary_in(&sys.home, &Env::new())
        .is_ok_and(|w| w.provider == "cloud")
        .then(cloud::learning_off);
    let mut out: Vec<String> = learning_off
        .iter()
        .map(|msg| format!("learning: off, {msg}"))
        .collect();

    out.extend(agents.warnings);
    if agents.worker_updated {
        out.push(restart_worker_line("local", explicit_config, sys).await);
    }
    if !is_loopback_url_reachable(&local_url) {
        let fix = if cfg.is_some() {
            "run `superaligned start`"
        } else {
            "open the Superaligned desktop app"
        };
        out.push(format!(
            "server: not running at {local_url}; to start it, {fix}"
        ));
    }

    Ok(LocalSwitchOutcome {
        url: local_url,
        learning_off,
        out,
        reconnected: agents.reconnected,
    })
}

pub async fn run_use(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(use_usage());
    }

    let mut target: Option<&str> = None;
    let mut flag_tokens: Vec<String> = Vec::new();
    let mut i = 0;

    while i < argv.len() {
        let tok = argv[i].as_str();
        if tok.starts_with('-') {
            flag_tokens.push(argv[i].clone());
            if matches!(tok, "--url" | "--token")
                && let Some(val) = argv.get(i + 1)
            {
                flag_tokens.push(val.clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if target.is_none() {
            target = Some(tok);
            i += 1;
            continue;
        }
        return CommandResult::fail(vec![format!("unexpected argument: {tok}")]);
    }

    let parsed = match parse_long(
        &flag_tokens,
        &["--url", "--token"],
        &["--token-stdin", "--no-browser", "--all", "--copy", "--json"],
    ) {
        Ok(v) => v,
        Err(e) => {
            let mut err = vec![e];
            err.extend(use_usage());
            return CommandResult::fail(err);
        }
    };

    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let connect_all = parsed.iter().any(|(k, _)| k == "--all");
    let do_migrate = parsed.iter().any(|(k, _)| k == "--copy");
    let url = last_of(&parsed, "--url").map(str::to_owned);
    let token = last_of(&parsed, "--token").map(str::to_owned);
    let token_stdin = parsed.iter().any(|(k, _)| k == "--token-stdin");
    let no_browser = parsed.iter().any(|(k, _)| k == "--no-browser");
    let has_cloud_auth_flags =
        url.is_some() || token.is_some() || token_stdin || no_browser || do_migrate;

    match target {
        None => {
            if has_cloud_auth_flags || connect_all {
                return CommandResult::fail(vec![
                    "pass `local` or `cloud` when switching mode".to_owned(),
                ]);
            }
            let (mode, current_url) = current_mode_and_url(explicit_config, sys);
            let cloud_signed_in = cloud::load(&sys.home).is_some();
            if as_json {
                let payload = json!({
                    "mode": mode,
                    "url": current_url,
                    "cloud_signed_in": cloud_signed_in,
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                return CommandResult::ok(vec![text]);
            }
            CommandResult::ok(vec![format!("{mode}  {current_url}")])
        }
        Some("cloud") => {
            if do_migrate {
                let existing = cloud::load(&sys.home);
                let prev_active = existing.as_ref().is_some_and(|p| p.active);
                if existing.is_none() || url.is_some() || token.is_some() || token_stdin {
                    let mut login_args = Vec::new();
                    if let Some(ref u) = url {
                        login_args.push("--url".to_owned());
                        login_args.push(u.clone());
                    }
                    if let Some(ref t) = token {
                        login_args.push("--token".to_owned());
                        login_args.push(t.clone());
                    }
                    if token_stdin {
                        login_args.push("--token-stdin".to_owned());
                    }
                    if no_browser {
                        login_args.push("--no-browser".to_owned());
                    }
                    let login = run_login(&login_args, sys).await;
                    if login.exit_code != 0 {
                        return login;
                    }
                    if let Err(e) = cloud::set_active(&sys.home, prev_active) {
                        return CommandResult::fail(vec![e]);
                    }
                }
                let Some(profile_for_mig) = cloud::load(&sys.home) else {
                    return CommandResult::fail(vec![
                        "Cloud credentials were not saved. Run `superaligned login` and retry."
                            .to_owned(),
                    ]);
                };
                let target_url = profile_for_mig.settled_url();
                let mig_report = match crate::commands::migrate::migrate_local_to_cloud_for_use(
                    &target_url,
                    explicit_config,
                    sys,
                    |_| {},
                )
                .await
                {
                    Ok(r) => r,
                    Err(e) => return CommandResult::fail(vec![format!("migration failed: {e}")]),
                };
                let opts = CloudSwitchOptions {
                    url: None,
                    token: None,
                    token_stdin: false,
                    no_browser,
                    connect_all,
                    no_connect: false,
                    mcp_only: false,
                    no_instructions: false,
                    restart_worker: true,
                    provider_choice: None,
                    harness_model: None,
                    force_worker_config: false,
                };
                let outcome = match switch_to_cloud(&opts, explicit_config, sys).await {
                    Ok(v) => v,
                    Err(res) => return res,
                };
                if as_json {
                    let payload = json!({
                        "mode": "cloud",
                        "url": outcome.profile.url,
                        "cloud_signed_in": true,
                        "reconnected": outcome.reconnected,
                        "migration": mig_report,
                    });
                    let text = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string());
                    return CommandResult::ok(vec![text]);
                }
                let mut lines = vec![format!(
                    "migrated {} graphs (+{} entities, +{} memories, +{} edges)",
                    mig_report.graphs.len(),
                    mig_report.entities_created,
                    mig_report.memories_created,
                    mig_report.edges_created,
                )];
                lines.push(format!("mode: cloud  {}", outcome.profile.url));
                if !outcome.reconnected.is_empty() {
                    lines.push(format!("reconnected: {}", outcome.reconnected.join(", ")));
                }
                lines.extend(sign_in_line(&outcome));
                lines.extend(outcome.out);
                return CommandResult::ok(lines);
            }
            let opts = CloudSwitchOptions {
                url,
                token,
                token_stdin,
                no_browser,
                connect_all,
                no_connect: false,
                mcp_only: false,
                no_instructions: false,
                restart_worker: true,
                provider_choice: None,
                harness_model: None,
                force_worker_config: false,
            };
            let outcome = match switch_to_cloud(&opts, explicit_config, sys).await {
                Ok(v) => v,
                Err(res) => return res,
            };
            if as_json {
                let payload = json!({
                    "mode": "cloud",
                    "url": outcome.profile.url,
                    "cloud_signed_in": true,
                    "reconnected": outcome.reconnected,
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                return CommandResult::ok(vec![text]);
            }
            let sign_in = sign_in_line(&outcome);
            let mut lines = Vec::new();
            let mut trailing = Vec::new();
            for line in outcome.out {
                if line.starts_with("worker: ")
                    || line.starts_with("reconnect")
                    || line.starts_with("harness ")
                {
                    trailing.push(line);
                } else {
                    lines.push(line);
                }
            }
            lines.push(format!("mode: cloud  {}", outcome.profile.url));
            if !outcome.reconnected.is_empty() {
                lines.push(format!("reconnected: {}", outcome.reconnected.join(", ")));
            }
            lines.extend(sign_in);
            lines.extend(trailing);
            CommandResult::ok(lines)
        }
        Some("local") => {
            if has_cloud_auth_flags {
                return CommandResult::fail(vec![
                    "--url, --token, --token-stdin, --no-browser, and --copy apply only to `use cloud`"
                        .to_owned(),
                ]);
            }
            let outcome = match switch_to_local(connect_all, explicit_config, sys).await {
                Ok(v) => v,
                Err(res) => return res,
            };
            if as_json {
                let payload = json!({
                    "mode": "local",
                    "url": outcome.url,
                    "cloud_signed_in": cloud::load(&sys.home).is_some(),
                    "reconnected": outcome.reconnected,
                    "learning_off": outcome.learning_off,
                });
                let text =
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                return CommandResult::ok(vec![text]);
            }
            let mut lines = vec![format!("mode: local  {}", outcome.url)];
            if !outcome.reconnected.is_empty() {
                lines.push(format!("reconnected: {}", outcome.reconnected.join(", ")));
            }
            lines.extend(outcome.out);
            CommandResult::ok(lines)
        }
        Some(other) => {
            let mut err = vec![format!(
                "unknown mode: {other} (expected `local` or `cloud`)"
            )];
            err.extend(use_usage());
            CommandResult::fail(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::Value;

    use super::*;
    use crate::args::strs;
    use crate::commands::auth::{run_logout, run_status};
    use crate::commands::test_http::serve;
    use crate::harness::plan::mcp_config_path_in;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-use-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            cwd: h.clone(),
            home: h,
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    fn write_local_config(home: &str, port: u16) {
        let dir = Path::new(home).join(".superaligned");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let body = format!(
            "listen_port = {port}\ndatabase_url = \"postgres://postgres@127.0.0.1:5432/superaligned\"\n"
        );
        std::fs::write(dir.join("config.toml"), body).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn sign_in_steps_name_only_agents_that_sign_in_themselves() {
        let steps = sign_in_steps(["claude-code", "codex", "cursor", "plasma", "pi"]);
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn switching_warns_about_openclaw_without_its_plugin_and_connects_the_others() {
        let sys = temp_sys("openclaw");
        let home = Path::new(&sys.home);
        std::fs::create_dir_all(home.join(".hermes")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(home.join(".openclaw")).unwrap_or_else(|e| panic!("{e}"));
        for (all, skipped) in [
            (true, "skipped openclaw: "),
            (false, "reconnect openclaw skipped: "),
        ] {
            let (done, warnings) =
                reconnect_harnesses("http://127.0.0.1:8787", all, false, true, None, &sys);
            assert!(done.iter().any(|id| id == "hermes"), "{done:?}");
            assert!(done.iter().all(|id| id != "openclaw"), "{done:?}");
            assert!(
                warnings.iter().any(|w| w.starts_with(skipped)
                    && w.contains("openclaw plugins install npm:@superaligned/openclaw")),
                "{warnings:?}"
            );
            let ext = home.join(".openclaw").join("extensions").join("aclp");
            std::fs::create_dir_all(&ext).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(
                home.join(".openclaw").join("openclaw.json"),
                r#"{"plugins":{"entries":{"aclp":{"enabled":true}}}}"#,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(ext.join("index.js"), aclp_hooks::MANAGED)
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn cloud_local_cloud_roundtrip_logs_in_once_and_clears_bearer_and_worker_url_in_local() {
        let me_hits = Arc::new(AtomicUsize::new(0));
        let me_hits_srv = Arc::clone(&me_hits);
        let stub = serve(move |req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                me_hits_srv.fetch_add(1, Ordering::SeqCst);
                return (
                    200,
                    json!({
                        "user": { "id": "u1", "email": "alice@example.com", "name": "Alice" }
                    })
                    .to_string(),
                );
            }
            if req.starts_with("GET /v1/health ") {
                return (200, json!({ "ok": true }).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;

        let sys = temp_sys("roundtrip");
        write_local_config(&sys.home, 18787);

        let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
        let codex_path = mcp_config_path_in("codex", &sys.home, &sys.env);
        if let Some(parent) = Path::new(&claude_path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        if let Some(parent) = Path::new(&codex_path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(
            &claude_path,
            json!({
                "mcpServers": {
                    "other": { "type": "http", "url": "https://other.example/mcp" },
                    "superaligned": { "type": "http", "url": "http://127.0.0.1:18787/mcp" }
                }
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &codex_path,
            "[mcp_servers.superaligned]\nurl = \"http://127.0.0.1:18787/mcp\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let roo_path = mcp_config_path_in("roo-code", &sys.home, &sys.env);
        let roo = run_install(
            None,
            &strs(&["roo-code", "--url", "http://127.0.0.1:18787"]),
            &sys,
        );
        assert_eq!(roo.exit_code, 0, "{:?}", roo.err);
        let roo_entry = || {
            let raw = std::fs::read_to_string(&roo_path).unwrap_or_default();
            let doc: Value = serde_json::from_str(&raw).unwrap_or_default();
            doc["mcpServers"]["superaligned"].clone()
        };

        let first_cloud = run_use(
            &strs(&["cloud", "--url", &stub.url, "--token", "sa_pat_once"]),
            None,
            &sys,
        )
        .await;
        assert_eq!(first_cloud.exit_code, 0, "{:?}", first_cloud.err);
        assert_eq!(me_hits.load(Ordering::SeqCst), 1);
        assert!(
            !first_cloud
                .out
                .iter()
                .any(|l| l.starts_with("sign in once in each agent")),
            "{:?}",
            first_cloud.out
        );
        assert!(
            !first_cloud
                .out
                .join("\n")
                .contains("superaligned init --cloud"),
            "{:?}",
            first_cloud.out
        );

        let worker_path = worker_config_path(&sys.home);
        let worker_cloud = std::fs::read_to_string(&worker_path).unwrap_or_default();
        assert!(worker_cloud.contains(&stub.url), "{worker_cloud}");

        let claude_cloud = std::fs::read_to_string(&claude_path).unwrap_or_default();
        assert!(!claude_cloud.contains("sa_pat_once"), "{claude_cloud}");
        assert!(claude_cloud.contains("\"mcp\""), "{claude_cloud}");
        assert!(claude_cloud.contains("\"claude-code\""), "{claude_cloud}");
        assert!(!claude_cloud.contains(&stub.url), "{claude_cloud}");

        let codex_cloud = std::fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(!codex_cloud.contains("sa_pat_once"), "{codex_cloud}");
        assert!(codex_cloud.contains("\"mcp\""), "{codex_cloud}");
        assert!(codex_cloud.contains("\"codex\""), "{codex_cloud}");
        assert!(!codex_cloud.contains(&stub.url), "{codex_cloud}");

        assert_eq!(roo_entry()["args"][0], "mcp", "{}", roo_entry());

        let back_local = run_use(&strs(&["local"]), None, &sys).await;
        assert_eq!(back_local.exit_code, 0, "{:?}", back_local.err);
        assert!(
            back_local
                .out
                .iter()
                .any(|l| l == "mode: local  http://127.0.0.1:18787"),
            "{:?}",
            back_local.out
        );

        let stored_after_local = cloud::load(&sys.home).unwrap_or_else(|| panic!("profile gone"));
        assert!(!stored_after_local.active);
        assert_eq!(stored_after_local.token, "sa_pat_once");
        assert!(cloud::active(&sys.home).is_none());

        let worker_local = std::fs::read_to_string(&worker_path).unwrap_or_default();
        assert!(
            worker_local.contains("server_url = \"http://127.0.0.1:18787\""),
            "{worker_local}"
        );
        assert!(!worker_local.contains(&stub.url), "{worker_local}");

        let claude_local = std::fs::read_to_string(&claude_path).unwrap_or_default();
        assert!(
            claude_local.contains("http://127.0.0.1:18787/mcp?tools=core"),
            "{claude_local}"
        );
        assert!(!claude_local.contains("Bearer"), "{claude_local}");
        assert!(!claude_local.contains("sa_pat_once"), "{claude_local}");
        assert!(
            claude_local.contains("https://other.example/mcp"),
            "{claude_local}"
        );

        let codex_local = std::fs::read_to_string(&codex_path).unwrap_or_default();
        assert!(
            codex_local.contains("http://127.0.0.1:18787/mcp?tools=core"),
            "{codex_local}"
        );
        assert!(!codex_local.contains("Bearer"), "{codex_local}");
        assert!(!codex_local.contains("sa_pat_once"), "{codex_local}");

        assert_eq!(roo_entry()["url"], "http://127.0.0.1:18787/mcp?tools=core");
        assert!(roo_entry().get("command").is_none(), "{}", roo_entry());

        let use_local_json = run_use(&strs(&["--json"]), None, &sys).await;
        assert_eq!(use_local_json.exit_code, 0, "{:?}", use_local_json.err);
        let parsed: Value =
            serde_json::from_str(&use_local_json.out.join("\n")).unwrap_or(Value::Null);
        assert_eq!(parsed["mode"], "local");
        assert_eq!(parsed["url"], "http://127.0.0.1:18787");
        assert_eq!(parsed["cloud_signed_in"], true);

        let second_cloud = run_use(&strs(&["cloud"]), None, &sys).await;
        assert_eq!(second_cloud.exit_code, 0, "{:?}", second_cloud.err);
        assert_eq!(me_hits.load(Ordering::SeqCst), 1);

        assert_eq!(roo_entry()["args"], json!(["mcp", "roo-code"]));
        let claude_cloud_again = std::fs::read_to_string(&claude_path).unwrap_or_default();
        assert!(
            claude_cloud_again.contains("\"mcp\"")
                && claude_cloud_again.contains("\"claude-code\""),
            "{claude_cloud_again}"
        );
        assert!(
            !claude_cloud_again.contains(&stub.url),
            "{claude_cloud_again}"
        );
        assert!(
            !claude_cloud_again.contains("sa_pat_once"),
            "{claude_cloud_again}"
        );
        let worker_cloud_again = std::fs::read_to_string(&worker_path).unwrap_or_default();
        assert!(
            worker_cloud_again.contains(&stub.url),
            "{worker_cloud_again}"
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn switching_restarts_a_worker_service_and_says_how_to_start_the_local_server() {
        let mut sys = temp_sys("worker-only");
        let xdg = Path::new(&sys.home).join("xdg");
        sys.env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            xdg.to_string_lossy().into_owned(),
        );
        write_local_config(&sys.home, 1);
        cloud::save(
            &sys.home,
            &CloudProfile {
                url: "http://127.0.0.1:9".to_owned(),
                token: "sa_pat_worker".to_owned(),
                active: true,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(worker_config_path(&sys.home), "aclp_port = 1\n")
            .unwrap_or_else(|e| panic!("{e}"));

        for has_worker in [false, true] {
            if has_worker {
                let units = xdg.join("systemd/user");
                std::fs::create_dir_all(&units).unwrap_or_else(|e| panic!("{e}"));
                std::fs::write(units.join("superaligned-worker.service"), "")
                    .unwrap_or_else(|e| panic!("{e}"));
            }
            for mode in ["cloud", "local"] {
                let res = run_use(&strs(&[mode]), None, &sys).await;
                assert_eq!(res.exit_code, 0, "{:?}", res.err);
                let shown = res.out.join("\n");
                assert_eq!(shown.contains("restart skipped"), has_worker, "{shown}");
                let start = "to start it, run `superaligned start`";
                assert_eq!(shown.contains(start), mode == "local", "{shown}");
            }
        }

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn use_local_fails_without_config_toml() {
        let sys = temp_sys("no-config");
        let res = run_use(&strs(&["local"]), None, &sys).await;
        assert_eq!(res.exit_code, 1);
        assert!(
            res.err
                .iter()
                .any(|l| l.contains("run `superaligned init`") && l.contains("superaligned start")),
            "{:?}",
            res.err
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn status_reports_cloud_signed_in_and_override_only_when_override_wins() {
        let local_stub = serve(|req| {
            if req.starts_with("GET /v1/health ") {
                return (200, json!({ "ok": true }).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;
        let local_port: u16 = local_stub
            .url
            .rsplit(':')
            .next()
            .and_then(|p| p.parse().ok())
            .unwrap_or(8787);

        let sys = temp_sys("status-override");
        write_local_config(&sys.home, local_port);
        cloud::save(
            &sys.home,
            &CloudProfile {
                url: "https://platform.superaligned.to".to_owned(),
                token: "sa_pat_saved".to_owned(),
                user_email: Some("bob@example.com".to_owned()),
                user_name: Some("Bob".to_owned()),
                active: false,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let use_plain = run_use(&[], None, &sys).await;
        assert_eq!(use_plain.exit_code, 0);
        assert_eq!(use_plain.out, vec![format!("local  {}", local_stub.url)]);

        let st_plain = run_status(&[], None, &sys).await;
        assert_eq!(st_plain.exit_code, 0, "{:?}", st_plain.err);
        let st_text = st_plain.out.join("\n");
        assert!(
            st_text.contains(&format!("mode: local  {}", local_stub.url)),
            "{st_text}"
        );
        assert!(
            st_text.contains("cloud: signed in as bob@example.com"),
            "{st_text}"
        );
        assert!(!st_text.contains("override:"), "{st_text}");

        let st_json = run_status(&strs(&["--json"]), None, &sys).await;
        assert_eq!(st_json.exit_code, 0);
        let parsed: Value = serde_json::from_str(&st_json.out.join("\n")).unwrap_or(Value::Null);
        assert_eq!(parsed["mode"], "local");
        assert_eq!(parsed["url"], local_stub.url);
        assert_eq!(parsed["cloud_signed_in"], true);

        let mut env_sys = sys.clone();
        env_sys
            .env
            .insert("SUPERALIGNED_URL".to_owned(), local_stub.url.clone());
        let st_env = run_status(&[], None, &env_sys).await;
        assert_eq!(st_env.exit_code, 0);
        assert!(
            st_env.out.iter().any(|l| l == "override: SUPERALIGNED_URL"),
            "{:?}",
            st_env.out
        );

        let st_flag = run_status(&strs(&["--url", &local_stub.url]), None, &sys).await;
        assert_eq!(st_flag.exit_code, 0);
        assert!(
            st_flag.out.iter().any(|l| l == "override: --url"),
            "{:?}",
            st_flag.out
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn logout_in_cloud_mode_switches_harnesses_and_worker_to_local_and_removes_credentials() {
        let stub = serve(|req| {
            if req.starts_with("DELETE /api/cloud/v1/token ") {
                return (200, json!({ "revoked": true }).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;

        let sys = temp_sys("logout-cloud");
        write_local_config(&sys.home, 18789);
        cloud::save(
            &sys.home,
            &CloudProfile {
                url: stub.url.clone(),
                token: "sa_pat_logout".to_owned(),
                user_email: Some("carol@example.com".to_owned()),
                active: true,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let worker_path = worker_config_path(&sys.home);
        std::fs::write(
            &worker_path,
            format!("server_url = \"{}\"\naclp_port = 8788\ndefault_graph = \"default\"\nprovider = \"passthrough\"\n", stub.url),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
        if let Some(parent) = Path::new(&claude_path).parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(
            &claude_path,
            json!({
                "mcpServers": {
                    "superaligned": {
                        "type": "http",
                        "url": format!("{}/mcp", stub.url),
                        "headers": { "Authorization": "Bearer sa_pat_logout" }
                    }
                }
            })
            .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let res = run_logout(&[], &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(cloud::load(&sys.home).is_none());
        assert!(cloud::active(&sys.home).is_none());

        let worker_after = std::fs::read_to_string(&worker_path).unwrap_or_default();
        assert!(
            worker_after.contains("server_url = \"http://127.0.0.1:18789\""),
            "{worker_after}"
        );
        let claude_after = std::fs::read_to_string(&claude_path).unwrap_or_default();
        assert!(
            claude_after.contains("http://127.0.0.1:18789/mcp?tools=core"),
            "{claude_after}"
        );
        assert!(!claude_after.contains("Bearer"), "{claude_after}");
        assert!(!claude_after.contains("sa_pat_logout"), "{claude_after}");

        let use_after = run_use(&[], None, &sys).await;
        assert_eq!(use_after.out, vec!["local  http://127.0.0.1:18789"]);

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn use_local_discovers_shared_service_url_and_falls_back_when_stale() {
        let sys = temp_sys("shared-service-url");
        let sa_dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));

        for bad in [
            "https://evil.example:9999\n",
            "http://127.0.0.1\n",
            "http://127.0.0.1:54329/extra\n",
        ] {
            std::fs::write(sa_dir.join("service.url"), bad).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(shared_local_service_url(&sys.home, &sys.env), None, "{bad}");
        }

        let live_listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
        let live_port = live_listener
            .local_addr()
            .unwrap_or_else(|e| panic!("{e}"))
            .port();
        let live_url = format!("http://127.0.0.1:{live_port}");

        std::fs::write(sa_dir.join("service.url"), format!("{live_url}\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            shared_local_service_url(&sys.home, &sys.env),
            Some((live_url.clone(), true))
        );

        cloud::save(
            &sys.home,
            &CloudProfile {
                url: "https://platform.superaligned.to".to_owned(),
                token: "sa_pat_shared".to_owned(),
                user_email: Some("dev@example.com".to_owned()),
                active: true,
                ..CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let res = run_use(&strs(&["local"]), None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(
            res.out
                .iter()
                .any(|l| l == &format!("mode: local  {live_url}")),
            "{:?}",
            res.out
        );
        assert_eq!(
            run_use(&[], None, &sys).await.out,
            vec![format!("local  {live_url}")]
        );

        write_local_config(&sys.home, 8787);
        assert_eq!(local_base_url(None, &sys), live_url);
        let explicit = sa_dir.join("config.toml").to_string_lossy().into_owned();
        assert_eq!(
            local_base_url(Some(&explicit), &sys),
            "http://127.0.0.1:8787"
        );

        drop(live_listener);
        assert_eq!(local_base_url(None, &sys), "http://127.0.0.1:8787");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn use_cloud_rewrites_legacy_app_profile_worker_and_harnesses_to_platform() {
        for initial_active in [false, true] {
            let sys = temp_sys(&format!("legacy-app-{initial_active}"));
            let sa_dir = Path::new(&sys.home).join(".superaligned");
            std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(
                cloud::cloud_config_path(&sys.home),
                json!({
                    "url": "https://app.superaligned.to",
                    "token": "sa_pat_legacy_switch",
                    "user_email": "alice@example.com",
                    "active": initial_active,
                })
                .to_string(),
            )
            .unwrap_or_else(|e| panic!("{e}"));

            let worker_path = worker_config_path(&sys.home);
            std::fs::write(
                &worker_path,
                "server_url = \"https://app.superaligned.to\"\naclp_port = 8788\ndefault_graph = \"default\"\nprovider = \"passthrough\"\n",
            )
            .unwrap_or_else(|e| panic!("{e}"));

            let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
            let codex_path = mcp_config_path_in("codex", &sys.home, &sys.env);
            if let Some(parent) = Path::new(&claude_path).parent() {
                std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
            }
            if let Some(parent) = Path::new(&codex_path).parent() {
                std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
            }
            std::fs::write(
                &claude_path,
                json!({
                    "mcpServers": {
                        "superaligned": { "type": "http", "url": "https://app.superaligned.to/mcp" }
                    }
                })
                .to_string(),
            )
            .unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(
                &codex_path,
                "[mcp_servers.superaligned]\nurl = \"https://app.superaligned.to/mcp\"\n",
            )
            .unwrap_or_else(|e| panic!("{e}"));

            let res = run_use(&strs(&["cloud"]), None, &sys).await;
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            assert!(
                res.out
                    .iter()
                    .any(|l| l == "mode: cloud  https://platform.superaligned.to"),
                "{:?}",
                res.out
            );

            let stored = cloud::load(&sys.home).unwrap_or_else(|| panic!("cloud.json missing"));
            assert!(stored.active);
            assert_eq!(stored.url, "https://platform.superaligned.to");
            assert_eq!(stored.token, "sa_pat_legacy_switch");
            assert_eq!(stored.user_email.as_deref(), Some("alice@example.com"));

            let worker_after = std::fs::read_to_string(&worker_path).unwrap_or_default();
            assert!(
                worker_after.contains("server_url = \"https://platform.superaligned.to\""),
                "{worker_after}"
            );
            assert!(
                !worker_after.contains("app.superaligned.to"),
                "{worker_after}"
            );

            let claude_after = std::fs::read_to_string(&claude_path).unwrap_or_default();
            assert!(
                claude_after.contains("\"mcp\"") && claude_after.contains("\"claude-code\""),
                "{claude_after}"
            );
            assert!(
                !claude_after.contains("app.superaligned.to"),
                "{claude_after}"
            );

            let codex_after = std::fs::read_to_string(&codex_path).unwrap_or_default();
            assert!(
                codex_after.contains("\"mcp\"") && codex_after.contains("\"codex\""),
                "{codex_after}"
            );
            assert!(
                !codex_after.contains("app.superaligned.to"),
                "{codex_after}"
            );

            let _ = std::fs::remove_dir_all(&sys.home);
        }
    }

    #[tokio::test]
    async fn switching_modes_keeps_the_saved_cloud_address_everywhere() {
        for url in [cloud::LEGACY_CLOUD_URL, cloud::DEFAULT_CLOUD_URL] {
            for active in [false, true] {
                let sys = temp_sys(&format!("saved-address-{}-{active}", url.len()));
                write_local_config(&sys.home, 18787);
                let mut profile = CloudProfile {
                    url: url.to_owned(),
                    token: "sa_desktop_switch".to_owned(),
                    user_email: Some("alice@example.com".to_owned()),
                    graph: Some("work".to_owned()),
                    active,
                    ..CloudProfile::default()
                };
                cloud::save(&sys.home, &profile).unwrap_or_else(|e| panic!("{e}"));
                let worker_path = worker_config_path(&sys.home);
                std::fs::write(
                    &worker_path,
                    format!("server_url = \"{url}\"\nprovider = \"passthrough\"\n"),
                )
                .unwrap_or_else(|e| panic!("{e}"));
                let mcp_url = format!("{url}/mcp?tools=core");
                let claude_path = mcp_config_path_in("claude-code", &sys.home, &sys.env);
                std::fs::write(
                    &claude_path,
                    json!({ "mcpServers": { "superaligned": { "type": "http", "url": mcp_url } } })
                        .to_string(),
                )
                .unwrap_or_else(|e| panic!("{e}"));
                let codex_path = mcp_config_path_in("codex", &sys.home, &sys.env);
                if let Some(parent) = Path::new(&codex_path).parent() {
                    std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
                }
                std::fs::write(
                    &codex_path,
                    format!("[mcp_servers.superaligned]\nurl = \"{mcp_url}\"\n"),
                )
                .unwrap_or_else(|e| panic!("{e}"));

                for mode in ["cloud", "local", "cloud"] {
                    let res = run_use(&strs(&[mode]), None, &sys).await;
                    assert_eq!(res.exit_code, 0, "{:?}", res.err);
                    profile.active = mode == "cloud";
                    assert!(
                        cloud::load(&sys.home).as_ref() == Some(&profile),
                        "{mode} {url}"
                    );
                    if mode == "local" {
                        continue;
                    }
                    let line = format!("mode: cloud  {url}");
                    assert!(res.out.contains(&line), "{:?}", res.out);
                    let worker = std::fs::read_to_string(&worker_path).unwrap_or_default();
                    assert!(
                        worker.contains(&format!("server_url = \"{url}\"")),
                        "{worker}"
                    );
                    for (id, path) in [("claude-code", &claude_path), ("codex", &codex_path)] {
                        let raw = std::fs::read_to_string(path).unwrap_or_default();
                        assert!(
                            raw.contains("\"mcp\"") && raw.contains(&format!("\"{id}\"")),
                            "{id}: {raw}"
                        );
                        assert!(!raw.contains(url), "{id}: {raw}");
                    }
                }
                let _ = std::fs::remove_dir_all(&sys.home);
            }
        }
    }

    #[tokio::test]
    async fn use_cloud_asks_for_a_sign_in_again_when_the_address_of_agents_moves() {
        let sys = temp_sys("moved-address");
        let codex_path = mcp_config_path_in("codex", &sys.home, &sys.env);
        for path in [
            cloud::cloud_config_path(&sys.home),
            PathBuf::from(&codex_path),
        ] {
            let dir = path.parent().unwrap_or_else(|| panic!("no parent"));
            std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(
            cloud::cloud_config_path(&sys.home),
            json!({ "url": cloud::LEGACY_CLOUD_URL, "token": "sa_pat_moved", "active": true })
                .to_string(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            worker_config_path(&sys.home),
            "server_url = \"https://app.superaligned.to\"\nprovider = \"passthrough\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            &codex_path,
            "[mcp_servers.superaligned]\nurl = \"https://app.superaligned.to/mcp?tools=core\"\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));

        for _moved in [true, false] {
            let res = run_use(&strs(&["cloud"]), None, &sys).await;
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            assert!(
                !res.out
                    .iter()
                    .any(|l| l.starts_with("sign in once in each agent")),
                "{:?}",
                res.out
            );
            let codex_after = std::fs::read_to_string(&codex_path).unwrap_or_default();
            assert!(
                codex_after.contains("\"mcp\"") && codex_after.contains("\"codex\""),
                "{codex_after}"
            );
            assert!(
                !codex_after.contains("app.superaligned.to"),
                "{codex_after}"
            );
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
