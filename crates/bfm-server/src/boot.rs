use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bfm_core::compat::{Env, env_value, process_env};
use bfm_core::json::num;
use bfm_core::scrub::scrub_text;
use bfm_service::config::{AuthMode, CacheDriver, Config, StorageDriver};
use bfm_service::embeddings::vector_store::import_pg_sidecars;
use bfm_service::embeddings::{EmbeddingConfig, Embeddings, create_embeddings};
use bfm_service::sanitize::{NeverStoreRule, parse_never_store};
use bfm_service::service::{Clock, GraphServices, ServiceDeps};
use bfm_store::cache::{AnyCache, MemoryCache, MemoryCacheOptions, NoopCache};
use bfm_store::port::StorageLike;
use bfm_store::postgres::{Accounts, Graphs, PostgresOptions, PostgresStorage};
use bfm_store::postgres_vectors::ensure_vector_schema;
use bfm_store::registry::{AnyStateStore, bind_state_store};
use bfm_store::schema::DEFAULT_GRAPH;
use bfm_store::vectors::AnyVectorStore;
use bfm_worker::llm::Transport;
use bfm_worker::llm::select::keyless_public_endpoint;
use bfm_worker::service::{IDLE_FLUSH_INTERVAL, Worker, WorkerDeps};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::backend::ServiceBackend;
use crate::boot_llm::{build_client, models_cell};
use crate::boot_observe;
use crate::local::LocalAuth;
use crate::pipeline::{Rpc, Server, ServerCfg};
use crate::seam::{Auth, Identity};
use crate::serve::{listen, serve};
use crate::token::TokenAuth;
use crate::transport::guard_policy_for;
use bfm_core::log;

const OBSERVABILITY_MINUTES: u64 = 60;
const WORKER_STACK: usize = 64 * 1024 * 1024;

const RECORD_DRAIN: Duration = Duration::from_secs(4);

/// Logs one boot step's duration and starts the next step's clock.
fn phase(name: &str, at: &mut std::time::Instant) {
    let ms = at.elapsed().as_secs_f64() * 1000.0;
    log::info(
        "server",
        "startup phase",
        &[
            ("phase", Value::String(name.to_owned())),
            ("ms", num((ms * 10.0).round() / 10.0)),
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
    /// A host-supplied model transport used instead of the one `llm_base_url` selects. The
    /// job's model is still resolved from settings and passed in each request.
    pub transport: Option<Arc<dyn Transport>>,
    /// Host-supplied embeddings used instead of the configured embedding driver.
    pub embeddings: Option<Arc<dyn Embeddings>>,
    pub no_worker: bool,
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
    /// `None` when requests need a token: the ACLP listener then stays off.
    pub aclp_addr: Option<SocketAddr>,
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

#[cfg(unix)]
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

#[cfg(not(unix))]
async fn wait_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(WORKER_STACK)
        .build()
}
/// Boots the service.
///
/// # Errors
///
/// Fails when exposure, storage, settings or the listener cannot be set up.
pub async fn boot(cfg: Config, mut opts: BootOpts) -> Result<Booted, BootError> {
    if cfg.auth_mode == AuthMode::None && !loopback(&cfg.listen_address) {
        return Err(open_network("listen_address", &cfg.listen_address));
    }
    if cfg.auth_mode == AuthMode::Tokens && !cfg.has_admin() {
        return Err(BootError(NO_ADMIN.to_owned()));
    }
    log::reset_problems();
    log::set_level(log::Level::parse(cfg.log_level.as_str()).unwrap_or(log::Level::Info));
    let env = opts.env.clone().unwrap_or_else(process_env);
    bfm_service::backup::open_sink(&cfg).map_err(BootError)?;
    opts.env = Some(env);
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
            let store = bfm_service::backup::open_postgres_for(
                &cfg,
                PostgresOptions {
                    url,
                    schema: None,
                    cache: Some(Arc::clone(&cache)),
                    pool_max: Some(cfg.pg_pool_max as usize),
                },
            )
            .await
            .map_err(fail)?;
            if let Some((key, body)) = store.stored_settings().await.map_err(fail)? {
                return Err(BootError(bfm_service::config::stored_settings_refusal(
                    key,
                    &body,
                    store.schema(),
                )));
            }
            let accounts = match cfg.auth_mode {
                AuthMode::None => None,
                AuthMode::Tokens => {
                    let accounts = Accounts::new(store.clone());
                    accounts
                        .load(&cfg.users, &cfg.tokens)
                        .await
                        .map_err(|e| BootError(scrub_text(&e.to_string())))?;
                    Some(accounts)
                }
            };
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
            let graphs = Arc::new(Graphs::new(store.clone()));
            let ontology = cfg.profile_ids();
            let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> = Box::new(move || {
                tokio::spawn(async move {
                    drop(binding);
                    let _ = store.close().await;
                    cache.close().await;
                })
            });
            let booted =
                assemble(cfg, opts, storage, Arc::clone(&graphs), accounts, closer).await?;
            graphs
                .record_default_ontology(&ontology)
                .await
                .map_err(fail)?;
            Ok(booted)
        }
    }
}

