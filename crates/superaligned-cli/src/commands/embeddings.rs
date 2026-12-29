use std::path::Path;
use std::time::Duration;

use rprompts::{LiveTerminal, PromptError, TerminalIo, confirm, spinner};
use serde_json::{Value, json};
use superaligned_engine::core::compat::Env;
use superaligned_engine::service::config::{
    Config, DEFAULT_LOCAL_TIMEOUT_MS, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OLLAMA_MODEL,
    DEFAULT_REMOTE_TIMEOUT_MS, EmbeddingMode, default_min_cosine_for, load_config_file,
    read_config_path,
};
use toml_edit::{DocumentMut, Item, Table};

use crate::args::{has, last_of, parse_long};
use crate::cloud::Bearer;
use crate::commands::init::listen_port_from_config;
use crate::commands::service;
use crate::commands::tool::token_of;
use crate::harness::settings::read_settings;
use crate::http::{client as http_client, failure_text};
use crate::install_paths::{default_url, normalize_server_url};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const API_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_OLLAMA_MODEL_DOWNLOAD: &str = "639 MB";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum EmbeddingsChoice {
    #[default]
    Off,
    Ollama {
        base_url: String,
        model: String,
        dimensions: Option<usize>,
    },
    OpenAi {
        base_url: String,
        model: String,
        dimensions: Option<usize>,
        api_key: Option<String>,
    },
}

impl EmbeddingsChoice {
    pub fn from_flags(
        mode: Option<&str>,
        base_url: Option<&str>,
        model: Option<&str>,
        dimensions: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let any_extra =
            base_url.is_some() || model.is_some() || dimensions.is_some() || api_key.is_some();
        let Some(raw_mode) = mode else {
            if any_extra {
                return Err(
                    "--embeddings-url/--embeddings-model/--embeddings-dimensions/--embeddings-api-key require --embeddings <off|ollama|openai>"
                        .to_owned(),
                );
            }
            return Ok(None);
        };
        let dims = match dimensions {
            None => None,
            Some(raw) => {
                let n: usize = raw
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid --embeddings-dimensions {raw:?}"))?;
                if !(16..=4096).contains(&n) {
                    return Err("--embeddings-dimensions must be between 16 and 4096".to_owned());
                }
                Some(n)
            }
        };
        let normalized_mode = raw_mode.trim().to_ascii_lowercase();
        match normalized_mode.as_str() {
            "off" | "none" | "false" => Ok(Some(Self::Off)),
            "ollama" => {
                let url = base_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_OLLAMA_BASE_URL);
                validate_http_url("--embeddings-url", url)?;
                let m = model
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_OLLAMA_MODEL);
                Ok(Some(Self::Ollama {
                    base_url: url.to_owned(),
                    model: m.to_owned(),
                    dimensions: dims,
                }))
            }
            "openai" => {
                let url = base_url
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "--embeddings openai requires --embeddings-url <http(s)://...>".to_owned()
                    })?;
                validate_http_url("--embeddings-url", url)?;
                let m = model
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "--embeddings openai requires --embeddings-model <name>".to_owned()
                    })?;
                Ok(Some(Self::OpenAi {
                    base_url: url.to_owned(),
                    model: m.to_owned(),
                    dimensions: dims,
                    api_key: api_key
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                }))
            }
            other => Err(format!(
                "invalid --embeddings mode {other:?}; expected off, ollama, or openai"
            )),
        }
    }
}

