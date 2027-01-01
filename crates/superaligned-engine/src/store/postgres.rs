mod accounts;
#[cfg(test)]
mod accounts_tests;
mod aliases;
#[cfg(test)]
mod aliases_tests;
pub(crate) mod client;
mod derive;
#[cfg(test)]
mod derive_tests;
mod edges;
mod embeddings;
mod encoding;
mod gc;
mod graph;
mod graphs;
#[cfg(test)]
mod graphs_tests;
mod held;
mod memory;
mod memory_stats;
#[cfg(test)]
mod memory_tests;
mod nodes;
#[cfg(test)]
mod nodes_tests;
mod record;
#[cfg(test)]
mod rename_tests;
mod stage;
mod vectors;
#[cfg(test)]
mod vectors_tests;
pub use accounts::Accounts;
pub use aliases::ALIAS;
pub use derive::DERIVED;
pub use encoding::{decode_uri_component, encode_uri_component};
pub use graphs::{Graph, Graphs, Standing};

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::core::graph::build::GraphFacts;
use crate::core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};
use serde_json::Value;

use crate::core::entity_alias::AliasEntry;
use crate::core::telemetry;
use crate::store::port::{
    BatchReads, Candidates, EmbeddingStamp, LockedWork, MemoryPatch, StorageLike, StoreError,
};
use crate::store::postgres::client::Client;
use crate::store::schema::{self, DEFAULT_GRAPH, DEFAULT_SCHEMA};

const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

const MAX_CONNECTIONS: usize = 10;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

const POOL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

const POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

const KEY_TURNS_SWEEP: usize = 512;

const LOCKED_RESERVE: usize = 3;

const BEGIN: &str = "begin";
const COMMIT: &str = "commit";
const ROLLBACK: &str = "rollback";
const UPDATE_REVISION: &str =
    "update schema_version set revision = revision + 1 where singleton returning revision";
const UPDATE_REVISION_AND_PROJECTION: &str = "update schema_version set revision = revision + 1, projection_revision = projection_revision + 1 where singleton returning revision, projection_revision::bigint";
const UPDATE_REVISION_AND_DERIVED: &str = "update schema_version set revision = revision + 1, projection_revision = projection_revision + 1, \
derived_revision = case when derived_revision = projection_revision and derived_ontology = $1 then projection_revision + 1 else derived_revision end \
where singleton returning revision, projection_revision::bigint";
const STAMP_VERSIONS: &str = "with stamped_nodes as (update nodes set revision_from = case when revision_from < 0 then $1 else revision_from end, revision_to = case when revision_to < 0 then $1 else revision_to end where revision_from < 0 or revision_to < 0), \
stamped_edges as (update edges set revision_from = case when revision_from < 0 then $1 else revision_from end, revision_to = case when revision_to < 0 then $1 else revision_to end where revision_from < 0 or revision_to < 0) \
update node_tombstones set erased_at_revision = $1 where erased_at_revision < 0";

const SELECT_SCHEMA_REVISION: &str =
    "select revision::text as revision from schema_version where singleton";
const SELECT_PROJECTION_REVISION: &str =
    "select projection_revision::text as revision from schema_version where singleton";
const SELECT_REVISION_PAIR: &str =
    "select projection_revision::text, revision from schema_version where singleton";

fn closed_error() -> StoreError {
    StoreError::Persistence(Box::new(StoreError::message(
        "PostgreSQL storage is closed",
    )))
}

pub(crate) fn store_error(error: tokio_postgres::Error) -> StoreError {
    StoreError::message(describe_error(&error))
}

#[must_use]
pub(crate) fn describe_error(error: &tokio_postgres::Error) -> String {
    let mut out = error.to_string();
    if let Some(db) = error.as_db_error() {
        out.push_str(&format!(
            ": {}: {} (SQLSTATE {})",
            db.severity(),
            db.message(),
            db.code().code()
        ));
        if let Some(detail) = db.detail() {
            out.push_str(&format!("; DETAIL: {detail}"));
        }
        if let Some(hint) = db.hint() {
            out.push_str(&format!("; HINT: {hint}"));
        }
        return out;
    }
    let mut src = std::error::Error::source(error);
    while let Some(e) = src {
        out.push_str(&format!(": {e}"));
        src = e.source();
    }
    out
}

#[must_use]
pub fn take_param(dsn: &str, key: &str) -> (String, Option<String>) {
    if let Some((base, query)) = dsn.split_once('?') {
        let mut kept: Vec<&str> = Vec::new();
        let mut val = None;
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some((k, v)) if k == key => val = Some(v.to_owned()),
                _ if !pair.is_empty() => kept.push(pair),
                _ => {}
            }
        }
        let cleaned = if kept.is_empty() {
            base.to_owned()
        } else {
            format!("{base}?{}", kept.join("&"))
        };
        (cleaned, val)
    } else {
        let mut kept: Vec<&str> = Vec::new();
        let mut val = None;
        for token in dsn.split_whitespace() {
            match token.split_once('=') {
                Some((k, v)) if k == key => val = Some(v.to_owned()),
                _ => kept.push(token),
            }
        }
        (kept.join(" "), val)
    }
}

pub fn ssl_mode_for(declared: Option<&str>) -> Result<(SslMode, bool), StoreError> {
    match declared {
        None | Some("disable") => Ok((SslMode::Disable, false)),
        Some("allow" | "prefer") => Ok((SslMode::Prefer, false)),
        Some("require" | "no-verify") => Ok((SslMode::Require, false)),
        Some("verify-ca" | "verify-full") => Ok((SslMode::Require, true)),
        Some(other) => Err(StoreError::message(format!("unsupported sslmode: {other}"))),
    }
}