fn loopback(addr: &str) -> bool {
    let addr = addr.trim();
    if let Ok(sock) = addr.parse::<std::net::SocketAddr>() {
        return sock.ip().is_loopback();
    }
    let host = addr.trim_start_matches('[').trim_end_matches(']');
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    host.parse::<std::net::IpAddr>()
        .map_or(name.eq_ignore_ascii_case("localhost"), |ip| {
            ip.is_loopback()
        })
}

const NO_ADMIN: &str = "auth_mode \"tokens\" needs an administrator: declare a user and a token of it with catalog = [\"admin\"], neither disabled nor revoked, or set BFM_ADMIN_TOKEN for bfm-server";

fn open_network(key: &str, addr: &str) -> BootError {
    BootError(format!(
        "{key} {addr} is not a loopback address, and auth_mode \"none\" admits every caller as an administrator. Use a loopback address, or set auth_mode = \"tokens\" (BFM_AUTH_MODE=tokens) and declare an administrator"
    ))
}

async fn listen_aclp(cfg: &Config, opts: &BootOpts, port: u16) -> Result<TcpListener, BootError> {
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
    listen("127.0.0.1", aclp_port).await.map_err(|e| {
        fail(format!(
            "ACLP endpoint 127.0.0.1:{aclp_port} (aclp_listen_port): {e}"
        ))
    })
}

/// Serves HTTP, and ACLP when its listener is bound, as `auth` admits.
fn spawn_listeners<S, G>(
    auth: G,
    backend: ServiceBackend<S>,
    http: TcpListener,
    aclp: Option<TcpListener>,
    cfg: &Config,
    rx: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>>
where
    S: StorageLike + 'static,
    G: Auth,
    G::Principal: Identity,
{
    let server = Arc::new(Server::new(
        auth,
        Arc::new(backend),
        ServerCfg {
            policy: guard_policy_for(cfg),
            ingest: crate::IngestLimits::of(cfg),
        },
    ));
    let mut stop = rx.clone();
    let mut tasks = vec![tokio::spawn(serve(
        http,
        Arc::clone(&server),
        async move {
            stopped(&mut stop).await;
        },
        cfg.http_max_connections as usize,
    ))];
    if let Some(listener) = aclp {
        let mut stop = rx.clone();
        let rpc: Arc<dyn Rpc> = server;
        tasks.push(tokio::spawn(crate::aclp::serve(
            listener,
            rpc,
            async move {
                stopped(&mut stop).await;
            },
        )));
    }
    tasks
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
        max_retries: bfm_service::embeddings::MAX_RETRIES,
        client: None,
    })
    .map_err(fail)
}

