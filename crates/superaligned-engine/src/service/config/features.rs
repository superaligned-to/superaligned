use std::fmt;
use std::net::{IpAddr, SocketAddr};

use serde_json::{Map, Value};

use crate::core::json::num;
use crate::core::telemetry::otlp::{
    parse_key_value_pairs, resolve_otlp_traces_endpoint, validate_otlp_url,
};
use crate::core::telemetry::{
    DEFAULT_ENGINE_SERVICE_NAME, DEFAULT_METRICS_PORT, TelemetrySettings,
};

use super::parse::is_loopback_host;
use super::validate::{enum_values, issue, type_name};

pub const EMBEDDINGS_API_KEY_ENV: &str = "SUPERALIGNED_EMBEDDINGS_API_KEY";
pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const DEFAULT_OLLAMA_MODEL: &str = "qwen3-embedding:0.6b";
pub const DEFAULT_LOCAL_TIMEOUT_MS: u64 = 20_000;
pub const DEFAULT_REMOTE_TIMEOUT_MS: u64 = 20_000;
pub const DEFAULT_MIN_COSINE: f64 = 0.38;
pub const DEFAULT_QWEN3_MIN_COSINE: f64 = 0.48;

#[must_use]
pub fn default_min_cosine_for(mode: EmbeddingMode, model: &str) -> f64 {
    let effective = if model.trim().is_empty() && mode == EmbeddingMode::Ollama {
        DEFAULT_OLLAMA_MODEL
    } else {
        model.trim()
    };
    if effective
        .to_ascii_lowercase()
        .starts_with("qwen3-embedding")
    {
        DEFAULT_QWEN3_MIN_COSINE
    } else {
        DEFAULT_MIN_COSINE
    }
}
pub const DEFAULT_CORROBORATION_THRESHOLD: u32 = 2;
pub const DEFAULT_DORMANCY_DAYS_EPHEMERAL: f64 = 14.0;
pub const DEFAULT_DORMANCY_DAYS_CODE: f64 = 28.0;
pub const METRICS_ADDRESS_ENV: &str = "SUPERALIGNED_METRICS_ADDRESS";
pub const OTEL_EXPORTER_OTLP_ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";
pub const OTEL_EXPORTER_OTLP_TRACES_ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT";
pub const OTEL_EXPORTER_OTLP_HEADERS_ENV: &str = "OTEL_EXPORTER_OTLP_HEADERS";
pub const OTEL_SERVICE_NAME_ENV: &str = "OTEL_SERVICE_NAME";
pub const OTEL_RESOURCE_ATTRIBUTES_ENV: &str = "OTEL_RESOURCE_ATTRIBUTES";
pub const OTEL_TRACES_SAMPLER_ARG_ENV: &str = "OTEL_TRACES_SAMPLER_ARG";
pub const OTEL_SDK_DISABLED_ENV: &str = "OTEL_SDK_DISABLED";

pub fn parse_metrics_address(raw: &str, default_port: u16) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Ok(sock);
    }
    let bare = trimmed.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, default_port));
    }
    Err(format!(
        "must be an IP address or IP:port, such as 127.0.0.1:{default_port} or 0.0.0.0:{default_port}"
    ))
}

#[derive(Clone, PartialEq)]
pub struct TelemetryConfig {
    pub metrics_address: Option<String>,
    pub otlp_endpoint: Option<String>,
    pub otlp_traces_endpoint: Option<String>,
    pub otlp_headers: Vec<(String, String)>,
    pub service_name: String,
    pub resource_attributes: Vec<(String, String)>,
    pub sample_ratio: f64,
    pub sdk_disabled: bool,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            metrics_address: None,
            otlp_endpoint: None,
            otlp_traces_endpoint: None,
            otlp_headers: Vec::new(),
            service_name: DEFAULT_ENGINE_SERVICE_NAME.to_owned(),
            resource_attributes: Vec::new(),
            sample_ratio: 1.0,
            sdk_disabled: false,
        }
    }
}

impl fmt::Debug for TelemetryConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TelemetryConfig")
            .field("metrics_address", &self.metrics_address)
            .field("otlp_endpoint", &self.otlp_endpoint)
            .field("otlp_traces_endpoint", &self.otlp_traces_endpoint)
            .field("otlp_headers_count", &self.otlp_headers.len())
            .field("service_name", &self.service_name)
            .field("resource_attributes", &self.resource_attributes)
            .field("sample_ratio", &self.sample_ratio)
            .field("sdk_disabled", &self.sdk_disabled)
            .finish()
    }
}