fn validate_http_url(flag: &str, raw: &str) -> Result<(), String> {
    let parsed = url::Url::parse(raw).map_err(|e| format!("{flag}: invalid URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!("{flag}: must use http or https with a host"));
    }
    Ok(())
}

pub fn render_embeddings_toml(choice: &EmbeddingsChoice) -> String {
    match choice {
        EmbeddingsChoice::Off => String::new(),
        EmbeddingsChoice::Ollama {
            base_url,
            model,
            dimensions,
        } => {
            let min_cos = default_min_cosine_for(EmbeddingMode::Ollama, model);
            let mut out = format!(
                "\n[embeddings]\nenabled = true\nmode = \"ollama\"\nbase_url = {}\nmodel = {}\nmin_cosine = {min_cos}\ntimeout_ms = {DEFAULT_LOCAL_TIMEOUT_MS}\n",
                toml_str(base_url),
                toml_str(model)
            );
            if let Some(d) = dimensions {
                out.push_str(&format!("dimensions = {d}\n"));
            }
            out
        }
        EmbeddingsChoice::OpenAi {
            base_url,
            model,
            dimensions,
            api_key,
        } => {
            let min_cos = default_min_cosine_for(EmbeddingMode::Openai, model);
            let mut out = format!(
                "\n[embeddings]\nenabled = true\nmode = \"openai\"\nbase_url = {}\nmodel = {}\nmin_cosine = {min_cos}\ntimeout_ms = {DEFAULT_REMOTE_TIMEOUT_MS}\n",
                toml_str(base_url),
                toml_str(model)
            );
            if let Some(d) = dimensions {
                out.push_str(&format!("dimensions = {d}\n"));
            }
            if let Some(key) = api_key {
                out.push_str(&format!("api_key = {}\n", toml_str(key)));
            }
            out
        }
    }
}

fn toml_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

pub fn apply_embeddings_to_doc(
    doc: &mut DocumentMut,
    choice: &EmbeddingsChoice,
    min_cosine: Option<f64>,
    timeout_ms: Option<u64>,
) -> Result<(), String> {
    let tbl = match doc.get_mut("embeddings") {
        Some(Item::Table(t)) => t,
        Some(_) => return Err("embeddings in config.toml is not a table".to_owned()),
        None => {
            doc["embeddings"] = Item::Table(Table::new());
            match doc.get_mut("embeddings") {
                Some(Item::Table(t)) => t,
                _ => return Err("could not create [embeddings] table".to_owned()),
            }
        }
    };
    match choice {
        EmbeddingsChoice::Off => {
            tbl.insert("enabled", toml_edit::value(false));
            tbl.insert("mode", toml_edit::value("off"));
            tbl.remove("api_key");
            tbl.remove("dimensions");
            tbl.remove("base_url");
            tbl.remove("model");
        }
        EmbeddingsChoice::Ollama {
            base_url,
            model,
            dimensions,
        } => {
            tbl.insert("enabled", toml_edit::value(true));
            tbl.insert("mode", toml_edit::value("ollama"));
            tbl.insert("base_url", toml_edit::value(base_url.as_str()));
            tbl.insert("model", toml_edit::value(model.as_str()));
            tbl.remove("api_key");
            if let Some(d) = dimensions {
                tbl.insert(
                    "dimensions",
                    toml_edit::value(i64::try_from(*d).unwrap_or(512)),
                );
            } else {
                tbl.remove("dimensions");
            }
        }
        EmbeddingsChoice::OpenAi {
            base_url,
            model,
            dimensions,
            api_key,
        } => {
            tbl.insert("enabled", toml_edit::value(true));
            tbl.insert("mode", toml_edit::value("openai"));
            tbl.insert("base_url", toml_edit::value(base_url.as_str()));
            tbl.insert("model", toml_edit::value(model.as_str()));
            if let Some(d) = dimensions {
                tbl.insert(
                    "dimensions",
                    toml_edit::value(i64::try_from(*d).unwrap_or(512)),
                );
            } else {
                tbl.remove("dimensions");
            }
            if let Some(k) = api_key {
                tbl.insert("api_key", toml_edit::value(k.as_str()));
            } else {
                tbl.remove("api_key");
            }
        }
    }
    if let Some(mc) = min_cosine {
        tbl.insert("min_cosine", toml_edit::value(mc));
    }
    if let Some(ms) = timeout_ms {
        tbl.insert(
            "timeout_ms",
            toml_edit::value(
                i64::try_from(ms)
                    .unwrap_or(i64::try_from(DEFAULT_LOCAL_TIMEOUT_MS).unwrap_or(20_000)),
            ),
        );
    } else if !matches!(choice, EmbeddingsChoice::Off) && tbl.get("timeout_ms").is_none() {
        let default_ms = match choice {
            EmbeddingsChoice::Ollama { .. } => DEFAULT_LOCAL_TIMEOUT_MS,
            EmbeddingsChoice::OpenAi { .. } => DEFAULT_REMOTE_TIMEOUT_MS,
            EmbeddingsChoice::Off => DEFAULT_LOCAL_TIMEOUT_MS,
        };
        tbl.insert(
            "timeout_ms",
            toml_edit::value(i64::try_from(default_ms).unwrap_or(20_000)),
        );
    }
    Ok(())
}

pub fn write_embeddings_to_config_file(
    config_path: &Path,
    choice: &EmbeddingsChoice,
    min_cosine: Option<f64>,
    timeout_ms: Option<u64>,
) -> Result<String, String> {
    let raw = std::fs::read_to_string(config_path)
        .map_err(|e| format!("could not read {}: {e}", config_path.display()))?;
    let mut doc: DocumentMut = raw
        .parse()
        .map_err(|e| format!("invalid TOML in {}: {e}", config_path.display()))?;
    apply_embeddings_to_doc(&mut doc, choice, min_cosine, timeout_ms)?;
    let mut body = doc.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let path_str = config_path.to_string_lossy().into_owned();
    write_private(&path_str, &body).map_err(|e| format!("could not write {path_str}: {e}"))?;
    Ok(path_str)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OllamaProbe {
    pub reachable: bool,
    pub models: Vec<String>,
}

fn ollama_root(base_url: &str) -> &str {
    let base = base_url.trim().trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base)
}

pub async fn probe_ollama(base_url: &str) -> OllamaProbe {
    let tags_url = format!("{}/api/tags", ollama_root(base_url));
    let Ok(client) = http_client() else {
        return OllamaProbe {
            reachable: false,
            models: Vec::new(),
        };
    };
    let Ok(resp) = client.get(&tags_url).timeout(PROBE_TIMEOUT).send().await else {
        return OllamaProbe {
            reachable: false,
            models: Vec::new(),
        };
    };
    if !resp.status().is_success() {
        return OllamaProbe {
            reachable: false,
            models: Vec::new(),
        };
    }
    let models = resp
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v.get("models").and_then(Value::as_array).cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|m| m.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    OllamaProbe {
        reachable: true,
        models,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OllamaState {
    Unreachable,
    ModelMissing,
    Ready,
}

pub async fn ollama_state(base_url: &str, model: &str) -> OllamaState {
    let probe = probe_ollama(base_url).await;
    let tagged = format!("{model}:");
    if !probe.reachable {
        OllamaState::Unreachable
    } else if probe
        .models
        .iter()
        .any(|m| m == model || m.starts_with(&tagged))
    {
        OllamaState::Ready
    } else {
        OllamaState::ModelMissing
    }
}

fn pull_step(model: &str) -> String {
    if model == DEFAULT_OLLAMA_MODEL {
        format!("`ollama pull {model}` ({DEFAULT_OLLAMA_MODEL_DOWNLOAD})")
    } else {
        format!("`ollama pull {model}`")
    }
}

pub fn ollama_status_line(state: OllamaState, base_url: &str, model: &str) -> String {
    match state {
        OllamaState::Unreachable => format!(
            "embeddings: not ready - no Ollama at {base_url}; start it or install it from ollama.com, then run {}",
            pull_step(model)
        ),
        OllamaState::ModelMissing => format!(
            "embeddings: not ready - model missing; run {}",
            pull_step(model)
        ),
        OllamaState::Ready => format!("embeddings: ready (ollama, {model})"),
    }
}

fn pull_question(model: &str) -> String {
    let size = if model == DEFAULT_OLLAMA_MODEL {
        DEFAULT_OLLAMA_MODEL_DOWNLOAD
    } else {
        "size unknown"
    };
    format!("Download {model}? ({size})")
}

fn prompt_pull<IO: TerminalIo + ?Sized>(io: &mut IO, model: &str) -> Result<bool, PromptError> {
    confirm(pull_question(model))
        .initial_value(false)
        .interact_with(io)
}

async fn pull_ollama_model(
    base_url: &str,
    model: &str,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let mut resp = http_client()?
        .post(format!("{}/api/pull", ollama_root(base_url)))
        .json(&json!({"model": model}))
        .send()
        .await
        .map_err(|e| failure_text(&e))?;
    let status = resp.status();
    let mut pending = Vec::new();
    let mut largest = 0;
    let mut done = false;
    loop {
        let chunk = resp.chunk().await.map_err(|e| failure_text(&e))?;
        let ended = chunk.is_none();
        match chunk {
            Some(bytes) => pending.extend_from_slice(&bytes),
            None => pending.push(b'\n'),
        }
        while let Some(end) = pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Some(error) = event.get("error").and_then(Value::as_str) {
                return Err(error.to_owned());
            }
            done |= event.get("status").and_then(Value::as_str) == Some("success");
            let total = event.get("total").and_then(Value::as_u64).unwrap_or(0);
            if total > 0 && total >= largest {
                largest = total;
                let completed = event.get("completed").and_then(Value::as_u64).unwrap_or(0);
                on_progress(completed, total);
            }
        }
        if ended {
            break;
        }
    }
    if !status.is_success() {
        Err(format!("HTTP {status}"))
    } else if done {
        Ok(())
    } else {
        Err("Ollama stopped before the download finished".to_owned())
    }
}

pub async fn choice_status(choice: &EmbeddingsChoice, ask: bool) -> Option<String> {
    let EmbeddingsChoice::Ollama {
        base_url, model, ..
    } = choice
    else {
        return None;
    };
    let state = ollama_state(base_url, model).await;
    if ask
        && state == OllamaState::ModelMissing
        && LiveTerminal::enter()
            .and_then(|mut io| prompt_pull(&mut io, model))
            .unwrap_or(false)
    {
        let mut s = spinner();
        s.start(format!("Downloading {model}"));
        let pulled = pull_ollama_model(base_url, model, |completed, total| {
            s.message(format!(
                "Downloading {model}: {} of {} MB",
                completed / 1_000_000,
                total / 1_000_000
            ));
        })
        .await;
        if let Err(e) = pulled {
            s.error("Download failed");
            return Some(format!(
                "embeddings: not ready - download failed: {e}; run {}",
                pull_step(model)
            ));
        }
        s.stop(format!("Downloaded {model}"));
        let state = ollama_state(base_url, model).await;
        return Some(ollama_status_line(state, base_url, model));
    }
    Some(ollama_status_line(state, base_url, model))
}

fn embeddings_usage() -> Vec<String> {
    crate::help::for_topic("embeddings")
}

fn embeddings_sub_usage(sub: &str) -> Vec<String> {
    crate::help::for_topic(&format!("embeddings {sub}"))
}

fn resolve_server_url(
    explicit_url: Option<&str>,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> String {
    if let Some(u) = explicit_url.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_server_url(u).unwrap_or_else(|_| u.trim_end_matches('/').to_owned());
    }
    if let Some(u) = read_settings(&sys.env).url {
        return normalize_server_url(&u).unwrap_or_else(|_| u.trim_end_matches('/').to_owned());
    }
    let cfg_path = resolve_server_config_path(explicit_config, sys);
    if let Ok(cfg) = load_config_file(&cfg_path, &sys.env, false) {
        return default_url(&cfg);
    }
    let port = listen_port_from_config(Path::new(&cfg_path));
    format!("http://127.0.0.1:{port}")
}

fn resolve_server_config_path(explicit_config: Option<&str>, sys: &Sys) -> String {
    explicit_config
        .map(str::to_owned)
        .or_else(|| read_config_path(&[], &sys.cwd, &sys.home).ok())
        .unwrap_or_else(|| superaligned_engine::service::config::home_config_path(&sys.home))
}

async fn api_get_status(
    base_url: &str,
    graph: Option<&str>,
    token: &Bearer,
) -> Result<Value, String> {
    let client = http_client()?;
    let url = match graph {
        Some(g) => format!("{base_url}/v1/internal/embeddings/status?graph={g}"),
        None => format!("{base_url}/v1/internal/embeddings/status"),
    };
    let req = client.get(&url).timeout(API_TIMEOUT);
    let resp = token
        .send(req)
        .await
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON from {url}: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {val}"));
    }
    Ok(val)
}

async fn api_post(
    base_url: &str,
    path: &str,
    body: &Value,
    token: &Bearer,
) -> Result<Value, String> {
    let client = http_client()?;
    let url = format!("{base_url}{path}");
    let req = client.post(&url).timeout(API_TIMEOUT).json(body);
    let resp = token
        .send(req)
        .await
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let status = resp.status();
    let val: Value = resp
        .json()
        .await
        .map_err(|e| format!("invalid JSON from {url}: {e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {val}"));
    }
    Ok(val)
}

