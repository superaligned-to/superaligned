use std::path::Path;
use std::time::Duration;

use aclp_hooks::{VERSION as ACLP_VERSION, ensure_hook_binary};
use chrono::{DateTime, Utc};
use serde::Serialize;
use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::Config;

use crate::args::{has, parse_long};
use crate::cloud::Bearer;
use crate::commands::hook::hook_env_from_sys;
use crate::commands::mcp::{McpProbe, probe_mcp};
use crate::harness::plan::InstallOpts;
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

impl DoctorCheck {
    pub(crate) fn new(
        name: &str,
        status: &'static str,
        harness: Option<&str>,
        message: String,
    ) -> Self {
        Self {
            name: name.to_owned(),
            status,
            harness: harness.map(str::to_owned),
            message,
        }
    }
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

pub(super) struct DoctorOutput {
    pub(super) out: Vec<String>,
    pub(super) err: Vec<String>,
    pub(super) checks: Vec<DoctorCheck>,
    pub(super) exit_code: u32,
}

impl DoctorOutput {
    pub(super) fn new() -> Self {
        Self {
            out: Vec::new(),
            err: Vec::new(),
            checks: Vec::new(),
            exit_code: 0,
        }
    }

    fn ok(&mut self, name: &str, harness: Option<&str>, msg: String) {
        self.checks
            .push(DoctorCheck::new(name, "ok", harness, msg.clone()));
        self.out.push(msg);
    }

    fn fail(&mut self, name: &str, harness: Option<&str>, msg: String) {
        self.checks
            .push(DoctorCheck::new(name, "fail", harness, msg.clone()));
        self.err.push(msg);
        self.exit_code = 1;
    }

    fn push_legacy_out(&mut self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let status = if is_warning_line(trimmed) {
                "warn"
            } else {
                "ok"
            };
            self.checks.push(classify_legacy_check(trimmed, status));
            self.out.push(line);
        }
    }

    fn push_legacy_err(&mut self, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.checks.push(classify_legacy_check(trimmed, "fail"));
            self.err.push(line);
            self.exit_code = 1;
        }
    }

    fn into_command_result(mut self, fixed: Vec<String>, as_json: bool) -> CommandResult {
        if as_json {
            let warnings = self
                .checks
                .iter()
                .filter(|c| c.status == "warn")
                .map(|c| c.message.clone())
                .collect();
            let errors = self
                .checks
                .iter()
                .filter(|c| c.status == "fail")
                .map(|c| c.message.clone())
                .collect();
            let report = DoctorReport {
                ok: self.exit_code == 0,
                exit_code: self.exit_code,
                checks: self.checks,
                warnings,
                errors,
                fixed,
            };
            let body = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_owned());
            return CommandResult {
                exit_code: self.exit_code,
                out: vec![body],
                err: Vec::new(),
            };
        }
        if !fixed.is_empty() {
            let mut lines: Vec<String> = fixed.into_iter().map(|f| format!("fixed: {f}")).collect();
            lines.extend(self.out);
            self.out = lines;
        }
        CommandResult {
            exit_code: self.exit_code,
            out: self.out,
            err: self.err,
        }
    }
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
    let sys = Sys {
        home: home.to_owned(),
        cwd: home.to_owned(),
        env: env.clone(),
    };
    let hook_log = hook_env_from_sys(&sys)
        .hook_log_path()
        .to_string_lossy()
        .into_owned();
    HarnessProbe {
        home: home.to_owned(),
        env: env.clone(),
        read_text: Box::new(move |p| {
            if p == hook_log {
                super::worker::read_tail_bounded(Path::new(p), aclp_hooks::hook_log::MAX_LOG_BYTES)
            } else {
                std::fs::read_to_string(p).ok()
            }
        }),
        hook_version: Box::new(|p| {
            let out = crate::platform::command(p).arg("--version").output().ok()?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }),
        dir_exists: Box::new(|p| Path::new(p).is_dir()),
        now: Utc::now(),
    }
}

fn check_harness(deps: &HarnessProbe, result: &mut DoctorOutput) {
    let failed = harness::check_mcp_at_structured(
        &deps.home,
        &deps.env,
        &|p| (deps.read_text)(p),
        &|p| (deps.dir_exists)(p),
        deps.now,
        result,
    );
    harness::check_hook_binary_structured(
        &deps.home,
        &deps.env,
        &|p| (deps.read_text)(p),
        &|p| (deps.hook_version)(p),
        &|p| (deps.dir_exists)(p),
        result,
    );
    if failed {
        result.exit_code = 1;
    }
}