impl TelemetryConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.metrics_address.is_none()
            && self.otlp_endpoint.is_none()
            && self.otlp_traces_endpoint.is_none()
            && self.otlp_headers.is_empty()
            && self.service_name == DEFAULT_ENGINE_SERVICE_NAME
            && self.resource_attributes.is_empty()
            && (self.sample_ratio - 1.0).abs() < f64::EPSILON
            && !self.sdk_disabled
    }

    pub fn metrics_socket_addr(&self) -> Result<Option<SocketAddr>, String> {
        self.metrics_address
            .as_deref()
            .map(|raw| parse_metrics_address(raw, DEFAULT_METRICS_PORT))
            .transpose()
    }

    pub fn to_settings(&self) -> Result<TelemetrySettings, String> {
        let otlp_endpoint = resolve_otlp_traces_endpoint(
            self.otlp_traces_endpoint.as_deref(),
            self.otlp_endpoint.as_deref(),
        )?;
        Ok(TelemetrySettings {
            otlp_endpoint,
            otlp_headers: self.otlp_headers.clone(),
            service_name: if self.service_name.trim().is_empty() {
                DEFAULT_ENGINE_SERVICE_NAME.to_owned()
            } else {
                self.service_name.trim().to_owned()
            },
            resource_attributes: self.resource_attributes.clone(),
            sample_ratio: self.sample_ratio,
            sdk_disabled: self.sdk_disabled,
        })
    }
}

const EMBEDDING_MODES: [&str; 3] = ["off", "ollama", "openai"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmbeddingMode {
    #[default]
    Off,
    Ollama,
    Openai,
}

impl EmbeddingMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            EmbeddingMode::Off => "off",
            EmbeddingMode::Ollama => "ollama",
            EmbeddingMode::Openai => "openai",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(EmbeddingMode::Off),
            "ollama" => Some(EmbeddingMode::Ollama),
            "openai" => Some(EmbeddingMode::Openai),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct EmbeddingsConfig {
    pub enabled: bool,
    pub mode: EmbeddingMode,
    pub base_url: Option<String>,
    pub model: String,
    pub dimensions: Option<usize>,
    pub api_key: Option<String>,
    pub timeout_ms: Option<u64>,
    pub min_cosine: f64,
}

impl Default for EmbeddingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: EmbeddingMode::Off,
            base_url: None,
            model: String::new(),
            dimensions: None,
            api_key: None,
            timeout_ms: None,
            min_cosine: DEFAULT_MIN_COSINE,
        }
    }
}

impl fmt::Debug for EmbeddingsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddingsConfig")
            .field("enabled", &self.enabled)
            .field("mode", &self.mode)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("dimensions", &self.dimensions)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("timeout_ms", &self.timeout_ms)
            .field("min_cosine", &self.min_cosine)
            .finish()
    }
}

