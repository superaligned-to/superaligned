use std::time::Duration;

use aclp_hooks::{HarnessId, VERSION as ACLP_VERSION, ensure_hook_binary};
use chrono::{DateTime, Utc};
use serde::Serialize;
use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::Config;

use crate::args::{has, parse_long};
use crate::cloud::{Bearer, stored_key};
use crate::commands::hook::hook_env_from_sys;
use crate::commands::mcp::{McpProbe, probe_mcp};
use crate::harness::plan::InstallOpts;
use crate::harness::settings::read_settings;
use crate::install_paths::default_url;
use crate::result::CommandResult;
use crate::sys::Sys;

const SERVER_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

pub mod harness;
pub mod storage;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub exit_code: u32,
    pub checks: Vec<DoctorCheck>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
}

pub fn doctor_usage() -> Vec<String> {
    crate::help::for_topic("doctor")
}

pub fn check_args(argv: &[String]) -> Option<CommandResult> {
    if has(argv, "--help") || has(argv, "-h") {
        return Some(CommandResult::ok(doctor_usage()));
    }
    if let Err(e) = parse_long(argv, &[], &["--fix", "--json"]) {
        let mut err = vec![e];
        err.extend(doctor_usage());
        return Some(CommandResult::fail(err));
    }
    None
}

type Reader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct HarnessProbe {
    pub home: String,
    pub env: Env,
    pub read_text: Reader,
    pub hook_version: Reader,
    pub dir_exists: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub now: DateTime<Utc>,
}

pub fn real_harness_probe(home: &str, env: &Env) -> HarnessProbe {
    HarnessProbe {
        home: home.to_owned(),
        env: env.clone(),
        read_text: Box::new(|p| std::fs::read_to_string(p).ok()),
        hook_version: Box::new(|p| {
            let out = crate::platform::command(p).arg("--version").output().ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }),
        dir_exists: Box::new(|p| std::path::Path::new(p).is_dir()),
        now: Utc::now(),
    }
}

fn check_harness(deps: &HarnessProbe, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    let failed = harness::check_mcp_at(
        &deps.home,
        &deps.env,
        &|p| (deps.read_text)(p),
        &|p| (deps.dir_exists)(p),
        deps.now,
        out,
        err,
    );
    harness::check_hook_binary(
        &deps.home,
        &deps.env,
        &|p| (deps.read_text)(p),
        &|p| (deps.hook_version)(p),
        &|p| (deps.dir_exists)(p),
        out,
    );
    failed
}

fn extract_harness(line: &str) -> Option<String> {
    let start = line.find('(')?;
    let rest = &line[start + 1..];
    let end = rest.find(')')?;
    let inside = rest[..end].split(',').next()?.trim();
    if inside.is_empty() || inside.contains("://") || inside.contains('/') || inside.contains(' ') {
        return None;
    }
    Some(inside.to_owned())
}

fn classify_check(line: &str, status: &'static str) -> DoctorCheck {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    let name = if lower.contains("missing matching mcp entry") {
        "mcp_missing"
    } else if lower.starts_with("mcp endpoint (") {
        "mcp_endpoint"
    } else if lower.contains("stale managed ") {
        "stale_rules"
    } else if lower.contains("codex hook feature") {
        "codex_hooks_feature"
    } else if lower.contains("aclp hook (") && lower.contains("hook.log") {
        "hook_log"
    } else if lower.contains("learning queue backlog") {
        "spool_backlog"
    } else if lower.contains("learning queue stalled") {
        "spool_stalled"
    } else if lower.contains("embeddings fallback warning") {
        "worker_embeddings"
    } else if lower.starts_with("storage:") {
        "storage"
    } else if lower.starts_with("server:") {
        "server"
    } else if lower.starts_with("cloud") {
        "cloud"
    } else if lower.starts_with("worker:") {
        "worker"
    } else if lower.starts_with("provider:") {
        "provider"
    } else if lower.starts_with("embeddings:") {
        "embeddings"
    } else if lower.starts_with("aclp registry") {
        "aclp_registry"
    } else if lower.starts_with("aclp hook binary") || lower.contains("aclp hook binary") {
        "hook_binary"
    } else if lower.starts_with("aclp hook (") {
        "aclp_hook"
    } else if lower.starts_with("instructions (") {
        "instructions"
    } else if lower.starts_with("mcp server") {
        "mcp_server"
    } else {
        "check"
    };
    DoctorCheck {
        name: name.to_owned(),
        status,
        harness: extract_harness(trimmed),
        message: trimmed.to_owned(),
    }
}

