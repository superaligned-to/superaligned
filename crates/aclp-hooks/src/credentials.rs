use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::HookError;
use crate::files::{read_json_object, write_json};
use crate::paths::HookEnv;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    #[serde(rename = "accessToken")]
    pub access_token: String,
    #[serde(
        rename = "refreshToken",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub refresh_token: Option<String>,
    #[serde(rename = "expiresAt", default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl Credential {
    #[must_use]
    pub fn token(access_token: impl Into<String>) -> Self {
        Self {
            access_token: access_token.into(),
            refresh_token: None,
            expires_at: None,
        }
    }
}

pub fn read_file_credential(env: &HookEnv, name: &str) -> Result<Option<Credential>, HookError> {
    let Some(doc) = read_json_object(&env.credentials_path())? else {
        return Ok(None);
    };
    let Some(raw) = doc.get(name).and_then(Value::as_str) else {
        return Ok(None);
    };
    let parsed: Value = match serde_json::from_str(raw) {
        Ok(val) => val,
        Err(_) => return Ok(None),
    };
    let Some(obj) = parsed.as_object() else {
        return Ok(None);
    };
    let Some(access_token) = obj.get("accessToken").and_then(Value::as_str) else {
        return Ok(None);
    };
    if access_token.is_empty() {
        return Ok(None);
    }
    let refresh_token = obj
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expires_at = obj.get("expiresAt").and_then(Value::as_i64);
    Ok(Some(Credential {
        access_token: access_token.to_owned(),
        refresh_token,
        expires_at,
    }))
}

pub fn save_file_credential(
    env: &HookEnv,
    name: &str,
    credential: &Credential,
) -> Result<(), HookError> {
    let path = env.credentials_path();
    let mut doc = read_json_object(&path)?.unwrap_or_else(Map::new);
    let encoded = serde_json::to_string(credential)?;
    doc.insert(name.to_owned(), Value::String(encoded));
    write_json(&path, &doc, 0o600)
}

pub fn delete_file_credential(env: &HookEnv, name: &str) -> Result<bool, HookError> {
    let path = env.credentials_path();
    let Some(mut doc) = read_json_object(&path)? else {
        return Ok(false);
    };
    let removed = doc.remove(name).is_some();
    if removed {
        write_json(&path, &doc, 0o600)?;
    }
    Ok(removed)
}