fn format_status_lines(val: &Value) -> Vec<String> {
    let enabled = val.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let mode = val.get("mode").and_then(Value::as_str).unwrap_or("off");
    let model = val.get("model").and_then(Value::as_str).unwrap_or("");
    let ready = val.get("ready").and_then(Value::as_bool).unwrap_or(false);
    let dims = val.get("dims").and_then(Value::as_u64).unwrap_or(0);
    let embedded = val.get("embedded").and_then(Value::as_u64).unwrap_or(0);
    let total = val.get("total").and_then(Value::as_u64).unwrap_or(0);
    let pending = val.get("pending").and_then(Value::as_u64).unwrap_or(0);
    let errors = val.get("errors").and_then(Value::as_u64).unwrap_or(0);
    let mut lines = vec![format!(
        "embeddings: {} (mode: {mode})",
        if enabled { "enabled" } else { "off" }
    )];
    if enabled {
        lines.push(format!("  model:      {model}"));
        lines.push(format!(
            "  ready:      {}",
            if ready { "yes" } else { "no" }
        ));
        lines.push(format!(
            "  coverage:   {embedded}/{total} embedded ({pending} pending)"
        ));
        if dims > 0 {
            lines.push(format!("  dims:       {dims}"));
        }
        if let Some(timeout_ms) = val.get("timeoutMs").and_then(Value::as_u64) {
            lines.push(format!("  timeout:    {timeout_ms} ms"));
        }
        if let Some(p50) = val.get("queryP50Ms").and_then(Value::as_f64) {
            lines.push(format!("  query p50:  {p50:.1} ms"));
        }
        if errors > 0 {
            lines.push(format!("  errors:     {errors}"));
        }
        if let Some(err) = val.get("lastError").and_then(Value::as_str) {
            lines.push(format!("  last error: {err}"));
        }
    }
    lines
}

