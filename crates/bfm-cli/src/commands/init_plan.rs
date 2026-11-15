use std::path::Path;

use bfm_core::compat::{Env, env_value};
use bfm_core::js_json::JsonValue;
use bfm_service::config::{
    Config, EmbeddingDriver, expand_tilde, is_loopback_host, parse_config, secret_env_value,
};
use bfm_service::llm::codex::LoginStatus;
use url::Url;

use super::store_write::{obj, str_val};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StorageChoice {
    #[default]
    Embedded,
    Postgres(String),
    Sqlite,
}

impl StorageChoice {
    #[must_use]
    pub fn driver(&self) -> &'static str {
        match self {
            Self::Embedded => "postgres-embedded",
            Self::Postgres(_) => "postgres",
            Self::Sqlite => "sqlite",
        }
    }
}

#[must_use]
pub fn storage_labels(download_mb: Option<u64>) -> Vec<String> {
    let size = download_mb.map_or_else(String::new, |mb| format!("~{mb} MB, "));
    vec![
        format!(
            "Managed PostgreSQL (recommended)  (BFM downloads PostgreSQL 18, {size}into ~/.bfm/postgres and runs it with `serve`)"
        ),
        "Existing PostgreSQL  (paste a postgres:// URL; pgvector used when available)".to_owned(),
        "SQLite file  (one file, no server: <data directory>/memory.sqlite3)".to_owned(),
    ]
}

pub fn validate_postgres_url(raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.starts_with("postgres://") || v.starts_with("postgresql://") {
        return None;
    }
    Some("a postgres:// or postgresql:// URL".to_owned())
}

#[derive(Clone, Debug, Default)]
pub struct InitAnswers {
    pub data_dir: String,
    pub storage: StorageChoice,
    pub llm_provider: String,
    pub llm_base_url: Option<String>,
    pub llm_api_key: Option<String>,
    pub model_fast: String,
    pub model_deep: String,
    pub embedding_base_url: String,
    pub embedding_model: String,
    pub embedding_dimensions: Option<u32>,
    pub embedding_api_key: Option<String>,
    pub keyword_only: bool,
    pub routes: Vec<(&'static str, String, String)>,
    pub namespaces: Vec<String>,
    pub listen_address: String,
    pub listen_port: u16,
}

pub fn schema_defaults() -> Config {
    let raw = obj(vec![("embedding_api_key", str_val("x"))]);
    match parse_config(&raw, &Env::new(), "/") {
        Ok(c) => c,
        Err(e) => panic!("config defaults do not parse: {}", e.text()),
    }
}

pub struct Defaults {
    pub data_dir: &'static str,
    pub embedding_base_url: &'static str,
    pub embedding_model: &'static str,
    pub model_fast: String,
    pub model_deep: String,
    pub listen_port: u16,
    pub listen_address: &'static str,
}

pub fn defaults() -> Defaults {
    let c = schema_defaults();
    Defaults {
        data_dir: "~/.bfm/data",
        embedding_base_url: "https://api.openai.com/v1",
        embedding_model: "text-embedding-3-small",
        model_fast: c.model_fast,
        model_deep: c.model_deep,
        listen_port: 8787,
        listen_address: "127.0.0.1",
    }
}

pub const QUICK_SETUP_NAMESPACES: [&str; 1] = ["default"];
pub const QUICK_SETUP_EMBEDDING_ID: &str = "openai-3-small";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliBackend {
    Codex,
    Claude,
    OpenCode,
}

impl CliBackend {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::OpenCode];

    pub fn provider(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex CLI  (uses a signed-in ChatGPT subscription, no API key)",
            Self::Claude => "Claude Code  (uses a signed-in Claude subscription, no API key)",
            Self::OpenCode => "OpenCode  (uses the providers OpenCode is signed in to)",
        }
    }

    // OpenCode names `provider/model` from whatever the operator connected.
    pub fn models(self) -> Option<(String, String)> {
        match self {
            Self::Codex => {
                let d = defaults();
                Some((d.model_fast, d.model_deep))
            }
            Self::Claude => Some(("haiku".to_owned(), "sonnet".to_owned())),
            Self::OpenCode => None,
        }
    }
}

pub const CLAUDE_TERMS_NOTE: &str = "BFM will run `claude -p` in the background with this machine's Claude Code login,\nwith no tools, no MCP servers and no hooks. Every observer call counts\nagainst that plan's usage limits, and Anthropic's terms for the plan govern automated\nuse: read the Consumer Terms (https://www.anthropic.com/legal/consumer-terms) or your\norganization's agreement before leaving it on.";

pub fn terms_note(provider: &str) -> Option<(&'static str, &'static str)> {
    (provider == "claude").then_some((CLAUDE_TERMS_NOTE, "Anthropic terms"))
}

