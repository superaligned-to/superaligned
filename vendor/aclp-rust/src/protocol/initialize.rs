use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::primitives::{
    Boundary, EventType, Id, InputField, NonEmptyString, NonEmptyVec, PositiveCounter, Profile,
    Scope, ScopeKind, ValueError, present,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerIdentity {
    pub id: Id,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_frame_bytes: PositiveCounter,
    pub max_inflight_resolves: PositiveCounter,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    pub events: Vec<EventType>,
    pub input_fields: Vec<InputField>,
    #[serde(deserialize_with = "strict_scopes")]
    pub scopes: Vec<Scope>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictScope {
    kind: ScopeKind,
    id: Id,
}

fn strict_scopes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Scope>, D::Error> {
    let scopes = Vec::<StrictScope>::deserialize(d)?;
    Ok(scopes
        .into_iter()
        .map(|s| Scope {
            kind: s.kind,
            id: s.id,
        })
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Residency {
    Removable,
    AppendOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub boundaries: Vec<Boundary>,
    pub profiles: Vec<Profile>,
    pub residency: Residency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TokenType {
    Bearer,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthToken {
    pub token_type: TokenType,
    pub access_token: NonEmptyString,
}

impl fmt::Debug for AuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthToken")
            .field("token_type", &self.token_type)
            .field("access_token", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostIdentity {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct InitializeParams {
    pub versions: NonEmptyVec<NonEmptyString>,
    pub installation_id: Id,
    pub connection_id: Id,
    pub host: HostIdentity,
    pub capabilities: Capabilities,
    pub grants: Grants,
    pub limits: Limits,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub auth: Option<AuthToken>,
}

impl InitializeParams {
    pub fn validate(&self) -> Result<(), ValueError> {
        if self.auth.is_some() && !self.capabilities.profiles.contains(&Profile::AuthV1) {
            return Err(ValueError::Refinement("auth requires the auth-v1 profile"));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for InitializeParams {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let val = Self::deserialize(d)?;
        val.validate().map_err(D::Error::custom)?;
        Ok(val)
    }
}

impl Serialize for InitializeParams {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub version: NonEmptyString,
    pub server: ServerIdentity,
    pub profiles: Vec<Profile>,
    pub limits: Limits,
}