pub(crate) async fn server_lines(base_url: &str, sys: &Sys) -> Vec<String> {
    match api_get_status(base_url, None, &token_of(base_url, sys)).await {
        Ok(val) => format_status_lines(&val),
        Err(_) => Vec::new(),
    }
}

async fn run_status(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(embeddings_sub_usage("status"));
    }
    let parsed = match parse_long(argv, &["--graph", "--url"], &["--json"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(embeddings_sub_usage("status"));
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let graph = last_of(&parsed, "--graph");
    let base_url = resolve_server_url(last_of(&parsed, "--url"), explicit_config, sys);
    let token = token_of(&base_url, sys);
    match api_get_status(&base_url, graph, &token).await {
        Ok(val) => {
            if as_json {
                let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                CommandResult::ok(vec![text])
            } else {
                CommandResult::ok(format_status_lines(&val))
            }
        }
        Err(err) => {
            let cfg_path = resolve_server_config_path(explicit_config, sys);
            if let Ok(cfg) = load_config_file(&cfg_path, &sys.env, false) {
                let fallback = json!({
                    "enabled": cfg.embeddings.enabled,
                    "mode": cfg.embeddings.mode.as_str(),
                    "model": cfg.embeddings.model_identity(),
                    "baseUrl": cfg.embeddings.effective_base_url(),
                    "minCosine": cfg.embeddings.min_cosine,
                    "timeoutMs": cfg.embeddings.effective_timeout_ms(),
                    "serverReachable": false,
                    "error": err,
                });
                if as_json {
                    let text = serde_json::to_string_pretty(&fallback)
                        .unwrap_or_else(|_| fallback.to_string());
                    return CommandResult::ok(vec![text]);
                }
                let mut lines = vec![format!(
                    "embeddings: {} (mode: {}, server offline)",
                    if cfg.embeddings.enabled {
                        "enabled"
                    } else {
                        "off"
                    },
                    cfg.embeddings.mode.as_str()
                )];
                if cfg.embeddings.enabled {
                    lines.push(format!("  model:    {}", cfg.embeddings.model_identity()));
                    if let Some(u) = cfg.embeddings.effective_base_url() {
                        lines.push(format!("  endpoint: {u}"));
                    }
                    lines.push(format!(
                        "  timeout:  {} ms",
                        cfg.embeddings.effective_timeout_ms()
                    ));
                }
                return CommandResult::ok(lines);
            }
            CommandResult::fail(vec![err])
        }
    }
}

async fn run_backfill(
    argv: &[String],
    rebuild: bool,
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let sub = if rebuild { "rebuild" } else { "backfill" };
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(embeddings_sub_usage(sub));
    }
    let parsed = match parse_long(argv, &["--graph", "--url"], &["--json"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(embeddings_sub_usage(sub));
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let graph = last_of(&parsed, "--graph");
    let base_url = resolve_server_url(last_of(&parsed, "--url"), explicit_config, sys);
    let token = token_of(&base_url, sys);
    let mut payload = json!({ "rebuild": rebuild });
    if let Some(g) = graph {
        payload["graph"] = Value::String(g.to_owned());
    }
    match api_post(
        &base_url,
        "/v1/internal/embeddings/backfill",
        &payload,
        &token,
    )
    .await
    {
        Ok(val) => {
            if as_json {
                let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                CommandResult::ok(vec![text])
            } else {
                let mut out = vec![if rebuild {
                    "cleared existing vectors and queued async rebuild".to_owned()
                } else {
                    "triggered async embeddings backfill".to_owned()
                }];
                out.extend(format_status_lines(&val));
                CommandResult::ok(out)
            }
        }
        Err(e) => CommandResult::fail(vec![e]),
    }
}

async fn run_clear(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(embeddings_sub_usage("clear"));
    }
    let parsed = match parse_long(argv, &["--graph", "--url"], &["--json"]) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(embeddings_sub_usage("clear"));
            return CommandResult::fail(err);
        }
    };
    let as_json = parsed.iter().any(|(k, _)| k == "--json");
    let graph = last_of(&parsed, "--graph");
    let base_url = resolve_server_url(last_of(&parsed, "--url"), explicit_config, sys);
    let token = token_of(&base_url, sys);
    let mut payload = json!({});
    if let Some(g) = graph {
        payload["graph"] = Value::String(g.to_owned());
    }
    match api_post(&base_url, "/v1/internal/embeddings/clear", &payload, &token).await {
        Ok(val) => {
            if as_json {
                let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
                CommandResult::ok(vec![text])
            } else {
                let removed = val.get("removed").and_then(Value::as_u64).unwrap_or(0);
                let g = val
                    .get("graph")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                CommandResult::ok(vec![format!(
                    "cleared {removed} stored memory embeddings in graph {g}"
                )])
            }
        }
        Err(e) => CommandResult::fail(vec![e]),
    }
}

