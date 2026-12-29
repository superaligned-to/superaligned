use std::io::{self, IsTerminal, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rprompts::{
    LiveTerminal, LogOptions, OptionItem, PromptError, Style, TerminalIo, confirm, log,
    multiselect, password, select, text,
};
#[cfg(unix)]
use rprompts::{cancel, intro, outro, spinner};
use serde_json::{Value, json};
use superaligned_engine::core::compat::{Env, env_value};
#[cfg(unix)]
use superaligned_engine::service::config::load_config_file;

use crate::cloud;
#[cfg(unix)]
use crate::cloud::Bearer;
#[cfg(unix)]
use crate::commands::cloud_wizard::{self, Place, prompt_after_failed_sign_in, prompt_place};
use crate::commands::embeddings::EmbeddingsChoice;
use crate::commands::init::{
    self, ANTHROPIC_BASE_URL, ANTHROPIC_DEFAULT_MODEL, CloudSetup, GEMINI_API_BASE_URL,
    GEMINI_API_DEFAULT_MODEL, LM_STUDIO_BASE_URL, LM_STUDIO_DEFAULT_MODEL, OLLAMA_BASE_URL,
    OLLAMA_DEFAULT_MODEL, OPENAI_BASE_URL, OPENAI_DEFAULT_MODEL, OPENROUTER_BASE_URL,
    OPENROUTER_DEFAULT_MODEL, WorkerProviderChoice,
};
#[cfg(unix)]
use crate::commands::use_mode::point_to_local;
use crate::commands::worker::{WorkerHealth, probe_worker_healthz_timeout};
#[cfg(unix)]
use crate::commands::{install, service};
#[cfg(unix)]
use crate::daemon::{server_log_path, worker_log_path};
#[cfg(unix)]
use crate::harness::aclp::{
    aclp_endpoint, read_worker_aclp_listen_address, read_worker_aclp_port, read_worker_aclp_token,
};
use crate::harness::detect::HarnessStatus;
#[cfg(unix)]
use crate::harness::detect::{display_name, status_all};
#[cfg(unix)]
use crate::install_paths::default_url;
use crate::platform;
#[cfg(unix)]
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

const PROBE_CMD_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_HTTP_TIMEOUT: Duration = Duration::from_secs(1);
const VERIFY_HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const EMBED_MODEL_MARKERS: &[&str] = &[
    "embed", "nomic", "bge", "mxbai", "minilm", "e5-", "gte-", "rerank",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockerStatus {
    Available,
    NotRunning,
    #[default]
    NotInstalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliAuthState {
    SignedIn,
    LoginRequired,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliHarnessProbe {
    pub id: &'static str,
    pub found: bool,
    pub auth: CliAuthState,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderProbes {
    pub docker: DockerStatus,
    pub cli_harnesses: Vec<CliHarnessProbe>,
    pub ollama_running: bool,
    pub ollama_models: Vec<String>,
    pub lm_studio_running: bool,
    pub lm_studio_models: Vec<String>,
    pub anthropic_api_key: Option<String>,
    pub openai_api_key: Option<String>,
    pub gemini_api_key: Option<String>,
    pub openrouter_api_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageChoice {
    Keep,
    LocalPg,
    Docker,
    ExistingUrl(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WizardPlan {
    pub storage: StorageChoice,
    pub install_service: bool,
    pub worker_provider: WorkerProviderChoice,
    pub embeddings: EmbeddingsChoice,
    pub harnesses: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveVerification {
    pub server_ok: bool,
    pub mcp_ok: bool,
    pub worker_ok: bool,
    pub worker_provider: Option<String>,
    pub worker_model: Option<String>,
}

pub fn is_interactive(env: &Env) -> bool {
    if !io::stdout().is_terminal() {
        return false;
    }
    if env
        .get("CI")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return false;
    }
    if env
        .get("SUPERALIGNED_NO_PROMPT")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return false;
    }
    #[cfg(unix)]
    {
        if io::stdin().is_terminal() {
            std::fs::File::open("/dev/fd/0")
                .or_else(|_| std::fs::File::open("/dev/tty"))
                .is_ok()
        } else {
            std::fs::File::open("/dev/tty").is_ok()
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(crate) fn confirmed(question: &str) -> bool {
    LiveTerminal::enter()
        .and_then(|mut io| {
            confirm(question)
                .initial_value(false)
                .interact_with(&mut io)
        })
        .unwrap_or(false)
}

fn validate_pg_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        url::Url::parse(trimmed)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with postgres:// or postgresql://".to_owned())
    }
}

fn validate_http_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        url::Url::parse(trimmed)
            .map(|_| ())
            .map_err(|e| format!("invalid URL: {e}"))
    } else {
        Err("must start with http:// or https://".to_owned())
    }
}

fn validate_non_empty(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        Err("value cannot be empty".to_owned())
    } else {
        Ok(())
    }
}

fn non_empty_owned(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn env_key(env: &Env, name: &str) -> Option<String> {
    env_value(env, name).and_then(|v| non_empty_owned(&v))
}

fn paint_red(text: &str, color: bool) -> String {
    rprompts::ansi::paint(&[Style::Red], text, color)
}

fn is_chat_model(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    !lower.is_empty() && !EMBED_MODEL_MARKERS.iter().any(|m| lower.contains(m))
}

fn run_cmd_timeout(mut cmd: Command, wait: Duration) -> Option<(Option<i32>, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let started = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code(),
            Err(_) => return None,
            Ok(None) if started.elapsed() >= wait => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
        }
    };
    Some((code, reader.join().ok()?))
}

#[must_use]
pub fn probe_docker(home: &str, env: &Env) -> DockerStatus {
    let search_path = platform::cli_search_path(home, env);
    probe_docker_in(home, env, &search_path)
}

fn probe_docker_in(home: &str, env: &Env, search_path: &str) -> DockerStatus {
    let Some(bin) = platform::find_bin("docker", search_path) else {
        return DockerStatus::NotInstalled;
    };
    let run_info = |docker_host: Option<&str>| -> bool {
        let mut cmd = platform::command(&bin);
        cmd.arg("info");
        if let Some(host) = docker_host {
            cmd.env("DOCKER_HOST", host);
        } else if let Some(host) = env_key(env, "DOCKER_HOST") {
            cmd.env("DOCKER_HOST", host);
        }
        run_cmd_timeout(cmd, PROBE_CMD_TIMEOUT).is_some_and(|(code, _)| code == Some(0))
    };
    if run_info(None) {
        return DockerStatus::Available;
    }
    if env_key(env, "DOCKER_HOST").is_none() {
        let colima_sock = Path::new(home)
            .join(".colima")
            .join("default")
            .join("docker.sock");
        if colima_sock.exists() {
            let host = format!("unix://{}", colima_sock.display());
            if run_info(Some(&host)) {
                return DockerStatus::Available;
            }
        }
    }
    DockerStatus::NotRunning
}

fn codex_auth_file_signed_in(home: &str, env: &Env) -> bool {
    let codex_home = env_key(env, "CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(home).join(".codex"));
    let Ok(raw) = std::fs::read_to_string(codex_home.join("auth.json")) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    doc.pointer("/tokens/access_token")
        .or_else(|| doc.pointer("/tokens/refresh_token"))
        .or_else(|| doc.get("OPENAI_API_KEY"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn probe_codex_auth(bin: &Path, home: &str, env: &Env) -> CliAuthState {
    let mut cmd = platform::command(bin);
    cmd.args(["login", "status"]);
    if !home.is_empty() {
        cmd.env("HOME", home);
    }
    if let Some(ch) = env_key(env, "CODEX_HOME") {
        cmd.env("CODEX_HOME", ch);
    }
    match run_cmd_timeout(cmd, PROBE_CMD_TIMEOUT) {
        Some((Some(0), _)) => CliAuthState::SignedIn,
        Some((Some(_), _)) => {
            if codex_auth_file_signed_in(home, env) {
                CliAuthState::SignedIn
            } else {
                CliAuthState::LoginRequired
            }
        }
        _ => {
            if codex_auth_file_signed_in(home, env) {
                CliAuthState::SignedIn
            } else {
                CliAuthState::LoginRequired
            }
        }
    }
}

fn probe_claude_auth(bin: &Path, home: &str, env: &Env) -> CliAuthState {
    let mut cmd = platform::command(bin);
    cmd.args(["auth", "status"]);
    if !home.is_empty() {
        cmd.env("HOME", home);
    }
    if let Some(cc) = env_key(env, "CLAUDE_CONFIG_DIR") {
        cmd.env("CLAUDE_CONFIG_DIR", cc);
    }
    match run_cmd_timeout(cmd, PROBE_CMD_TIMEOUT) {
        Some((code, out)) => {
            if let Ok(doc) = serde_json::from_str::<Value>(out.trim())
                && let Some(logged_in) = doc.get("loggedIn").and_then(Value::as_bool)
            {
                return if logged_in {
                    CliAuthState::SignedIn
                } else {
                    CliAuthState::LoginRequired
                };
            }
            if code == Some(0) {
                CliAuthState::SignedIn
            } else {
                CliAuthState::LoginRequired
            }
        }
        None => CliAuthState::Unknown,
    }
}

pub async fn probe_ollama_at(url: &str) -> (bool, Vec<String>) {
    let Ok(http) = crate::http::client() else {
        return (false, Vec::new());
    };
    let Ok(res) = http.get(url).timeout(PROBE_HTTP_TIMEOUT).send().await else {
        return (false, Vec::new());
    };
    if !res.status().is_success() {
        return (false, Vec::new());
    }
    let Ok(doc) = res.json::<Value>().await else {
        return (true, Vec::new());
    };
    let models = doc
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("name").and_then(Value::as_str))
        .filter(|name| is_chat_model(name))
        .map(str::to_owned)
        .collect();
    (true, models)
}

pub async fn probe_lm_studio_at(url: &str) -> (bool, Vec<String>) {
    let Ok(http) = crate::http::client() else {
        return (false, Vec::new());
    };
    let Ok(res) = http.get(url).timeout(PROBE_HTTP_TIMEOUT).send().await else {
        return (false, Vec::new());
    };
    if !res.status().is_success() {
        return (false, Vec::new());
    }
    let Ok(doc) = res.json::<Value>().await else {
        return (true, Vec::new());
    };
    let models = doc
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .filter(|name| is_chat_model(name))
        .map(str::to_owned)
        .collect();
    (true, models)
}

pub async fn probe_providers_live(home: &str, env: &Env) -> ProviderProbes {
    let search_path = platform::cli_search_path(home, env);
    let found_bins: Vec<(&'static str, Option<PathBuf>)> = init::WORKER_HARNESS_PROVIDERS
        .into_iter()
        .map(|(id, bin)| (id, platform::find_bin(bin, &search_path)))
        .collect();

    let codex_bin = found_bins
        .iter()
        .find(|(id, _)| *id == "codex")
        .and_then(|(_, b)| b.clone());
    let claude_bin = found_bins
        .iter()
        .find(|(id, _)| *id == "claude-code")
        .and_then(|(_, b)| b.clone());

    let home_docker = home.to_owned();
    let env_docker = env.clone();
    let docker_task = tokio::task::spawn_blocking(move || probe_docker(&home_docker, &env_docker));

    let home_codex = home.to_owned();
    let env_codex = env.clone();
    let codex_task = tokio::task::spawn_blocking(move || {
        codex_bin.as_deref().map_or(CliAuthState::Unknown, |b| {
            probe_codex_auth(b, &home_codex, &env_codex)
        })
    });

    let home_claude = home.to_owned();
    let env_claude = env.clone();
    let claude_task = tokio::task::spawn_blocking(move || {
        claude_bin.as_deref().map_or(CliAuthState::Unknown, |b| {
            probe_claude_auth(b, &home_claude, &env_claude)
        })
    });

    let ollama_fut = probe_ollama_at("http://127.0.0.1:11434/api/tags");
    let lm_studio_fut = probe_lm_studio_at("http://127.0.0.1:1234/v1/models");

    let (
        docker_res,
        codex_res,
        claude_res,
        (ollama_running, ollama_models),
        (lm_studio_running, lm_studio_models),
    ) = tokio::join!(
        docker_task,
        codex_task,
        claude_task,
        ollama_fut,
        lm_studio_fut
    );

    let docker = docker_res.unwrap_or(DockerStatus::NotInstalled);
    let codex_auth = codex_res.unwrap_or(CliAuthState::Unknown);
    let claude_auth = claude_res.unwrap_or(CliAuthState::Unknown);

    let mut cli_harnesses: Vec<CliHarnessProbe> = found_bins
        .into_iter()
        .map(|(id, bin)| {
            let found = bin.is_some();
            let auth = if !found {
                CliAuthState::Unknown
            } else if id == "codex" {
                codex_auth
            } else if id == "claude-code" {
                claude_auth
            } else {
                CliAuthState::Unknown
            };
            CliHarnessProbe { id, found, auth }
        })
        .collect();
    cli_harnesses.sort_by_key(|c| !c.found);

    ProviderProbes {
        docker,
        cli_harnesses,
        ollama_running,
        ollama_models,
        lm_studio_running,
        lm_studio_models,
        anthropic_api_key: env_key(env, "ANTHROPIC_API_KEY"),
        openai_api_key: env_key(env, "OPENAI_API_KEY"),
        gemini_api_key: env_key(env, "GEMINI_API_KEY"),
        openrouter_api_key: env_key(env, "OPENROUTER_API_KEY"),
    }
}

#[cfg(unix)]
pub(crate) fn detect_harnesses(sys: &Sys) -> Vec<HarnessStatus> {
    let path = platform::cli_search_path(&sys.home, &sys.env);
    let apps = platform::app_dirs(&sys.home);
    let mut list = status_all(&sys.home, &sys.env, &apps, &path);
    list.sort_by_key(|h| (!h.found, !h.registered));
    list
}

#[must_use]
pub fn detect_worker_cli_harnesses_in(home: &str, env: &Env) -> Vec<(&'static str, bool)> {
    let path = platform::cli_search_path(home, env);
    let mut entries: Vec<(&'static str, bool)> = init::WORKER_HARNESS_PROVIDERS
        .into_iter()
        .map(|(id, bin)| (id, platform::find_bin(bin, &path).is_some()))
        .collect();
    entries.sort_by_key(|(_, found)| !*found);
    entries
}

#[cfg(any(target_os = "linux", test))]
fn systemd_available(env: &Env) -> bool {
    if std::path::Path::new("/run/systemd/system").is_dir() {
        return true;
    }
    let path = env_value(env, "PATH").unwrap_or_default();
    platform::find_bin("systemctl", &path).is_some()
}

fn login_command(cli: &str) -> Option<&'static str> {
    match cli {
        "claude-code" => Some("claude auth login"),
        "codex" => Some("codex login"),
        _ => None,
    }
}

fn signed_out_text(cli: &str, cmd: &str) -> String {
    format!("{cli} is signed out, so it cannot learn yet; run `{cmd}`")
}

#[must_use]
pub fn login_needed(cli: &str, sys: &Sys) -> Option<&'static str> {
    let (id, name) = init::parse_worker_harness_provider(cli)?;
    let cmd = login_command(id)?;
    let bin = platform::find_bin(name, &platform::cli_search_path(&sys.home, &sys.env))?;
    let auth = if id == "codex" {
        probe_codex_auth(&bin, &sys.home, &sys.env)
    } else {
        probe_claude_auth(&bin, &sys.home, &sys.env)
    };
    (auth == CliAuthState::LoginRequired).then_some(cmd)
}

#[must_use]
pub fn signed_out_hint(cli: &str, sys: &Sys) -> Option<String> {
    login_needed(cli, sys).map(|cmd| signed_out_text(cli, cmd))
}

fn cli_entries_for(probes: &ProviderProbes) -> Vec<CliHarnessProbe> {
    if probes.cli_harnesses.is_empty() {
        return init::WORKER_HARNESS_PROVIDERS
            .into_iter()
            .map(|(id, _)| CliHarnessProbe {
                id,
                found: false,
                auth: CliAuthState::Unknown,
            })
            .collect();
    }
    let mut list = probes.cli_harnesses.clone();
    list.sort_by_key(|c| !c.found);
    list
}

fn local_models_hint(probes: &ProviderProbes, color: bool) -> String {
    match (
        probes.ollama_running,
        probes.ollama_models.first(),
        probes.lm_studio_running,
        probes.lm_studio_models.first(),
    ) {
        (true, Some(om), true, Some(lm)) => format!("ollama · {om}, lm-studio · {lm}"),
        (true, Some(om), _, _) => format!("ollama · {om}"),
        (_, _, true, Some(lm)) => format!("lm-studio · {lm}"),
        (true, None, _, _) => "ollama running · no chat models".to_owned(),
        (_, _, true, None) => "lm-studio running · no models".to_owned(),
        (false, _, false, _) => paint_red("not running", color),
    }
}

fn env_hint(key: &Option<String>, env_name: &str) -> String {
    if key.is_some() {
        format!("{env_name} detected")
    } else {
        env_name.to_owned()
    }
}

fn prompt_model_with_presets<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    title: &str,
    presets: &[(&str, &str)],
    custom_placeholder: &str,
) -> Result<String, PromptError> {
    let mut prompt = select(title);
    for (idx, (model, hint)) in presets.iter().enumerate() {
        let mut item = OptionItem::new(idx, *model);
        if !hint.is_empty() {
            item = item.hint(*hint);
        }
        prompt = prompt.option(item);
    }
    let custom_idx = presets.len();
    prompt = prompt.option(OptionItem::new(custom_idx, "Custom"));
    let picked = prompt.interact_with(io)?;
    if picked < presets.len() {
        return Ok(presets[picked].0.to_owned());
    }
    let entered = text(title)
        .placeholder(custom_placeholder)
        .validate(validate_non_empty)
        .interact_with(io)?;
    Ok(entered.trim().to_owned())
}

fn prompt_optional_api_key<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    label: &str,
    env_name: &str,
    detected: Option<&str>,
) -> Result<Option<String>, PromptError> {
    let msg = if detected.is_some() {
        format!("{label} (Enter uses {env_name})")
    } else {
        format!("{label} (Enter to skip)")
    };
    let entered = password(msg).interact_with(io)?;
    Ok(non_empty_owned(&entered).or_else(|| detected.map(str::to_owned)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudOffer {
    pub server_url: String,
    pub provider: Option<String>,
}

pub(crate) const CLOUD_LEARNING: &str = "Superaligned Cloud: session text is sent to Superaligned to learn from it. Secrets that Superaligned recognizes are removed on this computer first. The AI provider connected in your account is used.";

#[cfg(unix)]
pub(crate) async fn cloud_offer(url: &str, sys: &Sys) -> Option<CloudOffer> {
    let token = Bearer::for_url(&sys.home, url);
    let state = cloud::learning(url, &token).await.ok().flatten()?;
    Some(CloudOffer {
        server_url: url.to_owned(),
        provider: state.provider,
    })
}

#[cfg(unix)]
pub(crate) async fn choose_worker_provider(
    sys: &Sys,
) -> Result<WorkerProviderChoice, CommandResult> {
    let offer = match cloud::active(&sys.home) {
        Some(profile) => cloud_offer(&profile.url, sys).await,
        None => None,
    };
    let probes = probe_providers_live(&sys.home, &sys.env).await;
    LiveTerminal::enter()
        .and_then(|mut io| prompt_worker_provider(&mut io, &probes, offer.as_ref()))
        .map_err(prompt_failure)
}

#[cfg(unix)]
fn prompt_failure(err: PromptError) -> CommandResult {
    match err {
        PromptError::Cancelled => CommandResult {
            exit_code: 130,
            out: Vec::new(),
            err: vec!["config learning cancelled".to_owned()],
        },
        PromptError::Io(e) => CommandResult::fail(vec![e.to_string()]),
    }
}

#[cfg(unix)]
pub(crate) fn ask<T>(
    question: impl FnOnce(&mut LiveTerminal) -> Result<T, PromptError>,
) -> Result<T, CommandResult> {
    LiveTerminal::enter()
        .and_then(|mut io| question(&mut io))
        .map_err(|e| match e {
            PromptError::Cancelled => {
                let _ = cancel("Setup canceled.");
                silent_exit(130)
            }
            PromptError::Io(e) => {
                let _ = log::error(e.to_string());
                let _ = cancel("Setup failed.");
                silent_exit(1)
            }
        })
}

#[cfg(not(unix))]
pub(crate) async fn choose_worker_provider(
    _sys: &Sys,
) -> Result<WorkerProviderChoice, CommandResult> {
    Err(CommandResult::fail(vec![
        "config learning asks questions only on macOS and Linux; pass --provider".to_owned(),
    ]))
}

fn default_worker_provider_choice(probes: &ProviderProbes, any_cli_found: bool) -> u8 {
    if any_cli_found {
        0
    } else if probes.ollama_running || probes.lm_studio_running {
        5
    } else if probes.anthropic_api_key.is_some() {
        2
    } else if probes.openai_api_key.is_some() {
        3
    } else if probes.gemini_api_key.is_some() {
        4
    } else if probes.openrouter_api_key.is_some() {
        6
    } else {
        8
    }
}

pub fn prompt_worker_provider<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    probes: &ProviderProbes,
    cloud: Option<&CloudOffer>,
) -> Result<WorkerProviderChoice, PromptError> {
    let entries = cli_entries_for(probes);
    let any_cli_found = entries.iter().any(|c| c.found);
    let connected = cloud.and_then(|c| c.provider.as_deref());
    let default_choice = if connected.is_some() {
        1
    } else {
        default_worker_provider_choice(probes, any_cli_found)
    };
    let color = io.color();
    let detected_names: Vec<&str> = entries.iter().filter(|c| c.found).map(|c| c.id).collect();
    let cli_label = if any_cli_found && connected.is_none() {
        "Local agent CLI (recommended)"
    } else {
        "Local agent CLI"
    };
    let cli_hint = if detected_names.is_empty() {
        paint_red("none installed", color)
    } else {
        detected_names.join(", ")
    };

    let mut first = vec![OptionItem::new(0u8, cli_label).hint(cli_hint)];
    if let Some(offer) = cloud {
        log::info_to(io, CLOUD_LEARNING, &LogOptions::new())?;
        let hint = connected.map_or_else(
            || {
                let settings = cloud::learning_settings_url(&offer.server_url);
                format!("connect an AI provider first at {settings}")
            },
            |p| format!("{p} is connected"),
        );
        let item = OptionItem::new(1u8, "Superaligned Cloud").hint(hint);
        first.insert(usize::from(connected.is_none()), item);
    }

    let choice = select("Memory extraction")
        .initial_value(default_choice)
        .options(first)
        .option(
            OptionItem::new(2u8, "Claude (Anthropic API)")
                .hint(env_hint(&probes.anthropic_api_key, "ANTHROPIC_API_KEY")),
        )
        .option(
            OptionItem::new(3u8, "OpenAI API")
                .hint(env_hint(&probes.openai_api_key, "OPENAI_API_KEY")),
        )
        .option(
            OptionItem::new(4u8, "Gemini API")
                .hint(env_hint(&probes.gemini_api_key, "GEMINI_API_KEY")),
        )
        .option(
            OptionItem::new(5u8, "Ollama / LM Studio (local)")
                .hint(local_models_hint(probes, color)),
        )
        .option(
            OptionItem::new(6u8, "OpenRouter")
                .hint(env_hint(&probes.openrouter_api_key, "OPENROUTER_API_KEY")),
        )
        .option(OptionItem::new(7u8, "Custom OpenAI-compatible").hint("/v1/chat/completions"))
        .option(OptionItem::new(8u8, "Off").hint("raw capture only"))
        .interact_with(io)?;

    match choice {
        0 => {
            let mut sub = select("Local agent CLI");
            for c in &entries {
                let hint = match (c.found, c.auth) {
                    (true, CliAuthState::SignedIn) => "detected · signed in",
                    (true, CliAuthState::LoginRequired) => "detected · signed out",
                    (true, CliAuthState::Unknown) => "detected",
                    (false, _) => "not installed",
                };
                sub = sub.option(OptionItem::new(c.id, c.id).hint(hint));
            }
            let picked = sub.interact_with(io)?;
            if let Some(cmd) = entries
                .iter()
                .find(|c| c.id == picked && c.auth == CliAuthState::LoginRequired)
                .and_then(|c| login_command(c.id))
            {
                log::warn_to(io, signed_out_text(picked, cmd), &LogOptions::new())?;
            }
            Ok(WorkerProviderChoice::Harness(picked.to_owned()))
        }
        1 => Ok(WorkerProviderChoice::Cloud),
        2 => {
            let model = prompt_model_with_presets(
                io,
                "Claude model",
                &[
                    ("claude-haiku-4-5", "fast · recommended"),
                    ("claude-sonnet-4-6", "higher quality"),
                ],
                ANTHROPIC_DEFAULT_MODEL,
            )?;
            let api_key = prompt_optional_api_key(
                io,
                "Anthropic API key",
                "ANTHROPIC_API_KEY",
                probes.anthropic_api_key.as_deref(),
            )?;
            Ok(WorkerProviderChoice::Anthropic {
                base_url: ANTHROPIC_BASE_URL.to_owned(),
                model,
                api_key,
            })
        }
        3 => {
            let model = prompt_model_with_presets(
                io,
                "OpenAI model",
                &[("gpt-5.4-mini", "recommended"), ("gpt-4.1-mini", "")],
                OPENAI_DEFAULT_MODEL,
            )?;
            let api_key = prompt_optional_api_key(
                io,
                "OpenAI API key",
                "OPENAI_API_KEY",
                probes.openai_api_key.as_deref(),
            )?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: OPENAI_BASE_URL.to_owned(),
                model,
                api_key,
            })
        }
        4 => {
            let model = prompt_model_with_presets(
                io,
                "Gemini model",
                &[
                    ("gemini-2.5-flash", "fast · recommended"),
                    ("gemini-2.5-pro", ""),
                ],
                GEMINI_API_DEFAULT_MODEL,
            )?;
            let api_key = prompt_optional_api_key(
                io,
                "Gemini API key",
                "GEMINI_API_KEY",
                probes.gemini_api_key.as_deref(),
            )?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: GEMINI_API_BASE_URL.to_owned(),
                model,
                api_key,
            })
        }
        5 => {
            let mut discovered: Vec<(&'static str, String, String)> = Vec::new();
            for m in &probes.ollama_models {
                discovered.push((OLLAMA_BASE_URL, format!("ollama · {m}"), m.clone()));
            }
            for m in &probes.lm_studio_models {
                discovered.push((LM_STUDIO_BASE_URL, format!("lm-studio · {m}"), m.clone()));
            }
            if !discovered.is_empty() {
                let mut m_sel = select("Local model");
                for (idx, (_, label, _)) in discovered.iter().enumerate() {
                    m_sel = m_sel.option(OptionItem::new(idx, label.clone()));
                }
                let custom_idx = discovered.len();
                m_sel = m_sel.option(OptionItem::new(custom_idx, "Custom"));
                let picked = m_sel.interact_with(io)?;
                if picked < discovered.len() {
                    let (base_url, _, model) = &discovered[picked];
                    return Ok(WorkerProviderChoice::OpenAi {
                        base_url: (*base_url).to_owned(),
                        model: model.clone(),
                        api_key: None,
                    });
                }
            }
            let server = select("Local server")
                .option(OptionItem::new(0u8, "Ollama").hint(OLLAMA_BASE_URL))
                .option(OptionItem::new(1u8, "LM Studio").hint(LM_STUDIO_BASE_URL))
                .interact_with(io)?;
            let (base_url, default_model) = if server == 0 {
                (OLLAMA_BASE_URL, OLLAMA_DEFAULT_MODEL)
            } else {
                (LM_STUDIO_BASE_URL, LM_STUDIO_DEFAULT_MODEL)
            };
            let model = text("Model name")
                .placeholder(default_model)
                .default_value(default_model)
                .validate(validate_non_empty)
                .interact_with(io)?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: base_url.to_owned(),
                model: model.trim().to_owned(),
                api_key: None,
            })
        }
        6 => {
            let model = text("OpenRouter model")
                .placeholder(OPENROUTER_DEFAULT_MODEL)
                .default_value(OPENROUTER_DEFAULT_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            let api_key = prompt_optional_api_key(
                io,
                "OpenRouter API key",
                "OPENROUTER_API_KEY",
                probes.openrouter_api_key.as_deref(),
            )?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: OPENROUTER_BASE_URL.to_owned(),
                model: model.trim().to_owned(),
                api_key,
            })
        }
        7 => {
            let base_url = text("Base URL")
                .placeholder("https://api.example.com/v1")
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Model name")
                .placeholder(OPENAI_DEFAULT_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            let entered = password("API key (Enter to skip)").interact_with(io)?;
            Ok(WorkerProviderChoice::OpenAi {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                api_key: non_empty_owned(&entered),
            })
        }
        _ => Ok(WorkerProviderChoice::Passthrough),
    }
}

pub(crate) fn prompt_install_service_for<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    what: &str,
    os: &str,
    env: &Env,
) -> Result<bool, PromptError> {
    if os == "windows" {
        confirm(format!("{what} (Task Scheduler)"))
            .initial_value(true)
            .interact_with(io)
    } else if os == "macos" {
        confirm(format!("{what} (launchd)"))
            .initial_value(true)
            .interact_with(io)
    } else {
        #[cfg(target_os = "linux")]
        let default_yes = systemd_available(env);
        #[cfg(not(target_os = "linux"))]
        let default_yes = {
            let _ = env;
            false
        };
        confirm(format!("{what} (systemd)"))
            .initial_value(default_yes)
            .interact_with(io)
    }
}

pub fn prompt_plan<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    target: &str,
    config_exists: bool,
    harnesses: &[HarnessStatus],
    env: &Env,
    probes: &ProviderProbes,
) -> Result<WizardPlan, PromptError> {
    let reconfigure = if config_exists {
        log::warn_to(
            io,
            format!("Found existing config at {target}"),
            &LogOptions::new(),
        )?;
        select("Existing config")
            .option(OptionItem::new(false, "Keep existing config").hint("skip storage"))
            .option(OptionItem::new(true, "Reconfigure storage").hint("overwrite config"))
            .interact_with(io)?
    } else {
        true
    };

    let storage = if !reconfigure {
        StorageChoice::Keep
    } else {
        loop {
            let color = io.color();
            let docker_hint = match probes.docker {
                DockerStatus::Available => "running · 127.0.0.1:54329".to_owned(),
                DockerStatus::NotRunning => paint_red("docker not running", color),
                DockerStatus::NotInstalled => paint_red("not installed", color),
            };
            let choice = select("Database")
                .option(OptionItem::new(0u8, "Built in (recommended)").hint("~/.superaligned"))
                .option(OptionItem::new(1u8, "Docker").hint(docker_hint))
                .option(OptionItem::new(2u8, "My own database").hint("postgres://..."))
                .interact_with(io)?;
            match choice {
                0 => break StorageChoice::LocalPg,
                1 => {
                    if probes.docker != DockerStatus::Available {
                        let msg = if probes.docker == DockerStatus::NotRunning {
                            "Docker is not running. Start Docker Desktop or Colima first, or choose another option."
                        } else {
                            "Docker is not installed. Install Docker first, or choose another option."
                        };
                        log::warn_to(io, msg, &LogOptions::new())?;
                        let proceed = confirm("Continue with Docker anyway?")
                            .initial_value(false)
                            .interact_with(io)?;
                        if !proceed {
                            continue;
                        }
                    }
                    break StorageChoice::Docker;
                }
                _ => {
                    let url = text("PostgreSQL URL")
                        .placeholder("postgres://127.0.0.1:5432/superaligned")
                        .validate(validate_pg_url)
                        .interact_with(io)?;
                    break StorageChoice::ExistingUrl(url.trim().to_owned());
                }
            }
        }
    };

    let install_service =
        prompt_install_service_for(io, "Background service", std::env::consts::OS, env)?;

    let worker_provider = prompt_worker_provider(io, probes, None)?;

    let mut initial_harnesses = Vec::new();
    let mut agent_options = Vec::with_capacity(harnesses.len());
    for h in harnesses {
        let hint = match (h.found, h.registered, h.mcp, h.has_hook) {
            (true, true, _, _) => "detected · connected",
            (false, true, _, _) => "connected",
            (true, false, true, true) => "detected · MCP + hooks",
            (true, false, false, true) => "detected · hooks",
            (true, false, true, false) => "detected · MCP",
            (true, false, false, false) => "detected",
            (false, false, _, _) => "not installed",
        };
        if h.found || h.registered {
            initial_harnesses.push(h.id);
        }
        agent_options.push(OptionItem::new(h.id, h.name).hint(hint));
    }
    let chosen_harnesses = multiselect("Connect agents")
        .options(agent_options)
        .initial_values(initial_harnesses)
        .required(false)
        .interact_with(io)?;

    Ok(WizardPlan {
        storage,
        install_service,
        worker_provider,
        embeddings: EmbeddingsChoice::Off,
        harnesses: chosen_harnesses,
    })
}

