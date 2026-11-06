//! The PostgreSQL backend: schema v3, the migration ladder under the advisory
//! lock, and the `StorageLike`/`StateStore` surface.
//!
//! Formats are frozen: the Node engine (`apps/server/src/persistence/postgres.ts`)
//! and this one must read each other's rows. The observable semantics are the Node ones: `with_lock` and every
//! state mutation are one transaction holding a `pg_advisory_xact_lock` on
//! `<identity>:state:<key>`, the shared `schema_version` row takes its
//! revision bump *late* in the transaction (after all workflow locks, so no
//! lock cycle can form), `write_memory` upserts with the namespace-conflict
//! refusal, patches serialize `for update`, `record_access`/`record_recurrence`
//! bump in SQL so concurrent writers cannot lose an increment, and the
//! `memory:<identity>:<version>:<url-encoded id>` cache key is the same string
//! the Node engine writes.
//!
//! - **Nested transactions join the outer one.** Rust has no
//!   `AsyncLocalStorage`; the active transaction lives in a tokio task-local
//!   holding a *clone* of the connection's `Client`, and `tokio-postgres`
//!   clones share the session, so a nested `write`/`append`/`recordAccess`
//!   issues its statements on the same connection and transaction.
//! - **A commit is earned.** `with_lock`'s work gets the Node promise shape
//!   through [`PostgresStateStore::with_lock_result`]: an `Err` rolls the
//!   transaction back. The infallible trait method has no error channel, so it
//!   rolls back only on a panic, and a panicked transaction's connection is
//!   retired rather than returned to the pool.

mod encoding;
mod entity;
mod listing;
mod locking;
mod memory_stats;
pub use encoding::{decode_uri_component, encode_uri_component};

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::config::SslMode;
use tokio_postgres::row::Row;
use tokio_postgres::{Client, Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use memory_core::js_json::JsonValue;
use memory_core::js_text::js_trim;
use memory_core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};

use crate::cache::AnyCache;
use crate::port::{
    ListPage, ListQuery, MemoryPatch, StateStore, StateStoreKind, StorageLike, StoreError,
    TailRead, resource_key,
};
use crate::schema;

/// The epoch the Node implementation dates an absent patch `updated` to.
const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

/// `max: 10` in the Node client options.
const MAX_CONNECTIONS: usize = 10;

/// `connect_timeout: 10`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// `end({ timeout: 5 })`'s budget.
const POOL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

const POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);

const KEY_TURNS_SWEEP: usize = 512;

const LOCKED_RESERVE: usize = 3;

const BEGIN: &str = "begin";
const COMMIT: &str = "commit";
const ROLLBACK: &str = "rollback";
const UPDATE_REVISION: &str = "update schema_version set revision = revision + 1 where singleton";
const UPDATE_REVISION_AND_PROJECTION: &str = "update schema_version set revision = revision + 1, projection_revision = projection_revision + 1 where singleton";

const READ_BODIES: &str = "select string_agg(body, ''::bytea order by sequence) as body from (
  select 0::bigint as sequence, body from documents where key = $1
  union all select sequence, body from stream_entries where key = $1
) bodies";
const READ_TAIL: &str = "select body, total from (
  select sequence, body,
    sum(octet_length(body)) over (order by sequence desc rows unbounded preceding) as acc,
    sum(octet_length(body)) over () as total
  from (select 0::bigint as sequence, body from documents where key = $1
        union all select sequence, body from stream_entries where key = $1) bodies
) tail where acc - octet_length(body) < $2 order by sequence";
const LIST_KEYS: &str = "select key from documents where starts_with(key, $1)
  union select key from stream_entries where starts_with(key, $1) order by key";
const SELECT_SCHEMA_REVISION: &str =
    "select revision::text as revision from schema_version where singleton";
const SELECT_PROJECTION_REVISION: &str =
    "select projection_revision::text as revision from schema_version where singleton";
const SELECT_MEMORY_COLUMNS: &str = "select id, namespace, frontmatter::text, content from ";
const SELECT_MEMORY_VERSION: &str = "select version::text as version from memories where id = $1";
const SELECT_ROW_FOR_UPDATE: &str =
    "select id, namespace, frontmatter::text, content from memories where id = $1 for update";
const INSERT_MEMORY: &str = "insert into memories(id, namespace, frontmatter, content) values ($1, $2, $3::text::jsonb, $4) on conflict(id) do update set frontmatter = excluded.frontmatter, content = excluded.content, version = gen_random_uuid() where memories.namespace = excluded.namespace returning id";
const UPDATE_MEMORY_FRONTMATTER: &str =
    "update memories set frontmatter = $2::text::jsonb, version = gen_random_uuid() where id = $1";
const MOVE_MEMORY: &str = "update memories set namespace = $2, frontmatter = $3::text::jsonb, content = $4, version = gen_random_uuid() where id = $1";
const DELETE_MEMORY: &str = "delete from memories where id = $1";
const DELETE_DOCUMENT: &str = "delete from documents where key = $1";
const DELETE_STREAM: &str = "delete from stream_entries where key = $1";
const INSERT_DOCUMENT: &str = "insert into documents(key, body) values ($1, $2) on conflict(key) do update set body = excluded.body";
const APPEND_STREAM: &str = "insert into stream_entries(key, body) values ($1, $2)";

/// A database-class failure the way `PersistenceError` reads: the registry
/// wraps store-level errors for postgres kinds, and this is the store's own
/// "the database is gone" answer afterwards (`sql.end()` in Node).
fn closed_error() -> StoreError {
    StoreError::Persistence(Box::new(StoreError::message(
        "PostgreSQL storage is closed",
    )))
}

/// Driver errors surface with the driver's text; the registry turns them into
/// `PersistenceError` for postgres stores, exactly as the Node `access()`
/// boundary does. A raw call sees the driver's own message.
pub(crate) fn store_error(error: tokio_postgres::Error) -> StoreError {
    StoreError::message(error.to_string())
}

