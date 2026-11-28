use std::future::Future;

use crate::store::port::StoreError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Queued,
    Claimed,
    Done,
    Failed,
}

impl Status {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "queued" => Some(Self::Queued),
            "claimed" => Some(Self::Claimed),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NewItem {
    pub source: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub at: String,
    pub session: Option<String>,
    pub actor: Option<String>,
    pub payload: String,
    pub status: Status,
    pub last_error: Option<String>,
    pub claimed_by: Option<String>,
    pub lease_until_ms: Option<i64>,
}

impl NewItem {
    #[must_use]
    pub fn queued(source: &str, kind: &str, at: &str, payload: String) -> Self {
        Self {
            source: source.to_owned(),
            kind: kind.to_owned(),
            external_id: None,
            at: at.to_owned(),
            session: None,
            actor: None,
            payload,
            status: Status::Queued,
            last_error: None,
            claimed_by: None,
            lease_until_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueued {
    Accepted(i64),
    Duplicate(i64),
}

#[derive(Debug)]
pub enum EnqueueError {
    Full { depth: u64, max: u64 },
    Store(StoreError),
}

impl From<StoreError> for EnqueueError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl std::fmt::Display for EnqueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full { depth, max } => {
                write!(
                    f,
                    "the ingest queue holds {depth} items, the limit is {max}"
                )
            }
            Self::Store(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for EnqueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Full { .. } => None,
            Self::Store(err) => Some(err),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub queued: u64,
    pub claimed: u64,
    pub done: u64,
    pub failed: u64,
    pub oldest_queued_ms: Option<i64>,
}

/// Queue front door shared with the standalone worker: enqueue items and inspect depth.
pub trait IngestQueueStore: Send + Sync {
    /// Refuses the whole batch with `EnqueueError::Full` when it would pass
    /// `max_depth` queued and claimed items. An item whose source and
    /// external id already exist is reported as `Duplicate`, not inserted.
    fn enqueue(
        &self,
        items: &[NewItem],
        max_depth: Option<u64>,
        now_ms: i64,
    ) -> impl Future<Output = Result<Vec<Enqueued>, EnqueueError>> + Send;

    fn stats(&self) -> impl Future<Output = Result<Stats, StoreError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_round_trips_through_its_name() {
        for s in [
            Status::Queued,
            Status::Claimed,
            Status::Done,
            Status::Failed,
        ] {
            assert_eq!(Status::parse(s.as_str()), Some(s));
        }
        assert_eq!(Status::parse("held"), None);
    }
}
