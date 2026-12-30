#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aclp_hooks::hook_log::limit_service_log;
use superaligned_worker::check::{describe, probe};
use superaligned_worker::config::{ParseOutcome, WorkerConfig, parse_args, usage};
use superaligned_worker::fetch;
use superaligned_worker::install::install_current;
use superaligned_worker::log_line;

async fn check(cfg: &WorkerConfig) -> i32 {
    println!("provider: {}", describe(&cfg.provider));
    match probe(cfg).await {
        Ok(msg) => {
            println!("verified: {msg}");
            0
        }
        Err(e) => {
            eprintln!("failed: {e}");
            1
        }
    }
}

#[cfg(unix)]
struct SignalReceivers {
    term: Option<tokio::signal::unix::Signal>,
    int: Option<tokio::signal::unix::Signal>,
    hup: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl SignalReceivers {
    fn new() -> Self {
        use tokio::signal::unix::{SignalKind, signal};
        Self {
            term: signal(SignalKind::terminate()).ok(),
            int: signal(SignalKind::interrupt()).ok(),
            hup: signal(SignalKind::hangup()).ok(),
        }
    }

    async fn wait(&mut self, reload_requested: Arc<AtomicBool>) {
        match (self.term.as_mut(), self.int.as_mut(), self.hup.as_mut()) {
            (Some(term), Some(int), Some(hup)) => {
                tokio::select! {
                    _ = term.recv() => {},
                    _ = int.recv() => {},
                    _ = hup.recv() => {
                        reload_requested.store(true, Ordering::SeqCst);
                    }
                }
            }
            (Some(term), Some(int), None) => {
                tokio::select! {
                    _ = term.recv() => {},
                    _ = int.recv() => {},
                }
            }
            _ => {
                std::future::pending::<()>().await;
            }
        }
    }
}

#[cfg(not(unix))]
struct SignalReceivers;

#[cfg(not(unix))]
impl SignalReceivers {
    fn new() -> Self {
        Self
    }

    async fn wait(&mut self, _reload_requested: Arc<AtomicBool>) {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn done(res: Result<Vec<String>, String>) -> i32 {
    match res {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("superaligned-worker: {e}");
            1
        }
    }
}

async fn run_with_reload(
    mut cfg: WorkerConfig,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> i32 {
    let home = aclp_hooks::HookEnv::current().home;
    tokio::spawn(limit_service_log(
        home.join(".superaligned/logs/worker.log"),
    ));
    let mut signals = SignalReceivers::new();
    loop {
        let reload_requested = Arc::new(AtomicBool::new(false));
        let res =
            superaligned_worker::run(cfg.clone(), signals.wait(Arc::clone(&reload_requested)))
                .await;
        if let Err(e) = res {
            log_line!("superaligned-worker: {e}");
            return 1;
        }
        if !reload_requested.load(Ordering::SeqCst) {
            return 0;
        }
        match parse_args(args, env) {
            Ok(ParseOutcome::Run(reloaded)) => {
                log_line!(
                    "superaligned-worker: reloaded config on SIGHUP (server_url={})",
                    reloaded.server_url
                );
                cfg = *reloaded;
            }
            Ok(_) => {
                log_line!("superaligned-worker: SIGHUP reload ignored (non-run arguments)");
            }
            Err(e) => {
                log_line!(
                    "superaligned-worker: SIGHUP config reload failed ({e}); keeping previous config"
                );
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env: BTreeMap<String, String> = std::env::vars()
        .map(|(k, v)| {
            if cfg!(windows) {
                (k.to_ascii_uppercase(), v)
            } else {
                (k, v)
            }
        })
        .collect();
    if let Some(rest) = fetch::wanted(&args) {
        let mut signals = SignalReceivers::new();
        let stop = signals.wait(Arc::default());
        std::process::exit(fetch::start(&rest, &env, stop).await);
    }
    let code = match parse_args(&args, &env) {
        Ok(ParseOutcome::Run(cfg)) => {
            match aclp_hooks::refresh_opencode_plugin(&aclp_hooks::HookEnv::current()) {
                Ok(Some(path)) => log_line!(
                    "superaligned-worker: updated the OpenCode plugin at {}; restart OpenCode to use it",
                    path.display()
                ),
                Ok(None) => {}
                Err(e) => {
                    log_line!("superaligned-worker: could not update the OpenCode plugin: {e}")
                }
            }
            run_with_reload(*cfg, &args, &env).await
        }
        Ok(ParseOutcome::Import {
            cfg,
            graph,
            paths,
            session_key,
            workspace,
        }) => done(
            superaligned_worker::import_with(
                &cfg,
                &graph,
                &paths,
                session_key.as_deref(),
                workspace.as_deref(),
            )
            .await,
        ),
        Ok(ParseOutcome::Install {
            harness,
            aclp_listen_address,
            aclp_port,
            aclp_token,
            dry,
        }) => done(install_current(
            &harness,
            &aclp_listen_address,
            aclp_port,
            aclp_token.as_deref(),
            dry,
        )),
        Ok(ParseOutcome::Probe { url, state_dir }) => {
            match fetch::probe(&url, state_dir.as_deref()).await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("superaligned-worker: {e}");
                    1
                }
            }
        }
        Ok(ParseOutcome::Check(cfg)) => check(&cfg).await,
        Ok(ParseOutcome::Help) => {
            println!("{}", usage());
            0
        }
        Ok(ParseOutcome::Version) => {
            println!("superaligned-worker {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Err(e) => {
            if std::io::stderr().is_terminal() {
                eprintln!("superaligned-worker: {e}");
            } else {
                log_line!("superaligned-worker: {e}");
            }
            eprintln!("\n{}", usage());
            2
        }
    };
    std::process::exit(code);
}
