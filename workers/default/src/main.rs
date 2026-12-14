#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use superaligned_worker::check::{describe, probe};
use superaligned_worker::config::{ParseOutcome, WorkerConfig, parse_args, usage};
use superaligned_worker::install::install_current;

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
async fn shutdown_signal() {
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
async fn shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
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
    let code = match parse_args(&args, &env) {
        Ok(ParseOutcome::Run(cfg)) => done(
            superaligned_worker::run(*cfg, shutdown_signal())
                .await
                .map(|()| Vec::new()),
        ),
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
        Ok(ParseOutcome::Probe { url }) => match superaligned_worker::probe_health(&url).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("superaligned-worker: {e}");
                1
            }
        },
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
            eprintln!("superaligned-worker: {e}\n\n{}", usage());
            2
        }
    };
    std::process::exit(code);
}
