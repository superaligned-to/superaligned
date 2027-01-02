use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use superaligned_engine::core::compat::{Env, env_value};
use superaligned_engine::service::config::{load_config_file, read_config_path};

use crate::args::{has, last_of, parse_long};
use crate::commands::{service, systemd, windows_service};
use crate::http::failure_text;
use crate::result::CommandResult;
use crate::sys::Sys;

pub mod cache;
pub mod install;
pub mod provenance;
pub mod semver;

pub use cache::{
    CACHE_TTL_SECS, UpdateCache, cache_is_fresh, finish_passive_check, notice_for_versions,
    read_cache, should_check_update, start_passive_check, unix_now_secs, update_cache_path,
    write_cache,
};
pub use install::{cleanup_stale_backups, swap_binary};
pub(crate) use provenance::managed_marker;
pub use provenance::{Provenance, detect_provenance};
pub use semver::SemVer;

const RELEASE_REPO_URL: &str = "https://github.com/superaligned-to/superaligned";
pub(crate) const GITHUB_API_LATEST: &str =
    "https://api.github.com/repos/superaligned-to/superaligned/releases/latest";
const USER_AGENT: &str = concat!("superaligned-cli/", env!("CARGO_PKG_VERSION"));
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);

pub fn usage() -> Vec<String> {
    crate::help::for_topic("update")
}

pub fn release_target_for(os: &str, arch: &str) -> Result<&'static str, String> {
    match (os, arch) {
        ("macos", "aarch64") => Ok("darwin-arm64"),
        ("macos", "x86_64") => Ok("darwin-x86_64"),
        ("linux", "x86_64") => Ok("linux-x86_64"),
        ("linux", "aarch64") => Ok("linux-aarch64"),
        ("windows", "x86_64") => Ok("windows-x86_64"),
        ("windows", "aarch64") => Ok("windows-aarch64"),
        _ => Err(format!(
            "self-update is not supported on {os}/{arch}; build from source instead"
        )),
    }
}

#[derive(Debug, Deserialize)]
struct ReleaseManifest {
    version: String,
    tag: Option<String>,
    #[serde(default)]
    assets: BTreeMap<String, ManifestAsset>,
}

