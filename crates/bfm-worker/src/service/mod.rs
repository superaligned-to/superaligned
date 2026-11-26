mod buffer;
mod idle_flush;
mod imports;
mod ingest;
mod observe;
mod queue;

use std::ops::Deref;
use std::sync::Arc;

use bfm_core::access::{Access, Actor, CatalogScopes, Grants, Origin, Scope, Scopes, WORKER};
use bfm_service::fault::{Fault, ServiceCode};
use bfm_service::http::TransportFuture;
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

pub(crate) fn refused(fault: &Fault) -> bool {
    matches!(fault, Fault::Service(err) if err.code == ServiceCode::Forbidden)
}

/// Answers the access a token id resolves to now: `None` once the token is
/// revoked, its user disabled or either removed.
pub type Origins =
    Arc<dyn Fn(String) -> TransportFuture<'static, Result<Option<Access>, Fault>> + Send + Sync>;

pub struct WorkerDeps {
    pub client: Arc<LlmClient>,
    pub import_fetch: Option<UrlFetchOptions>,
    pub origins: Origins,
}

impl WorkerDeps {
    #[must_use]
    pub fn new(client: Arc<LlmClient>, origins: Origins) -> Self {
        Self {
            client,
            import_fetch: None,
            origins,
        }
    }
}

fn own_access() -> Access {
    let held = [Scope::Read, Scope::Write, Scope::Lifecycle]
        .into_iter()
        .fold(Scopes::default(), Scopes::with);
    Access {
        actor: Actor {
            principal: WORKER.to_owned(),
            token: WORKER.to_owned(),
            on_behalf_of: None,
        },
        grants: Grants::new(held, Vec::new()),
        catalog: CatalogScopes::default(),
        delegate: true,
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
    access: Access,
    origins: Origins,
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
            access: own_access(),
            origins: deps.origins,
            svc,
        }
    }

    /// The access this worker writes with for `origin`: its own scopes,
    /// `read`, `write` and `lifecycle` on every graph, narrowed to those the
    /// origin's token holds now.
    ///
    /// # Errors
    ///
    /// Answers forbidden once the token no longer resolves to the principal
    /// that queued the work.
    pub(crate) async fn acting(&self, origin: &Origin) -> Result<Access, Fault> {
        let held = (self.origins)(origin.token.clone())
            .await?
            .filter(|cur| origin.principal.is_empty() || cur.actor.principal == origin.principal)
            .ok_or_else(|| {
                Fault::service(
                    ServiceCode::Forbidden,
                    format!("token {} no longer admits the work it queued", origin.token),
                )
            })?;
        Ok(self.access.on_behalf(&held)?)
    }

    #[must_use]
    pub fn engine(&self) -> &Arc<MemoryService<S>> {
        &self.svc
    }
}
