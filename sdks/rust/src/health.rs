use serde::Deserialize;

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[non_exhaustive]
pub struct Health {
    pub ok: bool,
}

impl Client {
    pub async fn health(&self) -> Result<Health, Error> {
        self.send(Call::new(ops::HEALTH)).await
    }
}