async fn assemble(
    cfg: Config,
    opts: BootOpts,
    storage: Arc<PostgresStorage>,
    catalog: Arc<Graphs>,
    accounts: Option<Accounts>,
    closer: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
) -> Result<Booted, BootError> {
    let env = opts.env.clone().unwrap_or_else(process_env);
    let mut at = std::time::Instant::now();
    if opts.transport.is_none()
        && !opts.no_worker
        && let Some(note) = keyless_public_endpoint(&cfg)
    {
        log::warn("server", &note, &[]);
    }
    let cell = models_cell(&cfg);
    let client = build_client(&cfg, &cell, opts.transport.clone());
    let embeddings = match &opts.embeddings {
        Some(e) => Some(Arc::clone(e)),
        None => embeddings_of(&cfg)?,
    };
    let never_store = never_store_of(&cfg)?;
    let clock = opts.clock.clone().unwrap_or_else(Clock::system);
    bfm_service::ingest_log::set_clock(opts.clock.as_ref().map(|c| Arc::clone(&c.now)));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
    deps.profile_dir = bfm_core::compat::home_dir(&env)
        .as_deref()
        .map(bfm_service::profile::directory);
    deps.embeddings = embeddings.clone();
    deps.never_store = never_store;
    deps.clock = clock.clone();
    let graphs = Arc::new(GraphServices::new(catalog, deps));
    graphs.ensure_default_ontology(&cfg).await.map_err(fail)?;
    let engine = graphs.get(DEFAULT_GRAPH).await.map_err(fail)?;
    let origins = match &accounts {
        None => crate::local::origins(),
        Some(accounts) => crate::token::origins(accounts.clone()),
    };
    let svc = Arc::new(Worker::new(
        engine,
        WorkerDeps::new(Arc::clone(&client), origins),
    ));
    svc.begin_warm();
    phase("service", &mut at);

    let port = opts
        .port
        .unwrap_or(u16::try_from(cfg.listen_port).map_err(fail)?);
    let listener = listen(&cfg.listen_address, port).await.map_err(fail)?;
    let addr = listener.local_addr().map_err(fail)?;
    let aclp_listener = match accounts {
        Some(_) => None,
        None => Some(listen_aclp(&cfg, &opts, port).await?),
    };
    let aclp_addr = aclp_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()
        .map_err(fail)?;
    let metrics_listener = match env_value(&env, "BFM_METRICS_LISTEN") {
        Some(a) if cfg.auth_mode == AuthMode::None && !loopback(&a) => {
            return Err(open_network("BFM_METRICS_LISTEN", &a));
        }
        Some(a) => {
            let l = TcpListener::bind(a.as_str())
                .await
                .map_err(|e| fail(format!("BFM_METRICS_LISTEN {a}: {e}")))?;
            if cfg.auth_mode == AuthMode::None
                && !l.local_addr().is_ok_and(|s| s.ip().is_loopback())
            {
                return Err(open_network("BFM_METRICS_LISTEN", &a));
            }
            Some(l)
        }
        None => None,
    };
    let metrics_addr = metrics_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()
        .map_err(fail)?;
    phase("listen", &mut at);
    let backend = ServiceBackend {
        svc: Arc::clone(&svc),
        graphs,
        cfg: cfg.clone(),
        client,
        embeddings,
        clock,
        env,
        models: cell.clone(),
        worker: !opts.no_worker,
    };
    let (stop, rx) = watch::channel(false);
    let metrics_auth = accounts.clone().map(|a| {
        Arc::new(crate::metrics::AccountsMetricsAuth::new(a))
            as Arc<dyn crate::metrics::MetricsAuthorizer>
    });
    let mut tasks = match accounts {
        None => spawn_listeners(
            LocalAuth::new(),
            backend,
            listener,
            aclp_listener,
            &cfg,
            &rx,
        ),
        Some(accounts) => spawn_listeners(
            TokenAuth::new(accounts),
            backend,
            listener,
            aclp_listener,
            &cfg,
            &rx,
        ),
    };
    let warm_namespaces = vec![DEFAULT_GRAPH.to_owned()];
    if let Some(listener) = metrics_listener {
        let mut rx = rx.clone();
        let scrape_svc = Arc::clone(&svc);
        tasks.push(tokio::spawn(crate::metrics::serve_metrics(
            listener,
            metrics_auth,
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
    if !opts.quiet {
        tasks.push(spawn_observability(
            cfg.clone(),
            !opts.container,
            rx.clone(),
        ));
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_millis() as f64);
        if !opts.no_worker {
            svc.import_pending(now_ms).await;
            svc.queue_tick(now_ms).await;
            tasks.push(spawn_ingest_work(Arc::clone(&svc), rx.clone()));
            tasks.push(spawn_idle_flush(Arc::clone(&svc), rx));
        }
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
                        ("phase", Value::String(format!("warm {name}"))),
                        ("ms", num(ms.round())),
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

fn spawn_observability(
    cfg: Config,
    scheduled: bool,
    mut rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let minutes = OBSERVABILITY_MINUTES;
        boot_observe::pass(&cfg, scheduled).await;
        let mut tick = tokio::time::interval(Duration::from_secs(minutes * 60));
        tick.tick().await;
        loop {
            tokio::select! {
                () = stopped(&mut rx) => return,
                _ = tick.tick() => boot_observe::pass(&cfg, scheduled).await,
            }
        }
    })
}

fn spawn_ingest_work<S: StorageLike + 'static>(
    svc: Arc<Worker<S>>,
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
    svc: Arc<Worker<S>>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses_count_as_loopback() {
        for addr in [
            "127.0.0.1",
            "::1",
            "[::1]",
            "localhost",
            "127.0.0.1:9464",
            "localhost:9464",
            "[::1]:9464",
        ] {
            assert!(loopback(addr), "{addr}");
        }
        for addr in [
            "0.0.0.0",
            "::",
            "10.0.0.5",
            "0.0.0.0:9464",
            "bfm.example:9464",
            "[::]:9464",
        ] {
            assert!(!loopback(addr), "{addr}");
        }
    }

    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    async fn refusal(extra: serde_json::Value) -> String {
        let mut raw = serde_json::json!({
            "data_dir": "/nonexistent",
            "storage_driver": "postgres",
            "database_url": "postgres://u@127.0.0.1:1/x",
            "listen_address": "0.0.0.0",
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            raw[k] = v.clone();
        }
        let cfg =
            bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), "/home/test")
                .unwrap_or_else(|e| panic!("{e:?}"));
        boot(cfg, BootOpts::default())
            .await
            .err()
            .unwrap_or_else(|| panic!("no database is reachable, so the boot must fail"))
            .to_string()
    }

    fn accounts(disabled: bool, revoked: bool, catalog: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "tokens",
            "users": [{"id": "ada", "name": "Ada", "disabled": disabled}],
            "tokens": [{
                "id": "t1", "user": "ada", "hash": HASH, "catalog": catalog, "revoked": revoked
            }],
        })
    }

    #[tokio::test]
    async fn a_network_address_is_refused_without_authentication() {
        let err = refusal(serde_json::json!({})).await;
        assert!(
            err.starts_with("listen_address 0.0.0.0 is not a loopback"),
            "{err}"
        );
        assert!(err.contains("auth_mode = \"tokens\""), "{err}");
        let err = refusal(serde_json::json!({"auth_mode": "none"})).await;
        assert!(err.starts_with("listen_address 0.0.0.0"), "{err}");
    }

    #[tokio::test]
    async fn token_authentication_is_refused_without_a_usable_administrator() {
        for extra in [
            serde_json::json!({"auth_mode": "tokens"}),
            accounts(false, false, &[]),
            accounts(true, false, &["admin"]),
            accounts(false, true, &["admin"]),
        ] {
            let err = refusal(extra.clone()).await;
            assert!(
                err.starts_with("auth_mode \"tokens\" needs an administrator"),
                "{extra}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn a_network_address_passes_the_exposure_check_under_token_authentication() {
        let err = refusal(accounts(false, false, &["admin"])).await;
        assert!(!err.contains("loopback"), "{err}");
        assert!(!err.contains("administrator"), "{err}");
        assert!(!err.contains(HASH), "{err}");
    }
}
