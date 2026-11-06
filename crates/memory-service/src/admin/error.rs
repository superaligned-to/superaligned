use memory_store::port::StoreError;

use crate::settings::SettingsError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    BadRequest,
    NotFound,
    Conflict,
}

impl Code {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::NotFound => "not_found",
            Code::Conflict => "conflict",
        }
    }
}

macro_rules! leaf_error {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $name {
            pub code: Code,
            pub message: String,
        }

        impl $name {
            #[must_use]
            pub fn new(code: Code, message: impl Into<String>) -> Self {
                Self {
                    code,
                    message: message.into(),
                }
            }

            #[must_use]
            pub fn bad(message: impl Into<String>) -> Self {
                Self::new(Code::BadRequest, message)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.message)
            }
        }

        impl std::error::Error for $name {}
    };
}

leaf_error!(ServiceAdminError);
leaf_error!(TokenAdminError);
leaf_error!(RecallAdminError);
leaf_error!(AgentSettingsError);

#[derive(Clone, Debug, PartialEq)]
pub enum AdminError {
    Service(ServiceAdminError),
    Token(TokenAdminError),
    Recall(RecallAdminError),
    Agent(AgentSettingsError),
    Forbidden(String),
    Settings(SettingsError),
    Store(String),
    Range(String),
    Other(String),
}

impl AdminError {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            AdminError::Service(_) => "ServiceAdminError",
            AdminError::Token(_) => "TokenAdminError",
            AdminError::Recall(_) => "RecallAdminError",
            AdminError::Agent(_) => "AgentSettingsError",
            AdminError::Forbidden(_) => "ForbiddenError",
            AdminError::Settings(_) => "SettingsError",
            AdminError::Range(_) => "RangeError",
            AdminError::Store(_) | AdminError::Other(_) => "Error",
        }
    }

    #[must_use]
    pub fn code(&self) -> Option<&'static str> {
        match self {
            AdminError::Service(e) => Some(e.code.as_str()),
            AdminError::Token(e) => Some(e.code.as_str()),
            AdminError::Recall(e) => Some(e.code.as_str()),
            AdminError::Agent(e) => Some(e.code.as_str()),
            AdminError::Forbidden(_) => Some("forbidden"),
            _ => None,
        }
    }

    #[must_use]
    pub fn message(&self) -> String {
        match self {
            AdminError::Service(e) => e.message.clone(),
            AdminError::Token(e) => e.message.clone(),
            AdminError::Recall(e) => e.message.clone(),
            AdminError::Agent(e) => e.message.clone(),
            AdminError::Forbidden(message) => message.clone(),
            AdminError::Settings(e) => e.text().to_owned(),
            AdminError::Store(m) | AdminError::Range(m) | AdminError::Other(m) => m.clone(),
        }
    }
}

impl std::fmt::Display for AdminError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for AdminError {}

macro_rules! from_leaf {
    ($ty:ty, $variant:ident) => {
        impl From<$ty> for AdminError {
            fn from(e: $ty) -> Self {
                AdminError::$variant(e)
            }
        }
    };
}

from_leaf!(ServiceAdminError, Service);
from_leaf!(TokenAdminError, Token);
from_leaf!(RecallAdminError, Recall);
from_leaf!(AgentSettingsError, Agent);
from_leaf!(SettingsError, Settings);

impl From<StoreError> for AdminError {
    fn from(e: StoreError) -> Self {
        AdminError::Store(e.to_string())
    }
}

pub type AdminResult<T> = Result<T, AdminError>;