/// Splits `sslmode` out of a DSN (URL query or libpq keyword form) so the
/// value can be translated to a `tokio-postgres` mode; answers the DSN
/// without it and the declared value.
#[must_use]
pub fn take_sslmode(dsn: &str) -> (String, Option<String>) {
    if let Some((base, query)) = dsn.split_once('?') {
        let mut kept: Vec<&str> = Vec::new();
        let mut mode = None;
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("sslmode", value)) => mode = Some(value.to_owned()),
                _ if !pair.is_empty() => kept.push(pair),
                _ => {}
            }
        }
        let cleaned = if kept.is_empty() {
            base.to_owned()
        } else {
            format!("{base}?{}", kept.join("&"))
        };
        (cleaned, mode)
    } else {
        let mut kept: Vec<&str> = Vec::new();
        let mut mode = None;
        for token in dsn.split_whitespace() {
            match token.split_once('=') {
                Some(("sslmode", value)) => mode = Some(value.to_owned()),
                _ => kept.push(token),
            }
        }
        (kept.join(" "), mode)
    }
}

/// Translates the declared `sslmode` to a `tokio-postgres` mode and whether the
/// certificate chain is verified:
///
/// - absent / `disable` — no TLS. postgres.js configures `ssl: false` unless
///   the URL asks for TLS, and this keeps that behavior.
/// - `allow` / `prefer` / `require` / `no-verify` — TLS, certificate *not*
///   verified beyond the handshake signatures. That is what libpq and the Node
///   client do (`rejectUnauthorized: false`), and `sslmode` behavior must
///   match the Node engine.
/// - `verify-ca` / `verify-full` — TLS with the chain verified against the
///   platform trust store; verification of the hostname (what `verify-full`
///   adds over `verify-ca` in libpq) is always on, because rustls has one
///   verified mode and it is the stricter of the two.
pub fn ssl_mode_for(declared: Option<&str>) -> Result<(SslMode, bool), StoreError> {
    match declared {
        None | Some("disable") => Ok((SslMode::Disable, false)),
        Some("allow" | "prefer") => Ok((SslMode::Prefer, false)),
        Some("require" | "no-verify") => Ok((SslMode::Require, false)),
        Some("verify-ca" | "verify-full") => Ok((SslMode::Require, true)),
        Some(other) => Err(StoreError::message(format!("unsupported sslmode: {other}"))),
    }
}

/// The `rejectUnauthorized: false` shape: the chain and the hostname are not
/// verified (the handshake signatures still are). The Node client applies this
/// to every sslmode that is not `verify-full`, so a DSN against a server with
/// a self-signed certificate keeps working as it does on the Node engine.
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

/// The rustls client configuration for a DSN that asks for TLS: the ring
/// provider this workspace pins, and — for `verify-ca`/`verify-full` — the
/// platform's trust store.
fn tls_connector(verified: bool) -> Result<MakeRustlsConnect, StoreError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| {
            StoreError::message(format!("could not build the TLS configuration: {error}"))
        })?;
    let config = if verified {
        let loaded = rustls_native_certs::load_native_certs();
        let mut roots = rustls::RootCertStore::empty();
        for certificate in loaded.certs {
            let _ = roots.add(certificate);
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        // The dangerous builder is deliberate and exact: the Node client
        // applies `rejectUnauthorized: false` to every sslmode that is not
        // `verify-full`, so a DSN against a server with a self-signed
        // certificate keeps working as it does on the Node engine. Handshake signatures are
        // still checked (see `UnverifiedCertificates`).
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(UnverifiedCertificates))
            .with_no_client_auth()
    };
    Ok(MakeRustlsConnect::new(config))
}

/// A connection the pool can hand out.
pub(crate) struct PooledConn {
    pool: Arc<Pool>,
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

    /// Marks the connection reusable; call only after a clean COMMIT.
    fn keep(&mut self) {
        self.reusable = true;
    }
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        if let Some(client) = self.client.take()
            && self.reusable
            && !client.is_closed()
        {
            self.pool.idle().push(client);
        }
        // A connection that was not kept is dropped: it is the only handle, so
        // the socket closes and the server rolls any open transaction back.
        drop(self.permit.take());
    }
}

/// A small checked-out-connection pool: at most `MAX_CONNECTIONS` connections,
/// reused while healthy, discarded when closed. A pool over `tokio-postgres` is
/// a semaphore, a vector, and the connection tasks' join handles: every spawned
/// task has an owner and `close` waits for it, as `sql.end({ timeout: 5 })`
/// does.
struct Pool {
    url: String,
    schema: String,
    idle: std::sync::Mutex<Vec<Arc<Client>>>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    permits: Arc<Semaphore>,
    closed: AtomicBool,
}