#[derive(Debug, Deserialize)]
struct ManifestAsset {
    file: String,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedRelease {
    pub(crate) version: SemVer,
    pub(crate) download_base: String,
    pub(crate) asset_file: String,
    pub(crate) expected_sha256: Option<String>,
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
}

#[must_use]
pub fn parse_checksum(contents: &str, filename: &str) -> Option<String> {
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(raw_name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = raw_name.strip_prefix('*').unwrap_or(raw_name);
        if name == filename && is_valid_sha256(hash) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[must_use]
pub fn release_base_url(env: &Env) -> Option<String> {
    env_value(env, "SUPERALIGNED_RELEASE_BASE_URL").map(|s| s.trim_end_matches('/').to_owned())
}

pub(crate) fn build_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .tls_backend_preconfigured(crate::http::tls_config())
        .user_agent(USER_AGENT)
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())
}

pub(crate) async fn fetch_latest_from(
    client: &reqwest::Client,
    manifest_url: &str,
    download_base_override: Option<&str>,
    github_api_fallback: Option<&str>,
    target: &str,
) -> Result<ResolvedRelease, String> {
    let res = client
        .get(manifest_url)
        .send()
        .await
        .map_err(|e| format!("failed to fetch {manifest_url}: {}", failure_text(&e)))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND
        && let Some(api_url) = github_api_fallback
    {
        return fetch_github_api_latest(client, api_url, target).await;
    }
    if !res.status().is_success() {
        return Err(format!(
            "failed to fetch {manifest_url}: HTTP {}",
            res.status().as_u16()
        ));
    }
    let body = res
        .text()
        .await
        .map_err(|e| format!("failed to read {manifest_url}: {}", failure_text(&e)))?;
    let manifest: ReleaseManifest =
        serde_json::from_str(&body).map_err(|e| format!("invalid latest.json: {e}"))?;
    let version = SemVer::parse(&manifest.version)?;
    let tag = manifest.tag.unwrap_or_else(|| format!("v{version}"));
    let download_base = match download_base_override {
        Some(base) => base.to_owned(),
        None => format!("{RELEASE_REPO_URL}/releases/download/{tag}"),
    };
    let default_file = format!("superaligned-{target}.tar.gz");
    let (asset_file, expected_sha256) = match manifest.assets.get(target) {
        Some(asset) => {
            if !is_safe_filename(&asset.file) {
                return Err(format!(
                    "invalid asset filename in latest.json: {}",
                    asset.file
                ));
            }
            if !is_valid_sha256(&asset.sha256) {
                return Err(format!("invalid sha256 in latest.json for {target}"));
            }
            (asset.file.clone(), Some(asset.sha256.to_ascii_lowercase()))
        }
        None => (default_file, None),
    };
    Ok(ResolvedRelease {
        version,
        download_base,
        asset_file,
        expected_sha256,
    })
}

pub(crate) async fn fetch_latest_release(
    client: &reqwest::Client,
    base_override: Option<&str>,
    github_api_url: &str,
    target: &str,
) -> Result<ResolvedRelease, String> {
    let manifest_url = match base_override {
        Some(base) => format!("{base}/latest.json"),
        None => format!("{RELEASE_REPO_URL}/releases/latest/download/latest.json"),
    };
    let fallback = base_override.is_none().then_some(github_api_url);
    fetch_latest_from(client, &manifest_url, base_override, fallback, target).await
}

async fn fetch_github_api_latest(
    client: &reqwest::Client,
    api_url: &str,
    target: &str,
) -> Result<ResolvedRelease, String> {
    let res = client
        .get(api_url)
        .header("accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("failed to query GitHub releases: {}", failure_text(&e)))?;
    if !res.status().is_success() {
        return Err(format!(
            "failed to query GitHub releases: HTTP {}",
            res.status().as_u16()
        ));
    }
    let body = res.text().await.map_err(|e| {
        format!(
            "failed to read GitHub releases response: {}",
            failure_text(&e)
        )
    })?;
    let release: GithubRelease =
        serde_json::from_str(&body).map_err(|e| format!("invalid GitHub release response: {e}"))?;
    let version = SemVer::parse(&release.tag_name)?;
    Ok(ResolvedRelease {
        version,
        download_base: format!("{RELEASE_REPO_URL}/releases/download/{}", release.tag_name),
        asset_file: format!("superaligned-{target}.tar.gz"),
        expected_sha256: None,
    })
}

async fn fetch_checksum(
    client: &reqwest::Client,
    download_base: &str,
    asset_file: &str,
) -> Result<String, String> {
    let url = format!("{download_base}/checksums.txt");
    let res = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("failed to fetch {url}: {}", failure_text(&e)))?;
    if !res.status().is_success() {
        return Err(format!(
            "failed to fetch {url}: HTTP {}",
            res.status().as_u16()
        ));
    }
    let body = res
        .text()
        .await
        .map_err(|e| format!("failed to read {url}: {}", failure_text(&e)))?;
    parse_checksum(&body, asset_file)
        .ok_or_else(|| format!("checksums.txt has no entry for {asset_file}; refusing to install"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServiceRestart {
    NotLoaded,
    Restarted,
    Failed(String),
}

#[derive(Clone, Copy)]
pub enum ServiceHook {
    Real,
    Stub(fn() -> ServiceRestart),
}

trait ServiceRestartOps {
    fn detect_loaded(&self, sys: &Sys) -> (bool, bool, bool);
    fn installed_config(&self, sys: &Sys) -> Option<String>;
    fn restart_worker_only(
        &self,
        sys: &Sys,
    ) -> impl std::future::Future<Output = Result<(), String>>;
    fn install_cloud_worker(&self, sys: &Sys) -> impl std::future::Future<Output = CommandResult>;
    fn install_local_service(
        &self,
        cfg: &superaligned_engine::service::config::Config,
        config_path: &str,
        sys: &Sys,
    ) -> impl std::future::Future<Output = CommandResult>;
}

struct RealServiceRestartOps {
    exe: String,
}

impl ServiceRestartOps for RealServiceRestartOps {
    fn detect_loaded(&self, sys: &Sys) -> (bool, bool, bool) {
        if cfg!(target_os = "macos") {
            service::detect_loaded(&service::real_ctx(sys))
        } else if cfg!(target_os = "linux") {
            systemd::detect_loaded(&systemd::real_ctx(sys))
        } else if cfg!(target_os = "windows") {
            windows_service::detect_loaded(&windows_service::real_ctx(sys))
        } else {
            (false, false, false)
        }
    }

    fn installed_config(&self, sys: &Sys) -> Option<String> {
        if cfg!(target_os = "macos") {
            service::installed_config(&sys.home)
        } else if cfg!(target_os = "linux") {
            systemd::installed_config(&systemd::real_ctx(sys))
        } else if cfg!(target_os = "windows") {
            windows_service::installed_config(&sys.home)
        } else {
            None
        }
    }

    async fn restart_worker_only(&self, sys: &Sys) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            service::restart_worker_only(&service::real_ctx(sys))
        } else if cfg!(target_os = "linux") {
            systemd::restart_worker_only(&systemd::real_ctx(sys))
        } else if cfg!(target_os = "windows") {
            windows_service::restart_worker_only(&windows_service::real_ctx(sys)).await
        } else {
            Err("background service management is not supported on this platform".to_owned())
        }
    }

    async fn install_cloud_worker(&self, sys: &Sys) -> CommandResult {
        service::run_cloud_worker_service_as(&["install".to_owned()], sys, &self.exe).await
    }

    async fn install_local_service(
        &self,
        cfg: &superaligned_engine::service::config::Config,
        config_path: &str,
        sys: &Sys,
    ) -> CommandResult {
        service::run_service_as(cfg, &["install".to_owned()], config_path, sys, &self.exe).await
    }
}

fn command_result_to_restart(res: CommandResult) -> ServiceRestart {
    if res.exit_code == 0 {
        ServiceRestart::Restarted
    } else {
        let msg = if res.err.is_empty() {
            res.out.join("; ")
        } else {
            res.err.join("; ")
        };
        ServiceRestart::Failed(msg)
    }
}

async fn restart_service_with<R: ServiceRestartOps>(
    explicit_config: Option<&str>,
    sys: &Sys,
    ops: &R,
) -> ServiceRestart {
    let (server_loaded, worker_loaded, needs_migration) = ops.detect_loaded(sys);
    if !server_loaded && !worker_loaded {
        return ServiceRestart::NotLoaded;
    }
    if !server_loaded && explicit_config.is_none() && crate::cloud::active(&sys.home).is_some() {
        return command_result_to_restart(ops.install_cloud_worker(sys).await);
    }
    if !server_loaded && !needs_migration {
        return match ops.restart_worker_only(sys).await {
            Ok(()) => ServiceRestart::Restarted,
            Err(msg) => ServiceRestart::Failed(msg),
        };
    }
    let legacy = superaligned_engine::core::compat::legacy_home_config(&sys.home);
    let installed = ops.installed_config(sys).filter(|p| *p != legacy);
    let config_path = match explicit_config.map(str::to_owned).or(installed) {
        Some(p) => p,
        None => match read_config_path(&[], &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(e) => return ServiceRestart::Failed(e.text().to_owned()),
        },
    };
    let cfg = match load_config_file(&config_path, &sys.env, true) {
        Ok(c) => c,
        Err(e) => return ServiceRestart::Failed(e.text().to_owned()),
    };
    command_result_to_restart(ops.install_local_service(&cfg, &config_path, sys).await)
}

async fn restart_service_if_loaded(
    explicit_config: Option<&str>,
    sys: &Sys,
    hook: ServiceHook,
    exe: &Path,
) -> ServiceRestart {
    if let ServiceHook::Stub(f) = hook {
        return f();
    }
    if !cfg!(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "windows"
    )) {
        return ServiceRestart::NotLoaded;
    }
    let ops = RealServiceRestartOps {
        exe: exe.to_string_lossy().into_owned(),
    };
    restart_service_with(explicit_config, sys, &ops).await
}

pub struct UpdateRuntime {
    pub current_version: String,
    pub exe: PathBuf,
    pub os: String,
    pub arch: String,
    pub github_api_url: String,
    pub windows_rename_dance: bool,
    pub service_hook: ServiceHook,
}

impl UpdateRuntime {
    fn process() -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("superaligned"));
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            exe,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            github_api_url: GITHUB_API_LATEST.to_owned(),
            windows_rename_dance: cfg!(windows),
            service_hook: ServiceHook::Real,
        }
    }
}

