use serde::Deserialize;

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
}

impl Client {
    /// Check that the server is up.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request fails or the server refuses it.
    pub async fn health(&self) -> Result<Health, Error> {
        self.send(Call::new(ops::HEALTH)).await
    }
}