impl Pool {
    fn new(url: String, schema: String) -> Self {
        Self {
            url,
            schema,
            idle: std::sync::Mutex::new(Vec::new()),
            tasks: std::sync::Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            closed: AtomicBool::new(false),
        }
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, Vec<tokio::task::JoinHandle<()>>> {
        match self.tasks.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// A connection task: owns the socket future, ends when every `Client`
    /// handle is gone. The handle is kept so `close` can wait for it.
    fn spawn_connection<C>(&self, connection: C)
    where
        C: Future<Output = Result<(), tokio_postgres::Error>> + Send + 'static,
    {
        let handle = tokio::spawn(async move {
            let _ = connection.await;
        });
        self.tasks().push(handle);
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Client>>> {
        match self.idle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.permits.close();
        let idle = std::mem::take(&mut *self.idle());
        drop(idle);
        // `sql.end({ timeout: 5 })`: wait for the connection tasks the idle
        // drop and any in-flight operation will finish. A task that outlives
        // the budget is left to the runtime; the sockets are closing anyway.
        let tasks = std::mem::take(&mut *self.tasks());
        let deadline = tokio::time::Instant::now() + POOL_SHUTDOWN_TIMEOUT;
        for task in tasks {
            let _ = tokio::time::timeout_at(deadline, task).await;
        }
    }

    async fn acquire(self: &Arc<Self>) -> Result<PooledConn, StoreError> {
        if self.is_closed() {
            return Err(closed_error());
        }
        let permit =
            tokio::time::timeout(POOL_ACQUIRE_TIMEOUT, self.permits.clone().acquire_owned())
                .await
                .map_err(|_| {
                    StoreError::message(format!(
                        "PostgreSQL pool exhausted: no connection free within {}s",
                        POOL_ACQUIRE_TIMEOUT.as_secs()
                    ))
                })?
                .map_err(|_| closed_error())?;
        if self.is_closed() {
            return Err(closed_error());
        }
        if let Some(client) = self.idle().pop()
            && !client.is_closed()
        {
            return Ok(PooledConn {
                pool: Arc::clone(self),
                client: Some(client),
                reusable: false,
                permit: Some(permit),
            });
        }
        let client = self.connect().await?;
        Ok(PooledConn {
            pool: Arc::clone(self),
            client: Some(Arc::new(client)),
            reusable: false,
            permit: Some(permit),
        })
    }

    fn config(&self) -> Result<(Config, bool), StoreError> {
        let (cleaned, declared) = take_sslmode(&self.url);
        let mut config: Config = cleaned
            .parse()
            .map_err(|error| StoreError::message(format!("invalid PostgreSQL DSN: {error}")))?;
        let (ssl_mode, verified) = ssl_mode_for(declared.as_deref())?;
        config.ssl_mode(ssl_mode);
        config.connect_timeout(CONNECT_TIMEOUT);
        // The Node client sets `search_path` at connection time; this is the
        // same startup parameter. The schema name is validated first.
        config.options(format!("-c search_path={}", self.schema));
        Ok((config, verified))
    }

    async fn connect(&self) -> Result<Client, StoreError> {
        let (config, verified) = self.config()?;
        match config.get_ssl_mode() {
            SslMode::Disable => {
                let (client, connection) = config.connect(NoTls).await.map_err(store_error)?;
                self.spawn_connection(connection);
                Ok(client)
            }
            _ => {
                let connector = tls_connector(verified)?;
                let (client, connection) = config.connect(connector).await.map_err(store_error)?;
                self.spawn_connection(connection);
                Ok(client)
            }
        }
    }
}

/// The transaction state for the current task: a clone of the connection's
/// `Client` (clones share the session, so nested work joins the transaction)
/// and the commit ledger the top level reads when the work returns.
struct ActiveTx {
    client: Arc<Client>,
    dirty: bool,
    projection: bool,
    rollback: bool,
    committed: Vec<Box<dyn FnOnce() + Send>>,
    vector_ops: Vec<crate::postgres_vectors::VectorOp>,
}

tokio::task_local! {
    static ACTIVE_TX: RefCell<Option<ActiveTx>>;
}

/// Runs `f` outside any transaction the current task is in, so its writes
/// commit on their own connection instead of joining the outer one.
pub async fn detached<F: Future>(f: F) -> F::Output {
    ACTIVE_TX.scope(RefCell::new(None), f).await
}

/// One operation's connection: the active transaction's, or one held from the
/// pool for the call's duration.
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
    /// Shared: a deployment (and the Node test) has one cache behind several
    /// store handles.
    cache: Option<Arc<AnyCache>>,
    pub(crate) identity: String,
    key_turns: std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    locked: Arc<Semaphore>,
    list_indexes: AtomicBool,
}

impl Backend {
    pub(crate) fn ensure_list_indexes(self: &Arc<Self>) {
        if self.list_indexes.swap(true, Ordering::AcqRel) {
            return;
        }
        let b = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(error) = b.build_list_indexes().await
                && !b.is_closed()
            {
                eprintln!("memory: list indexes not built: {error}");
            }
        });
    }

