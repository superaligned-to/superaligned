use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bfm_core::access::{AccessContext, Capabilities};
use bfm_core::compat::{Env, env_value, process_env};
use bfm_core::js_json::JsonValue;
use bfm_service::admin::eff::Eff;
use bfm_service::config::{CacheDriver, Config, StorageDriver};
use bfm_service::embeddings::{EmbeddingConfig, Embeddings, create_embeddings};
use bfm_service::llm::select::keyless_public_endpoint;
use bfm_service::sanitize::{NeverStoreRule, parse_never_store};
use bfm_service::service::{Clock, IDLE_FLUSH_INTERVAL, MemoryService, ServiceDeps};
use bfm_service::settings::{StoreEntries, open_settings};
use bfm_service::token_usage::open_token_usage;
use bfm_service::vector_store::import_pg_sidecars;
use bfm_store::cache::{AnyCache, MemoryCache, MemoryCacheOptions, NoopCache};
use bfm_store::locator::assert_namespace_dirs_stable;
use bfm_store::port::StorageLike;
use bfm_store::postgres::{PostgresOptions, open_postgres_storage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, bind_state_store};
use bfm_store::sqlite::{open_sqlite, sqlite_file};
use bfm_store::vectors::AnyVectorStore;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::backend::ServiceBackend;
use crate::boot_llm::{build_client, models_cell, sync_models};
use crate::boot_observe;
use crate::local::LocalGate;
use crate::pipeline::{Server, ServerCfg};
use crate::seam::{Backend, Gate};
use crate::serve::{listen, serve};
use crate::transport::{GuardPolicy, guard_policy_for};
use bfm_core::log;

const WORKER_STACK: usize = 64 * 1024 * 1024;

const RECORD_DRAIN: Duration = Duration::from_secs(4);

/// Logs one boot step's duration and starts the next step's clock.
fn phase(name: &str, at: &mut std::time::Instant) {
    let ms = at.elapsed().as_secs_f64() * 1000.0;
    log::info(
        "server",
        "startup phase",
        &[
            ("phase", JsonValue::String(name.to_owned())),
            ("ms", JsonValue::Number((ms * 10.0).round() / 10.0)),
        ],
    );
    *at = std::time::Instant::now();
}

#[derive(Clone, Default)]
pub struct BootOpts {
    pub container: bool,
    pub env: Option<Env>,
    pub port: Option<u16>,
    pub clock: Option<Clock>,
    pub quiet: bool,
    /// The ACLP callback port; unset follows `aclp_listen_port`, then the HTTP port plus one.
    pub aclp_port: Option<u16>,
    pub ui_dir: Option<PathBuf>,
}

#[derive(Debug)]
pub struct BootError(pub String);

impl std::fmt::Display for BootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BootError {}

fn fail<E: std::fmt::Display>(e: E) -> BootError {
    BootError(e.to_string())
}

pub struct Booted {
    pub addr: SocketAddr,
    pub aclp_addr: SocketAddr,
    pub metrics_addr: Option<SocketAddr>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    closer: Option<Box<dyn FnOnce() -> JoinHandle<()> + Send>>,
}

impl Booted {
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub async fn stop(mut self) {
        let _ = self.stop.send(true);
        for t in self.tasks.drain(..) {
            let _ = t.await;
        }
        if let Some(close) = self.closer.take() {
            let _ = close().await;
        }
    }

    pub async fn wait_for_signal(self) {
        wait_signal().await;
        self.stop().await;
    }
}

async fn wait_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {},
        _ = int.recv() => {},
    }
}

pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK)
        .build()
}
/// What an edition adds to the shared boot: its exposure rule, its settings
/// overlay, where namespaces come from, and the gate and backend it serves.
pub trait Edition: Send + Sync + 'static {
    type Gate: Gate;

    /// Refuses to start a listener this edition must not expose.
    ///
    /// # Errors
    ///
    /// The message explains why boot stopped.
    fn admit_exposure(&self, cfg: &Config, container: bool, env: &Env) -> Result<(), BootError> {
        admit_unauthenticated(cfg, container, env)
    }

    fn resolve_settings(&self, cfg: &Config, store: &StoreEntries) -> StoreEntries {
        bfm_service::settings::resolve(cfg, store)
    }

    /// The namespaces requests may read, checked for stable directories at boot.
    fn namespaces(&self, entries: &StoreEntries) -> Vec<String> {
        configured_namespaces(&Eff(entries))
    }

    /// The namespaces the queue retention sweeps cover.
    fn swept_namespaces(&self, entries: &StoreEntries) -> Vec<String> {
        self.namespaces(entries)
    }

    fn guard_policy(&self, cfg: &Config) -> GuardPolicy {
        guard_policy_for(cfg)
    }

    /// Wraps the assembled engine backend in this edition's gate and backend.
    ///
    /// # Errors
    ///
    /// Fails when the edition's own wiring cannot be built.
    fn serve<S: StorageLike + 'static>(
        &self,
        engine: Engine<S>,
    ) -> Result<Serving<Self::Gate>, BootError>;
}

fn configured_namespaces(e: &Eff<'_>) -> Vec<String> {
    let mut namespaces: Vec<String> = e
        .list("namespaces")
        .iter()
        .filter_map(|namespace| namespace.get("name").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect();
    if let Some(default) = e.str("default_namespace")
        && !namespaces.iter().any(|namespace| namespace == default)
    {
        namespaces.push(default.to_owned());
    }
    namespaces.sort_unstable();
    namespaces.dedup();
    namespaces
}

/// The gate and backend an edition serves requests through.
pub type Serving<G> = (G, Arc<dyn Backend<<G as Gate>::Principal>>);

/// The engine boot assembled, handed to the edition before serving.
pub struct Engine<S: StorageLike + 'static> {
    pub backend: ServiceBackend<S>,
    pub read_namespaces: Vec<String>,
    /// The stored settings as boot read them, after storage was bound.
    pub entries: StoreEntries,
    pub port: u16,
}

/// The OSS edition: a loopback service where every caller is the local operator.
pub struct Local;

impl Edition for Local {
    type Gate = LocalGate;

    fn serve<S: StorageLike + 'static>(
        &self,
        engine: Engine<S>,
    ) -> Result<Serving<LocalGate>, BootError> {
        let write_namespace = engine.backend.cfg.default_namespace.clone();
        let gate = LocalGate::new(engine.read_namespaces, write_namespace);
        Ok((gate, Arc::new(engine.backend)))
    }
}

/// Refuses an exposed bind unless the operator acknowledged serving it with
/// no authentication.
///
/// # Errors
///
/// The refusal names the bind and how to acknowledge it.
pub fn admit_unauthenticated(cfg: &Config, container: bool, env: &Env) -> Result<(), BootError> {
    let acknowledged = acknowledged_in_env(env);
    if let Some(message) =
        crate::transport::exposure_refusal(&cfg.listen_address, container, acknowledged)
    {
        return Err(BootError(message));
    }
    if crate::transport::is_exposed(&cfg.listen_address, container) && acknowledged {
        log::warn(
            "server",
            "serving without authentication on an exposed local server as acknowledged",
            &[],
        );
    }
    Ok(())
}