fn is_warning_line(line: &str) -> bool {
    let lower = line.trim_start().to_ascii_lowercase();
    lower.starts_with("warning:") || lower.contains(": warning:")
}

pub(crate) fn build_report(res: &CommandResult, fixed: &[String]) -> DoctorReport {
    let mut checks = Vec::new();
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    for line in &res.out {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("fixed:") {
            continue;
        }
        if is_warning_line(trimmed) {
            warnings.push(trimmed.to_owned());
            checks.push(classify_check(trimmed, "warn"));
        } else {
            checks.push(classify_check(trimmed, "ok"));
        }
    }
    for line in &res.err {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        errors.push(trimmed.to_owned());
        checks.push(classify_check(trimmed, "fail"));
    }
    DoctorReport {
        ok: res.exit_code == 0,
        exit_code: res.exit_code,
        checks,
        warnings,
        errors,
        fixed: fixed.to_vec(),
    }
}

fn finalize_result(mut res: CommandResult, fixed: Vec<String>, as_json: bool) -> CommandResult {
    if as_json {
        let report = build_report(&res, &fixed);
        let body = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_owned());
        return CommandResult {
            exit_code: res.exit_code,
            out: vec![body],
            err: Vec::new(),
        };
    }
    if !fixed.is_empty() {
        let mut lines: Vec<String> = fixed.into_iter().map(|f| format!("fixed: {f}")).collect();
        lines.extend(res.out);
        res.out = lines;
    }
    res
}

fn resolve_fix_mcp_target(cfg: Option<&Config>, sys: &Sys) -> Option<(String, Option<String>)> {
    if let Some(profile) = crate::cloud::active(&sys.home) {
        return Some((profile.url, None));
    }
    let settings = read_settings(&sys.env);
    let url = settings
        .url
        .or_else(|| cfg.map(default_url))
        .or_else(|| crate::harness::aclp::read_worker_server_url(&sys.home))?;
    let token = settings.token.or_else(|| stored_key(&sys.home, &url));
    Some((url, token))
}

fn needs_hook_binary_refresh(home: &str, env: &Env, read: &dyn Fn(&str) -> Option<String>) -> bool {
    let aclp_found = harness::installed_aclp(home, env, read);
    let has_non_openclaw = aclp_found
        .iter()
        .any(|(h, _, _)| *h != HarnessId::Openclaw.as_str());
    if !has_non_openclaw {
        return false;
    }
    let sys = Sys {
        home: home.to_owned(),
        cwd: home.to_owned(),
        env: env.clone(),
    };
    let hook_env = hook_env_from_sys(&sys);
    let bin = hook_env.hook_binary_path();
    let out = crate::platform::command(&bin)
        .arg("--version")
        .output()
        .ok();
    match out {
        Some(o) if o.status.success() => {
            let line = String::from_utf8_lossy(&o.stdout);
            line.trim().trim_start_matches("aclp-hook ") != ACLP_VERSION
        }
        _ => true,
    }
}