pub fn quick_setup_provider(has_llm_key: bool, ready: &[CliBackend]) -> Option<&'static str> {
    if has_llm_key {
        return Some("openai");
    }
    match ready {
        [only] => Some(only.provider()),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuickSetupEnv {
    pub has_llm_key: bool,
    pub has_embedding_key: bool,
    pub llm_base_url: Option<String>,
    pub llm_base_url_problem: Option<String>,
    pub model_fast: Option<String>,
    pub model_deep: Option<String>,
}

pub fn read_quick_setup_env(env: &Env) -> QuickSetupEnv {
    let has = |k: &str| secret_env_value(env, k).is_some_and(|v| !v.trim().is_empty());
    let read = |name: &str| {
        env_value(env, name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let raw = read("BFM_LLM_BASE_URL");
    let problem = raw.as_deref().and_then(validate_url);
    QuickSetupEnv {
        has_llm_key: has("llm_api_key"),
        has_embedding_key: has("embedding_api_key"),
        llm_base_url: match (&raw, &problem) {
            (Some(r), None) => Some(r.trim_end_matches('/').to_owned()),
            _ => None,
        },
        llm_base_url_problem: problem.map(|p| format!("BFM_LLM_BASE_URL: {p}")),
        model_fast: read("BFM_MODEL_FAST"),
        model_deep: read("BFM_MODEL_DEEP"),
    }
}

pub fn quick_setup_models(base_url: &str, env: &QuickSetupEnv) -> Option<(String, String)> {
    if let (Some(f), Some(d)) = (&env.model_fast, &env.model_deep) {
        return Some((f.clone(), d.clone()));
    }
    if base_url == schema_defaults().llm_base_url {
        let d = defaults();
        return Some((d.model_fast, d.model_deep));
    }
    None
}

pub fn validate_namespace(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Some("a namespace name cannot be empty".to_owned());
    }
    let b = name.as_bytes();
    let ok = b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    if ok {
        None
    } else {
        Some(format!(
            "\"{name}\" must be alphanumeric, optionally with dot, dash or underscore"
        ))
    }
}

pub fn parse_namespaces(raw: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = raw
        .split(',')
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .collect();
    if names.is_empty() {
        return Err("name at least one namespace".to_owned());
    }
    for n in &names {
        if let Some(p) = validate_namespace(n) {
            return Err(p);
        }
    }
    let mut seen = names.clone();
    seen.sort();
    seen.dedup();
    if seen.len() != names.len() {
        return Err("namespaces must be distinct".to_owned());
    }
    Ok(names)
}

pub fn validate_port(raw: &str) -> Option<String> {
    let n = JsonValue::String(raw.trim().to_owned()).to_number();
    if !n.is_finite() || n.fract() != 0.0 || !(1.0..=65535.0).contains(&n) {
        return Some("a port is an integer between 1 and 65535".to_owned());
    }
    None
}

pub fn validate_url(raw: &str) -> Option<String> {
    let Ok(u) = Url::parse(raw.trim()) else {
        return Some("that is not a URL".to_owned());
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return Some("the URL must be http or https".to_owned());
    }
    None
}

pub fn validate_server_url(raw: &str) -> Option<String> {
    validate_url(raw)
}

pub fn validate_data_dir(raw: &str) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() {
        return Some("a data directory is required".to_owned());
    }
    if !Path::new(&expand_tilde(v)).is_absolute() {
        return Some("give an absolute path, or one starting with ~".to_owned());
    }
    None
}

fn present(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub const ROUTE_KEYS: [(&str, &str, &str); 2] = [
    ("extraction", "extraction_provider", "extraction_model"),
    ("judge", "judge_provider", "judge_model"),
];

pub const OWNED_KEYS: [&str; 14] = [
    "llm_provider",
    "llm_base_url",
    "llm_api_key",
    "model_fast",
    "model_deep",
    "extraction_provider",
    "extraction_model",
    "judge_provider",
    "judge_model",
    "embedding_driver",
    "embedding_base_url",
    "embedding_model",
    "embedding_dimensions",
    "embedding_api_key",
];

const SECRET_KEYS: [&str; 2] = ["llm_api_key", "embedding_api_key"];

fn uses_openai(a: &InitAnswers) -> bool {
    a.llm_provider == "openai" || a.routes.iter().any(|(_, p, _)| p == "openai")
}

pub fn route_problem(a: &InitAnswers) -> Option<String> {
    if !matches!(a.llm_provider.as_str(), "claude" | "opencode") {
        return None;
    }
    let ok = a
        .routes
        .iter()
        .any(|(j, p, _)| *j == "extraction" && matches!(p.as_str(), "openai" | "codex"));
    (!ok).then(|| {
        format!(
            "{} cannot run extraction; route extraction to openai or codex",
            a.llm_provider
        )
    })
}

pub fn merge_config(existing: &JsonValue, built: &JsonValue, owned: &[&str]) -> JsonValue {
    let JsonValue::Object(old) = existing else {
        return built.clone();
    };
    let mut out: Vec<(String, JsonValue)> = old
        .iter()
        .filter(|(k, _)| !owned.contains(&k.as_str()))
        .cloned()
        .collect();
    if let JsonValue::Object(new) = built {
        out.extend(
            new.iter()
                .filter(|(k, _)| owned.contains(&k.as_str()))
                .cloned(),
        );
    }
    JsonValue::Object(out)
}

pub fn keep_prev_llm(prev: &Config, env: &Env, a: &mut InitAnswers) {
    a.llm_provider = prev.llm_provider.as_str().to_owned();
    a.model_fast.clone_from(&prev.model_fast);
    a.model_deep.clone_from(&prev.model_deep);
    a.llm_base_url = Some(prev.llm_base_url.clone());
    a.llm_api_key = prev
        .llm_api_key
        .clone()
        .filter(|_| secret_env_value(env, "llm_api_key").is_none());
    a.routes.clear();
    for (job, _, _) in ROUTE_KEYS {
        let (p, m) = match job {
            "extraction" => (prev.extraction_provider, prev.extraction_model.as_ref()),
            _ => (prev.judge_provider, prev.judge_model.as_ref()),
        };
        if p.is_some() || m.is_some() {
            a.routes.push((
                job,
                p.map_or_else(|| a.llm_provider.clone(), |p| p.as_str().to_owned()),
                m.cloned().unwrap_or_else(|| a.model_fast.clone()),
            ));
        }
    }
}

pub fn restart_hint(running: bool, service: bool) -> Option<&'static str> {
    if service {
        return Some("bfm service restart");
    }
    running.then_some("bfm restart")
}

fn shown(v: Option<&JsonValue>) -> String {
    match v {
        None | Some(JsonValue::Null) => "unset".to_owned(),
        Some(JsonValue::String(s)) => s.clone(),
        Some(o) => o.to_json_string(),
    }
}

fn goes(base: &str) -> String {
    if is_loopback_url(base) {
        "stays on this machine".to_owned()
    } else {
        let o = Url::parse(base.trim())
            .ok()
            .map_or_else(|| base.to_owned(), |u| u.origin().ascii_serialization());
        format!("leaves this machine: {o}")
    }
}

pub fn review_lines(
    a: &InitAnswers,
    existing: Option<&JsonValue>,
    login: Option<&LoginStatus>,
    store_keys: &[String],
) -> Vec<String> {
    let mut out = vec!["Review".to_owned()];
    let base = a
        .llm_base_url
        .clone()
        .unwrap_or_else(|| schema_defaults().llm_base_url);
    for (job, _, _) in ROUTE_KEYS {
        let (prov, model) = a.routes.iter().find(|(j, _, _)| *j == job).map_or(
            (a.llm_provider.clone(), a.model_fast.clone()),
            |(_, p, m)| (p.clone(), m.clone()),
        );
        let (where_to, billing) = if prov == "openai" {
            (
                goes(&base),
                if present(&a.llm_api_key).is_some() {
                    "API key"
                } else {
                    "unknown"
                },
            )
        } else {
            (
                format!(
                    "leaves this machine via the provider {prov} is signed in to (a harness is not local inference)"
                ),
                if prov == "codex" && login.is_some_and(|l| l.subscription) {
                    "subscription"
                } else {
                    "unknown"
                },
            )
        };
        out.push(format!(
            "  {job}: {prov} / {model}; text {where_to}; billing {billing}"
        ));
    }
    let conc = existing.and_then(|e| e.get("llm_concurrency")).map_or_else(
        || schema_defaults().llm_concurrency.to_string(),
        |v| shown(Some(v)),
    );
    out.push(format!("  llm_concurrency: {conc}"));
    if a.keyword_only {
        out.push("  embeddings: keyword search only".to_owned());
    } else {
        out.push(format!(
            "  embeddings: {}; text {}",
            a.embedding_model,
            goes(&a.embedding_base_url)
        ));
    }
    let built = build_config(a);
    let mut changed = Vec::new();
    for k in OWNED_KEYS {
        let (old, new) = (existing.and_then(|e| e.get(k)), built.get(k));
        if old == new {
            continue;
        }
        changed.push(k);
        out.push(if SECRET_KEYS.contains(&k) {
            format!("  {k}: {}", if new.is_some() { "set" } else { "removed" })
        } else {
            format!("  {k}: {} -> {}", shown(old), shown(new))
        });
    }
    if let Some(e) = existing
        && [
            "embedding_driver",
            "embedding_model",
            "embedding_dimensions",
        ]
        .iter()
        .any(|k| e.get(k) != built.get(k))
    {
        out.push(
            "  warning: saving does not re-embed existing vectors; they stay in the old space until `bfm embeddings rebuild` switches them"
                .to_owned(),
        );
    }
    for k in changed
        .iter()
        .filter(|k| store_keys.iter().any(|s| s == *k))
    {
        out.push(format!(
            "  note: state/settings.toml sets {k}, which overrides this value until changed there"
        ));
    }
    out.push("  configured, not verified".to_owned());
    out
}

pub fn build_config(a: &InitAnswers) -> JsonValue {
    let d = defaults();
    let mut c: Vec<(&str, JsonValue)> = vec![
        ("data_dir", str_val(&a.data_dir)),
        ("storage_driver", str_val(a.storage.driver())),
        (
            "default_namespace",
            a.namespaces.first().map_or(JsonValue::Null, |n| str_val(n)),
        ),
        (
            "namespaces",
            JsonValue::Array(
                a.namespaces
                    .iter()
                    .map(|n| obj(vec![("name", str_val(n))]))
                    .collect(),
            ),
        ),
        ("listen_address", str_val(&a.listen_address)),
        ("listen_port", JsonValue::Number(f64::from(a.listen_port))),
    ];
    if let StorageChoice::Postgres(url) = &a.storage {
        c.push(("database_url", str_val(url.trim())));
    }
    if a.keyword_only {
        c.push(("embedding_driver", str_val("none")));
    } else {
        c.push(("embedding_base_url", str_val(&a.embedding_base_url)));
        c.push(("embedding_model", str_val(&a.embedding_model)));
        if let Some(n) = a.embedding_dimensions {
            c.push(("embedding_dimensions", JsonValue::Number(f64::from(n))));
        }
    }
    c.push(("llm_provider", str_val(&a.llm_provider)));
    c.push(("model_fast", str_val(&a.model_fast)));
    c.push(("model_deep", str_val(&a.model_deep)));
    for (job, prov, model) in &a.routes {
        let Some((_, pkey, mkey)) = ROUTE_KEYS.iter().find(|(j, _, _)| j == job) else {
            continue;
        };
        if *prov != a.llm_provider {
            c.push((pkey, str_val(prov)));
        }
        if *prov != a.llm_provider || *model != a.model_fast {
            c.push((mkey, str_val(model)));
        }
    }
    if uses_openai(a) {
        c.push((
            "llm_base_url",
            str_val(a.llm_base_url.as_deref().unwrap_or(d.embedding_base_url)),
        ));
    }
    if let Some(k) = present(&a.embedding_api_key).filter(|_| !a.keyword_only) {
        c.push(("embedding_api_key", str_val(&k)));
    }
    if let Some(k) = present(&a.llm_api_key)
        && uses_openai(a)
    {
        c.push(("llm_api_key", str_val(&k)));
    }
    obj(c)
}

pub fn space_changed(prev: &Config, a: &InitAnswers) -> bool {
    if a.keyword_only {
        return false;
    }
    prev.embedding_driver == EmbeddingDriver::None
        || prev.embedding_model != a.embedding_model
        || prev.embedding_dimensions != a.embedding_dimensions
}

pub fn same_store(prev: &Config, next: &Config) -> bool {
    prev.storage_driver == next.storage_driver
        && prev.data_dir == next.data_dir
        && prev.database_url == next.database_url
}

pub fn keep_prev_embedding(prev: &Config, env: &Env, a: &mut InitAnswers) {
    if prev.embedding_driver == EmbeddingDriver::None {
        a.keyword_only = true;
        return;
    }
    a.keyword_only = false;
    a.embedding_base_url.clone_from(&prev.embedding_base_url);
    a.embedding_model.clone_from(&prev.embedding_model);
    a.embedding_dimensions = prev.embedding_dimensions;
    a.embedding_api_key = prev
        .embedding_api_key
        .clone()
        .filter(|_| secret_env_value(env, "embedding_api_key").is_none());
}

pub fn is_loopback_url(raw: &str) -> bool {
    Url::parse(raw.trim())
        .ok()
        .and_then(|u| u.host_str().map(is_loopback_host))
        .unwrap_or(false)
}

pub fn check_prompt(raw: &str) -> String {
    let host = Url::parse(raw.trim())
        .ok()
        .map_or_else(|| raw.to_owned(), |u| u.origin().ascii_serialization());
    if is_loopback_url(raw) {
        format!("Send one short test text to {host} (this machine) to check the model answers?")
    } else {
        format!(
            "Send one short test text to {host} (a remote host, which may bill the call) to check the model answers?"
        )
    }
}

pub fn reembed_prompt(raw: &str) -> String {
    let host = Url::parse(raw.trim())
        .ok()
        .map_or_else(|| raw.to_owned(), |u| u.origin().ascii_serialization());
    if is_loopback_url(raw) {
        format!("Send the text of every stored memory to {host} (this machine) to re-embed them?")
    } else {
        format!(
            "Send the text of every stored memory to {host} (a remote host, which may bill the calls) to re-embed them?"
        )
    }
}

pub fn collected_secrets(a: &InitAnswers) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(k) = present(&a.embedding_api_key).filter(|_| !a.keyword_only) {
        out.push(("BFM_EMBEDDING_API_KEY", k));
    }
    if let Some(k) = present(&a.llm_api_key)
        && uses_openai(a)
    {
        out.push(("BFM_LLM_API_KEY", k));
    }
    out
}