fn acknowledged_in_env(env: &Env) -> bool {
    let raw = env_value(env, "BFM_AUTH_EXPOSURE_ACKNOWLEDGED");
    matches!(
        raw.as_deref()
            .map(|value| value.trim().to_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}
/// Boots the OSS service.
///
/// # Errors
///
/// Fails when exposure, storage, settings or the listener cannot be set up.
pub async fn boot(cfg: Config, opts: BootOpts) -> Result<Booted, BootError> {
    boot_with(cfg, opts, Local).await
}

/// Boots the shared engine and serves it through `edition`.
///
/// # Errors
///
/// Fails when exposure, storage, settings, the edition's wiring or the
/// listener cannot be set up.
pub async fn boot_with<E: Edition>(
    cfg: Config,
    mut opts: BootOpts,
    edition: E,
) -> Result<Booted, BootError> {
    log::reset_problems();
    log::set_level(log::Level::parse(cfg.log_level.as_str()).unwrap_or(log::Level::Info));
    let env = opts.env.clone().unwrap_or_else(process_env);
    edition.admit_exposure(&cfg, opts.container, &env)?;
    bfm_service::backup::open_sink(&cfg).map_err(BootError)?;
    opts.env = Some(env);
    let edition = Arc::new(edition);
    bfm_service::tls::install_crypto_provider();
    let dir = PathBuf::from(&cfg.data_dir);
    let mut at = std::time::Instant::now();
    match cfg.storage_driver {
        StorageDriver::PostgresEmbedded => Err(BootError(
            "postgres-embedded storage must be resolved to its socket DSN before boot".into(),
        )),
        StorageDriver::Postgres => {
            let url = cfg
                .database_url
                .clone()
                .ok_or_else(|| BootError("database_url is required for postgres storage".into()))?;
            let cache: AnyCache = match cfg.cache_driver {
                CacheDriver::Memory => {
                    AnyCache::Memory(MemoryCache::new(MemoryCacheOptions::default()))
                }
                CacheDriver::None => AnyCache::Noop(NoopCache),
            };
            let cache = Arc::new(cache);
            let store = open_postgres_storage(PostgresOptions {
                url,
                schema: None,
                cache: Some(Arc::clone(&cache)),
                pool_max: Some(cfg.pg_pool_max as usize),
            })
            .await
            .map_err(fail)?;
            phase("store open", &mut at);
            let vectors = ensure_vector_schema(&store).await.map_err(fail)?;
            phase("vector schema", &mut at);
            import_pg_sidecars(&store.state(), &vectors)
                .await
                .map_err(fail)?;
            phase("sidecar import", &mut at);
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Postgres(store.state()),
                Some(AnyVectorStore::Postgres(vectors)),
            );
            let storage = Arc::new(store.storage());
            let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> = Box::new(move || {
                tokio::spawn(async move {
                    drop(binding);
                    let _ = store.close().await;
                    cache.close().await;
                })
            });
            assemble(cfg, opts, storage, closer, Arc::clone(&edition)).await
        }
        StorageDriver::Sqlite => {
            let file = sqlite_file(cfg.database_url.as_deref(), &dir).map_err(fail)?;
            let store = open_sqlite(&file).map_err(fail)?;
            phase("store open", &mut at);
            let binding = store.bind(&dir);
            let storage = Arc::new(store.storage());
            let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> =
                Box::new(move || tokio::spawn(async move { drop(binding) }));
            assemble(cfg, opts, storage, closer, Arc::clone(&edition)).await
        }
    }
}

fn never_store_of(cfg: &Config) -> Result<Vec<NeverStoreRule>, BootError> {
    let Some(path) = &cfg.never_store_patterns_path else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(path).map_err(fail)?;
    parse_never_store(&text).map_err(fail)
}

fn embeddings_of(cfg: &Config) -> Result<Option<Arc<dyn Embeddings>>, BootError> {
    create_embeddings(EmbeddingConfig {
        driver: cfg.embedding_driver.as_str().to_owned(),
        base_url: cfg.embedding_base_url.clone(),
        api_key: cfg.embedding_api_key.clone(),
        model: cfg.embedding_model.clone(),
        dimensions: cfg.embedding_dimensions,
        timeout_ms: u64::from(cfg.embedding_timeout_ms),
        max_retries: cfg.embedding_max_retries,
        client: None,
        data_dir: Some(PathBuf::from(&cfg.data_dir)),
    })
    .map_err(fail)
}

async fn assemble<S: StorageLike + 'static, E: Edition>(
    cfg: Config,
    opts: BootOpts,
    storage: Arc<S>,
    closer: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
    edition: Arc<E>,
) -> Result<Booted, BootError> {
    let env = opts.env.clone().unwrap_or_else(process_env);
    let mut at = std::time::Instant::now();
    let store = open_settings(&cfg).await.map_err(fail)?;
    phase("settings", &mut at);
    let entries = store.read().clone();
    let read_namespaces = edition.namespaces(&entries);
    assert_namespace_dirs_stable(&read_namespaces).map_err(fail)?;
    if let Some(note) = keyless_public_endpoint(&cfg) {
        log::warn("server", &note, &[]);
    }
    let cell = models_cell(&cfg);
    sync_models(&cell, &entries);
    let client = build_client(&cfg, &cell);
    let embeddings = embeddings_of(&cfg)?;
    let never_store = never_store_of(&cfg)?;
    let clock = opts.clock.clone().unwrap_or_else(Clock::system);
    bfm_service::costs::set_clock(opts.clock.as_ref().map(|c| Arc::clone(&c.now)));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage), Arc::clone(&client));
    deps.embeddings = embeddings.clone();
    deps.never_store = never_store;
    deps.settings = Some(store);
    deps.clock = clock.clone();
    let svc = Arc::new(MemoryService::open(deps).await.map_err(fail)?);
    svc.begin_warm();
    phase("service", &mut at);

    let usage = open_token_usage(&dir_of(&cfg)).await.map_err(fail)?;

    let port = opts
        .port
        .unwrap_or(u16::try_from(cfg.listen_port).map_err(fail)?);
    let listener = listen(&cfg.listen_address, port).await.map_err(fail)?;
    let addr = listener.local_addr().map_err(fail)?;
    let aclp_port = match opts.aclp_port {
        Some(p) => p,
        None if cfg.aclp_listen_port.is_some() => cfg
            .aclp_port()
            .ok_or_else(|| fail("aclp_listen_port is out of range"))?,
        None if port == 0 => 0,
        None => port
            .checked_add(1)
            .ok_or_else(|| fail("set aclp_listen_port: listen_port has no next port"))?,
    };
    let aclp_listener = listen("127.0.0.1", aclp_port).await.map_err(|e| {
        fail(format!(
            "ACLP endpoint 127.0.0.1:{aclp_port} (aclp_listen_port): {e}"
        ))
    })?;
    let aclp_addr = aclp_listener.local_addr().map_err(fail)?;
    let metrics_listener = match env_value(&env, "BFM_METRICS_LISTEN") {
        Some(a) => Some(
            tokio::net::TcpListener::bind(a.as_str())
                .await
                .map_err(|e| fail(format!("BFM_METRICS_LISTEN {a}: {e}")))?,
        ),
        None => None,
    };
    let metrics_addr = metrics_listener
        .as_ref()
        .map(tokio::net::TcpListener::local_addr)
        .transpose()
        .map_err(fail)?;
    phase("listen", &mut at);
    let backend = ServiceBackend {
        svc: Arc::clone(&svc),
        cfg: cfg.clone(),
        client,
        embeddings,
        clock,
        env,
        usage: Arc::new(Mutex::new(usage)),
        models: cell.clone(),
    };
    let aclp_backend: Arc<dyn Backend> = Arc::new(backend.clone());
    let aclp_namespaces = read_namespaces.clone();
    let warm_namespaces = read_namespaces.clone();
    let stats_namespaces = (!opts.quiet).then(|| read_namespaces.clone());
    let (gate, backend) = edition.serve(Engine {
        backend,
        read_namespaces,
        entries,
        port: addr.port(),
    })?;
    let http = Arc::new(Server::new(
        gate,
        backend,
        ServerCfg {
            policy: edition.guard_policy(&cfg),
            ui_origins: cfg.ui_origins.clone(),
            ingest: crate::IngestLimits::of(&cfg),
            ui_dir: opts.ui_dir.clone(),
        },
    ));
    let (stop, rx) = watch::channel(false);
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();
    {
        let mut rx = rx.clone();
        tasks.push(tokio::spawn(serve(
            listener,
            http,
            async move {
                stopped(&mut rx).await;
            },
            cfg.http_max_connections as usize,
        )));
    }
    {
        let mut rx = rx.clone();
        tasks.push(tokio::spawn(crate::aclp::serve(
            aclp_listener,
            aclp_backend,
            aclp_namespaces,
            cfg.default_namespace.clone(),
            async move {
                stopped(&mut rx).await;
            },
        )));
    }
    if let Some(listener) = metrics_listener {
        let mut rx = rx.clone();
        let scrape_svc = Arc::clone(&svc);
        tasks.push(tokio::spawn(crate::metrics::serve_metrics(
            listener,
            move || {
                let svc = Arc::clone(&scrape_svc);
                async move {
                    svc.publish_queue_gauges().await;
                    bfm_core::metrics::render()
                }
            },
            async move {
                stopped(&mut rx).await;
            },
        )));
    }
    if let Some(stats_namespaces) = stats_namespaces {
        let stats_svc = Arc::clone(&svc);
        let stats_write_namespace = cfg.default_namespace.clone();
        let mut stats_stop = rx.clone();
        tasks.push(tokio::spawn(async move {
            let token_id = "system:overview".to_owned();
            let access = AccessContext {
                token_id: &token_id,
                read_namespaces: &stats_namespaces,
                write_namespace: &stats_write_namespace,
                capabilities: Capabilities { admin: true },
            };
            loop {
                if let Err(err) = stats_svc.refresh_overview_stats(&access).await {
                    log::warn(
                        "server",
                        "overview stats refresh failed",
                        &[("error", JsonValue::String(err.to_string()))],
                    );
                }
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_secs(600)) => {},
                    () = stopped(&mut stats_stop) => break,
                }
            }
        }));
        tasks.push(spawn_observability(
            cfg.clone(),
            Arc::clone(&edition),
            !opts.container,
            rx.clone(),
        ));
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_millis() as f64);
        svc.import_pending(now_ms).await;
        svc.queue_tick(now_ms).await;
        tasks.push(spawn_ingest_work(Arc::clone(&svc), rx.clone()));
        tasks.push(spawn_idle_flush(Arc::clone(&svc), rx));
    }
    {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            let mut started = std::time::Instant::now();
            for (name, ms) in svc.warm(&warm_namespaces).await {
                log::info(
                    "server",
                    "startup phase",
                    &[
                        ("phase", JsonValue::String(format!("warm {name}"))),
                        ("ms", JsonValue::Number(ms.round())),
                    ],
                );
            }
            phase("warm", &mut started);
        });
    }
    let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> = Box::new(move || {
        tokio::spawn(async move {
            if !svc.drain_records(RECORD_DRAIN).await {
                log::warn(
                    "server",
                    "recall records still queued at shutdown were dropped",
                    &[],
                );
            }
            let _ = closer().await;
        })
    });
    Ok(Booted {
        addr,
        aclp_addr,
        metrics_addr,
        stop,
        tasks,
        closer: Some(closer),
    })
}