impl EmbeddingsConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        !self.enabled
            && self.mode == EmbeddingMode::Off
            && self.base_url.is_none()
            && self.model.is_empty()
            && self.dimensions.is_none()
            && self.api_key.is_none()
            && self.timeout_ms.is_none()
            && (self.min_cosine - DEFAULT_MIN_COSINE).abs() < f64::EPSILON
    }

    #[must_use]
    pub fn effective_base_url(&self) -> Option<String> {
        if let Some(url) = &self.base_url
            && !url.trim().is_empty()
        {
            return Some(url.trim().trim_end_matches('/').to_owned());
        }
        match self.mode {
            EmbeddingMode::Ollama => Some(DEFAULT_OLLAMA_BASE_URL.to_owned()),
            EmbeddingMode::Openai => Some(DEFAULT_OPENAI_BASE_URL.to_owned()),
            EmbeddingMode::Off => None,
        }
    }

    #[must_use]
    pub fn effective_model(&self) -> String {
        if !self.model.trim().is_empty() {
            return self.model.trim().to_owned();
        }
        if self.mode == EmbeddingMode::Ollama {
            return DEFAULT_OLLAMA_MODEL.to_owned();
        }
        String::new()
    }

    #[must_use]
    pub fn model_identity(&self) -> String {
        let model = self.effective_model();
        match self.dimensions {
            Some(dims) if !model.is_empty() => format!("{model}@{dims}"),
            _ => model,
        }
    }

    #[must_use]
    pub fn effective_timeout_ms(&self) -> u64 {
        if let Some(ms) = self.timeout_ms {
            return ms;
        }
        let loopback = self
            .effective_base_url()
            .and_then(|raw| url::Url::parse(&raw).ok())
            .and_then(|parsed| parsed.host_str().map(is_loopback_host))
            .unwrap_or(false);
        if loopback {
            DEFAULT_LOCAL_TIMEOUT_MS
        } else {
            DEFAULT_REMOTE_TIMEOUT_MS
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled
            && self.mode != EmbeddingMode::Off
            && self.effective_base_url().is_some()
            && !self.effective_model().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LearningConfig {
    pub enabled: bool,
    pub type_decay: bool,
    pub candidate_filtering: bool,
    pub contradiction_suppression: bool,
    pub corroboration_threshold: u32,
    pub dormancy_days_ephemeral: f64,
    pub dormancy_days_code: f64,
}

impl Default for LearningConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            type_decay: true,
            candidate_filtering: true,
            contradiction_suppression: true,
            corroboration_threshold: DEFAULT_CORROBORATION_THRESHOLD,
            dormancy_days_ephemeral: DEFAULT_DORMANCY_DAYS_EPHEMERAL,
            dormancy_days_code: DEFAULT_DORMANCY_DAYS_CODE,
        }
    }
}

impl LearningConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.enabled
            && self.type_decay
            && self.candidate_filtering
            && self.contradiction_suppression
            && self.corroboration_threshold == DEFAULT_CORROBORATION_THRESHOLD
            && (self.dormancy_days_ephemeral - DEFAULT_DORMANCY_DAYS_EPHEMERAL).abs() < f64::EPSILON
            && (self.dormancy_days_code - DEFAULT_DORMANCY_DAYS_CODE).abs() < f64::EPSILON
    }

    #[must_use]
    pub fn effective_type_decay(&self) -> bool {
        self.enabled && self.type_decay
    }

    #[must_use]
    pub fn effective_candidate_filtering(&self) -> bool {
        self.enabled && self.candidate_filtering
    }

    #[must_use]
    pub fn effective_contradiction_suppression(&self) -> bool {
        self.enabled && self.contradiction_suppression
    }
}

pub(crate) fn validate_embeddings(path: &mut Vec<String>, value: &Value, issues: &mut Vec<String>) {
    let Value::Object(map) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    let allowed = [
        "enabled",
        "mode",
        "base_url",
        "model",
        "dimensions",
        "api_key",
        "timeout_ms",
        "min_cosine",
    ];
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            path.push(key.clone());
            issue(issues, path, "Unrecognized key in embeddings config");
            path.pop();
        }
    }
    if let Some(v) = map.get("enabled")
        && !v.is_boolean()
    {
        path.push("enabled".to_owned());
        issue(
            issues,
            path,
            format!("Expected boolean, received {}", type_name(v)),
        );
        path.pop();
    }
    if let Some(v) = map.get("mode") {
        path.push("mode".to_owned());
        match v.as_str() {
            Some(s) if EMBEDDING_MODES.contains(&s) => {}
            Some(s) => issue(
                issues,
                path,
                format!(
                    "Invalid enum value. Expected {}, received '{s}'",
                    enum_values(&EMBEDDING_MODES)
                ),
            ),
            None => issue(
                issues,
                path,
                format!(
                    "Expected {}, received {}",
                    enum_values(&EMBEDDING_MODES),
                    type_name(v)
                ),
            ),
        }
        path.pop();
    }
    if let Some(v) = map.get("base_url") {
        path.push("base_url".to_owned());
        match v.as_str() {
            Some(s) => match url::Url::parse(s) {
                Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => {}
                Ok(_) => issue(issues, path, "must be an http or https url with a host"),
                Err(_) => issue(issues, path, "Invalid url"),
            },
            None => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(v)),
            ),
        }
        path.pop();
    }
    for str_key in ["model", "api_key"] {
        if let Some(v) = map.get(str_key) {
            path.push(str_key.to_owned());
            if !v.is_string() {
                issue(
                    issues,
                    path,
                    format!("Expected string, received {}", type_name(v)),
                );
            }
            path.pop();
        }
    }
    if let Some(v) = map.get("dimensions") {
        path.push("dimensions".to_owned());
        match v.as_u64() {
            Some(n) if (16..=4096).contains(&n) => {}
            _ => issue(issues, path, "must be an integer in [16, 4096]"),
        }
        path.pop();
    }
    if let Some(v) = map.get("timeout_ms") {
        path.push("timeout_ms".to_owned());
        match v.as_u64() {
            Some(n) if (10..=60_000).contains(&n) => {}
            _ => issue(issues, path, "must be an integer in [10, 60000]"),
        }
        path.pop();
    }
    if let Some(v) = map.get("min_cosine") {
        path.push("min_cosine".to_owned());
        match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => {}
            _ => issue(issues, path, "must be a number in [0.0, 1.0]"),
        }
        path.pop();
    }
}

