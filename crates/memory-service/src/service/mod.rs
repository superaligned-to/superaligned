mod admin_ops;
mod admin_reads;
mod agent;
mod buffer;
mod diagnose;
mod graph;
mod idle_flush;
mod imports;
mod observe;
mod ops;
mod policy;
pub mod projection;
mod read;
mod recall;
mod recall_json;
mod recorder;
mod scoped;
mod settings;
mod sources;
mod transfer;
mod vectors;
mod warm;
mod write;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use memory_core::js_json::JsonValue;
use memory_core::temporal::iso_instant;
use memory_store::port::StorageLike;

use crate::config::Config;
use crate::decide::DecisionModel;
use crate::decide::rerank::{Recent, RerankCfg};
use crate::embeddings::Embeddings;
use crate::import_admin::ImportJobs;
use crate::import_sources::UrlFetchOptions;
use crate::ingest_queue::{JournalEntry, append_journal_entry};
use crate::llm::{LlmClient, TransportFuture};
use crate::sanitize::NeverStoreRule;
use crate::settings::{SettingsStore, open_settings};

pub use crate::fault::{Fault, ServiceCode, ServiceError};
pub use admin_reads::{IngestQueueIn, JOURNAL_SLICE_MAX, RecallJournalIn};
pub use agent::{
    RecallOverrides, ResolvedSettings, clamp, graph_options_of, resolve_agent_settings,
};
pub use buffer::SharedBuffer;
pub use diagnose::Diagnosis;
pub use idle_flush::{
    BACKOFF_BASE_MS, BACKOFF_CAP_MS, IDLE_FLUSH_INTERVAL, MAX_ATTEMPTS, RECOVER_MAX_AGE_MS,
    Recovered, backoff_delay_ms,
};
pub use imports::StartImport;
pub use observe::ObserveRequest;
pub use ops::{ConfirmRequest, FeedbackWindows, MIN_PURGE_WINDOW_DAYS, PurgeRequest};
pub use policy::{IngestPolicy, PolicyReader, never_store_rules};
pub use read::{CountRequest, ListRequest, SearchRequest};
pub use recall::{RecallIn, RecallOut};
pub use scoped::{COUNT_GROUPS_MAX, ChangesScope, TITLE_MAX, title_of};
pub use settings::{Eff, SharedSettings};
pub use transfer::{FrontmatterPatch, TransferRequest};
pub use vectors::{
    ArmedSearch, NoSearch, ReadSetVectors, VectorHalf, arm_one, read_set_vectors, snapshot,
};
pub use write::{WriteRequest, Written};

pub const AGENT_OPERATIONS: [&str; 7] = [
    "observe", "write", "recall", "search", "get", "forget", "health",
];

pub const ADMIN_OPERATIONS: [&str; 5] = [
    "list_namespaces",
    "confirm",
    "purge",
    "diagnostics",
    "alerts",
];

pub type JournalSink =
    Arc<dyn Fn(JournalEntry) -> TransportFuture<'static, Result<(), String>> + Send + Sync>;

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
    pub client: Arc<LlmClient>,
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub graph: bool,
    pub never_store: Vec<NeverStoreRule>,
    pub journal: Option<JournalSink>,
    pub settings: Option<SettingsStore>,
    pub import_fetch: Option<UrlFetchOptions>,
    pub clock: Clock,
    pub decision: Option<Arc<dyn DecisionModel>>,
    pub rerank: Option<RerankCfg>,
}

impl<S: StorageLike + 'static> ServiceDeps<S> {
    #[must_use]
    pub fn new(cfg: Config, storage: Arc<S>, client: Arc<LlmClient>) -> Self {
        Self {
            cfg,
            storage,
            client,
            embeddings: None,
            graph: true,
            never_store: Vec::new(),
            journal: None,
            settings: None,
            import_fetch: None,
            clock: Clock::system(),
            decision: None,
            rerank: None,
        }
    }
}