    // The legacy advisory-lock prefix coordinates index creation with running
    // releases and is retained across the product rename.
    async fn build_list_indexes(&self) -> Result<(), StoreError> {
        let conn = self.pool.acquire().await?;
        let c = conn.client();
        let key = format!("nevermem:list-indexes:{}", self.schema());
        c.execute("select pg_advisory_lock(hashtextextended($1, 0))", &[&key])
            .await
            .map_err(store_error)?;
        let mut built = Ok(());
        for (name, def) in listing::indexes() {
            let valid: Option<bool> = c
                .query_opt(
                    "select i.indisvalid from pg_index i join pg_class r on r.oid = i.indexrelid \
                     join pg_namespace n on n.oid = r.relnamespace where r.relname = $1 and n.nspname = $2",
                    &[&name, &self.schema()],
                )
                .await
                .map_err(store_error)?
                .map(|row| row.get(0));
            let step = match valid {
                Some(true) => Ok(()),
                Some(false) => match c
                    .batch_execute(&format!("drop index concurrently {name}"))
                    .await
                {
                    Ok(()) => c.batch_execute(&def).await,
                    Err(error) => Err(error),
                },
                None => c.batch_execute(&def).await,
            };
            if let Err(error) = step {
                built = Err(store_error(error));
                break;
            }
        }
        let _ = c
            .execute(
                "select pg_advisory_unlock(hashtextextended($1, 0))",
                &[&key],
            )
            .await;
        built
    }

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
    }

    pub(crate) fn schema(&self) -> &str {
        &self.pool.schema
    }

    fn is_closed(&self) -> bool {
        self.pool.is_closed()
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

    fn id_for(&self, locator: &str) -> Result<String, StoreError> {
        let prefix = format!("postgres:{}:", self.identity);
        let Some(rest) = locator.strip_prefix(&prefix) else {
            return Err(StoreError::message(
                "Memory locator does not belong to this PostgreSQL store",
            ));
        };
        let id = decode_uri_component(rest)?;
        if id.is_empty() || self.locator_for(&id) != locator {
            return Err(StoreError::message("Invalid PostgreSQL memory locator"));
        }
        Ok(id)
    }

    fn active_client_if_any(&self) -> Option<Arc<Client>> {
        ACTIVE_TX
            .try_with(|slot| slot.borrow().as_ref().map(|tx| tx.client.clone()))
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

    pub(crate) fn push_vector_op(&self, op: crate::postgres_vectors::VectorOp) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut() {
                tx.vector_ops.push(op);
            }
        });
    }

    pub(crate) fn vector_ops(&self) -> Vec<crate::postgres_vectors::VectorOp> {
        ACTIVE_TX
            .try_with(|slot| {
                slot.borrow()
                    .as_ref()
                    .map(|tx| tx.vector_ops.clone())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }

    /// Records that this transaction must bump the shared revision row at
    /// commit; only memory and entity-alias changes are projection moves.
    pub(crate) fn mark_dirty(&self, projection: bool) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut() {
                tx.dirty = true;
                tx.projection |= projection;
            }
        });
    }

    pub(crate) fn after_commit(&self, f: impl FnOnce() + Send + 'static) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut() {
                tx.committed.push(Box::new(f));
            }
        });
    }

    fn request_rollback(&self) {
        let _ = ACTIVE_TX.try_with(|slot| {
            if let Some(tx) = slot.borrow_mut().as_mut() {
                tx.rollback = true;
            }
        });
    }

    /// The advisory lock Node's `lock()` takes: transaction-scoped, keyed on
    /// `<identity>:<key>`, and reentrant (a nested acquisition in the same
    /// transaction is fine).
    async fn lock(&self, key: &str) -> Result<(), StoreError> {
        let client = self.active_client()?;
        let lock_key = format!("{}:{}", self.identity, key);
        client
            .query(schema::ADVISORY_XACT_LOCK, &[&lock_key])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    pub(crate) async fn work_client(&self) -> Result<WorkClient, StoreError> {
        self.ensure_open()?;
        if let Some(client) = self.active_client_if_any() {
            return Ok(WorkClient::Active(client));
        }
        let mut conn = self.pool.acquire().await?;
        conn.keep();
        Ok(WorkClient::Pooled(conn))
    }

    /// Runs `work` in one transaction, committing at the end. A nested call
    /// joins the outer transaction and no commit happens here. The shared
    /// revision row is updated *after* the work, so workflow locks are always
    /// taken first (the Node comment on lock cycles).
    async fn run_transaction<T, F, Fut>(&self, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        self.ensure_open()?;
        if self.in_transaction() {
            return Ok(work().await);
        }
        let mut pooled = self.pool.acquire().await?;
        let client = pooled.client_arc();
        client.execute(BEGIN, &[]).await.map_err(store_error)?;
        let slot = RefCell::new(Some(ActiveTx {
            client: client.clone(),
            dirty: false,
            projection: false,
            rollback: false,
            committed: Vec::new(),
            vector_ops: Vec::new(),
        }));
        let (value, (dirty, projection, rollback, committed)) = ACTIVE_TX
            .scope(slot, async {
                let value = work().await;
                let flags = ACTIVE_TX.with(|slot| {
                    slot.borrow_mut()
                        .as_mut()
                        .map_or((false, false, false, Vec::new()), |tx| {
                            (
                                tx.dirty,
                                tx.projection,
                                tx.rollback,
                                std::mem::take(&mut tx.committed),
                            )
                        })
                });
                (value, flags)
            })
            .await;
        if rollback {
            client.execute(ROLLBACK, &[]).await.map_err(store_error)?;
        } else {
            if dirty {
                let statement = if projection {
                    UPDATE_REVISION_AND_PROJECTION
                } else {
                    UPDATE_REVISION
                };
                client.execute(statement, &[]).await.map_err(store_error)?;
            }
            client.execute(COMMIT, &[]).await.map_err(store_error)?;
            for f in committed {
                f();
            }
        }
        // A clean COMMIT *or* ROLLBACK leaves the session reusable; a dropped
        // future (panic) never reaches here, and its connection is retired.
        pooled.keep();
        Ok(value)
    }

    /// [`Backend::run_transaction`] for work that can fail: an `Err` marks the
    /// transaction for rollback, and is returned after it has been rolled
    /// back. This is the Node promise shape (`throw` inside the callback).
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

    async fn read_bodies(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(READ_BODIES, &[&key])
            .await
            .map_err(store_error)?;
        // `string_agg` over no rows is NULL, which is how an absent resource
        // reads as `None`; a row with an empty body is an empty `Some`.
        Ok(rows
            .first()
            .and_then(|row| row.get::<_, Option<Vec<u8>>>(0)))
    }

    async fn read_revision(&self, projection: bool) -> Result<String, StoreError> {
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
    }

    pub(crate) fn file_from_row(&self, row: &Row) -> Result<MemoryFile, StoreError> {
        let id: String = row.get(0);
        let frontmatter_text: String = row.get(2);
        Ok(MemoryFile {
            locator: self.locator_for(&id),
            frontmatter: frontmatter_from_json(&frontmatter_text)?,
            content: row.get(3),
        })
    }

    async fn read_id(&self, id: &str) -> Result<Option<MemoryFile>, StoreError> {
        let rows = self
            .work_client()
            .await?
            .client()
            .query(
                &format!("{SELECT_MEMORY_COLUMNS}memories where id = $1"),
                &[&id],
            )
            .await
            .map_err(store_error)?;
        match rows.first() {
            Some(row) => Ok(Some(self.file_from_row(row)?)),
            None => Ok(None),
        }
    }

    /// `cachedMemory`: the row's uuid is the coherence key, the cache holds the
    /// serialized record, and a cache problem never replaces the read.
    async fn cached_memory(&self, id: &str) -> Result<Option<MemoryFile>, StoreError> {
        let Some(cache) = &self.cache else {
            return self.read_id(id).await;
        };
        if self.in_transaction() {
            return self.read_id(id).await;
        }
        let rows = self
            .work_client()
            .await?
            .client()
            .query(SELECT_MEMORY_VERSION, &[&id])
            .await
            .map_err(store_error)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let version: String = row.get(0);
        let key = format!(
            "memory:{}:{}:{}",
            self.identity,
            version,
            encode_uri_component(id)
        );
        if let Some(value) = cache.get(&key).await
            && let Some(parsed) = parse_cached_file(&value, &self.locator_for(id), id)
        {
            return Ok(Some(parsed));
        }
        let result = self.read_id(id).await?;
        if let Some(file) = &result {
            cache.set(&key, &file_json(file)).await;
        }
        Ok(result)
    }

    async fn write_memory(&self, write: &MemoryWrite) -> Result<PathBuf, StoreError> {
        let id = write
            .frontmatter
            .id()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| StoreError::message("Memory id and namespace are required"))?;
        let namespace = write
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .filter(|namespace| !namespace.is_empty())
            .ok_or_else(|| StoreError::message("Memory id and namespace are required"))?;
        let frontmatter = frontmatter_json(&write.frontmatter).to_json_string();
        let content = js_trim(&write.content);
        self.transaction_result(|| async {
            let client = self.active_client()?;
            self.lock(&format!("memory:{id}")).await?;
            let locked = client
                .query(SELECT_ROW_FOR_UPDATE, &[&id])
                .await
                .map_err(store_error)?;
            let before = locked
                .first()
                .map(|row| self.file_from_row(row))
                .transpose()?;
            let rows = client
                .query(INSERT_MEMORY, &[&id, &namespace, &frontmatter, &content])
                .await
                .map_err(store_error)?;
            if rows.is_empty() {
                return Err(StoreError::message(
                    "Memory id already belongs to another namespace",
                ));
            }
            let after = self.read_id(id).await?;
            self.stats_delta(before.as_ref(), after.as_ref()).await?;
            self.mark_dirty(true);
            Ok(())
        })
        .await?;
        Ok(PathBuf::from(self.locator_for(id)))
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: &MemoryPatch,
        clear: &[&str],
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let rows = client
                .query(SELECT_ROW_FOR_UPDATE, &[&id])
                .await
                .map_err(store_error)?;
            let Some(row) = rows.first() else {
                return Ok(None);
            };
            let before = self.file_from_row(row)?;
            let namespace: String = row.get(1);
            if let Some(patched) = patch.get("namespace")
                && patched.as_str() != Some(namespace.as_str())
            {
                return Err(StoreError::message("Cannot change a memory namespace"));
            }
            let mut merged = frontmatter_from_json(&row.get::<_, String>(2))?;
            let content: String = row.get(3);
            for (key, value) in patch.entries() {
                merged.set(key, value.clone());
            }
            merged.set("id", id.to_owned());
            merged.set("namespace", namespace);
            let updated = patch
                .get("updated")
                .cloned()
                .unwrap_or_else(|| JsonValue::from(EPOCH_ISO));
            merged.set("updated", updated);
            for field in clear {
                if *field == "id" || *field == "namespace" {
                    return Err(StoreError::message("Cannot clear memory identity"));
                }
                merged.remove(field);
            }
            let frontmatter = frontmatter_json(&merged).to_json_string();
            client
                .execute(UPDATE_MEMORY_FRONTMATTER, &[&id, &frontmatter])
                .await
                .map_err(store_error)?;
            let after = MemoryFile {
                locator: self.locator_for(id),
                frontmatter: merged,
                content,
            };
            self.stats_delta(Some(&before), Some(&after)).await?;
            self.mark_dirty(true);
            Ok(Some(after))
        })
        .await
    }

    async fn move_memory(
        &self,
        src: &MemoryFile,
        write: &MemoryWrite,
    ) -> Result<MemoryFile, StoreError> {
        let id = self.id_for(&src.locator)?;
        let namespace = write
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .filter(|namespace| !namespace.is_empty());
        let Some(namespace) = namespace else {
            return Err(StoreError::message("Invalid memory move identity"));
        };
        if src.frontmatter.id() != Some(id.as_str()) || write.frontmatter.id() != Some(id.as_str())
        {
            return Err(StoreError::message("Invalid memory move identity"));
        }
        let src_namespace = src.frontmatter.get("namespace").and_then(JsonValue::as_str);
        self.transaction_result(|| async {
            let client = self.active_client()?;
            let rows = client
                .query(SELECT_ROW_FOR_UPDATE, &[&id])
                .await
                .map_err(store_error)?;
            let Some(row) = rows.first() else {
                return Err(StoreError::message("Memory no longer exists"));
            };
            let current_namespace: String = row.get(1);
            if current_namespace == namespace {
                return self.file_from_row(row);
            }
            let current = self.file_from_row(row)?;
            if Some(current_namespace.as_str()) != src_namespace
                || current.content != src.content
                || current.frontmatter != src.frontmatter
            {
                return Err(StoreError::message(
                    "Memory changed before promotion; retry the request",
                ));
            }
            let content = js_trim(&write.content);
            let frontmatter = frontmatter_json(&write.frontmatter).to_json_string();
            client
                .execute(MOVE_MEMORY, &[&id, &namespace, &frontmatter, &content])
                .await
                .map_err(store_error)?;
            let after = MemoryFile {
                locator: self.locator_for(&id),
                frontmatter: write.frontmatter.clone(),
                content: content.to_owned(),
            };
            self.lock_stats_namespaces(&current_namespace, namespace)
                .await?;
            self.stats_delta(Some(&current), None).await?;
            self.stats_delta(None, Some(&after)).await?;
            self.mark_dirty(true);
            Ok(after)
        })
        .await
    }

    async fn mutate_state<F, Fut>(&self, key: &str, work: F) -> Result<(), StoreError>
    where
        F: FnOnce(Arc<Client>) -> Fut + Send,
        Fut: Future<Output = Result<(), StoreError>> + Send,
    {
        resource_key(key)?;
        let lock_key = format!("state:{key}");
        let projection = key.ends_with("/aliases.jsonl");
        self.locked_transaction(&lock_key, || async {
            let client = self.active_client()?;
            work(client).await?;
            self.mark_dirty(projection);
            Ok(())
        })
        .await
    }

    async fn close(&self) -> Result<(), StoreError> {
        self.pool.close().await;
        Ok(())
    }
}

