use std::fs;

use memory_core::js_json::JsonValue;
use memory_service::env_compat::{Env, env_value};

use super::plan::{path_dirname, path_join};

pub const DEFAULT_TIMEOUT_MS: u64 = 8000;
pub const CREDENTIAL_FILE_NAME: &str = "harness-credential.json";
pub const CREDENTIAL_ERROR_FILE_NAME: &str = "harness-error.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSettings {
    pub url: Option<String>,
    pub token: Option<String>,
    pub client_id: Option<String>,
    pub namespace: String,
    pub timeout_ms: u64,
}

pub fn settings_path(env: &Env, home: &str) -> String {
    env_value(env, "MEMORY_HARNESS_CONFIG")
        .unwrap_or_else(|| path_join(&[home, ".memory", "harness.json"]))
}

fn as_object(raw: Option<&str>) -> Vec<(String, JsonValue)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    match JsonValue::from_json_str(raw) {
        Ok(JsonValue::Object(o)) => o,
        _ => Vec::new(),
    }
}

fn pick<'a>(file: &'a [(String, JsonValue)], k: &str) -> Option<&'a JsonValue> {
    file.iter().find(|(key, _)| key == k).map(|(_, v)| v)
}

fn str_of(file: &[(String, JsonValue)], k: &str) -> Option<String> {
    match pick(file, k) {
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => None,
    }
}

pub fn parse_settings(env: &Env, raw: Option<&str>) -> HarnessSettings {
    parse_settings_with(env, raw)
}

pub fn parse_settings_with(env: &Env, raw: Option<&str>) -> HarnessSettings {
    let file = as_object(raw);
    let timeout = match env_value(env, "MEMORY_TIMEOUT_MS") {
        Some(s) => JsonValue::String(s).to_number(),
        None => pick(&file, "timeoutMs").map_or(f64::NAN, JsonValue::to_number),
    };
    HarnessSettings {
        url: env_value(env, "MEMORY_URL").or_else(|| str_of(&file, "url")),
        token: env_value(env, "MEMORY_TOKEN").or_else(|| str_of(&file, "token")),
        client_id: env_value(env, "MEMORY_CLIENT_ID")
            .or_else(|| str_of(&file, "clientId"))
            .filter(|id| !id.is_empty()),
        namespace: env_value(env, "MEMORY_NAMESPACE")
            .or_else(|| str_of(&file, "namespace"))
            .unwrap_or_else(|| "default".to_owned()),
        timeout_ms: if timeout.is_finite() && timeout.fract() == 0.0 && timeout > 0.0 {
            timeout as u64
        } else {
            DEFAULT_TIMEOUT_MS
        },
    }
}

pub fn read_settings(env: &Env, home: &str) -> HarnessSettings {
    let raw = fs::read(settings_path(env, home))
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    parse_settings_with(env, raw.as_deref())
}

pub fn credential_path(env: &Env, home: &str) -> String {
    path_join(&[
        &path_dirname(&settings_path(env, home)),
        CREDENTIAL_FILE_NAME,
    ])
}

pub fn error_path(env: &Env, home: &str) -> String {
    path_join(&[
        &path_dirname(&settings_path(env, home)),
        CREDENTIAL_ERROR_FILE_NAME,
    ])
}
