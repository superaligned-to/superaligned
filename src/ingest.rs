use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::client::Client;
use crate::error::Error;
use crate::ops;
use crate::transport::Call;

/// The ingest calls of a [`Client`], from [`Client::ingest`].
#[derive(Debug, Clone, Copy)]
pub struct Ingest<'a> {
    client: &'a Client,
}

impl Client {
    /// The ingest calls: hand items to the server's queue and return at once.
    pub fn ingest(&self) -> Ingest<'_> {
        Ingest { client: self }
    }
}

/// What an ingested item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Kind {
    /// A conversation turn; the payload is `{role, content}` and the item needs a session.
    Turn,
    /// A document; the payload is `{text, title?, slug?, maxChunks?}`.
    Document,
    /// A fact; the payload is `{content, category, subject?, entityRef?, structuredAttributes?}`.
    Fact,
    /// An event recorded in the ingest log and not extracted; the payload is `{text?, ...}`.
    Event,
}

/// One item to hand to the ingest queue.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    source: String,
    kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actor: Option<String>,
    payload: Value,
}

impl Item {
    /// An item from a sender, with its kind and payload.
    ///
    /// `source` is a free-text label of up to 128 characters. The payload is up to 256 KiB.
    pub fn new(source: impl Into<String>, kind: Kind, payload: Value) -> Self {
        Self {
            source: source.into(),
            kind,
            external_id: None,
            at: None,
            session: None,
            actor: None,
            payload,
        }
    }

    /// Make a retry safe: the same namespace, source and id is accepted once.
    #[must_use]
    pub fn external_id(mut self, id: impl Into<String>) -> Self {
        self.external_id = Some(id.into());
        self
    }

    /// Say when the item happened, as an ISO 8601 instant. The default is now.
    #[must_use]
    pub fn at(mut self, instant: impl Into<String>) -> Self {
        self.at = Some(instant.into());
        self
    }

    /// The conversation a turn belongs to.
    #[must_use]
    pub fn session(mut self, session: impl Into<String>) -> Self {
        self.session = Some(session.into());
        self
    }

    /// Who produced the item.
    #[must_use]
    pub fn actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }
}

#[derive(Serialize)]
struct Batch<'a> {
    items: &'a [Item],
}

/// What the queue did with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ItemStatus {
    /// The item is queued.
    Accepted,
    /// The same namespace, source and external id was accepted before.
    Duplicate,
    /// The item was refused; see the reason.
    Rejected,
    /// A status this version does not know.
    #[serde(other)]
    Unknown,
}

/// The outcome for one item of a call.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ItemResult {
    /// The position of the item in the call.
    pub index: u32,
    /// What the queue did with it.
    pub status: ItemStatus,
    /// The queue item id, for an accepted or duplicate item.
    #[serde(default)]
    pub id: Option<u64>,
    /// Why it was refused, such as `kind_invalid`.
    #[serde(default)]
    pub reason: Option<String>,
}

/// What the queue did with a call.
///
/// The server answers 202 when no item was rejected, 207 when some were and 422 when all
/// were. All three come back as a result: read `rejected` and each item's status.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct IngestResult {
    /// The outcome of each item, in order.
    pub results: Vec<ItemResult>,
    /// How many items were queued.
    pub accepted: u32,
    /// How many items were already queued.
    pub duplicate: u32,
    /// How many items were refused.
    pub rejected: u32,
    /// How many items wait in the queue after this call.
    pub depth: u64,
    /// How many more items the queue will take now.
    pub credit: u64,
}

impl Ingest<'_> {
    /// Hand one item to the queue and return at once.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::RateLimited`](crate::ErrorKind::RateLimited) with
    /// [`Error::retry_after`] when the queue is full, or another [`Error`] when the request
    /// is over the size limit, fails or is refused.
    pub async fn send(&self, item: &Item) -> Result<IngestResult, Error> {
        self.client
            .send(
                Call::new(ops::INGEST_SEND)
                    .accepting(&[202, 207, 422])
                    .json(item)?,
            )
            .await
    }

    /// Hand several items to the queue in one request and return at once.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidRequest`](crate::ErrorKind::InvalidRequest) for an empty
    /// batch, [`ErrorKind::RateLimited`](crate::ErrorKind::RateLimited) when the queue is
    /// full, or another [`Error`] when the request is over the size limit, fails or is refused.
    pub async fn send_batch(&self, items: &[Item]) -> Result<IngestResult, Error> {
        if items.is_empty() {
            return Err(Error::invalid_request("a batch needs at least one item"));
        }
        self.client
            .send(
                Call::new(ops::INGEST_SEND)
                    .accepting(&[202, 207, 422])
                    .json(&Batch { items })?,
            )
            .await
    }
}
