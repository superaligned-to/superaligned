use std::path::Path;
use std::process::Output;
use std::time::Duration;

use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::compat::{env_value, state_dir};
use superaligned_engine::service::config::{load_config_file, read_config_path};
use toml_edit::DocumentMut;

use crate::args::{has, last_of, parse_long};
use crate::commands::init_wizard::{
    CLOUD_LEARNING, detect_worker_cli_harnesses_in, is_interactive, signed_out_hint,
};
use crate::commands::worker::{cloud_not_ready, load_worker_config_summary_for};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

pub const PASSTHROUGH_WARNING: &str = "warning: no model is chosen, so conversations are stored as they are and nothing is learned from them; run `superaligned config learning` to choose one";

pub(crate) const STILL_CLOUD: &str =
    "memory is still in Superaligned Cloud; run `superaligned use local` to use the local server";

pub const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-haiku-5-5";
pub const GEMINI_API_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const GEMINI_API_DEFAULT_MODEL: &str = "gemini-3.5-flash-lite";
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const OPENROUTER_DEFAULT_MODEL: &str = "anthropic/claude-haiku-5.5";
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const OPENAI_DEFAULT_MODEL: &str = "gpt-6-luna";
pub const OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const OLLAMA_DEFAULT_MODEL: &str = "qwen2.5:7b";
pub const LM_STUDIO_BASE_URL: &str = "http://127.0.0.1:1234/v1";
pub const LM_STUDIO_DEFAULT_MODEL: &str = "local-model";

pub const WORKER_HARNESS_PROVIDERS: [(&str, &str); 10] = [
    ("claude-code", "claude"),
    ("codex", "codex"),
    ("opencode", "opencode"),
    ("antigravity", "agy"),
    ("pi", "pi"),
    ("plasma", "plasma"),
    ("cursor", "agent"),
    ("amp", "amp"),
    ("goose", "goose"),
    ("copilot", "copilot"),
];

