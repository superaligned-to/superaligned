use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::initialize::ServerIdentity;
use super::primitives::{
    Boundary, EventType, InputField, NonEmptyString, NonEmptyVec, Profile, Scope, ValueError,
    present,
};
use super::rpc_envelope::{AuthGrantType, AuthorizationServer, ErrorCode};

pub const AUTH_REQUIRED_CODE: i64 = ErrorCode::AuthRequired.code();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuthMetadata {
    #[serde(rename = "oauth2")]
    OAuth2 {
        resource: NonEmptyString,
        authorization_server: AuthorizationServer,
        scopes: Vec<NonEmptyString>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )]
        grant_types: Option<NonEmptyVec<AuthGrantType>>,
    },
    ApiKey {
        resource: NonEmptyString,
        scopes: Vec<NonEmptyString>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ManifestVersion {
    #[default]
    #[serde(rename = "0.1")]
    V0_1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportType {
    #[default]
    Stdio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTransport {
    #[serde(rename = "type")]
    pub transport_type: TransportType,
    pub command: NonEmptyString,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Requirements {
    pub boundaries: Vec<Boundary>,
    pub profiles: Vec<Profile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Requests {
    pub events: Vec<EventType>,
    pub input_fields: Vec<InputField>,
    pub scopes: Vec<Scope>,
    pub profiles: Vec<Profile>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub auth: Option<AuthMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Manifest {
    pub manifest_version: ManifestVersion,
    pub server: ServerIdentity,
    pub transport: ManifestTransport,
    pub requires: Requirements,
    pub requests: Requests,
}

impl Manifest {
    pub fn validate(&self) -> Result<(), ValueError> {
        if self.requests.auth.is_some() && !self.requests.profiles.contains(&Profile::AuthV1) {
            return Err(ValueError::Refinement(
                "auth metadata requires the auth-v1 profile",
            ));
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for Manifest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let val = Self::deserialize(d)?;
        val.validate().map_err(D::Error::custom)?;
        Ok(val)
    }
}

impl Serialize for Manifest {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}