async fn run_setup(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(embeddings_sub_usage("setup"));
    }
    let parsed = match parse_long(
        argv,
        &[
            "--mode",
            "--base-url",
            "--model",
            "--dimensions",
            "--api-key",
            "--min-cosine",
            "--timeout-ms",
        ],
        &["--restart"],
    ) {
        Ok(p) => p,
        Err(e) => {
            let mut err = vec![e];
            err.extend(embeddings_sub_usage("setup"));
            return CommandResult::fail(err);
        }
    };
    let restart = parsed.iter().any(|(k, _)| k == "--restart");
    let min_cosine = match last_of(&parsed, "--min-cosine") {
        None => None,
        Some(raw) => match raw.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Some(v),
            _ => return CommandResult::fail(vec!["--min-cosine must be in [0.0, 1.0]".to_owned()]),
        },
    };
    let timeout_ms = match last_of(&parsed, "--timeout-ms") {
        None => None,
        Some(raw) => match raw.trim().parse::<u64>() {
            Ok(v) if (10..=60_000).contains(&v) => Some(v),
            _ => {
                return CommandResult::fail(vec!["--timeout-ms must be in [10, 60000]".to_owned()]);
            }
        },
    };
    let mode_flag = last_of(&parsed, "--mode").unwrap_or("ollama");
    let choice = match EmbeddingsChoice::from_flags(
        Some(mode_flag),
        last_of(&parsed, "--base-url"),
        last_of(&parsed, "--model"),
        last_of(&parsed, "--dimensions"),
        last_of(&parsed, "--api-key"),
    ) {
        Ok(Some(c)) => c,
        Ok(None) => EmbeddingsChoice::Off,
        Err(e) => return CommandResult::fail(vec![e]),
    };

    let cfg_path = resolve_server_config_path(explicit_config, sys);
    let written = match write_embeddings_to_config_file(
        Path::new(&cfg_path),
        &choice,
        min_cosine,
        timeout_ms,
    ) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let mut out = vec![format!("wrote {written}")];
    match &choice {
        EmbeddingsChoice::Off => out.push("embeddings: off (recall uses words only)".to_owned()),
        EmbeddingsChoice::Ollama {
            base_url, model, ..
        } => {
            out.push(format!(
                "embeddings: enabled (ollama, {model} at {base_url})"
            ));
            out.extend(choice_status(&choice, false).await);
        }
        EmbeddingsChoice::OpenAi {
            base_url, model, ..
        } => {
            out.push(format!(
                "embeddings: enabled (openai, {model} at {base_url})"
            ));
        }
    }
    if restart {
        match service::restart_server_or_migrate(explicit_config, sys).await {
            Ok(()) => out.push("restarted server service".to_owned()),
            Err(e) => {
                return CommandResult {
                    exit_code: 1,
                    out,
                    err: vec![format!("restart failed: {e}")],
                };
            }
        }
    } else {
        out.push("next: run `superaligned start --again` to start background backfill".to_owned());
    }
    CommandResult::ok(out)
}