pub fn prompt_embeddings<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    env: &Env,
) -> Result<EmbeddingsChoice, PromptError> {
    let choice = select("Enable optional semantic embeddings? (hybrid recall)")
        .option(OptionItem::new(0u8, "Off (recommended default)").hint("search by words only"))
        .option(
            OptionItem::new(1u8, "Ollama (local)")
                .hint("qwen3-embedding:0.6b via http://127.0.0.1:11434/v1"),
        )
        .option(OptionItem::new(2u8, "OpenAI-compatible URL").hint("any /v1/embeddings endpoint"))
        .interact_with(io)?;
    match choice {
        0 => Ok(EmbeddingsChoice::Off),
        1 => {
            let base_url = text("Ollama OpenAI-compatible base URL")
                .default_value(superaligned_engine::service::config::DEFAULT_OLLAMA_BASE_URL)
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Ollama embedding model")
                .default_value(superaligned_engine::service::config::DEFAULT_OLLAMA_MODEL)
                .validate(validate_non_empty)
                .interact_with(io)?;
            Ok(EmbeddingsChoice::Ollama {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                dimensions: None,
            })
        }
        _ => {
            let base_url = text("Embeddings API base URL")
                .placeholder("https://api.openai.com/v1")
                .validate(validate_http_url)
                .interact_with(io)?;
            let model = text("Embeddings model name")
                .default_value("text-embedding-3-small")
                .validate(validate_non_empty)
                .interact_with(io)?;
            let detected = env_key(
                env,
                superaligned_engine::service::config::EMBEDDINGS_API_KEY_ENV,
            );
            let api_key = if let Some(found) = detected {
                Some(found)
            } else {
                let entered = password("Embeddings API key (Enter to skip)").interact_with(io)?;
                non_empty_owned(&entered)
            };
            Ok(EmbeddingsChoice::OpenAi {
                base_url: base_url.trim().to_owned(),
                model: model.trim().to_owned(),
                dimensions: None,
                api_key,
            })
        }
    }
}