fn run_doctor_fix(cfg: Option<&Config>, sys: &Sys) -> (Vec<String>, Vec<String>) {
    let mut fixed = Vec::new();
    let mut warnings = Vec::new();
    let read = |p: &str| std::fs::read_to_string(p).ok();

    let instr = crate::harness::instructions::refresh_installed(&sys.home, &sys.env);
    fixed.extend(instr.refreshed);
    warnings.extend(instr.warnings);

    if needs_hook_binary_refresh(&sys.home, &sys.env, &read) {
        let hook_env = hook_env_from_sys(sys);
        match ensure_hook_binary(&hook_env) {
            Ok(path) => fixed.push(format!("aclp hook binary: {}", path.display())),
            Err(e) => warnings.push(format!("warning: could not refresh aclp-hook binary: {e}")),
        }
    }

    let hooks = crate::harness::aclp::refresh_installed_hooks(sys);
    fixed.extend(hooks.refreshed);
    warnings.extend(hooks.warnings);

    if harness::installed_aclp(&sys.home, &sys.env, &read)
        .iter()
        .any(|(h, _, _)| *h == HarnessId::Codex.as_str())
    {
        let codex_cfg = crate::harness::plan::mcp_config_path_in("codex", &sys.home, &sys.env);
        match crate::harness::install::ensure_codex_hooks_feature_in_file(&codex_cfg, false) {
            Ok((true, _)) => fixed.push(format!("codex [features] hooks = true ({codex_cfg})")),
            Ok((false, note)) if note.starts_with("warning:") => {
                if !warnings.contains(&note) {
                    warnings.push(note);
                }
            }
            Ok((false, _)) => {}
            Err(e) => warnings.push(format!("warning: {}", e.0)),
        }
    }

    let missing_mcp = harness::missing_mcp_harnesses(&sys.home, &sys.env, &read);
    if !missing_mcp.is_empty() {
        match resolve_fix_mcp_target(cfg, sys) {
            Some((url, token)) => {
                for (harness, _) in missing_mcp {
                    let opts = InstallOpts {
                        harness: harness.to_owned(),
                        url: url.clone(),
                        token: token.clone(),
                        home: sys.home.clone(),
                        remote_oauth: false,
                    };
                    match crate::harness::install::connect(&opts, &sys.env) {
                        Ok(applied) => {
                            for p in applied.written {
                                fixed.push(format!("mcp server ({harness}): {p}"));
                            }
                        }
                        Err(e) => warnings.push(format!(
                            "warning: could not install MCP server for {harness}: {e}"
                        )),
                    }
                }
            }
            None => warnings.push(
                "warning: could not determine server URL to re-install missing MCP entries (run: superaligned connect <agent> --url <url>)"
                    .to_owned(),
            ),
        }
    }

    (fixed, warnings)
}

pub(crate) async fn check_remote_mcp_endpoints(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> (Vec<String>, Vec<String>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    for ep in harness::remote_mcp_endpoints(home, env, read) {
        let token = match ep.bearer_token.as_deref() {
            Some(tok) => Bearer::Key(tok.to_owned()),
            None => Bearer::None,
        };
        let label = ep.harnesses.join(", ");
        match probe_mcp(&ep.url, &token).await {
            McpProbe::Ready => out.push(format!("mcp endpoint ({}) [{label}]: ok", ep.url)),
            McpProbe::Unauthorized(detail) => err.push(format!(
                "mcp endpoint ({}) [{label}]: auth failed ({detail})",
                ep.url
            )),
            McpProbe::Failed(detail) => err.push(format!(
                "mcp endpoint ({}) [{label}]: unreachable ({detail})",
                ep.url
            )),
        }
    }
    (out, err)
}

async fn append_remote_mcp_checks(res: &mut CommandResult, sys: &Sys) {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let (out, err) = check_remote_mcp_endpoints(&sys.home, &sys.env, &read).await;
    res.out.extend(out);
    if !err.is_empty() {
        res.err.extend(err);
        res.exit_code = 1;
    }
}

pub fn run_harness_doctor_with(deps: &HarnessProbe) -> CommandResult {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let failed = check_harness(deps, &mut out, &mut err);
    CommandResult {
        exit_code: u32::from(failed),
        out,
        err,
    }
}

pub fn run_harness_doctor(sys: &Sys) -> CommandResult {
    run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env))
}

pub async fn run_harness_doctor_cli(argv: &[String], sys: &Sys) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let fix = has(argv, "--fix");
    let as_json = has(argv, "--json");
    let (fixed, fix_warnings) = if fix {
        run_doctor_fix(None, sys)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut res = run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env));
    res.out.extend(fix_warnings);
    append_remote_mcp_checks(&mut res, sys).await;
    finalize_result(res, fixed, as_json)
}

pub async fn run_cloud_doctor(sys: &Sys) -> CommandResult {
    run_cloud_doctor_cli(&[], sys).await
}