/// The record as the cache carries it: the same three fields the Node
/// `JSON.stringify` writes, so either engine can read the other's entries.
fn file_json(file: &MemoryFile) -> String {
    JsonValue::Object(vec![
        ("locator".to_owned(), JsonValue::from(file.locator.clone())),
        (
            "frontmatter".to_owned(),
            frontmatter_json(&file.frontmatter),
        ),
        ("content".to_owned(), JsonValue::from(file.content.clone())),
    ])
    .to_json_string()
}

/// Validates a cached entry exactly as `cachedMemory` does: same locator, the
/// frontmatter's own id, and a string content.
fn parse_cached_file(value: &str, locator: &str, id: &str) -> Option<MemoryFile> {
    let parsed = JsonValue::from_json_str(value).ok()?;
    if parsed.get("locator").and_then(JsonValue::as_str) != Some(locator) {
        return None;
    }
    let frontmatter = parsed.get("frontmatter")?;
    if frontmatter.get("id").and_then(JsonValue::as_str) != Some(id) {
        return None;
    }
    let content = parsed.get("content").and_then(JsonValue::as_str)?;
    let JsonValue::Object(entries) = frontmatter.clone() else {
        return None;
    };
    Some(MemoryFile {
        locator: locator.to_owned(),
        frontmatter: MemoryFrontmatter::from_entries(entries),
        content: content.to_owned(),
    })
}

