use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use memory_core::access::{AccessContext, Capabilities};
use memory_core::js_json::JsonValue;
use memory_service::admin::eff::Eff;
use memory_service::config::{CacheDriver, Config, StorageDriver};
use memory_service::decide::rerank::RerankCfg;
use memory_service::embeddings::{EmbeddingConfig, Embeddings, create_embeddings};
use memory_service::env_compat::{Env, env_value, process_env};
use memory_service::janitor::schedule::{JanitorPass, JanitorPassDeps, JanitorRun, default_zone};
use memory_service::llm::select::keyless_public_endpoint;
use memory_service::sanitize::{NeverStoreRule, parse_never_store};
use memory_service::service::{
    Clock, IDLE_FLUSH_INTERVAL, MaintainRequest, MaintenanceRunner, MemoryService, ServiceDeps,
};
use memory_service::settings::{StoreEntries, open_settings, read_store_async};
use memory_service::token_usage::open_token_usage;
use memory_service::vector_store::import_pg_sidecars;
use memory_store::cache::{
    AnyCache, MemoryCache, MemoryCacheOptions, NoopCache, RedisCacheOptions, open_redis_cache,
};
use memory_store::filesystem::{FilesystemStateStore, FsStorage};
use memory_store::locator::assert_namespace_dirs_stable;
use memory_store::port::StorageLike;
use memory_store::postgres::{PostgresOptions, open_postgres_storage};
use memory_store::postgres_vectors::ensure_vector_schema;
use memory_store::registry::{AnyStateStore, bind_state_store};
use memory_store::sqlite::{open_sqlite, sqlite_file};
use memory_store::vectors::AnyVectorStore;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::backend::ServiceBackend;
use crate::boot_llm::{build_client, build_decision, models_cell, sync_models};
use crate::boot_maint::{Maint, configured_namespaces};
use crate::boot_observe;
use crate::local::LocalGate;
use crate::log;
use crate::pipeline::{Server, ServerCfg};
use crate::seam::{Backend, Gate};
use crate::serve::{listen, serve};
use crate::transport::{GuardPolicy, guard_policy_for};

const WORKER_STACK: usize = 64 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct BootOpts {
    pub container: bool,
    pub env: Option<Env>,
    pub port: Option<u16>,
    pub clock: Option<Clock>,
    pub quiet: bool,
    /// The ACLP callback port; unset follows `aclpListenPort`, then the HTTP port plus one.
    pub aclp_port: Option<u16>,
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
        memory_service::settings::resolve(cfg, store)
    }

    /// The namespaces requests may read, checked for stable directories at boot
    /// and evaluated for alarms.
    fn namespaces(&self, entries: &StoreEntries) -> Vec<String> {
        configured_namespaces(&Eff(entries))
    }

    /// The namespaces journal sweeps and scheduled maintenance cover.
    fn maintained_namespaces(&self, entries: &StoreEntries) -> Vec<String> {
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
            "serving without authentication on an exposed local server as acknowledged",
            &[],
        );
    }
    Ok(())
}

