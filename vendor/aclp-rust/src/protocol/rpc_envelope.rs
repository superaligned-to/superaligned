use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};

use super::primitives::{Id, NonEmptyString, NonEmptyVec, ValueError, present, safe_integer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    InternalError,
    Unsupported,
    NotInitialized,
    ScopeDenied,
    ResourceExhausted,
    DeadlineExceeded,
    AuthRequired,
}

impl ErrorCode {
    pub const fn code(self) -> i64 {
        match self {
            Self::ParseError => -32700,
            Self::InvalidRequest => -32600,
            Self::MethodNotFound => -32601,
            Self::InvalidParams => -32602,
            Self::InternalError => -32603,
            Self::Unsupported => -32001,
            Self::NotInitialized => -32002,
            Self::ScopeDenied => -32004,
            Self::ResourceExhausted => -32005,
            Self::DeadlineExceeded => -32006,
            Self::AuthRequired => -32007,
        }
    }

    pub fn from_code(code: i64) -> Option<Self> {
        [
            Self::ParseError,
            Self::InvalidRequest,
            Self::MethodNotFound,
            Self::InvalidParams,
            Self::InternalError,
            Self::Unsupported,
            Self::NotInitialized,
            Self::ScopeDenied,
            Self::ResourceExhausted,
            Self::DeadlineExceeded,
            Self::AuthRequired,
        ]
        .into_iter()
        .find(|c| c.code() == code)
    }
}

impl From<ErrorCode> for i64 {
    fn from(code: ErrorCode) -> i64 {
        code.code()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AuthorizationServer(String);

impl AuthorizationServer {
    pub fn new(val: impl Into<String>) -> Result<Self, ValueError> {
        let val = val.into();
        let url = url::Url::parse(&val).map_err(|_| ValueError::AuthorizationServer)?;
        let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if url.scheme() == "https" || (url.scheme() == "http" && loopback) {
            return Ok(Self(val));
        }
        Err(ValueError::AuthorizationServer)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AuthorizationServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for AuthorizationServer {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AuthorizationServer {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(d)?).map_err(D::Error::custom)
    }
}

pub const AUTHORIZATION_SERVER_METADATA_PATH: &str = "/.well-known/oauth-authorization-server";
pub const OPENID_CONFIGURATION_PATH: &str = "/.well-known/openid-configuration";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AuthGrantType {
    #[serde(rename = "authorization_code")]
    AuthorizationCode,
    #[serde(rename = "urn:ietf:params:oauth:grant-type:device_code")]
    DeviceCode,
    #[serde(rename = "client_credentials")]
    ClientCredentials,
}

impl AuthGrantType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthorizationCode => "authorization_code",
            Self::DeviceCode => "urn:ietf:params:oauth:grant-type:device_code",
            Self::ClientCredentials => "client_credentials",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthRequiredReason {
    AuthRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthRequiredData {
    #[serde(rename = "oauth2")]
    OAuth2 {
        reason: AuthRequiredReason,
        resource: NonEmptyString,
        authorization_server: AuthorizationServer,
        grant_types: NonEmptyVec<AuthGrantType>,
        scopes: Vec<NonEmptyString>,
    },
    ApiKey {
        reason: AuthRequiredReason,
        resource: NonEmptyString,
        scopes: Vec<NonEmptyString>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasonData {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ErrorData {
    AuthRequired(AuthRequiredData),
    Reason(ReasonData),
}

fn safe_code<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    safe_integer(&Number::deserialize(d)?)
        .ok_or_else(|| D::Error::custom("error code must be a safe integer"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    #[serde(deserialize_with = "safe_code")]
    pub code: i64,
    pub message: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub data: Option<ErrorData>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum JsonRpcVersion {
    #[default]
    #[serde(rename = "2.0")]
    V2,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcRequest {
    pub jsonrpc: JsonRpcVersion,
    pub id: Id,
    pub method: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcNotification {
    pub jsonrpc: JsonRpcVersion,
    pub method: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcSuccessResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: Id,
    pub result: Value,
}

fn nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Id>, D::Error> {
    Option::<Id>::deserialize(d)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcErrorResponse {
    pub jsonrpc: JsonRpcVersion,
    #[serde(deserialize_with = "nullable")]
    pub id: Option<Id>,
    pub error: RpcError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcEnvelope {
    Request(RpcRequest),
    Notification(RpcNotification),
    Success(RpcSuccessResponse),
    Error(RpcErrorResponse),
}

impl RpcEnvelope {
    pub fn method(&self) -> Option<&str> {
        match self {
            Self::Request(r) => Some(&r.method),
            Self::Notification(n) => Some(&n.method),
            Self::Success(_) | Self::Error(_) => None,
        }
    }

    pub fn id(&self) -> Option<&Id> {
        match self {
            Self::Request(r) => Some(&r.id),
            Self::Success(r) => Some(&r.id),
            Self::Error(r) => r.id.as_ref(),
            Self::Notification(_) => None,
        }
    }
}

impl From<RpcRequest> for RpcEnvelope {
    fn from(val: RpcRequest) -> Self {
        Self::Request(val)
    }
}

impl From<RpcNotification> for RpcEnvelope {
    fn from(val: RpcNotification) -> Self {
        Self::Notification(val)
    }
}

impl From<RpcSuccessResponse> for RpcEnvelope {
    fn from(val: RpcSuccessResponse) -> Self {
        Self::Success(val)
    }
}

impl From<RpcErrorResponse> for RpcEnvelope {
    fn from(val: RpcErrorResponse) -> Self {
        Self::Error(val)
    }
}

pub fn error_response(id: Option<Id>, code: ErrorCode, msg: impl Into<String>) -> RpcErrorResponse {
    RpcErrorResponse {
        jsonrpc: JsonRpcVersion::V2,
        id,
        error: RpcError {
            code: code.code(),
            message: msg.into(),
            data: None,
        },
    }
}