pub fn validate_built_config(cfg: &JsonValue, home: &str) -> Option<String> {
    parse_config(cfg, &Env::new(), home)
        .err()
        .map(|e| e.text().to_owned())
}

pub fn directories_to_create(a: &InitAnswers) -> Vec<String> {
    vec![expand_tilde(&a.data_dir)]
}

pub fn should_auto_start(doctor_exit_code: u32) -> bool {
    doctor_exit_code == 0
}

pub enum Probe {
    Declined,
    Passed,
    Failed(Vec<&'static str>),
}

pub struct Gate {
    pub save: bool,
    pub auto_start: bool,
}

pub fn gate(p: &Probe, save_anyway: bool) -> Gate {
    match p {
        Probe::Failed(_) => Gate {
            save: save_anyway,
            auto_start: false,
        },
        _ => Gate {
            save: true,
            auto_start: true,
        },
    }
}

pub fn models_state(p: &Probe) -> String {
    match p {
        Probe::Declined => "models configured, not verified".to_owned(),
        Probe::Passed => "models verified".to_owned(),
        Probe::Failed(k) => format!("verification failed: {}", k.join(", ")),
    }
}

pub fn final_line(p: &Probe, running: bool) -> String {
    match (p, running) {
        (Probe::Failed(_), _) => format!("Server setup complete, but {}", models_state(p)),
        (_, true) => format!("BFM is running; {}", models_state(p)),
        (_, false) => "Server setup complete, but BFM is not running yet.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_core::compat::env_of;

    fn answers() -> InitAnswers {
        InitAnswers {
            data_dir: "~/.bfm/data".to_owned(),
            storage: StorageChoice::Embedded,
            llm_provider: "openai".to_owned(),
            llm_base_url: Some("https://api.openai.com/v1".to_owned()),
            llm_api_key: Some(" sk-llm ".to_owned()),
            model_fast: "m1".to_owned(),
            model_deep: "m2".to_owned(),
            embedding_base_url: "https://api.openai.com/v1".to_owned(),
            embedding_model: "text-embedding-3-small".to_owned(),
            embedding_dimensions: Some(1536),
            embedding_api_key: Some("sk-emb".to_owned()),
            keyword_only: false,
            routes: Vec::new(),
            namespaces: vec!["team".to_owned()],
            listen_address: "127.0.0.1".to_owned(),
            listen_port: 8787,
        }
    }

    #[test]
    fn built_config_loads_and_keeps_the_review_posture() {
        let cfg = build_config(&answers());
        assert_eq!(validate_built_config(&cfg, "/home/x"), None);
        let namespaces = cfg
            .get("namespaces")
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("built config has no namespaces array"));
        assert_eq!(
            namespaces[0].get("name").and_then(JsonValue::as_str),
            Some("team")
        );
        assert!(namespaces[0].get("readPrincipals").is_none());
        assert!(namespaces[0].get("writePrincipals").is_none());
        assert_eq!(
            cfg.get("storage_driver").and_then(JsonValue::as_str),
            Some("postgres-embedded")
        );
        assert!(cfg.get("database_url").is_none());
        assert_eq!(
            cfg.get("llm_api_key").and_then(JsonValue::as_str),
            Some("sk-llm")
        );
        let mut a = answers();
        a.llm_provider = "codex".to_owned();
        let c = build_config(&a);
        assert!(c.get("llm_api_key").is_none());
        assert!(c.get("llm_base_url").is_none());
    }

    #[test]
    fn a_cli_backend_writes_its_provider_and_models_only() {
        let mut a = answers();
        a.llm_provider = "claude".to_owned();
        a.model_fast = "haiku".to_owned();
        a.model_deep = "sonnet".to_owned();
        let c = build_config(&a);
        assert_eq!(validate_built_config(&c, "/home/x"), None);
        assert_eq!(c.get("llm_provider"), Some(&str_val("claude")));
        assert_eq!(c.get("model_fast"), Some(&str_val("haiku")));
        assert!(c.get("llm_api_key").is_none() && c.get("llm_base_url").is_none());
        assert!(
            collected_secrets(&a)
                .iter()
                .all(|(k, _)| *k != "BFM_LLM_API_KEY")
        );
        a.llm_provider = "opencode".to_owned();
        assert_eq!(validate_built_config(&build_config(&a), "/home/x"), None);
        assert_eq!(terms_note("opencode"), None);
        let (body, title) = terms_note("claude").unwrap_or_default();
        assert_eq!(title, "Anthropic terms");
        assert!(body.contains("https://www.anthropic.com/legal/consumer-terms"));
        assert_eq!(
            CliBackend::Claude.models(),
            Some(("haiku".to_owned(), "sonnet".to_owned()))
        );
        assert_eq!(CliBackend::OpenCode.models(), None);
        assert_eq!(
            CliBackend::ALL.map(CliBackend::provider),
            ["codex", "claude", "opencode"]
        );
    }

    #[test]
    fn each_storage_choice_writes_a_loadable_driver() {
        for (choice, driver, url) in [
            (StorageChoice::Embedded, "postgres-embedded", None),
            (
                StorageChoice::Postgres("postgres://u@db:5432/nm".to_owned()),
                "postgres",
                Some("postgres://u@db:5432/nm"),
            ),
            (StorageChoice::Sqlite, "sqlite", None),
        ] {
            let mut a = answers();
            a.storage = choice;
            let cfg = build_config(&a);
            assert_eq!(validate_built_config(&cfg, "/home/x"), None, "{driver}");
            assert_eq!(cfg.get("storage_driver"), Some(&str_val(driver)));
            assert_eq!(cfg.get("database_url").and_then(JsonValue::as_str), url);
        }
        let labels = storage_labels(Some(88));
        assert!(labels[0].starts_with("Managed PostgreSQL (recommended)"));
        assert!(labels[0].contains("~88 MB"));
        assert_eq!(validate_postgres_url("postgresql://x/y"), None);
        assert!(validate_postgres_url("sqlite:///x").is_some());
    }

    #[test]
    fn namespaces_and_ports_are_validated() {
        assert_eq!(
            parse_namespaces("a, b"),
            Ok(vec!["a".to_owned(), "b".to_owned()])
        );
        assert!(parse_namespaces("").is_err());
        assert!(parse_namespaces("a,a").is_err());
        assert!(parse_namespaces("-bad").is_err());
        assert!(validate_port("8787").is_none());
        assert!(validate_port("0").is_some());
        assert!(validate_port("70000").is_some());
        assert!(validate_url("ftp://x").is_some());
        assert!(validate_url("http://x:1/v1").is_none());
        assert!(validate_data_dir("relative").is_some());
        assert!(validate_data_dir("~/x").is_none());
    }

    #[test]
    fn quick_setup_reads_the_environment() {
        let env = env_of([
            ("BFM_LLM_API_KEY", "k"),
            ("BFM_LLM_BASE_URL", "http://127.0.0.1:11434/v1/"),
        ]);
        let q = read_quick_setup_env(&env);
        assert!(q.has_llm_key && !q.has_embedding_key);
        assert_eq!(q.llm_base_url.as_deref(), Some("http://127.0.0.1:11434/v1"));
        assert_eq!(quick_setup_models("http://127.0.0.1:11434/v1", &q), None);
        let bad = read_quick_setup_env(&env_of([("BFM_LLM_BASE_URL", "nope")]));
        assert_eq!(
            bad.llm_base_url_problem.as_deref(),
            Some("BFM_LLM_BASE_URL: that is not a URL")
        );
        assert_eq!(
            quick_setup_provider(true, &[CliBackend::Claude]),
            Some("openai")
        );
        assert_eq!(quick_setup_provider(false, &[]), None);
        assert_eq!(
            quick_setup_provider(false, &[CliBackend::Claude]),
            Some("claude")
        );
        assert_eq!(
            quick_setup_provider(false, &[CliBackend::Codex, CliBackend::OpenCode]),
            None
        );
    }

    fn prev_cfg(extra: &[(&str, JsonValue)]) -> Config {
        let mut a = answers();
        a.embedding_base_url = "http://127.0.0.1:11434/v1".to_owned();
        a.embedding_model = "nomic-embed-text".to_owned();
        a.embedding_dimensions = Some(768);
        a.embedding_api_key = Some("sk-file".to_owned());
        let JsonValue::Object(mut f) = build_config(&a) else {
            panic!("config is not an object");
        };
        for (k, v) in extra {
            f.retain(|(n, _)| n != k);
            f.push(((*k).to_owned(), v.clone()));
        }
        parse_config(&JsonValue::Object(f), &Env::new(), "/home/x")
            .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[test]
    fn keyword_only_writes_no_embedding_endpoint() {
        let mut a = answers();
        a.keyword_only = true;
        let c = build_config(&a);
        assert_eq!(validate_built_config(&c, "/home/x"), None);
        assert_eq!(c.get("embedding_driver"), Some(&str_val("none")));
        for k in [
            "embedding_model",
            "embedding_base_url",
            "embedding_dimensions",
            "embedding_api_key",
        ] {
            assert!(c.get(k).is_none(), "{k}");
        }
        assert!(
            collected_secrets(&a)
                .iter()
                .all(|(k, _)| *k != "BFM_EMBEDDING_API_KEY")
        );
    }

    #[test]
    fn only_a_new_model_or_width_changes_the_space() {
        let prev = prev_cfg(&[]);
        let mut a = answers();
        a.embedding_model = "nomic-embed-text".to_owned();
        a.embedding_dimensions = Some(768);
        a.embedding_base_url = "http://127.0.0.1:11434/v1".to_owned();
        assert!(!space_changed(&prev, &a));
        a.embedding_base_url = "http://10.0.0.7:11434/v1".to_owned();
        assert!(!space_changed(&prev, &a));
        a.embedding_model = "mxbai-embed-large".to_owned();
        assert!(space_changed(&prev, &a));
        a.embedding_model = "nomic-embed-text".to_owned();
        a.embedding_dimensions = Some(384);
        assert!(space_changed(&prev, &a));
        a.keyword_only = true;
        assert!(!space_changed(&prev, &a));
        let none = prev_cfg(&[("embedding_driver", str_val("none"))]);
        a.keyword_only = false;
        assert!(space_changed(&none, &a));
    }

    #[test]
    fn the_store_is_the_same_only_when_driver_dir_and_url_match() {
        let a = prev_cfg(&[]);
        assert!(same_store(&a, &prev_cfg(&[])));
        assert!(!same_store(
            &a,
            &prev_cfg(&[("data_dir", str_val("/elsewhere"))])
        ));
        assert!(!same_store(
            &a,
            &prev_cfg(&[
                ("storage_driver", str_val("postgres")),
                ("database_url", str_val("postgres://u@db/x")),
            ])
        ));
    }

    #[test]
    fn keeping_the_previous_embedding_restores_it_without_env_keys() {
        let prev = prev_cfg(&[]);
        let mut a = answers();
        a.embedding_model = "mxbai-embed-large".to_owned();
        a.embedding_dimensions = Some(1024);
        keep_prev_embedding(&prev, &Env::new(), &mut a);
        assert_eq!(a.embedding_model, "nomic-embed-text");
        assert_eq!(a.embedding_dimensions, Some(768));
        assert_eq!(a.embedding_base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(a.embedding_api_key.as_deref(), Some("sk-file"));
        let env = env_of([("BFM_EMBEDDING_API_KEY", "sk-env")]);
        keep_prev_embedding(&prev, &env, &mut a);
        assert_eq!(a.embedding_api_key, None);
        let none = prev_cfg(&[("embedding_driver", str_val("none"))]);
        keep_prev_embedding(&none, &Env::new(), &mut a);
        assert!(a.keyword_only);
    }

    #[test]
    fn the_check_prompt_names_the_origin_and_the_billing_risk() {
        assert!(is_loopback_url("http://127.0.0.1:11434/v1"));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
        let local = check_prompt("http://localhost:11434/v1");
        assert!(local.contains("http://localhost:11434") && local.contains("this machine"));
        let remote = check_prompt("https://api.openai.com/v1");
        assert!(remote.contains("https://api.openai.com") && remote.contains("bill"));
    }

    #[test]
    fn the_reembed_prompt_names_the_origin_and_the_billing_risk() {
        let local = reembed_prompt("http://localhost:11434/v1");
        assert!(local.contains("http://localhost:11434") && local.contains("this machine"));
        let remote = reembed_prompt("https://api.openai.com/v1");
        assert!(remote.contains("https://api.openai.com") && remote.contains("bill"));
    }

    fn route(job: &'static str, p: &str, m: &str) -> (&'static str, String, String) {
        (job, p.to_owned(), m.to_owned())
    }

    #[test]
    fn defaults_write_no_route_keys() {
        let cfg = build_config(&answers());
        assert_eq!(validate_built_config(&cfg, "/home/x"), None);
        for (_, p, m) in ROUTE_KEYS {
            assert!(cfg.get(p).is_none() && cfg.get(m).is_none());
        }
        let mut a = answers();
        a.routes = vec![route("judge", "openai", "m1")];
        let same = build_config(&a);
        assert!(same.get("judge_provider").is_none() && same.get("judge_model").is_none());
    }

    #[test]
    fn overrides_write_only_the_differing_keys_and_show_two_routes() {
        let mut a = answers();
        a.llm_base_url = Some("http://127.0.0.1:11434/v1".to_owned());
        a.routes = vec![
            route("judge", "claude", "j"),
            route("extraction", "codex", "x"),
        ];
        let cfg = build_config(&a);
        assert_eq!(validate_built_config(&cfg, "/home/x"), None);
        assert_eq!(cfg.get("judge_provider"), Some(&str_val("claude")));
        assert_eq!(cfg.get("judge_model"), Some(&str_val("j")));
        assert_eq!(cfg.get("extraction_provider"), Some(&str_val("codex")));
        assert_eq!(cfg.get("extraction_model"), Some(&str_val("x")));
        let r = review_lines(&a, None, None, &[]);
        let ex = r.iter().find(|l| l.contains("extraction: codex / x"));
        let ju = r.iter().find(|l| l.contains("judge: claude / j"));
        assert!(ex.is_some_and(|l| l.contains("via the provider codex")));
        assert!(ju.is_some_and(|l| l.contains("via the provider claude")));
        a.routes.clear();
        let local = review_lines(&a, None, None, &[]);
        assert!(
            local
                .iter()
                .any(|l| l.contains("extraction: openai / m1; text stays on this machine"))
        );
    }

    #[test]
    fn claude_or_opencode_default_needs_an_extraction_route() {
        let mut a = answers();
        a.llm_provider = "claude".to_owned();
        assert!(route_problem(&a).is_some());
        a.routes = vec![route("judge", "codex", "j")];
        assert!(route_problem(&a).is_some());
        a.routes = vec![route("extraction", "claude", "x")];
        assert!(route_problem(&a).is_some());
        a.routes = vec![route("extraction", "codex", "x")];
        assert_eq!(route_problem(&a), None);
        a.llm_provider = "opencode".to_owned();
        assert_eq!(route_problem(&a), None);
        a.routes.clear();
        assert!(route_problem(&a).is_some());
        a.llm_provider = "codex".to_owned();
        assert_eq!(route_problem(&a), None);
    }

    #[test]
    fn a_route_to_openai_under_another_default_carries_the_endpoint() {
        let mut a = answers();
        a.llm_provider = "claude".to_owned();
        a.routes = vec![route("extraction", "openai", "gpt")];
        let cfg = build_config(&a);
        assert_eq!(validate_built_config(&cfg, "/home/x"), None);
        assert_eq!(
            cfg.get("llm_base_url"),
            Some(&str_val("https://api.openai.com/v1"))
        );
        assert_eq!(cfg.get("llm_api_key"), Some(&str_val("sk-llm")));
    }

    #[test]
    fn merge_keeps_unowned_keys_and_secrets_byte_for_byte() {
        let existing = obj(vec![
            ("data_dir", str_val("/d")),
            ("database_url", str_val("postgres://u:pw@db/x")),
            ("model_fast", str_val("old")),
            ("llm_api_key", str_val("sk-old")),
            ("embedding_api_key", str_val("sk-emb-old")),
        ]);
        let mut a = answers();
        a.keyword_only = true;
        a.data_dir = "/other".to_owned();
        let merged = merge_config(&existing, &build_config(&a), &OWNED_KEYS);
        assert_eq!(merged.get("data_dir"), Some(&str_val("/d")));
        assert_eq!(
            merged.get("database_url"),
            Some(&str_val("postgres://u:pw@db/x"))
        );
        assert_eq!(merged.get("model_fast"), Some(&str_val("m1")));
        assert_eq!(merged.get("embedding_driver"), Some(&str_val("none")));
        assert!(merged.get("embedding_api_key").is_none());
        let other = obj(vec![("webhook_secret", str_val("s3"))]);
        let m2 = merge_config(&other, &build_config(&answers()), &OWNED_KEYS);
        assert_eq!(m2.get("webhook_secret"), Some(&str_val("s3")));
    }

    #[test]
    fn the_review_is_unverified_unknown_billing_and_warns_on_reembedding() {
        let existing = obj(vec![
            ("embedding_model", str_val("nomic-embed-text")),
            ("llm_api_key", str_val("sk-old")),
        ]);
        let mut a = answers();
        a.llm_api_key = None;
        a.llm_base_url = Some("http://10.0.0.7:8000/v1".to_owned());
        let r = review_lines(&a, Some(&existing), None, &["model_fast".to_owned()]).join("\n");
        assert!(r.contains("configured, not verified"));
        assert!(r.contains("billing unknown") && !r.contains("billing API key"));
        assert!(r.contains("embedding_model: nomic-embed-text -> text-embedding-3-small"));
        assert!(r.contains("does not re-embed"));
        assert!(r.contains("llm_api_key: removed") && !r.contains("sk-"));
        assert!(r.contains("settings.toml sets model_fast"));
        let fresh = review_lines(&a, None, None, &[]).join("\n");
        assert!(!fresh.contains("does not re-embed"));
    }

    #[test]
    fn keeping_the_current_llm_restores_routes_and_a_restart_is_named() {
        let prev = prev_cfg(&[
            ("judge_provider", str_val("claude")),
            ("judge_model", str_val("j")),
        ]);
        let mut a = InitAnswers::default();
        keep_prev_llm(&prev, &Env::new(), &mut a);
        assert_eq!(a.llm_provider, "openai");
        assert_eq!(a.routes, vec![route("judge", "claude", "j")]);
        let env = env_of([("BFM_LLM_API_KEY", "sk-env")]);
        let mut keyed = prev_cfg(&[]);
        keyed.llm_api_key = Some("sk-env".to_owned());
        keep_prev_llm(&keyed, &env, &mut a);
        assert_eq!(a.llm_api_key, None);
        keep_prev_llm(&keyed, &Env::new(), &mut a);
        assert_eq!(a.llm_api_key.as_deref(), Some("sk-env"));
        assert_eq!(restart_hint(false, false), None);
        assert_eq!(restart_hint(true, false), Some("bfm restart"));
        assert_eq!(restart_hint(true, true), Some("bfm service restart"));
    }

    #[test]
    fn a_declined_probe_saves_and_reports_not_verified() {
        let g = gate(&Probe::Declined, false);
        assert!(g.save && g.auto_start);
        assert_eq!(
            final_line(&Probe::Declined, true),
            "BFM is running; models configured, not verified"
        );
        assert_eq!(
            final_line(&Probe::Passed, true),
            "BFM is running; models verified"
        );
        assert_eq!(
            final_line(&Probe::Passed, false),
            "Server setup complete, but BFM is not running yet."
        );
    }

    #[test]
    fn a_failed_probe_saves_only_when_asked_and_never_auto_starts() {
        let p = Probe::Failed(vec!["credentials", "incompatible"]);
        let no = gate(&p, false);
        assert!(!no.save && !no.auto_start);
        let yes = gate(&p, true);
        assert!(yes.save && !yes.auto_start);
        assert_eq!(
            final_line(&p, true),
            "Server setup complete, but verification failed: credentials, incompatible"
        );
    }
}