pub async fn run_cloud_doctor_cli(argv: &[String], sys: &Sys) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let fix = has(argv, "--fix");
    let as_json = has(argv, "--json");
    let (fixed, fix_warnings) = if fix {
        run_doctor_fix(None, sys)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut res = run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env));
    res.out.extend(fix_warnings);
    append_remote_mcp_checks(&mut res, sys).await;
    let Some(profile) = crate::cloud::load(&sys.home) else {
        return finalize_result(res, fixed, as_json);
    };
    res.out.push(format!("cloud: {}", profile.url));
    if let Some(email) = &profile.user_email {
        res.out.push(format!("cloud account: {email}"));
    }
    match crate::http::client() {
        Ok(http) => {
            let health_url = format!("{}/v1/health", profile.url.trim_end_matches('/'));
            let req = http
                .get(&health_url)
                .timeout(std::time::Duration::from_secs(5));
            match Bearer::for_url(&sys.home, &profile.url).send(req).await {
                Ok(resp) if resp.status().is_success() => {
                    res.out.push("cloud health: ok".to_owned());
                }
                Ok(resp) => {
                    res.err.push(format!(
                        "cloud health: HTTP {} at {health_url}",
                        resp.status()
                    ));
                    res.exit_code = 1;
                }
                Err(e) => {
                    res.err.push(format!("cloud health: {e}"));
                    res.exit_code = 1;
                }
            }
        }
        Err(e) => {
            res.err.push(format!("cloud health: {e}"));
            res.exit_code = 1;
        }
    }
    res.out
        .extend(super::worker::doctor_report_in(&sys.home, &sys.env).await);
    let (out, err) = super::worker::provider_report(sys).await;
    res.out.extend(out);
    if !err.is_empty() {
        res.err.extend(err);
        res.exit_code = 1;
    }
    finalize_result(res, fixed, as_json)
}

pub(crate) async fn server_report_at(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let health_url = format!("{base}/v1/health");
    let start_hint = "start with `superaligned start` or `superaligned start --here`";
    match crate::http::client() {
        Ok(http) => match http
            .get(&health_url)
            .timeout(SERVER_HEALTH_TIMEOUT)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => format!("server: healthy at {base}"),
            Ok(resp) => format!("server: HTTP {} at {health_url}", resp.status()),
            Err(_) => format!("server: not reachable at {health_url} ({start_hint})"),
        },
        Err(e) => format!("server: health check failed ({e})"),
    }
}

pub async fn run_doctor_cli(cfg: &Config, argv: &[String], sys: &Sys) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let fix = has(argv, "--fix");
    let as_json = has(argv, "--json");
    let (fixed, fix_warnings) = if fix {
        run_doctor_fix(Some(cfg), sys)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut res = run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env));
    res.out.extend(fix_warnings);
    append_remote_mcp_checks(&mut res, sys).await;
    let r = storage::report(cfg, &sys.home, fix).await;
    res.out.extend(r.out);
    if !r.err.is_empty() {
        res.err.extend(r.err);
        res.exit_code = 1;
    }
    res.out.push(server_report_at(&default_url(cfg)).await);
    if cfg!(target_os = "macos") {
        let (out, err) = super::service::doctor_report(cfg, &super::service::real_ctx(sys)).await;
        res.out.extend(out);
        if !err.is_empty() {
            res.err.extend(err);
            res.exit_code = 1;
        }
    } else if cfg!(target_os = "linux") {
        let (out, err) = super::systemd::doctor_report(cfg, &super::systemd::real_ctx(sys)).await;
        res.out.extend(out);
        if !err.is_empty() {
            res.err.extend(err);
            res.exit_code = 1;
        }
    } else if cfg!(target_os = "windows") {
        let (out, err) =
            super::windows_service::doctor_report(cfg, &super::windows_service::real_ctx(sys))
                .await;
        res.out.extend(out);
        if !err.is_empty() {
            res.err.extend(err);
            res.exit_code = 1;
        }
    }
    res.out
        .extend(super::worker::doctor_report_in(&sys.home, &sys.env).await);
    let (out, err) = super::worker::provider_report(sys).await;
    res.out.extend(out);
    if !err.is_empty() {
        res.err.extend(err);
        res.exit_code = 1;
    }
    res.out
        .extend(super::embeddings::doctor_report_in(cfg, sys).await);
    finalize_result(res, fixed, as_json)
}

#[cfg(test)]
mod tests;
