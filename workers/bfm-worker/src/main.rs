#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bfm::Client;
use bfm_worker::config::{InferenceProvider, ParseOutcome, WorkerConfig, parse_args, usage};
use bfm_worker::llm::{Extractor, HarnessExtractor, OpenAiExtractor, PassthroughExtractor};
use bfm_worker::processor::Processor;
use bfm_worker::queue::WorkerStore;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn build_client(cfg: &WorkerConfig) -> Result<Client, String> {
    let mut builder = Client::builder(&cfg.server_url);
    if let Some(tok) = &cfg.token {
        builder = builder.bearer(tok);
    }
    builder
        .build()
        .map_err(|e| format!("build BFM SDK client: {e}"))
}

fn build_extractor(cfg: &WorkerConfig) -> Result<Arc<dyn Extractor>, String> {
    match &cfg.provider {
        InferenceProvider::Passthrough => Ok(Arc::new(PassthroughExtractor)),
        InferenceProvider::OpenAi {
            base_url,
            model,
            api_key,
        } => Ok(Arc::new(OpenAiExtractor::new(
            base_url,
            model,
            api_key.clone(),
        )?)),
        InferenceProvider::Harness { kind, model, bin } => Ok(Arc::new(HarnessExtractor::new(
            *kind,
            model.clone(),
            bin.clone(),
        ))),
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

async fn run(cfg: WorkerConfig) -> Result<(), String> {
    let mut store = WorkerStore::connect(&cfg.database_url, &cfg.worker_schema).await?;
    if let Some(engine_schema) = &cfg.engine_schema {
        let report = store
            .migrate_legacy(engine_schema, &cfg.default_graph)
            .await?;
        if report.copied > 0 || report.drained > 0 {
            eprintln!(
                "bfm-worker: migrated {} legacy queue rows (drained {}) from {}.ingest_queue into {}.ingest_queue",
                report.copied, report.drained, engine_schema, cfg.worker_schema
            );
        }
    }

    let client = build_client(&cfg)?;
    let extractor = build_extractor(&cfg)?;
    let processor = Processor::new(
        client,
        extractor,
        cfg.batch_size,
        cfg.max_attempts,
        cfg.lease_ms,
        cfg.retry_base_ms,
    )
    .with_graph_instructions(cfg.graph_instructions.clone());

    if cfg.once {
        let ts = now_ms();
        let _ = processor.drain_once(&store, ts).await?;
        let idle_before = ts.saturating_sub(
            i64::try_from(cfg.idle_flush_interval.as_millis()).unwrap_or(30_000),
        );
        let _ = processor
            .flush_signal_buffer(&store, idle_before, 1, ts)
            .await?;
        return Ok(());
    }

    let mut poll = tokio::time::interval(cfg.poll_interval);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut idle_flush = tokio::time::interval(cfg.idle_flush_interval);
    idle_flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    idle_flush.tick().await;

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            () = &mut shutdown => {
                eprintln!("bfm-worker: shutting down");
                break;
            }
            _ = poll.tick() => {
                if let Some(engine_schema) = &cfg.engine_schema
                    && let Err(e) = store.migrate_legacy(engine_schema, &cfg.default_graph).await
                {
                    eprintln!("bfm-worker: legacy queue drain error: {e}");
                }
                let ts = now_ms();
                if let Err(e) = processor.drain_once(&store, ts).await {
                    eprintln!("bfm-worker: drain error: {e}");
                }
            }
            _ = idle_flush.tick() => {
                let ts = now_ms();
                let idle_before = ts.saturating_sub(
                    i64::try_from(cfg.idle_flush_interval.as_millis()).unwrap_or(30_000),
                );
                if let Err(e) = processor.flush_signal_buffer(&store, idle_before, 8, ts).await {
                    eprintln!("bfm-worker: idle flush error: {e}");
                }
                let retention_ms = i64::from(cfg.done_retention_days) * 86_400_000;
                let _ = store.prune_done(ts.saturating_sub(retention_ms)).await;
            }
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let cfg = match parse_args(&args, &env) {
        Ok(ParseOutcome::Run(cfg)) => *cfg,
        Ok(ParseOutcome::Help) => {
            println!("{}", usage());
            return;
        }
        Ok(ParseOutcome::Version) => {
            println!("bfm-worker {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Err(e) => {
            eprintln!("bfm-worker: {e}\n\n{}", usage());
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cfg).await {
        eprintln!("bfm-worker: {e}");
        std::process::exit(1);
    }
}
