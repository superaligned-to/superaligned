use std::fs;

use memory_core::js_json::JsonValue;
use memory_service::env_compat::{Env, env_value};

use super::plan::path_join;

pub const DEFAULT_TIMEOUT_MS: u64 = 8000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSettings {
    pub url: Option<String>,
    pub aclp_url: Option<String>,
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
        aclp_url: env_value(env, "MEMORY_ACLP_URL").or_else(|| str_of(&file, "aclpUrl")),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_aclp_endpoint_comes_from_the_file_unless_the_environment_overrides_it() {
        let raw = Some(r#"{"url":"http://127.0.0.1:8787","aclpUrl":"http://127.0.0.1:8788/aclp"}"#);

        assert_eq!(
            parse_settings(&Env::new(), raw).aclp_url.as_deref(),
            Some("http://127.0.0.1:8788/aclp")
        );

        let mut env = Env::new();

        env.insert(
            "MEMORY_ACLP_URL".to_owned(),
            "http://127.0.0.1:9/aclp".to_owned(),
        );
        assert_eq!(
            parse_settings(&env, raw).aclp_url.as_deref(),
            Some("http://127.0.0.1:9/aclp")
        );
        assert_eq!(parse_settings(&Env::new(), Some("{}")).aclp_url, None);
    }
}
