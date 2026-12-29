use std::time::Duration;

use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::Config;

use crate::args::{has, parse_long};
use crate::cloud::Bearer;
use crate::install_paths::default_url;
use crate::result::CommandResult;
use crate::sys::Sys;

const SERVER_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

pub mod harness;
pub mod storage;

pub fn doctor_usage() -> Vec<String> {
    crate::help::for_topic("doctor")
}

pub fn check_args(argv: &[String]) -> Option<CommandResult> {
    if has(argv, "--help") || has(argv, "-h") {
        return Some(CommandResult::ok(doctor_usage()));
    }
    if let Err(e) = parse_long(argv, &[], &["--fix"]) {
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
    }
}

fn check_harness(deps: &HarnessProbe, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    let failed = harness::check_mcp(
        &deps.home,
        &deps.env,
        &|p| (deps.read_text)(p),
        &|p| (deps.dir_exists)(p),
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

pub async fn run_cloud_doctor(sys: &Sys) -> CommandResult {
    let mut res = run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env));
    let Some(profile) = crate::cloud::load(&sys.home) else {
        return res;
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
    res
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
    let mut res = run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env));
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
    res
}

#[cfg(test)]
mod tests;