#[derive(Debug)]
struct UnverifiedCertificates;

impl rustls::client::danger::ServerCertVerifier for UnverifiedCertificates {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

static NATIVE_ROOTS: std::sync::OnceLock<Arc<rustls::RootCertStore>> = std::sync::OnceLock::new();

fn native_roots() -> Arc<rustls::RootCertStore> {
    Arc::clone(NATIVE_ROOTS.get_or_init(|| {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(certificate);
        }
        Arc::new(roots)
    }))
}

fn tls_config(verified: bool, rootcert: Option<&Path>) -> Result<rustls::ClientConfig, StoreError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| {
            StoreError::message(format!("could not build the TLS configuration: {error}"))
        })?;
    let config = if verified {
        if let Some(path) = rootcert {
            let mut roots = rustls::RootCertStore::empty();
            let bad = |err: String| {
                StoreError::message(format!(
                    "could not load sslrootcert {}: {err}",
                    path.display()
                ))
            };
            let iter = CertificateDer::pem_file_iter(path).map_err(|err| bad(err.to_string()))?;
            for cert in iter {
                let cert = cert.map_err(|err| bad(err.to_string()))?;
                roots.add(cert).map_err(|err| bad(err.to_string()))?;
            }
            if roots.is_empty() {
                return Err(bad("no certificates found".to_owned()));
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        } else {
            builder
                .with_root_certificates(native_roots())
                .with_no_client_auth()
        }
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(UnverifiedCertificates))
            .with_no_client_auth()
    };
    Ok(config)
}

struct IdleConn {
    client: Arc<Client>,
    schema: String,
}

pub(crate) struct PooledConn {
    pool: Arc<Pool>,
    schema: String,
    client: Option<Arc<Client>>,
    reusable: bool,
    permit: Option<OwnedSemaphorePermit>,
}

impl PooledConn {
    fn client(&self) -> &Client {
        match &self.client {
            Some(client) => client.as_ref(),
            None => panic!("the pooled connection was already returned"),
        }
    }

    fn client_arc(&self) -> Arc<Client> {
        match &self.client {
            Some(client) => Arc::clone(client),
            None => panic!("the pooled connection was already returned"),
        }
    }

    fn keep(&mut self) {
        self.reusable = true;
    }
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        let client = self.client.take();
        if let Some(client) = &client
            && client.is_busy()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(client.cancel());
        }
        if let Some(client) = client
            && self.reusable
            && !client.is_busy()
            && !client.is_closed()
            && !self.pool.is_closed()
        {
            self.pool.idle().push(IdleConn {
                client,
                schema: std::mem::take(&mut self.schema),
            });
        }
        drop(self.permit.take());
    }
}

struct Pool {
    url: String,
    idle: std::sync::Mutex<Vec<IdleConn>>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    permits: Arc<Semaphore>,
    locked: Arc<Semaphore>,
    closed: AtomicBool,
    vectors: std::sync::OnceLock<vectors::VectorBackend>,
    held: held::HeldVectors,
    index_turn: tokio::sync::Mutex<()>,
}

