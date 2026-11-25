mod buffer;
mod idle_flush;
mod imports;
mod ingest;
mod observe;
mod queue;

use std::ops::Deref;
use std::sync::Arc;

use bfm_service::service::MemoryService;
use bfm_store::port::StorageLike;

use crate::import_admin::ImportJobs;
use crate::import_sources::UrlFetchOptions;
use crate::llm::LlmClient;

pub use buffer::SharedBuffer;
pub use idle_flush::IDLE_FLUSH_INTERVAL;
pub use imports::StartImport;
pub use ingest::{IngestOut, IngestResult, Reject, Verdict};
pub use observe::ObserveRequest;
pub use queue::{DONE_RETENTION_DAYS, PendingImport};

pub struct WorkerDeps {
    pub client: Arc<LlmClient>,
    pub import_fetch: Option<UrlFetchOptions>,
}

impl WorkerDeps {
    #[must_use]
    pub fn new(client: Arc<LlmClient>) -> Self {
        Self {
            client,
            import_fetch: None,
        }
    }
}

pub struct Worker<S: StorageLike + 'static> {
    svc: Arc<MemoryService<S>>,
    pub(crate) client: Arc<LlmClient>,
    pub(crate) buffer: Arc<SharedBuffer>,
    pub(crate) writers: std::sync::Mutex<idle_flush::Writers>,
    pub(crate) held: std::sync::Mutex<queue::Held>,
    pub(crate) worker: String,
    pub(crate) wake: tokio::sync::Notify,
    pub(crate) imports: ImportJobs,
    pub(crate) import_fetch: Option<UrlFetchOptions>,
}

impl<S: StorageLike + 'static> Deref for Worker<S> {
    type Target = MemoryService<S>;

    fn deref(&self) -> &MemoryService<S> {
        &self.svc
    }
}

impl<S: StorageLike + 'static> Worker<S> {
    #[must_use]
    pub fn new(svc: Arc<MemoryService<S>>, deps: WorkerDeps) -> Self {
        let clock = svc.clock();
        let (wall, now) = (clock.wall_ms.clone(), clock.now.clone());
        Self {
            imports: ImportJobs::new(svc.data_dir(), move || now()),
            buffer: Arc::new(SharedBuffer::new(move || wall())),
            writers: std::sync::Mutex::default(),
            held: std::sync::Mutex::default(),
            worker: format!("memory-{}", uuid::Uuid::new_v4().simple()),
            wake: tokio::sync::Notify::new(),
            client: deps.client,
            import_fetch: deps.import_fetch,
            svc,
        }
    }

    #[must_use]
    pub fn engine(&self) -> &Arc<MemoryService<S>> {
        &self.svc
    }
}
