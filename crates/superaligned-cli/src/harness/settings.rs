use std::fs;

use bfm_engine::core::compat::{Env, env_value};
use bfm_engine::core::toml_json;
use serde_json::{Map, Value};

use super::plan::path_join;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessSettings {
    pub url: Option<String>,
    pub token: Option<String>,
}

pub fn settings_path(env: &Env, home: &str) -> String {
    env_value(env, "BFM_HARNESS_CONFIG")
        .unwrap_or_else(|| path_join(&[&bfm_engine::core::compat::state_dir(home), "harness.toml"]))
}

fn as_object(raw: Option<&str>) -> Map<String, Value> {
    let Some(raw) = raw else {
        return Map::new();
    };
    let parsed = if raw.trim_start().starts_with('{') {
        serde_json::from_str::<Value>(raw).ok()
    } else {
        toml_json::parse(raw).ok()
    };
    match parsed {
        Some(Value::Object(o)) => o,
        _ => Map::new(),
    }
}

fn str_of(file: &Map<String, Value>, k: &str) -> Option<String> {
    match file.get(k) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

pub fn parse_settings_with(env: &Env, raw: Option<&str>) -> HarnessSettings {
    let file = as_object(raw);
    HarnessSettings {
        url: env_value(env, "BFM_URL").or_else(|| str_of(&file, "url")),
        token: env_value(env, "BFM_TOKEN")
            .or_else(|| str_of(&file, "token"))
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty()),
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
    fn token_comes_from_file_unless_bfm_token_overrides_it() {
        let raw = Some("url = \"http://127.0.0.1:8787\"\ntoken = \"tok-file\"\n");
        assert_eq!(
            parse_settings_with(&Env::new(), raw).token.as_deref(),
            Some("tok-file")
        );

        let mut env = Env::new();
        env.insert("BFM_TOKEN".to_owned(), "  tok-env  ".to_owned());
        assert_eq!(
            parse_settings_with(&env, raw).token.as_deref(),
            Some("tok-env")
        );

        env.insert("BFM_TOKEN".to_owned(), "   ".to_owned());
        assert_eq!(parse_settings_with(&env, raw).token, None);
    }
}