fn extract_supported_harness(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if lower.starts_with("aclp registry") {
        return None;
    }
    let start = line.find('(')?;
    let rest = &line[start + 1..];
    let end = rest.find(')')?;
    let inside = rest[..end].split(',').next()?.trim();
    crate::harness::aclp::is_supported_harness(inside).then(|| inside.to_owned())
}

fn classify_legacy_check(line: &str, status: &'static str) -> DoctorCheck {
    let lower = line.to_ascii_lowercase();
    let name = if lower.contains("learning queue backlog") {
        "spool_backlog"
    } else if lower.contains("learning queue stalled") {
        "spool_stalled"
    } else if lower.contains("embeddings fallback warning") {
        "worker_embeddings"
    } else if lower.contains("chronically ignored") {
        "ignored_memories"
    } else if lower.starts_with("storage:") {
        "storage"
    } else if lower.starts_with("server:") {
        "server"
    } else if lower.starts_with("worker:") {
        "worker"
    } else if lower.starts_with("provider:") {
        "provider"
    } else if lower.starts_with("embeddings:") {
        "embeddings"
    } else {
        "check"
    };
    DoctorCheck {
        name: name.to_owned(),
        status,
        harness: extract_supported_harness(line),
        message: line.to_owned(),
    }
}

fn is_warning_line(line: &str) -> bool {
    let lower = line.trim_start().to_ascii_lowercase();
    lower.starts_with("warning:") || lower.contains(": warning:")
}

pub(crate) fn sanitize_url_for_display(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => {
            let base = raw.split(['?', '#']).next().unwrap_or(raw);
            base.rsplit_once('@')
                .map_or_else(|| base.to_owned(), |(_, host)| format!("<redacted>@{host}"))
        }
    }
}