pub async fn probe_mcp_initialize(base_url: &str) -> bool {
    let Ok(http) = crate::http::client() else {
        return false;
    };
    let mcp_url = format!("{}/mcp", base_url.trim_end_matches('/'));
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "superaligned-cli",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    let Ok(res) = http
        .post(&mcp_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .timeout(VERIFY_HTTP_TIMEOUT)
        .json(&payload)
        .send()
        .await
    else {
        return false;
    };
    if res.status() != reqwest::StatusCode::OK {
        return false;
    }
    let Ok(text) = res.text().await else {
        return false;
    };
    let json_text = if text.contains("data:") {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:").map(str::trim))
            .rfind(|l| !l.is_empty())
            .unwrap_or(&text)
    } else {
        text.trim()
    };
    serde_json::from_str::<Value>(json_text)
        .ok()
        .is_some_and(|doc| doc.get("result").is_some() && doc.get("error").is_none())
}

pub async fn verify_live_stack(
    base_url: &str,
    worker_endpoint: &str,
    aclp_token: Option<&str>,
    started: bool,
) -> LiveVerification {
    let base = base_url.trim_end_matches('/');
    let server_ok = match crate::http::client() {
        Ok(http) => http
            .get(format!("{base}/v1/health"))
            .timeout(VERIFY_HTTP_TIMEOUT)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success()),
        Err(_) => false,
    };
    let mcp_ok = if server_ok {
        probe_mcp_initialize(base).await
    } else {
        false
    };
    LiveVerification {
        server_ok,
        mcp_ok,
        ..verify_worker(worker_endpoint, aclp_token, started).await
    }
}