fn frontmatter_json(frontmatter: &MemoryFrontmatter) -> JsonValue {
    JsonValue::Object(
        frontmatter
            .entries()
            .map(|(key, value)| (key.to_owned(), value.clone()))
            .collect(),
    )
}

fn frontmatter_from_json(text: &str) -> Result<MemoryFrontmatter, StoreError> {
    let value =
        JsonValue::from_json_str(text).map_err(|error| StoreError::message(error.to_string()))?;
    match value {
        JsonValue::Object(entries) => Ok(MemoryFrontmatter::from_entries(entries)),
        _ => Err(StoreError::message(
            "PostgreSQL storage row frontmatter is not an object",
        )),
    }
}

/// Options for [`open_postgres_storage`]: the DSN, the schema (the stored
/// default when absent) and an optional cache handle the caller owns.
#[derive(Default)]
pub struct PostgresOptions {
    pub url: String,
    pub schema: Option<String>,
    pub cache: Option<Arc<AnyCache>>,
}

/// An open PostgreSQL installation: the memory storage, the state store, and
/// the close that ends both.
pub struct PostgresStore {
    storage: PostgresStorage,
    state: PostgresStateStore,
}

impl PostgresStore {
    #[must_use]
    pub fn storage(&self) -> PostgresStorage {
        self.storage.clone()
    }

    #[must_use]
    pub fn state(&self) -> PostgresStateStore {
        self.state.clone()
    }

    pub(crate) fn backend(&self) -> Arc<Backend> {
        Arc::clone(&self.storage.backend)
    }

    /// The installation identity a locator embeds.
    #[must_use]
    pub fn identity(&self) -> &str {
        &self.storage.backend.identity
    }

    /// `sql.end({ timeout: 5 })`: the pool stops handing out connections and
    /// later operations fail as database-class errors. Idempotent.
    pub async fn close(&self) -> Result<(), StoreError> {
        self.storage.backend.close().await
    }
}

/// Opens (or migrates) an installation. Mirrors `openPostgresStorage`: the
/// schema name is validated first, the ladder runs in one transaction under
/// the migration advisory lock, and a newer stored version refuses startup
/// with the same message shape.
pub async fn open_postgres_storage(options: PostgresOptions) -> Result<PostgresStore, StoreError> {
    let PostgresOptions { url, schema, cache } = options;
    let schema = schema.unwrap_or_else(|| schema::DEFAULT_SCHEMA.to_owned());
    schema::validate_schema_name(&schema)?;
    let pool = Arc::new(Pool::new(url, schema.clone()));
    // The migration runs on the first pooled connection inside its own
    // transaction; the same connection becomes the pool's first reusable one.
    let mut migration = pool.acquire().await?;
    migration
        .client()
        .execute(BEGIN, &[])
        .await
        .map_err(store_error)?;
    let identity = match schema::migrate(migration.client(), &schema).await {
        Ok(identity) => identity,
        Err(error) => {
            let _ = migration.client().execute(ROLLBACK, &[]).await;
            return Err(error);
        }
    };
    migration
        .client()
        .execute(COMMIT, &[])
        .await
        .map_err(store_error)?;
    migration.keep();
    drop(migration);
    let backend = Arc::new(Backend {
        pool,
        cache,
        identity,
        key_turns: std::sync::Mutex::new(HashMap::new()),
        locked: Arc::new(Semaphore::new(MAX_CONNECTIONS - LOCKED_RESERVE)),
        list_indexes: AtomicBool::new(false),
    });
    Ok(PostgresStore {
        storage: PostgresStorage {
            backend: Arc::clone(&backend),
        },
        state: PostgresStateStore { backend },
    })
}

