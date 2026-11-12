use std::future::Future;

use crate::port::StoreError;

pub(crate) const BACKOFF_CAP_MS: i64 = 1_800_000;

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
    pub namespace: String,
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
    pub fn queued(namespace: &str, source: &str, kind: &str, at: &str, payload: String) -> Self {
        Self {
            namespace: namespace.to_owned(),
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

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: i64,
    pub namespace: String,
    pub source: String,
    pub kind: String,
    pub external_id: Option<String>,
    pub at: String,
    pub session: Option<String>,
    pub actor: Option<String>,
    pub payload: String,
    pub status: Status,
    pub attempts: i64,
    pub claimed_by: Option<String>,
    pub lease_until_ms: Option<i64>,
    pub not_before_ms: i64,
    pub last_error: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Claim<'a> {
    pub kind: Option<&'a str>,
    pub namespace: Option<&'a str>,
    pub session: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub namespace: String,
    pub session: Option<String>,
    pub queued: u64,
    pub oldest_ms: i64,
    pub newest_ms: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub queued: u64,
    pub claimed: u64,
    pub done: u64,
    pub failed: u64,
    pub oldest_queued_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    pub retried: u64,
    pub failed: u64,
}

#[must_use]
pub fn backoff_ms(attempts: i64, base_ms: i64) -> i64 {
    let shift = u32::try_from(attempts.clamp(0, 20)).unwrap_or(20);
    base_ms.saturating_mul(1_i64 << shift).min(BACKOFF_CAP_MS)
}

/// Work items shared by workers. `claim` leases an item to one worker until
/// its `lease_until_ms`; `release_expired` requeues a lapsed lease and fails the
/// item once it has used `max_attempts`.
pub trait IngestQueueStore: Send + Sync {
    /// Refuses the whole batch with `EnqueueError::Full` when it would pass
    /// `max_depth` queued and claimed items. An item whose namespace, source
    /// and external id already exist is reported as `Duplicate`, not inserted.
    fn enqueue(
        &self,
        items: &[NewItem],
        max_depth: Option<u64>,
        now_ms: i64,
    ) -> impl Future<Output = Result<Vec<Enqueued>, EnqueueError>> + Send;

    fn claim(
        &self,
        filter: Claim<'_>,
        limit: usize,
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> impl Future<Output = Result<Vec<Item>, StoreError>> + Send;

    fn claim_ids(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    fn groups(
        &self,
        kind: &str,
        now_ms: i64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Group>, StoreError>> + Send;

    fn complete(
        &self,
        ids: &[i64],
        now_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    /// Requeues each item after `backoff_ms(attempts, base_ms)`, or marks it
    /// failed once it has used `max_attempts`.
    fn fail(
        &self,
        ids: &[i64],
        error: &str,
        now_ms: i64,
        max_attempts: u32,
        base_ms: i64,
    ) -> impl Future<Output = Result<Failure, StoreError>> + Send;

    fn release(
        &self,
        ids: &[i64],
        now_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    fn extend(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    fn release_expired(
        &self,
        now_ms: i64,
        max_attempts: u32,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    fn stats(
        &self,
        namespace: Option<&str>,
    ) -> impl Future<Output = Result<Stats, StoreError>> + Send;

    fn list(
        &self,
        status: Option<Status>,
        namespace: Option<&str>,
        after: i64,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Item>, StoreError>> + Send;

    fn retry_failed(
        &self,
        namespace: Option<&str>,
        now_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;

    fn purge_done(
        &self,
        older_than_ms: i64,
    ) -> impl Future<Output = Result<u64, StoreError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_and_stops_at_the_cap() {
        assert_eq!(backoff_ms(0, 1_000), 1_000);
        assert_eq!(backoff_ms(1, 1_000), 2_000);
        assert_eq!(backoff_ms(3, 1_000), 8_000);
        assert_eq!(backoff_ms(40, 1_000), BACKOFF_CAP_MS);
    }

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