pub(crate) async fn verify_worker(
    endpoint: &str,
    aclp_token: Option<&str>,
    started: bool,
) -> LiveVerification {
    let attempts = if started { 15 } else { 1 };
    let mut worker_health: Option<WorkerHealth> = None;
    for attempt in 0..attempts {
        if let Ok(h) = probe_worker_healthz_timeout(endpoint, aclp_token, VERIFY_HTTP_TIMEOUT).await
        {
            worker_health = Some(h);
            break;
        }
        if attempt + 1 < attempts {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    LiveVerification {
        worker_ok: worker_health.is_some(),
        worker_provider: worker_health.as_ref().and_then(|h| h.provider.clone()),
        worker_model: worker_health.as_ref().and_then(|h| h.model.clone()),
        ..LiveVerification::default()
    }
}

#[cfg(any(unix, test))]
pub(crate) fn tail_log_lines(path: &str, limit: usize) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let lines: Vec<String> = raw
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let start = lines.len().saturating_sub(limit);
    lines[start..].to_vec()
}

#[cfg(any(unix, test))]
pub(crate) fn host_port_display(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return url.to_owned();
    };
    let host = parsed.host_str().unwrap_or("127.0.0.1");
    match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[cfg(any(unix, test))]
pub(crate) fn format_verification_summary(
    base_url: &str,
    worker_endpoint: &str,
    configured_provider: &str,
    connected_agents: &[&str],
    v: &LiveVerification,
    color: bool,
) -> Vec<String> {
    let srv_addr = host_port_display(base_url);
    let srv_state = if v.server_ok && v.mcp_ok {
        "ok (MCP verified)".to_owned()
    } else if v.server_ok {
        paint_red("ok (MCP handshake failed)", color)
    } else {
        paint_red("unreachable", color)
    };
    let mut lines = vec![format!("Server   {srv_addr}  {srv_state}")];
    lines.extend(worker_and_agents(
        worker_endpoint,
        configured_provider,
        connected_agents,
        v,
        color,
    ));
    lines
}

#[cfg(any(unix, test))]
pub(crate) fn worker_and_agents(
    worker_endpoint: &str,
    configured_provider: &str,
    connected_agents: &[&str],
    v: &LiveVerification,
    color: bool,
) -> [String; 2] {
    let wk_addr = host_port_display(worker_endpoint);
    let wk_state = if v.worker_ok {
        let provider = v.worker_provider.as_deref().unwrap_or(configured_provider);
        match v.worker_model.as_deref().filter(|m| !m.is_empty()) {
            Some(m) => format!("ok ({provider} · {m})"),
            None => format!("ok ({provider})"),
        }
    } else {
        paint_red("not running", color)
    };
    let agents = if connected_agents.is_empty() {
        "none".to_owned()
    } else {
        connected_agents.join(", ")
    };
    [
        format!("Worker   {wk_addr}  {wk_state}"),
        format!("Agents   {agents}"),
    ]
}

#[cfg(unix)]
pub(crate) fn silent_exit(code: u32) -> CommandResult {
    CommandResult {
        exit_code: code,
        out: Vec::new(),
        err: Vec::new(),
    }
}

#[cfg(unix)]
pub(crate) fn warn_worker_down(sys: &Sys) {
    let wk_log = worker_log_path(&sys.home);
    let wk_tail = tail_log_lines(&wk_log, 5);
    if !wk_tail.is_empty() {
        let _ = log::warn(format!("Last lines of {wk_log}:\n{}", wk_tail.join("\n")));
    }
    let _ = log::warn(format!(
        "Worker is not running (log: {wk_log}). Run: superaligned start --again"
    ));
}

#[cfg(unix)]
async fn quit_on_ctrl_c() {
    if tokio::signal::ctrl_c().await.is_ok() {
        std::process::exit(130);
    }
}

#[cfg(unix)]
pub async fn run_interactive(target: &str, cloud: Option<CloudSetup>, sys: &Sys) -> CommandResult {
    let _ = intro(rprompts::ansi::paint(
        &[Style::BgCyan, Style::Black],
        " Superaligned ",
        rprompts::use_color(),
    ));
    let mut place = Place::Cloud;
    if cloud.is_none() {
        let saved = cloud::load(&sys.home);
        let cur = match &saved {
            Some(p) if p.active => Place::Cloud,
            _ => Place::Computer,
        };
        let account = saved.as_ref().and_then(|p| p.user_email.as_deref());
        place = match ask(|io| prompt_place(io, cur, account)) {
            Ok(place) => place,
            Err(res) => return res,
        };
    }
    let setup = cloud.unwrap_or_default();
    let mut quit: Option<tokio::task::JoinHandle<()>> = None;
    while place == Place::Cloud {
        if let Some(prev) = quit.take() {
            prev.abort();
        }
        let signed_in = cloud_wizard::sign_in(&setup, sys).await;
        quit = Some(tokio::spawn(quit_on_ctrl_c()));
        match signed_in {
            Ok(profile) => return cloud_wizard::run(&profile, &setup, sys).await,
            Err(why) => {
                let _ = log::error(why);
            }
        }
        place = match ask(prompt_after_failed_sign_in) {
            Ok(place) => place,
            Err(res) => return res,
        };
    }
    run_on_this_computer(target, sys).await
}

#[cfg(unix)]
async fn run_on_this_computer(target: &str, sys: &Sys) -> CommandResult {
    let harnesses = detect_harnesses(sys);
    let probes = probe_providers_live(&sys.home, &sys.env).await;
    let config_exists = Path::new(target).exists();

    let plan = match ask(|io| prompt_plan(io, target, config_exists, &harnesses, &sys.env, &probes))
    {
        Ok(plan) => plan,
        Err(res) => return res,
    };

    let target_path = Path::new(target);
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        let _ = log::error(format!("Could not create {}: {e}", parent.display()));
        let _ = cancel("Setup failed.");
        return silent_exit(1);
    }

    match &plan.storage {
        StorageChoice::Keep => {
            let _ = log::step(format!("Keeping existing config at {target}"));
        }
        StorageChoice::LocalPg => {
            let mut s = spinner();
            s.start("Setting up local storage");
            let mut logs = Vec::new();
            let res = init::plain_pg_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!("Local storage ready, wrote {target} (mode 600)"));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel(
                        "Setup failed. Re-run `superaligned init` to choose Docker or a database you already run.",
                    );
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::Docker => {
            let mut s = spinner();
            s.start("Starting Docker PostgreSQL 18 container");
            let mut logs = Vec::new();
            let res = init::docker_local_db(&sys.home, &mut logs).await;
            match res {
                Ok(dsn) => {
                    let body = init::render_config(&dsn);
                    if let Err(e) = write_private(target, &body) {
                        s.error(format!("Could not write {target}: {e}"));
                        let _ = cancel("Setup failed.");
                        return silent_exit(1);
                    }
                    s.stop(format!(
                        "Docker PostgreSQL 18 ready, wrote {target} (mode 600)"
                    ));
                }
                Err(e) => {
                    s.error(e);
                    let _ = cancel("Setup failed.");
                    return silent_exit(1);
                }
            }
        }
        StorageChoice::ExistingUrl(dsn) => {
            let body = init::render_config(dsn);
            if let Err(e) = write_private(target, &body) {
                let _ = log::error(format!("Could not write {target}: {e}"));
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
            let _ = log::step(format!("Saved PostgreSQL URL, wrote {target} (mode 600)"));
        }
    }

    if plan.embeddings != EmbeddingsChoice::Off {
        if let Err(e) = crate::commands::embeddings::write_embeddings_to_config_file(
            Path::new(target),
            &plan.embeddings,
            None,
            None,
        ) {
            let _ = log::warn(format!("Could not save embeddings config: {e}"));
        } else {
            let _ = log::step("Configured semantic embeddings");
        }
    }

    let cfg = match load_config_file(target, &sys.env, true) {
        Ok(c) => c,
        Err(e) => {
            let _ = log::error(format!("Could not load {target}: {}", e.text()));
            let _ = cancel("Setup failed.");
            return silent_exit(1);
        }
    };
    let listen_port = u16::try_from(cfg.listen_port).unwrap_or(init::DEFAULT_LISTEN_PORT);
    match init::write_worker_config_preserving(
        &sys.home,
        listen_port,
        Some(&plan.worker_provider),
        None,
        None,
        None,
    ) {
        Ok(wp) => {
            let _ = log::step(format!("Wrote {wp} (mode 600)"));
            if plan.worker_provider == WorkerProviderChoice::Passthrough {
                let _ = log::warn(init::PASSTHROUGH_WARNING);
            }
        }
        Err(e) => {
            let _ = log::error(e);
            let _ = cancel("Setup failed.");
            return silent_exit(1);
        }
    }
    let base_url = default_url(&cfg);

    if cloud::active(&sys.home).is_some() {
        match point_to_local(&base_url, false, Some(&cfg), sys) {
            Ok(moved) => {
                for line in moved.warnings {
                    let _ = log::warn(line);
                }
                let names: Vec<&str> = moved
                    .reconnected
                    .iter()
                    .map(|id| display_name(id).unwrap_or(id))
                    .collect();
                if !names.is_empty() {
                    let _ = log::success(format!("Moved to this computer: {}", names.join(", ")));
                }
                if !plan.install_service
                    && service::services_installed(sys).1
                    && let Err(e) = service::restart_worker_or_migrate(Some(target), sys).await
                {
                    let _ = log::warn(format!("Worker not restarted: {e}"));
                }
            }
            Err(e) => {
                let _ = log::error(e);
                let _ = cancel("Setup failed.");
                return silent_exit(1);
            }
        }
    }

    if plan.install_service {
        let mut s = spinner();
        s.start("Starting Superaligned background service");
        let install_arg = vec!["install".to_owned()];
        let svc = service::run_service(&cfg, &install_arg, target, sys).await;
        if svc.exit_code == 0 {
            s.stop(format!("Background service started on {base_url}"));
        } else {
            let msg = if svc.err.is_empty() {
                svc.out.join("; ")
            } else {
                svc.err.join("; ")
            };
            s.clear();
            let _ = log::error(format!("Background service failed: {msg}"));
        }
    }

    let mut connected = Vec::new();
    if !plan.harnesses.is_empty() {
        for &id in &plan.harnesses {
            let args = vec![id.to_owned(), "--url".to_owned(), base_url.clone()];
            let r = install::run_install(Some(&cfg), &args, sys);
            let label = display_name(id).unwrap_or(id);
            if r.exit_code == 0 {
                connected.push(label);
            } else {
                let _ = log::warn(format!("Could not connect {label}: {}", r.err.join("; ")));
            }
        }
    }

    let worker_endpoint = aclp_endpoint(
        &read_worker_aclp_listen_address(&sys.home),
        read_worker_aclp_port(&sys.home),
    );
    let aclp_token = read_worker_aclp_token(&sys.home, &sys.env);
    let verified = verify_live_stack(
        &base_url,
        &worker_endpoint,
        aclp_token.as_deref(),
        plan.install_service,
    )
    .await;

    let color = rprompts::use_color();
    for line in format_verification_summary(
        &base_url,
        &worker_endpoint,
        plan.worker_provider.provider_name(),
        &connected,
        &verified,
        color,
    ) {
        let _ = log::step(line);
    }

    if plan.install_service {
        if !verified.server_ok || !verified.mcp_ok {
            let srv_log = server_log_path(&sys.home);
            let tail = tail_log_lines(&srv_log, 5);
            if !tail.is_empty() {
                let _ = log::warn(format!("Last lines of {srv_log}:\n{}", tail.join("\n")));
            }
            if !verified.worker_ok {
                let wk_log = worker_log_path(&sys.home);
                let wk_tail = tail_log_lines(&wk_log, 5);
                if !wk_tail.is_empty() {
                    let _ = log::warn(format!("Last lines of {wk_log}:\n{}", wk_tail.join("\n")));
                }
            }
            let _ = log::error("Next: superaligned start  or  superaligned start --here");
            let _ = cancel("Setup failed: server is not reachable.");
            return silent_exit(1);
        }
        if !verified.worker_ok {
            warn_worker_down(sys);
            let _ = outro("Server ready; worker needs attention: superaligned start --again");
            return CommandResult::ok(Vec::new());
        }
        let _ = outro("Ready. Try: superaligned recall \"what are we working on?\"");
        return CommandResult::ok(Vec::new());
    }

    let outcome = no_service_outcome(&verified);
    if let Some(warn) = outcome.warn {
        let _ = log::warn(warn);
    }
    if let Some(step) = outcome.step {
        let _ = log::step(step);
    }
    let _ = outro(outcome.outro);
    CommandResult::ok(Vec::new())
}

#[cfg(any(unix, test))]
pub(crate) const WORKER_OFF: &str = "Worker is not running; automatic memory extraction is paused.";
#[cfg(any(unix, test))]
pub(crate) const START_WORKER: &str = "Start: superaligned start  or  superaligned-worker";

#[cfg(any(unix, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NoServiceOutcome {
    warn: Option<&'static str>,
    step: Option<&'static str>,
    outro: &'static str,
}