/// The `StorageLike` half. Cheap to clone; every clone shares the pool, the
/// identity and the cache.
#[derive(Clone)]
pub struct PostgresStorage {
    backend: Arc<Backend>,
}

impl StorageLike for PostgresStorage {
    async fn ensure_directories(&self) -> Result<(), StoreError> {
        self.backend
            .work_client()
            .await?
            .client()
            .query("select 1", &[])
            .await
            .map_err(store_error)?;
        Ok(())
    }

    async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
        self.backend.write_memory(&write).await
    }

    async fn get_memory_by_id(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let memory = self.backend.cached_memory(id).await?;
        Ok(match namespace {
            None => memory,
            Some(namespace) => memory.filter(|file| {
                file.frontmatter
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    == Some(namespace)
            }),
        })
    }

    async fn get_memory_for_update(
        &self,
        id: &str,
        namespace: Option<&str>,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.read_locked(id, namespace).await
    }

    async fn read_memory_by_locator(
        &self,
        locator: &Path,
    ) -> Result<Option<MemoryFile>, StoreError> {
        let locator = locator.to_string_lossy();
        let id = self.backend.id_for(&locator)?;
        self.backend.read_id(&id).await
    }

    async fn read_all_memories(
        &self,
        namespace: Option<&str>,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.backend.ensure_list_indexes();
        let statement = match namespace {
            None => format!("{SELECT_MEMORY_COLUMNS}memories order by id collate \"C\""),
            Some(_) => format!(
                "{SELECT_MEMORY_COLUMNS}memories where namespace = $1 order by id collate \"C\""
            ),
        };
        let rows = match namespace {
            None => {
                self.backend
                    .work_client()
                    .await?
                    .client()
                    .query(&statement, &[])
                    .await
            }
            Some(namespace) => {
                self.backend
                    .work_client()
                    .await?
                    .client()
                    .query(&statement, &[&namespace])
                    .await
            }
        }
        .map_err(store_error)?;
        rows.iter()
            .map(|row| self.backend.file_from_row(row))
            .collect()
    }

    async fn archive_candidates(
        &self,
        namespace: &str,
        older_than: &str,
        now: &str,
        protected: &[String],
        limit: usize,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self.backend.work_client().await?.client().query(
            "select id,namespace,frontmatter::text,content from memories where namespace=$1
                and coalesce(frontmatter->>'lastAccessed',frontmatter->>'created','') < $2
                and coalesce(frontmatter->>'status','active')='active'
                and not(coalesce(frontmatter->>'category','')=any($3))
                and coalesce(frontmatter->'importance'->>'level','') not in ('high','critical')
                and coalesce(frontmatter->>'derivedFrom','[]') in ('[]','', 'null')
                and coalesce(frontmatter->>'valid_at',frontmatter->>'created','') <= $4
                and (nullif(frontmatter->>'invalid_at','') is null or frontmatter->>'invalid_at' > $4)
                order by coalesce(frontmatter->>'lastAccessed',frontmatter->>'created',''),id limit $5",
            &[&namespace,&older_than,&protected,&now,&limit]).await.map_err(store_error)?;
        rows.iter().map(|r| self.backend.file_from_row(r)).collect()
    }

    async fn memories_for_entity(
        &self,
        namespace: &str,
        names: &[String],
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.read_entity(namespace, names).await
    }

    async fn memory_versions(
        &self,
        namespaces: &[String],
    ) -> Result<Option<Vec<(String, String)>>, StoreError> {
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                "select id, version::text from memories where namespace = any($1)",
                &[&namespaces],
            )
            .await
            .map_err(store_error)?;
        Ok(Some(rows.iter().map(|r| (r.get(0), r.get(1))).collect()))
    }

    async fn memories_by_ids(&self, ids: &[String]) -> Result<Vec<MemoryFile>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(
                &format!("{SELECT_MEMORY_COLUMNS}memories where id = any($1)"),
                &[&ids],
            )
            .await
            .map_err(store_error)?;
        rows.iter().map(|r| self.backend.file_from_row(r)).collect()
    }

    async fn list_page(&self, query: ListQuery<'_>) -> Result<Option<ListPage>, StoreError> {
        self.list_current(query).await
    }

    async fn current_entity_counts(
        &self,
        namespace: &str,
        now_ms: f64,
    ) -> Result<Option<Vec<(String, usize)>>, StoreError> {
        self.entity_counts(namespace, now_ms).await
    }

    async fn supersession_candidates(
        &self,
        namespace: &str,
        names: &[String],
        attributes: &JsonValue,
    ) -> Result<Vec<MemoryFile>, StoreError> {
        self.read_supersession_bucket(namespace, names, attributes)
            .await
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
        self.backend
            .bump_counter(memory_stats::RECORD_RECURRENCE_SQL, id, at_iso, false)
            .await
    }

    async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
        let locator = locator.to_string_lossy();
        let id = self.backend.id_for(&locator)?;
        self.backend
            .transaction_result(|| async {
                let client = self.backend.active_client()?;
                let locked = client
                    .query(SELECT_ROW_FOR_UPDATE, &[&id])
                    .await
                    .map_err(store_error)?;
                let before = locked
                    .first()
                    .map(|row| self.backend.file_from_row(row))
                    .transpose()?;
                let deleted = client
                    .execute(DELETE_MEMORY, &[&id])
                    .await
                    .map_err(store_error)?;
                if deleted > 0 {
                    self.backend.stats_delta(before.as_ref(), None).await?;
                    self.backend.mark_dirty(true);
                }
                Ok(())
            })
            .await
    }

    async fn invalidate_memory(&self, _id: &str) -> Result<(), StoreError> {
        Ok(())
    }

    fn invalidate_cache(&self) {}

    async fn move_memory(
        &self,
        src: &MemoryFile,
        write: MemoryWrite,
    ) -> Result<Option<MemoryFile>, StoreError> {
        self.backend.move_memory(src, &write).await.map(Some)
    }

    async fn current_memory_ids(
        &self,
        namespace: &str,
        ids: &[String],
        now_ms: f64,
    ) -> Result<Vec<String>, StoreError> {
        self.current_stats_memory_ids(namespace, ids, now_ms).await
    }

    async fn read_stats(
        &self,
        namespace: &str,
    ) -> Result<Option<memory_core::stats::MemoryStats>, StoreError> {
        self.read_memory_stats(namespace).await
    }

    async fn write_stats(
        &self,
        namespace: &str,
        stats: &memory_core::stats::MemoryStats,
    ) -> Result<(), StoreError> {
        self.write_memory_stats(namespace, stats).await
    }

    async fn rebuild_stats(
        &self,
        namespace: &str,
        now: f64,
    ) -> Result<memory_core::stats::MemoryStats, StoreError> {
        self.rebuild_memory_stats(namespace, now).await
    }

    async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
        self.backend.read_revision(true).await.map(Some)
    }
}