pub(crate) fn validate_learning(path: &mut Vec<String>, value: &Value, issues: &mut Vec<String>) {
    let Value::Object(map) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    let allowed = [
        "enabled",
        "type_decay",
        "candidate_filtering",
        "contradiction_suppression",
        "corroboration_threshold",
        "dormancy_days_ephemeral",
        "dormancy_days_code",
    ];
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            path.push(key.clone());
            issue(issues, path, "Unrecognized key in learning config");
            path.pop();
        }
    }
    for bool_key in [
        "enabled",
        "type_decay",
        "candidate_filtering",
        "contradiction_suppression",
    ] {
        if let Some(v) = map.get(bool_key)
            && !v.is_boolean()
        {
            path.push(bool_key.to_owned());
            issue(
                issues,
                path,
                format!("Expected boolean, received {}", type_name(v)),
            );
            path.pop();
        }
    }
    if let Some(v) = map.get("corroboration_threshold") {
        path.push("corroboration_threshold".to_owned());
        match v.as_u64() {
            Some(n) if (1..=20).contains(&n) => {}
            _ => issue(issues, path, "must be an integer in [1, 20]"),
        }
        path.pop();
    }
    if let Some(v) = map.get("dormancy_days_ephemeral") {
        path.push("dormancy_days_ephemeral".to_owned());
        match v.as_f64() {
            Some(n) if n.is_finite() && (1.0..=3650.0).contains(&n) => {}
            _ => issue(issues, path, "must be a number in [1.0, 3650.0]"),
        }
        path.pop();
    }
    if let Some(v) = map.get("dormancy_days_code") {
        path.push("dormancy_days_code".to_owned());
        match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=3650.0).contains(&n) => {}
            _ => issue(issues, path, "must be a number in [0.0, 3650.0]"),
        }
        path.pop();
    }
}

pub(crate) fn validate_telemetry(path: &mut Vec<String>, value: &Value, issues: &mut Vec<String>) {
    let Value::Object(map) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    let allowed = [
        "metrics_address",
        "otlp_endpoint",
        "service_name",
        "sample_ratio",
    ];
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            path.push(key.clone());
            issue(issues, path, "Unrecognized key in telemetry config");
            path.pop();
        }
    }
    if let Some(v) = map.get("metrics_address") {
        path.push("metrics_address".to_owned());
        match v.as_str() {
            Some(s) => {
                if let Err(err) = parse_metrics_address(s, DEFAULT_METRICS_PORT) {
                    issue(issues, path, err);
                }
            }
            None => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(v)),
            ),
        }
        path.pop();
    }
    if let Some(v) = map.get("otlp_endpoint") {
        path.push("otlp_endpoint".to_owned());
        match v.as_str() {
            Some(s) => {
                if let Err(err) = validate_otlp_url(s, "otlp_endpoint") {
                    issue(issues, path, err);
                }
            }
            None => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(v)),
            ),
        }
        path.pop();
    }
    if let Some(v) = map.get("service_name") {
        path.push("service_name".to_owned());
        match v.as_str() {
            Some(s) if !s.trim().is_empty() => {}
            Some(_) => issue(issues, path, "String must contain at least 1 character(s)"),
            None => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(v)),
            ),
        }
        path.pop();
    }
    if let Some(v) = map.get("sample_ratio") {
        path.push("sample_ratio".to_owned());
        match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=1.0).contains(&n) => {}
            _ => issue(issues, path, "must be a number in [0.0, 1.0]"),
        }
        path.pop();
    }
}