#[must_use]
pub fn parse_worker_harness_provider(raw: &str) -> Option<(&'static str, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude-code" | "claude" => Some(("claude-code", "claude")),
        "codex" => Some(("codex", "codex")),
        "opencode" => Some(("opencode", "opencode")),
        "antigravity" | "agy" => Some(("antigravity", "agy")),
        "pi" | "pi-coding-agent" => Some(("pi", "pi")),
        "plasma" => Some(("plasma", "plasma")),
        "cursor" | "cursor-agent" | "agent" => Some(("cursor", "agent")),
        "amp" => Some(("amp", "amp")),
        "goose" => Some(("goose", "goose")),
        "copilot" | "github-copilot" => Some(("copilot", "copilot")),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerProviderChoice {
    OpenAi {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    Anthropic {
        base_url: String,
        model: String,
        api_key: Option<String>,
    },
    Harness(String),
    Cloud,
    Passthrough,
}

impl WorkerProviderChoice {
    pub fn from_flags(
        provider: Option<&str>,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let base_url = base_url.map(str::trim).filter(|s| !s.is_empty());
        let model = model.map(str::trim).filter(|s| !s.is_empty());
        let api_key = api_key.map(str::trim).filter(|s| !s.is_empty());
        let provider = provider.map(str::trim).filter(|s| !s.is_empty());

        match provider {
            None => match (base_url, model, api_key) {
                (None, None, None) => Ok(None),
                (Some(u), Some(m), key) => {
                    validate_llm_base_url(u)?;
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: key.map(str::to_owned),
                    }))
                }
                _ => Err(
                    "--provider is required when setting --llm-base-url, --llm-model, or --llm-api-key"
                        .to_owned(),
                ),
            },
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                name @ ("passthrough" | "cloud") => {
                    if base_url.is_some() || model.is_some() || api_key.is_some() {
                        return Err(format!(
                            "--llm-base-url, --llm-model, and --llm-api-key cannot be used with --provider {name}"
                        ));
                    }
                    Ok(Some(if name == "cloud" {
                        Self::Cloud
                    } else {
                        Self::Passthrough
                    }))
                }
                "anthropic" | "claude-api" => {
                    let u = base_url.unwrap_or(ANTHROPIC_BASE_URL);
                    validate_llm_base_url(u)?;
                    let m = model.unwrap_or(ANTHROPIC_DEFAULT_MODEL);
                    Ok(Some(Self::Anthropic {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                "gemini-api" => {
                    let u = base_url.unwrap_or(GEMINI_API_BASE_URL);
                    validate_llm_base_url(u)?;
                    let m = model.unwrap_or(GEMINI_API_DEFAULT_MODEL);
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                "openrouter" => {
                    let u = base_url.unwrap_or(OPENROUTER_BASE_URL);
                    validate_llm_base_url(u)?;
                    let m = model.unwrap_or(OPENROUTER_DEFAULT_MODEL);
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                "ollama" => {
                    let u = base_url.unwrap_or(OLLAMA_BASE_URL);
                    validate_llm_base_url(u)?;
                    let m = model.unwrap_or(OLLAMA_DEFAULT_MODEL);
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                "lm-studio" | "lmstudio" => {
                    let u = base_url.unwrap_or(LM_STUDIO_BASE_URL);
                    validate_llm_base_url(u)?;
                    let m = model.unwrap_or(LM_STUDIO_DEFAULT_MODEL);
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                "chatgpt" => Err(
                    "--provider chatgpt was removed; use --provider codex, which learns with your own Codex login"
                        .to_owned(),
                ),
                "openai" => {
                    let Some(u) = base_url else {
                        return Err("--provider openai requires --llm-base-url <url>".to_owned());
                    };
                    validate_llm_base_url(u)?;
                    let Some(m) = model else {
                        return Err("--provider openai requires --llm-model <model>".to_owned());
                    };
                    Ok(Some(Self::OpenAi {
                        base_url: u.to_owned(),
                        model: m.to_owned(),
                        api_key: api_key.map(str::to_owned),
                    }))
                }
                other => match parse_worker_harness_provider(other) {
                    Some((canonical, _)) => {
                        if base_url.is_some() || api_key.is_some() {
                            return Err(format!(
                                "--llm-base-url and --llm-api-key cannot be used with --provider {canonical}"
                            ));
                        }
                        Ok(Some(Self::Harness(canonical.to_owned())))
                    }
                    None => Err(format!(
                        "unknown --provider {other:?}: expected anthropic, openai, gemini-api, openrouter, ollama, lm-studio, cloud, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, or copilot"
                    )),
                },
            },
        }
    }

    #[must_use]
    pub fn provider_name(&self) -> &str {
        match self {
            Self::OpenAi { .. } => "openai",
            Self::Anthropic { .. } => "anthropic",
            Self::Harness(name) => name.as_str(),
            Self::Cloud => "cloud",
            Self::Passthrough => "passthrough",
        }
    }
}

pub(crate) fn validate_llm_base_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    let parsed =
        url::Url::parse(trimmed).map_err(|e| format!("invalid --llm-base-url {trimmed:?}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "invalid --llm-base-url {trimmed:?}: must start with http:// or https://"
        ));
    }
    Ok(())
}

pub fn init_usage() -> Vec<String> {
    crate::help::for_topic("init")
}

const CONTAINER: &str = "superaligned-postgres";
const LEGACY_CONTAINER: &str = "bfm-postgres";
const DB_USER: &str = "memory";
const DB_NAME: &str = "superaligned";
const LEGACY_NAME: &str = "bfm";
const RENAMER: &str = "superaligned_rename";
const IMAGE: &str =
    "postgres:18-alpine@sha256:1018733457011bf88d81db98cf43aac6d5150afc18787dbe204771fedf80ff95";
const VOLUME: &str = "superaligned-pg";
const LEGACY_VOLUME: &str = "bfm-pg";
const PORT: u16 = 54329;
const PASSWORD_FILE: &str = "postgres.password";

const DEFAULT_CONFIG: &str = r#"listen_address = "127.0.0.1"
listen_port = 8787
"#;

pub(crate) const DEFAULT_LISTEN_PORT: u16 = 8787;

const NO_URL: &str = "# database_url = \"postgres://user:password@host:5432/db\"\n";

async fn docker(args: &[&str], env: Option<(&str, &str)>) -> std::io::Result<Output> {
    let mut cmd = crate::platform::tokio_command("docker");
    cmd.args(args).stdin(std::process::Stdio::null());
    if let Some((k, v)) = env {
        cmd.env(k, v);
    }
    cmd.output().await
}

fn stderr_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).trim().to_owned()
}

fn docker_dsn(pw: &str, db: &str) -> Result<String, String> {
    let mut u =
        url::Url::parse(&format!("postgres://127.0.0.1:{PORT}/{db}")).map_err(|e| e.to_string())?;
    let _ = u.set_username(DB_USER);
    let _ = u.set_password(Some(pw));
    Ok(u.to_string())
}

async fn ready(container: &str) -> bool {
    for _ in 0..60 {
        let up = docker(
            &[
                "exec",
                container,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                DB_USER,
                "-d",
                DB_NAME,
            ],
            None,
        )
        .await
        .is_ok_and(|o| o.status.success());
        if up {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    false
}

async fn container_psql(container: &str, user: &str, sql: &str) -> Result<String, String> {
    let o = docker(
        &[
            "exec",
            container,
            "psql",
            "-X",
            "-A",
            "-t",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            user,
            "-d",
            "postgres",
            "-c",
            sql,
        ],
        None,
    )
    .await
    .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(stderr_of(&o))
    }
}

async fn rename_container_role(container: &str) -> Result<(), String> {
    if container_psql(container, DB_USER, "select 1").await.is_ok() {
        return Ok(());
    }
    container_psql(
        container,
        LEGACY_NAME,
        &format!("drop role if exists {RENAMER}; create role {RENAMER} superuser login"),
    )
    .await?;
    let renamed = container_psql(
        container,
        RENAMER,
        &format!("alter role {LEGACY_NAME} rename to {DB_USER}"),
    )
    .await;
    let owner = if renamed.is_ok() {
        DB_USER
    } else {
        LEGACY_NAME
    };
    let dropped = container_psql(container, owner, &format!("drop role {RENAMER}")).await;
    renamed.map_err(|e| {
        format!("renaming role {LEGACY_NAME} to {DB_USER} in container {container}: {e}")
    })?;
    dropped.map(|_| ())
}

async fn migrate_container(container: &str, out: &mut Vec<String>) -> Result<&'static str, String> {
    rename_container_role(container).await?;
    let dbs = container_psql(
        container,
        DB_USER,
        &format!("select datname from pg_database where datname in ('{DB_NAME}', '{LEGACY_NAME}')"),
    )
    .await?;
    let has = |db: &str| dbs.lines().any(|l| l.trim() == db);
    if has(DB_NAME) {
        return Ok(DB_NAME);
    }
    if !has(LEGACY_NAME) {
        container_psql(container, DB_USER, &format!("create database {DB_NAME}")).await?;
        return Ok(DB_NAME);
    }
    let sessions = container_psql(
        container,
        DB_USER,
        &format!("select count(*) from pg_stat_activity where datname = '{LEGACY_NAME}'"),
    )
    .await?;
    let renamed = if sessions.trim() == "0" {
        container_psql(
            container,
            DB_USER,
            &format!("alter database {LEGACY_NAME} rename to {DB_NAME}"),
        )
        .await
        .map(|_| ())
    } else {
        Err(format!("{} other sessions are connected", sessions.trim()))
    };
    match renamed {
        Ok(()) => {
            out.push(format!(
                "renamed database {LEGACY_NAME} to {DB_NAME} in container {container}"
            ));
            Ok(DB_NAME)
        }
        Err(e) => {
            out.push(format!(
                "database {LEGACY_NAME} in container {container} keeps its name while it is in use; Superaligned tries again on its next start ({})",
                e.trim()
            ));
            Ok(LEGACY_NAME)
        }
    }
}

pub(crate) fn docker_names(dsn: &str, db: &str) -> Option<String> {
    let mut u = url::Url::parse(dsn).ok()?;
    let user_ok = [LEGACY_NAME, DB_USER].contains(&u.username());
    let path = u.path().trim_start_matches('/').to_owned();
    let db_ok = [LEGACY_NAME, DB_NAME].contains(&path.as_str());
    if u.host_str() != Some("127.0.0.1") || u.port() != Some(PORT) || !user_ok || !db_ok {
        return None;
    }
    if u.username() == LEGACY_NAME {
        u.set_username(DB_USER).ok()?;
    }
    if path == LEGACY_NAME {
        u.set_path(db);
    }
    let next = u.to_string();
    (next != dsn).then_some(next)
}

pub(crate) async fn retry_docker_names(
    dsn: &str,
    out: &mut Vec<String>,
) -> Result<Option<String>, String> {
    if docker_names(dsn, DB_NAME).is_none() {
        return Ok(None);
    }
    let mut found = None;
    for name in [CONTAINER, LEGACY_CONTAINER] {
        let o = docker(&["inspect", "--type", "container", name], None)
            .await
            .map_err(|e| format!("docker is not available ({e})"))?;
        if o.status.success() {
            found = Some(name);
            break;
        }
    }
    let Some(name) = found else {
        return Ok(None);
    };
    let db = migrate_container(name, out).await?;
    Ok(docker_names(dsn, db))
}

pub(crate) async fn docker_local_db(home: &str, out: &mut Vec<String>) -> Result<String, String> {
    let pw_path = Path::new(&state_dir(home)).join(PASSWORD_FILE);
    let inspect = docker(&["inspect", "--type", "container", CONTAINER], None)
        .await
        .map_err(|e| format!("docker is not available ({e})"))?;
    if !inspect.status.success() && !stderr_of(&inspect).contains("No such") {
        return Err(format!("docker: {}", stderr_of(&inspect)));
    }
    let legacy = !inspect.status.success()
        && docker(&["inspect", "--type", "container", LEGACY_CONTAINER], None)
            .await
            .map_err(|e| e.to_string())?
            .status
            .success();
    if inspect.status.success() || legacy {
        let name = if legacy { LEGACY_CONTAINER } else { CONTAINER };
        let pw = std::fs::read_to_string(&pw_path).map_err(|e| {
            format!(
                "container {name} exists but {} is unreadable ({e})",
                pw_path.display()
            )
        })?;
        let start = docker(&["start", name], None)
            .await
            .map_err(|e| e.to_string())?;
        if !start.status.success() {
            return Err(format!("docker start {name}: {}", stderr_of(&start)));
        }
        if !ready(name).await {
            return Err(format!(
                "{name} did not become ready; check `docker logs {name}`"
            ));
        }
        let db = migrate_container(name, out).await?;
        if legacy {
            let rename = docker(&["rename", LEGACY_CONTAINER, CONTAINER], None)
                .await
                .map_err(|e| e.to_string())?;
            if !rename.status.success() {
                return Err(format!(
                    "docker rename {LEGACY_CONTAINER} {CONTAINER}: {}",
                    stderr_of(&rename)
                ));
            }
            out.push(format!(
                "renamed container {LEGACY_CONTAINER} to {CONTAINER}"
            ));
        }
        out.push(format!("reusing container {CONTAINER}"));
        return docker_dsn(pw.trim(), db);
    }
    let old_vol = docker(&["volume", "inspect", LEGACY_VOLUME], None)
        .await
        .is_ok_and(|o| o.status.success());
    if old_vol {
        out.push(format!(
            "volume {LEGACY_VOLUME} from a release before 0.6 has no container and is not used; the new container starts with an empty volume {VOLUME}"
        ));
    }
    let pw = uuid::Uuid::new_v4().simple().to_string();
    let p = pw_path.to_string_lossy();
    if let Some(dir) = pw_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    write_private(&p, &format!("{pw}\n")).map_err(|e| format!("{p}: {e}"))?;
    let port = format!("127.0.0.1:{PORT}:5432");
    let vol = format!("{VOLUME}:/var/lib/postgresql");
    let user = format!("POSTGRES_USER={DB_USER}");
    let db = format!("POSTGRES_DB={DB_NAME}");
    let run = docker(
        &[
            "run",
            "-d",
            "--name",
            CONTAINER,
            "--restart",
            "unless-stopped",
            "-p",
            &port,
            "-v",
            &vol,
            "-e",
            &user,
            "-e",
            &db,
            "-e",
            "POSTGRES_PASSWORD",
            IMAGE,
        ],
        Some(("POSTGRES_PASSWORD", &pw)),
    )
    .await
    .map_err(|e| e.to_string())?;
    if !run.status.success() {
        return Err(format!("docker run: {}", stderr_of(&run)));
    }
    out.push(format!(
        "started container {CONTAINER} ({IMAGE}) on 127.0.0.1:{PORT}, volume {VOLUME}; password in {p}"
    ));
    if !ready(CONTAINER).await {
        out.push(format!(
            "{CONTAINER} is still starting; check `docker logs {CONTAINER}`"
        ));
    }
    docker_dsn(&pw, DB_NAME)
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn saved_keys(doc: &DocumentMut) -> Vec<&str> {
    [
        doc.get("llm_api_key"),
        doc.get("curator").and_then(|t| t.get("api_key")),
    ]
    .into_iter()
    .flatten()
    .filter_map(toml_edit::Item::as_str)
    .filter(|k| !k.trim().is_empty())
    .collect()
}

fn loses_key(old: &str, new: &str) -> bool {
    let Ok(old_doc) = old.parse::<DocumentMut>() else {
        return old.contains("api_key");
    };
    let new_doc = new.parse::<DocumentMut>().unwrap_or_default();
    let kept = saved_keys(&new_doc);
    saved_keys(&old_doc).iter().any(|k| !kept.contains(k))
}

fn write_worker_config(path: &str, body: &str) -> Result<Option<String>, String> {
    let read = |p: &str| match std::fs::read_to_string(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not read {p}: {e}"))
        }
        res => Ok(res.unwrap_or_default()),
    };
    let write = |p: &str, text: &str| {
        write_private(p, text).map_err(|e| format!("could not write {p}: {e}"))
    };
    let old = read(path)?;
    if !loses_key(&old, body) {
        write(path, body)?;
        return Ok(None);
    }
    let mut bak = format!("{path}.memory-bak");
    let mut n = 1;
    while loses_key(&read(&bak)?, &old) {
        n += 1;
        bak = format!("{path}.memory-bak-{n}");
    }
    write(&bak, &old)?;
    write(path, body)?;
    Ok(Some(format!(
        "a saved API key is no longer in {path}; the old file is kept at {bak}"
    )))
}

fn wrote_line(path: &str) -> String {
    if cfg!(unix) {
        format!("wrote {path} (mode 600)")
    } else {
        format!("wrote {path}")
    }
}

pub(crate) fn render_config(url: &str) -> String {
    format!("{DEFAULT_CONFIG}database_url = {}\n", toml_str(url))
}

#[must_use]
pub fn render_worker_config_for_url(server_url: &str, provider: &WorkerProviderChoice) -> String {
    let mut out = format!(
        "server_url = {}\naclp_port = 8788\ndefault_graph = \"default\"\n",
        toml_str(server_url.trim_end_matches('/'))
    );
    match provider {
        WorkerProviderChoice::Passthrough | WorkerProviderChoice::Cloud => {
            out.push_str(&format!("provider = \"{}\"\n", provider.provider_name()));
        }
        WorkerProviderChoice::OpenAi {
            base_url,
            model,
            api_key,
        } => {
            out.push_str("provider = \"openai\"\n");
            out.push_str(&format!("llm_base_url = {}\n", toml_str(base_url)));
            out.push_str(&format!("llm_model = {}\n", toml_str(model)));
            if let Some(key) = api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.push_str(&format!("llm_api_key = {}\n", toml_str(key)));
            }
        }
        WorkerProviderChoice::Anthropic {
            base_url,
            model,
            api_key,
        } => {
            out.push_str("provider = \"anthropic\"\n");
            out.push_str(&format!("llm_base_url = {}\n", toml_str(base_url)));
            out.push_str(&format!("llm_model = {}\n", toml_str(model)));
            if let Some(key) = api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.push_str(&format!("llm_api_key = {}\n", toml_str(key)));
            }
        }
        WorkerProviderChoice::Harness(name) => {
            out.push_str(&format!("provider = {}\n", toml_str(name)));
        }
    }
    out
}