/// The `StateStore` half. `read_tail` scans the stream backwards so a journal
/// reader fetches only the rows its window needs; Node reads whole.
#[derive(Clone)]
pub struct PostgresStateStore {
    backend: Arc<Backend>,
}

impl PostgresStateStore {
    pub(crate) fn backend(&self) -> Arc<Backend> {
        Arc::clone(&self.backend)
    }

    /// The installation identity a revision is prefixed with.
    #[must_use]
    pub fn identity(&self) -> &str {
        &self.backend.identity
    }

    /// `withLock`, fallible: an `Err` from the work rolls the transaction
    /// back and surfaces, which is the Node promise rejection. The trait
    /// method keeps its infallible shape and cannot express this.
    pub async fn with_lock_result<T, F, Fut>(&self, key: &str, work: F) -> Result<T, StoreError>
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, StoreError>> + Send,
    {
        resource_key(key)?;
        let lock_key = format!("state:{key}");
        self.backend.locked_transaction(&lock_key, work).await
    }
}

impl StateStore for PostgresStateStore {
    fn kind(&self) -> StateStoreKind {
        StateStoreKind::Postgres
    }

    async fn read(&self, key: &str) -> Result<Option<String>, StoreError> {
        resource_key(key)?;
        let body = self.backend.read_bodies(key).await?;
        Ok(body.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn write(&self, key: &str, body: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                let body = body.as_bytes().to_vec();
                client
                    .execute(DELETE_STREAM, &[&key])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(INSERT_DOCUMENT, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn append(&self, key: &str, body: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                let body = body.as_bytes().to_vec();
                client
                    .execute(APPEND_STREAM, &[&key, &body])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn remove(&self, key: &str) -> Result<(), StoreError> {
        self.backend
            .mutate_state(key, |client| async move {
                client
                    .execute(DELETE_DOCUMENT, &[&key])
                    .await
                    .map_err(store_error)?;
                client
                    .execute(DELETE_STREAM, &[&key])
                    .await
                    .map_err(store_error)?;
                Ok(())
            })
            .await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        if !prefix.is_empty() {
            let trimmed = prefix.strip_suffix('/').unwrap_or(prefix);
            resource_key(trimmed)?;
        }
        let rows = self
            .backend
            .work_client()
            .await?
            .client()
            .query(LIST_KEYS, &[&prefix])
            .await
            .map_err(store_error)?;
        Ok(rows.iter().map(|row| row.get::<_, String>(0)).collect())
    }

    fn has_read_tail(&self) -> bool {
        true
    }

    async fn read_tail(&self, key: &str, bytes: usize) -> Result<Option<TailRead>, StoreError> {
        if resource_key(key).is_err() {
            return Ok(None);
        }
        let want = bytes.max(1);
        let n = i64::try_from(want).unwrap_or(i64::MAX);
        let client = self.backend.work_client().await?;
        let rows = client
            .client()
            .query(READ_TAIL, &[&key, &n])
            .await
            .map_err(store_error)?;
        let Some(last) = rows.last() else {
            return Ok(None);
        };
        let total: i64 = last.get(1);
        let buf: Vec<u8> = rows
            .iter()
            .flat_map(|row| row.get::<_, Vec<u8>>(0))
            .collect();
        Ok(Some(crate::port::tail_of(&buf, want, total)))
    }

    async fn revision(&self) -> Result<String, StoreError> {
        self.backend.read_revision(false).await
    }

    async fn projection_revision(&self) -> Result<Option<String>, StoreError> {
        Ok(Some(self.backend.read_revision(true).await?))
    }

    async fn with_lock<T, F, Fut>(&self, key: &str, work: F) -> T
    where
        T: Send,
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = T> + Send,
    {
        let lock_key = match resource_key(key) {
            Ok(()) => format!("state:{key}"),
            Err(error) => panic!("PostgreSQL with_lock refused the key: {error}"),
        };
        let result = self
            .backend
            .locked_transaction(&lock_key, || async { Ok(work().await) })
            .await;
        match result {
            Ok(value) => value,
            // No error channel in the trait's shape: running the work without
            // the lock would break the invariant the lock exists for, so an
            // infrastructure failure is a panic (and a panicking work future
            // rolls the transaction back on its way out).
            Err(error) => panic!("PostgreSQL with_lock failed before the work ran: {error}"),
        }
    }

    async fn close(&self) -> Result<(), StoreError> {
        self.backend.close().await
    }
}
#[cfg(test)]
#[path = "postgres_tests.rs"]
mod tests;
