use std::path::Path;

use memory_core::js_json::JsonValue;
use memory_service::config::{Config, expand_tilde, parse_config, secret_env_value};
use memory_service::decide::select::{API_KEY_ENV, DecisionConfig, DecisionProvider};
use memory_service::env_compat::{Env, env_value};
use url::Url;

use super::store_write::{obj, str_val};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum StorageChoice {
    #[default]
    Embedded,
    Postgres(String),
    Sqlite,
    Filesystem,
}

impl StorageChoice {
    #[must_use]
    pub fn driver(&self) -> &'static str {
        match self {
            Self::Embedded => "postgres-embedded",
            Self::Postgres(_) => "postgres",
            Self::Sqlite => "sqlite",
            Self::Filesystem => "filesystem",
        }
    }
}

#[must_use]
pub fn storage_labels(download_mb: Option<u64>, existing: usize) -> Vec<String> {
    let size = download_mb.map_or_else(String::new, |mb| format!("~{mb} MB, "));
    let files = if existing > 0 {
        format!("Plain files  (keeps the {existing} memories already in the data directory)")
    } else {
        "Plain files  (markdown + JSONL in the data directory, no database)".to_owned()
    };
    vec![
        format!(
            "Managed PostgreSQL (recommended)  (memory downloads PostgreSQL 18, {size}into ~/.memory/postgres and runs it with `serve`)"
        ),
        "Existing PostgreSQL  (paste a postgres:// URL; pgvector used when available)".to_owned(),
        "SQLite file  (one file, no server: <data directory>/memory.sqlite3)".to_owned(),
        files,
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
    pub namespaces: Vec<String>,
    pub listen_address: String,
    pub listen_port: u16,
    pub janitor_applies: Option<bool>,
    pub decision_provider: DecisionProvider,
    pub decision_base_url: Option<String>,
    pub decision_model: Option<String>,
    pub decision_api_key: Option<String>,
}

pub struct LocalRuntime {
    pub label: &'static str,
    pub base_url: &'static str,
    pub model_hint: &'static str,
}

pub const LOCAL_RUNTIMES: [LocalRuntime; 4] = [
    LocalRuntime {
        label: "Ollama",
        base_url: "http://127.0.0.1:11434/v1",
        model_hint: "qwen2.5:7b",
    },
    LocalRuntime {
        label: "llama.cpp server",
        base_url: "http://127.0.0.1:8080/v1",
        model_hint: "local-model",
    },
    LocalRuntime {
        label: "LM Studio",
        base_url: "http://127.0.0.1:1234/v1",
        model_hint: "local-model",
    },
    LocalRuntime {
        label: "vLLM",
        base_url: "http://127.0.0.1:8000/v1",
        model_hint: "local-model",
    },
];

pub fn schema_defaults() -> Config {
    let raw = obj(vec![("embeddingApiKey", str_val("x"))]);
    match parse_config(&raw, &Env::new(), "/") {
        Ok(c) => c,
        Err(e) => panic!("config defaults do not parse: {}", e.text()),
    }
}

pub struct Defaults {
    pub data_dir: &'static str,
    pub token_store_path: &'static str,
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
        data_dir: "~/.memory/data",
        token_store_path: "~/.memory/tokens.json",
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

pub const CLAUDE_TERMS_NOTE: &str = "memory will run `claude -p` in the background with this machine's Claude Code login,\nwith no tools, no MCP servers and no hooks. Every observer and janitor call counts\nagainst that plan's usage limits, and Anthropic's terms for the plan govern automated\nuse: read the Consumer Terms (https://www.anthropic.com/legal/consumer-terms) or your\norganization's agreement before leaving it on.";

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
    let raw = read("MEMORY_LLM_BASE_URL");
    let problem = raw.as_deref().and_then(validate_url);
    QuickSetupEnv {
        has_llm_key: has("llmApiKey"),
        has_embedding_key: has("embeddingApiKey"),
        llm_base_url: match (&raw, &problem) {
            (Some(r), None) => Some(r.trim_end_matches('/').to_owned()),
            _ => None,
        },
        llm_base_url_problem: problem.map(|p| format!("MEMORY_LLM_BASE_URL: {p}")),
        model_fast: read("MEMORY_MODEL_FAST"),
        model_deep: read("MEMORY_MODEL_DEEP"),
    }
}

pub fn quick_setup_models(base_url: &str, env: &QuickSetupEnv) -> Option<(String, String)> {
    if let Some(r) = LOCAL_RUNTIMES.iter().find(|r| r.base_url == base_url) {
        return Some((r.model_hint.to_owned(), r.model_hint.to_owned()));
    }
    if let (Some(f), Some(d)) = (&env.model_fast, &env.model_deep) {
        return Some((f.clone(), d.clone()));
    }
    if base_url == schema_defaults().llm_base_url {
        let d = defaults();
        return Some((d.model_fast, d.model_deep));
    }
    None
}

pub const DECISION_CHOICES: [(&str, DecisionProvider); 4] = [
    (
        "Jev  (typesafe.ai; a probability per option)",
        DecisionProvider::Jev,
    ),
    (
        "OpenAI Decisions  (gpt-6-luna; a probability per option)",
        DecisionProvider::OpenAi,
    ),
    (
        "Use my chat model  (labels only, no probabilities, no extra key)",
        DecisionProvider::Chat,
    ),
    ("None  (keep today's behaviour)", DecisionProvider::None),
];

pub fn quick_setup_decision(env: &Env) -> DecisionConfig {
    DecisionConfig::from_env(env)
        .ok()
        .filter(|d| d.provider != DecisionProvider::None && d.api_key.is_some())
        .unwrap_or_default()
}

pub fn has_decision_env_key(env: &Env) -> bool {
    secret_env_value(env, "decisionApiKey").is_some_and(|v| !v.trim().is_empty())
}

pub fn decision_key_note(a: &InitAnswers, env: &Env) -> Option<(String, String)> {
    if !a.decision_provider.needs_key()
        || present(&a.decision_api_key).is_some()
        || !has_decision_env_key(env)
    {
        return None;
    }
    Some((
        format!(
            "{API_KEY_ENV} stayed in the environment and the file does not carry it.\nExport it wherever memory runs, such as the service's environment file."
        ),
        "Decision key".to_owned(),
    ))
}

pub fn default_config_path(cwd: &str) -> String {
    Path::new(cwd)
        .join("memory.json")
        .to_string_lossy()
        .into_owned()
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

pub fn build_config(a: &InitAnswers) -> JsonValue {
    let d = defaults();
    let mut c: Vec<(&str, JsonValue)> = vec![
        ("dataDir", str_val(&a.data_dir)),
        ("storageDriver", str_val(a.storage.driver())),
        ("tokenStorePath", str_val(d.token_store_path)),
        (
            "defaultNamespace",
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
        ("listenAddress", str_val(&a.listen_address)),
        ("listenPort", JsonValue::Number(f64::from(a.listen_port))),
    ];
    if let StorageChoice::Postgres(url) = &a.storage {
        c.push(("databaseUrl", str_val(url.trim())));
    }
    if a.janitor_applies != Some(true) {
        c.push(("maintenanceProposalOnly", JsonValue::Bool(true)));
    }
    c.push(("embeddingBaseUrl", str_val(&a.embedding_base_url)));
    c.push(("embeddingModel", str_val(&a.embedding_model)));
    if let Some(n) = a.embedding_dimensions {
        c.push(("embeddingDimensions", JsonValue::Number(f64::from(n))));
    }
    c.push(("llmProvider", str_val(&a.llm_provider)));
    c.push(("modelFast", str_val(&a.model_fast)));
    c.push(("modelDeep", str_val(&a.model_deep)));
    if a.llm_provider == "openai" {
        c.push((
            "llmBaseUrl",
            str_val(a.llm_base_url.as_deref().unwrap_or(d.embedding_base_url)),
        ));
    }
    if let Some(k) = present(&a.embedding_api_key) {
        c.push(("embeddingApiKey", str_val(&k)));
    }
    if let Some(k) = present(&a.llm_api_key)
        && a.llm_provider == "openai"
    {
        c.push(("llmApiKey", str_val(&k)));
    }
    if a.decision_provider != DecisionProvider::None {
        c.push(("decisionProvider", str_val(a.decision_provider.as_str())));
        if let Some(u) = present(&a.decision_base_url) {
            c.push(("decisionBaseUrl", str_val(&u)));
        }
        if let Some(m) = present(&a.decision_model) {
            c.push(("decisionModel", str_val(&m)));
        }
        if let Some(k) = present(&a.decision_api_key)
            && a.decision_provider.needs_key()
        {
            c.push(("decisionApiKey", str_val(&k)));
        }
    }
    obj(c)
}

pub fn collected_secrets(a: &InitAnswers) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(k) = present(&a.embedding_api_key) {
        out.push(("MEMORY_EMBEDDING_API_KEY", k));
    }
    if let Some(k) = present(&a.llm_api_key)
        && a.llm_provider == "openai"
    {
        out.push(("MEMORY_LLM_API_KEY", k));
    }
    if let Some(k) = present(&a.decision_api_key)
        && a.decision_provider.needs_key()
    {
        out.push((API_KEY_ENV, k));
    }
    out
}

pub fn validate_built_config(cfg: &JsonValue, home: &str) -> Option<String> {
    parse_config(cfg, &Env::new(), home)
        .err()
        .map(|e| e.text().to_owned())
}

pub fn directories_to_create(a: &InitAnswers) -> Vec<String> {
    let d = defaults();
    let tokens = expand_tilde(d.token_store_path);
    vec![
        expand_tilde(&a.data_dir),
        Path::new(&tokens)
            .parent()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
    ]
}

pub fn should_auto_start(doctor_exit_code: u32) -> bool {
    doctor_exit_code == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_service::env_compat::env_of;

    fn answers() -> InitAnswers {
        InitAnswers {
            data_dir: "~/.memory/data".to_owned(),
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
            namespaces: vec!["team".to_owned()],
            listen_address: "127.0.0.1".to_owned(),
            listen_port: 8787,
            janitor_applies: None,
            decision_provider: DecisionProvider::None,
            decision_base_url: None,
            decision_model: None,
            decision_api_key: None,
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
            cfg.get("storageDriver").and_then(JsonValue::as_str),
            Some("postgres-embedded")
        );
        assert!(cfg.get("databaseUrl").is_none());
        assert_eq!(
            cfg.get("maintenanceProposalOnly"),
            Some(&JsonValue::Bool(true))
        );
        assert_eq!(
            cfg.get("llmApiKey").and_then(JsonValue::as_str),
            Some("sk-llm")
        );
        let mut a = answers();
        a.janitor_applies = Some(true);
        assert!(build_config(&a).get("maintenanceProposalOnly").is_none());
        a.llm_provider = "codex".to_owned();
        let c = build_config(&a);
        assert!(c.get("llmApiKey").is_none());
        assert!(c.get("llmBaseUrl").is_none());
    }

    #[test]
    fn a_cli_backend_writes_its_provider_and_models_only() {
        let mut a = answers();
        a.llm_provider = "claude".to_owned();
        a.model_fast = "haiku".to_owned();
        a.model_deep = "sonnet".to_owned();
        let c = build_config(&a);
        assert_eq!(validate_built_config(&c, "/home/x"), None);
        assert_eq!(c.get("llmProvider"), Some(&str_val("claude")));
        assert_eq!(c.get("modelFast"), Some(&str_val("haiku")));
        assert!(c.get("llmApiKey").is_none() && c.get("llmBaseUrl").is_none());
        assert!(
            collected_secrets(&a)
                .iter()
                .all(|(k, _)| *k != "MEMORY_LLM_API_KEY")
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
            (StorageChoice::Filesystem, "filesystem", None),
        ] {
            let mut a = answers();
            a.storage = choice;
            let cfg = build_config(&a);
            assert_eq!(validate_built_config(&cfg, "/home/x"), None, "{driver}");
            assert_eq!(cfg.get("storageDriver"), Some(&str_val(driver)));
            assert_eq!(cfg.get("databaseUrl").and_then(JsonValue::as_str), url);
        }
        let labels = storage_labels(Some(88), 0);
        assert!(labels[0].starts_with("Managed PostgreSQL (recommended)"));
        assert!(labels[0].contains("~88 MB"));
        assert!(storage_labels(None, 12)[3].contains("keeps the 12 memories"));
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
            ("MEMORY_LLM_API_KEY", "k"),
            ("MEMORY_LLM_BASE_URL", "http://127.0.0.1:11434/v1/"),
        ]);
        let q = read_quick_setup_env(&env);
        assert!(q.has_llm_key && !q.has_embedding_key);
        assert_eq!(q.llm_base_url.as_deref(), Some("http://127.0.0.1:11434/v1"));
        assert_eq!(
            quick_setup_models("http://127.0.0.1:11434/v1", &q),
            Some(("qwen2.5:7b".to_owned(), "qwen2.5:7b".to_owned()))
        );
        assert_eq!(quick_setup_models("http://other/v1", &q), None);
        let bad = read_quick_setup_env(&env_of([("MEMORY_LLM_BASE_URL", "nope")]));
        assert_eq!(
            bad.llm_base_url_problem.as_deref(),
            Some("MEMORY_LLM_BASE_URL: that is not a URL")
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

    #[test]
    fn quick_setup_keeps_decisions_off_without_a_key_and_a_provider() {
        use memory_service::decide::select::PROVIDER_ENV;
        let p = |env: &Env| quick_setup_decision(env).provider;
        assert_eq!(p(&Env::new()), DecisionProvider::None);
        assert_eq!(p(&env_of([(API_KEY_ENV, "k")])), DecisionProvider::None);
        assert_eq!(p(&env_of([(PROVIDER_ENV, "jev")])), DecisionProvider::None);
        let d = quick_setup_decision(&env_of([(PROVIDER_ENV, "openai"), (API_KEY_ENV, "k")]));
        assert_eq!(d.provider, DecisionProvider::OpenAi);
        assert_eq!(d.base().as_deref(), Some("https://api.openai.com"));
    }

    fn decided(key: Option<&str>) -> InitAnswers {
        let mut a = answers();
        a.decision_provider = DecisionProvider::Jev;
        a.decision_base_url = Some("https://api.typesafe.ai".to_owned());
        a.decision_model = Some("jev-latest".to_owned());
        a.decision_api_key = key.map(str::to_owned);
        a
    }

    #[test]
    fn init_writes_the_decision_model_and_its_key() {
        let a = decided(Some(" sk-dec "));
        let cfg = build_config(&a);
        assert_eq!(validate_built_config(&cfg, "/home/x"), None);
        assert_eq!(cfg.get("decisionProvider"), Some(&str_val("jev")));
        assert_eq!(
            cfg.get("decisionBaseUrl"),
            Some(&str_val("https://api.typesafe.ai"))
        );
        assert_eq!(cfg.get("decisionModel"), Some(&str_val("jev-latest")));
        assert_eq!(cfg.get("decisionApiKey"), Some(&str_val("sk-dec")));
        assert!(collected_secrets(&a).contains(&(API_KEY_ENV, "sk-dec".to_owned())));
        let parsed =
            parse_config(&cfg, &Env::new(), "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(parsed.decision_provider, DecisionProvider::Jev);
        assert_eq!(parsed.decision_api_key.as_deref(), Some("sk-dec"));
        assert_eq!(decision_key_note(&a, &env_of([(API_KEY_ENV, "env")])), None);
    }

    #[test]
    fn init_never_writes_a_key_the_environment_holds() {
        let env = env_of([(API_KEY_ENV, "from-env")]);
        let a = decided(None);
        let cfg = build_config(&a);
        assert_eq!(cfg.get("decisionApiKey"), None);
        assert_eq!(cfg.get("decisionProvider"), Some(&str_val("jev")));
        assert!(collected_secrets(&a).iter().all(|(k, _)| *k != API_KEY_ENV));
        let (body, title) = decision_key_note(&a, &env).unwrap_or_else(|| panic!("no note"));
        assert_eq!(title, "Decision key");
        assert!(body.starts_with("MEMORY_DECISION_API_KEY stayed in the environment"));
        let parsed = parse_config(&cfg, &env, "/home/x").unwrap_or_else(|e| panic!("{}", e.text()));
        assert_eq!(parsed.decision_api_key.as_deref(), Some("from-env"));
    }

    #[test]
    fn no_decision_model_writes_no_decision_keys() {
        let cfg = build_config(&answers());
        assert!(
            cfg.as_object()
                .is_some_and(|o| o.iter().all(|(k, _)| !k.starts_with("decision")))
        );
        let mut chat = answers();
        chat.decision_provider = DecisionProvider::Chat;
        chat.decision_api_key = Some("ignored".to_owned());
        let cfg = build_config(&chat);
        assert_eq!(cfg.get("decisionProvider"), Some(&str_val("chat")));
        assert_eq!(cfg.get("decisionApiKey"), None);
    }
}
