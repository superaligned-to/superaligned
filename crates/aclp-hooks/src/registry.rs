use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use url::Url;

use crate::error::HookError;
use crate::files::{read_json_object, write_json};
use crate::paths::HookEnv;
use crate::types::HarnessId;

pub const REGISTRY_VERSION: u32 = 1;

pub const FAIL_CLOSED_METHODS: [&str; 2] = ["tool.requested", "permission.requested"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnError {
    Allow,
    Deny,
}

#[must_use]
pub fn on_error_for(method: &str, configured: Option<OnError>) -> OnError {
    if let Some(policy) = configured {
        return policy;
    }
    if FAIL_CLOSED_METHODS.contains(&method) {
        OnError::Deny
    } else {
        OnError::Allow
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ServerAuth {
    #[default]
    #[serde(rename = "none")]
    None,
    #[serde(rename = "token")]
    Token,
    #[serde(rename = "oauth")]
    Oauth {
        #[serde(rename = "tokenEndpoint")]
        token_endpoint: String,
        #[serde(rename = "clientId")]
        client_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessScope {
    All,
    Only(Vec<HarnessId>),
}

impl HarnessScope {
    #[must_use]
    pub fn matches(&self, harness: HarnessId) -> bool {
        match self {
            Self::All => true,
            Self::Only(list) => list.contains(&harness),
        }
    }
}

impl Serialize for HarnessScope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => serializer.serialize_str("all"),
            Self::Only(list) => list.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for HarnessScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(s) if s == "all" => Ok(Self::All),
            Value::Array(items) => {
                let list = items
                    .into_iter()
                    .filter_map(|v| v.as_str().and_then(HarnessId::parse))
                    .collect();
                Ok(Self::Only(list))
            }
            _ => Err(serde::de::Error::custom(
                "harnesses must be \"all\" or an array of harness ids",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEntry {
    pub name: String,
    pub endpoint: String,
    pub harnesses: HarnessScope,
    pub events: Vec<String>,
    pub requests: Vec<String>,
    pub auth: ServerAuth,
    #[serde(rename = "onError", default, skip_serializing_if = "Option::is_none")]
    pub on_error: Option<OnError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    pub version: u32,
    pub servers: Vec<ServerEntry>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            servers: Vec::new(),
        }
    }
}

pub fn validate_name(name: &str) -> Result<(), HookError> {
    let bytes = name.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(HookError::validation(
            "Server names use lowercase letters, digits, dots, dashes or underscores (at most 64)",
        ))
    }
}

pub fn validate_endpoint(endpoint: &str) -> Result<(), HookError> {
    let url = Url::parse(endpoint).map_err(|_| {
        HookError::validation("Server endpoints are http(s) URLs without credentials or a fragment")
    })?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none();
    if valid {
        Ok(())
    } else {
        Err(HookError::validation(
            "Server endpoints are http(s) URLs without credentials or a fragment",
        ))
    }
}

fn string_vec(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_auth(value: Option<&Value>) -> Result<ServerAuth, HookError> {
    let Some(obj) = value.and_then(Value::as_object) else {
        return Ok(ServerAuth::None);
    };
    match obj.get("type") {
        None | Some(Value::Null) => Ok(ServerAuth::None),
        Some(Value::String(s)) if s == "none" => Ok(ServerAuth::None),
        Some(Value::String(s)) if s == "token" => Ok(ServerAuth::Token),
        Some(Value::String(s)) if s == "oauth" => {
            let token_endpoint = obj.get("tokenEndpoint").and_then(Value::as_str);
            let client_id = obj.get("clientId").and_then(Value::as_str);
            match (token_endpoint, client_id) {
                (Some(te), Some(cid)) => Ok(ServerAuth::Oauth {
                    token_endpoint: te.to_owned(),
                    client_id: cid.to_owned(),
                }),
                _ => Err(HookError::invalid_config(
                    "Unsupported server auth in the ACLP registry",
                )),
            }
        }
        _ => Err(HookError::invalid_config(
            "Unsupported server auth in the ACLP registry",
        )),
    }
}

fn parse_entry(value: &Value) -> Result<Option<ServerEntry>, HookError> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    let (Some(name), Some(endpoint)) = (
        obj.get("name").and_then(Value::as_str),
        obj.get("endpoint").and_then(Value::as_str),
    ) else {
        return Ok(None);
    };
    let harnesses = match obj.get("harnesses") {
        Some(Value::String(s)) if s == "all" => HarnessScope::All,
        other => HarnessScope::Only(
            string_vec(other)
                .into_iter()
                .filter_map(|s| HarnessId::parse(&s))
                .collect(),
        ),
    };
    let on_error = match obj.get("onError").and_then(Value::as_str) {
        Some("allow") => Some(OnError::Allow),
        Some("deny") => Some(OnError::Deny),
        _ => None,
    };
    Ok(Some(ServerEntry {
        name: name.to_owned(),
        endpoint: endpoint.to_owned(),
        harnesses,
        events: string_vec(obj.get("events")),
        requests: string_vec(obj.get("requests")),
        auth: parse_auth(obj.get("auth"))?,
        on_error,
    }))
}

fn raw_servers(env: &HookEnv) -> Result<Vec<Value>, HookError> {
    let path = env.registry_path();
    let Some(doc) = read_json_object(&path)? else {
        return Ok(Vec::new());
    };
    let version_ok =
        doc.get("version").and_then(Value::as_u64) == Some(u64::from(REGISTRY_VERSION));
    let Some(servers) = doc.get("servers").and_then(Value::as_array) else {
        return Err(HookError::invalid_config(format!(
            "{} is not an ACLP registry (version 1)",
            path.display()
        )));
    };
    if !version_ok {
        return Err(HookError::invalid_config(format!(
            "{} is not an ACLP registry (version 1)",
            path.display()
        )));
    }
    Ok(servers.clone())
}

pub fn load_registry(env: &HookEnv) -> Result<Registry, HookError> {
    let mut servers = Vec::new();
    for item in raw_servers(env)? {
        if let Some(entry) = parse_entry(&item)? {
            servers.push(entry);
        }
    }
    Ok(Registry {
        version: REGISTRY_VERSION,
        servers,
    })
}

pub fn save_registry(env: &HookEnv, registry: &Registry) -> Result<(), HookError> {
    let mut combined = Vec::new();
    for item in raw_servers(env)? {
        if parse_entry(&item)?.is_none() {
            combined.push(item);
        }
    }
    for entry in &registry.servers {
        combined.push(serde_json::to_value(entry)?);
    }
    let mut doc = Map::new();
    doc.insert("version".to_owned(), Value::from(REGISTRY_VERSION));
    doc.insert("servers".to_owned(), Value::Array(combined));
    write_json(&env.registry_path(), &doc, 0o600)
}

pub fn add_server(env: &HookEnv, server: ServerEntry) -> Result<Registry, HookError> {
    validate_name(&server.name)?;
    validate_endpoint(&server.endpoint)?;
    for method in &server.requests {
        if !server.events.contains(method) {
            return Err(HookError::validation(format!(
                "{method} is answered as a request but not shared with {}",
                server.name
            )));
        }
    }
    let mut registry = load_registry(env)?;
    registry.servers.retain(|s| s.name != server.name);
    registry.servers.push(server);
    save_registry(env, &registry)?;
    Ok(registry)
}

pub fn remove_server(env: &HookEnv, name: &str) -> Result<bool, HookError> {
    let mut registry = load_registry(env)?;
    let before = registry.servers.len();
    registry.servers.retain(|s| s.name != name);
    if registry.servers.len() == before {
        return Ok(false);
    }
    save_registry(env, &registry)?;
    Ok(true)
}

pub fn list_servers(env: &HookEnv) -> Result<Vec<ServerEntry>, HookError> {
    Ok(load_registry(env)?.servers)
}

pub fn find_server(env: &HookEnv, name: &str) -> Result<Option<ServerEntry>, HookError> {
    Ok(list_servers(env)?.into_iter().find(|s| s.name == name))
}

pub fn servers_for_harness(
    env: &HookEnv,
    harness: HarnessId,
) -> Result<Vec<ServerEntry>, HookError> {
    Ok(list_servers(env)?
        .into_iter()
        .filter(|s| s.harnesses.matches(harness))
        .collect())
}

pub fn servers_for<'a>(
    env: &HookEnv,
    harness: HarnessId,
    method: impl Into<Option<&'a str>>,
) -> Result<Vec<ServerEntry>, HookError> {
    let method = method.into();
    Ok(servers_for_harness(env, harness)?
        .into_iter()
        .filter(|s| method.is_none_or(|m| s.events.iter().any(|e| e == m)))
        .collect())
}