#[cfg(any(unix, test))]
fn no_service_outcome(verified: &LiveVerification) -> NoServiceOutcome {
    if !verified.server_ok || !verified.mcp_ok {
        NoServiceOutcome {
            warn: Some(if verified.server_ok {
                "Server is up, but MCP verification failed; agents will not connect."
            } else {
                "Agents will fail to connect until Superaligned is running."
            }),
            step: Some("Start: superaligned start  or  superaligned start --here"),
            outro: "Configured. Start: superaligned start  or  superaligned start --here",
        }
    } else if !verified.worker_ok {
        NoServiceOutcome {
            warn: Some(WORKER_OFF),
            step: Some(START_WORKER),
            outro: "Configured; worker not running. Start: superaligned start  or  superaligned-worker",
        }
    } else {
        NoServiceOutcome {
            warn: None,
            step: None,
            outro: "Ready. Try: superaligned recall \"what are we working on?\"",
        }
    }
}

#[cfg(not(unix))]
pub async fn run_interactive(
    _target: &str,
    _cloud: Option<CloudSetup>,
    _sys: &Sys,
) -> CommandResult {
    CommandResult::fail(vec![
        "interactive setup requires a Unix TTY; pass --yes, --docker, or --database-url".to_owned(),
    ])
}

#[cfg(test)]
mod tests {
    use rprompts::TestIo;