pub async fn run_embeddings(
    argv: &[String],
    explicit_config: Option<&str>,
    sys: &Sys,
) -> CommandResult {
    let Some(first) = argv.first().map(String::as_str) else {
        return run_status(&[], explicit_config, sys).await;
    };
    if first == "--help" || first == "-h" {
        return CommandResult::ok(embeddings_usage());
    }
    if first.starts_with("--") {
        return run_status(argv, explicit_config, sys).await;
    }
    let rest = &argv[1..];
    match first {
        "status" => run_status(rest, explicit_config, sys).await,
        "setup" => run_setup(rest, explicit_config, sys).await,
        "backfill" => run_backfill(rest, false, explicit_config, sys).await,
        "rebuild" => run_backfill(rest, true, explicit_config, sys).await,
        "clear" => run_clear(rest, explicit_config, sys).await,
        other => {
            let mut err = vec![format!("unknown embeddings command: {other}")];
            err.extend(embeddings_usage());
            CommandResult::fail(err)
        }
    }
}

pub async fn doctor_report(cfg: &Config) -> Vec<String> {
    let sys = Sys {
        home: String::new(),
        cwd: String::new(),
        env: Env::new(),
    };
    doctor_report_in(cfg, &sys).await
}

pub async fn doctor_report_in(cfg: &Config, sys: &Sys) -> Vec<String> {
    if !cfg.embeddings.enabled || cfg.embeddings.mode == EmbeddingMode::Off {
        return vec!["embeddings: off (recall uses words only)".to_owned()];
    }
    let mut lines = Vec::new();
    let base = cfg
        .embeddings
        .effective_base_url()
        .unwrap_or_else(|| DEFAULT_OLLAMA_BASE_URL.to_owned());
    let model = cfg.embeddings.model_identity();
    if cfg.embeddings.mode == EmbeddingMode::Ollama {
        let model_name = cfg.embeddings.effective_model();
        lines.push(match ollama_state(&base, &model_name).await {
            OllamaState::Ready => format!("embeddings: ok (ollama {model} at {base})"),
            OllamaState::ModelMissing => format!(
                "embeddings: warning - ollama reachable at {base}, but model {model_name:?} is not pulled (run `ollama pull {model_name}`; until then recall uses words only)"
            ),
            OllamaState::Unreachable => format!(
                "embeddings: warning - ollama unreachable at {base} (until then recall uses words only)"
            ),
        });
    } else {
        lines.push(format!("embeddings: enabled (openai {model} at {base})"));
    }

    let local_url = read_settings(&sys.env)
        .url
        .and_then(|u| normalize_server_url(&u).ok())
        .unwrap_or_else(|| default_url(cfg));
    let token = token_of(&local_url, sys);
    if let Ok(val) = api_get_status(&local_url, None, &token).await {
        let embedded = val.get("embedded").and_then(Value::as_u64).unwrap_or(0);
        let total = val.get("total").and_then(Value::as_u64).unwrap_or(0);
        let pending = val.get("pending").and_then(Value::as_u64).unwrap_or(0);
        let errors = val.get("errors").and_then(Value::as_u64).unwrap_or(0);
        lines.push(format!(
            "embeddings backfill: {embedded}/{total} embedded ({pending} pending, {errors} errors)"
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use crate::commands::test_http;
    use crate::dispatch;
    use rprompts::TestIo;

    #[tokio::test]
    async fn mode_switches_clear_stale_openai_fields_and_http_calls_send_bearer_auth() {
        let dir = std::env::temp_dir().join(format!("sa-emb-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let cfg_path = dir.join("config.toml");
        let cfg_str = cfg_path.to_string_lossy().into_owned();
        let mut sys = Sys {
            home: dir.to_string_lossy().into_owned(),
            cwd: dir.to_string_lossy().into_owned(),
            env: Env::new(),
        };

        let init = dispatch::main_fn(
            &strs(&[
                "--config",
                &cfg_str,
                "init",
                "--database-url",
                "postgres://u@127.0.0.1:5432/superaligned",
            ]),
            &sys,
        )
        .await;
        assert_eq!(init.exit_code, 0, "{:?}", init.err);

        let openai_setup = run_embeddings(
            &strs(&[
                "setup",
                "--mode",
                "openai",
                "--base-url",
                "https://api.openai.com/v1",
                "--model",
                "text-embedding-3-small",
                "--dimensions",
                "1536",
                "--api-key",
                "sk-emb-secret",
            ]),
            Some(&cfg_str),
            &sys,
        )
        .await;
        assert_eq!(openai_setup.exit_code, 0, "{:?}", openai_setup.err);

        let off_setup =
            run_embeddings(&strs(&["setup", "--mode", "off"]), Some(&cfg_str), &sys).await;
        assert_eq!(off_setup.exit_code, 0, "{:?}", off_setup.err);

        let re_enable = dispatch::main_fn(
            &strs(&["--config", &cfg_str, "config", "enable", "embeddings"]),
            &sys,
        )
        .await;
        assert_eq!(re_enable.exit_code, 0, "{:?}", re_enable.err);
        let raw_after = std::fs::read_to_string(&cfg_path).unwrap_or_default();
        assert!(!raw_after.contains("sk-emb-secret"), "{raw_after}");
        assert!(!raw_after.contains("api.openai.com"), "{raw_after}");
        assert!(!raw_after.contains("text-embedding-3-small"), "{raw_after}");
        assert!(!raw_after.contains("dimensions"), "{raw_after}");
        let loaded =
            load_config_file(&cfg_str, &Env::new(), false).unwrap_or_else(|e| panic!("{e}"));
        assert!(loaded.embeddings.enabled);
        assert_eq!(loaded.embeddings.mode, EmbeddingMode::Ollama);
        assert_eq!(
            loaded.embeddings.effective_base_url().as_deref(),
            Some(DEFAULT_OLLAMA_BASE_URL)
        );
        assert_eq!(loaded.embeddings.effective_model(), DEFAULT_OLLAMA_MODEL);
        assert_eq!(loaded.embeddings.effective_timeout_ms(), 20_000);

        let rendered_qwen = render_embeddings_toml(&EmbeddingsChoice::Ollama {
            base_url: DEFAULT_OLLAMA_BASE_URL.to_owned(),
            model: DEFAULT_OLLAMA_MODEL.to_owned(),
            dimensions: None,
        });
        assert!(
            rendered_qwen.contains("min_cosine = 0.48"),
            "{rendered_qwen}"
        );
        assert!(
            rendered_qwen.contains("timeout_ms = 20000"),
            "{rendered_qwen}"
        );
        let rendered_openai = render_embeddings_toml(&EmbeddingsChoice::OpenAi {
            base_url: "https://api.openai.com/v1".to_owned(),
            model: "text-embedding-3-small".to_owned(),
            dimensions: None,
            api_key: None,
        });
        assert!(
            rendered_openai.contains("min_cosine = 0.38"),
            "{rendered_openai}"
        );
        assert!(
            rendered_openai.contains("timeout_ms = 20000"),
            "{rendered_openai}"
        );

        let srv = test_http::serve(|req| {
            let authed = req
                .to_ascii_lowercase()
                .contains("authorization: bearer emb-tok-42");
            if !authed {
                return (401, r#"{"error":"unauthorized"}"#.to_owned());
            }
            if req.starts_with("GET /v1/internal/embeddings/status")
                || req.starts_with("POST /v1/internal/embeddings/backfill")
            {
                (
                    200,
                    json!({
                        "enabled": true,
                        "mode": "ollama",
                        "model": "nomic-embed-text",
                        "ready": true,
                        "dims": 768,
                        "embedded": 4,
                        "total": 4,
                        "pending": 0,
                        "errors": 0,
                        "timeoutMs": 20000
                    })
                    .to_string(),
                )
            } else {
                (404, "{}".to_owned())
            }
        })
        .await;
        sys.env
            .insert("SUPERALIGNED_URL".to_owned(), srv.url.clone());
        sys.env
            .insert("SUPERALIGNED_TOKEN".to_owned(), "emb-tok-42".to_owned());

        let status_res = run_embeddings(&strs(&["status"]), Some(&cfg_str), &sys).await;
        assert_eq!(status_res.exit_code, 0, "{:?}", status_res.err);
        let status_text = status_res.out.join("\n");
        assert!(status_text.contains("4/4"), "{:?}", status_res.out);
        assert!(status_text.contains("20000 ms"), "{:?}", status_res.out);

        let backfill_res = run_embeddings(&strs(&["backfill"]), Some(&cfg_str), &sys).await;
        assert_eq!(backfill_res.exit_code, 0, "{:?}", backfill_res.err);
        assert!(
            backfill_res
                .out
                .join("\n")
                .contains("triggered async embeddings backfill"),
            "{:?}",
            backfill_res.out
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn init_with_ollama_reports_a_missing_server_or_model_and_never_pulls_unasked() {
        let dir = std::env::temp_dir().join(format!("sa-emb-init-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let home = dir.to_string_lossy().into_owned();
        let cfg_path = dir.join("config.toml").to_string_lossy().into_owned();
        let sys = Sys {
            home: home.clone(),
            cwd: home,
            env: Env::from([("CI".to_owned(), "1".to_owned())]),
        };
        let empty = test_http::serve(|_| (200, r#"{"models":[]}"#.to_owned())).await;
        let full = test_http::serve(|_| {
            (
                200,
                json!({"models": [{"name": DEFAULT_OLLAMA_MODEL}]}).to_string(),
            )
        })
        .await;
        for (url, force, expected) in [
            ("http://127.0.0.1:1", "--force", "not ready - no Ollama at"),
            (
                &*empty.url,
                "--force",
                "run `ollama pull qwen3-embedding:0.6b` (639 MB",
            ),
            (
                &*empty.url,
                "--yes",
                "run `ollama pull qwen3-embedding:0.6b` (639 MB",
            ),
            (&*full.url, "--yes", "embeddings: ready"),
        ] {
            let res = dispatch::main_fn(
                &strs(&[
                    "--config",
                    &cfg_path,
                    "init",
                    force,
                    "--database-url",
                    "postgres://u@127.0.0.1:5432/superaligned",
                    "--embeddings",
                    "ollama",
                    "--embeddings-url",
                    &format!("{url}/v1"),
                ]),
                &sys,
            )
            .await;
            assert_eq!(res.exit_code, 0, "{:?}", res.err);
            let text = res.out.join("\n");
            assert!(text.contains(expected), "{text}");
        }
        let seen = empty.requests();
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|r| r.starts_with("GET /api/tags")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pull_question_defaults_to_no() {
        for (keys, expected) in [("\r", false), ("y\r", true), ("n\r", false)] {
            let mut io = TestIo::new(keys.as_bytes().to_vec());
            let answer =
                prompt_pull(&mut io, DEFAULT_OLLAMA_MODEL).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(answer, expected, "{keys:?}");
        }
    }

    #[tokio::test]
    async fn pull_succeeds_only_when_ollama_reports_success() {
        let progress = r#"{"status":"pulling","total":200,"completed":50}"#;
        for (status, last, ok) in [
            (200, r#"{"status":"success"}"#, true),
            (200, r#"{"error":"no space left"}"#, false),
            (200, r#"{"status":"verifying"}"#, false),
            (500, "", false),
        ] {
            let srv = test_http::serve(move |_| (status, format!("{progress}\n{last}"))).await;
            let mut seen = Vec::new();
            let res =
                pull_ollama_model(&format!("{}/v1/", srv.url), "m", |c, t| seen.push((c, t))).await;
            assert_eq!(res.is_ok(), ok, "{last}: {res:?}");
            assert_eq!(seen, [(50, 200)]);
            assert!(srv.requests()[0].starts_with("POST /api/pull"));
        }
    }
}