#[must_use]
pub fn listen_port_from_config(path: &Path) -> u16 {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DEFAULT_LISTEN_PORT;
    };
    let Ok(doc) = superaligned_engine::core::toml_json::parse(&raw) else {
        return DEFAULT_LISTEN_PORT;
    };
    doc.get("listen_port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_LISTEN_PORT)
}

#[must_use]
pub fn worker_is_passthrough(home: &str) -> bool {
    let path = crate::harness::aclp::worker_config_path(home);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return true;
    };
    let Ok(doc) = superaligned_engine::core::toml_json::parse(&raw) else {
        return false;
    };
    let provider = doc
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    match provider.as_deref() {
        Some("passthrough") => true,
        Some(_) => false,
        None => {
            let has_base = doc
                .get("llm_base_url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            let has_model = doc
                .get("llm_model")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            !(has_base && has_model)
        }
    }
}

pub type SavedConfig = (String, Option<String>);

pub fn ensure_cloud_worker_config_with(
    home: &str,
    server_url: &str,
    provider: &WorkerProviderChoice,
    force: bool,
) -> Result<Option<SavedConfig>, String> {
    let path = crate::harness::aclp::worker_config_path(home);
    if path.exists() && !force {
        return Ok(None);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let path_str = path.to_string_lossy().into_owned();
    let body = render_worker_config_for_url(server_url, provider);
    let kept = write_worker_config(&path_str, &body)?;
    Ok(Some((path_str, kept)))
}

pub fn ensure_worker_config_with(
    home: &str,
    listen_port: u16,
    provider: &WorkerProviderChoice,
    force: bool,
) -> Result<Option<SavedConfig>, String> {
    ensure_cloud_worker_config_with(
        home,
        &format!("http://127.0.0.1:{listen_port}"),
        provider,
        force,
    )
}

pub fn ensure_worker_config(
    home: &str,
    listen_port: u16,
    force: bool,
) -> Result<Option<SavedConfig>, String> {
    ensure_worker_config_with(home, listen_port, &WorkerProviderChoice::Passthrough, force)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkerFeatureOptions {
    pub inject_max_items: Option<usize>,
    pub inject_max_tokens: Option<usize>,
    pub mid_turn_injection: Option<bool>,
    pub session_instructions: Option<bool>,
    pub session_rules: Option<bool>,
    pub session_dedup: Option<bool>,
    pub strict_workspace: Option<bool>,
    pub min_relevance: Option<f64>,
    pub curator_mode: Option<String>,
    pub curator_base_url: Option<String>,
    pub curator_model: Option<String>,
    pub curator_api_key: Option<String>,
    pub curator_timeout_ms: Option<u64>,
    pub curator_max_items: Option<usize>,
    pub curator_max_tokens: Option<usize>,
    pub curator_ttl_secs: Option<u64>,
    pub curator_min_interval_ms: Option<u64>,
    pub curator_candidate_limit: Option<u32>,
}

impl WorkerFeatureOptions {
    #[must_use]
    pub fn has_curator_updates(&self) -> bool {
        self.curator_mode.is_some()
            || self.curator_base_url.is_some()
            || self.curator_model.is_some()
            || self.curator_api_key.is_some()
            || self.curator_timeout_ms.is_some()
            || self.curator_max_items.is_some()
            || self.curator_max_tokens.is_some()
            || self.curator_ttl_secs.is_some()
            || self.curator_min_interval_ms.is_some()
            || self.curator_candidate_limit.is_some()
    }
}

pub fn write_worker_config_preserving(
    home: &str,
    listen_port: u16,
    provider: Option<&WorkerProviderChoice>,
    harness_model: Option<&str>,
    default_graph: Option<&str>,
    allow_dm_in_groups: Option<bool>,
) -> Result<SavedConfig, String> {
    write_worker_config_preserving_with_options(
        home,
        listen_port,
        provider,
        harness_model,
        default_graph,
        allow_dm_in_groups,
        &WorkerFeatureOptions::default(),
    )
}

pub fn write_worker_config_preserving_with_options(
    home: &str,
    listen_port: u16,
    provider: Option<&WorkerProviderChoice>,
    harness_model: Option<&str>,
    default_graph: Option<&str>,
    allow_dm_in_groups: Option<bool>,
    options: &WorkerFeatureOptions,
) -> Result<SavedConfig, String> {
    if let Some(g) = default_graph
        && GraphName::parse(g).is_none()
    {
        return Err(format!(
            "invalid graph name '{g}' (must start with a lowercase letter and use only lowercase letters, digits, or _)"
        ));
    }
    if let Some(v) = options.min_relevance
        && (!v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err(format!(
            "min_relevance must be between 0.0 and 1.0, got {v}"
        ));
    }
    if let Some(n) = options.inject_max_items
        && (n == 0 || i64::try_from(n).is_err())
    {
        return Err(format!(
            "inject_max_items must be a positive integer, got {n}"
        ));
    }
    if let Some(n) = options.inject_max_tokens
        && (n == 0 || i64::try_from(n).is_err())
    {
        return Err(format!(
            "inject_max_tokens must be a positive integer, got {n}"
        ));
    }
    if let Some(ms) = options.curator_timeout_ms
        && (ms == 0 || i64::try_from(ms).is_err())
    {
        return Err(format!(
            "curator.timeout_ms must be a positive integer, got {ms}"
        ));
    }
    if let Some(n) = options.curator_max_items
        && (n == 0 || i64::try_from(n).is_err())
    {
        return Err(format!(
            "curator.max_items must be a positive integer, got {n}"
        ));
    }
    if let Some(n) = options.curator_max_tokens
        && (n == 0 || i64::try_from(n).is_err())
    {
        return Err(format!(
            "curator.max_tokens must be a positive integer, got {n}"
        ));
    }
    if let Some(secs) = options.curator_ttl_secs
        && (secs == 0 || i64::try_from(secs).is_err())
    {
        return Err(format!(
            "curator.ttl_secs must be a positive integer, got {secs}"
        ));
    }
    if let Some(ms) = options.curator_min_interval_ms
        && i64::try_from(ms).is_err()
    {
        return Err(format!("curator.min_interval_ms out of range: {ms}"));
    }
    if let Some(limit) = options.curator_candidate_limit
        && limit == 0
    {
        return Err("curator.candidate_limit must be a positive integer, got 0".to_owned());
    }
    let validated_curator_mode = match options.curator_mode.as_deref() {
        Some(raw) => Some(crate::commands::config::parse_curator_mode(
            "curator.mode",
            raw,
        )?),
        None => None,
    };
    let validated_curator_url = match options.curator_base_url.as_deref() {
        Some(u) => Some(crate::commands::config::validate_curator_base_url(u)?),
        None => None,
    };
    let validated_curator_model = match options.curator_model.as_deref() {
        Some(m) => {
            let trimmed = m.trim();
            if trimmed.is_empty() {
                return Err("curator.model must be a non-empty string".to_owned());
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };
    let validated_curator_key = match options.curator_api_key.as_deref() {
        Some(k) => {
            let trimmed = k.trim();
            if trimmed.is_empty() {
                return Err("curator.api_key must be a non-empty string".to_owned());
            }
            Some(trimmed.to_owned())
        }
        None => None,
    };

    let path = crate::harness::aclp::worker_config_path(home);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let mut doc = if path.exists() {
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let parsed = raw
            .parse::<DocumentMut>()
            .map_err(|e| format!("could not parse {}: {e}", path.display()))?;
        crate::commands::config::reject_server_config_doc(&path, &parsed)?;
        parsed
    } else {
        DocumentMut::new()
    };

    if doc.get("server_url").is_none() {
        doc["server_url"] = toml_edit::value(format!("http://127.0.0.1:{listen_port}"));
    }
    if doc.get("aclp_port").is_none() {
        doc["aclp_port"] = toml_edit::value(8788_i64);
    }
    if doc.get("default_graph").is_none() {
        doc["default_graph"] = toml_edit::value("default");
    }

    if let Some(graph) = default_graph {
        doc["default_graph"] = toml_edit::value(graph);
    }
    if let Some(allow) = allow_dm_in_groups {
        doc["allow_dm_in_groups"] = toml_edit::value(allow);
    }
    if let Some(n) = options.inject_max_items {
        let val = i64::try_from(n).map_err(|_| format!("inject_max_items out of range: {n}"))?;
        doc["inject_max_items"] = toml_edit::value(val);
    }
    if let Some(n) = options.inject_max_tokens {
        let val = i64::try_from(n).map_err(|_| format!("inject_max_tokens out of range: {n}"))?;
        doc["inject_max_tokens"] = toml_edit::value(val);
    }
    if let Some(v) = options.mid_turn_injection {
        doc["mid_turn_injection"] = toml_edit::value(v);
    }
    if let Some(v) = options.session_instructions {
        doc["session_instructions"] = toml_edit::value(v);
    }
    if let Some(v) = options.session_rules {
        doc["session_rules"] = toml_edit::value(v);
    }
    if let Some(v) = options.session_dedup {
        doc["session_dedup"] = toml_edit::value(v);
    }
    if let Some(v) = options.strict_workspace {
        doc["strict_workspace"] = toml_edit::value(v);
    }
    if let Some(v) = options.min_relevance {
        doc["min_relevance"] = toml_edit::value(v);
    }
    if let Some(choice) = provider {
        match choice {
            WorkerProviderChoice::Passthrough | WorkerProviderChoice::Cloud => {
                doc["provider"] = toml_edit::value(choice.provider_name());
                doc.remove("llm_base_url");
                doc.remove("llm_model");
                doc.remove("llm_api_key");
                doc.remove("harness_bin");
            }
            WorkerProviderChoice::OpenAi {
                base_url,
                model,
                api_key,
            } => {
                doc["provider"] = toml_edit::value("openai");
                doc["llm_base_url"] = toml_edit::value(base_url.as_str());
                doc["llm_model"] = toml_edit::value(model.as_str());
                match api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(k) => {
                        doc["llm_api_key"] = toml_edit::value(k);
                    }
                    None => {
                        doc.remove("llm_api_key");
                    }
                }
                doc.remove("harness_bin");
            }
            WorkerProviderChoice::Anthropic {
                base_url,
                model,
                api_key,
            } => {
                doc["provider"] = toml_edit::value("anthropic");
                doc["llm_base_url"] = toml_edit::value(base_url.as_str());
                doc["llm_model"] = toml_edit::value(model.as_str());
                match api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(k) => {
                        doc["llm_api_key"] = toml_edit::value(k);
                    }
                    None => {
                        doc.remove("llm_api_key");
                    }
                }
                doc.remove("harness_bin");
            }
            WorkerProviderChoice::Harness(name) => {
                let is_other = doc
                    .get("provider")
                    .and_then(toml_edit::Item::as_str)
                    .is_some_and(|old| {
                        parse_worker_harness_provider(old) != parse_worker_harness_provider(name)
                    });
                if is_other {
                    doc.remove("harness_bin");
                }
                doc["provider"] = toml_edit::value(name.as_str());
                doc.remove("llm_base_url");
                doc.remove("llm_api_key");
                match harness_model.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(m) => {
                        doc["llm_model"] = toml_edit::value(m);
                    }
                    None => {
                        doc.remove("llm_model");
                    }
                }
            }
        }
    }
    if options.has_curator_updates() {
        let tbl = crate::commands::config::curator_table_mut(&mut doc)?;
        if let Some(mode) = validated_curator_mode {
            tbl.insert("mode", toml_edit::value(mode.as_str()));
        }
        if let Some(ref url) = validated_curator_url {
            tbl.insert("base_url", toml_edit::value(url.as_str()));
        }
        if let Some(ref model) = validated_curator_model {
            tbl.insert("model", toml_edit::value(model.as_str()));
        }
        if let Some(ref key) = validated_curator_key {
            tbl.insert("api_key", toml_edit::value(key.as_str()));
        }
        if let Some(ms) = options.curator_timeout_ms {
            let val =
                i64::try_from(ms).map_err(|_| format!("curator.timeout_ms out of range: {ms}"))?;
            tbl.insert("timeout_ms", toml_edit::value(val));
        }
        if let Some(n) = options.curator_max_items {
            let val =
                i64::try_from(n).map_err(|_| format!("curator.max_items out of range: {n}"))?;
            tbl.insert("max_items", toml_edit::value(val));
        }
        if let Some(n) = options.curator_max_tokens {
            let val =
                i64::try_from(n).map_err(|_| format!("curator.max_tokens out of range: {n}"))?;
            tbl.insert("max_tokens", toml_edit::value(val));
        }
        if let Some(secs) = options.curator_ttl_secs {
            let val = i64::try_from(secs)
                .map_err(|_| format!("curator.ttl_secs out of range: {secs}"))?;
            tbl.insert("ttl_secs", toml_edit::value(val));
        }
        if let Some(ms) = options.curator_min_interval_ms {
            let val = i64::try_from(ms)
                .map_err(|_| format!("curator.min_interval_ms out of range: {ms}"))?;
            tbl.insert("min_interval_ms", toml_edit::value(val));
        }
        if let Some(limit) = options.curator_candidate_limit {
            tbl.insert("candidate_limit", toml_edit::value(i64::from(limit)));
        }
    }
    if crate::commands::config::doc_effective_explicit_curator_mode(&doc)
        == Some(crate::commands::config::CuratorMode::Async)
        && let Err(e) = crate::commands::config::validate_curator_enable_prereqs(&doc)
    {
        return Err(format!(
            "{e} (or pass --helper-model off, or --helper-model-base-url <url> --helper-model-name <model>)"
        ));
    }

    let mut body = doc.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let path_str = path.to_string_lossy().into_owned();
    let kept = write_worker_config(&path_str, &body)?;
    Ok((path_str, kept))
}

async fn local_graph_migration_hint(sys: &Sys) -> Option<String> {
    let raw_path = read_config_path(&[], &sys.cwd, &sys.home).ok()?;
    let cfg_path = if Path::new(&raw_path).is_absolute() {
        raw_path
    } else {
        Path::new(&sys.cwd)
            .join(&raw_path)
            .to_string_lossy()
            .into_owned()
    };
    let cfg = load_config_file(&cfg_path, &sys.env, false).ok()?;
    let local_url = crate::install_paths::default_url(&cfg);
    let stats_url = format!(
        "{}/v1/graphs/default/stats",
        local_url.trim_end_matches('/')
    );
    let http = crate::http::client().ok()?;
    let res = http
        .get(&stats_url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let body = res.text().await.ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    let nodes = parsed.get("nodes").and_then(serde_json::Value::as_u64)?;
    if nodes == 0 {
        return None;
    }
    Some(format!(
        "this computer has {nodes} memories; to copy them to the cloud, run `superaligned use cloud --copy`"
    ))
}

pub(crate) fn default_cloud_provider_for(sys: &Sys) -> WorkerProviderChoice {
    default_cloud_provider(&detect_worker_cli_harnesses_in(&sys.home, &sys.env))
}

fn default_cloud_provider(detected: &[(&'static str, bool)]) -> WorkerProviderChoice {
    detected
        .iter()
        .find(|(_, found)| *found)
        .map_or(WorkerProviderChoice::Passthrough, |(id, _)| {
            WorkerProviderChoice::Harness((*id).to_owned())
        })
}

fn provider_note(choice: &WorkerProviderChoice, sys: &Sys) -> Option<String> {
    match choice {
        WorkerProviderChoice::Passthrough => Some(PASSTHROUGH_WARNING.to_owned()),
        WorkerProviderChoice::Harness(name) => signed_out_hint(name, sys),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct CloudSetup {
    pub url: Option<String>,
    pub token: Option<String>,
    pub token_stdin: bool,
    pub no_browser: bool,
    pub no_service: bool,
    pub no_connect: bool,
    pub no_instructions: bool,
    pub provider: Option<WorkerProviderChoice>,
    pub harness_model: Option<String>,
    pub force: bool,
}

impl CloudSetup {
    fn from_flags(
        parsed: &[(String, String)],
        provider: Option<WorkerProviderChoice>,
        harness_model: Option<String>,
    ) -> Self {
        let on = |flag: &str| parsed.iter().any(|(k, _)| k == flag);
        Self {
            url: last_of(parsed, "--url").map(str::to_owned),
            token: last_of(parsed, "--token").map(str::to_owned),
            token_stdin: on("--token-stdin"),
            no_browser: on("--no-browser"),
            no_service: on("--no-service"),
            no_connect: on("--no-connect"),
            no_instructions: on("--no-rules"),
            provider,
            harness_model,
            force: on("--force"),
        }
    }
}

async fn run_cloud_init(setup: &CloudSetup, worker_service: bool, sys: &Sys) -> CommandResult {
    let switch_opts = crate::commands::use_mode::CloudSwitchOptions {
        url: setup.url.clone(),
        token: setup.token.clone(),
        token_stdin: setup.token_stdin,
        no_browser: setup.no_browser,
        no_connect: true,
        no_instructions: setup.no_instructions,
        provider_choice: setup.provider.clone(),
        harness_model: setup.harness_model.clone(),
        force_worker_config: setup.force,
        ..Default::default()
    };

    let outcome = match crate::commands::use_mode::switch_to_cloud(&switch_opts, None, sys).await {
        Ok(v) => v,
        Err(res) => return res,
    };
    let profile = outcome.profile;
    let mut out = outcome.out;

    if worker_is_passthrough(&sys.home) {
        out.push(PASSTHROUGH_WARNING.to_owned());
    }
    if let Ok(cfg) = load_worker_config_summary_for(sys)
        && cfg.provider == "cloud"
    {
        out.push(CLOUD_LEARNING.to_owned());
        out.extend(cloud_not_ready(sys).await);
    }

    let mut mcp_only_connect = false;
    if !setup.no_service {
        if worker_service {
            let svc =
                crate::commands::service::run_cloud_worker_service(&["install".to_owned()], sys)
                    .await;
            if svc.exit_code == 0 {
                out.extend(svc.out);
            } else {
                out.push(format!("worker service skipped: {}", svc.err.join("; ")));
            }
        } else {
            mcp_only_connect = true;
            out.push(
                "worker service is not supported on this OS; run `superaligned-worker` manually, then run `superaligned connect --all` to add ACLP hooks"
                    .to_owned(),
            );
        }
    }

    if !setup.no_connect {
        let mut conn_args = vec!["--all".to_owned()];
        if mcp_only_connect {
            conn_args.push("--tools-only".to_owned());
        }
        if setup.no_instructions {
            conn_args.push("--no-rules".to_owned());
        }
        let conn = crate::commands::install::run_install(None, &conn_args, sys);
        if conn.exit_code == 0 {
            out.extend(conn.out);
        } else {
            out.push(format!("agents not connected: {}", conn.err.join("; ")));
        }
    }

    if let Some(hint) = local_graph_migration_hint(sys).await {
        out.push(hint);
    }

    out.push(format!("Superaligned Cloud initialized ({})", profile.url));
    CommandResult::ok(out)
}

fn connect_local_harnesses(port: u16, no_instructions: bool, sys: &Sys, out: &mut Vec<String>) {
    let mut conn_args = vec![
        "--all".to_owned(),
        "--url".to_owned(),
        format!("http://127.0.0.1:{port}"),
    ];
    if no_instructions {
        conn_args.push("--no-rules".to_owned());
    }
    let conn = crate::commands::install::run_install(None, &conn_args, sys);
    if conn.exit_code == 0 {
        out.extend(conn.out);
    } else {
        out.push(format!("agents not connected: {}", conn.err.join("; ")));
    }
}

pub(crate) async fn plain_pg_local_db(home: &str, out: &mut Vec<String>) -> Result<String, String> {
    let layout = crate::pg::Layout::local(home);
    let msgs = crate::pg::run_install(&layout).await?;
    out.extend(msgs);
    let run = crate::pg::ensure_running(&layout).await?;
    let dsn = run.dsn.clone();
    run.stop_if_started().await?;
    Ok(dsn)
}

pub async fn run_init(argv: &[String], config_path: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(init_usage());
    }
    let normalized: Vec<String> = argv
        .iter()
        .map(|a| {
            if a == "-y" {
                "--yes".to_owned()
            } else {
                a.clone()
            }
        })
        .collect();
    let parsed = match parse_long(
        &normalized,
        &[
            "--database-url",
            "--url",
            "--token",
            "--provider",
            "--llm-base-url",
            "--llm-model",
            "--llm-api-key",
            "--embeddings",
            "--embeddings-url",
            "--embeddings-model",
            "--embeddings-dimensions",
            "--embeddings-api-key",
        ],
        &[
            "--cloud",
            "--token-stdin",
            "--no-browser",
            "--no-service",
            "--connect",
            "--no-connect",
            "--no-rules",
            "--force",
            "--docker",
            "--yes",
        ],
    ) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(init_usage());
            return CommandResult::fail(err);
        }
    };
    let is_cloud = parsed.iter().any(|(k, _)| k == "--cloud");
    let yes = parsed.iter().any(|(k, _)| k == "--yes");
    let force = parsed.iter().any(|(k, _)| k == "--force");
    let use_docker = parsed.iter().any(|(k, _)| k == "--docker");
    let connect = parsed.iter().any(|(k, _)| k == "--connect");
    let no_connect = parsed.iter().any(|(k, _)| k == "--no-connect");
    let no_instructions = parsed.iter().any(|(k, _)| k == "--no-rules");
    let given = last_of(&parsed, "--database-url").map(str::to_owned);
    if connect && no_connect {
        let mut err = vec!["--connect and --no-connect cannot be used together".to_owned()];
        err.extend(init_usage());
        return CommandResult::fail(err);
    }
    if is_cloud && (use_docker || given.is_some()) {
        let mut err = vec!["--cloud cannot be combined with --docker or --database-url".to_owned()];
        err.extend(init_usage());
        return CommandResult::fail(err);
    }
    if use_docker && given.is_some() {
        let mut err = vec!["--docker and --database-url cannot be used together".to_owned()];
        err.extend(init_usage());
        return CommandResult::fail(err);
    }
    let harness_model = last_of(&parsed, "--llm-model").map(str::to_owned);
    let provider_choice = match WorkerProviderChoice::from_flags(
        last_of(&parsed, "--provider"),
        last_of(&parsed, "--llm-base-url"),
        last_of(&parsed, "--llm-model"),
        last_of(&parsed, "--llm-api-key"),
    ) {
        Ok(choice) => choice,
        Err(e) => {
            let mut err = vec![e];
            err.extend(init_usage());
            return CommandResult::fail(err);
        }
    };
    if !is_cloud && provider_choice == Some(WorkerProviderChoice::Cloud) {
        return CommandResult::fail(vec![
            "--provider cloud works only with Superaligned Cloud; run `superaligned init --cloud --provider cloud`"
                .to_owned(),
        ]);
    }
    let ask = !yes && is_interactive(&sys.env);
    if is_cloud && !ask {
        return run_cloud_init(
            &CloudSetup::from_flags(&parsed, provider_choice, harness_model),
            crate::commands::service::worker_service_supported(),
            sys,
        )
        .await;
    }
    let embeddings_choice = match crate::commands::embeddings::EmbeddingsChoice::from_flags(
        last_of(&parsed, "--embeddings"),
        last_of(&parsed, "--embeddings-url"),
        last_of(&parsed, "--embeddings-model"),
        last_of(&parsed, "--embeddings-dimensions"),
        last_of(&parsed, "--embeddings-api-key"),
    ) {
        Ok(choice) => choice,
        Err(e) => {
            let mut err = vec![e];
            err.extend(init_usage());
            return CommandResult::fail(err);
        }
    };

    let target = match config_path {
        Some(p) => p.to_owned(),
        None => match read_config_path(&[], &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
        },
    };
    if ask && (is_cloud || normalized.is_empty()) {
        let cloud =
            is_cloud.then(|| CloudSetup::from_flags(&parsed, provider_choice, harness_model));
        return crate::commands::init_wizard::run_interactive(&target, cloud, sys).await;
    }

    let target_path = Path::new(&target);
    if target_path.exists() && !force {
        if yes {
            let mut out = vec![format!("keeping existing {target}")];
            if let Some(ref emb) = embeddings_choice {
                match crate::commands::embeddings::write_embeddings_to_config_file(
                    target_path,
                    emb,
                    None,
                    None,
                ) {
                    Ok(p) => out.push(wrote_line(&p)),
                    Err(e) => return CommandResult::fail(vec![e]),
                }
            }
            let port = listen_port_from_config(target_path);
            if let Some(ref choice) = provider_choice {
                match write_worker_config_preserving(
                    &sys.home,
                    port,
                    Some(choice),
                    harness_model.as_deref(),
                    None,
                    None,
                ) {
                    Ok((wp, kept)) => {
                        out.push(wrote_line(&wp));
                        out.extend(kept);
                    }
                    Err(e) => return CommandResult::fail(vec![e]),
                }
                out.extend(provider_note(choice, sys));
            } else {
                match ensure_worker_config_with(
                    &sys.home,
                    port,
                    &WorkerProviderChoice::Passthrough,
                    false,
                ) {
                    Ok(Some((wp, kept))) => {
                        out.push(wrote_line(&wp));
                        out.extend(kept);
                    }
                    Ok(None) => {}
                    Err(e) => return CommandResult::fail(vec![e]),
                }
                if worker_is_passthrough(&sys.home) {
                    out.push(PASSTHROUGH_WARNING.to_owned());
                }
            }
            if connect {
                if crate::cloud::active(&sys.home).is_some() {
                    out.push(
                        "keeping Superaligned Cloud active (pass --force to rewire harnesses locally)"
                            .to_owned(),
                    );
                } else {
                    connect_local_harnesses(port, no_instructions, sys, &mut out);
                }
            }
            if let Some(ref emb) = embeddings_choice {
                out.extend(crate::commands::embeddings::choice_status(emb, false).await);
            }
            return CommandResult::ok(out);
        }
        return CommandResult::fail(vec![format!(
            "{target} already exists; pass --force to overwrite"
        )]);
    }
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return CommandResult::fail(vec![format!("could not create {}: {e}", parent.display())]);
    }

    let env_db_url = env_value(&sys.env, "SUPERALIGNED_DATABASE_URL")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let url = if let Some(u) = given {
        Ok(u)
    } else if use_docker {
        docker_local_db(&sys.home, &mut out).await
    } else if let Some(u) = env_db_url {
        Ok(u)
    } else {
        match plain_pg_local_db(&sys.home, &mut out).await {
            Ok(u) => Ok(u),
            Err(e) => {
                return CommandResult::fail(vec![
                    e,
                    "hint: pass --docker to use a container or --database-url <url> for an existing PostgreSQL server".to_owned(),
                ]);
            }
        }
    };
    let mut body = match &url {
        Ok(u) => render_config(u),
        Err(_) => format!("{DEFAULT_CONFIG}{NO_URL}"),
    };
    if let Some(ref emb) = embeddings_choice {
        body.push_str(&crate::commands::embeddings::render_embeddings_toml(emb));
    }
    if let Err(e) = write_private(&target, &body) {
        return CommandResult::fail(vec![format!("could not write {target}: {e}")]);
    }
    out.push(wrote_line(&target));
    if let Some(ref choice) = provider_choice {
        match write_worker_config_preserving(
            &sys.home,
            DEFAULT_LISTEN_PORT,
            Some(choice),
            harness_model.as_deref(),
            None,
            None,
        ) {
            Ok((wp, kept)) => {
                out.push(wrote_line(&wp));
                out.extend(kept);
            }
            Err(e) => return CommandResult::fail(vec![e]),
        }
        out.extend(provider_note(choice, sys));
    } else {
        match ensure_worker_config_with(
            &sys.home,
            DEFAULT_LISTEN_PORT,
            &WorkerProviderChoice::Passthrough,
            force,
        ) {
            Ok(Some((wp, kept))) => {
                out.push(wrote_line(&wp));
                out.extend(kept);
            }
            Ok(None) => {}
            Err(e) => return CommandResult::fail(vec![e]),
        }
        if worker_is_passthrough(&sys.home) {
            out.push(PASSTHROUGH_WARNING.to_owned());
        }
    }
    if connect {
        connect_local_harnesses(DEFAULT_LISTEN_PORT, no_instructions, sys, &mut out);
    }
    if crate::cloud::active(&sys.home).is_some() {
        out.push(STILL_CLOUD.to_owned());
    }
    if let Some(ref emb) = embeddings_choice {
        out.extend(crate::commands::embeddings::choice_status(emb, ask).await);
    }
    match url {
        Ok(_) => out.push(
            "next: edit config.toml if needed, then run `superaligned start` or `superaligned start --here`"
                .to_owned(),
        ),
        Err(e) => {
            out.push(format!("no local database: {e}"));
            out.push(format!(
                "next: set database_url in {target} to a PostgreSQL URL"
            ));
        }
    }
    CommandResult::ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;

    #[test]
    fn docker_names_move_only_a_legacy_container_dsn() {
        let pw = "p4ss";
        let legacy = format!("postgres://bfm:{pw}@127.0.0.1:{PORT}/bfm");
        assert_eq!(
            docker_names(&legacy, LEGACY_NAME),
            Some(format!("postgres://memory:{pw}@127.0.0.1:{PORT}/bfm"))
        );
        assert_eq!(
            docker_names(&legacy, DB_NAME),
            Some(format!(
                "postgres://memory:{pw}@127.0.0.1:{PORT}/superaligned"
            ))
        );
        let mid = format!("postgres://memory:{pw}@127.0.0.1:{PORT}/bfm?sslmode=disable");
        assert_eq!(
            docker_names(&mid, DB_NAME),
            Some(format!(
                "postgres://memory:{pw}@127.0.0.1:{PORT}/superaligned?sslmode=disable"
            ))
        );
        assert_eq!(
            docker_names(
                &format!("postgres://bfm:{pw}@127.0.0.1:{PORT}/superaligned"),
                DB_NAME
            ),
            Some(format!(
                "postgres://memory:{pw}@127.0.0.1:{PORT}/superaligned"
            ))
        );
        for other in [
            format!("postgres://memory:{pw}@127.0.0.1:{PORT}/superaligned"),
            format!("postgres://bfm:{pw}@127.0.0.1:5432/bfm"),
            format!("postgres://bfm:{pw}@db.example.com:{PORT}/bfm"),
            format!("postgres://bfm:{pw}@127.0.0.1:{PORT}/custom"),
            format!("postgres://alice:{pw}@127.0.0.1:{PORT}/bfm"),
        ] {
            assert_eq!(docker_names(&other, DB_NAME), None, "{other}");
        }
    }

    #[tokio::test]
    async fn init_refuses_mutually_exclusive_docker_and_database_url() {
        let sys = Sys {
            home: "/tmp".to_owned(),
            cwd: "/tmp".to_owned(),
            env: superaligned_engine::core::compat::Env::new(),
        };
        let argv = vec![
            "--docker".to_owned(),
            "--database-url".to_owned(),
            "postgres://u@127.0.0.1:5432/superaligned".to_owned(),
        ];
        let res = run_init(&argv, None, &sys).await;
        assert_eq!(res.exit_code, 1);
        assert!(
            res.err
                .iter()
                .any(|l| l.contains("--docker and --database-url cannot be used together")),
            "{:?}",
            res.err
        );
    }

    #[tokio::test]
    async fn init_yes_keeps_existing_config_and_refuses_removed_path_flag() {
        let dir = std::env::temp_dir().join(format!(
            "sa-init-idempotent-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cfg_path = dir.join("superaligned.toml");
        let original =
            "listen_port = 8787\ndatabase_url = \"postgres://u@127.0.0.1:5432/superaligned\"\n";
        std::fs::write(&cfg_path, original).unwrap_or_else(|e| panic!("{e}"));
        let target = cfg_path.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        env.insert("SUPERALIGNED_NO_PROMPT".to_owned(), "1".to_owned());
        let sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env,
        };

        let kept = run_init(&["--yes".to_owned()], Some(&target), &sys).await;
        assert_eq!(kept.exit_code, 0, "{:?}", kept.err);
        assert_eq!(kept.out[0], format!("keeping existing {target}"));
        assert!(
            kept.out.iter().any(|l| l == PASSTHROUGH_WARNING),
            "{:?}",
            kept.out
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap_or_default(),
            original
        );
        let worker_cfg = crate::harness::aclp::worker_config_path(&sys.home);
        assert!(worker_cfg.exists(), "init --yes should create worker.toml");
        let worker_raw = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert_eq!(
            worker_raw,
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 8788\ndefault_graph = \"default\"\nprovider = \"passthrough\"\n"
        );

        let custom_worker = "server_url = \"http://127.0.0.1:8787\"\naclp_port = 9999\ndefault_graph = \"ops\"\nprovider = \"codex\"\n";
        std::fs::write(&worker_cfg, custom_worker).unwrap_or_else(|e| panic!("{e}"));
        let kept_again = run_init(&["--yes".to_owned()], Some(&target), &sys).await;
        assert_eq!(kept_again.exit_code, 0, "{:?}", kept_again.err);
        assert_eq!(kept_again.out, vec![format!("keeping existing {target}")]);
        assert_eq!(
            std::fs::read_to_string(&worker_cfg).unwrap_or_default(),
            custom_worker
        );

        let forced = run_init(
            &[
                "--force".to_owned(),
                "--database-url".to_owned(),
                "postgres://u@127.0.0.1:5432/superaligned".to_owned(),
            ],
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(forced.exit_code, 0, "{:?}", forced.err);
        assert_eq!(
            std::fs::read_to_string(&worker_cfg).unwrap_or_default(),
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 8788\ndefault_graph = \"default\"\nprovider = \"passthrough\"\n"
        );

        let refused = run_init(&[], Some(&target), &sys).await;
        assert_eq!(refused.exit_code, 1);
        assert!(
            refused
                .err
                .iter()
                .any(|l| l.contains("already exists; pass --force to overwrite")),
            "{:?}",
            refused.err
        );

        let removed = run_init(&["--path".to_owned(), target], None, &sys).await;
        assert_eq!(removed.exit_code, 1);
        assert!(
            removed
                .err
                .iter()
                .any(|l| l.contains("unknown flag: --path")),
            "{:?}",
            removed.err
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_provider_flags_render_openai_and_harness_configs_and_validate_inputs() {
        let dir = std::env::temp_dir().join(format!(
            "sa-init-provider-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cfg_path = dir.join("superaligned.toml");
        let target = cfg_path.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        env.insert("SUPERALIGNED_NO_PROMPT".to_owned(), "1".to_owned());
        let sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env,
        };

        let ok = run_init(
            &strs(&[
                "--database-url",
                "postgres://u@127.0.0.1:5432/superaligned",
                "--provider",
                "openai",
                "--llm-base-url",
                "https://openrouter.ai/api/v1",
                "--llm-model",
                "openai/gpt-4.1-mini",
                "--llm-api-key",
                "sk-or-test",
            ]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(ok.exit_code, 0, "{:?}", ok.err);
        assert!(!ok.out.iter().any(|l| l == PASSTHROUGH_WARNING));
        let worker_cfg = crate::harness::aclp::worker_config_path(&sys.home);
        let raw = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert!(raw.contains("provider = \"openai\""), "{raw}");
        assert!(
            raw.contains("llm_base_url = \"https://openrouter.ai/api/v1\""),
            "{raw}"
        );
        assert!(raw.contains("llm_model = \"openai/gpt-4.1-mini\""), "{raw}");
        assert!(raw.contains("llm_api_key = \"sk-or-test\""), "{raw}");

        let with_routes = format!(
            "{raw}\naclp_token = \"tok-1\"\n\n[workspace_graphs]\n\"/tmp/a\" = \"work\"\n\n[agent_graphs]\n\"main\" = \"personal\"\n"
        );
        std::fs::write(&worker_cfg, with_routes).unwrap_or_else(|e| panic!("{e}"));

        let harness = run_init(
            &strs(&["--yes", "--provider", "claude-code"]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(harness.exit_code, 0, "{:?}", harness.err);
        let raw2 = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert!(raw2.contains("provider = \"claude-code\""), "{raw2}");
        assert!(!raw2.contains("llm_base_url"), "{raw2}");
        assert!(!raw2.contains("llm_api_key"), "{raw2}");
        assert!(raw2.contains("aclp_token = \"tok-1\""), "{raw2}");
        assert!(raw2.contains("[workspace_graphs]"), "{raw2}");
        assert!(raw2.contains("[agent_graphs]"), "{raw2}");

        let bad = run_init(
            &strs(&["--yes", "--provider", "openai"]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("--llm-base-url"), "{:?}", bad.err);

        let bad_provider = run_init(
            &strs(&["--yes", "--provider", "bogus"]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(bad_provider.exit_code, 1);
        assert!(
            bad_provider.err[0].contains("unknown --provider"),
            "{:?}",
            bad_provider.err
        );

        for (raw_alias, canonical, bin) in [
            ("agy", "antigravity", "agy"),
            ("antigravity", "antigravity", "agy"),
            ("pi", "pi", "pi"),
            ("pi-coding-agent", "pi", "pi"),
            ("plasma", "plasma", "plasma"),
            ("cursor", "cursor", "agent"),
            ("agent", "cursor", "agent"),
            ("amp", "amp", "amp"),
            ("goose", "goose", "goose"),
            ("copilot", "copilot", "copilot"),
        ] {
            assert_eq!(
                parse_worker_harness_provider(raw_alias),
                Some((canonical, bin))
            );
            assert_eq!(
                WorkerProviderChoice::from_flags(Some(raw_alias), None, None, None),
                Ok(Some(WorkerProviderChoice::Harness(canonical.to_owned())))
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_keeps_a_saved_key_that_leaves_the_worker_config() {
        let dir = std::env::temp_dir().join(format!("sa-keep-key-{}", uuid::Uuid::new_v4()));
        let sys = Sys {
            cwd: dir.to_string_lossy().into_owned(),
            home: dir.to_string_lossy().into_owned(),
            env: superaligned_engine::core::compat::Env::new(),
        };
        let path = crate::harness::aclp::worker_config_path(&sys.home);
        let parent = path.parent().unwrap_or(&dir);
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        let target = dir.join("config.toml").to_string_lossy().into_owned();
        std::fs::write(&target, render_config("postgres://u@127.0.0.1:5432/m"))
            .unwrap_or_else(|e| panic!("{e}"));
        let bak = |suffix: &str| format!("{}.memory-bak{suffix}", path.display());
        let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
        let saved = |key: &str| {
            format!(
                "provider = \"openai\"\nllm_base_url = \"https://ai.example/v1\"\nllm_model = \"m\"\nllm_api_key = \"{key}\"\n\n[curator]\napi_key = \"sk-helper\"\n"
            )
        };
        let openai = [
            "--yes",
            "--provider",
            "openai",
            "--llm-base-url",
            "https://ai.example/v1",
            "--llm-model",
            "m2",
        ];
        let with_key = [&openai[..], &["--llm-api-key", "sk-one"]].concat();
        let passthrough = ["--yes", "--provider", "passthrough"];
        let forced = [
            "--yes",
            "--force",
            "--database-url",
            "postgres://u@127.0.0.1:5432/m",
        ];
        let first = saved("sk-one");
        let second = saved("sk-two");
        let no_key = first.replace("llm_api_key = \"sk-one\"\n", "");
        for (before, args, kept) in [
            (&no_key, &passthrough[..], None),
            (&first, &with_key[..], None),
            (&first, &["--yes"][..], None),
            (&first, &passthrough[..], Some("")),
            (&first, &["--yes", "--provider", "codex"][..], Some("")),
            (&first, &openai[..], Some("")),
            (&second, &passthrough[..], Some("-2")),
            (&no_key, &forced[..], Some("-3")),
        ] {
            std::fs::write(&path, before).unwrap_or_else(|e| panic!("{e}"));
            let res = run_init(&strs(args), Some(&target), &sys).await;
            assert_eq!(res.exit_code, 0, "{args:?}: {:?}", res.err);
            let notes: Vec<&String> = res
                .out
                .iter()
                .filter(|l| l.contains(".memory-bak"))
                .collect();
            let Some(suffix) = kept else {
                assert!(notes.is_empty(), "{args:?}: {notes:?}");
                assert!(!Path::new(&bak("")).exists(), "{args:?}");
                continue;
            };
            let file = bak(suffix);
            assert_eq!(notes.len(), 1, "{args:?}: {:?}", res.out);
            assert!(notes[0].contains(&file), "{args:?}: {notes:?}");
            assert_eq!(&read(&file), before, "{args:?}");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(&file).map(|m| m.permissions().mode() & 0o777);
                assert_eq!(mode.ok(), Some(0o600));
            }
            if suffix == "-2" {
                assert_eq!(read(&bak("")), first);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_the_harness_drops_the_path_of_the_old_one() {
        let dir = std::env::temp_dir().join(format!("sa-harness-bin-{}", uuid::Uuid::new_v4()));
        let home = dir.to_string_lossy().into_owned();
        let path = crate::harness::aclp::worker_config_path(&home);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("{e}"));
        }
        for (before, next, kept) in [
            ("provider = \"claude-code\"\n", "codex", false),
            ("provider = \"claude-code\"\n", "claude-code", true),
            ("provider = \"claude\"\n", "claude-code", true),
            ("", "codex", true),
        ] {
            let raw = format!("{before}harness_bin = \"/opt/bin/agent\"\n");
            std::fs::write(&path, raw).unwrap_or_else(|e| panic!("{e}"));
            let choice = WorkerProviderChoice::Harness(next.to_owned());
            write_worker_config_preserving(&home, PORT, Some(&choice), None, None, None)
                .unwrap_or_else(|e| panic!("{e}"));
            let saved = std::fs::read_to_string(&path).unwrap_or_default();
            assert_eq!(
                saved.contains("harness_bin"),
                kept,
                "{before} to {next}: {saved}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cloud_init_saves_cloud_profile_and_worker_config_without_local_postgres() {
        let dir = std::env::temp_dir().join(format!(
            "sa-cloud-init-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        let sys = Sys {
            cwd: h.clone(),
            home: h,
            env: superaligned_engine::core::compat::Env::new(),
        };
        let stub = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                return (
                    200,
                    serde_json::json!({
                        "user": { "id": "u1", "email": "cloud@example.com", "name": "Cloud" }
                    })
                    .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let res = run_init(
            &strs(&[
                "--cloud",
                "--url",
                &stub.url,
                "--token",
                "sa_pat_init_123",
                "--provider",
                "openai",
                "--llm-base-url",
                "https://api.openai.com/v1",
                "--llm-model",
                "gpt-4.1-mini",
                "--llm-api-key",
                "sk-test",
                "--no-service",
                "--no-connect",
            ]),
            None,
            &sys,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        assert!(!dir.join(".superaligned/superaligned.toml").exists());
        let saved_cloud = crate::cloud::load(&sys.home).unwrap_or_else(|| panic!("missing cloud"));
        assert_eq!(saved_cloud.url, stub.url);
        assert_eq!(saved_cloud.token, "sa_pat_init_123");
        let worker_raw =
            std::fs::read_to_string(crate::harness::aclp::worker_config_path(&sys.home))
                .unwrap_or_default();
        assert!(worker_raw.contains(&stub.url), "{worker_raw}");
        assert!(worker_raw.contains("provider = \"openai\""), "{worker_raw}");
        assert!(
            worker_raw.contains("llm_model = \"gpt-4.1-mini\""),
            "{worker_raw}"
        );

        let args = [
            "--cloud",
            "--yes",
            "--provider",
            "passthrough",
            "--no-service",
            "--no-connect",
        ];
        let res = run_init(&strs(&args), None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let bak = format!(
            "{}.memory-bak",
            crate::harness::aclp::worker_config_path(&sys.home).display()
        );
        assert_eq!(std::fs::read_to_string(&bak).ok(), Some(worker_raw));
        assert!(res.out.iter().any(|l| l.contains(&bak)), "{:?}", res.out);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cloud_learning_needs_cloud_mode_and_the_choice_outlives_it() {
        use std::sync::{Arc, Mutex, PoisonError};

        use crate::commands::auth::{run_logout, run_status};
        use crate::commands::use_mode::run_use;
        use crate::commands::worker::{UNTIL_FIXED, load_worker_config_summary_for, run_worker};

        let dir = std::env::temp_dir().join(format!("sa-cloud-learn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(".superaligned")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            dir.join(".superaligned/config.toml"),
            "database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = 18790\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        let sys = Sys {
            cwd: h.clone(),
            home: h,
            env: superaligned_engine::core::compat::Env::new(),
        };
        let version = Arc::new(Mutex::new("0.6.31"));
        let running = Arc::clone(&version);
        let set_version = |v| *version.lock().unwrap_or_else(PoisonError::into_inner) = v;
        let stub = crate::commands::test_http::serve(move |req| {
            if req.starts_with("GET /healthz ") {
                let v = *running.lock().unwrap_or_else(PoisonError::into_inner);
                return (200, format!(r#"{{"ok":true,"version":"{v}"}}"#));
            }
            if req.starts_with("GET /api/cloud/v1/me ") {
                return (200, r#"{"user":{"id":"u1"}}"#.to_owned());
            }
            if req.starts_with("GET /v1/learning ") {
                let doc = serde_json::json!({
                    "state": "off", "provider": null, "model": null,
                    "message": "Connect an AI provider to start learning.",
                    "waiting": 0, "failed": 0, "last_learned_at": null,
                });
                return (200, doc.to_string());
            }
            (404, "{}".to_owned())
        })
        .await;

        let local = run_init(&strs(&["--yes", "--provider", "cloud"]), None, &sys).await;
        assert_eq!(local.exit_code, 1);
        assert!(local.err[0].contains("superaligned init --cloud --provider cloud"));
        let setup = strs(&["setup", "--provider", "cloud"]);
        let refused = run_worker(&setup, None, &sys).await;
        assert_eq!(refused.exit_code, 1);
        assert!(refused.err[0].contains("superaligned login"));
        let toml = crate::harness::aclp::worker_config_path(&sys.home);
        assert!(!toml.exists());
        let port = url::Url::parse(&stub.url).ok().and_then(|u| u.port());
        let before = format!(
            "aclp_port = {}\nprovider = \"codex\"\n",
            port.unwrap_or_default()
        );
        std::fs::write(&toml, &before).unwrap_or_else(|e| panic!("{e}"));

        let args = [
            "--cloud",
            "--url",
            &stub.url,
            "--token",
            "sa_pat_1",
            "--provider",
            "cloud",
            "--no-service",
            "--no-connect",
        ];
        let old = run_init(&strs(&args), None, &sys).await;
        assert_eq!(old.exit_code, 1);
        assert!(old.err[0].contains("0.6.31"), "{:?}", old.err);
        assert!(crate::cloud::load(&sys.home).is_some_and(|p| !p.active));
        assert_eq!(std::fs::read_to_string(&toml).ok(), Some(before));

        set_version("0.6.32");
        let res = run_init(&strs(&args), None, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let shown = res.out.join("\n");
        assert!(shown.contains("Connect an AI provider to start learning."));
        assert!(shown.contains(&format!("{}/settings/inference", stub.url)));
        let cfg = || load_worker_config_summary_for(&sys).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(cfg().provider, "cloud");
        assert_eq!(cfg().server_url, stub.url);
        let accepted = run_worker(&setup, None, &sys).await;
        assert_eq!(accepted.exit_code, 0, "{:?}", accepted.err);
        for shown in [shown, accepted.out.join("\n")] {
            assert!(shown.contains(UNTIL_FIXED), "{shown}");
        }
        set_version("0.6.31");
        let old = run_worker(&setup, None, &sys).await;
        assert_eq!(old.exit_code, 1);
        assert!(old.err[0].contains("0.6.31"), "{:?}", old.err);

        let to_local = run_use(&strs(&["local"]), None, &sys).await;
        assert_eq!(to_local.exit_code, 0, "{:?}", to_local.err);
        let about = |l: &&String| l.contains("superaligned config learning");
        assert_eq!(to_local.out.iter().filter(about).count(), 1);
        assert_eq!(cfg().provider, "cloud");
        assert_eq!(cfg().server_url, "http://127.0.0.1:18790");
        let json_of = |res: &CommandResult| {
            serde_json::from_str::<serde_json::Value>(&res.out.join("\n")).unwrap_or_default()
        };
        let again = json_of(&run_use(&strs(&["local", "--json"]), None, &sys).await);
        let off = again["learning_off"].as_str().unwrap_or_default();
        assert!(off.contains("superaligned config learning"), "{again}");
        let status = json_of(&run_status(&strs(&["--json"]), None, &sys).await);
        assert_eq!(status["learning"]["state"], "off");
        assert!(off.contains(status["learning"]["problem"].as_str().unwrap_or("none")));
        assert!(off.contains(status["learning"]["fix"].as_str().unwrap_or("none")));
        let refused = run_worker(&setup, None, &sys).await;
        assert_eq!(refused.exit_code, 1);

        let to_cloud = run_use(&strs(&["cloud"]), None, &sys).await;
        assert_eq!(to_cloud.exit_code, 0, "{:?}", to_cloud.err);
        assert_eq!(cfg().provider, "cloud");
        assert_eq!(cfg().server_url, stub.url);

        run_logout(&[], &sys).await;
        assert!(crate::cloud::load(&sys.home).is_none());
        assert_eq!(cfg().provider, "cloud");
        assert_eq!(cfg().server_url, "http://127.0.0.1:18790");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_cloud_provider_prefers_first_found_harness() {
        assert_eq!(
            default_cloud_provider(&[("claude-code", false), ("codex", true), ("opencode", true)]),
            WorkerProviderChoice::Harness("codex".to_owned())
        );
        assert_eq!(
            default_cloud_provider(&[("claude-code", false), ("codex", false)]),
            WorkerProviderChoice::Passthrough
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cloud_init_defaults_to_detected_harness() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "sa-cloud-init-detect-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let bin_dir = dir.join(".local").join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        let bin = bin_dir.join("claude");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));
        let h = dir.to_string_lossy().into_owned();
        let sys = Sys {
            cwd: h.clone(),
            home: h,
            env: superaligned_engine::core::compat::Env::new(),
        };
        let stub = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                return (
                    200,
                    serde_json::json!({
                        "user": { "id": "u1", "email": "cloud@example.com", "name": "Cloud" }
                    })
                    .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let res = run_init(
            &strs(&[
                "--cloud",
                "--url",
                &stub.url,
                "--token",
                "sa_pat_init_123",
                "--no-service",
                "--no-connect",
            ]),
            None,
            &sys,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);
        let worker_raw =
            std::fs::read_to_string(crate::harness::aclp::worker_config_path(&sys.home))
                .unwrap_or_default();
        assert!(
            worker_raw.contains("provider = \"claude-code\""),
            "{worker_raw}"
        );
        assert!(!res.out.iter().any(|l| l == PASSTHROUGH_WARNING));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_rejects_conflicting_connect_flags() {
        let sys = Sys {
            home: "/tmp".to_owned(),
            cwd: "/tmp".to_owned(),
            env: superaligned_engine::core::compat::Env::new(),
        };
        let res = run_init(&strs(&["--connect", "--no-connect"]), None, &sys).await;
        assert_eq!(res.exit_code, 1);
        assert!(
            res.err
                .iter()
                .any(|l| l.contains("--connect and --no-connect cannot be used together")),
            "{:?}",
            res.err
        );
    }

    #[tokio::test]
    async fn cloud_init_names_the_migrate_command_only_when_this_computer_has_memories() {
        let cloud_stub = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                return (
                    200,
                    serde_json::json!({
                        "user": { "id": "u1", "email": "cloud@example.com", "name": "Cloud" }
                    })
                    .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let local_non_empty = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /v1/graphs/default/stats ") {
                return (
                    200,
                    serde_json::json!({ "nodes": 12, "edges": 4 }).to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let local_empty = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /v1/graphs/default/stats ") {
                return (
                    200,
                    serde_json::json!({ "nodes": 0, "edges": 0 }).to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let port_of = |url: &str| -> u16 {
            url.rsplit(':')
                .next()
                .and_then(|p| p.parse().ok())
                .unwrap_or(8787)
        };

        for (tag, local_url, expect_hint) in [
            ("non-empty", &local_non_empty.url, true),
            ("empty", &local_empty.url, false),
        ] {
            let dir = std::env::temp_dir().join(format!(
                "sa-cloud-hint-{tag}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let cfg_dir = dir.join(".superaligned");
            std::fs::create_dir_all(&cfg_dir).unwrap_or_else(|e| panic!("{e}"));
            let port = port_of(local_url);
            let cfg_toml = format!(
                "listen_port = {port}\ndatabase_url = \"postgres://postgres@127.0.0.1:5432/superaligned\"\n"
            );
            std::fs::write(cfg_dir.join("config.toml"), cfg_toml).unwrap_or_else(|e| panic!("{e}"));

            let h = dir.to_string_lossy().into_owned();
            let sys = Sys {
                cwd: h.clone(),
                home: h,
                env: superaligned_engine::core::compat::Env::new(),
            };

            let res = run_init(
                &strs(&[
                    "--cloud",
                    "--url",
                    &cloud_stub.url,
                    "--token",
                    "sa_pat_hint_123",
                    "--no-service",
                    "--no-connect",
                ]),
                None,
                &sys,
            )
            .await;
            assert_eq!(res.exit_code, 0, "{:?}", res.err);

            let joined = res.out.join("\n");
            assert_eq!(
                joined.contains("12 memories")
                    && joined.contains("`superaligned use cloud --copy`"),
                expect_hint,
                "{joined}"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cloud_init_without_worker_service_connects_mcp_only_and_skips_aclp_hooks() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "sa-cloud-nosvc-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        let cursor_bin = bin_dir.join("cursor");
        std::fs::write(&cursor_bin, "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::set_permissions(&cursor_bin, std::fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|e| panic!("{e}"));

        let h = dir.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        env.insert("PATH".to_owned(), bin_dir.to_string_lossy().into_owned());
        let sys = Sys {
            cwd: h.clone(),
            home: h,
            env,
        };

        let stub = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /api/cloud/v1/me ") {
                return (
                    200,
                    serde_json::json!({
                        "user": { "id": "u1", "email": "cloud@example.com", "name": "Cloud" }
                    })
                    .to_string(),
                );
            }
            (404, "{}".to_owned())
        })
        .await;

        let mut setup = CloudSetup {
            url: Some(stub.url.clone()),
            token: Some("sa_pat_nosvc_123".to_owned()),
            no_instructions: true,
            ..CloudSetup::default()
        };

        let res = run_cloud_init(&setup, false, &sys).await;
        assert_eq!(res.exit_code, 0, "{:?}", res.err);

        let joined = res.out.join("\n");
        assert!(joined.contains("superaligned-worker"), "{joined}");
        assert!(joined.contains("superaligned connect --all"), "{joined}");

        let cursor_mcp = dir.join(".cursor").join("mcp.json");
        assert!(cursor_mcp.exists(), "expected MCP config at {cursor_mcp:?}");
        let cursor_hooks = dir.join(".cursor").join("hooks.json");
        assert!(
            !cursor_hooks.exists(),
            "unexpected ACLP hook file at {cursor_hooks:?}"
        );

        setup.no_service = true;
        let skipped = run_cloud_init(&setup, true, &sys).await;
        assert_eq!(skipped.exit_code, 0, "{:?}", skipped.err);
        assert!(!skipped.out.join("\n").contains("worker service"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_provider_shortcuts_cover_anthropic_gemini_api_local_llms_and_harnesses() {
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("anthropic"), None, None, Some("sk-ant-1")),
            Ok(Some(WorkerProviderChoice::Anthropic {
                base_url: ANTHROPIC_BASE_URL.to_owned(),
                model: ANTHROPIC_DEFAULT_MODEL.to_owned(),
                api_key: Some("sk-ant-1".to_owned()),
            }))
        );
        assert_eq!(
            WorkerProviderChoice::from_flags(
                Some("claude-api"),
                Some("https://proxy.example"),
                Some("claude-sonnet-4-6"),
                None,
            ),
            Ok(Some(WorkerProviderChoice::Anthropic {
                base_url: "https://proxy.example".to_owned(),
                model: "claude-sonnet-4-6".to_owned(),
                api_key: None,
            }))
        );
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("gemini-api"), None, None, Some("g-key")),
            Ok(Some(WorkerProviderChoice::OpenAi {
                base_url: GEMINI_API_BASE_URL.to_owned(),
                model: GEMINI_API_DEFAULT_MODEL.to_owned(),
                api_key: Some("g-key".to_owned()),
            }))
        );
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("openrouter"), None, None, Some("or-key")),
            Ok(Some(WorkerProviderChoice::OpenAi {
                base_url: OPENROUTER_BASE_URL.to_owned(),
                model: OPENROUTER_DEFAULT_MODEL.to_owned(),
                api_key: Some("or-key".to_owned()),
            }))
        );
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("ollama"), None, None, None),
            Ok(Some(WorkerProviderChoice::OpenAi {
                base_url: OLLAMA_BASE_URL.to_owned(),
                model: OLLAMA_DEFAULT_MODEL.to_owned(),
                api_key: None,
            }))
        );
        for alias in ["lm-studio", "lmstudio"] {
            assert_eq!(
                WorkerProviderChoice::from_flags(Some(alias), None, Some("qwen3:8b"), None),
                Ok(Some(WorkerProviderChoice::OpenAi {
                    base_url: LM_STUDIO_BASE_URL.to_owned(),
                    model: "qwen3:8b".to_owned(),
                    api_key: None,
                }))
            );
        }
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("pi"), None, None, None),
            Ok(Some(WorkerProviderChoice::Harness("pi".to_owned())))
        );
        assert_eq!(
            WorkerProviderChoice::from_flags(Some("passthrough"), None, None, None),
            Ok(Some(WorkerProviderChoice::Passthrough))
        );

        let dir = std::env::temp_dir().join(format!(
            "sa-init-shortcuts-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cfg_path = dir.join("superaligned.toml");
        let target = cfg_path.to_string_lossy().into_owned();
        let mut env = superaligned_engine::core::compat::Env::new();
        env.insert("SUPERALIGNED_NO_PROMPT".to_owned(), "1".to_owned());
        let sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env,
        };
        let worker_cfg = crate::harness::aclp::worker_config_path(&sys.home);

        let r_ant = run_init(
            &strs(&[
                "--database-url",
                "postgres://u@127.0.0.1:5432/superaligned",
                "--provider",
                "claude-api",
                "--llm-api-key",
                "sk-ant-secret",
            ]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(r_ant.exit_code, 0, "{:?}", r_ant.err);
        let raw_ant = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert!(raw_ant.contains("provider = \"anthropic\""), "{raw_ant}");
        assert!(
            raw_ant.contains(&format!("llm_base_url = \"{ANTHROPIC_BASE_URL}\"")),
            "{raw_ant}"
        );
        assert!(
            raw_ant.contains(&format!("llm_model = \"{ANTHROPIC_DEFAULT_MODEL}\"")),
            "{raw_ant}"
        );
        assert!(
            raw_ant.contains("llm_api_key = \"sk-ant-secret\""),
            "{raw_ant}"
        );

        let removed = run_init(
            &strs(&["--yes", "--provider", "chatgpt"]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(removed.exit_code, 1);
        assert!(removed.err[0].contains("use --provider codex"));
        let kept = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert_eq!(kept, raw_ant);

        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let codex = bin.join("codex");
            std::fs::write(&codex, "#!/bin/sh\nexit 1\n").unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let mut signed_out = sys.clone();
        signed_out
            .env
            .insert("PATH".to_owned(), bin.to_string_lossy().into_owned());
        let r_codex = run_init(
            &strs(&["--yes", "--provider", "codex"]),
            Some(&target),
            &signed_out,
        )
        .await;
        assert_eq!(r_codex.exit_code, 0, "{:?}", r_codex.err);
        #[cfg(unix)]
        assert!(r_codex.out.iter().any(|l| l.contains("run `codex login`")));
        let raw_codex = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert!(raw_codex.contains("provider = \"codex\""), "{raw_codex}");
        assert!(!raw_codex.contains("llm_api_key"), "{raw_codex}");

        let r_gem = run_init(
            &strs(&["--yes", "--provider", "gemini-api"]),
            Some(&target),
            &sys,
        )
        .await;
        assert_eq!(r_gem.exit_code, 0, "{:?}", r_gem.err);
        let raw_gem = std::fs::read_to_string(&worker_cfg).unwrap_or_default();
        assert!(raw_gem.contains("provider = \"openai\""), "{raw_gem}");
        assert!(
            raw_gem.contains(&format!("llm_base_url = \"{GEMINI_API_BASE_URL}\"")),
            "{raw_gem}"
        );
        assert!(
            raw_gem.contains(&format!("llm_model = \"{GEMINI_API_DEFAULT_MODEL}\"")),
            "{raw_gem}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