impl Pool {
    fn new(url: String, max: usize) -> Self {
        Self {
            url,
            vectors: std::sync::OnceLock::new(),
            held: held::HeldVectors::default(),
            index_turn: tokio::sync::Mutex::new(()),
            idle: std::sync::Mutex::new(Vec::new()),
            tasks: std::sync::Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(max)),
            locked: Arc::new(Semaphore::new(max.saturating_sub(LOCKED_RESERVE).max(1))),
            closed: AtomicBool::new(false),
        }
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, Vec<tokio::task::JoinHandle<()>>> {
        match self.tasks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn spawn_connection<C>(&self, connection: C)
    where
        C: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
    {
        let handle = tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut tasks = self.tasks();
        tasks.retain(|task| !task.is_finished());
        tasks.push(handle);
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<IdleConn>> {
        match self.idle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn evict_schema(&self, schema: &str) {
        self.idle().retain(|entry| entry.schema != schema);
    }

    #[cfg(test)]
    pub(super) fn live_connections(&self) -> usize {
        self.tasks()
            .iter()
            .filter(|task| !task.is_finished())
            .count()
    }

    fn take_idle(&self, schema: &str) -> Option<IdleConn> {
        let mut idle = self.idle();
        idle.retain(|entry| !entry.client.is_closed());
        if let Some(pos) = idle.iter().position(|entry| entry.schema == schema) {
            return Some(idle.swap_remove(pos));
        }
        idle.pop()
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.permits.close();
        self.locked.close();
        let idle = std::mem::take(&mut *self.idle());
        drop(idle);
        let tasks = std::mem::take(&mut *self.tasks());
        let deadline = tokio::time::Instant::now() + POOL_SHUTDOWN_TIMEOUT;
        for task in tasks {
            let _ = tokio::time::timeout_at(deadline, task).await;
        }
    }

    async fn acquire(self: &Arc<Self>, schema: &str) -> Result<PooledConn, StoreError> {
        if self.is_closed() {
            return Err(closed_error());
        }
        schema::validate_schema_name(schema)?;
        let permit =
            tokio::time::timeout(POOL_ACQUIRE_TIMEOUT, self.permits.clone().acquire_owned())
                .await
                .map_err(|_| {
                    StoreError::Busy(format!(
                        "PostgreSQL pool exhausted: no connection free within {}s",
                        POOL_ACQUIRE_TIMEOUT.as_secs()
                    ))
                })?
                .map_err(|_| closed_error())?;
        if self.is_closed() {
            return Err(closed_error());
        }
        while let Some(idle) = self.take_idle(schema) {
            if idle.schema == schema {
                return Ok(PooledConn {
                    pool: Arc::clone(self),
                    schema: schema.to_owned(),
                    client: Some(idle.client),
                    reusable: false,
                    permit: Some(permit),
                });
            }
            let set_path = format!("set search_path to {}", schema::quote_schema(schema));
            match idle.client.execute(&set_path, &[]).await {
                Ok(_) => {
                    return Ok(PooledConn {
                        pool: Arc::clone(self),
                        schema: schema.to_owned(),
                        client: Some(idle.client),
                        reusable: false,
                        permit: Some(permit),
                    });
                }
                Err(_) if idle.client.is_closed() => continue,
                Err(error) => return Err(store_error(error)),
            }
        }
        let client = self.connect(schema).await?;
        Ok(PooledConn {
            pool: Arc::clone(self),
            schema: schema.to_owned(),
            client: Some(Arc::new(client)),
            reusable: false,
            permit: Some(permit),
        })
    }

    fn config(&self, schema: &str) -> Result<(Config, bool, Option<PathBuf>), StoreError> {
        let (cleaned, declared) = take_param(&self.url, "sslmode");
        let (cleaned, rootcert) = take_param(&cleaned, "sslrootcert");
        let rootcert = match rootcert {
            Some(v) if cleaned.contains("://") => Some(decode_uri_component(&v)?),
            v => v,
        }
        .map(PathBuf::from);
        let mut config: Config = cleaned
            .parse()
            .map_err(|error| StoreError::message(format!("invalid PostgreSQL DSN: {error}")))?;
        let (ssl_mode, verified) = ssl_mode_for(declared.as_deref())?;
        config.ssl_mode(ssl_mode);
        config.connect_timeout(CONNECT_TIMEOUT);
        config.options(format!(
            "-c search_path={schema} -c hnsw.iterative_scan=relaxed_order -c jit=off"
        ));
        Ok((config, verified, rootcert))
    }

    async fn connect(&self, schema: &str) -> Result<Client, StoreError> {
        let (config, verified, rootcert) = self.config(schema)?;
        match config.get_ssl_mode() {
            SslMode::Disable => {
                let (client, connection) = config.connect(NoTls).await.map_err(store_error)?;
                self.spawn_connection(connection);
                Ok(Client::new(client, None))
            }
            _ => {
                let connector = MakeRustlsConnect::new(tls_config(verified, rootcert.as_deref())?);
                let (client, connection) = config
                    .connect(connector.clone())
                    .await
                    .map_err(store_error)?;
                self.spawn_connection(connection);
                Ok(Client::new(client, Some(connector)))
            }
        }
    }
}

struct ActiveTx {
    schema: String,
    client: Arc<Client>,
    dirty: bool,
    projection: bool,
    derived: Option<String>,
    versions: bool,
    rollback: bool,
    changed: Vec<String>,
    stage: Option<stage::Stage>,
}

tokio::task_local! {
    static ACTIVE_TX: RefCell<Option<ActiveTx>>;
}

pub async fn detached<F: Future>(f: F) -> F::Output {
    ACTIVE_TX.scope(RefCell::new(None), f).await
}

pub(crate) enum WorkClient {
    Active(Arc<Client>),
    Pooled(PooledConn),
}

impl WorkClient {
    pub(crate) fn client(&self) -> &Client {
        match self {
            WorkClient::Active(client) => client,
            WorkClient::Pooled(connection) => connection.client(),
        }
    }
}

pub(crate) struct Backend {
    pool: Arc<Pool>,
    schema: String,
    owns_pool: bool,
    closed: AtomicBool,
    graph: String,
    pub(crate) identity: String,
    key_turns: std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    locked: Arc<Semaphore>,
    pub(crate) changes: crate::store::changes::ChangeLog,
    ontology: std::sync::RwLock<Option<Arc<derive::Ontology>>>,
    pub(crate) idem_pruned: std::sync::Mutex<Option<std::time::Instant>>,
    embedded: tokio::sync::Mutex<Option<(EmbeddingStamp, String, bool)>>,
    counted: tokio::sync::Mutex<Option<crate::core::graph::types::GraphStats>>,
}

impl Backend {
    async fn key_turn(&self, key: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut turns = match self.key_turns.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            if turns.len() > KEY_TURNS_SWEEP {
                turns.retain(|_, w| w.strong_count() > 0);
            }
            match turns.get(key).and_then(Weak::upgrade) {
                Some(t) => t,
                None => {
                    let t = Arc::new(tokio::sync::Mutex::new(()));
                    turns.insert(key.to_owned(), Arc::downgrade(&t));
                    t
                }
            }
        };
        turn.lock_owned().await
    }

    async fn locked_transaction<T, F, Fut>(&self, lock_key: &str, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        telemetry::timed_store("locked_tx", async {
            let (_turn, _slot) = if self.in_transaction() {
                (None, None)
            } else {
                let turn = self.key_turn(lock_key).await;
                let detached = ACTIVE_TX.try_with(|_| ()).is_ok();
                let slot = if detached {
                    None
                } else {
                    Some(
                        Arc::clone(&self.locked)
                            .acquire_owned()
                            .await
                            .map_err(|_| closed_error())?,
                    )
                };
                (Some(turn), slot)
            };
            self.transaction_result(|| async {
                self.lock(lock_key).await?;
                work().await
            })
            .await
        })
        .await
    }

    pub(crate) fn schema(&self) -> &str {
        &self.schema
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.pool.is_closed()
    }

    fn ensure_open(&self) -> Result<(), StoreError> {
        if self.is_closed() {
            Err(closed_error())
        } else {
            Ok(())
        }
    }

    fn locator_for(&self, id: &str) -> String {
        format!("postgres:{}:{}", self.identity, encode_uri_component(id))
    }

    fn active_client_if_any(&self) -> Option<Arc<Client>> {
        ACTIVE_TX
            .try_with(|slot| {
                slot.borrow().as_ref().and_then(|tx| {
                    if tx.schema == self.schema {
                        Some(tx.client.clone())
                    } else {
                        None
                    }
                })
            })
            .ok()
            .flatten()
    }

    pub(crate) fn active_client(&self) -> Result<Arc<Client>, StoreError> {
        self.active_client_if_any()
            .ok_or_else(|| StoreError::message("no PostgreSQL transaction is active"))
    }

    pub(crate) fn in_transaction(&self) -> bool {
        self.active_client_if_any().is_some()
    }

    pub(crate) fn mark_changed(&self, id: &str) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.changed.push(id.to_owned());
            }
        });
    }

    pub(crate) fn mark_dirty(&self, projection: bool) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.dirty = true;
                tx.projection |= projection;
            }
        });
    }

    pub(crate) fn mark_derived(&self, mark: &str) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.derived = Some(mark.to_owned());
            }
        });
    }

    pub(crate) fn mark_versions(&self) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.versions = true;
            }
        });
    }

    pub(crate) fn request_rollback(&self) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut()
                && tx.schema == self.schema
            {
                tx.rollback = true;
            }
        });
    }

    async fn lock(&self, key: &str) -> Result<(), StoreError> {
        let client = self.active_client()?;
        let lock_key = format!("{}:{}", self.identity, key);
        client
            .query(schema::ADVISORY_XACT_LOCK, &[&lock_key])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    fn vectors(&self) -> &vectors::VectorBackend {
        self.pool.vectors.get().unwrap_or(&vectors::SCAN)
    }

    fn scans_vectors(&self) -> bool {
        matches!(self.vectors(), vectors::VectorBackend::Scan(_))
    }

    pub(crate) async fn work_client(&self) -> Result<WorkClient, StoreError> {
        self.settled().await?;
        self.raw_client().await
    }

    async fn raw_client(&self) -> Result<WorkClient, StoreError> {
        self.ensure_open()?;
        if let Some(client) = self.active_client_if_any() {
            return Ok(WorkClient::Active(client));
        }
        let mut conn = self.pool.acquire(&self.schema).await?;
        conn.keep();
        Ok(WorkClient::Pooled(conn))
    }

    async fn run_transaction<T, F, Fut>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        self.ensure_open()?;
        if self.in_transaction() {
            self.settled().await?;
            return Ok(work().await);
        }
        let mut pooled = self.pool.acquire(&self.schema).await?;
        let client = pooled.client_arc();
        client.execute(BEGIN, &[]).await.map_err(store_error)?;
        let slot = RefCell::new(Some(ActiveTx {
            schema: self.schema.clone(),
            client: client.clone(),
            dirty: false,
            projection: false,
            derived: None,
            versions: false,
            rollback: false,
            changed: Vec::new(),
            stage: None,
        }));
        let (value, (dirty, projection, derived, versions, rollback, changed)) = ACTIVE_TX
            .scope(slot, async {
                let value = work().await;
                let flags = ACTIVE_TX.with(|slot| {
                    slot.borrow_mut().as_mut().map_or(
                        (false, false, None, false, false, Vec::new()),
                        |tx| {
                            (
                                tx.dirty,
                                tx.projection,
                                tx.derived.take(),
                                tx.versions,
                                tx.rollback,
                                std::mem::take(&mut tx.changed),
                            )
                        },
                    )
                });
                (value, flags)
            })
            .await;
        if rollback {
            client.execute(ROLLBACK, &[]).await.map_err(store_error)?;
        } else {
            let mut moved = None;
            if dirty {
                let row = match (projection, &derived) {
                    (true, Some(mark)) => {
                        client.query_one(UPDATE_REVISION_AND_DERIVED, &[mark]).await
                    }
                    (true, None) => client.query_one(UPDATE_REVISION_AND_PROJECTION, &[]).await,
                    (false, _) => client.query_one(UPDATE_REVISION, &[]).await,
                }
                .map_err(store_error)?;
                if projection {
                    moved = Some(row.get::<_, i64>(1));
                }
                if versions {
                    client
                        .execute(STAMP_VERSIONS, &[&row.get::<_, i64>(0)])
                        .await
                        .map_err(store_error)?;
                }
            }
            client.execute(COMMIT, &[]).await.map_err(store_error)?;
            if let Some(rev) = moved {
                self.changes.record(rev, changed);
            }
        }
        pooled.keep();
        Ok(value)
    }

    pub(crate) async fn transaction_result<T, F, Fut>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        self.run_transaction(|| async {
            match work().await {
                Ok(value) => Ok(value),
                Err(error) => {
                    self.request_rollback();
                    Err(error)
                }
            }
        })
        .await?
    }

    async fn read_revision(&self, projection: bool) -> Result<String, StoreError> {
        telemetry::timed_store("read_revision", async {
            let statement = if projection {
                SELECT_PROJECTION_REVISION
            } else {
                SELECT_SCHEMA_REVISION
            };
            let rows = self
                .work_client()
                .await?
                .client()
                .query(statement, &[])
                .await
                .map_err(store_error)?;
            let Some(row) = rows.first() else {
                return Err(StoreError::message(schema::METADATA_MISSING));
            };
            Ok(format!("{}:{}", self.identity, row.get::<_, String>(0)))
        })
        .await
    }

    async fn read_revision_pair(&self) -> Result<(String, i64), StoreError> {
        telemetry::timed_store("read_revision", async {
            let rows = self
                .work_client()
                .await?
                .client()
                .query(SELECT_REVISION_PAIR, &[])
                .await
                .map_err(store_error)?;
            let Some(row) = rows.first() else {
                return Err(StoreError::message(schema::METADATA_MISSING));
            };
            Ok((
                format!("{}:{}", self.identity, row.get::<_, String>(0)),
                row.get::<_, i64>(1),
            ))
        })
        .await
    }

    async fn close(&self) -> Result<(), StoreError> {
        self.closed.store(true, Ordering::SeqCst);
        if self.owns_pool {
            self.pool.close().await;
        } else {
            self.pool.evict_schema(&self.schema);
        }
        Ok(())
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct OrderedIds {
    pub(crate) first: u64,
    pub(crate) next: std::cell::Cell<u64>,
    pub(crate) derived: std::cell::Cell<u64>,
    pub(crate) reruns: std::cell::Cell<usize>,
    pub(crate) ticks: std::cell::Cell<u64>,
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static ORDERED_IDS: OrderedIds;
}

pub(crate) fn fresh_id() -> String {
    #[cfg(test)]
    if let Ok(n) = ORDERED_IDS.try_with(|ids| ids.next.replace(ids.next.get() + 1)) {
        return format!("00000000-0000-4000-8000-{n:012x}");
    }
    uuid::Uuid::new_v4().to_string()
}

fn derived_id() -> String {
    #[cfg(test)]
    if let Ok(n) = ORDERED_IDS.try_with(|ids| ids.derived.replace(ids.derived.get() + 1)) {
        return format!("ffffffff-0000-4000-8000-{n:012x}");
    }
    uuid::Uuid::new_v4().to_string()
}

fn namespace_of(frontmatter: &MemoryFrontmatter) -> &str {
    frontmatter
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

#[derive(Default)]
pub struct PostgresOptions {
    pub url: String,
    pub schema: Option<String>,
    pub pool_max: Option<usize>,
}

#[derive(Clone)]
pub struct PostgresStore {
    storage: PostgresStorage,
}

impl PostgresStore {
    #[must_use]
    pub fn storage(&self) -> PostgresStorage {
        self.storage.clone()
    }

    pub(crate) fn backend(&self) -> Arc<Backend> {
        Arc::clone(&self.storage.backend)
    }

    pub fn limit_vector_memory(&self, megabytes: u32) {
        self.storage.backend.pool.held.limit(megabytes);
    }

    #[must_use]
    pub fn schema(&self) -> &str {
        self.storage.backend.schema()
    }

    #[must_use]
    pub fn graph(&self) -> &str {
        &self.storage.backend.graph
    }

    #[must_use]
    pub fn identity(&self) -> &str {
        &self.storage.backend.identity
    }

    pub async fn close(&self) -> Result<(), StoreError> {
        self.storage.backend.close().await
    }
}

pub async fn open_postgres_storage(options: PostgresOptions) -> Result<PostgresStore, StoreError> {
    open(options).await
}

async fn open(options: PostgresOptions) -> Result<PostgresStore, StoreError> {
    let PostgresOptions {
        url,
        schema,
        pool_max,
    } = options;
    let (url, named) = take_param(&url, "schema");
    let schema = schema
        .or(named)
        .unwrap_or_else(|| DEFAULT_SCHEMA.to_owned());
    let max = pool_max.unwrap_or(MAX_CONNECTIONS);
    graphs::open_store(url, schema, DEFAULT_GRAPH, max).await
}

pub async fn read_schema_version(url: &str) -> Result<(String, Option<i32>), StoreError> {
    let (url, named) = take_param(url, "schema");
    let schema = named.unwrap_or_else(|| DEFAULT_SCHEMA.to_owned());
    schema::validate_schema_name(&schema)?;
    let pool = Arc::new(Pool::new(url, 1));
    let res = async {
        let conn = pool.acquire(&schema).await?;
        let table = format!("{}.schema_version", schema::quote_schema(&schema));
        let found: Option<String> = conn
            .client()
            .query_one("select to_regclass($1)::text", &[&table])
            .await
            .map_err(store_error)?
            .get(0);
        if found.is_none() {
            return Ok(None);
        }
        let rows = conn
            .client()
            .query(&format!("select version from {table}"), &[])
            .await
            .map_err(store_error)?;
        Ok(rows.first().map(|r| r.get(0)))
    }
    .await;
    pool.close().await;
    res.map(|v| (schema, v))
}

#[derive(Clone)]
pub struct PostgresStorage {
    backend: Arc<Backend>,
}

fn persistence(err: StoreError) -> StoreError {
    if err.is_persistence() {
        err
    } else {
        StoreError::Persistence(Box::new(err))
    }
}

impl StorageLike for PostgresStorage {
    async fn aliases(&self, namespace: &str) -> Result<Vec<AliasEntry>, StoreError> {
        Ok(self
            .backend
            .aliases()
            .await
            .map_err(persistence)?
            .into_iter()
            .filter(|(ns, _)| ns == namespace)
            .map(|(_, entry)| entry)
            .collect())
    }

    async fn principal_entity(&self) -> Result<Option<String>, StoreError> {
        self.backend.principal_entity().await.map_err(persistence)
    }

    async fn idem_get(&self, fp: &str) -> Result<Option<String>, StoreError> {
        self.backend.idem_get(fp).await.map_err(persistence)
    }

    async fn idem_put(&self, fp: &str, body: &str) -> Result<(), StoreError> {
        self.backend.idem_put(fp, body).await.map_err(persistence)
    }

    fn with_lock<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: LockedWork<'a, T>,
    ) -> LockedWork<'a, T> {
        Box::pin(async move {
            self.backend
                .locked_transaction(&format!("lock:{key}"), || work)
                .await
                .map_err(persistence)
        })
    }

    fn with_batch<'a, T: Send + 'a>(
        &'a self,
        key: &'a str,
        work: LockedWork<'a, T>,
    ) -> LockedWork<'a, Option<T>> {
        let backend = &self.backend;
        if backend.in_transaction() {
            return Box::pin(async move { self.with_lock(key, work).await.map(Some) });
        }
        Box::pin(async move {
            backend
                .locked_transaction(&format!("lock:{key}"), || async {
                    backend.begin_stage();
                    let res = work.await;
                    if backend.finish_stage(res.is_ok()).await {
                        return res.map(Some);
                    }
                    backend.request_rollback();
                    #[cfg(test)]
                    let _ = ORDERED_IDS.try_with(|ids| {
                        ids.next.set(ids.first);
                        ids.ticks.set(0);
                        ids.reruns.set(ids.reruns.get() + 1);
                    });
                    Ok(None)
                })
                .await
                .map_err(persistence)
        })
    }

    async fn prefetch(&self, reads: &BatchReads) -> Result<(), StoreError> {
        if self.backend.staging() {
            return self.backend.prefetch(reads).await;
        }
        Ok(())
    }

    async fn flush_batch(&self) -> Result<(), StoreError> {
        self.backend.settled().await
    }

    async fn id_is_free(&self, id: &str) -> Result<bool, StoreError> {
        if self.backend.staging() {
            return Ok(self.backend.mint(id));
        }
        Ok(self.latest_nodes_by_ids(&[id.to_owned()]).await?.is_empty())
    }

    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        self.backend.write_memory(&write).await
    }

    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let memory = if self.backend.staging() {
            self.backend.staged_record(id, false).await?
        } else {
            self.backend.read_id(id).await?
        };
        Ok(memory.filter(|file| {
            namespace.is_none_or(|namespace| namespace_of(&file.frontmatter) == namespace)
        }))
    }

    async fn get_memory_for_update(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let file = if self.backend.staging() {
            self.backend.staged_record(id, true).await?
        } else {
            self.backend.record_for_update(id).await?
        };
        Ok(file.filter(|f| namespace.is_none_or(|ns| namespace_of(&f.frontmatter) == ns)))
    }

    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        match namespace {
            None => {
                self.backend
                    .records(" order by id collate \"C\"", &[])
                    .await
            }
            Some(namespace) => {
                self.backend
                    .records(
                        " and properties->>'namespace' = $1 order by id collate \"C\"",
                        &[&namespace],
                    )
                    .await
            }
        }
    }

    async fn read_memories_where(
        &self,
        namespace: &str,
        field: &'static str,
        val: &str,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        if self.backend.staging()
            && let Some(field) = [stage::HASH, stage::ENTITY]
                .into_iter()
                .find(|f| *f == field)
        {
            return self.backend.staged_lookup(namespace, field, val).await;
        }
        let filter = if field == "entityRef" {
            " and properties->>'namespace' = $1 and lower(btrim(properties->>'entityRef')) = lower(btrim($2)) order by id collate \"C\"".to_owned()
        } else {
            format!(
                " and properties->>'namespace' = $1 and properties->>'{field}' = $2 order by id collate \"C\""
            )
        };
        self.backend.records(&filter, &[&namespace, &val]).await
    }

    async fn memory_versions(&self, ns: &str) -> Result<Option<Vec<(String, String)>>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                "select id, revision_from::text from nodes where revision_to is null and content is not null and properties->>'namespace' = $1",
                &[&ns],
            )
            .await
            .map_err(store_error)?;
        Ok(Some(rows.iter().map(|r| (r.get(0), r.get(1))).collect()))
    }

    async fn memories_by_ids(&self, ids: &[String]) -> Result<Vec<MemoryFile>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.backend.records(" and id = any($1)", &[&ids]).await
    }

    async fn graph_facts(&self, ns: &str) -> Result<Option<Vec<GraphFacts>>, StoreError> {
        self.stored_graph("m.properties->>'namespace'", &[ns.to_owned()])
            .await
            .map(Some)
    }

    async fn graph_facts_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Option<Vec<GraphFacts>>, StoreError> {
        self.stored_graph("n.id", ids).await.map(Some)
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.backend.update_memory(id, patch, clear).await
    }

    async fn record_access(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.backend
            .record_access_batch(&[id.to_owned()], at_iso)
            .await
    }

    async fn record_access_many(&self, ids: &[String], at_iso: &str) -> Result<(), StoreError> {
        self.backend.record_access_batch(ids, at_iso).await
    }

    async fn record_recurrence(&self, id: &str, at_iso: &str) -> Result<(), StoreError> {
        self.backend.record_recurrence(id, at_iso).await
    }

    async fn bump_usage(
        &self,
        ids: &[String],
        field: crate::store::port::UsageField,
    ) -> Result<(), StoreError> {
        self.backend.bump_usage(ids, field).await
    }

    async fn retraction_candidates(
        &self,
        min_misleading: i64,
        workspace: Option<&str>,
    ) -> Result<Vec<crate::store::port::RetractionCandidateRow>, StoreError> {
        self.backend
            .retraction_candidates(min_misleading, workspace)
            .await
    }

    async fn erase_node(&self, id: &str) -> Result<bool, StoreError> {
        self.erase_node(id).await
    }

    async fn node_versions(&self, id: &str) -> Result<Vec<MemoryFile>, StoreError> {
        self.node_versions(id).await
    }

    async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
        self.backend.read_revision(true).await.map(Some)
    }

    fn memory_changes(&self, from: &str, to: &str) -> Option<Vec<String>> {
        self.backend.changes.since(from, to)
    }

    async fn schema_version(&self) -> Result<Option<(i64, i64)>, StoreError> {
        let row = self
            .backend
            .work_client()
            .await?
            .client()
            .query_one(
                "select version::bigint from schema_version where singleton",
                &[],
            )
            .await
            .map_err(store_error)?;
        Ok(Some((row.get(0), i64::from(schema::CURRENT_VERSION))))
    }

    async fn graph_revision(&self) -> Result<Option<i64>, StoreError> {
        self.revision().await.map(Some)
    }

    async fn revisions(&self) -> Result<(Option<String>, Option<i64>), StoreError> {
        let (mem, graph) = self.backend.read_revision_pair().await?;
        Ok((Some(mem), Some(graph)))
    }

    async fn nodes_at(
        &self,
        rev: Option<i64>,
    ) -> Result<Vec<crate::core::graph::types::Node>, StoreError> {
        self.nodes_at(rev).await
    }

    async fn candidate_nodes(
        &self,
        ask: Candidates<'_>,
        cap: usize,
    ) -> Result<(Vec<crate::core::graph::types::Node>, bool), StoreError> {
        self.candidate_nodes(ask, cap).await
    }

    async fn node_changes(
        &self,
        from_rev: i64,
        to_rev: i64,
    ) -> Result<Option<Vec<String>>, StoreError> {
        self.node_changes(from_rev, to_rev).await
    }

    async fn edges_at(
        &self,
        rev: Option<i64>,
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.edges_at(rev).await
    }

    async fn node_by_id(
        &self,
        id: &str,
        revision: Option<i64>,
    ) -> Result<Option<crate::core::graph::types::Node>, StoreError> {
        self.node_by_id(id, revision).await
    }

    async fn edge_by_id(
        &self,
        id: &str,
        revision: Option<i64>,
    ) -> Result<Option<crate::core::graph::types::Edge>, StoreError> {
        self.edge_by_id(id, revision).await
    }

    async fn list_nodes_filtered(
        &self,
        kind: Option<&str>,
        revision: Option<i64>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<Vec<crate::core::graph::types::Node>, StoreError> {
        self.list_nodes_filtered(kind, revision, limit, offset)
            .await
    }

    async fn list_edges_filtered(
        &self,
        kind: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        revision: Option<i64>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.list_edges_filtered(kind, from, to, revision, limit, offset)
            .await
    }

    async fn graph_stats(&self) -> Result<crate::core::graph::types::GraphStats, StoreError> {
        self.graph_stats().await
    }

    async fn graph_gc(
        &self,
        vocab: &crate::core::vocab::Vocabulary,
        dry_run: bool,
    ) -> Result<crate::core::graph::types::GraphGcReport, StoreError> {
        self.graph_gc(vocab, dry_run).await
    }

    async fn node_kinds(
        &self,
        ids: &[String],
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        self.node_kinds(ids).await
    }

    async fn edges_touching(
        &self,
        ids: &[String],
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.edges_touching(ids).await
    }

    async fn nodes_by_types(
        &self,
        kinds: &[String],
    ) -> Result<Vec<crate::core::graph::types::Node>, StoreError> {
        self.nodes_by_types(kinds).await
    }

    async fn nodes_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<crate::core::graph::types::Node>, StoreError> {
        self.nodes_by_ids(ids).await
    }

    async fn latest_nodes_by_ids(
        &self,
        ids: &[String],
    ) -> Result<Vec<(crate::core::graph::types::Node, bool)>, StoreError> {
        self.latest_nodes_by_ids(ids).await
    }

    async fn edges_from_types(
        &self,
        srcs: &[String],
        kinds: &[String],
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.edges_from_types(srcs, kinds).await
    }

    async fn edges_to_types(
        &self,
        dsts: &[String],
        kinds: &[String],
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.edges_to_types(dsts, kinds).await
    }

    async fn composite_step_edges(
        &self,
        root_ids: &[String],
        entry_edges: &[String],
        sequence_edges: &[String],
        max_depth: usize,
    ) -> Result<Vec<crate::core::graph::types::Edge>, StoreError> {
        self.composite_step_edges(root_ids, entry_edges, sequence_edges, max_depth)
            .await
    }

    async fn record_recall_event(
        &self,
        event: &crate::store::port::RecallEventRecord,
    ) -> Result<(), StoreError> {
        self.backend.record_recall_event(event).await
    }

    async fn prune_recall_events(&self, older_than_iso: &str) -> Result<u64, StoreError> {
        self.backend.prune_recall_events(older_than_iso).await
    }

    async fn playbook_recall_agents(
        &self,
        playbook_ids: &[String],
        since_iso: &str,
    ) -> Result<std::collections::BTreeMap<String, Vec<String>>, StoreError> {
        self.backend
            .playbook_recall_agents(playbook_ids, since_iso)
            .await
    }

    async fn reuse_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
        limit: usize,
        skip_flows: bool,
    ) -> Result<Option<crate::store::port::ReuseMetricsAggregate>, StoreError> {
        self.backend
            .reuse_metrics(since_iso, workspace, limit, skip_flows)
            .await
            .map(Some)
    }

    async fn recall_events_since(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<crate::store::port::StoredRecallEvent>, StoreError> {
        self.backend.recall_events_since(since_iso, workspace).await
    }

    async fn injection_metrics(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<crate::store::port::InjectionMetrics, StoreError> {
        self.backend.injection_metrics(since_iso, workspace).await
    }

    async fn injection_quality(
        &self,
        since_iso: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<crate::store::port::SessionInjectionQuality>, StoreError> {
        self.backend.injection_quality(since_iso, workspace).await
    }

    async fn record_graph_event(
        &self,
        event: &crate::store::port::GraphEventWrite,
    ) -> Result<crate::store::port::GraphEventRecord, StoreError> {
        self.backend.record_graph_event(event).await
    }

    async fn list_graph_events(
        &self,
        query: &crate::store::port::GraphEventQuery,
    ) -> Result<Vec<crate::store::port::GraphEventRecord>, StoreError> {
        self.backend.list_graph_events(query).await
    }

    async fn prune_graph_events(&self, older_than_iso: &str) -> Result<u64, StoreError> {
        self.backend.prune_graph_events(older_than_iso).await
    }

    async fn source_nodes(
        &self,
        ids: &[String],
        radius: i64,
    ) -> Result<Vec<crate::core::types::SourceNode>, StoreError> {
        self.source_nodes(ids, radius).await
    }

    async fn add_node(
        &self,
        node: crate::core::graph::types::Node,
    ) -> Result<crate::core::graph::types::Node, StoreError> {
        self.add_node(node).await
    }

    async fn set_node(&self, node: &crate::core::graph::types::Node) -> Result<bool, StoreError> {
        self.set_node(node).await
    }

    async fn set_nodes_batch(
        &self,
        nodes: &[crate::core::graph::types::Node],
    ) -> Result<usize, StoreError> {
        self.set_nodes_batch(nodes).await
    }

    async fn close_node(&self, id: &str) -> Result<bool, StoreError> {
        self.close_node(id).await
    }

    async fn add_edge(
        &self,
        edge: crate::core::graph::types::Edge,
    ) -> Result<crate::core::graph::types::Edge, StoreError> {
        self.add_edge(edge).await
    }

    async fn set_edge(&self, edge: &crate::core::graph::types::Edge) -> Result<bool, StoreError> {
        self.set_edge(edge).await
    }

    async fn close_edge(&self, id: &str) -> Result<bool, StoreError> {
        self.close_edge(id).await
    }

    async fn upsert_memory_embeddings(
        &self,
        rows: &[crate::store::port::MemoryEmbeddingRow],
    ) -> Result<usize, StoreError> {
        self.upsert_memory_embeddings(rows).await
    }

    async fn embedding_stamp(&self) -> Result<Option<EmbeddingStamp>, StoreError> {
        self.backend.embedding_stamp().await.map(Some)
    }

    async fn has_embeddings(&self, model_id: &str) -> Result<bool, StoreError> {
        self.backend.has_embeddings(model_id).await
    }

    async fn nearest_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<crate::core::search::vector::VectorHit>, StoreError> {
        self.backend
            .nearest_embeddings(model_id, query, ids, limit)
            .await
    }

    async fn embedding_cosines(
        &self,
        model_id: &str,
        query: &[f32],
        ids: &[String],
    ) -> Result<Vec<crate::core::search::vector::VectorHit>, StoreError> {
        self.backend.embedding_cosines(model_id, query, ids).await
    }

    async fn nearest_entity_embeddings(
        &self,
        model_id: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<crate::store::port::EntityVectorHit>, StoreError> {
        self.backend
            .nearest_entity_embeddings(model_id, query, limit)
            .await
    }

    async fn load_embeddings(
        &self,
        model_id: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
        self.backend.load_embeddings(model_id, ids).await
    }

    async fn sync_vector_column(&self, limit: usize) -> Result<usize, StoreError> {
        self.backend.sync_vector_column(limit).await
    }

    async fn list_pending_embeddings(
        &self,
        model_id: &str,
        changed_after: Option<i64>,
        limit: usize,
    ) -> Result<Vec<crate::store::port::PendingEmbeddingRow>, StoreError> {
        self.list_pending_embeddings(model_id, changed_after, limit)
            .await
    }

    async fn embedding_stats(
        &self,
        model_id: &str,
    ) -> Result<crate::store::port::EmbeddingStoreStats, StoreError> {
        self.embedding_stats(model_id).await
    }

    async fn clear_memory_embeddings(&self) -> Result<u64, StoreError> {
        self.clear_memory_embeddings().await
    }
}

#[cfg(test)]
#[path = "postgres_tests.rs"]
mod tests;