    use super::*;

    fn sample_harnesses() -> Vec<HarnessStatus> {
        vec![
            HarnessStatus {
                id: "claude-code",
                name: "Claude Code",
                found: true,
                registered: false,
                mcp: true,
                has_hook: true,
                mcp_connected: false,
                hook_connected: false,
            },
            HarnessStatus {
                id: "pi",
                name: "Pi",
                found: true,
                registered: false,
                mcp: false,
                has_hook: true,
                mcp_connected: false,
                hook_connected: false,
            },
            HarnessStatus {
                id: "codex",
                name: "Codex",
                found: false,
                registered: false,
                mcp: true,
                has_hook: true,
                mcp_connected: false,
                hook_connected: false,
            },
        ]
    }

    fn sample_probes() -> ProviderProbes {
        ProviderProbes {
            docker: DockerStatus::Available,
            cli_harnesses: vec![
                CliHarnessProbe {
                    id: "claude-code",
                    found: true,
                    auth: CliAuthState::SignedIn,
                },
                CliHarnessProbe {
                    id: "codex",
                    found: true,
                    auth: CliAuthState::LoginRequired,
                },
                CliHarnessProbe {
                    id: "opencode",
                    found: false,
                    auth: CliAuthState::Unknown,
                },
            ],
            ollama_running: false,
            ollama_models: Vec::new(),
            lm_studio_running: false,
            lm_studio_models: Vec::new(),
            anthropic_api_key: Some("sk-ant-env".to_owned()),
            openai_api_key: Some("sk-openai-env".to_owned()),
            gemini_api_key: Some("gem-env".to_owned()),
            openrouter_api_key: Some("sk-or-env".to_owned()),
        }
    }