fn scrub_url_suffixes(text: &str, base: &str) -> String {
    if base.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(base) {
        out.push_str(&rest[..idx + base.len()]);
        let after = &rest[idx + base.len()..];
        if after.starts_with(['?', '#']) {
            let end = after
                .find(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '"' | '\'' | ',' | ';'))
                .unwrap_or(after.len());
            rest = &after[end..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn scrub_embedded_http_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest
        .find("http://")
        .into_iter()
        .chain(rest.find("https://"))
        .min()
    {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        let end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '"' | '\'' | ',' | ';'))
            .unwrap_or(after.len());
        let token = &after[..end];
        if token.contains(['@', '?', '#']) {
            out.push_str(&sanitize_url_for_display(token));
        } else {
            out.push_str(token);
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn sanitize_detail_for_display(detail: &str, raw_url: &str, display_url: &str) -> String {
    let mut out = detail.replace(raw_url, display_url);
    out = scrub_url_suffixes(&out, display_url);
    out = scrub_embedded_http_urls(&out);
    if let Ok(parsed) = url::Url::parse(raw_url.trim()) {
        if let Some(q) = parsed.query().filter(|s| !s.is_empty()) {
            out = out.replace(&format!("?{q}"), "");
        }
        if let Some(f) = parsed.fragment().filter(|s| !s.is_empty()) {
            out = out.replace(&format!("#{f}"), "");
        }
        let mut secrets: Vec<String> = Vec::new();
        let mut push_secret = |s: &str| {
            if !s.is_empty() && !secrets.iter().any(|existing| existing == s) {
                secrets.push(s.to_owned());
            }
        };
        push_secret(parsed.username());
        if let Some(pw) = parsed.password() {
            push_secret(pw);
        }
        if let Some(q) = parsed.query() {
            push_secret(q);
            for pair in q.split('&') {
                if let Some((_, raw_val)) = pair.split_once('=') {
                    push_secret(raw_val);
                }
            }
        }
        if let Some(f) = parsed.fragment() {
            push_secret(f);
        }
        for (_, v) in parsed.query_pairs() {
            push_secret(&v);
        }
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        for secret in secrets {
            out = out.replace(&secret, "[redacted]");
        }
    }
    out
}

fn needs_hook_binary_refresh(aclp_found: &[(&'static str, Vec<String>, bool)], sys: &Sys) -> bool {
    if !aclp_found
        .iter()
        .any(|(h, _, _)| harness::is_hook_harness(h))
    {
        return false;
    }
    let hook_env = hook_env_from_sys(sys);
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

fn run_doctor_fix(cfg: Option<&Config>, sys: &Sys) -> (Vec<String>, Vec<DoctorCheck>) {
    let mut fixed = Vec::new();
    let mut checks = Vec::new();
    let warn = |checks: &mut Vec<DoctorCheck>, name: &str, harness: Option<&str>, msg: String| {
        checks.push(DoctorCheck::new(name, "warn", harness, msg));
    };
    let read = |p: &str| std::fs::read_to_string(p).ok();

    let instr = crate::harness::instructions::refresh_installed(&sys.home, &sys.env);
    fixed.extend(instr.refreshed);
    for w in instr.warnings {
        warn(&mut checks, "stale_rules", None, w);
    }

    let found = harness::installed(&sys.home, &sys.env, &read);
    let aclp_found = harness::installed_aclp(&sys.home, &sys.env, &read);

    if needs_hook_binary_refresh(&aclp_found, sys) {
        let hook_env = hook_env_from_sys(sys);
        match ensure_hook_binary(&hook_env) {
            Ok(path) => fixed.push(format!("aclp hook binary: {}", path.display())),
            Err(e) => warn(
                &mut checks,
                "hook_binary",
                None,
                format!("warning: could not refresh aclp-hook binary: {e}"),
            ),
        }
    }

    let hooks = crate::harness::aclp::refresh_installed_hooks(sys);
    fixed.extend(hooks.refreshed);
    for w in hooks.warnings {
        warn(&mut checks, "aclp_hook", None, w);
    }

    let missing_mcp = harness::missing_mcp_harnesses_from(&found, &aclp_found, &sys.home, &sys.env);
    if !missing_mcp.is_empty() {
        match crate::commands::install::resolve_server_target(cfg, None, sys) {
            Ok((Some(url), token, _)) => {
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
                        Err(e) => warn(
                            &mut checks,
                            "mcp_missing",
                            Some(harness),
                            format!("warning: could not install MCP server for {harness}: {e}"),
                        ),
                    }
                }
            }
            Ok((None, _, _)) => warn(
                &mut checks,
                "mcp_missing",
                None,
                "warning: could not determine server URL to re-install missing MCP entries (run: superaligned connect <agent> --url <url>)"
                    .to_owned(),
            ),
            Err(e) => warn(
                &mut checks,
                "mcp_missing",
                None,
                format!("warning: invalid server URL while re-installing missing MCP entries: {e}"),
            ),
        }
    }

    (fixed, checks)
}

pub(crate) async fn check_remote_mcp_endpoints(
    home: &str,
    env: &Env,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    for ep in harness::remote_mcp_endpoints(home, env, read) {
        let token = match ep.bearer_token.as_deref() {
            Some(tok) => Bearer::Key(tok.to_owned()),
            None => Bearer::None,
        };
        let display_url = sanitize_url_for_display(&ep.url);
        let label = ep.harnesses.join(", ");
        let primary_harness = (ep.harnesses.len() == 1).then(|| ep.harnesses[0]);
        match probe_mcp(&ep.url, &token).await {
            McpProbe::Ready => checks.push(DoctorCheck::new(
                "mcp_endpoint",
                "ok",
                primary_harness,
                format!("mcp endpoint ({display_url}) [{label}]: ok"),
            )),
            McpProbe::Unauthorized(detail) => {
                let detail = sanitize_detail_for_display(&detail, &ep.url, &display_url);
                checks.push(DoctorCheck::new(
                    "mcp_endpoint",
                    "fail",
                    primary_harness,
                    format!("mcp endpoint ({display_url}) [{label}]: auth failed ({detail})"),
                ));
            }
            McpProbe::Failed(detail) => {
                let detail = sanitize_detail_for_display(&detail, &ep.url, &display_url);
                checks.push(DoctorCheck::new(
                    "mcp_endpoint",
                    "fail",
                    primary_harness,
                    format!("mcp endpoint ({display_url}) [{label}]: unreachable ({detail})"),
                ));
            }
        }
    }
    checks
}

async fn append_remote_mcp_checks(result: &mut DoctorOutput, sys: &Sys) {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    for check in check_remote_mcp_endpoints(&sys.home, &sys.env, &read).await {
        match check.status {
            "fail" => {
                result.err.push(check.message.clone());
                result.exit_code = 1;
            }
            _ => result.out.push(check.message.clone()),
        }
        result.checks.push(check);
    }
}

async fn append_worker_checks(result: &mut DoctorOutput, sys: &Sys) {
    result.push_legacy_out(super::worker::doctor_report_in(&sys.home, &sys.env).await);
    let (out, err) = super::worker::provider_report(sys).await;
    result.push_legacy_out(out);
    result.push_legacy_err(err);
}

enum DoctorMode<'a> {
    Harness,
    Cloud,
    Local(&'a Config),
}

async fn run_doctor(mode: DoctorMode<'_>, argv: &[String], sys: &Sys) -> CommandResult {
    if let Some(early) = check_args(argv) {
        return early;
    }
    let fix = has(argv, "--fix");
    let as_json = has(argv, "--json");
    let cfg = match mode {
        DoctorMode::Local(c) => Some(c),
        DoctorMode::Harness | DoctorMode::Cloud => None,
    };
    let (fixed, fix_warnings) = if fix {
        run_doctor_fix(cfg, sys)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut result = DoctorOutput::new();
    check_harness(&real_harness_probe(&sys.home, &sys.env), &mut result);
    for w in fix_warnings {
        result.out.push(w.message.clone());
        result.checks.push(w);
    }
    append_remote_mcp_checks(&mut result, sys).await;

    match mode {
        DoctorMode::Harness => {}
        DoctorMode::Cloud => {
            if let Some(profile) = crate::cloud::load(&sys.home) {
                result.ok("cloud", None, format!("cloud: {}", profile.url));
                if let Some(email) = &profile.user_email {
                    result.ok("cloud", None, format!("cloud account: {email}"));
                }
                match crate::http::client() {
                    Ok(http) => {
                        let health_url = format!("{}/v1/health", profile.url.trim_end_matches('/'));
                        let req = http
                            .get(&health_url)
                            .timeout(std::time::Duration::from_secs(5));
                        match Bearer::for_url(&sys.home, &profile.url).send(req).await {
                            Ok(resp) if resp.status().is_success() => {
                                result.ok("cloud", None, "cloud health: ok".to_owned());
                            }
                            Ok(resp) => {
                                result.fail(
                                    "cloud",
                                    None,
                                    format!("cloud health: HTTP {} at {health_url}", resp.status()),
                                );
                            }
                            Err(e) => {
                                result.fail("cloud", None, format!("cloud health: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        result.fail("cloud", None, format!("cloud health: {e}"));
                    }
                }
                append_worker_checks(&mut result, sys).await;
            }
        }
        DoctorMode::Local(cfg) => {
            let r = storage::report(cfg, &sys.home, fix).await;
            result.push_legacy_out(r.out);
            result.push_legacy_err(r.err);
            let srv = server_report_at(&default_url(cfg)).await;
            result.ok("server", None, srv);
            if cfg!(target_os = "macos") {
                let (out, err) =
                    super::service::doctor_report(cfg, &super::service::real_ctx(sys)).await;
                result.push_legacy_out(out);
                result.push_legacy_err(err);
            } else if cfg!(target_os = "linux") {
                let (out, err) =
                    super::systemd::doctor_report(cfg, &super::systemd::real_ctx(sys)).await;
                result.push_legacy_out(out);
                result.push_legacy_err(err);
            } else if cfg!(target_os = "windows") {
                let (out, err) = super::windows_service::doctor_report(
                    cfg,
                    &super::windows_service::real_ctx(sys),
                )
                .await;
                result.push_legacy_out(out);
                result.push_legacy_err(err);
            }
            append_worker_checks(&mut result, sys).await;
            result.push_legacy_out(super::embeddings::doctor_report_in(cfg, sys).await);
        }
    }

    result.into_command_result(fixed, as_json)
}

pub fn run_harness_doctor_with(deps: &HarnessProbe) -> CommandResult {
    let mut result = DoctorOutput::new();
    check_harness(deps, &mut result);
    result.into_command_result(Vec::new(), false)
}

pub fn run_harness_doctor(sys: &Sys) -> CommandResult {
    run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env))
}

pub async fn run_harness_doctor_cli(argv: &[String], sys: &Sys) -> CommandResult {
    run_doctor(DoctorMode::Harness, argv, sys).await
}

pub async fn run_cloud_doctor(sys: &Sys) -> CommandResult {
    run_cloud_doctor_cli(&[], sys).await
}

pub async fn run_cloud_doctor_cli(argv: &[String], sys: &Sys) -> CommandResult {
    run_doctor(DoctorMode::Cloud, argv, sys).await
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
    run_doctor(DoctorMode::Local(cfg), argv, sys).await
}

#[cfg(test)]
mod tests;