pub(crate) fn telemetry_of(object: &Map<String, Value>) -> TelemetryConfig {
    let Some(Value::Object(map)) = object.get("telemetry") else {
        return TelemetryConfig::default();
    };
    let def = TelemetryConfig::default();
    let metrics_address = map
        .get("metrics_address")
        .and_then(Value::as_str)
        .and_then(|s| parse_metrics_address(s, DEFAULT_METRICS_PORT).ok())
        .map(|sock| sock.to_string());
    let otlp_endpoint = map
        .get("otlp_endpoint")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let service_name = map
        .get("service_name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or(def.service_name);
    let sample_ratio = map
        .get("sample_ratio")
        .and_then(Value::as_f64)
        .unwrap_or(def.sample_ratio);
    TelemetryConfig {
        metrics_address,
        otlp_endpoint,
        otlp_traces_endpoint: None,
        otlp_headers: Vec::new(),
        service_name,
        resource_attributes: Vec::new(),
        sample_ratio,
        sdk_disabled: false,
    }
}

pub(crate) fn apply_telemetry_env(
    cfg: &mut TelemetryConfig,
    env: &crate::core::compat::Env,
) -> Result<(), String> {
    let read = |name: &str| {
        crate::core::compat::env_value(env, name)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    if let Some(raw) = read(METRICS_ADDRESS_ENV) {
        let sock = parse_metrics_address(&raw, DEFAULT_METRICS_PORT)
            .map_err(|e| format!("{METRICS_ADDRESS_ENV} \"{raw}\": {e}"))?;
        cfg.metrics_address = Some(sock.to_string());
    }
    if let Some(raw) = read(OTEL_EXPORTER_OTLP_ENDPOINT_ENV) {
        validate_otlp_url(&raw, OTEL_EXPORTER_OTLP_ENDPOINT_ENV)?;
        cfg.otlp_endpoint = Some(raw);
    }
    if let Some(raw) = read(OTEL_EXPORTER_OTLP_TRACES_ENDPOINT_ENV) {
        validate_otlp_url(&raw, OTEL_EXPORTER_OTLP_TRACES_ENDPOINT_ENV)?;
        cfg.otlp_traces_endpoint = Some(raw);
    }
    if let Some(raw) = read(OTEL_EXPORTER_OTLP_HEADERS_ENV) {
        cfg.otlp_headers = parse_key_value_pairs(&raw);
    }
    if let Some(raw) = read(OTEL_SERVICE_NAME_ENV) {
        cfg.service_name = raw;
    }
    if let Some(raw) = read(OTEL_RESOURCE_ATTRIBUTES_ENV) {
        cfg.resource_attributes = parse_key_value_pairs(&raw);
    }
    if let Some(raw) = read(OTEL_TRACES_SAMPLER_ARG_ENV) {
        let ratio = raw.parse::<f64>().map_err(|_| {
            format!("{OTEL_TRACES_SAMPLER_ARG_ENV} must be a number in [0.0, 1.0], got \"{raw}\"")
        })?;
        if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
            return Err(format!(
                "{OTEL_TRACES_SAMPLER_ARG_ENV} must be a number in [0.0, 1.0], got \"{raw}\""
            ));
        }
        cfg.sample_ratio = ratio;
    }
    if let Some(raw) = read(OTEL_SDK_DISABLED_ENV) {
        match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => cfg.sdk_disabled = true,
            "false" | "0" | "no" => cfg.sdk_disabled = false,
            _ => {
                return Err(format!(
                    "{OTEL_SDK_DISABLED_ENV} must be true or false, got \"{raw}\""
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn telemetry_json(cfg: &TelemetryConfig) -> Value {
    let mut map = Map::new();
    if let Some(addr) = &cfg.metrics_address {
        map.insert("metrics_address".to_owned(), Value::String(addr.clone()));
    }
    if let Some(endpoint) = &cfg.otlp_endpoint {
        map.insert("otlp_endpoint".to_owned(), Value::String(endpoint.clone()));
    }
    if cfg.service_name != DEFAULT_ENGINE_SERVICE_NAME {
        map.insert(
            "service_name".to_owned(),
            Value::String(cfg.service_name.clone()),
        );
    }
    if (cfg.sample_ratio - 1.0).abs() >= f64::EPSILON {
        map.insert("sample_ratio".to_owned(), num(cfg.sample_ratio));
    }
    Value::Object(map)
}

pub(crate) fn embeddings_of(object: &Map<String, Value>) -> EmbeddingsConfig {
    let Some(Value::Object(map)) = object.get("embeddings") else {
        return EmbeddingsConfig::default();
    };
    let enabled = map.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let base_url = map
        .get("base_url")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mode = match map.get("mode").and_then(Value::as_str) {
        Some(raw) => EmbeddingMode::parse(raw).unwrap_or(EmbeddingMode::Off),
        None if enabled => {
            if base_url.is_some() {
                EmbeddingMode::Openai
            } else {
                EmbeddingMode::Ollama
            }
        }
        None => EmbeddingMode::Off,
    };
    let model = map
        .get("model")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let dimensions = map
        .get("dimensions")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let api_key = map
        .get("api_key")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let timeout_ms = map.get("timeout_ms").and_then(Value::as_u64);
    let default_cos = default_min_cosine_for(mode, &model);
    let min_cosine = map
        .get("min_cosine")
        .and_then(Value::as_f64)
        .unwrap_or(default_cos);
    EmbeddingsConfig {
        enabled,
        mode,
        base_url,
        model,
        dimensions,
        api_key,
        timeout_ms,
        min_cosine,
    }
}

pub(crate) fn embeddings_json(cfg: &EmbeddingsConfig) -> Value {
    let mut map = Map::new();
    map.insert("enabled".to_owned(), Value::Bool(cfg.enabled));
    map.insert(
        "mode".to_owned(),
        Value::String(cfg.mode.as_str().to_owned()),
    );
    if let Some(url) = &cfg.base_url {
        map.insert("base_url".to_owned(), Value::String(url.clone()));
    }
    if !cfg.model.is_empty() {
        map.insert("model".to_owned(), Value::String(cfg.model.clone()));
    }
    if let Some(dims) = cfg.dimensions {
        map.insert("dimensions".to_owned(), num(dims as f64));
    }
    if let Some(timeout) = cfg.timeout_ms {
        map.insert("timeout_ms".to_owned(), num(timeout as f64));
    }
    map.insert("min_cosine".to_owned(), num(cfg.min_cosine));
    Value::Object(map)
}

pub(crate) fn learning_of(object: &Map<String, Value>) -> LearningConfig {
    let Some(Value::Object(map)) = object.get("learning") else {
        return LearningConfig::default();
    };
    let def = LearningConfig::default();
    LearningConfig {
        enabled: map
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(def.enabled),
        type_decay: map
            .get("type_decay")
            .and_then(Value::as_bool)
            .unwrap_or(def.type_decay),
        candidate_filtering: map
            .get("candidate_filtering")
            .and_then(Value::as_bool)
            .unwrap_or(def.candidate_filtering),
        contradiction_suppression: map
            .get("contradiction_suppression")
            .and_then(Value::as_bool)
            .unwrap_or(def.contradiction_suppression),
        corroboration_threshold: map
            .get("corroboration_threshold")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(def.corroboration_threshold),
        dormancy_days_ephemeral: map
            .get("dormancy_days_ephemeral")
            .and_then(Value::as_f64)
            .unwrap_or(def.dormancy_days_ephemeral),
        dormancy_days_code: map
            .get("dormancy_days_code")
            .and_then(Value::as_f64)
            .unwrap_or(def.dormancy_days_code),
    }
}

pub(crate) fn learning_json(cfg: &LearningConfig) -> Value {
    let mut map = Map::new();
    map.insert("enabled".to_owned(), Value::Bool(cfg.enabled));
    map.insert("type_decay".to_owned(), Value::Bool(cfg.type_decay));
    map.insert(
        "candidate_filtering".to_owned(),
        Value::Bool(cfg.candidate_filtering),
    );
    map.insert(
        "contradiction_suppression".to_owned(),
        Value::Bool(cfg.contradiction_suppression),
    );
    map.insert(
        "corroboration_threshold".to_owned(),
        num(f64::from(cfg.corroboration_threshold)),
    );
    map.insert(
        "dormancy_days_ephemeral".to_owned(),
        num(cfg.dormancy_days_ephemeral),
    );
    map.insert("dormancy_days_code".to_owned(), num(cfg.dormancy_days_code));
    Value::Object(map)
}