    #[test]
    fn fresh_wizard_defaults_to_local_pg_service_local_cli_and_detected_agents() {
        let env = Env::new();
        let keys: &[u8] = b"\r\r\r\r\r";
        let expected_service = if cfg!(any(target_os = "macos", target_os = "windows")) {
            true
        } else if cfg!(target_os = "linux") {
            systemd_available(&env)
        } else {
            false
        };
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &env,
            &sample_probes(),
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::LocalPg,
                install_service: expected_service,
                worker_provider: WorkerProviderChoice::Harness("claude-code".to_owned()),
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code", "pi"],
            })
        );
        let rendered = io.plain_output();
        assert!(rendered.contains("Built in (recommended)"), "{rendered}");
        assert!(!rendered.contains("Docker-free"), "{rendered}");
        assert!(rendered.contains("Memory extraction"), "{rendered}");
        assert!(
            rendered.contains("Local agent CLI (recommended)"),
            "{rendered}"
        );
        assert!(rendered.contains("Connect agents"), "{rendered}");
        assert!(rendered.contains("Claude Code"), "{rendered}");
        assert!(rendered.contains("Pi"), "{rendered}");
    }

    #[test]
    fn docker_status_hints_render_red_when_stopped_or_missing_and_can_fall_back() {
        let stopped_probes = ProviderProbes {
            docker: DockerStatus::NotRunning,
            ..sample_probes()
        };
        let keys: &[u8] = b"\x1b[B\r\r\r\r\r\r\r";
        let mut io = TestIo::new(keys.to_vec()).with_color(true);
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &stopped_probes,
        )
        .ok();
        assert_eq!(
            plan.as_ref().map(|p| &p.storage),
            Some(&StorageChoice::LocalPg)
        );
        let raw = io.output();
        assert!(raw.contains("\x1b[31mdocker not running\x1b[0m"), "{raw}");

        let missing_probes = ProviderProbes {
            docker: DockerStatus::NotInstalled,
            ..sample_probes()
        };
        let mut io2 = TestIo::new(keys.to_vec()).with_color(true);
        let _ = prompt_plan(
            &mut io2,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &missing_probes,
        );
        let raw2 = io2.output();
        assert!(raw2.contains("\x1b[31mnot installed\x1b[0m"), "{raw2}");
    }

    #[test]
    fn existing_config_kept_and_ollama_discovered_models_selectable() {
        let mut probes = sample_probes();
        probes.ollama_running = true;
        probes.ollama_models = vec!["qwen2.5:14b".to_owned(), "llama3.2:3b".to_owned()];
        let keys: &[u8] = b"\rn\r\x1b[B\x1b[B\x1b[B\x1b[B\r\r\x1b[B\x1b[B \r";
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            true,
            &sample_harnesses(),
            &Env::new(),
            &probes,
        )
        .ok();
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::Keep,
                install_service: false,
                worker_provider: WorkerProviderChoice::OpenAi {
                    base_url: OLLAMA_BASE_URL.to_owned(),
                    model: "qwen2.5:14b".to_owned(),
                    api_key: None,
                },
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code", "pi", "codex"],
            })
        );
    }

    #[test]
    fn existing_postgres_url_prompt_validates_scheme_and_a_signed_out_cli_names_its_command() {
        let keys: &[u8] = b"\x1b[B\x1b[B\rbad\r\x7f\x7f\x7fpostgres://u@127.0.0.1:5432/superaligned\ry\r\r\x1b[B\r\r";
        let mut io = TestIo::new(keys.to_vec());
        let plan = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &sample_probes(),
        )
        .ok();
        assert!(io.plain_output().contains("run `codex login`"));
        assert_eq!(
            plan,
            Some(WizardPlan {
                storage: StorageChoice::ExistingUrl(
                    "postgres://u@127.0.0.1:5432/superaligned".to_owned()
                ),
                install_service: true,
                worker_provider: WorkerProviderChoice::Harness("codex".to_owned()),
                embeddings: EmbeddingsChoice::Off,
                harnesses: vec!["claude-code", "pi"],
            })
        );
        assert!(
            io.plain_output()
                .contains("must start with postgres:// or postgresql://")
        );
    }

    #[test]
    fn windows_wizard_prompts_for_task_scheduler_with_default_true() {
        let mut io_yes = TestIo::new(b"\r".to_vec());
        let picked_yes = prompt_install_service_for(
            &mut io_yes,
            "Keep the worker running in the background",
            "windows",
            &Env::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(picked_yes);
        assert!(
            io_yes
                .plain_output()
                .contains("Keep the worker running in the background (Task Scheduler)"),
            "{}",
            io_yes.plain_output()
        );

        let mut io_no = TestIo::new(b"n\r".to_vec());
        let picked_no =
            prompt_install_service_for(&mut io_no, "Background service", "windows", &Env::new())
                .unwrap_or_else(|e| panic!("{e}"));
        assert!(!picked_no);
    }

    #[test]
    fn provider_menu_covers_anthropic_openai_gemini_openrouter_custom_and_off() {
        let probes = sample_probes();

        let mut nothing_found = ProviderProbes::default();
        let mut io_none = TestIo::new(b"\x1b[A\x1b[B\r".to_vec()).with_color(true);
        let fallback = prompt_worker_provider(&mut io_none, &nothing_found, None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(fallback, WorkerProviderChoice::Passthrough);
        assert!(!io_none.plain_output().contains("ChatGPT"));

        let mut io_anth = TestIo::new(b"\x1b[B\r\r\r".to_vec());
        let anth =
            prompt_worker_provider(&mut io_anth, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            anth,
            WorkerProviderChoice::Anthropic {
                base_url: ANTHROPIC_BASE_URL.to_owned(),
                model: "claude-haiku-4-5".to_owned(),
                api_key: Some("sk-ant-env".to_owned()),
            }
        );

        let mut io_oai = TestIo::new(b"\x1b[B\x1b[B\r\r\r".to_vec());
        let oai =
            prompt_worker_provider(&mut io_oai, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            oai,
            WorkerProviderChoice::OpenAi {
                base_url: OPENAI_BASE_URL.to_owned(),
                model: "gpt-5.4-mini".to_owned(),
                api_key: Some("sk-openai-env".to_owned()),
            }
        );

        let mut io_gem = TestIo::new(b"\x1b[B\x1b[B\x1b[B\r\r\r".to_vec());
        let gem =
            prompt_worker_provider(&mut io_gem, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            gem,
            WorkerProviderChoice::OpenAi {
                base_url: GEMINI_API_BASE_URL.to_owned(),
                model: "gemini-2.5-flash".to_owned(),
                api_key: Some("gem-env".to_owned()),
            }
        );

        nothing_found.lm_studio_running = true;
        nothing_found.lm_studio_models = vec!["qwen2.5-coder".to_owned()];
        let mut io_lms = TestIo::new(b"\r\r".to_vec());
        let lms = prompt_worker_provider(&mut io_lms, &nothing_found, None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            lms,
            WorkerProviderChoice::OpenAi {
                base_url: LM_STUDIO_BASE_URL.to_owned(),
                model: "qwen2.5-coder".to_owned(),
                api_key: None,
            }
        );

        let empty_local = ProviderProbes {
            ollama_running: true,
            ..ProviderProbes::default()
        };
        let mut io_empty_local = TestIo::new(b"\r\r\r".to_vec());
        let fallback_ollama = prompt_worker_provider(&mut io_empty_local, &empty_local, None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            fallback_ollama,
            WorkerProviderChoice::OpenAi {
                base_url: OLLAMA_BASE_URL.to_owned(),
                model: OLLAMA_DEFAULT_MODEL.to_owned(),
                api_key: None,
            }
        );

        let mut io_or = TestIo::new(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\r\r\r".to_vec());
        let or =
            prompt_worker_provider(&mut io_or, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            or,
            WorkerProviderChoice::OpenAi {
                base_url: OPENROUTER_BASE_URL.to_owned(),
                model: OPENROUTER_DEFAULT_MODEL.to_owned(),
                api_key: Some("sk-or-env".to_owned()),
            }
        );

        let mut io_custom = TestIo::new(
            b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\rhttps://llm.local/v1\rmy-model\rsk-custom\r"
                .to_vec(),
        );
        let custom =
            prompt_worker_provider(&mut io_custom, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            custom,
            WorkerProviderChoice::OpenAi {
                base_url: "https://llm.local/v1".to_owned(),
                model: "my-model".to_owned(),
                api_key: Some("sk-custom".to_owned()),
            }
        );

        let mut io_off = TestIo::new(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\r".to_vec());
        let off =
            prompt_worker_provider(&mut io_off, &probes, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(off, WorkerProviderChoice::Passthrough);
        assert!(io_off.plain_output().contains("raw capture only"));
    }

    #[test]
    fn cloud_learning_comes_first_only_when_the_account_has_a_provider() {
        let offer = |provider: Option<&str>| CloudOffer {
            server_url: "https://cloud.example".to_owned(),
            provider: provider.map(str::to_owned),
        };
        let pick = |keys: &[u8], cloud: Option<&CloudOffer>| {
            let mut io = TestIo::new(keys.to_vec());
            let choice = prompt_worker_provider(&mut io, &sample_probes(), cloud)
                .unwrap_or_else(|e| panic!("{e}"));
            (choice, io.plain_output())
        };
        let claude = WorkerProviderChoice::Harness("claude-code".to_owned());

        let (choice, shown) = pick(b"\r", Some(&offer(Some("anthropic"))));
        assert_eq!(choice, WorkerProviderChoice::Cloud);
        assert!(shown.find("Superaligned Cloud") < shown.find("Local agent CLI"));

        let (choice, _) = pick(b"\x1b[B\r\r", Some(&offer(Some("anthropic"))));
        assert_eq!(choice, claude);

        let (choice, _) = pick(b"\r\r", Some(&offer(None)));
        assert_eq!(choice, claude);

        let (choice, shown) = pick(b"\x1b[B\r", Some(&offer(None)));
        assert_eq!(choice, WorkerProviderChoice::Cloud);
        assert!(shown.contains("https://cloud.example/settings/inference"));

        let (_, shown) = pick(b"\r\r", None);
        assert!(!shown.contains("Superaligned Cloud"));
    }

    #[test]
    fn no_local_cli_defaults_to_local_model_api_key_or_off_instead_of_missing_claude() {
        let none = ProviderProbes::default();
        let mut io_none = TestIo::new(b"\r".to_vec());
        let picked_none =
            prompt_worker_provider(&mut io_none, &none, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(picked_none, WorkerProviderChoice::Passthrough);
        let rendered_none = io_none.plain_output();
        assert!(!rendered_none.contains("Local agent CLI (recommended)"));
        assert!(rendered_none.contains("Local agent CLI"));

        let with_anth = ProviderProbes {
            anthropic_api_key: Some("sk-ant-test".to_owned()),
            ..ProviderProbes::default()
        };
        let mut io_anth = TestIo::new(b"\r\r\r".to_vec());
        let picked_anth = prompt_worker_provider(&mut io_anth, &with_anth, None)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            picked_anth,
            WorkerProviderChoice::Anthropic {
                base_url: ANTHROPIC_BASE_URL.to_owned(),
                model: "claude-haiku-4-5".to_owned(),
                api_key: Some("sk-ant-test".to_owned()),
            }
        );

        let with_oai = ProviderProbes {
            openai_api_key: Some("sk-oai-test".to_owned()),
            ..ProviderProbes::default()
        };
        let mut io_oai = TestIo::new(b"\r\r\r".to_vec());
        let picked_oai =
            prompt_worker_provider(&mut io_oai, &with_oai, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            picked_oai,
            WorkerProviderChoice::OpenAi {
                base_url: OPENAI_BASE_URL.to_owned(),
                model: "gpt-5.4-mini".to_owned(),
                api_key: Some("sk-oai-test".to_owned()),
            }
        );

        let with_gem = ProviderProbes {
            gemini_api_key: Some("gem-test".to_owned()),
            ..ProviderProbes::default()
        };
        let mut io_gem = TestIo::new(b"\r\r\r".to_vec());
        let picked_gem =
            prompt_worker_provider(&mut io_gem, &with_gem, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            picked_gem,
            WorkerProviderChoice::OpenAi {
                base_url: GEMINI_API_BASE_URL.to_owned(),
                model: "gemini-2.5-flash".to_owned(),
                api_key: Some("gem-test".to_owned()),
            }
        );

        let with_or = ProviderProbes {
            openrouter_api_key: Some("sk-or-test".to_owned()),
            ..ProviderProbes::default()
        };
        let mut io_or = TestIo::new(b"\r\r\r".to_vec());
        let picked_or =
            prompt_worker_provider(&mut io_or, &with_or, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            picked_or,
            WorkerProviderChoice::OpenAi {
                base_url: OPENROUTER_BASE_URL.to_owned(),
                model: OPENROUTER_DEFAULT_MODEL.to_owned(),
                api_key: Some("sk-or-test".to_owned()),
            }
        );
    }

    #[test]
    fn ctrl_c_cancels_wizard_cleanly() {
        let mut io = TestIo::new(b"\x03".to_vec());
        let res = prompt_plan(
            &mut io,
            "/h/.superaligned/config.toml",
            false,
            &sample_harnesses(),
            &Env::new(),
            &sample_probes(),
        );
        assert!(rprompts::is_cancel(&res));
    }

    #[cfg(unix)]
    #[test]
    fn worker_cli_detection_searches_user_bin_dirs() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = std::env::temp_dir().join(format!("sa-wiz-bins-{}", uuid::Uuid::new_v4()));
        let opencode_dir = root.join(".opencode").join("bin");
        let local_dir = root.join(".local").join("bin");
        std::fs::create_dir_all(&opencode_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(&local_dir).unwrap_or_else(|e| panic!("{e}"));
        for bin in [opencode_dir.join("opencode"), local_dir.join("claude")] {
            std::fs::write(&bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let entries = detect_worker_cli_harnesses_in(&root.to_string_lossy(), &Env::new());
        assert!(entries.contains(&("opencode", true)), "{entries:?}");
        assert!(entries.contains(&("claude-code", true)), "{entries:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn ollama_and_lm_studio_probes_filter_embeddings_and_handle_empty_or_down() {
        let srv = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /api/tags ") {
                return (
                    200,
                    json!({
                        "models": [
                            {"name": "nomic-embed-text:latest"},
                            {"name": "bge-m3:latest"},
                            {"name": "qwen2.5:7b"},
                            {"name": "qwen3-embedding:0.6b"},
                            {"name": "llama3.2:3b"}
                        ]
                    })
                    .to_string(),
                );
            }
            if req.starts_with("GET /v1/models ") {
                return (
                    200,
                    json!({
                        "data": [
                            {"id": "text-embedding-nomic"},
                            {"id": "qwen2.5-coder-7b"}
                        ]
                    })
                    .to_string(),
                );
            }
            if req.starts_with("GET /empty ") {
                return (
                    200,
                    json!({"models": [{"name": "nomic-embed-text"}]}).to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let (o_up, o_models) = probe_ollama_at(&format!("{}/api/tags", srv.url)).await;
        assert!(o_up);
        assert_eq!(o_models, vec!["qwen2.5:7b", "llama3.2:3b"]);

        let (e_up, e_models) = probe_ollama_at(&format!("{}/empty", srv.url)).await;
        assert!(e_up);
        assert!(e_models.is_empty());

        let (l_up, l_models) = probe_lm_studio_at(&format!("{}/v1/models", srv.url)).await;
        assert!(l_up);
        assert_eq!(l_models, vec!["qwen2.5-coder-7b"]);

        let (down_up, down_models) = probe_ollama_at("http://127.0.0.1:1/api/tags").await;
        assert!(!down_up);
        assert!(down_models.is_empty());
    }

    #[tokio::test]
    async fn live_verification_checks_health_mcp_initialize_and_worker_states() {
        let srv_ok = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /v1/health ") {
                return (200, json!({"ok": true}).to_string());
            }
            if req.starts_with("POST /mcp ") && req.contains("\"initialize\"") {
                return (
                    200,
                    json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2025-03-26"}})
                        .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;
        let wk_ok = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /healthz ") {
                return (
                    200,
                    json!({"ok": true, "provider": "anthropic", "model": "claude-haiku-4-5"})
                        .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let both_up = verify_live_stack(&srv_ok.url, &wk_ok.url, None, false).await;
        assert!(both_up.server_ok);
        assert!(both_up.mcp_ok);
        assert!(both_up.worker_ok);
        assert_eq!(both_up.worker_provider.as_deref(), Some("anthropic"));
        let lines = format_verification_summary(
            &srv_ok.url,
            &wk_ok.url,
            "anthropic",
            &["Claude Code", "Pi"],
            &both_up,
            false,
        );
        assert!(lines[0].contains("ok (MCP verified)"), "{lines:?}");
        assert!(
            lines[1].contains("ok (anthropic · claude-haiku-4-5)"),
            "{lines:?}"
        );
        assert!(lines[2].contains("Claude Code, Pi"), "{lines:?}");

        let srv_up_wk_down =
            verify_live_stack(&srv_ok.url, "http://127.0.0.1:1", None, false).await;
        assert!(srv_up_wk_down.server_ok && srv_up_wk_down.mcp_ok && !srv_up_wk_down.worker_ok);
        let lines2 = format_verification_summary(
            &srv_ok.url,
            "http://127.0.0.1:1",
            "codex",
            &[],
            &srv_up_wk_down,
            true,
        );
        assert!(lines2[0].contains("ok (MCP verified)"), "{lines2:?}");
        assert!(
            lines2[1].contains("\x1b[31mnot running\x1b[0m"),
            "{lines2:?}"
        );

        let srv_down_wk_up = verify_live_stack("http://127.0.0.1:1", &wk_ok.url, None, false).await;
        assert!(!srv_down_wk_up.server_ok && !srv_down_wk_up.mcp_ok && srv_down_wk_up.worker_ok);
        let lines3 = format_verification_summary(
            "http://127.0.0.1:1",
            &wk_ok.url,
            "anthropic",
            &["OpenCode"],
            &srv_down_wk_up,
            true,
        );
        assert!(
            lines3[0].contains("\x1b[31munreachable\x1b[0m"),
            "{lines3:?}"
        );
        assert!(lines3[1].contains("ok (anthropic"), "{lines3:?}");

        let srv_bad_mcp = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /v1/health ") {
                return (200, json!({"ok": true}).to_string());
            }
            if req.starts_with("POST /mcp ") {
                return (500, json!({"error": "mcp broken"}).to_string());
            }
            (404, "{}".to_owned())
        })
        .await;
        let bad_mcp = verify_live_stack(&srv_bad_mcp.url, &wk_ok.url, None, false).await;
        assert!(bad_mcp.server_ok);
        assert!(!bad_mcp.mcp_ok);
        assert!(bad_mcp.worker_ok);
        let lines4 = format_verification_summary(
            &srv_bad_mcp.url,
            &wk_ok.url,
            "anthropic",
            &["OpenCode"],
            &bad_mcp,
            true,
        );
        assert!(lines4[0].contains("MCP handshake failed"), "{lines4:?}");
    }

    #[test]
    fn tail_log_lines_returns_last_non_empty_lines_and_handles_missing_file() {
        let dir = std::env::temp_dir().join(format!("sa-tail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let missing = dir.join("missing.log");
        assert!(tail_log_lines(&missing.to_string_lossy(), 5).is_empty());

        let log_path = dir.join("server.log");
        std::fs::write(&log_path, "l1\nl2\n\nl3\nl4\nl5\nl6\nl7\n")
            .unwrap_or_else(|e| panic!("{e}"));
        let lines = tail_log_lines(&log_path.to_string_lossy(), 5);
        assert_eq!(lines, vec!["l3", "l4", "l5", "l6", "l7"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn probe_docker_and_cli_auth_handle_available_stopped_missing_and_colima_socket() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!("sa-probes-{}", uuid::Uuid::new_v4()));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        let home = dir.to_string_lossy().into_owned();

        let empty_env = Env::new();
        assert_eq!(
            probe_docker_in(&home, &empty_env, ""),
            DockerStatus::NotInstalled
        );

        let write_script = |name: &str, body: &str| {
            let p = bin_dir.join(name);
            std::fs::write(&p, body).unwrap_or_else(|e| panic!("{e}"));
            let mut perms = std::fs::metadata(&p)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap_or_else(|e| panic!("{e}"));
            p
        };

        let bin_path = bin_dir.to_string_lossy().into_owned();
        let mut env = Env::new();
        env.insert("PATH".to_owned(), bin_path.clone());

        write_script("docker", "#!/bin/sh\nexit 0\n");
        assert_eq!(
            probe_docker_in(&home, &env, &bin_path),
            DockerStatus::Available
        );

        write_script("docker", "#!/bin/sh\nexit 1\n");
        assert_eq!(
            probe_docker_in(&home, &env, &bin_path),
            DockerStatus::NotRunning
        );

        let colima_sock = dir.join(".colima").join("default").join("docker.sock");
        std::fs::create_dir_all(colima_sock.parent().unwrap_or_else(|| panic!("no parent")))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&colima_sock, "").unwrap_or_else(|e| panic!("{e}"));
        write_script(
            "docker",
            "#!/bin/sh\nif [ -n \"$DOCKER_HOST\" ]; then exit 0; fi\nexit 1\n",
        );
        assert_eq!(
            probe_docker_in(&home, &env, &bin_path),
            DockerStatus::Available
        );

        let codex_bin = write_script(
            "codex",
            "#!/bin/sh\necho 'Logged in using ChatGPT'\nexit 0\n",
        );
        assert_eq!(
            probe_codex_auth(&codex_bin, &home, &env),
            CliAuthState::SignedIn
        );

        let codex_out = write_script("codex", "#!/bin/sh\necho 'Not logged in'\nexit 1\n");
        assert_eq!(
            probe_codex_auth(&codex_out, &home, &env),
            CliAuthState::LoginRequired
        );

        let codex_dir = dir.join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"access_token":"tok_123"}}"#,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            probe_codex_auth(&codex_out, &home, &env),
            CliAuthState::SignedIn
        );

        let claude_in = write_script("claude", "#!/bin/sh\necho '{\"loggedIn\":true}'\nexit 0\n");
        assert_eq!(
            probe_claude_auth(&claude_in, &home, &env),
            CliAuthState::SignedIn
        );

        let claude_out = write_script("claude", "#!/bin/sh\necho '{\"loggedIn\":false}'\nexit 0\n");
        assert_eq!(
            probe_claude_auth(&claude_out, &home, &env),
            CliAuthState::LoginRequired
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_service_outcome_only_reports_ready_when_server_mcp_and_worker_are_all_healthy() {
        let down = no_service_outcome(&LiveVerification {
            server_ok: false,
            mcp_ok: false,
            worker_ok: false,
            ..Default::default()
        });
        assert!(!down.outro.starts_with("Ready"), "{down:?}");
        assert!(down.outro.contains("superaligned start --here"), "{down:?}");

        let bad_mcp = no_service_outcome(&LiveVerification {
            server_ok: true,
            mcp_ok: false,
            worker_ok: true,
            ..Default::default()
        });
        assert!(!bad_mcp.outro.starts_with("Ready"), "{bad_mcp:?}");
        assert!(
            bad_mcp.warn.is_some_and(|w| w.contains("MCP")),
            "{bad_mcp:?}"
        );

        let wk_down = no_service_outcome(&LiveVerification {
            server_ok: true,
            mcp_ok: true,
            worker_ok: false,
            ..Default::default()
        });
        assert!(!wk_down.outro.starts_with("Ready"), "{wk_down:?}");
        assert!(wk_down.outro.contains("worker not running"), "{wk_down:?}");
        assert!(wk_down.outro.contains("superaligned-worker"), "{wk_down:?}");

        let all_ok = no_service_outcome(&LiveVerification {
            server_ok: true,
            mcp_ok: true,
            worker_ok: true,
            ..Default::default()
        });
        assert!(all_ok.warn.is_none());
        assert!(all_ok.outro.starts_with("Ready."), "{all_ok:?}");
    }
}
