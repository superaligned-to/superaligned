use crate::protocol::{
    AUTH_REQUIRED_CODE, AuthGrantType, AuthRequiredData, AuthorizationServer, ErrorData,
    NonEmptyString, RpcError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthRequirement {
    OAuth2 {
        resource: NonEmptyString,
        authorization_server: AuthorizationServer,
        grant_types: Vec<AuthGrantType>,
        scopes: Vec<NonEmptyString>,
    },
    ApiKey {
        resource: NonEmptyString,
        scopes: Vec<NonEmptyString>,
    },
}

impl AuthRequirement {
    pub fn from_error(err: &RpcError) -> Option<Self> {
        if err.code != AUTH_REQUIRED_CODE {
            return None;
        }
        match &err.data {
            Some(ErrorData::AuthRequired(data)) => Some(data.clone().into()),
            _ => None,
        }
    }
}

impl From<AuthRequiredData> for AuthRequirement {
    fn from(val: AuthRequiredData) -> Self {
        match val {
            AuthRequiredData::OAuth2 {
                resource,
                authorization_server,
                grant_types,
                scopes,
                ..
            } => Self::OAuth2 {
                resource,
                authorization_server,
                grant_types: grant_types.into_vec(),
                scopes,
            },
            AuthRequiredData::ApiKey {
                resource, scopes, ..
            } => Self::ApiKey { resource, scopes },
        }
    }
}