fn acknowledged_in_env(env: &Env) -> bool {
    let raw = env_value(env, "MEMORY_AUTH_EXPOSURE_ACKNOWLEDGED");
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
    let env = opts.env.clone().unwrap_or_else(process_env);
    edition.admit_exposure(&cfg, opts.container, &env)?;
    opts.env = Some(env);
    let edition = Arc::new(edition);
    memory_service::tls::install_crypto_provider();
    let dir = PathBuf::from(&cfg.data_dir);
    match cfg.storage_driver {
        StorageDriver::PostgresEmbedded => Err(BootError(
            "postgres-embedded storage must be resolved to its socket DSN before boot".into(),
        )),
        StorageDriver::Filesystem => {
            let storage = Arc::new(FsStorage::new(&dir));
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Filesystem(FilesystemStateStore::new(&dir)),
                None,
            );
            storage.ensure_directories().await.map_err(fail)?;
            let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> =
                Box::new(move || tokio::spawn(async move { drop(binding) }));
            assemble(cfg, opts, storage, closer, Arc::clone(&edition)).await
        }
        StorageDriver::Postgres => {
            let url = cfg
                .database_url
                .clone()
                .ok_or_else(|| BootError("databaseUrl is required for postgres storage".into()))?;
            let cache: AnyCache = match cfg.cache_driver {
                CacheDriver::Memory => {
                    AnyCache::Memory(MemoryCache::new(MemoryCacheOptions::default()))
                }
                CacheDriver::Redis => {
                    open_redis_cache(RedisCacheOptions {
                        url: cfg.redis_url.clone(),
                        prefix: "memory:".to_owned(),
                        ..RedisCacheOptions::default()
                    })
                    .await
                }
                CacheDriver::None => AnyCache::Noop(NoopCache),
            };
            let cache = Arc::new(cache);
            let store = open_postgres_storage(PostgresOptions {
                url,
                schema: None,
                cache: Some(Arc::clone(&cache)),
            })
            .await
            .map_err(fail)?;
            let vectors = ensure_vector_schema(&store).await.map_err(fail)?;
            import_pg_sidecars(&store.state(), &vectors)
                .await
                .map_err(fail)?;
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
            let binding = bind_state_store(
                &dir,
                AnyStateStore::Sqlite(store.state()),
                Some(AnyVectorStore::Sqlite(store.vectors())),
            );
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
    let store = open_settings(&cfg).await.map_err(fail)?;
    let entries = store.read().clone();
    let read_namespaces = edition.namespaces(&entries);
    assert_namespace_dirs_stable(&read_namespaces).map_err(fail)?;
    if let Some(note) = keyless_public_endpoint(&cfg) {
        log::warn(&note, &[]);
    }
    let cell = models_cell(&cfg);
    sync_models(&cell, &entries);
    let client = build_client(&cfg, &cell);
    let (decision, problem) = build_decision(&cfg, &entries, &client, &cell);
    if let Some(e) = problem {
        log::warn(
            &format!("decision model unavailable until its settings change: {e}"),
            &[],
        );
    }
    let embeddings = embeddings_of(&cfg)?;
    let never_store = never_store_of(&cfg)?;
    let maint: Arc<dyn MaintenanceRunner> = Arc::new(Maint {
        storage: Arc::clone(&storage),
        cfg: cfg.clone(),
        client: Arc::clone(&client),
        embeddings: embeddings.clone(),
        never_store: never_store.clone(),
        edition: Arc::clone(&edition),
    });
    let clock = opts.clock.clone().unwrap_or_else(Clock::system);
    memory_service::costs::set_clock(opts.clock.as_ref().map(|c| Arc::clone(&c.now)));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage), Arc::clone(&client));
    deps.embeddings = embeddings.clone();
    deps.never_store = never_store;
    deps.maintenance = Some(maint);
    deps.settings = Some(store);
    deps.graph = cfg.graph_enabled;
    deps.clock = clock.clone();
    deps.decision = Some(decision);
    deps.rerank = RerankCfg::from_env(&env).map_err(fail)?;
    let svc = Arc::new(MemoryService::open(deps).await.map_err(fail)?);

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
            .ok_or_else(|| fail("aclpListenPort is out of range"))?,
        None if port == 0 => 0,
        None => port
            .checked_add(1)
            .ok_or_else(|| fail("set aclpListenPort: listenPort has no next port"))?,
    };
    let aclp_listener = listen("127.0.0.1", aclp_port).await.map_err(|e| {
        fail(format!(
            "ACLP endpoint 127.0.0.1:{aclp_port} (aclpListenPort): {e}"
        ))
    })?;
    let aclp_addr = aclp_listener.local_addr().map_err(fail)?;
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
        },
    ));
    let (stop, rx) = watch::channel(false);
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();
    {
        let mut rx = rx.clone();
        tasks.push(tokio::spawn(serve(listener, http, async move {
            stopped(&mut rx).await;
        })));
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
                capabilities: Capabilities {
                    admin: true,
                    maintain: true,
                },
            };
            loop {
                if let Err(err) = stats_svc.refresh_overview_stats(&access).await {
                    eprintln!("overview stats refresh failed: {err}");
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
            rx.clone(),
        ));
        tasks.push(spawn_idle_flush(Arc::clone(&svc), rx.clone()));
        tasks.push(spawn_janitor(
            Arc::clone(&svc),
            cfg.clone(),
            cell,
            edition,
            rx,
        ));
    }
    Ok(Booted {
        addr,
        aclp_addr,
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
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let minutes = u64::from(cfg.observability_interval_minutes);
        if minutes == 0 {
            return;
        }
        boot_observe::pass(&cfg, &*edition).await;
        let mut tick = tokio::time::interval(Duration::from_secs(minutes * 60));
        tick.tick().await;
        loop {
            tokio::select! {
                () = stopped(&mut rx) => return,
                _ = tick.tick() => boot_observe::pass(&cfg, &*edition).await,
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
                    svc.flush_idle(now_ms).await;
                }
            }
        }
    })
}

