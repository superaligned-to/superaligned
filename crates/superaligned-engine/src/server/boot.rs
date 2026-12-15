use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use crate::core::json::num;
use crate::core::scrub::scrub_text;
use crate::service::config::{AuthMode, Config};
use crate::service::service::{Clock, GraphServices, MemoryService, ServiceDeps};
use crate::store::port::StorageLike;
use crate::store::postgres::{Accounts, Graphs, PostgresOptions, PostgresStorage};
use crate::store::schema::DEFAULT_GRAPH;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::core::log;
use crate::core::telemetry::{SHUTDOWN_FLUSH_TIMEOUT, Telemetry};
use crate::server::backend::ServiceBackend;
use crate::server::local::LocalAuth;
use crate::server::metrics_server;
use crate::server::pipeline::{Server, ServerCfg};
use crate::server::seam::Auth;
use crate::server::serve::{listen, serve};
use crate::server::token::TokenAuth;
use crate::server::transport::guard_policy_for;

const WORKER_STACK: usize = 64 * 1024 * 1024;

const RECORD_DRAIN: Duration = Duration::from_secs(4);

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
    pub port: Option<u16>,
    pub clock: Option<Clock>,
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
    metrics_addr: Option<SocketAddr>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    closer: Option<Box<dyn FnOnce() -> JoinHandle<()> + Send>>,
}

