use std::collections::BTreeMap;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::HookError;
use crate::files::{read_json_object, write_json};
use crate::paths::HookEnv;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthEntry {
    pub at: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn load_health(env: &HookEnv) -> Result<BTreeMap<String, HealthEntry>, HookError> {
    let Some(raw) = read_json_object(&env.health_path())? else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (name, value) in raw {
        let Some(obj) = value.as_object() else {
            continue;
        };
        let (Some(ok), Some(at)) = (
            obj.get("ok").and_then(Value::as_bool),
            obj.get("at").and_then(Value::as_str),
        ) else {
            continue;
        };
        let error = obj.get("error").and_then(Value::as_str).map(str::to_owned);
        out.insert(
            name,
            HealthEntry {
                at: at.to_owned(),
                ok,
                error,
            },
        );
    }
    Ok(out)
}

pub fn record_health(
    env: &HookEnv,
    results: &BTreeMap<String, Option<String>>,
) -> Result<(), HookError> {
    if results.is_empty() {
        return Ok(());
    }
    let mut health = load_health(env).unwrap_or_default();
    let at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    for (name, err) in results {
        let entry = match err {
            None => HealthEntry {
                at: at.clone(),
                ok: true,
                error: None,
            },
            Some(msg) => HealthEntry {
                at: at.clone(),
                ok: false,
                error: Some(msg.clone()),
            },
        };
        health.insert(name.clone(), entry);
    }
    let mut doc = Map::new();
    for (name, entry) in health {
        doc.insert(name, serde_json::to_value(entry)?);
    }
    write_json(&env.health_path(), &doc, 0o600)
}

pub fn record_server_health(
    env: &HookEnv,
    name: &str,
    error: Option<&str>,
) -> Result<(), HookError> {
    let mut map = BTreeMap::new();
    map.insert(name.to_owned(), error.map(str::to_owned));
    record_health(env, &map)
}