pub struct MemoryService<S: StorageLike + 'static> {
    pub(crate) cfg: Config,
    pub(crate) data_dir: PathBuf,
    pub(crate) storage: Arc<S>,
    pub(crate) client: Arc<LlmClient>,
    pub(crate) embeddings: Option<Arc<dyn Embeddings>>,
    pub(crate) graph: bool,
    pub(crate) sink: JournalSink,
    pub(crate) settings: Arc<SharedSettings>,
    pub(crate) policy: PolicyReader,
    pub(crate) clock: Clock,
    pub(crate) buffer: Arc<SharedBuffer>,
    pub(crate) writers: std::sync::Mutex<idle_flush::Writers>,
    pub(crate) backoff: std::sync::Mutex<idle_flush::Backoffs>,
    pub(crate) imports: ImportJobs,
    pub(crate) import_fetch: Option<UrlFetchOptions>,
    pub(crate) feedback: FeedbackWindows,
    pub(crate) probes: crate::admin::probe_jobs::ProbeJobs,
    pub(crate) decision: Option<Arc<dyn DecisionModel>>,
    pub(crate) rerank: Option<(RerankCfg, Recent)>,
    pub(crate) projections: Arc<projection::Projections>,
    pub(crate) sources: sources::SourceStore,
    pub(crate) recorder: recorder::Recorder,
    pub(crate) warming: std::sync::atomic::AtomicBool,
}

pub fn require_text(field: &str, val: &JsonValue) -> Result<(), Fault> {
    match val {
        JsonValue::String(s) if !memory_core::js_text::js_trim(s).is_empty() => Ok(()),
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

pub fn assert_safe_id(id: &JsonValue) -> Result<String, Fault> {
    match id {
        JsonValue::String(s) if memory_id_shape(s) => Ok(s.clone()),
        _ => Err(Fault::bad_request("memory id must match mem-<hex>")),
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn open(deps: ServiceDeps<S>) -> Result<Self, Fault> {
        let store = match deps.settings {
            Some(store) => store,
            None => open_settings(&deps.cfg).await?,
        };
        let data_dir = PathBuf::from(&deps.cfg.data_dir);
        let sink: JournalSink = match deps.journal {
            Some(sink) => sink,
            None => {
                let dir = data_dir.clone();
                Arc::new(move |entry: JournalEntry| {
                    let dir = dir.clone();
                    Box::pin(async move {
                        append_journal_entry(&dir, &entry).await;
                        Ok(())
                    })
                })
            }
        };
        let wall = deps.clock.wall_ms.clone();
        let now = deps.clock.now.clone();
        let probe_now = deps.clock.now.clone();
        let conc = deps.cfg.llm_concurrency as usize;
        let recorder = recorder::Recorder::spawn(Arc::clone(&deps.storage), data_dir.clone());
        Ok(Self {
            imports: ImportJobs::new(&data_dir, move || now()),
            buffer: Arc::new(SharedBuffer::new(move || wall())),
            writers: std::sync::Mutex::default(),
            backoff: std::sync::Mutex::default(),
            data_dir,
            cfg: deps.cfg,
            storage: deps.storage,
            client: deps.client,
            embeddings: deps.embeddings,
            graph: deps.graph,
            sink,
            settings: Arc::new(SharedSettings::new(store)),
            policy: PolicyReader::new(deps.never_store),
            clock: deps.clock,
            import_fetch: deps.import_fetch,
            feedback: FeedbackWindows::new(),
            probes: crate::admin::probe_jobs::ProbeJobs::new(conc.max(1), probe_now),
            decision: deps.decision,
            rerank: deps.rerank.map(|c| (c, Recent::default())),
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
    pub fn settings(&self) -> &Arc<SharedSettings> {
        &self.settings
    }

    #[must_use]
    pub fn decision(&self) -> Option<&Arc<dyn DecisionModel>> {
        self.decision.as_ref()
    }

    pub async fn refresh(&self) -> Result<(), Fault> {
        Ok(self.settings.refresh().await?)
    }

    pub(crate) fn now(&self) -> String {
        (self.clock.now)()
    }

    pub(crate) async fn ingest_policy(&self) -> Result<IngestPolicy, Fault> {
        let eff = self.settings.read().await;
        self.policy.read(&eff).map_err(Fault::internal)
    }

    pub(crate) async fn reindex(&self, namespace: &str) {
        self.projections.spawn_refresh(
            self.storage.clone(),
            self.data_dir.clone(),
            namespace.to_owned(),
            self.graph,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(require_text("x", &JsonValue::String(" a ".to_owned())).is_ok());
        assert!(require_text("x", &JsonValue::String("  ".to_owned())).is_err());
        assert!(require_text("x", &JsonValue::Number(1.0)).is_err());
    }

    #[test]
    fn the_operation_split_is_seven_agent_and_eight_administrative() {
        assert_eq!(AGENT_OPERATIONS.len() + ADMIN_OPERATIONS.len(), 12);
        assert!(ADMIN_OPERATIONS.contains(&"purge"));
        assert!(!AGENT_OPERATIONS.contains(&"purge"));
    }
}