fn spawn_janitor<S: StorageLike + 'static, E: Edition>(
    svc: Arc<MemoryService<S>>,
    cfg: Config,
    cell: crate::boot_llm::ModelCell,
    edition: Arc<E>,
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let snap: Arc<RwLock<JsonValue>> = Arc::new(RwLock::new(JsonValue::Object(Vec::new())));
    tokio::spawn(async move {
        let zone = default_zone();
        let mut pass = JanitorPass::new(Path::new(&cfg.data_dir), zone).await;
        let refresh_svc = Arc::clone(&svc);
        let refresh_snap = Arc::clone(&snap);
        let refresh_cell = cell.clone();
        let run_svc = Arc::clone(&svc);
        let busy_svc = Arc::clone(&svc);
        let deps = JanitorPassDeps {
            data_dir: PathBuf::from(&cfg.data_dir),
            zone,
            settings: {
                let snap = Arc::clone(&snap);
                Arc::new(move || snap.read().unwrap_or_else(|p| p.into_inner()).clone())
            },
            refresh: Some(Arc::new(move || {
                let svc = Arc::clone(&refresh_svc);
                let snap = Arc::clone(&refresh_snap);
                let cell = refresh_cell.clone();
                Box::pin(async move {
                    let _ = svc.refresh().await;
                    let entries = svc.settings().read().await.0;
                    sync_models(&cell, &entries);
                    *snap.write().unwrap_or_else(|p| p.into_inner()) = JsonValue::Object(entries);
                })
            })),
            busy: Arc::new(move || busy_svc.janitor_busy()),
            run: Arc::new(move |namespace: String, run: JanitorRun| {
                let svc = Arc::clone(&run_svc);
                Box::pin(async move {
                    let token_id = "system:schedule".to_owned();
                    let namespaces = vec![namespace.clone()];
                    let access = AccessContext {
                        token_id: &token_id,
                        read_namespaces: &namespaces,
                        write_namespace: &namespace,
                        capabilities: Capabilities {
                            admin: false,
                            maintain: true,
                        },
                    };
                    let req = MaintainRequest {
                        apply: run.apply,
                        trigger: Some(run.trigger.to_owned()),
                    };
                    if let Err(err) = svc.maintain(&access, &req).await {
                        log::warn(
                            "scheduled maintenance failed",
                            &[
                                ("namespace", JsonValue::String(namespace.clone())),
                                ("error", JsonValue::String(err.to_string())),
                            ],
                        );
                    }
                })
            }),
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_millis() as f64)
            }),
            marker_store_is_filesystem: memory_store::registry::state_resource(Path::new(
                &cfg.data_dir,
            ))
            .0
            .kind()
                == memory_store::port::StateStoreKind::Filesystem,
        };
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                () = stopped(&mut rx) => return,
                _ = tick.tick() => {
                    if let Ok(store) = read_store_async(&cfg.data_dir).await {
                        let entries = edition.resolve_settings(&cfg, &store);
                        *snap.write().unwrap_or_else(|p| p.into_inner()) = JsonValue::Object(entries);
                    }
                    pass.tick(&deps).await;
                }
            }
        }
    })
}
