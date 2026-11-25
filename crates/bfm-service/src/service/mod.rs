mod admin_reads;
mod agent;
mod diagnose;
mod graph;
mod ops;
mod policy;
pub mod projection;
mod queue_admin;
mod read;
mod recall;
mod recall_json;
mod recorder;
mod scoped;
mod settings;
mod sources;
mod vectors;
mod warm;
mod write;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bfm_core::log;
use bfm_core::temporal::iso_instant;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::config::Config;
use crate::embeddings::Embeddings;
use crate::http::TransportFuture;
use crate::ingest_log::{LogEntry, append_log_entry};
use crate::sanitize::NeverStoreRule;

pub use crate::fault::{Fault, ServiceCode, ServiceError};
pub use admin_reads::{IngestLogIn, LOG_SLICE_MAX, RecallLogIn};
pub use agent::{
    OBSERVE_EVENTS, RecallOverrides, ResolvedSettings, clamp, graph_options_of, recall_settings,
};
pub use ops::{ConfirmRequest, FeedbackWindows, MIN_PURGE_WINDOW_DAYS, PurgeRequest};
pub use policy::{
    IngestPolicy, PolicyReader, SEMANTIC_DEDUP_THRESHOLD, categories_of, never_store_rules,
    vocabulary_for,
};
pub use queue_admin::{IngestQueueIn, LEASE_SECS, MAX_ATTEMPTS, WORKERS};
pub use read::{CountRequest, ListRequest, SearchRequest};
pub use recall::{RecallIn, RecallOut};
pub use scoped::{COUNT_GROUPS_MAX, ChangesScope, TITLE_MAX, title_of};
pub use settings::Eff;
pub use vectors::{
    ArmedSearch, NoSearch, ReadSetVectors, VectorHalf, arm_one, read_set_vectors, snapshot,
};
pub use write::{WriteRequest, Written, tag_of};

pub type LogSink =
    Arc<dyn Fn(LogEntry) -> TransportFuture<'static, Result<(), String>> + Send + Sync>;

pub type NowFn = Arc<dyn Fn() -> String + Send + Sync>;
pub type MsFn = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Clone)]
pub struct Clock {
    pub now: NowFn,
    pub wall_ms: MsFn,
    pub mono_ms: MsFn,
}

fn epoch_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

impl Clock {
    #[must_use]
    pub fn system() -> Self {
        let start = Instant::now();
        Self {
            now: Arc::new(|| iso_instant(epoch_ms()).unwrap_or_default()),
            wall_ms: Arc::new(epoch_ms),
            mono_ms: Arc::new(move || start.elapsed().as_secs_f64() * 1000.0),
        }
    }

    #[must_use]
    pub fn fixed(iso: &str, ms: f64) -> Self {
        let iso = iso.to_owned();
        Self {
            now: Arc::new(move || iso.clone()),
            wall_ms: Arc::new(move || ms),
            mono_ms: Arc::new(|| 0.0),
        }
    }
}

pub struct ServiceDeps<S: StorageLike + 'static> {
    pub cfg: Config,
    pub storage: Arc<S>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub never_store: Vec<NeverStoreRule>,
    pub log: Option<LogSink>,
    pub clock: Clock,
}

impl<S: StorageLike + 'static> ServiceDeps<S> {
    #[must_use]
    pub fn new(cfg: Config, storage: Arc<S>) -> Self {
        Self {
            cfg,
            storage,
            embeddings: None,
            never_store: Vec::new(),
            log: None,
            clock: Clock::system(),
        }
    }
}

pub struct MemoryService<S: StorageLike + 'static> {
    pub(crate) cfg: Config,
    pub(crate) data_dir: PathBuf,
    pub(crate) storage: Arc<S>,
    pub(crate) embeddings: Option<Arc<dyn Embeddings>>,
    pub(crate) sink: LogSink,
    pub(crate) settings: Eff,
    pub(crate) policy: PolicyReader,
    pub(crate) clock: Clock,
    pub(crate) feedback: FeedbackWindows,
    pub(crate) projections: Arc<projection::Projections>,
    pub(crate) sources: sources::SourceStore,
    pub(crate) recorder: recorder::Recorder,
    pub(crate) warming: std::sync::atomic::AtomicBool,
}