impl Booted {
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    #[must_use]
    pub fn metrics_addr(&self) -> Option<SocketAddr> {
        self.metrics_addr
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
pub async fn boot(cfg: Config, opts: BootOpts) -> Result<Booted, BootError> {
    if cfg.auth_mode == AuthMode::None && !loopback(&cfg.listen_address) {
        return Err(open_network("listen_address", &cfg.listen_address));
    }
    if cfg.auth_mode == AuthMode::Tokens && !cfg.has_admin() {
        return Err(BootError(NO_ADMIN.to_owned()));
    }
    if cfg.database_url.is_empty() {
        return Err(BootError(
            crate::service::config::NO_DATABASE_URL.to_owned(),
        ));
    }
    log::set_level(log::Level::parse(cfg.log_level.as_str()).unwrap_or(log::Level::Info));
    crate::service::tls::install_crypto_provider();
    let mut at = std::time::Instant::now();
    let url = cfg.database_url.clone();
    let store = crate::store::postgres::open_postgres_storage(PostgresOptions {
        url,
        schema: None,
        pool_max: Some(cfg.pg_pool_max as usize),
    })
    .await
    .map_err(fail)?;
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
    let storage = Arc::new(store.storage());
    let graphs = Arc::new(Graphs::new(store.clone()));
    let closer: Box<dyn FnOnce() -> JoinHandle<()> + Send> = Box::new(move || {
        tokio::spawn(async move {
            let _ = store.close().await;
        })
    });
    assemble(cfg, opts, storage, graphs, accounts, closer).await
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

const NO_ADMIN: &str = "auth_mode \"tokens\" needs an administrator: declare a user and a token of it with catalog = [\"admin\"], neither disabled nor revoked, or set SUPERALIGNED_ADMIN_TOKEN for superaligned-server";

fn open_network(key: &str, addr: &str) -> BootError {
    BootError(format!(
        "{key} {addr} is not a loopback address, and auth_mode \"none\" admits every caller as an administrator. Use a loopback address, or set auth_mode = \"tokens\" (SUPERALIGNED_AUTH_MODE=tokens) and declare an administrator"
    ))
}

fn spawn_listeners<S, G>(
    auth: G,
    backend: Arc<ServiceBackend<S>>,
    http: TcpListener,
    telemetry: Arc<Telemetry>,
    cfg: &Config,
    rx: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>>
where
    S: StorageLike + 'static,
    G: Auth,
{
    let server = Arc::new(
        Server::new(
            auth,
            backend,
            ServerCfg {
                policy: guard_policy_for(cfg),
            },
        )
        .with_telemetry(telemetry),
    );
    let mut stop = rx.clone();
    vec![tokio::spawn(serve(
        http,
        server,
        async move {
            stopped(&mut stop).await;
        },
        cfg.http_max_connections as usize,
    ))]
}

async fn assemble(
    cfg: Config,
    opts: BootOpts,
    storage: Arc<PostgresStorage>,
    catalog: Arc<Graphs>,
    accounts: Option<Accounts>,
    closer: Box<dyn FnOnce() -> JoinHandle<()> + Send>,
) -> Result<Booted, BootError> {
    let mut at = std::time::Instant::now();
    let clock = opts.clock.clone().unwrap_or_else(Clock::system);
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
    deps.clock = clock;
    let graphs = Arc::new(GraphServices::new(catalog, deps));
    graphs.ensure_default_ontology().await.map_err(fail)?;
    let svc: Arc<MemoryService<PostgresStorage>> = graphs.get(DEFAULT_GRAPH).await.map_err(fail)?;
    phase("service", &mut at);

    let port = opts
        .port
        .unwrap_or(u16::try_from(cfg.listen_port).map_err(fail)?);
    let telemetry_settings = cfg.telemetry.to_settings().map_err(BootError)?;
    let telemetry = Telemetry::start(telemetry_settings).map_err(BootError)?;
    let metrics_target = cfg.telemetry.metrics_socket_addr().map_err(BootError)?;
    let listener = listen(&cfg.listen_address, port).await.map_err(fail)?;
    let addr = listener.local_addr().map_err(fail)?;
    let metrics_listener = match metrics_target {
        Some(sock) => {
            let l = TcpListener::bind(sock).await.map_err(fail)?;
            let bound = l.local_addr().map_err(fail)?;
            log::info(
                "metrics",
                "listening",
                &[
                    ("address", Value::String(bound.ip().to_string())),
                    ("port", num(f64::from(bound.port()))),
                ],
            );
            Some((l, bound))
        }
        None => None,
    };
    let metrics_addr = metrics_listener.as_ref().map(|(_, bound)| *bound);
    phase("listen", &mut at);
    let backend = Arc::new(ServiceBackend {
        svc: Arc::clone(&svc),
        graphs: Arc::clone(&graphs),
    });
    let (stop, rx) = watch::channel(false);
    let mut tasks = match accounts {
        None => spawn_listeners(
            LocalAuth::new(),
            Arc::clone(&backend),
            listener,
            Arc::clone(&telemetry),
            &cfg,
            &rx,
        ),
        Some(accounts) => spawn_listeners(
            TokenAuth::new(accounts),
            Arc::clone(&backend),
            listener,
            Arc::clone(&telemetry),
            &cfg,
            &rx,
        ),
    };
    if let Some((ml, _)) = metrics_listener {
        let mut stop_rx = rx.clone();
        let metrics_backend: Arc<dyn crate::server::seam::Backend<()>> = backend;
        tasks.push(tokio::spawn(metrics_server::serve(
            ml,
            Arc::clone(&telemetry),
            metrics_backend,
            async move {
                stopped(&mut stop_rx).await;
            },
        )));
    }
    if graphs.embeddings().is_enabled() {
        let handle =
            Arc::clone(graphs.embeddings()).spawn_background_loop(Arc::clone(&graphs), rx.clone());
        tasks.push(handle);
    }
    {
        let svc = Arc::clone(&svc);
        tokio::spawn(async move {
            let mut started = std::time::Instant::now();
            for (name, ms) in svc.warm(DEFAULT_GRAPH).await {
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
            telemetry.shutdown(SHUTDOWN_FLUSH_TIMEOUT).await;
            let _ = closer().await;
        })
    });
    Ok(Booted {
        addr,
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
            "superaligned.example:9464",
            "[::]:9464",
        ] {
            assert!(!loopback(addr), "{addr}");
        }
    }

    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    async fn refusal(extra: serde_json::Value) -> String {
        let mut raw = serde_json::json!({
            "database_url": "postgres://u@127.0.0.1:1/x",
            "listen_address": "0.0.0.0",
        });
        for (k, v) in extra.as_object().into_iter().flatten() {
            raw[k] = v.clone();
        }
        let cfg = crate::service::config::parse_config(&raw, &crate::core::compat::Env::new())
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
