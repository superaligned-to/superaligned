use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// The turn calls of a [`Client`], from [`Client::turns`].
#[derive(Debug, Clone, Copy)]
pub struct Turns<'a> {
    client: &'a Client,
}

impl Client {
    /// The turn calls.
    pub fn turns(&self) -> Turns<'_> {
        Turns { client: self }
    }
}

/// Who spoke a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Role {
    /// The person.
    User,
    /// The assistant.
    Assistant,
}

/// One conversation turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    session_key: String,
    role: Role,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    flush: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
}

impl Turn {
    /// A turn in the conversation named by `session_key`.
    pub fn new(session_key: impl Into<String>, role: Role, content: impl Into<String>) -> Self {
        Self {
            session_key: session_key.into(),
            role,
            content: content.into(),
            flush: None,
            observed_at: None,
            turn_id: None,
        }
    }

    /// Extract now, whatever the trigger.
    #[must_use]
    pub fn flush(mut self) -> Self {
        self.flush = Some(true);
        self
    }

    /// Say when the turn happened, as an ISO 8601 instant.
    #[must_use]
    pub fn observed_at(mut self, instant: impl Into<String>) -> Self {
        self.observed_at = Some(instant.into());
        self
    }

    /// Make a retry safe: the same id in the same session counts once.
    #[must_use]
    pub fn turn_id(mut self, id: impl Into<String>) -> Self {
        self.turn_id = Some(id.into());
        self
    }
}

/// The outcome of sending a [`Turn`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct TurnResult {
    /// How many memories this call wrote.
    pub extracted: u32,
}

impl Turns<'_> {
    /// Record one turn and wait for the extracted count.
    ///
    /// To hand items over without waiting, use [`Ingest::send`](crate::Ingest::send).
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when the request is over the size limit, fails or is refused.
    pub async fn send(&self, turn: &Turn) -> Result<TurnResult, Error> {
        self.client
            .send(Call::new(ops::TURNS_SEND).json(turn)?)
            .await
    }
}