pub fn require_text(field: &str, val: &Value) -> Result<(), Fault> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Ok(()),
        _ => Err(Fault::bad_request(format!(
            "{field} must be a non-empty string"
        ))),
    }
}

#[must_use]
pub fn memory_id_shape(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("mem-") else {
        return false;
    };
    (8..=64).contains(&hex.len()) && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn assert_safe_id(id: &Value) -> Result<String, Fault> {
    match id {
        Value::String(s) if memory_id_shape(s) => Ok(s.clone()),
        _ => Err(Fault::bad_request("memory id must match mem-<hex>")),
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub fn open(deps: ServiceDeps<S>) -> Result<Self, Fault> {
        let settings = Eff(crate::config::effective(&deps.cfg));
        let data_dir = PathBuf::from(&deps.cfg.data_dir);
        let sink: LogSink = match deps.log {
            Some(sink) => sink,
            None => {
                let dir = data_dir.clone();
                Arc::new(move |entry: LogEntry| {
                    let dir = dir.clone();
                    Box::pin(async move {
                        append_log_entry(&dir, &entry).await;
                        Ok(())
                    })
                })
            }
        };
        let recorder = recorder::Recorder::spawn(Arc::clone(&deps.storage), data_dir.clone());
        Ok(Self {
            data_dir,
            cfg: deps.cfg,
            storage: deps.storage,
            embeddings: deps.embeddings,
            sink,
            settings,
            policy: PolicyReader::new(deps.never_store),
            clock: deps.clock,
            feedback: FeedbackWindows::new(),
            projections: Arc::default(),
            sources: sources::SourceStore::default(),
            recorder,
            warming: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Waits for recall records queued so far to land, up to `deadline`.
    pub async fn drain_records(&self, deadline: std::time::Duration) -> bool {
        self.recorder.drain(deadline).await
    }

    #[must_use]
    pub fn settings(&self) -> &Eff {
        &self.settings
    }

    #[must_use]
    pub fn cfg(&self) -> &Config {
        &self.cfg
    }

    #[must_use]
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    #[must_use]
    pub fn storage(&self) -> &S {
        &self.storage
    }

    #[must_use]
    pub fn storage_arc(&self) -> Arc<S> {
        Arc::clone(&self.storage)
    }

    #[must_use]
    pub fn embeddings(&self) -> Option<&dyn Embeddings> {
        self.embeddings.as_deref()
    }

    #[must_use]
    pub fn embeddings_arc(&self) -> Option<Arc<dyn Embeddings>> {
        self.embeddings.clone()
    }

    #[must_use]
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn now(&self) -> String {
        (self.clock.now)()
    }

    pub fn now_ms(&self) -> i64 {
        (self.clock.wall_ms)() as i64
    }

    pub fn ingest_policy(&self) -> Result<IngestPolicy, Fault> {
        let eff = &self.settings;
        self.policy.read(eff).map_err(Fault::internal)
    }

    pub async fn log_entry(&self, entry: LogEntry) {
        let stage = entry.stage.clone();
        if let Err(reason) = (self.sink)(entry).await {
            log::warn(
                "service",
                "ingest log entry dropped",
                &[
                    ("stage", Value::String(stage.to_string())),
                    ("reason", Value::String(reason.to_string())),
                ],
            );
        }
    }

    pub fn reindex(&self, namespace: &str) {
        self.projections.spawn_refresh(
            self.storage.clone(),
            self.data_dir.clone(),
            namespace.to_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bfm_core::json::num;

    #[test]
    fn memory_ids_are_mem_and_eight_to_sixty_four_lowercase_hex() {
        assert!(memory_id_shape("mem-0123abcd"));
        assert!(!memory_id_shape("mem-0123ABCD"));
        assert!(!memory_id_shape("mem-0123abc"));
        assert!(!memory_id_shape("mem-../x"));
        assert!(!memory_id_shape(&format!("mem-{}", "a".repeat(65))));
    }

    #[test]
    fn required_text_must_be_a_string_with_something_in_it() {
        assert!(require_text("x", &Value::String(" a ".to_owned())).is_ok());
        assert!(require_text("x", &Value::String("  ".to_owned())).is_err());
        assert!(require_text("x", &num(1.0)).is_err());
    }
}