#[must_use]
pub fn current_provenance(home: &str) -> Provenance {
    detect_provenance(&UpdateRuntime::process().exe, home).provenance
}

fn refresh_hook_binary(installed_path: &Path, sys: &Sys, exe_suffix: &str) -> Option<String> {
    let staged = installed_path.with_file_name(format!("aclp-hook{exe_suffix}"));
    if !staged.is_file() {
        return None;
    }
    aclp_hooks::install_hook_binary(&staged, &crate::commands::hook::hook_env_from_sys(sys))
        .err()
        .map(|e| format!("warning: could not refresh the aclp-hook binary: {e}"))
}

fn refresh_in_process(sys: &Sys) -> crate::harness::instructions::RefreshReport {
    let mut report = crate::harness::instructions::refresh_installed(&sys.home, &sys.env);
    let hooks = crate::harness::aclp::refresh_installed_hooks(sys);
    report.refreshed.extend(hooks.refreshed);
    report.warnings.extend(hooks.warnings);
    report
}

fn run_refresh_only(sys: &Sys, json_out: bool) -> CommandResult {
    let report = refresh_in_process(sys);
    if json_out {
        let line = serde_json::to_string(&report)
            .unwrap_or_else(|_| "{\"refreshed\":[],\"warnings\":[]}".to_owned());
        return CommandResult::ok(vec![line]);
    }
    let out = report
        .refreshed
        .iter()
        .map(|item| format!("refreshed {item}"))
        .collect();
    CommandResult {
        exit_code: 0,
        out,
        err: report.warnings,
    }
}