async fn stopped(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

fn dir_of(cfg: &Config) -> PathBuf {
    PathBuf::from(&cfg.data_dir)
}

fn spawn_observability<E: Edition>(
    cfg: Config,
    edition: Arc<E>,
    scheduled: bool,
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let minutes = u64::from(cfg.observability_interval_minutes);
        if minutes == 0 {
            return;
        }
        boot_observe::pass(&cfg, &*edition, scheduled).await;
        let mut tick = tokio::time::interval(Duration::from_secs(minutes * 60));
        tick.tick().await;
        loop {
            tokio::select! {
                () = stopped(&mut rx) => return,
                _ = tick.tick() => boot_observe::pass(&cfg, &*edition, scheduled).await,
            }
        }
    })
}

fn spawn_ingest_work<S: StorageLike + 'static>(
    svc: Arc<MemoryService<S>>,
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_millis() as f64);
            svc.drain_work(now_ms).await;
            tokio::select! {
                () = stopped(&mut rx) => return,
                () = svc.wait_work() => {}
                () = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
            }
        }
    })
}

fn spawn_idle_flush<S: StorageLike + 'static>(
    svc: Arc<MemoryService<S>>,
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(IDLE_FLUSH_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tokio::select! {
                () = stopped(&mut rx) => return,
                _ = tick.tick() => {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0.0, |d| d.as_millis() as f64);
                    svc.queue_tick(now_ms).await;
                    svc.flush_idle(now_ms).await;
                }
            }
        }
    })
}
