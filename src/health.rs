use serde::Deserialize;
use serde_json::{Map, Value};

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// The server's answer to a liveness check.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Health {
    /// Whether the server is up.
    pub ok: bool,
    /// Recent problems and provider settings, for callers allowed to see them.
    #[serde(default)]
    pub alerts: Option<Alerts>,
}

/// Operational detail attached to a [`Health`] answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Alerts {
    /// Problems the server logged recently, newest first.
    #[serde(default)]
    pub problems: Vec<Problem>,
    /// The configured model providers, as the server reports them.
    #[serde(default)]
    pub providers: Map<String, Value>,
}

/// One recent problem in a [`Health`] answer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Problem {
    /// When it happened, as an ISO 8601 instant.
    pub at: String,
    /// The severity, such as `warn`.
    pub level: String,
    /// What happened.
    pub message: String,
    /// Extra fields the server attached.
    #[serde(default)]
    pub fields: Option<Map<String, Value>>,
}

impl Client {
    /// Check that the server is up.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn health(&self) -> Result<Health, Error> {
        self.send(Call::new(ops::HEALTH).without_namespace()).await
    }
}