fn refresh_with_installed_binary(
    installed_path: &Path,
    sys: &Sys,
) -> crate::harness::instructions::RefreshReport {
    let mut cmd = crate::platform::command(installed_path);
    cmd.args(["update", "--refresh-only", "--json"])
        .current_dir(&sys.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR"] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.envs(&sys.env).env("HOME", &sys.home);
    #[cfg(windows)]
    cmd.env("USERPROFILE", &sys.home);
    let Ok(output) = cmd.output() else {
        return refresh_in_process(sys);
    };
    if !output.status.success() {
        return refresh_in_process(sys);
    }
    let Ok(stdout) = String::from_utf8(output.stdout) else {
        return refresh_in_process(sys);
    };
    serde_json::from_str::<crate::harness::instructions::RefreshReport>(stdout.trim())
        .unwrap_or_else(|_| refresh_in_process(sys))
}

fn format_check_result(
    current: &SemVer,
    latest: &SemVer,
    update_available: bool,
    provenance: Provenance,
    json_out: bool,
) -> CommandResult {
    if json_out {
        let doc = json!({
            "current": current.to_string(),
            "latest": latest.to_string(),
            "update_available": update_available,
            "managed_by": provenance.as_str(),
        });
        return CommandResult::ok(vec![doc.to_string()]);
    }
    let line = if update_available {
        format!(
            "superaligned {current} -> {latest} (update available; {})",
            provenance.update_hint()
        )
    } else {
        format!("superaligned {current} is up to date")
    };
    CommandResult::ok(vec![line])
}

pub async fn run_update(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    run_update_with(argv, explicit_config, sys, &UpdateRuntime::process()).await
}

pub async fn run_update_with(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
    rt: &UpdateRuntime,
) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(usage());
    }
    let parsed = match parse_long(
        argv,
        &["--version"],
        &[
            "--check",
            "--force",
            "--no-restart",
            "--json",
            "--refresh-only",
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(usage());
            return CommandResult::fail(err);
        }
    };
    let json_out = parsed.iter().any(|(k, _)| k == "--json");
    if parsed.iter().any(|(k, _)| k == "--refresh-only") {
        return run_refresh_only(sys, json_out);
    }
    let check_only = parsed.iter().any(|(k, _)| k == "--check");
    let force = parsed.iter().any(|(k, _)| k == "--force");
    let no_restart = parsed.iter().any(|(k, _)| k == "--no-restart");
    let requested_version = match last_of(&parsed, "--version") {
        Some(raw) => match SemVer::parse(raw) {
            Ok(v) => Some(v),
            Err(e) => return CommandResult::fail(vec![e]),
        },
        None => None,
    };
    let current = match SemVer::parse(&rt.current_version) {
        Ok(v) => v,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let prov = detect_provenance(&rt.exe, &sys.home);
    if !check_only
        && !force
        && let Some(msg) = prov.provenance.refusal_message()
    {
        return CommandResult::fail(vec![msg.to_owned()]);
    }
    let target = match release_target_for(&rt.os, &rt.arch) {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let client = match build_http_client(METADATA_TIMEOUT) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let base_override = release_base_url(&sys.env);
    let release = match requested_version.as_ref() {
        Some(ver) => ResolvedRelease {
            version: ver.clone(),
            download_base: match base_override.as_deref() {
                Some(b) => b.to_owned(),
                None => format!("{RELEASE_REPO_URL}/releases/download/v{ver}"),
            },
            asset_file: format!("superaligned-{target}.tar.gz"),
            expected_sha256: None,
        },
        None => match fetch_latest_release(
            &client,
            base_override.as_deref(),
            &rt.github_api_url,
            target,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    let update_available = release.version > current;
    if check_only {
        if requested_version.is_some()
            && let Err(e) =
                fetch_checksum(&client, &release.download_base, &release.asset_file).await
        {
            return CommandResult::fail(vec![e]);
        }
        return format_check_result(
            &current,
            &release.version,
            update_available,
            prov.provenance,
            json_out,
        );
    }
    if requested_version.is_none() && !force && !update_available {
        if json_out {
            let doc = json!({
                "current": current.to_string(),
                "latest": release.version.to_string(),
                "update_available": false,
                "updated": false,
                "managed_by": prov.provenance.as_str(),
                "service_restarted": false,
            });
            return CommandResult::ok(vec![doc.to_string()]);
        }
        return CommandResult::ok(vec![format!(
            "superaligned {current} is already up to date"
        )]);
    }
    let expected_sha = match release.expected_sha256.clone() {
        Some(s) => s,
        None => match fetch_checksum(&client, &release.download_base, &release.asset_file).await {
            Ok(s) => s,
            Err(e) => return CommandResult::fail(vec![e]),
        },
    };
    let exe_suffix = if rt.os == "windows" { ".exe" } else { "" };
    let installed_path = match install::extract_verify_and_install(
        &client,
        &release,
        &expected_sha,
        &prov.install_target,
        exe_suffix,
        rt.windows_rename_dance,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let hook_warning = refresh_hook_binary(&installed_path, sys, exe_suffix);
    let refresh_report = refresh_with_installed_binary(&installed_path, sys);
    let refreshed = refresh_report.refreshed;
    if prov.provenance == Provenance::Desktop
        && let Some(marker) = prov.marker_path.as_deref()
    {
        let _ = fs::remove_file(marker);
    }
    write_cache(
        &sys.home,
        &UpdateCache {
            checked_at: unix_now_secs(),
            latest: release.version.to_string(),
        },
    );
    let restart = if no_restart {
        ServiceRestart::NotLoaded
    } else {
        restart_service_if_loaded(explicit_config, sys, rt.service_hook, &installed_path).await
    };
    let service_restarted = matches!(restart, ServiceRestart::Restarted);
    let mut warnings: Vec<String> = hook_warning.into_iter().collect();
    warnings.extend(refresh_report.warnings);
    if let ServiceRestart::Failed(msg) = restart {
        warnings.push(format!(
            "warning: could not restart background service: {msg}"
        ));
    }
    if json_out {
        let mut obj = Map::new();
        obj.insert("current".to_owned(), json!(current.to_string()));
        obj.insert("latest".to_owned(), json!(release.version.to_string()));
        obj.insert("update_available".to_owned(), json!(update_available));
        obj.insert("updated".to_owned(), json!(true));
        obj.insert("managed_by".to_owned(), json!(prov.provenance.as_str()));
        obj.insert(
            "install_path".to_owned(),
            json!(installed_path.to_string_lossy().into_owned()),
        );
        obj.insert("service_restarted".to_owned(), json!(service_restarted));
        obj.insert("refreshed".to_owned(), json!(refreshed));
        if !warnings.is_empty() {
            obj.insert("warning".to_owned(), json!(warnings.join("; ")));
        }
        return CommandResult::ok(vec![Value::Object(obj).to_string()]);
    }
    let mut out = vec![format!(
        "updated superaligned {current} -> {} ({})",
        release.version,
        installed_path.display()
    )];
    for item in &refreshed {
        out.push(format!("refreshed {item}"));
    }
    if service_restarted {
        out.push("restarted background service".to_owned());
    }
    CommandResult {
        exit_code: 0,
        out,
        err: warnings,
    }
}

#[cfg(test)]
mod tests;
